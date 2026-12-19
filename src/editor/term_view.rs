//! The terminal screen: draws the emulator's cell grid and sends keys, text (IME included) and
//! pastes to the shell. The drawer chrome around it lives in `terminal_panel.rs`.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::SelectionType;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle, Focusable, FontStyle,
    FontWeight, HighlightStyle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, ScrollEvent, StyledText, UTF16Selection, UnderlineStyle, Window, canvas, div, font, point, prelude::*, px,
    rgb,
};

use crate::pty::{PtyTerminal, TermMode};

use super::theme::{ACCENT, CODE_BG, FAINT, MONO, RED, TEXT, UI_FONT, alpha};

const FONT: &str = MONO;
const FONT_SIZE: f32 = 13.0;
const LINE_H: f32 = 17.0;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 6.0;

/// A dark palette close to Windows Terminal's "Campbell", tuned to the app's colours.
const ANSI: [u32; 16] = [
    0x1e1e1e, 0xe5534b, 0x6bc46d, 0xd7ba7d, 0x569cd6, 0xc586c0, 0x4ec9b0, 0xcccccc, //
    0x767676, 0xf47067, 0x8ddb8c, 0xf2cc60, 0x6cb6ff, 0xdcbdfb, 0x76e3ea, 0xf2f2f2,
];

pub use crate::terminal::SshShell;

pub struct TerminalView {
    pty: Option<Arc<PtyTerminal>>,
    error: Option<String>,
    cwd: PathBuf,
    /// Set for another machine's drawer: the shell is an interactive `ssh` session there.
    ssh: Option<SshShell>,
    /// Optional one-shot command to run instead of an interactive login shell (e.g. SSH key setup).
    ssh_remote_cmd: Option<String>,
    /// A program to run on this PC instead of the shell, with its arguments.
    command: Option<(PathBuf, Vec<String>)>,
    focus: FocusHandle,
    cell_w: Option<f32>,
    /// IME composition shown at the cursor until it is committed.
    marked: Option<String>,
    seen: u64,
    /// Where the grid was last laid out, to map the mouse to cells.
    bounds: Option<Bounds<Pixels>>,
    /// A mouse drag is extending the selection.
    selecting: bool,
    /// Wheel movement (px) that hasn't made a whole line yet: a trackpad sends a few pixels at a time.
    wheel_rest: f32,
}

impl TerminalView {
    /// A drawer whose shell is an interactive SSH session on another machine.
    pub fn new_ssh(shell: SshShell, cx: &mut Context<Self>) -> Self {
        let mut view = Self::new(std::env::current_dir().unwrap_or_default(), cx);
        view.ssh = Some(shell);
        view
    }

    /// A drawer that runs a one-shot interactive SSH command (e.g. key registration).
    pub fn new_ssh_command(shell: SshShell, remote_cmd: String, cx: &mut Context<Self>) -> Self {
        let mut view = Self::new(std::env::current_dir().unwrap_or_default(), cx);
        view.ssh = Some(shell);
        view.ssh_remote_cmd = Some(remote_cmd);
        view
    }

    /// A drawer that runs one interactive program on this PC (a CLI's login).
    pub fn new_command(program: PathBuf, args: Vec<String>, cx: &mut Context<Self>) -> Self {
        let mut view = Self::new(std::env::current_dir().unwrap_or_default(), cx);
        view.command = Some((program, args));
        view
    }

    /// The SSH connection details of an SSH drawer, if any.
    pub fn ssh(&self) -> Option<&SshShell> {
        self.ssh.as_ref()
    }

    /// The machine label of an SSH drawer.
    pub fn ssh_label(&self) -> Option<&str> {
        self.ssh.as_ref().map(|s| s.label.as_str())
    }

    /// Where the next SSH shell starts on POSIX remotes (the running shell keeps its own directory).
    #[allow(dead_code)] // Called by GraphEditor::follow_workspace_in_terminal once wired.
    pub fn set_ssh_initial_dir(&mut self, dir: Option<String>) {
        if let Some(ssh) = &mut self.ssh {
            ssh.initial_dir = dir;
        }
    }

    /// Writes text directly into the running PTY (e.g. `cd '<dir>'\r`).
    pub fn send_text(&self, text: &str) {
        if let Some(p) = &self.pty {
            p.write(text.as_bytes());
        }
    }

    pub fn new(cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let alive = this.update(cx, |this, cx| {
                    let v = this.pty.as_ref().map(|p| p.version()).unwrap_or(0);
                    if v != this.seen {
                        this.seen = v;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            pty: None,
            error: None,
            cwd,
            ssh: None,
            ssh_remote_cmd: None,
            command: None,
            focus: cx.focus_handle(),
            cell_w: None,
            marked: None,
            seen: 0,
            bounds: None,
            selecting: false,
            wheel_rest: 0.,
        }
    }

    pub fn cwd(&self) -> &Path {
        self.pty.as_ref().map(|p| p.cwd()).unwrap_or(&self.cwd)
    }

    /// Where the next shell starts (the running one keeps its own directory).
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        self.cwd = cwd;
    }

    pub fn exited(&self) -> bool {
        self.pty.as_ref().is_some_and(|p| p.exited())
    }

    pub fn title(&self) -> Option<String> {
        self.pty.as_ref().and_then(|p| p.title())
    }

    /// The IME is composing here (it only does while this has the focus).
    pub fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    /// Types an unfinished IME composition as it stands.
    fn commit_marked(&mut self) {
        if let (Some(text), Some(p)) = (self.marked.take(), &self.pty) {
            p.write(text.as_bytes());
        }
    }

    /// Ends the shell; the next render starts a fresh one in the current directory.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.pty = None;
        self.error = None;
        self.marked = None;
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.pty {
            p.clear();
        }
        cx.notify();
    }

    /// The selection if there is one, else everything.
    pub fn copy_text(&self) -> String {
        self.pty.as_ref().and_then(|p| p.selection_text()).unwrap_or_else(|| self.text())
    }

    /// The grid cell under a window position, and which half of it.
    fn cell_at(&self, pos: Point<Pixels>) -> Option<(GridPoint, Side)> {
        let (p, b, w) = (self.pty.as_ref()?, self.bounds?, self.cell_w?);
        let (cols, rows) = p.size();
        let x = f32::from(pos.x - b.origin.x) - PAD_X;
        let y = f32::from(pos.y - b.origin.y) - PAD_Y;
        let colf = (x / w).max(0.);
        let col = (colf.floor() as usize).min(cols as usize - 1);
        let side = if x < 0. || colf.fract() < 0.5 { Side::Left } else { Side::Right };
        let row = ((y / LINE_H).floor().max(0.) as i32).min(rows as i32 - 1);
        let line = row - p.display_offset() as i32;
        Some((GridPoint::new(Line(line), Column(col)), side))
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if let (Some(p), Some((point, side))) = (self.pty.clone(), self.cell_at(e.position)) {
            if e.modifiers.shift && p.has_selection() {
                p.select_update(point, side);
            } else {
                let ty = match e.click_count {
                    0 | 1 => SelectionType::Simple,
                    2 => SelectionType::Semantic,
                    _ => SelectionType::Lines,
                };
                p.select_start(ty, point, side);
            }
            self.selecting = true;
        }
        cx.notify();
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || e.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (Some(p), Some(b)) = (self.pty.clone(), self.bounds) else { return };
        // Dragging past the top or bottom edge scrolls through history.
        if e.position.y < b.origin.y {
            p.scroll(1);
        } else if e.position.y > b.origin.y + b.size.height {
            p.scroll(-1);
        }
        if let Some((point, side)) = self.cell_at(e.position) {
            p.select_update(point, side);
            cx.notify();
        }
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.selecting) {
            if let Some(p) = &self.pty {
                p.select_finish();
            }
            cx.notify();
        }
    }

    /// Copies the selection to the clipboard and clears it; false when nothing is selected.
    fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.pty.clone() else { return false };
        let Some(text) = p.selection_text() else { return false };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        p.clear_selection();
        cx.notify();
        true
    }

    pub fn text(&self) -> String {
        self.pty.as_ref().map(|p| p.text()).unwrap_or_default()
    }

    pub fn paste(&mut self, cx: &mut Context<Self>) {
        if let (Some(p), Some(text)) = (&self.pty, cx.read_from_clipboard().and_then(|c| c.text())) {
            p.paste(&text);
        }
    }

    fn cell_width(&mut self, window: &mut Window) -> f32 {
        *self.cell_w.get_or_insert_with(|| {
            let ts = window.text_system();
            let id = ts.resolve_font(&font(FONT));
            ts.advance(id, px(FONT_SIZE), 'm').map(|s| f32::from(s.width)).unwrap_or(FONT_SIZE * 0.55)
        })
    }

    /// Starts the shell once the drawer has a size, and keeps the grid matched to it.
    fn fit(&mut self, bounds: Bounds<Pixels>, cell_w: f32) {
        self.bounds = Some(bounds);
        let cols = ((f32::from(bounds.size.width) - PAD_X * 2.) / cell_w).floor().max(10.) as u16;
        let rows = ((f32::from(bounds.size.height) - PAD_Y * 2.) / LINE_H).floor().max(2.) as u16;
        match &self.pty {
            Some(p) => p.resize(cols, rows),
            None if self.error.is_none() => match match &self.ssh {
                Some(s) => {
                    let remote_cmd = self
                        .ssh_remote_cmd
                        .clone()
                        .or_else(|| crate::terminal::ssh_initial_dir_command(s.initial_dir.as_deref(), &s.remote_os));
                    PtyTerminal::spawn_ssh_with_options(
                        &s.target,
                        s.port,
                        s.identity_file.as_deref(),
                        s.proxy_jump.as_deref(),
                        remote_cmd.as_deref(),
                        cols,
                        rows,
                    )
                }
                None => match &self.command {
                    Some((program, args)) => PtyTerminal::spawn_program(program, args, &self.cwd, cols, rows),
                    None => PtyTerminal::spawn(&self.cwd, cols, rows),
                },
            } {
                Ok(p) => self.pty = Some(Arc::new(p)),
                Err(e) => self.error = Some(format!("터미널을 시작하지 못했어요: {e:#}")),
            },
            None => {}
        }
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.pty.clone() else { return };
        let k = &e.keystroke;
        let m = k.modifiers;
        // On macOS copy and paste are Cmd+C / Cmd+V, and Ctrl always goes to the shell.
        let clip = if cfg!(target_os = "macos") { m.platform } else { m.control };
        // Paste: Ctrl+V / Ctrl+Shift+V / Shift+Insert. Copy everything: Ctrl+Shift+C.
        if (clip && k.key == "v") || (m.shift && k.key == "insert") {
            self.paste(cx);
            cx.stop_propagation();
            return;
        }
        // Ctrl+C copies when something is selected (else it interrupts); Ctrl+Shift+C copies the
        // selection or, without one, everything.
        if clip && k.key == "c" && self.copy_selection(cx) {
            cx.stop_propagation();
            return;
        }
        if clip && m.shift && k.key == "c" {
            cx.write_to_clipboard(ClipboardItem::new_string(p.text()));
            cx.stop_propagation();
            return;
        }
        match terminal_key(self.marked.is_some(), &k.key, m.shift, p.has_selection()) {
            TermKey::Ime => return, // the IME owns keys while composing
            TermKey::ClearSelection => {
                p.clear_selection();
                cx.notify();
                cx.stop_propagation();
                return;
            }
            TermKey::Scroll { up } => {
                let (_, rows) = p.size();
                p.scroll(if up { rows as i32 - 1 } else { 1 - rows as i32 });
                cx.stop_propagation();
                return;
            }
            TermKey::Shell => {}
        }
        // Option types its own characters on macOS (Option+B is "∫"), where a shell expects Alt+B.
        let key_char = if cfg!(target_os = "macos") && m.alt { None } else { k.key_char.as_deref() };
        if let Some(bytes) = key_bytes(&k.key, key_char, m.control, m.alt, m.shift, p.mode()) {
            p.write(&bytes);
            cx.stop_propagation();
        }
        // Plain characters fall through to the input handler (it also carries IME text).
    }

    fn scroll(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &self.pty {
            let dy = f32::from(e.delta.pixel_delta(px(LINE_H)).y);
            let lines = whole_lines(&mut self.wheel_rest, dy);
            if lines != 0 {
                if p.mode().contains(TermMode::ALT_SCREEN) {
                    // Full-screen programs (less, vim) get arrow keys instead.
                    let key = if lines > 0 { b"\x1b[A" } else { b"\x1b[B" };
                    for _ in 0..lines.unsigned_abs().min(10) {
                        p.write(key);
                    }
                } else {
                    p.scroll(lines);
                }
                cx.notify();
            }
        }
    }
}

/// What the terminal does with a key after copy and paste.
#[derive(Debug, PartialEq, Eq)]
enum TermKey {
    /// The IME is composing: the key is its own, and nothing else sees it here.
    Ime,
    /// Esc with text selected.
    ClearSelection,
    /// Shift+PageUp / Shift+PageDown.
    Scroll { up: bool },
    /// To the shell (or the input handler).
    Shell,
}

fn terminal_key(composing: bool, key: &str, shift: bool, has_selection: bool) -> TermKey {
    match key {
        _ if composing => TermKey::Ime,
        "escape" if has_selection => TermKey::ClearSelection,
        "pageup" | "pagedown" if shift => TermKey::Scroll { up: key == "pageup" },
        _ => TermKey::Shell,
    }
}

/// The whole lines in `rest` + `dy` pixels; what is left over stays in `rest` for the next event.
fn whole_lines(rest: &mut f32, dy: f32) -> i32 {
    if *rest * dy < 0. {
        *rest = 0.; // turned around
    }
    *rest += dy;
    // The small extra keeps a wheel's exact line from being rounded down.
    let lines = (*rest / LINE_H + 0.001 * rest.signum()).trunc();
    *rest -= lines * LINE_H;
    lines as i32
}

/// What a key press sends to the shell; `None` for plain text, which comes through the input handler.
fn key_bytes(key: &str, key_char: Option<&str>, ctrl: bool, alt: bool, shift: bool, mode: TermMode) -> Option<Vec<u8>> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let csi = |s: &str| format!("\x1b[{s}").into_bytes();
    let arrow = |c: char| {
        if ctrl {
            format!("\x1b[1;5{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let out = match key {
        "enter" => b"\r".to_vec(),
        "backspace" if ctrl => b"\x17".to_vec(),
        "backspace" => b"\x7f".to_vec(),
        "tab" if shift => csi("Z"),
        "tab" => b"\t".to_vec(),
        "escape" => b"\x1b".to_vec(),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" => csi("H"),
        "end" => csi("F"),
        "insert" => csi("2~"),
        "delete" => csi("3~"),
        "pageup" => csi("5~"),
        "pagedown" => csi("6~"),
        "f1" => b"\x1bOP".to_vec(),
        "f2" => b"\x1bOQ".to_vec(),
        "f3" => b"\x1bOR".to_vec(),
        "f4" => b"\x1bOS".to_vec(),
        "f5" => csi("15~"),
        "f6" => csi("17~"),
        "f7" => csi("18~"),
        "f8" => csi("19~"),
        "f9" => csi("20~"),
        "f10" => csi("21~"),
        "f11" => csi("23~"),
        "f12" => csi("24~"),
        "space" if ctrl => vec![0],
        k if ctrl && k.chars().count() == 1 => {
            let c = k.chars().next()?.to_ascii_lowercase();
            let b = match c {
                'a'..='z' => c as u8 - b'a' + 1,
                '[' => 0x1b,
                '\\' => 0x1c,
                ']' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' => 0x1f,
                '@' | '2' => 0,
                _ => return None,
            };
            if alt { vec![0x1b, b] } else { vec![b] }
        }
        _ if alt => {
            let c = key_char.filter(|c| !c.is_empty()).map(str::to_string).or_else(|| {
                let typed = if shift { key.to_uppercase() } else { key.to_string() };
                (key.chars().count() == 1).then_some(typed)
            })?;
            let mut v = vec![0x1b];
            v.extend_from_slice(c.as_bytes());
            v
        }
        _ => return None,
    };
    Some(out)
}

fn to_hsla(c: Rgb) -> Hsla {
    rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into()
}

fn indexed(i: u8) -> u32 {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let i = i - 16;
            let v = |x: u8| if x == 0 { 0 } else { 55 + x as u32 * 40 };
            (v(i / 36) << 16) | (v((i / 6) % 6) << 8) | v(i % 6)
        }
        _ => {
            let g = 8 + (i as u32 - 232) * 10;
            (g << 16) | (g << 8) | g
        }
    }
}

/// Resolves a cell colour; `None` means the terminal default (drawn by the panel itself).
fn resolve(c: Color, colors: &alacritty_terminal::term::color::Colors, bold: bool) -> Option<Hsla> {
    match c {
        Color::Spec(rgb_) => Some(to_hsla(rgb_)),
        Color::Indexed(i) => {
            let i = if bold && i < 8 { i + 8 } else { i };
            Some(colors[i as usize].map(to_hsla).unwrap_or_else(|| rgb(indexed(i)).into()))
        }
        Color::Named(n) => {
            let idx = n as usize;
            if idx < 16 {
                let idx = if bold && idx < 8 { idx + 8 } else { idx };
                return Some(colors[idx].map(to_hsla).unwrap_or_else(|| rgb(ANSI[idx]).into()));
            }
            match n {
                NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Background => {
                    colors[n].map(to_hsla)
                }
                NamedColor::DimForeground => Some(rgb(FAINT).into()),
                NamedColor::Cursor => Some(rgb(ACCENT).into()),
                _ => {
                    // Dim variants: the normal colour at reduced strength.
                    let base = idx.saturating_sub(NamedColor::DimBlack as usize).min(7);
                    Some(alpha(ANSI[base], 0xaa).into())
                }
            }
        }
    }
}

/// Characters like Hangul come from a fallback font there, whose width isn't two of Menlo's cells: each
/// is put at its own column, or what follows it (and the cursor) would be off.
const PLACE_WIDE_CHARS: bool = cfg!(target_os = "macos");

#[derive(Clone, Default)]
struct Row {
    text: String,
    runs: Vec<(Range<usize>, HighlightStyle)>,
    /// Where `text` is cut into parts with their own place: byte offset and column.
    cuts: Vec<(usize, usize)>,
}

impl Row {
    /// The parts to draw, each with its column and, unless it is the last, its width in cells.
    fn parts(self) -> Vec<(usize, Option<usize>, Row)> {
        let len = self.text.len();
        let mut starts = vec![(0, 0)];
        starts.extend(self.cuts.iter().copied().filter(|&(at, _)| at > 0 && at < len));
        let part = |i: usize| {
            let (from, col) = starts[i];
            let next = starts.get(i + 1);
            let to = next.map_or(len, |n| n.0);
            let runs = self.runs.iter().filter(|(r, _)| r.start < to && r.end > from);
            let runs = runs.map(|(r, s)| (r.start.max(from) - from..r.end.min(to) - from, *s)).collect();
            (col, next.map(|n| n.1 - col), Row { text: self.text[from..to].to_string(), runs, cuts: Vec::new() })
        };
        (0..starts.len()).map(part).collect()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cell_w = self.cell_width(window);
        let focused = self.focus.is_focused(window);
        let entity = cx.entity();
        // Since gpui 0.3, Windows ends a composition when focus leaves and hands its result to
        // whatever has focus then: type what was composed here instead.
        if !focused {
            self.commit_marked();
        }

        // Snapshot the visible grid into styled rows.
        let mut rows: Vec<Row> = Vec::new();
        let mut cursor: Option<(usize, usize, CursorShape)> = None;
        if let Some(p) = &self.pty {
            p.with_term(|t| {
                let content = t.renderable_content();
                let offset = content.display_offset as i32;
                let colors = content.colors;
                let selection = content.selection;
                let n_rows = t.grid().screen_lines();
                rows = (0..n_rows).map(|_| Row::default()).collect();
                for item in content.display_iter {
                    let r = (item.point.line.0 + offset) as usize;
                    let Some(row) = rows.get_mut(r) else { continue };
                    let cell = item.cell;
                    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        continue;
                    }
                    let bold = cell.flags.contains(Flags::BOLD);
                    let mut fg = resolve(cell.fg, colors, bold);
                    let mut bg = resolve(cell.bg, colors, false);
                    if cell.flags.contains(Flags::INVERSE) {
                        let dfg: Hsla = rgb(TEXT).into();
                        let dbg: Hsla = rgb(CODE_BG).into();
                        (fg, bg) = (Some(bg.unwrap_or(dbg)), Some(fg.unwrap_or(dfg)));
                    }
                    if selection.is_some_and(|s| s.contains(item.point)) {
                        bg = Some(alpha(ACCENT, 0x66).into());
                        fg = Some(rgb(0xffffff).into());
                    }
                    if cell.flags.contains(Flags::DIM) {
                        fg = Some(fg.unwrap_or_else(|| rgb(TEXT).into()).opacity(0.6));
                    }
                    let start = row.text.len();
                    let c = if cell.c == '\0' || cell.flags.contains(Flags::HIDDEN) { ' ' } else { cell.c };
                    row.text.push(c);
                    if cfg!(target_os = "macos") {
                        // File names there often hold Hangul as separate letters, which join again here.
                        row.text.extend(cell.zerowidth().into_iter().flatten());
                    }
                    if PLACE_WIDE_CHARS && cell.flags.contains(Flags::WIDE_CHAR) {
                        let col = item.point.column.0;
                        if row.cuts.last() != Some(&(start, col)) {
                            row.cuts.push((start, col));
                        }
                        row.cuts.push((row.text.len(), col + 2));
                    }
                    let style = HighlightStyle {
                        color: fg,
                        background_color: bg,
                        font_weight: bold.then_some(FontWeight::BOLD),
                        font_style: cell.flags.contains(Flags::ITALIC).then_some(FontStyle::Italic),
                        underline: cell.flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle {
                            thickness: px(1.),
                            color: fg,
                            wavy: false,
                        }),
                        ..Default::default()
                    };
                    match row.runs.last_mut() {
                        Some((range, s)) if *s == style && range.end == start => range.end = row.text.len(),
                        _ => row.runs.push((start..row.text.len(), style)),
                    }
                }
                let cur = content.cursor;
                let r = cur.point.line.0 + offset;
                if cur.shape != CursorShape::Hidden && r >= 0 && (r as usize) < n_rows {
                    cursor = Some((r as usize, cur.point.column.0, cur.shape));
                }
            });
        }
        // Trailing blanks carry no colour worth keeping; trimming keeps layout cheap.
        for row in &mut rows {
            let trimmed = row.text.trim_end_matches(' ').len();
            let has_bg_after = row.runs.iter().any(|(r, s)| r.end > trimmed && s.background_color.is_some());
            if !has_bg_after {
                row.text.truncate(trimmed);
                row.runs.retain_mut(|(r, _)| {
                    r.end = r.end.min(trimmed);
                    r.start < r.end
                });
            }
        }

        let lines = rows.into_iter().enumerate().map(|(i, row)| {
            let line = div().id(("term-row", i)).h(px(LINE_H)).whitespace_nowrap();
            if row.cuts.is_empty() {
                let text = if row.text.is_empty() { " ".to_string() } else { row.text };
                return line.child(StyledText::new(text).with_highlights(row.runs));
            }
            line.relative().children(row.parts().into_iter().map(|(col, cells, mut part)| {
                // The glyph can be narrower than its cells, so the background is the part's own.
                let bg = match part.runs.as_mut_slice() {
                    [(_, style)] if cells.is_some() => style.background_color.take(),
                    _ => None,
                };
                div()
                    .absolute()
                    .left(px(col as f32 * cell_w))
                    .h(px(LINE_H))
                    .when_some(cells, |d, n| d.w(px(n as f32 * cell_w)))
                    .when_some(bg, |d, c| d.bg(c))
                    .child(StyledText::new(part.text).with_highlights(part.runs))
            }))
        });

        let marked = self.marked.clone();
        let cursor_el = cursor.map(|(r, c, shape)| {
            let x = PAD_X + c as f32 * cell_w;
            let y = PAD_Y + r as f32 * LINE_H;
            let base = div().absolute().left(px(x)).top(px(y));
            match (&marked, focused, shape) {
                (Some(m), _, _) => base
                    .h(px(LINE_H))
                    .px_0p5()
                    .bg(rgb(CODE_BG))
                    .border_b_1()
                    .border_color(rgb(ACCENT))
                    .text_color(rgb(TEXT))
                    .child(m.clone()),
                (None, true, CursorShape::Beam) => base.w(px(2.)).h(px(LINE_H)).bg(rgb(ACCENT)),
                (None, true, CursorShape::Underline) => {
                    base.top(px(y + LINE_H - 2.)).w(px(cell_w)).h(px(2.)).bg(rgb(ACCENT))
                }
                (None, true, _) => base.w(px(cell_w)).h(px(LINE_H)).bg(alpha(ACCENT, 0xaa)),
                (None, false, _) => base.w(px(cell_w)).h(px(LINE_H)).border_1().border_color(alpha(ACCENT, 0x99)),
            }
        });

        let error = self.error.clone();
        let exited = self.exited();
        let focus = self.focus.clone();
        div()
            .id("terminal-screen")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_scroll(cx.listener(Self::scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    // Like Windows Terminal: right-click copies a selection, else pastes.
                    if !this.copy_selection(cx) {
                        this.paste(cx);
                    }
                }),
            )
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(CODE_BG))
            .cursor_text()
            .font_family(FONT)
            .text_size(px(FONT_SIZE))
            .line_height(px(LINE_H))
            .text_color(rgb(TEXT))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        entity.update(cx, |this, _| this.fit(bounds, cell_w));
                        bounds
                    },
                    {
                        let entity = cx.entity();
                        move |bounds, _, window, cx| {
                            window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(div().absolute().left(px(PAD_X)).top(px(PAD_Y)).flex().flex_col().children(lines))
            .children(cursor_el)
            .when_some(error, |d, e| {
                d.child(
                    div()
                        .absolute()
                        .left(px(PAD_X))
                        .top(px(PAD_Y))
                        .font_family(UI_FONT)
                        .text_sm()
                        .text_color(rgb(RED))
                        .child(e),
                )
            })
            .when(exited, |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(6.))
                        .right(px(10.))
                        .font_family(UI_FONT)
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child("셸이 종료됐어요 · 헤더의 ↻로 새로 시작"),
                )
            })
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        Some(String::new())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let len = self.marked.as_ref().map(|m| m.encode_utf16().count()).unwrap_or(0);
        Some(UTF16Selection { range: len..len, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    // The composition ends as it stands, e.g. on a click while composing (Linux; macOS since gpui 0.3).
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.commit_marked();
        cx.notify();
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        if let Some(p) = &self.pty {
            p.write(text.as_bytes());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Put the IME candidate window next to the cursor.
        let (row, col) = self.pty.as_ref().map(|p| {
            p.with_term(|t| {
                let c = t.grid().cursor.point;
                (c.line.0.max(0) as f32, c.column.0 as f32)
            })
        })?;
        let w = self.cell_w.unwrap_or(7.);
        let origin = element.origin + point(px(PAD_X + col * w), px(PAD_Y + row * LINE_H));
        Some(Bounds::new(origin, gpui::size(px(w), px(LINE_H))))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esc_while_composing_is_the_imes() {
        // Not sent to the shell, the selection kept, and nothing else hears it.
        for selection in [true, false] {
            assert_eq!(terminal_key(true, "escape", false, selection), TermKey::Ime);
        }
        assert_eq!(terminal_key(true, "pageup", true, false), TermKey::Ime);
        assert_eq!(terminal_key(true, "a", false, false), TermKey::Ime);
        // Committed: Esc clears a selection, else goes to the shell.
        assert_eq!(terminal_key(false, "escape", false, true), TermKey::ClearSelection);
        assert_eq!(terminal_key(false, "escape", false, false), TermKey::Shell);
        assert_eq!(terminal_key(false, "pageup", true, false), TermKey::Scroll { up: true });
        assert_eq!(terminal_key(false, "pagedown", true, false), TermKey::Scroll { up: false });
        assert_eq!(terminal_key(false, "pageup", false, false), TermKey::Shell);
    }

    #[test]
    fn wide_characters_are_cut_out_at_their_own_column() {
        let bold = HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() };
        // "a한글 b": 한 at column 1, 글 at 3, the rest from 5. Bold from 글 to the end.
        let text = "a한글 b".to_string();
        let runs = vec![(0..4, HighlightStyle::default()), (4..9, bold)];
        let row = Row { text, runs, cuts: vec![(1, 1), (4, 3), (7, 5)] };
        let parts: Vec<_> = row.parts().into_iter().map(|(c, w, p)| (c, w, p.text, p.runs)).collect();
        assert_eq!(
            parts,
            [
                (0, Some(1), "a".into(), vec![(0..1, HighlightStyle::default())]),
                (1, Some(2), "한".into(), vec![(0..3, HighlightStyle::default())]),
                (3, Some(2), "글".into(), vec![(0..3, bold)]),
                (5, None, " b".into(), vec![(0..2, bold)]),
            ]
        );
        // A cut at either end adds no empty part.
        let row = Row { text: "한".into(), runs: Vec::new(), cuts: vec![(0, 0), (3, 2)] };
        assert_eq!(row.parts().len(), 1);
    }

    #[test]
    fn small_trackpad_steps_add_up_to_lines() {
        let mut rest = 0.;
        let lines: i32 = (0..17).map(|_| whole_lines(&mut rest, 4.)).sum();
        assert_eq!(lines, 4, "17 steps of 4 px are 4 lines of 17 px");
        // A wheel's whole lines arrive as before, and turning around starts afresh.
        for dy in [1., 3., -3., 7.] {
            assert_eq!(whole_lines(&mut rest, dy * LINE_H), dy as i32);
        }
        whole_lines(&mut rest, 16.);
        assert_eq!(whole_lines(&mut rest, -16.), 0);
        assert_eq!(whole_lines(&mut rest, -1.), -1);
    }

    #[test]
    fn keys_map_to_terminal_bytes() {
        let none = TermMode::empty();
        assert_eq!(key_bytes("enter", None, false, false, false, none), Some(b"\r".to_vec()));
        assert_eq!(key_bytes("c", Some("c"), true, false, false, none), Some(vec![3]));
        assert_eq!(key_bytes("up", None, false, false, false, none), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes("up", None, false, false, false, TermMode::APP_CURSOR), Some(b"\x1bOA".to_vec()));
        assert_eq!(key_bytes("left", None, true, false, false, none), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(key_bytes("tab", None, false, false, true, none), Some(b"\x1b[Z".to_vec()));
        assert_eq!(key_bytes("b", Some("b"), false, true, false, none), Some(b"\x1bb".to_vec()));
        // What macOS uses: the key itself, as Option's own character is dropped.
        assert_eq!(key_bytes("b", None, false, true, false, none), Some(b"\x1bb".to_vec()));
        assert_eq!(key_bytes("b", None, false, true, true, none), Some(b"\x1bB".to_vec()));
        // Plain text goes through the input handler.
        assert_eq!(key_bytes("a", Some("a"), false, false, false, none), None);
    }

    #[test]
    fn colour_cube_and_grey_ramp() {
        assert_eq!(indexed(16), 0x000000);
        assert_eq!(indexed(231), 0xffffff);
        assert_eq!(indexed(232), 0x080808);
        assert_eq!(indexed(1), ANSI[1]);
    }
}
