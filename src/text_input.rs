//! A text field for GPUI with IME support (Korean etc.), selection, clipboard,
//! and optional multi-line editing with word wrap.
//! Based on the `input.rs` example that ships with gpui (Apache-2.0).

pub mod select;

use std::{
    collections::{BTreeSet, VecDeque},
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    App, AvailableSpace, Bounds, ClickEvent, ClipboardEntry, ClipboardItem, ContentMask, Context, CursorStyle,
    DispatchPhase, ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    FontWeight, GlobalElementId, Hsla, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, Point, ScrollHandle, SharedString, StrikethroughStyle, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, WrappedLine, actions, div, fill, hsla, point, prelude::*, px, relative,
    rgb, rgba, size,
};
use unicode_segmentation::UnicodeSegmentation;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        SelectAll,
        Home,
        End,
        SelectHome,
        SelectEnd,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordLeft,
        DeleteToLineStart,
        DeleteWordRight,
        Newline,
        ShiftNewline,
        SubmitSecondary,
        Escape,
        Paste,
        Cut,
        Copy,
        Undo,
        Redo,
    ]
);

/// A key binding whose keys may use `secondary-`: Cmd on macOS, Ctrl elsewhere. Since gpui 0.3
/// `KeyBinding::new` panics on it; only `KeyBinding::load` knows the platform.
pub fn key_binding(keys: &str, action: impl gpui::Action, context: Option<&str>, cx: &App) -> KeyBinding {
    let context = context.map(|c| gpui::KeyBindingContextPredicate::parse(c).expect("valid key context").into());
    KeyBinding::load(keys, Box::new(action), context, false, None, cx).expect("valid keys")
}

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("TextInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, ctx),
        KeyBinding::new("delete", Delete, ctx),
        KeyBinding::new("left", Left, ctx),
        KeyBinding::new("right", Right, ctx),
        KeyBinding::new("up", Up, ctx),
        KeyBinding::new("down", Down, ctx),
        KeyBinding::new("shift-left", SelectLeft, ctx),
        KeyBinding::new("shift-right", SelectRight, ctx),
        KeyBinding::new("shift-up", SelectUp, ctx),
        KeyBinding::new("shift-down", SelectDown, ctx),
        KeyBinding::new("home", Home, ctx),
        KeyBinding::new("end", End, ctx),
        KeyBinding::new("shift-home", SelectHome, ctx),
        KeyBinding::new("shift-end", SelectEnd, ctx),
        KeyBinding::new("ctrl-left", WordLeft, ctx),
        KeyBinding::new("ctrl-right", WordRight, ctx),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, ctx),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, ctx),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, ctx),
        KeyBinding::new("ctrl-delete", DeleteWordRight, ctx),
        KeyBinding::new("alt-left", WordLeft, ctx),
        KeyBinding::new("alt-right", WordRight, ctx),
        KeyBinding::new("alt-shift-left", SelectWordLeft, ctx),
        KeyBinding::new("alt-shift-right", SelectWordRight, ctx),
        KeyBinding::new("alt-backspace", DeleteWordLeft, ctx),
        KeyBinding::new("alt-delete", DeleteWordRight, ctx),
        KeyBinding::new("enter", Newline, ctx),
        KeyBinding::new("shift-enter", ShiftNewline, ctx),
        // Only to keep Esc from outer bindings while composing; otherwise it goes on to them.
        KeyBinding::new("escape", Escape, ctx),
    ]);
    let secondary = [
        key_binding("secondary-a", SelectAll, ctx, cx),
        key_binding("secondary-v", Paste, ctx, cx),
        key_binding("secondary-c", Copy, ctx, cx),
        key_binding("secondary-x", Cut, ctx, cx),
        key_binding("secondary-z", Undo, ctx, cx),
        key_binding("secondary-shift-z", Redo, ctx, cx),
        key_binding("secondary-y", Redo, ctx, cx),
    ];
    cx.bind_keys(secondary);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-left", Home, ctx),
        KeyBinding::new("cmd-right", End, ctx),
        KeyBinding::new("cmd-shift-left", SelectHome, ctx),
        KeyBinding::new("cmd-shift-right", SelectEnd, ctx),
        KeyBinding::new("cmd-backspace", DeleteToLineStart, ctx),
    ]);
}

/// Emitted whenever the text changes.
pub struct Changed;

/// Emitted when Enter is pressed in a single-line field.
pub struct Submit;

/// Emitted when the chat composer's second sending key is pressed (Ctrl+Enter, ⌘+Enter on macOS;
/// bound in `editor/shortcuts.rs`).
pub struct SubmitOther;

/// Emitted for each clipboard image pasted into an editable chat composer.
pub struct PasteImage(pub gpui::Image);

/// Files copied in a file manager, pasted into an input that takes them (`takes_files`).
pub struct PasteFiles(pub Vec<std::path::PathBuf>);

pub struct LinkClicked(pub SharedString);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextLink {
    pub range: Range<usize>,
    pub url: SharedString,
}

struct PressedLink {
    link: TextLink,
    drag: Option<select::LinkDrag>,
}

#[derive(Default)]
struct LinkState {
    targets: Vec<TextLink>,
    pressed: Option<PressedLink>,
    hovered: Option<SharedString>,
}

impl LinkState {
    fn replace(&mut self, targets: Vec<TextLink>) -> bool {
        if self.targets == targets {
            return false;
        }
        self.targets = targets;
        self.pressed = None;
        self.hovered = None;
        true
    }

    fn at_index(&self, index: usize) -> Option<&TextLink> {
        self.targets.iter().find(|link| link.range.contains(&index))
    }
}

fn opens_link(
    pressed: Option<&str>,
    released: Option<&str>,
    shift: bool,
    click_count: usize,
    exceeded: bool,
    distance: f64,
) -> bool {
    pressed.is_some() && pressed == released && !shift && click_count == 1 && !exceeded && distance <= 4.
}

fn link_tooltip_text(url: &str) -> String {
    let mut chars = url.chars();
    let mut text: String = chars.by_ref().take(300).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

fn track_link_hover(
    current: &mut Option<SharedString>,
    revision: &mut usize,
    next: Option<SharedString>,
    pressed: bool,
) -> bool {
    if *current == next {
        return false;
    }
    if !pressed {
        *revision = revision.wrapping_add(1);
    }
    *current = next;
    true
}

fn restore_drawn_link_revision(revision: &mut usize, drawn_revision: usize) {
    *revision = drawn_revision;
}

/// Additive styling for a UTF-8 byte range in selectable, read-only text.
/// Invalid ranges are ignored; endpoints within a character are expanded to its boundaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextStyleSpan {
    pub range: Range<usize>,
    pub weight: Option<FontWeight>,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub monospace: bool,
    pub color: Option<Hsla>,
    pub bg: Option<Hsla>,
    pub underline: bool,
}

const MAX_UNDO_HISTORY: usize = 200;
const COALESCE_WINDOW: Duration = Duration::from_millis(1000);

#[derive(Clone, Debug, PartialEq, Eq)]
struct EditSnapshot {
    content: String,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    Insert,
    DeleteBack,
    DeleteForward,
    Atomic,
}

#[derive(Clone, Copy, Debug)]
struct EditGroup {
    kind: EditKind,
    cursor: usize,
    at: Instant,
}

#[derive(Default)]
struct EditHistory {
    undo_stack: VecDeque<EditSnapshot>,
    redo_stack: Vec<EditSnapshot>,
    last_group: Option<EditGroup>,
    /// Snapshot captured when an IME composition begins, so intermediate jamo updates
    /// collapse into a single undoable edit when committed.
    pre_mark: Option<EditSnapshot>,
}

impl EditHistory {
    fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_group = None;
        self.pre_mark = None;
    }

    fn break_group(&mut self) {
        self.last_group = None;
    }

    fn begin_mark(&mut self, before: EditSnapshot) {
        if self.pre_mark.is_none() {
            self.pre_mark = Some(before);
        }
    }

    fn record_at(
        &mut self,
        before: EditSnapshot,
        replaced_range: Range<usize>,
        new_cursor: usize,
        kind: EditKind,
        at: Instant,
    ) {
        let coalesced = self.last_group.is_some_and(|g| {
            g.kind == kind
                && at.checked_duration_since(g.at).is_some_and(|d| d <= COALESCE_WINDOW)
                && match kind {
                    EditKind::Insert => replaced_range.is_empty() && replaced_range.start == g.cursor,
                    EditKind::DeleteBack => !replaced_range.is_empty() && replaced_range.end == g.cursor,
                    EditKind::DeleteForward => !replaced_range.is_empty() && replaced_range.start == g.cursor,
                    EditKind::Atomic => false,
                }
        });
        if !coalesced {
            if self.undo_stack.len() >= MAX_UNDO_HISTORY {
                self.undo_stack.pop_front();
            }
            self.undo_stack.push_back(before);
        }
        self.redo_stack.clear();
        self.last_group = match kind {
            EditKind::Atomic => None,
            _ => Some(EditGroup { kind, cursor: new_cursor, at }),
        };
    }
}

/// Applies an edit to the text state and records it in `history`. Returns `true` if text changed.
#[allow(clippy::too_many_arguments)]
fn apply_history_edit(
    content: &mut String,
    selected_range: &mut Range<usize>,
    selection_reversed: &mut bool,
    marked_range: &mut Option<Range<usize>>,
    history: &mut EditHistory,
    range: Range<usize>,
    new_text: &str,
    kind: EditKind,
    before_selection: Range<usize>,
    before_reversed: bool,
    at: Instant,
) -> bool {
    let next_content = content[..range.start].to_owned() + new_text + &content[range.end..];
    let pre_mark = history.pre_mark.take();
    let (before, effective_range, effective_kind) = match pre_mark {
        Some(before) => {
            if next_content == before.content {
                *content = next_content;
                let cursor = range.start + new_text.len();
                *selected_range = cursor..cursor;
                *selection_reversed = false;
                marked_range.take();
                return true;
            }
            let eff_range = before.selected_range.clone();
            let eff_kind =
                if kind == EditKind::Insert && eff_range.is_empty() { EditKind::Insert } else { EditKind::Atomic };
            (before, eff_range, eff_kind)
        }
        None => {
            if next_content == *content {
                marked_range.take();
                return false;
            }
            let before = EditSnapshot {
                content: content.clone(),
                selected_range: before_selection,
                selection_reversed: before_reversed,
            };
            (before, range.clone(), kind)
        }
    };
    let cursor = range.start + new_text.len();
    history.record_at(before, effective_range, cursor, effective_kind, at);
    *content = next_content;
    *selected_range = cursor..cursor;
    *selection_reversed = false;
    marked_range.take();
    true
}

fn undo_history(
    content: &mut String,
    selected_range: &mut Range<usize>,
    selection_reversed: &mut bool,
    marked_range: &mut Option<Range<usize>>,
    history: &mut EditHistory,
) -> bool {
    // If an IME composition is active, cancel it back to the pre-composition snapshot first.
    if let Some(before) = history.pre_mark.take() {
        marked_range.take();
        if before.content != *content {
            *content = before.content;
            *selected_range = before.selected_range;
            *selection_reversed = before.selection_reversed;
            history.break_group();
            return true;
        }
    }
    let Some(prev) = history.undo_stack.pop_back() else { return false };
    history.redo_stack.push(EditSnapshot {
        content: std::mem::replace(content, prev.content),
        selected_range: std::mem::replace(selected_range, prev.selected_range),
        selection_reversed: std::mem::replace(selection_reversed, prev.selection_reversed),
    });
    marked_range.take();
    history.break_group();
    true
}

fn redo_history(
    content: &mut String,
    selected_range: &mut Range<usize>,
    selection_reversed: &mut bool,
    marked_range: &mut Option<Range<usize>>,
    history: &mut EditHistory,
) -> bool {
    let Some(next) = history.redo_stack.pop() else { return false };
    if history.undo_stack.len() >= MAX_UNDO_HISTORY {
        history.undo_stack.pop_front();
    }
    history.undo_stack.push_back(EditSnapshot {
        content: std::mem::replace(content, next.content),
        selected_range: std::mem::replace(selected_range, next.selected_range),
        selection_reversed: std::mem::replace(selection_reversed, next.selection_reversed),
    });
    marked_range.take();
    history.pre_mark = None;
    history.break_group();
    true
}

/// Laid-out paragraphs from the last paint, used for hit testing and the IME.
struct Layout {
    /// Window position of the text's top-left corner (shifted left by the horizontal scroll).
    origin: Point<Pixels>,
    line_height: Pixels,
    /// (byte offset of paragraph start, y offset of paragraph, shaped paragraph)
    paragraphs: Rc<[(usize, Pixels, WrappedLine)]>,
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    multiline: bool,
    submit_on_enter: bool,
    /// Copied files paste as `PasteFiles`, not as their paths (the chat composer).
    takes_files: bool,
    masked: bool,
    bare: bool,
    read_only: bool,
    /// Editable in kind, but not now (a field whose text is being sent): selecting and copying
    /// still work, typing, pasting, undo and the IME don't. Looks as it did.
    locked: bool,
    /// Read-only texts that are selected together with their neighbours.
    group: Option<select::TextGroup>,
    style_spans: Vec<TextStyleSpan>,
    links: LinkState,
    link_revision: usize,
    drawn_link_revision: usize,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    layout: Option<Layout>,
    is_selecting: bool,
    /// Horizontal scroll of a single-line field, kept so the cursor stays visible.
    scroll_x: Pixels,
    /// Height-limited scroll container this field sits in (see [`TextInput::reveal_caret_in`]).
    scroll_parent: Option<ScrollHandle>,
    /// Set by edits and caret moves; the next prepaint scrolls `scroll_parent` to the caret line.
    reveal_caret: bool,
    history: EditHistory,
}

impl EventEmitter<Changed> for TextInput {}
impl EventEmitter<Submit> for TextInput {}
impl EventEmitter<SubmitOther> for TextInput {}
impl EventEmitter<PasteImage> for TextInput {}
impl EventEmitter<PasteFiles> for TextInput {}
impl EventEmitter<LinkClicked> for TextInput {}

impl TextInput {
    pub fn new(cx: &mut Context<Self>, text: impl Into<String>, placeholder: &str) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: text.into(),
            placeholder: SharedString::from(placeholder.to_string()),
            multiline: false,
            submit_on_enter: false,
            takes_files: false,
            masked: false,
            bare: false,
            read_only: false,
            locked: false,
            group: None,
            style_spans: Vec::new(),
            links: LinkState::default(),
            link_revision: 0,
            drawn_link_revision: 0,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            layout: None,
            is_selecting: false,
            scroll_x: px(0.),
            scroll_parent: None,
            reveal_caret: false,
            history: EditHistory::default(),
        }
    }

    /// Keeps the caret line visible inside the scroll container that tracks `handle`: after each
    /// edit or caret move (not after plain scrolling) the container scrolls just far enough.
    /// Call it while rendering that container.
    pub fn reveal_caret_in(&mut self, handle: &ScrollHandle) {
        self.scroll_parent = Some(handle.clone());
    }

    /// Selectable and copyable, but not editable: for showing text the user may want to copy.
    /// Implies `bare` and multiline; text style is inherited from the parent.
    #[allow(dead_code)]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self.bare = true;
        self.multiline = true;
        self
    }

    /// Selectable rich text. Keep the resulting entity alive across renders to retain selection.
    pub fn read_only_styled(cx: &mut Context<Self>, text: impl Into<String>, spans: Vec<TextStyleSpan>) -> Self {
        let mut input = Self::new(cx, text, "").read_only();
        input.style_spans = spans;
        input
    }

    /// Lets a selection run on into the other texts of `group` (see [`select::selection_layer`]).
    pub fn in_group(mut self, group: &select::TextGroup) -> Self {
        self.group = Some(group.clone());
        self
    }

    pub fn set_links(&mut self, links: Vec<TextLink>, cx: &mut Context<Self>) {
        let links = links
            .into_iter()
            .filter(|link| {
                link.range.start < link.range.end
                    && link.range.end <= self.content.len()
                    && self.content.is_char_boundary(link.range.start)
                    && self.content.is_char_boundary(link.range.end)
            })
            .collect();
        if self.links.replace(links) {
            self.link_revision = self.link_revision.wrapping_add(1);
            cx.notify();
        }
    }

    fn clear_link_press(&mut self, cx: &mut Context<Self>) {
        if self.links.pressed.take().is_some() {
            self.is_selecting = false;
            cx.notify();
        }
    }

    fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let range = floor_char_boundary(&self.content, range.start)..floor_char_boundary(&self.content, range.end);
        if self.selected_range != range {
            self.selected_range = range;
            self.selection_reversed = false;
            cx.notify();
        }
    }

    /// Updates a cached rich text view without clearing its selection on each render.
    pub fn set_read_only_styled(&mut self, text: impl Into<String>, spans: Vec<TextStyleSpan>, cx: &mut Context<Self>) {
        let text = text.into();
        if self.content == text && self.style_spans == spans {
            return;
        }
        if self.content != text {
            if !self.links.targets.is_empty() {
                self.link_revision = self.link_revision.wrapping_add(1);
            }
            self.links = LinkState::default();
            self.content = text;
            self.selected_range = floor_char_boundary(&self.content, self.selected_range.start)
                ..floor_char_boundary(&self.content, self.selected_range.end);
            self.marked_range = None;
        }
        self.style_spans = spans;
        self.layout = None;
        cx.notify();
    }

    /// No border or background: for inputs embedded in a styled container.
    pub fn bare(mut self) -> Self {
        self.bare = true;
        self
    }

    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    /// Multiline wrapped chat composer: Enter submits, Shift+Enter inserts a newline.
    pub fn chat(mut self) -> Self {
        self.bare = true;
        self.multiline = true;
        self.submit_on_enter = true;
        self
    }

    /// Copied files (with no text) paste as attachments: `PasteFiles` (attachments spec 5).
    pub fn takes_files(mut self) -> Self {
        self.takes_files = true;
        self
    }

    /// Shows dots instead of the text (for secrets such as an API key).
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Shows or hides a masked field's text ("보기").
    pub fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        self.masked = masked;
        cx.notify();
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Locks the text while it is being sent, and opens it again (see `locked`). A syllable the
    /// IME was composing is kept as it stands.
    pub fn set_locked(&mut self, locked: bool, cx: &mut Context<Self>) {
        if self.locked != locked {
            self.locked = locked;
            if locked {
                self.marked_range = None;
                self.history.pre_mark = None;
            }
            cx.notify();
        }
    }

    /// Whether typing changes the text now.
    fn editable(&self) -> bool {
        !self.read_only && !self.locked
    }

    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.content = text.into();
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.history.clear();
        self.reveal_caret = true;
        cx.notify();
    }

    fn display_text(&self) -> String {
        if self.masked {
            // One ASCII '*' per byte keeps byte offsets identical to the real text.
            "*".repeat(self.content.len())
        } else {
            self.content.clone()
        }
    }

    // ---- actions ----

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        let ix = self.vertical_offset(-1.0);
        self.move_to(ix, cx);
    }

    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        let ix = self.vertical_offset(1.0);
        self.move_to(ix, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        let ix = self.vertical_offset(-1.0);
        self.select_to(ix, cx);
    }

    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        let ix = self.vertical_offset(1.0);
        self.select_to(ix, cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_start(), cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_end(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_start(), cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_end(), cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.prev_word(), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.next_word(), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.prev_word(), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_word(), cx);
    }

    fn apply_edit(
        &mut self,
        range: Range<usize>,
        new_text: &str,
        kind: EditKind,
        before_selection: Range<usize>,
        before_reversed: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() {
            return;
        }
        let new_text = if self.multiline { new_text.to_string() } else { new_text.replace('\n', " ") };
        if apply_history_edit(
            &mut self.content,
            &mut self.selected_range,
            &mut self.selection_reversed,
            &mut self.marked_range,
            &mut self.history,
            range,
            &new_text,
            kind,
            before_selection,
            before_reversed,
            Instant::now(),
        ) {
            self.reveal_caret = true;
            cx.emit(Changed);
            cx.notify();
        }
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        if undo_history(
            &mut self.content,
            &mut self.selected_range,
            &mut self.selection_reversed,
            &mut self.marked_range,
            &mut self.history,
        ) {
            self.reveal_caret = true;
            cx.emit(Changed);
            cx.notify();
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        if redo_history(
            &mut self.content,
            &mut self.selected_range,
            &mut self.selection_reversed,
            &mut self.marked_range,
            &mut self.history,
        ) {
            self.reveal_caret = true;
            cx.emit(Changed);
            cx.notify();
        }
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let before_sel = self.selected_range.clone();
        let before_rev = self.selection_reversed;
        let range = if before_sel.is_empty() { self.prev_word()..self.cursor_offset() } else { before_sel.clone() };
        self.apply_edit(range, "", EditKind::Atomic, before_sel, before_rev, cx);
    }

    fn delete_to_line_start(&mut self, _: &DeleteToLineStart, _: &mut Window, cx: &mut Context<Self>) {
        let before_sel = self.selected_range.clone();
        let before_rev = self.selection_reversed;
        let range = if before_sel.is_empty() { self.line_start()..self.cursor_offset() } else { before_sel.clone() };
        if !range.is_empty() {
            self.apply_edit(range, "", EditKind::Atomic, before_sel, before_rev, cx);
        }
    }

    fn delete_word_right(&mut self, _: &DeleteWordRight, _: &mut Window, cx: &mut Context<Self>) {
        let before_sel = self.selected_range.clone();
        let before_rev = self.selection_reversed;
        let range = if before_sel.is_empty() { self.cursor_offset()..self.next_word() } else { before_sel.clone() };
        self.apply_edit(range, "", EditKind::Atomic, before_sel, before_rev, cx);
    }

    fn newline(&mut self, _: &Newline, _: &mut Window, cx: &mut Context<Self>) {
        self.enter(false, cx);
    }

    fn shift_newline(&mut self, _: &ShiftNewline, _: &mut Window, cx: &mut Context<Self>) {
        self.enter(true, cx);
    }

    fn enter(&mut self, shift: bool, cx: &mut Context<Self>) {
        match enter_key(self.is_composing(), shift, self.multiline, self.submit_on_enter) {
            EnterKey::Submit => cx.emit(Submit),
            EnterKey::Newline => {
                let before_sel = self.selected_range.clone();
                let before_rev = self.selection_reversed;
                self.apply_edit(before_sel.clone(), "\n", EditKind::Atomic, before_sel, before_rev, cx);
            }
            EnterKey::Nothing => {}
        }
    }

    /// Only the chat composer has a second sending key: elsewhere it goes on as if unbound.
    fn submit_secondary(&mut self, _: &SubmitSecondary, _: &mut Window, cx: &mut Context<Self>) {
        match secondary_enter(self.is_composing(), self.submit_on_enter) {
            SecondaryEnter::Send => cx.emit(SubmitOther),
            SecondaryEnter::Nothing => {}
            SecondaryEnter::PassOn => cx.propagate(),
        }
    }

    /// Esc is the IME's while it composes. Otherwise it goes on to the outer bindings (closing
    /// the palette, cancelling a rename) and key handlers (closing a dialog).
    fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if escape_passes_on(self.is_composing()) {
            cx.propagate();
        }
    }

    /// The IME is composing (Korean syllable not yet committed).
    pub fn is_composing(&self) -> bool {
        self.marked_range.is_some()
    }

    /// Runs a caret or editing key only while the IME isn't composing. gpui 0.3 on Windows hands
    /// the app such keys before the IME has committed the syllable (0.2 held them back). The key
    /// is taken, not passed on, so no outer binding acts on it either; the IME has already seen
    /// it, as the message loop translates every key before gpui gets it.
    fn unless_composing<A: gpui::Action>(
        f: fn(&mut Self, &A, &mut Window, &mut Context<Self>),
    ) -> impl Fn(&mut Self, &A, &mut Window, &mut Context<Self>) + 'static {
        move |this, action, window, cx| {
            if edit_key_acts(this.is_composing()) {
                f(this, action, window, cx);
            }
        }
    }

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        let before_sel = self.selected_range.clone();
        let before_rev = self.selection_reversed;
        let (range, kind) = if before_sel.is_empty() {
            let start = self.previous_boundary(self.cursor_offset());
            (start..self.cursor_offset(), EditKind::DeleteBack)
        } else {
            (before_sel.clone(), EditKind::Atomic)
        };
        self.apply_edit(range, "", kind, before_sel, before_rev, cx);
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        let before_sel = self.selected_range.clone();
        let before_rev = self.selection_reversed;
        let (range, kind) = if before_sel.is_empty() {
            let end = self.next_boundary(self.cursor_offset());
            (self.cursor_offset()..end, EditKind::DeleteForward)
        } else {
            (before_sel.clone(), EditKind::Atomic)
        };
        self.apply_edit(range, "", kind, before_sel, before_rev, cx);
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(item) = cx.read_from_clipboard() else { return };
        match clipboard_paste_content(item.entries(), self.read_only, self.submit_on_enter, self.takes_files) {
            Some(ClipboardPaste::Images(images)) => {
                for image in images {
                    cx.emit(PasteImage(image));
                }
            }
            Some(ClipboardPaste::Files(paths)) => cx.emit(PasteFiles(paths)),
            Some(ClipboardPaste::Text(text)) => {
                let text = text.replace("\r\n", "\n");
                let text = if self.multiline { text } else { text.replace('\n', " ") };
                let before_sel = self.selected_range.clone();
                let before_rev = self.selection_reversed;
                let range = self.marked_range.clone().unwrap_or_else(|| before_sel.clone());
                self.apply_edit(range, &text, EditKind::Atomic, before_sel, before_rev, cx);
            }
            None => {}
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(self.content[self.selected_range.clone()].to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(self.content[self.selected_range.clone()].to_string()));
            let range = self.selected_range.clone();
            let before_rev = self.selection_reversed;
            self.apply_edit(range.clone(), "", EditKind::Atomic, range, before_rev, cx);
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Keep the rendered id when hover changed immediately before this press.
        restore_drawn_link_revision(&mut self.link_revision, self.drawn_link_revision);
        let link = self.link_at_position(event.position);
        let link_origin =
            (link.is_some() && !event.modifiers.shift && event.click_count == 1).then_some(event.position);
        self.links.pressed = link.map(|link| PressedLink { link, drag: link_origin.map(select::LinkDrag::new) });
        if let Some(group) = self.group.clone() {
            group.focus(window, cx);
            let (id, ix, shift) = (cx.entity_id(), self.index_for_position(event.position), event.modifiers.shift);
            cx.defer(move |cx| group.press(id, ix, shift, link_origin, cx));
            cx.stop_propagation();
            return;
        }
        window.focus(&self.focus_handle, cx);
        self.is_selecting = true;
        let ix = self.index_for_position(event.position);
        if event.modifiers.shift {
            self.select_to(ix, cx);
        } else {
            self.move_to(ix, cx)
        }
        cx.stop_propagation();
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let link_click = self.links.pressed.as_ref().is_some_and(|press| press.drag.is_some_and(|drag| !drag.exceeded));
        if self.is_selecting && !link_click {
            cx.stop_propagation();
        }
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let hovered = self.link_at_position(event.position).map(|link| link.url);
        if track_link_hover(&mut self.links.hovered, &mut self.link_revision, hovered, event.pressed_button.is_some()) {
            cx.notify();
        }
        if self.is_selecting {
            if self
                .links
                .pressed
                .as_mut()
                .and_then(|press| press.drag.as_mut())
                .is_some_and(|drag| !drag.advance(event.position))
            {
                return;
            }
            self.select_to(self.index_for_position(event.position), cx);
        }
    }

    fn on_link_click(&mut self, event: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let pressed = self.links.pressed.take();
        if pressed.is_some() {
            self.is_selecting = false;
        }
        cx.notify();
        let (Some(press), ClickEvent::Mouse(event)) = (pressed, event) else { return };
        if event.down.button != MouseButton::Left || event.up.button != MouseButton::Left {
            return;
        }
        let released = self.link_at_position(event.up.position);
        let same_place = released.as_ref() == Some(&press.link)
            && self.link_at_position(event.down.position).as_ref() == Some(&press.link);
        let exceeded = press.drag.is_some_and(|drag| drag.exceeded)
            || self.group.as_ref().is_some_and(select::TextGroup::link_drag_exceeded);
        if same_place
            && opens_link(
                Some(&press.link.url),
                released.as_ref().map(|link| link.url.as_ref()),
                event.down.modifiers.shift,
                event.down.click_count,
                exceeded,
                (event.up.position - event.down.position).magnitude(),
            )
        {
            cx.emit(LinkClicked(press.link.url));
        }
    }

    fn link_at_position(&self, position: Point<Pixels>) -> Option<TextLink> {
        if !self.read_only || self.links.targets.is_empty() {
            return None;
        }
        let layout = self.layout.as_ref()?;
        let local = position - layout.origin;
        for (start, y, line) in layout.paragraphs.iter() {
            if local.y >= *y && local.y < *y + line.size(layout.line_height).height {
                let index = line.index_for_position(point(local.x, local.y - *y), layout.line_height).ok()?;
                return self.links.at_index(start + index).cloned();
            }
        }
        None
    }

    // ---- helpers ----

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.history.break_group();
        self.reveal_caret = true;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed { self.selected_range.start } else { self.selected_range.end }
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.history.break_group();
        self.reveal_caret = true;
        cx.notify()
    }

    /// Position of a byte offset relative to the top-left of the text.
    fn position_for_index(&self, ix: usize) -> Option<Point<Pixels>> {
        let layout = self.layout.as_ref()?;
        let (start, y, line) = layout.paragraphs.iter().rev().find(|(start, _, _)| *start <= ix)?;
        let local = (ix - start).min(line.len());
        let p = line.position_for_index(local, layout.line_height)?;
        Some(point(p.x, p.y + *y))
    }

    /// Byte offset closest to a window position.
    fn index_for_position(&self, position: Point<Pixels>) -> usize {
        let Some(layout) = self.layout.as_ref() else { return 0 };
        if self.content.is_empty() {
            return 0;
        }
        let local = position - layout.origin;
        if local.y < px(0.) {
            return 0;
        }
        for (i, (start, y, line)) in layout.paragraphs.iter().enumerate() {
            let height = line.size(layout.line_height).height;
            let last = i + 1 == layout.paragraphs.len();
            if local.y < *y + height || last {
                let p = point(local.x, (local.y - *y).min(height - px(1.)));
                let ix = match line.closest_index_for_position(p, layout.line_height) {
                    Ok(ix) | Err(ix) => ix,
                };
                return (start + ix).min(self.content.len());
            }
        }
        self.content.len()
    }

    /// Offset one visual row above (-1) or below (+1) the cursor.
    fn vertical_offset(&self, dir: f32) -> usize {
        let (Some(layout), Some(p)) = (self.layout.as_ref(), self.position_for_index(self.cursor_offset())) else {
            return self.cursor_offset();
        };
        let lh = layout.line_height;
        let target = point(p.x, p.y + lh * dir + lh / 2.);
        if target.y < px(0.) {
            return 0;
        }
        self.index_for_position(layout.origin + target)
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        offset_from_utf16_str(&self.content, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).rev().find_map(|(idx, _)| (idx < offset).then_some(idx)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    /// Start of the paragraph holding the cursor.
    fn line_start(&self) -> usize {
        self.content[..self.cursor_offset()].rfind('\n').map_or(0, |i| i + 1)
    }

    /// End of the paragraph holding the cursor (before its '\n').
    fn line_end(&self) -> usize {
        let c = self.cursor_offset();
        self.content[c..].find('\n').map_or(self.content.len(), |i| c + i)
    }

    /// Word boundary before the cursor; a masked field is one word so it leaks no structure.
    fn prev_word(&self) -> usize {
        if self.masked { 0 } else { prev_word_boundary(&self.content, self.cursor_offset()) }
    }

    fn next_word(&self) -> usize {
        if self.masked { self.content.len() } else { next_word_boundary(&self.content, self.cursor_offset()) }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ClipboardPaste {
    Text(String),
    Images(Vec<gpui::Image>),
    Files(Vec<std::path::PathBuf>),
}

/// What Enter (with `shift`, Shift+Enter) does in a field.
#[derive(Debug, PartialEq, Eq)]
enum EnterKey {
    Nothing,
    Submit,
    Newline,
}

/// What Ctrl+Enter (⌘+Enter) does in a field.
#[derive(Debug, PartialEq, Eq)]
enum SecondaryEnter {
    Send,
    /// The IME commits the syllable with it, as with Enter.
    Nothing,
    PassOn,
}

fn secondary_enter(composing: bool, chat: bool) -> SecondaryEnter {
    match (chat, composing) {
        (false, _) => SecondaryEnter::PassOn,
        (true, true) => SecondaryEnter::Nothing,
        (true, false) => SecondaryEnter::Send,
    }
}

/// Whether Esc goes on to the outer bindings and key handlers: not while the IME composes, as
/// it ends or cancels the composition with it.
fn escape_passes_on(composing: bool) -> bool {
    !composing
}

/// Whether a caret or editing key (the actions wrapped with `unless_composing`) acts: not while
/// the IME composes. It is taken either way, so no outer binding acts on it.
fn edit_key_acts(composing: bool) -> bool {
    !composing
}

fn enter_key(composing: bool, shift: bool, multiline: bool, submit_on_enter: bool) -> EnterKey {
    match (shift, multiline, submit_on_enter) {
        // The IME commits the syllable with it; nothing is sent and no line is added.
        _ if composing => EnterKey::Nothing,
        (false, _, true) | (false, false, false) => EnterKey::Submit,
        (_, true, _) => EnterKey::Newline,
        (true, false, _) => EnterKey::Nothing,
    }
}

/// A chat paste prefers images so alternate text from the same clipboard item is not inserted.
/// Other inputs retain GPUI's ordinary concatenation of string entries and ignore image entries.
fn clipboard_paste_content(
    entries: &[ClipboardEntry],
    read_only: bool,
    chat: bool,
    files: bool,
) -> Option<ClipboardPaste> {
    if read_only {
        return None;
    }
    if chat {
        let has_text = entries.iter().any(|entry| matches!(entry, ClipboardEntry::String(_)));
        let images: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                // Windows offers copied Office text as a bitmap too, which gpui reads since 0.3.
                ClipboardEntry::Image(image) if has_text && image.format() == gpui::ImageFormat::Bmp => None,
                ClipboardEntry::Image(image) => Some(image.clone()),
                ClipboardEntry::String(_) | ClipboardEntry::ExternalPaths(_) => None,
            })
            .collect();
        if !images.is_empty() {
            return Some(ClipboardPaste::Images(images));
        }
    }
    let mut text = String::new();
    let mut has_text = false;
    for entry in entries {
        if let ClipboardEntry::String(string) = entry {
            text.push_str(string.text());
            has_text = true;
        }
    }
    if files {
        let paths: Vec<std::path::PathBuf> = entries
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().to_vec()),
                _ => None,
            })
            .flatten()
            .collect();
        if !paths.is_empty() && (!has_text || clipboard_text_is_file_list(&text, &paths)) {
            return Some(ClipboardPaste::Files(paths));
        }
    }
    // Elsewhere they paste as their paths, like `ClipboardItem::text` (gpui 0.2 gave them as text).
    if !has_text {
        for entry in entries {
            if let ClipboardEntry::ExternalPaths(paths) = entry {
                for path in paths.paths() {
                    text.push_str(&path.display().to_string());
                    has_text = true;
                }
            }
        }
    }
    has_text.then_some(ClipboardPaste::Text(text))
}

/// macOS GPUI 0.3 pasteboard.rs returns ExternalPaths and a String together; its
/// test_read_multiple_external_paths uses paths.join("\n"). Keep genuine accompanying prose.
fn clipboard_text_is_file_list(text: &str, paths: &[std::path::PathBuf]) -> bool {
    // One Unicode form and no percent escapes on both sides: macOS may write a name's Hangul
    // decomposed in one and composed in the other.
    fn spaces(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut raw = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            match hex.filter(|_| bytes[i] == b'%').and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(byte) => {
                    raw.push(byte);
                    i += 3;
                }
                None => {
                    raw.push(bytes[i]);
                    i += 1;
                }
            }
        }
        let decoded = String::from_utf8_lossy(&raw);
        let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(&decoded);
        nfc.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    if paths.is_empty() {
        return false;
    }
    let text = spaces(text);
    if text.is_empty() {
        return true;
    }
    let mut rest = text.as_str();
    for path in paths {
        let native = path.to_string_lossy();
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let slash_path = native.replace('\\', "/");
        let mut url = url::Url::parse("file:///").expect("static file URL");
        url.set_path(&slash_path);
        let raw_url = format!("file://{}{}", if slash_path.starts_with('/') { "" } else { "/" }, slash_path);
        let forms = [
            spaces(&native),
            spaces(&name),
            spaces(url.as_str()),
            spaces(&raw_url),
            spaces(&url.as_str().replacen("file://", "file://localhost", 1)),
        ];
        let Some(tail) = forms
            .iter()
            .filter_map(|form| {
                let tail = rest.strip_prefix(form.as_str())?;
                (tail.is_empty() || tail.starts_with(' ')).then_some(tail.trim_start())
            })
            .min_by_key(|tail| tail.len())
        else {
            return false;
        };
        rest = tail;
    }
    rest.is_empty()
}

/// Character classes for word-wise movement: a word is a run of one class.
#[derive(Clone, Copy, PartialEq, Debug)]
enum CharClass {
    Space,
    Newline,
    /// Hangul, kana, and CJK ideographs: kept apart from Latin so "README를" splits at the particle.
    Cjk,
    /// Latin and other letters, digits, and '_'.
    Word,
    Punct,
}

fn char_class(grapheme: &str) -> CharClass {
    let Some(c) = grapheme.chars().next() else { return CharClass::Space };
    if c == '\n' || c == '\r' {
        CharClass::Newline
    } else if c.is_whitespace() {
        CharClass::Space
    } else if matches!(c as u32,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF
        | 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
    {
        CharClass::Cjk
    } else if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

/// Offset of the word start before `offset` (Ctrl+Left / Ctrl+Backspace): skips spaces, then
/// one run of the same class. A line break counts as its own stop.
fn prev_word_boundary(s: &str, offset: usize) -> usize {
    let offset = offset.min(s.len());
    let mut it = s[..offset].grapheme_indices(true).rev().peekable();
    let mut pos = offset;
    while let Some(&(i, g)) = it.peek() {
        if char_class(g) != CharClass::Space {
            break;
        }
        pos = i;
        it.next();
    }
    let Some(&(i, g)) = it.peek() else { return pos };
    let class = char_class(g);
    if class == CharClass::Newline {
        return if pos == offset { i } else { pos };
    }
    while let Some(&(i, g)) = it.peek() {
        if char_class(g) != class {
            break;
        }
        pos = i;
        it.next();
    }
    pos
}

/// Offset of the word end after `offset` (Ctrl+Right / Ctrl+Delete); mirror of `prev_word_boundary`.
fn next_word_boundary(s: &str, offset: usize) -> usize {
    let offset = offset.min(s.len());
    let mut it = s[offset..].grapheme_indices(true).map(|(i, g)| (offset + i, g)).peekable();
    let mut pos = offset;
    while let Some(&(i, g)) = it.peek() {
        if char_class(g) != CharClass::Space {
            break;
        }
        pos = i + g.len();
        it.next();
    }
    let Some(&(i, g)) = it.peek() else { return pos };
    let class = char_class(g);
    if class == CharClass::Newline {
        return if pos == offset { i + g.len() } else { pos };
    }
    while let Some(&(i, g)) = it.peek() {
        if char_class(g) != class {
            break;
        }
        pos = i + g.len();
        it.next();
    }
    pos
}

impl TextInput {
    /// Keeps the IME's composition as typed text.
    fn end_composition(&mut self) {
        self.marked_range = None;
        if let Some(before) = self.history.pre_mark.take()
            && before.content != self.content
        {
            let eff_range = before.selected_range.clone();
            let eff_kind = if eff_range.is_empty() { EditKind::Insert } else { EditKind::Atomic };
            let cursor = self.cursor_offset();
            self.history.record_at(before, eff_range, cursor, eff_kind, Instant::now());
        }
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected_range), reversed: self.selection_reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.end_composition();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let before_sel = self.selected_range.clone();
        let before_rev = self.selection_reversed;
        let kind =
            if !new_text.is_empty() && !new_text.contains('\n') && (range.is_empty() || self.marked_range.is_some()) {
                EditKind::Insert
            } else {
                EditKind::Atomic
            };
        self.apply_edit(range, new_text, kind, before_sel, before_rev, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() {
            return;
        }
        if self.marked_range.is_none() {
            self.history.begin_mark(EditSnapshot {
                content: self.content.clone(),
                selected_range: self.selected_range.clone(),
                selection_reversed: self.selection_reversed,
            });
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let new_text = if self.multiline { new_text.to_string() } else { new_text.replace('\n', " ") };
        self.content = self.content[..range.start].to_owned() + &new_text + &self.content[range.end..];
        self.marked_range = (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| {
                let s = offset_from_utf16_str(&new_text, r.start);
                let e = offset_from_utf16_str(&new_text, r.end);
                (range.start + s).min(self.content.len())..(range.start + e).min(self.content.len())
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        // If composition ended with empty marked text (e.g. cancelled after replacing a selection),
        // flush the pre-composition snapshot so the change remains undoable.
        if self.marked_range.is_none()
            && let Some(before) = self.history.pre_mark.take()
            && before.content != self.content
        {
            let eff_range = before.selected_range.clone();
            let cursor = self.cursor_offset();
            self.history.record_at(before, eff_range, cursor, EditKind::Atomic, Instant::now());
        }
        self.reveal_caret = true;
        cx.emit(Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let a = self.position_for_index(range.start)?;
        let b = self.position_for_index(range.end)?;
        let origin = layout.origin;
        Some(Bounds::from_corners(origin + a, origin + point(b.x.max(a.x), a.y + layout.line_height)))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let ix = self.index_for_position(point);
        Some(self.offset_to_utf16(ix))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct Prepaint {
    paragraphs: Rc<[(usize, Pixels, WrappedLine)]>,
    cursor: Option<PaintQuad>,
    selections: Vec<PaintQuad>,
}

fn floor_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn clamped_style_range(text: &str, range: &Range<usize>) -> Option<Range<usize>> {
    if range.start >= range.end || range.start >= text.len() {
        return None;
    }
    let start = floor_char_boundary(text, range.start);
    let mut end = range.end.min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    (start < end).then_some(start..end)
}

/// Resolves overlaps additively and emits sorted, complete UTF-8 runs. Later sorted spans
/// override color/background; boolean flags retain inherited styling and combine across spans.
fn styled_text_runs(text: &str, spans: &[TextStyleSpan], marked: Option<&Range<usize>>, base: TextRun) -> Vec<TextRun> {
    let mut spans: Vec<_> = spans
        .iter()
        .filter_map(|span| {
            let range = clamped_style_range(text, &span.range)?;
            Some(TextStyleSpan { range, ..span.clone() })
        })
        .collect();
    if let Some(range) = marked.and_then(|range| clamped_style_range(text, range)) {
        spans.push(TextStyleSpan { range, underline: true, ..Default::default() });
    }
    spans.sort_by_key(|span| (span.range.start, span.range.end));

    // End events precede starts at the same position, so adjacent spans never overlap.
    let mut events = Vec::with_capacity(spans.len() * 2);
    for (index, span) in spans.iter().enumerate() {
        events.push((span.range.start, true, index));
        events.push((span.range.end, false, index));
    }
    events.sort_unstable();
    let mut boundaries = vec![0, text.len()];
    boundaries.extend(events.iter().map(|event| event.0));
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut active = BTreeSet::new();
    let mut event_index = 0;
    let mut runs: Vec<TextRun> = Vec::new();
    for boundary in boundaries.windows(2) {
        let (start, end) = (boundary[0], boundary[1]);
        while let Some(&(position, is_start, index)) = events.get(event_index) {
            if position > start {
                break;
            }
            if is_start {
                active.insert(index);
            } else {
                active.remove(&index);
            }
            event_index += 1;
        }
        let mut run = TextRun { len: end - start, ..base.clone() };
        for &index in &active {
            let span = &spans[index];
            if let Some(weight) = span.weight {
                run.font.weight = weight;
            }
            if span.italic {
                run.font = run.font.italic();
            }
            if span.monospace {
                run.font.family = crate::editor::theme::MONO.into();
            }
            if let Some(color) = span.color {
                run.color = color;
            }
            if let Some(background) = span.bg {
                run.background_color = Some(background);
            }
            if span.underline {
                run.underline = Some(UnderlineStyle { thickness: px(1.), color: None, wavy: false });
            }
            if span.strikethrough {
                run.strikethrough = Some(StrikethroughStyle { thickness: px(1.), color: None });
            }
        }
        if active.iter().any(|&index| spans[index].bold) {
            run.font = run.font.bold();
        }
        if let Some(previous) = runs.last_mut()
            && previous.font == run.font
            && previous.color == run.color
            && previous.background_color == run.background_color
            && previous.underline == run.underline
            && previous.strikethrough == run.strikethrough
        {
            previous.len += run.len;
        } else {
            runs.push(run);
        }
    }
    runs
}

fn text_runs(input: &TextInput, text: &str, window: &Window) -> (Vec<TextRun>, Pixels) {
    let style = window.text_style();
    let color = if input.content.is_empty() { hsla(0., 0., 1., 0.45) } else { style.color };
    let run = TextRun {
        len: text.len(),
        font: style.font(),
        color,
        background_color: style.background_color,
        underline: style.underline,
        strikethrough: style.strikethrough,
    };
    let runs = if input.content.is_empty() {
        styled_text_runs(text, &[], None, run)
    } else {
        styled_text_runs(text, &input.style_spans, input.marked_range.as_ref(), run)
    };
    (runs, style.font_size.to_pixels(window.rem_size()))
}

fn shown_text(input: &TextInput) -> String {
    if input.content.is_empty() { input.placeholder.to_string() } else { input.display_text() }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let input = self.input.read(cx);
        let text: SharedString = shown_text(input).into();
        let (runs, font_size) = text_runs(input, &text, window);
        let multiline = input.multiline;
        let read_only = input.read_only;
        let submit_on_enter = input.submit_on_enter;
        let line_height = window.line_height();
        let min_lines = if multiline && !read_only && !submit_on_enter { 3.0 } else { 1.0 };
        let mut style = Style::default();
        if !read_only {
            style.size.width = relative(1.).into();
        }
        let id = window.request_measured_layout(style, move |known, available, window, _| {
            let avail = match available.width {
                AvailableSpace::Definite(w) => Some(w),
                _ => None,
            };
            let mut width = known.width.or(avail);
            if multiline && !read_only && width.is_none() {
                // Min/max-content probe: an editable wrapping field takes whatever width the
                // parent gives it, so it must never ask for its text's natural width (a long
                // URL would otherwise push the whole panel wider than the window).
                return size(px(0.), line_height * min_lines);
            }
            if read_only && known.width.is_none() {
                // Shrink to the text when it is narrower than the space available.
                let natural = window
                    .text_system()
                    .shape_text(text.clone(), font_size, &runs, None, None)
                    .map(|lines| lines.iter().fold(px(0.), |acc, l| acc.max(l.size(line_height).width)))
                    .unwrap_or(px(0.))
                    + px(2.);
                width = Some(avail.map_or(natural, |a| natural.min(a)));
            }
            let wrap = if multiline { width } else { None };
            let height = window
                .text_system()
                .shape_text(text.clone(), font_size, &runs, wrap, None)
                .map(|lines| lines.iter().fold(px(0.), |acc, l| acc + l.size(line_height).height))
                .unwrap_or(line_height);
            size(width.unwrap_or(px(100.)), height.max(line_height * min_lines))
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let input = self.input.read(cx);
        let text: SharedString = shown_text(input).into();
        let (runs, font_size) = text_runs(input, &text, window);
        let line_height = window.line_height();
        let wrap = input.multiline.then_some(bounds.size.width);
        let lines = window.text_system().shape_text(text.clone(), font_size, &runs, wrap, None).unwrap_or_default();

        let mut paragraphs = Vec::new();
        let mut start = 0;
        let mut y = px(0.);
        for line in lines {
            let len = line.len();
            let h = line.size(line_height).height;
            paragraphs.push((start, y, line));
            start += len + 1; // skip the '\n'
            y += h;
        }
        // Shared with the layout kept for hit testing: gpui's lines can't be copied.
        let paragraphs: Rc<[_]> = paragraphs.into();

        let selected = input.selected_range.clone();
        let cursor_ix = input.cursor_offset();
        let is_empty = input.content.is_empty();

        // A single-line field scrolls horizontally so the cursor stays inside the box.
        let scroll_x = match paragraphs.first() {
            Some((_, _, line)) if !input.multiline && !is_empty => {
                let caret = line.position_for_index(cursor_ix.min(line.len()), line_height).map_or(px(0.), |p| p.x);
                let text_w = line.size(line_height).width;
                single_line_scroll(input.scroll_x, caret, text_w, bounds.size.width)
            }
            _ => px(0.),
        };
        let origin = bounds.origin - point(scroll_x, px(0.));

        // Store the layout so position helpers work during prepaint and for hit testing.
        let paras_for_state = paragraphs.clone();
        self.input.update(cx, |input, _| {
            input.scroll_x = scroll_x;
            input.layout = Some(Layout { origin, line_height, paragraphs: paras_for_state });
        });
        let input = self.input.read(cx);

        let mut selections = Vec::new();
        let mut cursor = None;
        if selected.is_empty() {
            let p = if is_empty { Some(point(px(0.), px(0.))) } else { input.position_for_index(cursor_ix) };
            if let Some(p) = p {
                cursor = Some(fill(Bounds::new(origin + p, size(px(2.), line_height)), rgb(0xe38464)));
            }
        } else if let (Some(a), Some(b)) =
            (input.position_for_index(selected.start), input.position_for_index(selected.end))
        {
            let color = rgba(0xe3846455);
            let row = |x0: Pixels, x1: Pixels, y: Pixels| {
                fill(
                    Bounds::from_corners(origin + point(x0, y), origin + point(x1.max(x0 + px(4.)), y + line_height)),
                    color,
                )
            };
            if a.y == b.y {
                selections.push(row(a.x, b.x, a.y));
            } else {
                selections.push(row(a.x, bounds.size.width, a.y));
                let mut y = a.y + line_height;
                while y < b.y {
                    selections.push(row(px(0.), bounds.size.width, y));
                    y += line_height;
                }
                selections.push(row(px(0.), b.x, b.y));
            }
        }

        if input.reveal_caret {
            let parent =
                input.scroll_parent.clone().filter(|_| !input.read_only && input.focus_handle.is_focused(window));
            let caret = if is_empty { Some(point(px(0.), px(0.))) } else { input.position_for_index(cursor_ix) };
            self.input.update(cx, |input, _| input.reveal_caret = false);
            if let (Some(handle), Some(p)) = (parent, caret) {
                // The container laid itself out (bounds, offset, max offset) just before its
                // children, so these are this frame's numbers.
                let view = handle.bounds();
                let offset = handle.offset();
                let top = origin.y + p.y - view.top();
                if let Some(y) =
                    caret_reveal_offset(offset.y, top, top + line_height, view.size.height, handle.max_offset().y)
                {
                    handle.set_offset(point(offset.x, y));
                    // This frame is already placed; draw the next one at the new offset.
                    window.defer(cx, |window, _| window.refresh());
                }
            }
        }

        Prepaint { paragraphs, cursor, selections }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        let read_only = self.input.read(cx).read_only;
        let group = self.input.read(cx).group.clone();
        let focused = match &group {
            Some(group) => {
                group.painted(self.input.entity_id(), bounds.intersect(&window.content_mask().bounds));
                group.is_focused(window)
            }
            None => focus_handle.is_focused(window),
        };
        // Since gpui 0.3, Windows ends a composition when focus leaves the text and hands its
        // result to whatever has focus then: keep what was composed here instead.
        if !focused && self.input.read(cx).marked_range.is_some() {
            self.input.update(cx, |input, cx| {
                input.end_composition();
                cx.notify();
            });
        }
        window.handle_input(&focus_handle, ElementInputHandler::new(bounds, self.input.clone()), cx);
        if read_only && !self.input.read(cx).links.targets.is_empty() {
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    let input = input.clone();
                    // Cleanup runs after on_click, even when release happened outside this text.
                    cx.defer(move |cx| input.update(cx, |input, cx| input.clear_link_press(cx)));
                }
            });
        }
        if self.input.read(cx).is_selecting {
            // Element mouse-move handlers only run while hovered. Keep extending the selection
            // when a drag leaves the text, and consume its release before a card can toggle.
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && input.read(cx).is_selecting {
                    input.update(cx, |input, cx| {
                        input.on_mouse_move(event, window, cx);
                        cx.stop_propagation();
                    });
                }
            });
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    input.update(cx, |input, cx| input.on_mouse_up(event, window, cx));
                }
            });
        }
        let origin = self.input.read(cx).layout.as_ref().map_or(bounds.origin, |l| l.origin);
        // Clip to the element (plus room for the caret at the right edge) so scrolled or
        // over-long text never paints outside the box.
        let mut clip = bounds;
        clip.size.width += px(2.);
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            let line_height = window.line_height();
            for (_, y, line) in prepaint.paragraphs.iter() {
                line.paint_background(
                    origin + point(px(0.), *y),
                    line_height,
                    TextAlign::Left,
                    Some(bounds),
                    window,
                    cx,
                )
                .ok();
            }
            // A read-only text keeps its selection only while it has focus.
            if focused || !read_only {
                for q in prepaint.selections.drain(..) {
                    window.paint_quad(q);
                }
            }
            for (_, y, line) in prepaint.paragraphs.iter() {
                line.paint(origin + point(px(0.), *y), line_height, TextAlign::Left, Some(bounds), window, cx).ok();
            }
            if focused
                && !read_only
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn_link_revision = self.link_revision;
        let focused = self.focus_handle.is_focused(window);
        let hovered = self.link_at_position(window.mouse_position()).map(|link| link.url);
        let tip = hovered.clone().filter(|_| {
            self.links.pressed.is_none()
                && !self.is_selecting
                && !self.group.as_ref().is_some_and(select::TextGroup::is_dragging)
        });
        div()
            // A destination-only update must discard GPUI's cached tooltip and mouse-down state.
            .id(("text-input", self.link_revision))
            .key_context("TextInput")
            .when(self.group.is_none(), |d| d.track_focus(&self.focus_handle(cx)))
            .cursor(if hovered.is_some() { CursorStyle::PointingHand } else { CursorStyle::IBeam })
            .when_some(tip, |d, url| d.tooltip(crate::editor::link_tooltip(link_tooltip_text(&url))))
            .on_action(cx.listener(Self::unless_composing(Self::backspace)))
            .on_action(cx.listener(Self::unless_composing(Self::delete)))
            .on_action(cx.listener(Self::unless_composing(Self::left)))
            .on_action(cx.listener(Self::unless_composing(Self::right)))
            .on_action(cx.listener(Self::unless_composing(Self::up)))
            .on_action(cx.listener(Self::unless_composing(Self::down)))
            .on_action(cx.listener(Self::unless_composing(Self::select_left)))
            .on_action(cx.listener(Self::unless_composing(Self::select_right)))
            .on_action(cx.listener(Self::unless_composing(Self::select_up)))
            .on_action(cx.listener(Self::unless_composing(Self::select_down)))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::unless_composing(Self::home)))
            .on_action(cx.listener(Self::unless_composing(Self::end)))
            .on_action(cx.listener(Self::unless_composing(Self::select_home)))
            .on_action(cx.listener(Self::unless_composing(Self::select_end)))
            .on_action(cx.listener(Self::unless_composing(Self::word_left)))
            .on_action(cx.listener(Self::unless_composing(Self::word_right)))
            .on_action(cx.listener(Self::unless_composing(Self::select_word_left)))
            .on_action(cx.listener(Self::unless_composing(Self::select_word_right)))
            .on_action(cx.listener(Self::unless_composing(Self::delete_word_left)))
            .on_action(cx.listener(Self::unless_composing(Self::delete_to_line_start)))
            .on_action(cx.listener(Self::unless_composing(Self::delete_word_right)))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::shift_newline))
            .on_action(cx.listener(Self::submit_secondary))
            .on_action(cx.listener(Self::escape))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .when(self.read_only, |d| d.on_click(cx.listener(Self::on_link_click)))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .when(!self.read_only, |d| d.line_height(relative(1.45)))
            .when(!self.bare, |d| {
                d.px_3().py_2().rounded_lg().bg(rgb(0x1b1a18)).border_1().border_color(if focused {
                    rgb(0xe38464)
                } else {
                    rgb(0x464440)
                })
            })
            .when(!self.bare, |d| d.text_sm().text_color(rgb(0xf4f1eb)))
            .child(TextElement { input: cx.entity() })
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// New horizontal scroll for a single-line field: the smallest change from `scroll` that keeps
/// the 2px caret at `caret` inside a `view`-wide box, never scrolling past the text's end.
fn single_line_scroll(scroll: Pixels, caret: Pixels, text_w: Pixels, view: Pixels) -> Pixels {
    let caret_w = px(2.);
    let mut s = scroll;
    if caret + caret_w - s > view {
        s = caret + caret_w - view;
    }
    if caret < s {
        s = caret;
    }
    let max = (text_w + caret_w - view).max(px(0.));
    s.min(max).max(px(0.))
}

/// New vertical scroll offset that brings the caret line fully into a scrolled viewport, or `None`
/// when it is already visible. Offsets follow GPUI: 0 at the top, negative further down, never
/// below `-max_scroll`. `caret_top`/`caret_bottom` are measured from the viewport's top edge as
/// currently scrolled. Moves only as far as needed: the caret line ends up just inside the top or
/// bottom edge (the top edge when the line is taller than the viewport).
fn caret_reveal_offset(
    offset: Pixels,
    caret_top: Pixels,
    caret_bottom: Pixels,
    view_h: Pixels,
    max_scroll: Pixels,
) -> Option<Pixels> {
    if view_h <= px(0.) {
        return None;
    }
    let shift = if caret_top < px(0.) || caret_bottom - caret_top > view_h {
        -caret_top
    } else if caret_bottom > view_h {
        view_h - caret_bottom
    } else {
        return None;
    };
    let target = (offset + shift).min(px(0.)).max(-max_scroll.max(px(0.)));
    (target != offset).then_some(target)
}

fn offset_from_utf16_str(s: &str, offset: usize) -> usize {
    let mut utf8_offset = 0;
    let mut utf16_count = 0;
    for ch in s.chars() {
        if utf16_count >= offset {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_offset += ch.len_utf8();
    }
    utf8_offset
}

#[cfg(test)]
mod tests {
    use super::{
        COALESCE_WINDOW, CharClass, ClipboardPaste, EditHistory, EditKind, EditSnapshot, EnterKey, MAX_UNDO_HISTORY,
        SecondaryEnter, TextStyleSpan, apply_history_edit, caret_reveal_offset, char_class, clipboard_paste_content,
        edit_key_acts, enter_key, escape_passes_on, next_word_boundary, offset_from_utf16_str, prev_word_boundary,
        redo_history, secondary_enter, single_line_scroll, styled_text_runs, undo_history,
    };
    use gpui::{ClipboardEntry, FontStyle, FontWeight, Image, ImageFormat, TextRun, font, px, rgb};
    use std::ops::Range;
    use std::time::{Duration, Instant};

    #[test]
    fn link_clicks_require_one_unshifted_click_without_a_drag() {
        let url = Some("https://a.com/");
        assert!(super::opens_link(url, url, false, 1, false, 0.));
        assert!(super::opens_link(url, url, false, 1, false, 3.));
        assert!(super::opens_link(url, url, false, 1, false, 4.));
        assert!(!super::opens_link(url, url, false, 1, true, 0.));
        assert!(!super::opens_link(url, url, false, 1, false, 5.));
        assert!(!super::opens_link(url, url, true, 1, false, 0.));
        assert!(!super::opens_link(url, url, false, 2, false, 0.));
        assert!(!super::opens_link(url, Some("https://b.com/"), false, 1, false, 0.));
        assert!(!super::opens_link(None, None, false, 1, false, 0.));
        assert!(!super::opens_link(url, None, false, 1, false, 0.));
    }

    #[test]
    fn replacing_only_link_destinations_changes_the_link_state() {
        let mut links = super::LinkState::default();
        let target = |url: &str| super::TextLink { range: 0..5, url: url.to_string().into() };
        assert!(links.replace(vec![target("https://a.com/")]));
        assert!(!links.replace(vec![target("https://a.com/")]));
        assert!(links.replace(vec![target("https://b.com/")]));
        assert_eq!(links.at_index(2).unwrap().url.as_ref(), "https://b.com/");
        assert!(super::opens_link(Some("https://b.com/"), Some(&links.at_index(2).unwrap().url), false, 1, false, 0.));
    }

    #[test]
    fn link_tooltips_limit_characters_without_splitting_utf8() {
        assert_eq!(super::link_tooltip_text("https://a.com/"), "https://a.com/");
        let text = "한".repeat(301);
        assert_eq!(super::link_tooltip_text(&text), format!("{}…", "한".repeat(300)));
    }

    #[test]
    fn link_tooltips_refresh_on_idle_hover_changes_but_not_while_pressed() {
        let mut hovered = None;
        let mut revision = 0;
        let a = Some("https://a.com/".into());
        let b = Some("https://b.com/".into());
        assert!(super::track_link_hover(&mut hovered, &mut revision, a.clone(), false));
        assert_eq!(revision, 1);
        assert!(!super::track_link_hover(&mut hovered, &mut revision, a, false));
        assert!(super::track_link_hover(&mut hovered, &mut revision, b.clone(), false));
        assert_eq!(hovered, b);
        assert_eq!(revision, 2);
        assert!(super::track_link_hover(&mut hovered, &mut revision, None, true));
        assert_eq!(revision, 2);
        assert!(super::track_link_hover(&mut hovered, &mut revision, b, true));
        assert_eq!(revision, 2);
        assert!(super::track_link_hover(&mut hovered, &mut revision, None, false));
        assert_eq!(revision, 3);
    }

    #[test]
    fn link_press_discards_only_hover_revisions_not_yet_drawn() {
        for mut hovered in [None, Some("https://a.com/".into())] {
            let mut revision = 7;
            let drawn = revision;
            let next = Some("https://b.com/".into());
            assert!(super::track_link_hover(&mut hovered, &mut revision, next.clone(), false));
            assert_ne!(revision, drawn);
            super::restore_drawn_link_revision(&mut revision, drawn);
            assert_eq!(("text-input", revision), ("text-input", drawn));
            assert_eq!(hovered, next);
        }
    }

    #[test]
    fn link_press_keeps_the_revision_of_an_already_drawn_tooltip() {
        let mut hovered = Some("https://a.com/".into());
        let mut revision = 7;
        assert!(super::track_link_hover(&mut hovered, &mut revision, Some("https://b.com/".into()), false));
        let drawn = revision;
        super::restore_drawn_link_revision(&mut revision, drawn);
        assert_eq!(revision, 8);
    }

    #[test]
    fn clipboard_chat_paste_prefers_all_images_over_mixed_text() {
        let first = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        let second = Image::from_bytes(ImageFormat::Jpeg, vec![4, 5, 6]);
        let entries = vec![
            ClipboardEntry::from("alternate text".to_string()),
            ClipboardEntry::Image(first.clone()),
            ClipboardEntry::Image(second.clone()),
        ];
        assert_eq!(
            clipboard_paste_content(&entries, false, true, false),
            Some(ClipboardPaste::Images(vec![first.clone(), second])),
        );
        assert_eq!(
            clipboard_paste_content(&[ClipboardEntry::Image(first.clone())], false, true, false),
            Some(ClipboardPaste::Images(vec![first])),
        );
        assert_eq!(
            clipboard_paste_content(&entries, false, false, false),
            Some(ClipboardPaste::Text("alternate text".to_string())),
        );
        // Cells copied from Excel on Windows: their text, not a picture of them.
        let bitmap = Image::from_bytes(ImageFormat::Bmp, vec![7, 8, 9]);
        let cells = vec![ClipboardEntry::from("a\tb".to_string()), ClipboardEntry::Image(bitmap.clone())];
        assert_eq!(clipboard_paste_content(&cells, false, true, false), Some(ClipboardPaste::Text("a\tb".to_string())));
        // A screenshot is a bitmap alone.
        assert_eq!(
            clipboard_paste_content(&[ClipboardEntry::Image(bitmap.clone())], false, true, false),
            Some(ClipboardPaste::Images(vec![bitmap])),
        );
    }

    #[test]
    fn macos_copied_files_ignore_only_their_alternate_text() {
        // GPUI macOS pasteboard.rs::test_read_multiple_external_paths returns
        // [ExternalPaths(paths), String(paths.join("\n"))], including names with spaces.
        let paths = vec![std::path::PathBuf::from("/some file with spaces.txt"), "/image.png".into()];
        let files = ClipboardEntry::ExternalPaths(gpui::ExternalPaths(paths.clone().into()));
        for text in [
            "/some file with spaces.txt\n/image.png",
            "  /some   file with spaces.txt \r\n /image.png  ",
            "some file with spaces.txt\nimage.png",
            "file:///some%20file%20with%20spaces.txt\nfile:///image.png",
            "file://localhost/some%20file%20with%20spaces.txt\nfile:///image.png",
            "file:///some file with spaces.txt\n/image.png",
            "  ",
        ] {
            assert!(super::clipboard_text_is_file_list(text, &paths), "{text:?}");
            let entries = [files.clone(), ClipboardEntry::from(text.to_owned())];
            assert_eq!(
                clipboard_paste_content(&entries, false, true, true),
                Some(ClipboardPaste::Files(paths.clone()))
            );
            assert_eq!(
                clipboard_paste_content(&entries, false, true, false),
                Some(ClipboardPaste::Text(text.to_owned()))
            );
            assert_eq!(clipboard_paste_content(&entries, true, true, true), None);
        }
        for text in [
            "please read /some file with spaces.txt\n/image.png",
            "/some file with spaces.txt",
            "notes",
            "/image.png other text",
        ] {
            assert!(!super::clipboard_text_is_file_list(text, &paths));
            assert_eq!(
                clipboard_paste_content(&[files.clone(), ClipboardEntry::from(text.to_owned())], false, true, true),
                Some(ClipboardPaste::Text(text.to_owned()))
            );
        }
        let korean = vec![std::path::PathBuf::from("/메모 한글.txt")];
        assert!(super::clipboard_text_is_file_list("file:///%EB%A9%94%EB%AA%A8%20%ED%95%9C%EA%B8%80.txt", &korean));
        assert!(!super::clipboard_text_is_file_list("", &[]));

        // qa: macOS may give the name's Hangul decomposed (NFD) in the text and composed (NFC) in
        // the path, or the other way; as a path or in a URL, it is the same file.
        let nfc = "메모 한글.txt";
        let nfd: String = nfc
            .chars()
            .flat_map(|c| {
                let s = c as u32;
                if (0xAC00..=0xD7A3).contains(&s) {
                    let i = s - 0xAC00;
                    let t = i % 28;
                    let mut jamo = vec![
                        char::from_u32(0x1100 + i / 588).unwrap(),
                        char::from_u32(0x1161 + (i % 588) / 28).unwrap(),
                    ];
                    if t > 0 {
                        jamo.push(char::from_u32(0x11A7 + t).unwrap());
                    }
                    jamo
                } else {
                    vec![c]
                }
            })
            .collect();
        assert_ne!(nfd, nfc);
        let encoded =
            |s: &str| {
                s.bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b == b'.' {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect::<String>()
            };
        for (path, text) in [
            (format!("/{nfc}"), format!("/{nfd}")),
            (format!("/{nfd}"), format!("/{nfc}")),
            (format!("/{nfc}"), format!("file:///{}", encoded(&nfd))),
            (format!("/{nfd}"), format!("file:///{}", encoded(nfc))),
        ] {
            let paths = vec![std::path::PathBuf::from(&path)];
            assert!(super::clipboard_text_is_file_list(&text, &paths), "{text:?}");
            assert!(!super::clipboard_text_is_file_list(&format!("읽어 줘 {text}"), &paths));
        }
    }

    #[test]
    fn copied_files_paste_as_their_paths() {
        let files = ClipboardEntry::ExternalPaths(gpui::ExternalPaths(vec!["C:\\a.txt".into()].into()));
        for chat in [false, true] {
            assert_eq!(
                clipboard_paste_content(std::slice::from_ref(&files), false, chat, false),
                Some(ClipboardPaste::Text("C:\\a.txt".to_string())),
            );
        }
        let with_text = [ClipboardEntry::from("name".to_string()), files.clone()];
        assert_eq!(
            clipboard_paste_content(&with_text, false, false, false),
            Some(ClipboardPaste::Text("name".to_string()))
        );
        // D4: the chat composer takes copied files as attachments; with text too, the text goes.
        let two = ClipboardEntry::ExternalPaths(gpui::ExternalPaths(vec!["/a.txt".into(), "/b dir".into()].into()));
        assert_eq!(
            clipboard_paste_content(std::slice::from_ref(&two), false, true, true),
            Some(ClipboardPaste::Files(vec!["/a.txt".into(), "/b dir".into()])),
        );
        assert_eq!(
            clipboard_paste_content(&with_text, false, true, true),
            Some(ClipboardPaste::Text("name".to_string()))
        );
        // Another input (a working-folder field) still gets the path as text.
        assert_eq!(
            clipboard_paste_content(std::slice::from_ref(&files), false, false, false),
            Some(ClipboardPaste::Text("C:\\a.txt".to_string())),
        );
        assert_eq!(clipboard_paste_content(std::slice::from_ref(&files), true, true, true), None, "read-only");
    }

    #[test]
    fn clipboard_paste_retains_plain_text_and_blocks_read_only_inputs() {
        let entries = vec![ClipboardEntry::from("한글\r\n".to_string()), ClipboardEntry::from("second".to_string())];
        for chat in [false, true] {
            assert_eq!(
                clipboard_paste_content(&entries, false, chat, false),
                Some(ClipboardPaste::Text("한글\r\nsecond".to_string())),
            );
            assert_eq!(clipboard_paste_content(&entries, true, chat, true), None);
            assert_eq!(clipboard_paste_content(&[ClipboardEntry::Image(Image::empty())], true, chat, true), None,);
        }
        assert_eq!(clipboard_paste_content(&[ClipboardEntry::Image(Image::empty())], false, false, false), None,);
        assert_eq!(clipboard_paste_content(&[], false, true, false), None);
    }

    fn base_run() -> TextRun {
        TextRun {
            len: 0,
            font: font("Test Sans"),
            color: rgb(0xffffff).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    }

    fn assert_complete_utf8_runs(text: &str, runs: &[TextRun]) {
        let mut offset = 0;
        for run in runs {
            assert!(run.len > 0);
            offset += run.len;
            assert!(text.is_char_boundary(offset));
        }
        assert_eq!(offset, text.len());
    }

    #[test]
    fn rich_text_sorts_and_merges_adjacent_spans() {
        let text = "abcdef";
        let spans = vec![
            TextStyleSpan { range: 3..5, bold: true, ..Default::default() },
            TextStyleSpan { range: 1..3, bold: true, ..Default::default() },
        ];
        let runs = styled_text_runs(text, &spans, None, base_run());
        assert_complete_utf8_runs(text, &runs);
        assert_eq!(runs.iter().map(|run| run.len).collect::<Vec<_>>(), vec![1, 4, 1]);
        assert_eq!(runs[0].font.weight, FontWeight::NORMAL);
        assert_eq!(runs[1].font.weight, FontWeight::BOLD);
        assert_eq!(runs[2].font.weight, FontWeight::NORMAL);
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges)] // A backwards span is part of what is being tested.
    fn rich_text_clamps_korean_and_emoji_ranges_to_utf8_boundaries() {
        let text = "한글🙂ab";
        let spans = vec![
            TextStyleSpan { range: 1..5, bold: true, ..Default::default() },
            TextStyleSpan { range: 7..9, italic: true, ..Default::default() },
            TextStyleSpan { range: 10..usize::MAX, monospace: true, ..Default::default() },
            TextStyleSpan { range: 20..usize::MAX, underline: true, ..Default::default() },
            TextStyleSpan { range: 6..6, strikethrough: true, ..Default::default() },
            TextStyleSpan { range: 5..1, strikethrough: true, ..Default::default() },
        ];
        let runs = styled_text_runs(text, &spans, None, base_run());
        assert_complete_utf8_runs(text, &runs);
        assert_eq!(runs.iter().map(|run| run.len).collect::<Vec<_>>(), vec![6, 4, 2]);
        assert_eq!(runs[0].font.weight, FontWeight::BOLD);
        assert_eq!(runs[1].font.style, FontStyle::Italic);
        assert_eq!(runs[2].font.family.as_ref(), crate::editor::theme::MONO);
        assert!(runs.iter().all(|run| run.underline.is_none() && run.strikethrough.is_none()));
    }

    #[test]
    fn rich_text_combines_overlapping_styles_and_keeps_unstyled_gaps() {
        let text = "abcdef";
        let color = rgb(0x4488ff).into();
        let background = rgb(0x112233).into();
        let spans = vec![
            TextStyleSpan { range: 1..5, bold: true, ..Default::default() },
            TextStyleSpan {
                range: 2..4,
                italic: true,
                monospace: true,
                color: Some(color),
                bg: Some(background),
                underline: true,
                strikethrough: true,
                ..Default::default()
            },
        ];
        let runs = styled_text_runs(text, &spans, None, base_run());
        assert_complete_utf8_runs(text, &runs);
        assert_eq!(runs.iter().map(|run| run.len).collect::<Vec<_>>(), vec![1, 1, 2, 1, 1]);
        let decorated = &runs[2];
        assert_eq!(decorated.font.weight, FontWeight::BOLD);
        assert_eq!(decorated.font.style, FontStyle::Italic);
        assert_eq!(decorated.font.family.as_ref(), crate::editor::theme::MONO);
        assert_eq!(decorated.color, color);
        assert_eq!(decorated.background_color, Some(background));
        assert!(decorated.underline.is_some());
        assert!(decorated.strikethrough.is_some());
        assert_eq!(runs[0], TextRun { len: 1, ..base_run() });
        assert_eq!(runs[4], TextRun { len: 1, ..base_run() });
    }

    #[test]
    fn search_highlighting_keeps_link_ranges_and_underlines() {
        let text = "https://a.com/";
        let mut links = super::LinkState::default();
        let target = super::TextLink { range: 0..text.len(), url: text.into() };
        links.replace(vec![target.clone()]);
        let spans = vec![
            TextStyleSpan { range: target.range.clone(), underline: true, ..Default::default() },
            TextStyleSpan {
                range: 8..9,
                color: Some(rgb(0xffffff).into()),
                bg: Some(rgb(0xffbb33).into()),
                ..Default::default()
            },
        ];
        let runs = styled_text_runs(text, &spans, None, base_run());
        assert!(runs.iter().all(|run| run.underline.is_some()));
        assert_eq!(links.targets, vec![target]);
    }

    #[test]
    fn rich_text_marked_range_preserves_rich_and_inherited_styles() {
        let text = "a한b";
        let base = TextRun { font: font("Inherited").italic(), ..base_run() };
        let spans = vec![TextStyleSpan { range: 0..text.len(), bold: true, ..Default::default() }];
        let runs = styled_text_runs(text, &spans, Some(&(2..3)), base);
        assert_complete_utf8_runs(text, &runs);
        assert_eq!(runs.iter().map(|run| run.len).collect::<Vec<_>>(), vec![1, 3, 1]);
        assert!(runs.iter().all(|run| run.font.weight == FontWeight::BOLD));
        assert!(runs.iter().all(|run| run.font.style == FontStyle::Italic));
        assert!(runs[0].underline.is_none());
        assert!(runs[1].underline.is_some());
        assert!(runs[2].underline.is_none());
        assert!(styled_text_runs("", &spans, Some(&(0..usize::MAX)), base_run()).is_empty());
    }

    #[test]
    fn rich_text_preserves_medium_weight_and_bold_overlap() {
        let text = "abcd";
        let spans = vec![
            TextStyleSpan { range: 0..2, bold: true, ..Default::default() },
            TextStyleSpan { range: 1..4, weight: Some(FontWeight::MEDIUM), ..Default::default() },
        ];
        let runs = styled_text_runs(text, &spans, None, base_run());
        assert_complete_utf8_runs(text, &runs);
        assert_eq!(runs.iter().map(|run| run.len).collect::<Vec<_>>(), vec![2, 2]);
        assert_eq!(runs[0].font.weight, FontWeight::BOLD);
        assert_eq!(runs[1].font.weight, FontWeight::MEDIUM);
    }

    /// Repeatedly applies `step` from `start` and returns every stop until it stalls.
    fn stops(s: &str, start: usize, step: fn(&str, usize) -> usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = start;
        loop {
            let next = step(s, at);
            if next == at {
                return out;
            }
            out.push(next);
            at = next;
        }
    }

    #[test]
    fn char_classes() {
        assert_eq!(char_class("a"), CharClass::Word);
        assert_eq!(char_class("7"), CharClass::Word);
        assert_eq!(char_class("_"), CharClass::Word);
        assert_eq!(char_class("한"), CharClass::Cjk);
        assert_eq!(char_class("ㄱ"), CharClass::Cjk);
        assert_eq!(char_class("漢"), CharClass::Cjk);
        assert_eq!(char_class(" "), CharClass::Space);
        assert_eq!(char_class("\t"), CharClass::Space);
        assert_eq!(char_class("\n"), CharClass::Newline);
        assert_eq!(char_class("."), CharClass::Punct);
        assert_eq!(char_class("😀"), CharClass::Punct);
    }

    #[test]
    fn word_boundaries_latin() {
        let s = "hello world";
        assert_eq!(stops(s, s.len(), prev_word_boundary), vec![6, 0]);
        assert_eq!(stops(s, 0, next_word_boundary), vec![5, 11]);
        // Trailing spaces are swallowed together with the word before them.
        assert_eq!(prev_word_boundary("abc   ", 6), 0);
        assert_eq!(next_word_boundary("   abc", 0), 6);
    }

    #[test]
    fn word_boundaries_korean_and_mixed() {
        let s = "안녕하세요 반가워요";
        assert_eq!(stops(s, s.len(), prev_word_boundary), vec!["안녕하세요 ".len(), 0]);
        assert_eq!(stops(s, 0, next_word_boundary), vec!["안녕하세요".len(), s.len()]);
        // Hangul and Latin are separate runs: the particle goes first.
        let s = "README를 읽어";
        assert_eq!(stops(s, s.len(), prev_word_boundary), vec!["README를 ".len(), 6, 0]);
        assert_eq!(stops(s, 0, next_word_boundary), vec![6, "README를".len(), s.len()]);
        // Digits stay with Latin letters.
        assert_eq!(prev_word_boundary("v2alpha3", 8), 0);
    }

    #[test]
    fn word_boundaries_punctuation() {
        let s = "foo.bar()";
        assert_eq!(stops(s, s.len(), prev_word_boundary), vec![7, 4, 3, 0]);
        assert_eq!(stops(s, 0, next_word_boundary), vec![3, 4, 7, 9]);
        let url = "https://x.io";
        assert_eq!(stops(url, url.len(), prev_word_boundary), vec![10, 9, 8, 5, 0]);
    }

    #[test]
    fn word_boundaries_newlines_and_edges() {
        let s = "ab\ncd";
        assert_eq!(stops(s, s.len(), prev_word_boundary), vec![3, 2, 0]);
        assert_eq!(stops(s, 0, next_word_boundary), vec![2, 3, 5]);
        // Spaces before a line break stop at the break instead of crossing it.
        assert_eq!(prev_word_boundary("ab\n  ", 5), 3);
        assert_eq!(next_word_boundary("  \nab", 0), 2);
        assert_eq!(prev_word_boundary("", 0), 0);
        assert_eq!(next_word_boundary("abc", 3), 3);
        assert_eq!(prev_word_boundary("abc", 99), 0);
        // Emoji are single graphemes and never split.
        let s = "a😀😀b";
        assert_eq!(stops(s, s.len(), prev_word_boundary), vec![9, 1, 0]);
    }

    #[test]
    fn single_line_scroll_follows_caret() {
        let (text, view) = (px(500.), px(100.));
        // Caret visible: keep the scroll.
        assert_eq!(single_line_scroll(px(0.), px(50.), text, view), px(0.));
        // Caret past the right edge: scroll just enough.
        assert_eq!(single_line_scroll(px(0.), px(150.), text, view), px(52.));
        // Caret before the left edge: scroll back to it.
        assert_eq!(single_line_scroll(px(200.), px(120.), text, view), px(120.));
        // Never past the end of the text, never negative.
        assert_eq!(single_line_scroll(px(450.), px(500.), text, view), px(402.));
        assert_eq!(single_line_scroll(px(80.), px(10.), px(40.), view), px(0.));
    }

    #[test]
    fn caret_reveal_scrolls_just_enough_to_show_the_caret_line() {
        // A 140px viewport over 340px of text (so up to 200px of scroll), 20px lines.
        let (view, max) = (px(140.), px(200.));
        let reveal = |offset: f32, top: f32| caret_reveal_offset(px(offset), px(top), px(top + 20.), view, max);
        // Caret line below the view (Enter, a wrapped line, a paste, ↓): its bottom meets the bottom edge.
        assert_eq!(reveal(0., 140.), Some(px(-20.)));
        assert_eq!(reveal(-20., 300.), Some(px(-200.)));
        // Caret line above the view (typing after scrolling away, ↑, Home): its top meets the top edge.
        assert_eq!(reveal(-100., -40.), Some(px(-60.)));
        assert_eq!(reveal(-100., -100.), Some(px(0.)));
        // Partly hidden lines count as hidden.
        assert_eq!(reveal(-50., 130.), Some(px(-60.)));
        assert_eq!(reveal(-50., -5.), Some(px(-45.)));
        // Already visible, edges included: leave the scroll alone.
        assert_eq!(reveal(-50., 60.), None);
        assert_eq!(reveal(-50., 0.), None);
        assert_eq!(reveal(-50., 120.), None);
        // Never past the end of the content.
        assert_eq!(reveal(-190., 160.), Some(px(-200.)));
    }

    #[test]
    fn caret_reveal_leaves_short_content_and_follows_viewport_size() {
        // Content shorter than the view: nothing to scroll.
        assert_eq!(caret_reveal_offset(px(0.), px(40.), px(60.), px(140.), px(0.)), None);
        assert_eq!(caret_reveal_offset(px(0.), px(140.), px(160.), px(140.), px(0.)), None);
        // The same caret line fits a 140px view but not an 80px one.
        assert_eq!(caret_reveal_offset(px(0.), px(100.), px(120.), px(140.), px(200.)), None);
        assert_eq!(caret_reveal_offset(px(0.), px(100.), px(120.), px(80.), px(200.)), Some(px(-40.)));
        // A line taller than the view shows its top.
        assert_eq!(caret_reveal_offset(px(0.), px(5.), px(25.), px(10.), px(200.)), Some(px(-5.)));
        // A container that has not been laid out yet is left alone.
        assert_eq!(caret_reveal_offset(px(0.), px(100.), px(120.), px(0.), px(200.)), None);
    }

    #[test]
    fn utf16_offsets_handle_korean_and_emoji() {
        let s = "한글a😀b";
        // '한'(1 u16, 3 u8), '글'(1 u16, 3 u8), 'a'(1 u16, 1 u8), '😀'(2 u16, 4 u8), 'b'(1 u16, 1 u8)
        assert_eq!(offset_from_utf16_str(s, 0), 0);
        assert_eq!(offset_from_utf16_str(s, 1), 3);
        assert_eq!(offset_from_utf16_str(s, 2), 6);
        assert_eq!(offset_from_utf16_str(s, 3), 7);
        assert_eq!(offset_from_utf16_str(s, 5), 11);
        assert_eq!(offset_from_utf16_str(s, 6), 12);
        assert_eq!(offset_from_utf16_str(s, 99), s.len());
    }

    struct TestEditor {
        content: String,
        sel: Range<usize>,
        rev: bool,
        marked: Option<Range<usize>>,
        history: EditHistory,
        now: Instant,
    }

    impl TestEditor {
        fn new(initial: &str) -> Self {
            let len = initial.len();
            Self {
                content: initial.to_string(),
                sel: len..len,
                rev: false,
                marked: None,
                history: EditHistory::default(),
                now: Instant::now(),
            }
        }

        fn advance(&mut self, d: Duration) {
            self.now += d;
        }

        fn edit(&mut self, range: Range<usize>, text: &str, kind: EditKind) -> bool {
            let before_sel = self.sel.clone();
            let before_rev = self.rev;
            apply_history_edit(
                &mut self.content,
                &mut self.sel,
                &mut self.rev,
                &mut self.marked,
                &mut self.history,
                range,
                text,
                kind,
                before_sel,
                before_rev,
                self.now,
            )
        }

        fn type_str(&mut self, s: &str, step: Duration) {
            for ch in s.chars() {
                self.advance(step);
                let mut buf = [0u8; 4];
                let t = ch.encode_utf8(&mut buf);
                let at = self.sel.clone();
                self.edit(at, t, EditKind::Insert);
            }
        }

        fn undo(&mut self) -> bool {
            undo_history(&mut self.content, &mut self.sel, &mut self.rev, &mut self.marked, &mut self.history)
        }

        fn redo(&mut self) -> bool {
            redo_history(&mut self.content, &mut self.sel, &mut self.rev, &mut self.marked, &mut self.history)
        }
    }

    #[test]
    fn undo_restores_select_all_delete_and_redo_reapplies() {
        let mut ed = TestEditor::new("길고 중요한 시스템 프롬프트");
        let full = 0..ed.content.len();
        ed.sel = full.clone();
        ed.history.break_group();
        assert!(ed.edit(full.clone(), "", EditKind::Atomic));
        assert_eq!(ed.content, "");
        assert_eq!(ed.sel, 0..0);

        assert!(ed.undo());
        assert_eq!(ed.content, "길고 중요한 시스템 프롬프트");
        assert_eq!(ed.sel, full);
        assert!(!ed.undo());

        assert!(ed.redo());
        assert_eq!(ed.content, "");
        assert!(!ed.redo());
    }

    #[test]
    fn consecutive_typing_groups_within_window_and_splits_on_pause_or_move() {
        let mut ed = TestEditor::new("");
        ed.type_str("hello", Duration::from_millis(80));
        assert_eq!(ed.content, "hello");
        // Pause longer than COALESCE_WINDOW starts a second undo group.
        ed.advance(COALESCE_WINDOW + Duration::from_millis(50));
        ed.type_str(" world", Duration::from_millis(80));
        assert_eq!(ed.content, "hello world");

        // Cursor movement breaks grouping even without a pause.
        ed.sel = 5..5;
        ed.history.break_group();
        ed.type_str(",", Duration::from_millis(50));
        assert_eq!(ed.content, "hello, world");

        assert!(ed.undo());
        assert_eq!(ed.content, "hello world");
        assert!(ed.undo());
        assert_eq!(ed.content, "hello");
        assert!(ed.undo());
        assert_eq!(ed.content, "");

        assert!(ed.redo());
        assert_eq!(ed.content, "hello");
        assert!(ed.redo());
        assert_eq!(ed.content, "hello world");
        assert!(ed.redo());
        assert_eq!(ed.content, "hello, world");
    }

    #[test]
    fn atomic_edits_and_new_edit_clears_redo() {
        let mut ed = TestEditor::new("");
        ed.type_str("ab", Duration::from_millis(50));
        // Paste is Atomic and does not coalesce with preceding typing.
        ed.advance(Duration::from_millis(50));
        let cur = ed.sel.clone();
        ed.edit(cur, "PASTE", EditKind::Atomic);
        // Typing right after paste starts a fresh group.
        ed.type_str("cd", Duration::from_millis(50));
        assert_eq!(ed.content, "abPASTEcd");

        assert!(ed.undo());
        assert_eq!(ed.content, "abPASTE");
        assert!(ed.undo());
        assert_eq!(ed.content, "ab");

        // A new edit after undo clears the redo stack.
        ed.type_str("!", Duration::from_millis(50));
        assert_eq!(ed.content, "ab!");
        assert!(!ed.redo());
    }

    #[test]
    fn consecutive_backspaces_and_forward_deletes_group_separately() {
        let mut ed = TestEditor::new("abcdef");
        // Three rapid backspaces from the end delete "def" as one group.
        for _ in 0..3 {
            ed.advance(Duration::from_millis(80));
            let end = ed.sel.end;
            ed.edit(end - 1..end, "", EditKind::DeleteBack);
        }
        assert_eq!(ed.content, "abc");

        // Move to start and forward-delete "ab" as one group.
        ed.sel = 0..0;
        ed.history.break_group();
        for _ in 0..2 {
            ed.advance(Duration::from_millis(80));
            ed.edit(0..1, "", EditKind::DeleteForward);
        }
        assert_eq!(ed.content, "c");

        assert!(ed.undo());
        assert_eq!(ed.content, "abc");
        assert_eq!(ed.sel, 0..0);
        assert!(ed.undo());
        assert_eq!(ed.content, "abcdef");
        assert_eq!(ed.sel, 6..6);
    }

    #[test]
    fn ime_composition_commits_cleanly_and_coalesces_korean_syllables() {
        let mut ed = TestEditor::new("");
        // Start composing "ㅎ" -> "하" -> "한", then commit "한".
        ed.history.begin_mark(EditSnapshot {
            content: ed.content.clone(),
            selected_range: ed.sel.clone(),
            selection_reversed: ed.rev,
        });
        ed.content = "한".to_string();
        ed.marked = Some(0..3);
        ed.sel = 3..3;
        ed.advance(Duration::from_millis(100));
        assert!(ed.edit(0..3, "한", EditKind::Insert));
        assert_eq!(ed.content, "한");
        assert!(ed.marked.is_none());

        // Immediately compose and commit "글" -> coalesces with "한".
        ed.history.begin_mark(EditSnapshot {
            content: ed.content.clone(),
            selected_range: ed.sel.clone(),
            selection_reversed: ed.rev,
        });
        ed.content = "한글".to_string();
        ed.marked = Some(3..6);
        ed.sel = 6..6;
        ed.advance(Duration::from_millis(100));
        assert!(ed.edit(3..6, "글", EditKind::Insert));
        assert_eq!(ed.content, "한글");

        assert!(ed.undo());
        assert_eq!(ed.content, "");
        assert!(ed.redo());
        assert_eq!(ed.content, "한글");

        // Undo during an uncommitted composition cancels it back to before the mark.
        ed.history.begin_mark(EditSnapshot {
            content: ed.content.clone(),
            selected_range: ed.sel.clone(),
            selection_reversed: ed.rev,
        });
        ed.content = "한글ㄱ".to_string();
        ed.marked = Some(6..9);
        assert!(ed.undo());
        assert_eq!(ed.content, "한글");
        assert!(ed.marked.is_none());
    }

    #[test]
    fn esc_and_editing_keys_while_composing_are_the_imes() {
        let mut ed = TestEditor::new("안");
        ed.content = "안녕".to_string();
        ed.marked = Some(3..6);
        ed.sel = 6..6;
        let composing = ed.marked.is_some();
        assert!(!escape_passes_on(composing), "Esc is swallowed: no dialog closes under the IME");
        // Backspace, ←, Home, Ctrl+Backspace …: none acts on the syllable being composed.
        if edit_key_acts(composing) {
            ed.edit(3..6, "", EditKind::DeleteBack);
            ed.sel = 0..0;
        }
        assert_eq!((ed.content.as_str(), ed.marked.clone(), ed.sel.clone()), ("안녕", Some(3..6), 6..6));
        // Once committed, Esc goes on to the outer bindings and the keys act again.
        ed.marked = None;
        let composing = ed.marked.is_some();
        assert!(escape_passes_on(composing));
        assert!(edit_key_acts(composing));
        if edit_key_acts(composing) {
            ed.edit(3..6, "", EditKind::DeleteBack);
        }
        assert_eq!(ed.content, "안");
    }

    #[test]
    fn enter_while_composing_neither_sends_nor_adds_a_line() {
        // (multiline, submit_on_enter): single line, multiline, chat composer.
        let kinds = [(false, false), (true, false), (true, true)];
        let press = |ed: &mut TestEditor, shift: bool, (multiline, chat): (bool, bool)| match enter_key(
            ed.marked.is_some(),
            shift,
            multiline,
            chat,
        ) {
            EnterKey::Submit => true,
            EnterKey::Newline => {
                let at = ed.sel.clone();
                ed.edit(at, "\n", EditKind::Atomic);
                false
            }
            EnterKey::Nothing => false,
        };
        for kind in kinds {
            for shift in [false, true] {
                let mut ed = TestEditor::new("안");
                ed.content = "안녕".to_string();
                ed.marked = Some(3..6);
                ed.sel = 6..6;
                assert!(!press(&mut ed, shift, kind), "{kind:?} shift {shift}: sent while composing");
                assert_eq!(ed.content, "안녕", "{kind:?} shift {shift}");
                assert_eq!(ed.marked, Some(3..6));
            }
        }
        // Once committed, Enter keeps its meaning.
        assert_eq!(enter_key(false, false, false, false), EnterKey::Submit);
        assert_eq!(enter_key(false, true, false, false), EnterKey::Nothing);
        assert_eq!(enter_key(false, false, true, false), EnterKey::Newline);
        assert_eq!(enter_key(false, true, true, false), EnterKey::Newline);
        assert_eq!(enter_key(false, false, true, true), EnterKey::Submit);
        assert_eq!(enter_key(false, true, true, true), EnterKey::Newline);
        let mut ed = TestEditor::new("안녕");
        assert!(press(&mut ed, false, (true, true)));
        assert!(!press(&mut ed, true, (true, true)));
        assert_eq!(ed.content, "안녕\n");
    }

    #[test]
    fn the_second_sending_key_is_the_chat_composers_alone_and_waits_for_the_ime() {
        assert_eq!(secondary_enter(false, true), SecondaryEnter::Send);
        assert_eq!(secondary_enter(true, true), SecondaryEnter::Nothing, "a syllable isn't committed yet");
        for composing in [false, true] {
            assert_eq!(secondary_enter(composing, false), SecondaryEnter::PassOn);
        }
    }

    #[test]
    fn noop_edits_do_not_clobber_redo_and_history_is_bounded() {
        let mut ed = TestEditor::new("hi");
        ed.type_str("!", Duration::from_millis(50));
        assert!(ed.undo());
        assert_eq!(ed.content, "hi");
        // No-op edit (empty range with empty string) keeps redo intact.
        let cur = ed.sel.clone();
        assert!(!ed.edit(cur, "", EditKind::Atomic));
        assert!(ed.redo());
        assert_eq!(ed.content, "hi!");

        // Pushing more than MAX_UNDO_HISTORY atomic edits keeps stack bounded.
        for i in 0..(MAX_UNDO_HISTORY + 25) {
            let cur = ed.sel.clone();
            ed.edit(cur, &format!("{i}\n"), EditKind::Atomic);
        }
        assert_eq!(ed.history.undo_stack.len(), MAX_UNDO_HISTORY);
    }
}
