//! Lightweight Markdown parser and GPUI renderer for agent messages and timeline cards.
//! Renders headings, lists, code blocks, inline code, bold/italic, quotes, rules, tables,
//! and cleans up verbose `file:///` links into readable file badges.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FontWeight, ScrollHandle, SharedString, Subscription, div, point,
    prelude::*, px, relative, rgb,
};

use crate::drawing::fence;
use crate::drawing::figure::{Figure, Figures, Lang, Place, Shown};
use crate::text_input::select::{Piece, TextGroup};
use crate::text_input::{LinkClicked, TextInput, TextLink, TextStyleSpan};

use super::GraphEditor;
use super::components::{copy_button, header_button};
use super::figure::{self, FlowPlot, Folded, Plot, Sources};
use super::links::{self, WebLink};
use super::theme::{
    ACCENT, ACCENT_SOFT, AMBER, BLUE, BORDER, CODE_BG, CODE_HEADER_BG, FAINT, FS_BODY, FS_BODY_SM, FS_META, FS_TITLE,
    INLINE_CODE_BG, MONO, MUTED, RAISED, TEXT, alpha,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineStyle {
    Bold,
    BoldCode,
    Italic,
    Code,
    Link,
    BoldLink,
    ItalicLink,
    StrikethroughLink,
    CodeLink,
    BoldCodeLink,
    HostNote,
    FileLink,
    Strikethrough,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledSpan {
    pub range: Range<usize>,
    pub style: InlineStyle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RichText {
    pub plain: String,
    pub spans: Vec<StyledSpan>,
    pub links: Vec<WebLink>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct InlineOptions {
    pub draft: bool,
}

/// A code block is `closed` when it has its closing line, in a draft with the line break after it.
/// One `in_item` opened on a list item's line, so it is never drawn (docs/drawing-spec.md 1.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdBlock {
    Heading {
        level: u8,
        text: RichText,
    },
    Paragraph(RichText),
    CodeBlock {
        lang: String,
        code: String,
        closed: bool,
        in_item: bool,
        /// `code` as long as it was in the message (`fence::Block::source_bytes`).
        source_bytes: usize,
        /// The whole block as it stands in the message, with its fences. Only for a language that
        /// is drawn: a drawing is copied like this.
        written: Option<String>,
    },
    Image {
        alt: String,
        target: String,
    },
    BulletItem {
        indent: usize,
        marker: &'static str,
        text: RichText,
    },
    NumberedItem {
        indent: usize,
        number: String,
        text: RichText,
    },
    Quote(RichText),
    Rule,
    Table {
        headers: Vec<RichText>,
        rows: Vec<Vec<RichText>>,
    },
}

/// Retains focus and drag selection across editor refreshes, pruning hidden blocks each frame.
#[derive(Default)]
pub(crate) struct MarkdownTextCache {
    state: RefCell<MarkdownTextCacheState>,
    /// Selecting across the texts drawn from this cache.
    pub group: TextGroup,
    /// What is opened of the drawings among them.
    sources: Rc<RefCell<Sources>>,
}

#[derive(Default)]
struct MarkdownTextCacheState {
    scope: String,
    views: HashMap<String, CachedText>,
    visible: HashSet<String>,
    blocks: BlockCache,
    plots: HashMap<String, Rc<Plot>>,
    flows: HashMap<String, Rc<FlowPlot>>,
    /// Lowercased search text whose occurrences get a highlight this frame (empty = none).
    highlight: String,
}

struct CachedText {
    view: Entity<TextInput>,
    _link: Subscription,
}

impl MarkdownTextCacheState {
    /// Drops the views and parsed blocks that were not drawn since the last `begin_frame`.
    fn prune(&mut self) {
        let visible = &self.visible;
        self.views.retain(|key, _| visible.contains(key));
        self.plots.retain(|key, _| visible.contains(key));
        self.flows.retain(|key, _| visible.contains(key));
        self.blocks.finish_frame();
    }
}

/// Byte ranges of the case-insensitive occurrences of `query` in `text`.
pub fn find_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let lower = text.to_lowercase();
    // Lowercasing can change byte lengths (rare); then only exact-case matches are safe.
    let (hay, needle) = if lower.len() == text.len() { (lower.as_str(), q.as_str()) } else { (text, query) };
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(pos) = hay[from..].find(needle) {
        let start = from + pos;
        let end = start + needle.len();
        if text.is_char_boundary(start) && text.is_char_boundary(end) {
            out.push(start..end);
        }
        from = end;
    }
    out
}

/// Parsed Markdown per card key (`msg-12`, `tl-rep-3`…), reused while the text is unchanged so a
/// new log entry doesn't re-parse every card on screen.
#[derive(Default)]
struct BlockCache {
    map: HashMap<String, (u64, Rc<Vec<MdBlock>>)>,
    seen: HashSet<String>,
}

impl BlockCache {
    fn begin_frame(&mut self, clear: bool) {
        if clear {
            self.map.clear();
        }
        self.seen.clear();
    }

    fn finish_frame(&mut self) {
        let seen = &self.seen;
        self.map.retain(|key, _| seen.contains(key));
    }

    fn get(&mut self, key: &str, text: &str, parse: impl FnOnce(&str) -> Vec<MdBlock>) -> Rc<Vec<MdBlock>> {
        let hash = content_hash(text);
        self.seen.insert(key.to_string());
        if let Some((h, blocks)) = self.map.get(key)
            && *h == hash
        {
            return blocks.clone();
        }
        let blocks = Rc::new(parse(text));
        self.map.insert(key.to_string(), (hash, blocks.clone()));
        blocks
    }
}

fn content_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// How many text blocks a scope keeps before the ones not on screen are dropped. The activity
/// feed only draws visible rows; keeping the rest preserves selections and parsed Markdown while
/// scrolling around.
const KEEP_VIEWS: usize = 1500;

impl MarkdownTextCache {
    pub fn begin_frame(&self, scope: String) {
        let mut state = self.state.borrow_mut();
        let new_scope = state.scope != scope;
        if new_scope {
            state.views.clear();
            state.plots.clear();
            state.flows.clear();
            *self.sources.borrow_mut() = Sources::default();
            self.group.reset();
            state.scope = scope;
        } else if state.views.len() > KEEP_VIEWS {
            // `visible` still holds what the last frame drew.
            state.prune();
        }
        state.plots.values().for_each(|plot| plot.scroll.begin_frame());
        state.flows.values().for_each(|plot| plot.scroll.begin_frame());
        state.visible.clear();
        state.highlight.clear();
        state.blocks.begin_frame(new_scope);
        self.group.begin_frame();
    }

    /// Highlights `query` in everything rendered until the next `begin_frame`.
    pub fn set_highlight(&self, query: &str) {
        self.state.borrow_mut().highlight = query.trim().to_lowercase();
    }

    /// What the height of feed row `row` (`RowId::num`) depends on besides its texts: what is opened
    /// of its drawings, and which of them got their layout since it was measured.
    pub fn figures_sig(&self, row: u64) -> u64 {
        self.sources.borrow().sig(row) ^ self.layouts_sig(|plot| plot.row() == row)
    }

    /// Changes when a drawing appears where "그림 준비 중…" was, in any row.
    pub fn drawn_sig(&self) -> u64 {
        self.layouts_sig(|_| true)
    }

    fn layouts_sig(&self, of: impl Fn(&FlowPlot) -> bool) -> u64 {
        // In any order.
        self.state.borrow().flows.values().filter(|plot| of(plot)).fold(0, |sig, plot| sig ^ plot.sig())
    }

    /// The flowchart that was folded since the last frame, for whoever scrolls these texts.
    pub fn take_folded(&self) -> Option<Folded> {
        self.sources.borrow_mut().take_folded()
    }

    /// The same in a plain scrolled place, whose rows are all laid out every frame: what is under the
    /// folded flowchart stays where it is.
    pub fn keep_in_view(&self, scroll: &ScrollHandle) {
        if let Some(folded) = self.take_folded() {
            let at = scroll.offset();
            scroll.set_offset(point(at.x, (at.y + px(folded.by)).min(px(0.))));
        }
    }

    /// Whether the search has a hit in `text`.
    fn is_found(&self, text: &str) -> bool {
        !find_ranges(text, &self.state.borrow().highlight).is_empty()
    }

    fn plot(&self, key: &str) -> Rc<Plot> {
        self.state.borrow_mut().plots.entry(key.into()).or_default().clone()
    }

    pub(super) fn flow(&self, key: &str) -> Rc<FlowPlot> {
        let plot = self.state.borrow_mut().flows.entry(key.into()).or_default().clone();
        plot.set_row(self.group.row());
        plot
    }

    /// Drops everything this frame did not draw. Only for views built entirely inside `render`;
    /// a lazily drawn list relies on `begin_frame` instead.
    pub fn finish_frame(&self) {
        self.state.borrow_mut().prune();
    }

    /// The parsed blocks of `text`, cached under `key` until the text changes.
    fn blocks(&self, key: &str, text: &str, options: InlineOptions) -> Rc<Vec<MdBlock>> {
        let key = format!("{key}:draft={}", options.draft);
        self.state.borrow_mut().blocks.get(&key, text, |text| {
            if options.draft { parse_markdown_with_options(text, options) } else { parse_markdown(text) }
        })
    }

    pub fn plain(&self, key: &str, text: &str, cx: &mut Context<GraphEditor>) -> Entity<TextInput> {
        self.styled(key, text, Vec::new(), Vec::new(), Piece::Block, cx)
    }

    fn styled(
        &self,
        key: &str,
        text: &str,
        spans: Vec<TextStyleSpan>,
        links: Vec<TextLink>,
        piece: Piece,
        cx: &mut Context<GraphEditor>,
    ) -> Entity<TextInput> {
        let mut state = self.state.borrow_mut();
        state.visible.insert(key.to_string());
        let mut spans = spans;
        if !state.highlight.is_empty() {
            for range in find_ranges(text, &state.highlight) {
                spans.push(TextStyleSpan {
                    range,
                    color: Some(rgb(TEXT).into()),
                    bg: Some(alpha(AMBER, 0x66).into()),
                    ..Default::default()
                });
            }
        }
        if let Some(view) = state.views.get(key) {
            view.view.update(cx, |input, cx| {
                input.set_read_only_styled(text, spans, cx);
                input.set_links(links, cx);
            });
            self.group.add(&view.view, piece);
            return view.view.clone();
        }
        let view = cx.new(|cx| TextInput::read_only_styled(cx, text, spans).in_group(&self.group));
        view.update(cx, |input, cx| input.set_links(links, cx));
        let link = cx.subscribe(&view, |this, _, event: &LinkClicked, cx| this.open_web_link(&event.0, false, cx));
        self.group.add(&view, piece);
        state.views.insert(key.to_string(), CachedText { view: view.clone(), _link: link });
        view
    }
}

/// Converts a `file:///C:/.../src/editor.rs#L10-L20` URL (or raw path) into a concise label
/// like `editor.rs:L10-L20` or `editor.rs`.
pub fn shorten_file_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("file:///")
        .or_else(|| trimmed.strip_prefix("file://"))
        .or_else(|| trimmed.strip_prefix("FILE:///"))
        .unwrap_or(trimmed);
    let (path_part, fragment) = match without_scheme.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (without_scheme, None),
    };
    let clean_path = path_part.trim_end_matches(['/', '\\']);
    let basename = clean_path.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(clean_path);
    let decoded = basename.replace("%20", " ");
    match fragment.filter(|f| !f.is_empty()) {
        Some(frag) => format!("{decoded}:{frag}"),
        None => decoded,
    }
}

fn looks_like_raw_path(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("file://")
        || t.contains(":\\")
        || t.contains(":/")
        || t.starts_with('/')
        || t.matches('/').count() >= 3
        || t.matches('\\').count() >= 2
}

/// Parses inline Markdown into visible text, style ranges and independent web destinations.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_inline(input: &str) -> RichText {
    parse_inline_with_options(input, InlineOptions::default())
}

// The block parser shares its link budget; drafts will use this standalone entry point.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_inline_with_options(input: &str, options: InlineOptions) -> RichText {
    let mut budget = links::MAX_LINKS;
    parse_inline_inner(input, options, None, &mut budget)
}

fn append_styled(rt: &mut RichText, text: &str, style: Option<InlineStyle>) {
    let start = rt.plain.len();
    rt.plain.push_str(text);
    if start == rt.plain.len() {
        return;
    }
    if let Some(style) = style {
        if let Some(last) = rt.spans.last_mut()
            && last.style == style
            && last.range.end == start
        {
            last.range.end = rt.plain.len();
        } else {
            rt.spans.push(StyledSpan { range: start..rt.plain.len(), style });
        }
    }
}

fn append_rich(rt: &mut RichText, mut inner: RichText) {
    let offset = rt.plain.len();
    rt.plain.push_str(&inner.plain);
    for span in &mut inner.spans {
        span.range = span.range.start + offset..span.range.end + offset;
    }
    for link in &mut inner.links {
        link.range = link.range.start + offset..link.range.end + offset;
    }
    rt.spans.extend(inner.spans);
    rt.links.extend(inner.links);
}

fn append_web_link(
    rt: &mut RichText,
    display: &str,
    url: String,
    base: Option<InlineStyle>,
    note: Option<String>,
    budget: &mut usize,
) {
    if *budget == 0 || display.is_empty() {
        append_styled(rt, display, base);
        return;
    }
    *budget -= 1;
    let style = match base {
        Some(InlineStyle::Bold) => InlineStyle::BoldLink,
        Some(InlineStyle::Italic) => InlineStyle::ItalicLink,
        Some(InlineStyle::Strikethrough) => InlineStyle::StrikethroughLink,
        Some(InlineStyle::Code) => InlineStyle::CodeLink,
        Some(InlineStyle::BoldCode) => InlineStyle::BoldCodeLink,
        _ => InlineStyle::Link,
    };
    let start = rt.plain.len();
    append_styled(rt, display, Some(style));
    rt.links.push(WebLink { range: start..rt.plain.len(), url, host_note: note.clone() });
    if let Some(note) = note {
        append_styled(rt, &format!(" {note}"), Some(InlineStyle::HostNote));
    }
}

fn append_code(rt: &mut RichText, content: &str, style: InlineStyle, budget: &mut usize) {
    append_styled(rt, " ", Some(style));
    let mut offset = 0;
    for link in links::find_bare_web_urls(content, true) {
        append_styled(rt, &content[offset..link.range.start], Some(style));
        let display = content[link.range.clone()].replace("\\_", "_");
        append_web_link(rt, &display, link.url, Some(style), None, budget);
        offset = link.range.end;
    }
    append_styled(rt, &content[offset..], Some(style));
    append_styled(rt, " ", Some(style));
}

fn parse_inline_inner(input: &str, options: InlineOptions, base: Option<InlineStyle>, budget: &mut usize) -> RichText {
    let mut rt = RichText { plain: String::with_capacity(input.len()), spans: Vec::new(), links: Vec::new() };
    let bare = links::find_bare_web_urls(input, !options.draft);
    let mut next_bare = 0;
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &input[i..];
        while bare.get(next_bare).is_some_and(|link| link.range.start < i) {
            next_bare += 1;
        }

        if base.is_none() && bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if matches!(next, b'\\' | b'`' | b'*' | b'_' | b'[' | b']' | b'(' | b')' | b'~' | b'#') {
                append_styled(&mut rt, &char::from(next).to_string(), base);
                i += 2;
                continue;
            }
        }

        if base.is_none() && bytes[i] == b'`' {
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            let after_open = i + ticks;
            let delim = &input[i..after_open];
            if let Some(rel_end) = input[after_open..].find(delim) {
                let code_raw = &input[after_open..after_open + rel_end];
                if !code_raw.contains('\n') {
                    let content =
                        if ticks >= 2 && code_raw.starts_with(' ') && code_raw.ends_with(' ') && code_raw.len() >= 2 {
                            &code_raw[1..code_raw.len() - 1]
                        } else {
                            code_raw
                        };
                    append_code(&mut rt, content, InlineStyle::Code, budget);
                    i = after_open + rel_end + ticks;
                    continue;
                }
            }
        }

        if bytes[i] == b'['
            && let Some((label, destination, consumed)) = parse_md_link(rest)
        {
            let label = &unescape_image_alt(label);
            let url = md_link_destination(destination).unwrap_or(destination);
            let is_file = url.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"));
            if is_file {
                let display = if label.trim().is_empty() || looks_like_raw_path(label) {
                    shorten_file_ref(url)
                } else {
                    label.trim().to_string()
                };
                let display = crate::attachments::attachment_badge_name(&display, url);
                append_styled(&mut rt, &format!(" {display} "), Some(InlineStyle::FileLink));
            } else {
                let label = links::clean_link_text(label.trim());
                let display = if label.is_empty() { url.to_string() } else { label };
                if let Some(actual) = links::check_web_url(url) {
                    let note = links::host_note(&display, &actual);
                    append_web_link(&mut rt, &display, actual, base, note, budget);
                } else {
                    append_styled(&mut rt, &format!("{display} ({url})"), base);
                }
            }
            i += consumed;
            continue;
        }

        if rest.starts_with('<')
            && let Some(end) = rest.find('>')
        {
            let destination = &rest[1..end];
            if destination.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
                || destination.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
            {
                if let Some(url) = links::check_web_url(destination) {
                    append_web_link(&mut rt, destination, url, base, None, budget);
                } else {
                    append_styled(&mut rt, &rest[..end + 1], base);
                }
                i += end + 1;
                continue;
            }
        }

        if let Some(link) = bare.get(next_bare)
            && link.range.start == i
        {
            let display = input[link.range.clone()].replace("\\_", "_");
            append_web_link(&mut rt, &display, link.url.clone(), base, None, budget);
            i = link.range.end;
            next_bare += 1;
            continue;
        }

        if (rest.starts_with("file:///") || rest.starts_with("FILE:///"))
            && let Some(end_rel) = find_bare_url_end(rest)
        {
            let label = shorten_file_ref(&rest[..end_rel]);
            let label = crate::attachments::attachment_badge_name(&label, &rest[..end_rel]);
            append_styled(&mut rt, &format!(" {label} "), Some(InlineStyle::FileLink));
            i += end_rel;
            continue;
        }

        // Emphasis keeps its existing text treatment; only links inside are parsed again.
        if base.is_none() && (rest.starts_with("**") || rest.starts_with("__")) && rest.len() > 4 {
            let marker = &rest[..2];
            let prev_is_word = input[..i].chars().next_back().is_some_and(is_word_char);
            let rel_end = if marker == "__" {
                if prev_is_word { None } else { find_underscore_bold_closing(&rest[2..]) }
            } else {
                find_inline_closing(&rest[2..], marker)
            };
            if let Some(rel_end) = rel_end {
                let inner = &rest[2..2 + rel_end];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    if inner.starts_with('`')
                        && inner.ends_with('`')
                        && inner.len() > 2
                        && !inner[1..inner.len() - 1].contains('`')
                    {
                        append_code(&mut rt, &inner[1..inner.len() - 1], InlineStyle::BoldCode, budget);
                    } else {
                        append_rich(
                            &mut rt,
                            parse_inline_inner(inner, InlineOptions::default(), Some(InlineStyle::Bold), budget),
                        );
                    }
                    i += 2 + rel_end + 2;
                    continue;
                }
            }
        }

        if base.is_none()
            && rest.starts_with("~~")
            && rest.len() > 4
            && let Some(rel_end) = find_inline_closing(&rest[2..], "~~")
        {
            let inner = &rest[2..2 + rel_end];
            if !inner.is_empty() {
                append_rich(
                    &mut rt,
                    parse_inline_inner(inner, InlineOptions::default(), Some(InlineStyle::Strikethrough), budget),
                );
                i += 2 + rel_end + 2;
                continue;
            }
        }

        if base.is_none()
            && bytes[i] == b'*'
            && !rest.starts_with("**")
            && rest.len() > 2
            && let Some(rel_end) = find_inline_closing(&rest[1..], "*")
        {
            let inner = &rest[1..1 + rel_end];
            if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                append_rich(
                    &mut rt,
                    parse_inline_inner(inner, InlineOptions::default(), Some(InlineStyle::Italic), budget),
                );
                i += 1 + rel_end + 1;
                continue;
            }
        }

        let ch = rest.chars().next().unwrap();
        append_styled(&mut rt, &ch.to_string(), base);
        i += ch.len_utf8();
    }
    rt
}

fn md_link_destination(destination: &str) -> Option<&str> {
    if let Some(inner) = destination.strip_prefix('<') {
        let end = inner.find('>')?;
        let suffix = inner[end + 1..].trim();
        return (suffix.is_empty() || (suffix.starts_with('"') && suffix.ends_with('"'))).then_some(&inner[..end]);
    }
    for (index, ch) in destination.char_indices() {
        if ch.is_whitespace() {
            let suffix = destination[index..].trim();
            if suffix.len() >= 2 && suffix.starts_with('"') && suffix.ends_with('"') {
                return Some(destination[..index].trim_end());
            }
        }
    }
    Some(destination)
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn find_inline_closing(s: &str, marker: &str) -> Option<usize> {
    let line_end = s.find('\n').unwrap_or(s.len());
    s[..line_end].find(marker)
}

/// Finds a closing `__` on the current line whose following char is not alphanumeric or `_`.
fn find_underscore_bold_closing(s: &str) -> Option<usize> {
    let line_end = s.find('\n').unwrap_or(s.len());
    let line = &s[..line_end];
    let mut search_from = 0;
    while let Some(rel) = line[search_from..].find("__") {
        let pos = search_from + rel;
        let after = &line[pos + 2..];
        let next_is_word = after.chars().next().is_some_and(is_word_char);
        if pos > 0 && !next_is_word {
            return Some(pos);
        }
        search_from = pos + 2;
    }
    None
}

fn parse_md_link(s: &str) -> Option<(&str, &str, usize)> {
    // `\]` is part of the label (an attachment named `보고서[1].pdf` is written `보고서\[1\].pdf`).
    let bytes = s.as_bytes();
    let mut cursor = 1;
    let close_bracket = loop {
        match bytes.get(cursor)? {
            b'\\' if bytes.get(cursor + 1).is_some_and(|next| b"\\[]".contains(next)) => cursor += 2,
            b']' => break cursor,
            _ => cursor += 1,
        }
    };
    let after = &s[close_bracket + 1..];
    if !after.starts_with('(') {
        return None;
    }
    let label = &s[1..close_bracket];
    if label.contains('\n') {
        return None;
    }
    let url_part = &after[1..];
    let mut depth = 0usize;
    let mut close_paren = None;
    let mut in_angle = false;
    let mut in_title = false;
    let mut escaped = false;
    for (idx, ch) in url_part.char_indices() {
        if ch == '\n' {
            return None;
        }
        if in_title {
            if ch == '"' && !escaped {
                in_title = false;
            }
            escaped = ch == '\\' && !escaped;
            continue;
        }
        if in_angle {
            in_angle = ch != '>';
            continue;
        }
        if ch == '<' && idx == 0 {
            in_angle = true;
            continue;
        }
        if ch == '"' && depth == 0 && url_part[..idx].chars().next_back().is_some_and(char::is_whitespace) {
            in_title = true;
            continue;
        }
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    close_paren = Some(idx);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let close_paren = close_paren?;
    let url = url_part[..close_paren].trim();
    if url.is_empty() {
        return None;
    }
    let consumed = close_bracket + 1 + 1 + close_paren + 1;
    Some((label, url, consumed))
}

fn parse_image(line: &str) -> Option<(&str, &str)> {
    let image = line.trim().strip_prefix("![")?;
    if image.contains(['\r', '\n']) {
        return None;
    }
    let bytes = image.as_bytes();
    let mut cursor = 0;
    let mut brackets = 1usize;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' if bytes.get(cursor + 1).is_some_and(|next| b"\\[]".contains(next)) => {
                cursor += 2;
                continue;
            }
            b'[' => brackets += 1,
            b']' => {
                brackets -= 1;
                if brackets == 0 {
                    break;
                }
            }
            _ => {}
        }
        cursor += 1;
    }
    if brackets != 0 {
        return None;
    }
    let alt = &image[..cursor];
    let destination = image[cursor + 1..].strip_prefix('(')?.trim_start();
    if destination.starts_with('<') {
        let end = destination.find('>')?;
        return (end > 1 && destination[end + 1..].trim() == ")").then_some((alt, &destination[..end + 1]));
    }
    let mut parentheses = 0usize;
    for (index, ch) in destination.char_indices() {
        match ch {
            '(' => parentheses += 1,
            ')' if parentheses == 0 => {
                let target = destination[..index].trim();
                return (!target.is_empty() && destination[index + 1..].trim().is_empty()).then_some((alt, target));
            }
            ')' => parentheses -= 1,
            _ => {}
        }
    }
    None
}

fn unescape_image_alt(alt: &str) -> String {
    let mut chars = alt.chars().peekable();
    let mut plain = String::with_capacity(alt.len());
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek().is_some_and(|next| matches!(next, '\\' | '[' | ']')) {
            plain.push(chars.next().unwrap());
        } else {
            plain.push(ch);
        }
    }
    plain
}

fn decode_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim().trim_start_matches('<').trim_end_matches('>');
    let is_file_url = raw.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"));
    let path = if is_file_url {
        &raw[7..]
    } else {
        if raw.contains("://") {
            return None;
        }
        raw
    };
    let path = if is_file_url { path.split(['#', '?']).next().unwrap_or(path) } else { path };
    let mut decoded = Vec::with_capacity(path.len());
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16))
        {
            decoded.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    let bytes = decoded.as_bytes();
    let path = if is_file_url
        && bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && matches!(bytes[3], b'/' | b'\\')
    {
        &decoded[1..]
    } else {
        decoded.as_str()
    };
    (!path.is_empty() && !path.contains('\0')).then(|| PathBuf::from(path))
}

fn local_image_path(target: &str) -> Option<PathBuf> {
    local_image_path_with(
        target,
        super::remote_images::is_remote(),
        &crate::attachments::attachments_dir(),
        Path::is_file,
        |path| super::remote_images::resolve(target, path),
    )
}

fn read_image_locally(remote: bool, path: &Path, attachments: &Path) -> bool {
    !remote
        || path.strip_prefix(attachments).is_ok_and(|relative| {
            !relative.as_os_str().is_empty() && relative.components().all(|part| matches!(part, Component::Normal(_)))
        })
}

fn local_image_path_with(
    target: &str,
    remote: bool,
    attachments: &Path,
    is_file: impl Fn(&Path) -> bool,
    fetch: impl Fn(&Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    if super::remote_images::is_network_or_device_target(target) {
        return None;
    }
    let path = decode_path(target)?;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp") {
        return None;
    }
    // A remote machine's file is shown from its local cached copy.
    if read_image_locally(remote, &path, attachments) && is_file(&path) { Some(path) } else { fetch(&path) }
}

fn find_bare_url_end(s: &str) -> Option<usize> {
    let mut end = 0;
    for (idx, ch) in s.char_indices() {
        if ch.is_whitespace() || matches!(ch, ')' | ']' | '>' | '"' | '\'' | ',' | ';') {
            break;
        }
        end = idx + ch.len_utf8();
    }
    (end > "file:///".len()).then_some(end)
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        if let Some(m) = marker {
            if m != ch {
                return false;
            }
        } else {
            marker = Some(ch);
        }
        count += 1;
    }
    count >= 3
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    Some((hashes as u8, title))
}

fn parse_bullet(line: &str) -> Option<(usize, &'static str, &str)> {
    let spaces = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .fold(0usize, |acc, b| acc + if b == b'\t' { 2 } else { 1 });
    let rest = line.trim_start();
    let body = rest.strip_prefix("- ").or_else(|| rest.strip_prefix("* ")).or_else(|| rest.strip_prefix("+ "))?;
    let indent = (spaces / 2).min(4);
    if let Some(task) = body.strip_prefix("[x] ").or_else(|| body.strip_prefix("[X] ")) {
        return Some((indent, "☑", task));
    }
    if let Some(task) = body.strip_prefix("[ ] ") {
        return Some((indent, "☐", task));
    }
    let marker = if indent == 0 { "•" } else { "◦" };
    Some((indent, marker, body))
}

fn parse_numbered(line: &str) -> Option<(usize, String, &str)> {
    let spaces = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .fold(0usize, |acc, b| acc + if b == b'\t' { 2 } else { 1 });
    let rest = line.trim_start();
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let after = &rest[digits..];
    let body = after.strip_prefix(". ").or_else(|| after.strip_prefix(") "))?;
    Some(((spaces / 2).min(4), format!("{}.", &rest[..digits]), body))
}

fn split_table_cells(line: &str) -> Vec<&str> {
    let t = line.trim();
    let inner = t.strip_prefix('|').unwrap_or(t);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(str::trim).collect()
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let cells = split_table_cells(trimmed);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim();
            !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) && c.contains('-')
        })
}

fn is_block_starter(lines: &[&str], idx: usize) -> bool {
    let line = lines[idx];
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    fence::opens(line)
        || is_horizontal_rule(trimmed)
        || parse_heading(trimmed).is_some()
        || trimmed.starts_with('>')
        || parse_bullet(line).is_some()
        || parse_numbered(line).is_some()
        || parse_image(trimmed).is_some()
        || (idx + 1 < lines.len() && trimmed.contains('|') && is_table_separator(lines[idx + 1]))
}

/// Parses a Markdown document into structured blocks ready for GPUI rendering.
pub fn parse_markdown(input: &str) -> Vec<MdBlock> {
    parse_markdown_with_options(input, InlineOptions::default())
}

pub fn parse_markdown_with_options(input: &str, options: InlineOptions) -> Vec<MdBlock> {
    let normalized = input.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut blocks = Vec::new();
    let mut budget = links::MAX_LINKS;
    // The last line of a draft may go on until its line break comes.
    let growing = options.draft && !normalized.ends_with('\n');
    let trailing_space = normalized.chars().next_back().is_some_and(char::is_whitespace);
    let mut inline = |text: &str, at_end: bool| {
        let options = InlineOptions { draft: options.draft && at_end && !trailing_space };
        parse_inline_inner(text, options, None, &mut budget)
    };
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block
        if let Some(block) = fence::block(&lines, i, growing) {
            // One on a list item's line: the item keeps its marker, above the block.
            if let Some(item) = block.item {
                if let Some((indent, marker, body)) = parse_bullet(item) {
                    blocks.push(MdBlock::BulletItem { indent, marker, text: inline(body.trim(), false) });
                } else if let Some((indent, number, body)) = parse_numbered(item) {
                    blocks.push(MdBlock::NumberedItem { indent, number, text: inline(body.trim(), false) });
                }
            }
            blocks.push(MdBlock::CodeBlock {
                lang: block.lang.to_string(),
                code: block.code.join("\n"),
                closed: block.closed,
                in_item: block.item.is_some(),
                source_bytes: block.source_bytes,
                written: Lang::of(block.lang, block.item.is_some()).map(|_| lines[i..block.next].join("\n")),
            });
            i = block.next;
            continue;
        }

        if let Some((alt, target)) = parse_image(trimmed) {
            blocks.push(MdBlock::Image { alt: unescape_image_alt(alt), target: target.to_string() });
            i += 1;
            continue;
        }

        // Horizontal rule
        if is_horizontal_rule(trimmed) {
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }

        // Heading
        if let Some((level, title)) = parse_heading(trimmed) {
            blocks.push(MdBlock::Heading {
                level,
                text: inline(title, i + 1 == lines.len() && normalized.ends_with(title)),
            });
            i += 1;
            continue;
        }

        // Table
        if i + 1 < lines.len() && trimmed.contains('|') && is_table_separator(lines[i + 1]) {
            let headers: Vec<RichText> =
                split_table_cells(trimmed).into_iter().map(|cell| inline(cell, false)).collect();
            let col_count = headers.len();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_trim = lines[i].trim();
                if row_trim.is_empty() || !row_trim.contains('|') || fence::opens(lines[i]) {
                    break;
                }
                let row_cells = split_table_cells(row_trim);
                let row_count = row_cells.len();
                let mut cells: Vec<RichText> = row_cells
                    .into_iter()
                    .enumerate()
                    .map(|(column, cell)| {
                        inline(cell, i + 1 == lines.len() && column + 1 == row_count && normalized.ends_with(cell))
                    })
                    .collect();
                cells.truncate(col_count);
                while cells.len() < col_count {
                    cells.push(RichText { plain: String::new(), spans: Vec::new(), links: Vec::new() });
                }
                rows.push(cells);
                i += 1;
            }
            blocks.push(MdBlock::Table { headers, rows });
            continue;
        }

        // Blockquote
        if trimmed.starts_with('>') {
            let mut q_lines = Vec::new();
            while i < lines.len() {
                let qt = lines[i].trim_start();
                if let Some(after) = qt.strip_prefix('>') {
                    q_lines.push(after.strip_prefix(' ').unwrap_or(after));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::Quote(inline(&q_lines.join("\n"), i == lines.len())));
            continue;
        }

        // Bullet list item
        if let Some((indent, marker, body)) = parse_bullet(line) {
            blocks.push(MdBlock::BulletItem { indent, marker, text: inline(body, i + 1 == lines.len()) });
            i += 1;
            continue;
        }

        // Ordered list item
        if let Some((indent, number, body)) = parse_numbered(line) {
            blocks.push(MdBlock::NumberedItem { indent, number, text: inline(body, i + 1 == lines.len()) });
            i += 1;
            continue;
        }

        // Paragraph: group consecutive plain lines until blank line or next block starter
        let mut para = vec![line.trim_end()];
        i += 1;
        while i < lines.len() && !is_block_starter(&lines, i) {
            para.push(lines[i].trim_end());
            i += 1;
        }
        blocks.push(MdBlock::Paragraph(inline(&para.join("\n"), i == lines.len())));
    }

    blocks
}

fn rich_text_element(
    key: &str,
    rt: &RichText,
    piece: Piece,
    cache: &MarkdownTextCache,
    cx: &mut Context<GraphEditor>,
) -> Entity<TextInput> {
    let spans = rt
        .spans
        .iter()
        .map(|s| {
            let style = match s.style {
                InlineStyle::Bold => TextStyleSpan { bold: true, color: Some(rgb(TEXT).into()), ..Default::default() },
                InlineStyle::BoldCode => TextStyleSpan {
                    bold: true,
                    monospace: true,
                    color: Some(rgb(AMBER).into()),
                    bg: Some(rgb(INLINE_CODE_BG).into()),
                    ..Default::default()
                },
                InlineStyle::Italic => {
                    TextStyleSpan { italic: true, color: Some(rgb(MUTED).into()), ..Default::default() }
                }
                InlineStyle::Code => TextStyleSpan {
                    monospace: true,
                    color: Some(rgb(AMBER).into()),
                    bg: Some(rgb(INLINE_CODE_BG).into()),
                    ..Default::default()
                },
                InlineStyle::Link => {
                    TextStyleSpan { color: Some(rgb(BLUE).into()), underline: true, ..Default::default() }
                }
                InlineStyle::BoldLink => {
                    TextStyleSpan { bold: true, color: Some(rgb(BLUE).into()), underline: true, ..Default::default() }
                }
                InlineStyle::ItalicLink => {
                    TextStyleSpan { italic: true, color: Some(rgb(BLUE).into()), underline: true, ..Default::default() }
                }
                InlineStyle::StrikethroughLink => TextStyleSpan {
                    strikethrough: true,
                    color: Some(rgb(BLUE).into()),
                    underline: true,
                    ..Default::default()
                },
                InlineStyle::CodeLink | InlineStyle::BoldCodeLink => TextStyleSpan {
                    bold: s.style == InlineStyle::BoldCodeLink,
                    monospace: true,
                    color: Some(rgb(AMBER).into()),
                    bg: Some(rgb(INLINE_CODE_BG).into()),
                    underline: true,
                    ..Default::default()
                },
                InlineStyle::HostNote => TextStyleSpan { color: Some(rgb(MUTED).into()), ..Default::default() },
                InlineStyle::FileLink => TextStyleSpan {
                    color: Some(rgb(BLUE).into()),
                    bg: Some(alpha(BLUE, 0x22).into()),
                    weight: Some(FontWeight::MEDIUM),
                    ..Default::default()
                },
                InlineStyle::Strikethrough => {
                    TextStyleSpan { color: Some(rgb(FAINT).into()), strikethrough: true, ..Default::default() }
                }
            };
            TextStyleSpan { range: s.range.clone(), ..style }
        })
        .collect();
    let links =
        rt.links.iter().map(|link| TextLink { range: link.range.clone(), url: link.url.clone().into() }).collect();
    cache.styled(key, &rt.plain, spans, links, piece, cx)
}

/// Renders Markdown into structured GPUI elements with copy buttons on code blocks. `place`: whether
/// drawings are drawn there, by the table in docs/drawing-spec.md 1.4.
pub fn render_markdown(
    id_prefix: &str,
    text: &str,
    place: Place,
    copied_key: Option<&str>,
    cache: &MarkdownTextCache,
    cx: &mut Context<GraphEditor>,
) -> AnyElement {
    render_markdown_in(id_prefix, text, place, copied_key, cache, TEXT, cx)
}

/// The same for a closing text (5.2 of `docs/reply-rules-spec.md`), which is always whole: with the
/// text in the muted color instead of full contrast.
pub fn render_markdown_muted(
    id_prefix: &str,
    text: &str,
    copied_key: Option<&str>,
    cache: &MarkdownTextCache,
    cx: &mut Context<GraphEditor>,
) -> AnyElement {
    render_markdown_in(id_prefix, text, Place::Finished, copied_key, cache, MUTED, cx)
}

/// Draws `text`'s blocks; `body`: the color of their text.
fn render_markdown_in(
    id_prefix: &str,
    text: &str,
    place: Place,
    copied_key: Option<&str>,
    cache: &MarkdownTextCache,
    body: u32,
    cx: &mut Context<GraphEditor>,
) -> AnyElement {
    let blocks = cache.blocks(id_prefix, text, InlineOptions { draft: place == Place::Draft });
    if blocks.is_empty() {
        return div()
            .text_size(px(FS_BODY))
            .text_color(rgb(MUTED))
            .child(cache.plain(id_prefix, text, cx))
            .into_any_element();
    }

    let mut figures = Figures::new(place);
    let mut container = div().w_full().min_w_0().flex().flex_col().gap_2();

    for (idx, block) in blocks.iter().enumerate() {
        let key = format!("{id_prefix}-block-{idx}");
        let el: AnyElement = match block {
            MdBlock::Heading { level, text } => {
                let mut h = div().w_full().min_w_0().line_height(relative(1.35));
                h = match *level {
                    1 => h
                        .pt_1p5()
                        .pb_1()
                        .border_b_1()
                        .border_color(alpha(BORDER, 0xaa))
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(body)),
                    2 => h.pt_1p5().text_size(px(FS_TITLE)).font_weight(FontWeight::BOLD).text_color(rgb(body)),
                    3 => h.pt_1().text_size(px(FS_BODY)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(ACCENT_SOFT)),
                    _ => h.pt_0p5().text_size(px(FS_BODY)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(MUTED)),
                };
                h.child(rich_text_element(&key, text, Piece::Block, cache, cx)).into_any_element()
            }
            MdBlock::Paragraph(rt) => div()
                .w_full()
                .min_w_0()
                .text_size(px(FS_BODY))
                .line_height(relative(1.6))
                .text_color(rgb(body))
                .child(rich_text_element(&key, rt, Piece::Block, cache, cx))
                .into_any_element(),
            MdBlock::CodeBlock { lang, code, closed, in_item, source_bytes, written } => {
                let shown = figures.next(lang, code, *closed, *in_item, |lang| figure::read(lang, code, *source_bytes));
                let copy_id = format!("{id_prefix}-code-{idx}");
                let is_copied = copied_key == Some(copy_id.as_str());
                let copies = {
                    let (key, code) = (copy_id.clone(), code.clone());
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.copy_text(key.clone(), code.clone(), cx);
                    })
                };
                let source = |cx: &mut Context<GraphEditor>| {
                    div()
                        .w_full()
                        .min_w_0()
                        .px_3()
                        .py_2p5()
                        .font_family(MONO)
                        .text_size(px(FS_BODY_SM))
                        .line_height(relative(1.5))
                        .text_color(rgb(body))
                        .child(cache.plain(&key, code, cx))
                };
                let el = match (shown, written) {
                    (Shown::Writing(lang), _) => figure::writing(lang).into_any_element(),
                    (Shown::Figure(drawn), Some(written)) => {
                        // Opens or folds what is kept under `part`. `folds`: this folds that drawing.
                        let toggle = |part: String,
                                      label,
                                      folds: Option<Rc<FlowPlot>>,
                                      cx: &mut Context<GraphEditor>| {
                            let id = SharedString::from(format!("{part}-source"));
                            let (sources, row, written) = (cache.sources.clone(), cache.group.row(), written.clone());
                            header_button(id, label, false).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                let mut sources = sources.borrow_mut();
                                sources.toggle(&part, row, &written);
                                folds.iter().for_each(|plot| sources.folded(row, plot.hidden()));
                                cx.notify();
                            }))
                        };
                        let open = |part: &str| cache.sources.borrow().shows(part, written);
                        let source_open = open(&key);
                        let label = if source_open { "그림 보기" } else { "원문 보기" };
                        let copy = header_button(SharedString::from(copy_id), "원문 복사", is_copied);
                        let buttons = figure::buttons(toggle(key.clone(), label, None, cx), copy.on_click(copies));
                        let title = figure::figure_title(drawn.lang(), cache.is_found(written));
                        let framed = figure::code_box(title, buttons);
                        if source_open {
                            framed.child(source(cx)).into_any_element()
                        } else {
                            // Under the same key as the code: one of the two is in the group.
                            let piece = cache.styled(&key, written, Vec::new(), Vec::new(), Piece::Figure, cx);
                            let drawing = match drawn {
                                Figure::Chart(chart) => figure::drawing(&chart, cache.plot(&key)),
                                Figure::Flow(flow) => {
                                    let (whole, plot) = (format!("{key}-whole"), cache.flow(&key));
                                    let open = open(&whole);
                                    let label = if open { "접기 ▴" } else { "전체 펼치기 ▾" };
                                    let button = toggle(whole, label, open.then(|| plot.clone()), cx);
                                    figure::flow_drawing(&flow, plot, open, button)
                                }
                            };
                            figure::selectable(framed.child(drawing), piece, &cache.group)
                        }
                    }
                    (shown, _) => {
                        let label = if lang.is_empty() { "code".to_string() } else { lang.clone() };
                        let title = div().text_size(px(FS_META)).font_family(MONO).text_color(rgb(MUTED)).child(label);
                        let why = if let Shown::Code(why) = shown { Some(figure::reason(why)) } else { None };
                        figure::code_box(title, copy_button(SharedString::from(copy_id), is_copied).on_click(copies))
                            .children(why)
                            .child(source(cx))
                            .into_any_element()
                    }
                };
                div().w_full().min_w_0().my_0p5().child(el).into_any_element()
            }
            MdBlock::Image { alt, target } => {
                let filename = decode_path(target)
                    .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| target.clone());
                let caption =
                    if alt.trim().is_empty() || *alt == filename { filename } else { format!("{alt} · {filename}") };
                let missing = format!("🖼 이미지 없음: {caption}");
                let shown = local_image_path(target)
                    .and_then(|path| super::image_view::message_image(format!("{key}-image"), &path, 320., cx));
                if let Some(picture) = shown {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().w_full().flex().child(picture))
                        .child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(cache.plain(
                            &format!("{key}-caption"),
                            &caption,
                            cx,
                        )))
                        .into_any_element()
                } else {
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(CODE_BG))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_size(px(FS_BODY_SM))
                        .text_color(rgb(MUTED))
                        .child(cache.plain(&key, &missing, cx))
                        .into_any_element()
                }
            }
            MdBlock::BulletItem { indent, marker, text } => {
                let mark = if *marker == "•" { "-" } else { *marker };
                let piece = Piece::Item(format!("{}{mark} ", "  ".repeat(*indent)));
                let pad = (*indent as f32) * 14.0;
                let marker_color = match *marker {
                    "☑" => rgb(super::theme::GREEN),
                    "•" => rgb(ACCENT),
                    _ => rgb(MUTED),
                };
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(pad))
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .w(px(12.))
                            .text_size(px(FS_BODY))
                            .line_height(relative(1.55))
                            .text_color(marker_color)
                            .child(*marker),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(FS_BODY))
                            .line_height(relative(1.55))
                            .text_color(rgb(body))
                            .child(rich_text_element(&key, text, piece, cache, cx)),
                    )
                    .into_any_element()
            }
            MdBlock::NumberedItem { indent, number, text } => {
                let piece = Piece::Item(format!("{}{number} ", "  ".repeat(*indent)));
                let pad = (*indent as f32) * 14.0;
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(pad))
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(18.))
                            .text_size(px(FS_BODY_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(relative(1.7))
                            .text_color(rgb(MUTED))
                            .child(number.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(FS_BODY))
                            .line_height(relative(1.55))
                            .text_color(rgb(body))
                            .child(rich_text_element(&key, text, piece, cache, cx)),
                    )
                    .into_any_element()
            }
            MdBlock::Quote(rt) => div()
                .w_full()
                .min_w_0()
                .pl_3()
                .pr_2p5()
                .py_1p5()
                .rounded_r_md()
                .bg(alpha(RAISED, 0x44))
                .border_l_2()
                .border_color(alpha(ACCENT, 0x99))
                .text_size(px(FS_BODY))
                .line_height(relative(1.55))
                .text_color(rgb(MUTED))
                .child(rich_text_element(&key, rt, Piece::Block, cache, cx))
                .into_any_element(),
            MdBlock::Rule => div().my_1().h(px(1.)).w_full().bg(rgb(BORDER)).into_any_element(),
            MdBlock::Table { headers, rows } => {
                let header_row =
                    div().w_full().flex().bg(rgb(CODE_HEADER_BG)).border_b_1().border_color(rgb(BORDER)).children(
                        headers.iter().enumerate().map(|(col, h)| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_2p5()
                                .py_1p5()
                                .text_size(px(FS_BODY_SM))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(body))
                                .child(rich_text_element(&format!("{key}-header-{col}"), h, Piece::Cell(0), cache, cx))
                        }),
                    );
                // `parse_markdown` already pads/truncates every row to the header's width.
                let body_rows = rows.iter().enumerate().map(|(r_idx, row)| {
                    div()
                        .w_full()
                        .flex()
                        .when(r_idx % 2 == 1, |d| d.bg(alpha(RAISED, 0x33)))
                        .border_t_1()
                        .border_color(alpha(BORDER, 0x88))
                        .children(row.iter().enumerate().map(|(col, cell)| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_2p5()
                                .py_1p5()
                                .text_size(px(FS_BODY_SM))
                                .line_height(relative(1.45))
                                .text_color(rgb(MUTED))
                                .child(rich_text_element(
                                    &format!("{key}-row-{r_idx}-cell-{col}"),
                                    cell,
                                    Piece::Cell(r_idx + 1),
                                    cache,
                                    cx,
                                ))
                        }))
                });
                div()
                    .w_full()
                    .min_w_0()
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(rgb(CODE_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .child(header_row)
                    .children(body_rows)
                    .into_any_element()
            }
        };
        container = container.child(el);
    }

    container.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_path_and_file_url_image_blocks() {
        let blocks =
            parse_markdown("앞 문단\n![화면](C:\\path\\to\\shot.png)\n![alt](file:///C:/path/shot.png)\n뒤 문단");
        assert_eq!(
            blocks,
            vec![
                MdBlock::Paragraph(parse_inline("앞 문단")),
                MdBlock::Image { alt: "화면".into(), target: r"C:\path\to\shot.png".into() },
                MdBlock::Image { alt: "alt".into(), target: "file:///C:/path/shot.png".into() },
                MdBlock::Paragraph(parse_inline("뒤 문단")),
            ]
        );
    }

    #[test]
    fn image_blocks_preserve_spaces_parentheses_and_code() {
        let blocks = parse_markdown(
            "  ![shot](<C:/my folder/shot (1).PNG>)  \n\n![unix](/tmp/shot.png)\n\n```md\n![code](C:\\shot.png)\n```",
        );
        assert_eq!(blocks[0], MdBlock::Image { alt: "shot".into(), target: "<C:/my folder/shot (1).PNG>".into() });
        assert_eq!(blocks[1], MdBlock::Image { alt: "unix".into(), target: "/tmp/shot.png".into() });
        assert!(matches!(&blocks[2], MdBlock::CodeBlock { code, .. } if code == r"![code](C:\shot.png)"));
        assert!(parse_image("![alt](C:/shot.png) trailing text").is_none());
        assert!(parse_image("![alt](C:/shot.png").is_none());
    }

    #[test]
    fn image_alt_supports_escaped_and_nested_brackets() {
        let blocks = parse_markdown(
            r"![사진 \[붙여넣기\] (1).PNG](<file:///C:/shot%20%281%29.PNG>)
![nested [label]](C:/shot.png)
![literal \\ and \] bracket](<C:/shot (1.png>)",
        );
        assert_eq!(
            blocks,
            vec![
                MdBlock::Image {
                    alt: "사진 [붙여넣기] (1).PNG".into(),
                    target: "<file:///C:/shot%20%281%29.PNG>".into(),
                },
                MdBlock::Image { alt: "nested [label]".into(), target: "C:/shot.png".into() },
                MdBlock::Image { alt: r"literal \ and ] bracket".into(), target: "<C:/shot (1.png>".into() },
            ]
        );
        assert!(parse_image(r"![unclosed \]](C:/shot.png").is_none());
        assert!(parse_image("![alt](<C:/shot.png>) trailing").is_none());
    }

    #[test]
    fn composed_attachments_render_and_resolve_special_filenames() {
        let filename = format!(
            "ai-graph-markdown-{}-{} 사진 [붙여넣기] (1) literal %20 #1.PNG",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        );
        let path = std::env::temp_dir().join(&filename);
        std::fs::write(&path, []).unwrap();
        let message = crate::attachments::compose_message_with_images(
            "첨부 이미지를 확인해 주세요.",
            std::slice::from_ref(&path),
        );
        let blocks = parse_markdown(&message);
        let images: Vec<_> = blocks
            .iter()
            .filter_map(|block| match block {
                MdBlock::Image { alt, target } => Some((alt.clone(), local_image_path(target))),
                _ => None,
            })
            .collect();
        std::fs::remove_file(&path).unwrap();

        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0], MdBlock::Paragraph(parse_inline("첨부 이미지를 확인해 주세요.")));
        assert_eq!(images, vec![(filename, Some(path))]);
        assert!(message.contains(r"\[붙여넣기\]"));
        assert!(message.contains("%25"));
        assert!(message.contains("%23"));
    }

    #[test]
    fn decodes_local_image_paths_without_changing_absolute_roots() {
        assert_eq!(
            decode_path("file:///C:/my%20folder/%ED%95%9C%EA%B8%80.png"),
            Some(PathBuf::from("C:/my folder/한글.png"))
        );
        assert_eq!(decode_path("FILE:///C:/shot%20(1).png#preview"), Some(PathBuf::from("C:/shot (1).png")));
        assert_eq!(decode_path("file:///tmp/shot%20one.png"), Some(PathBuf::from("/tmp/shot one.png")));
        assert_eq!(decode_path(r"C:\my folder\shot.png"), Some(PathBuf::from(r"C:\my folder\shot.png")));
        assert_eq!(decode_path("/tmp/a+b%20c.png"), Some(PathBuf::from("/tmp/a+b c.png")));
        assert_eq!(decode_path("https://example.com/shot.png"), None);
        assert_eq!(decode_path("file:///C:/bad%00name.png"), None);
        assert!(local_image_path("Cargo.toml").is_none());
        assert!(local_image_path("this-image-does-not-exist.png").is_none());
    }

    #[test]
    fn rejected_image_targets_never_check_files_or_resolve_remote_images() {
        let local_calls = std::cell::Cell::new(0);
        let remote_calls = std::cell::Cell::new(0);
        for target in [
            r"\\서버\공유\a.png",
            "//서버/공유/a.png",
            r"\\?\UNC\서버\공유\a.png",
            r"\\.\pipe\a.png",
            "file://서버/공유/a.png",
            "file:///%5C%5Cserver/a.png",
            "%5C%5Cserver/a.png",
            r"/\서버/a.png",
            "<file://서버/공유/a.png>",
            r" <\\서버\공유\a.png> ",
            "<file:///%5C%5Cserver/a.png>",
            "file:///tmp/a%00.png",
            "file:///tmp/a%0A.png",
            "\n/tmp/a.png",
        ] {
            assert_eq!(
                local_image_path_with(
                    target,
                    false,
                    Path::new("/local/attachments"),
                    |_| {
                        local_calls.set(local_calls.get() + 1);
                        true
                    },
                    |_| {
                        remote_calls.set(remote_calls.get() + 1);
                        Some(PathBuf::from("cached.png"))
                    },
                ),
                None,
                "{target:?}"
            );
        }
        assert_eq!(local_calls.get(), 0);
        assert_eq!(remote_calls.get(), 0);
    }

    #[test]
    fn local_image_targets_keep_their_paths_and_can_resolve_remotely() {
        for (target, expected) in [
            ("file:///C:/my%20folder/a.png", "C:/my folder/a.png"),
            ("file:///home/me/a.png", "/home/me/a.png"),
            ("/home/me/a.png", "/home/me/a.png"),
            (r"C:\my folder\a.png", r"C:\my folder\a.png"),
            ("file://localhost/home/me/a.png", "localhost/home/me/a.png"),
            ("<file:///tmp/a%20b.png>", "/tmp/a b.png"),
            ("%255C%255Cserver/a.png", "%5C%5Cserver/a.png"),
            ("file:///%255C%255Cserver/a.png", "/%5C%5Cserver/a.png"),
        ] {
            let expected = PathBuf::from(expected);
            let local_calls = std::cell::Cell::new(0);
            let remote_calls = std::cell::Cell::new(0);
            for exists in [true, false] {
                assert_eq!(
                    local_image_path_with(
                        target,
                        false,
                        Path::new("/local/attachments"),
                        |path| {
                            assert_eq!(path, expected);
                            local_calls.set(local_calls.get() + 1);
                            exists
                        },
                        |path| {
                            assert_eq!(path, expected);
                            remote_calls.set(remote_calls.get() + 1);
                            Some(PathBuf::from("cached.png"))
                        },
                    ),
                    Some(if exists { expected.clone() } else { PathBuf::from("cached.png") }),
                    "{target:?}"
                );
            }
            assert_eq!(local_calls.get(), 2);
            assert_eq!(remote_calls.get(), 1);
        }
    }

    #[test]
    fn remote_graphs_only_read_this_pcs_attachment_paths_locally() {
        let attachments = Path::new("/local/attachments");
        for (path, local_on_remote) in [
            ("/local/attachments/paste-1.png", true),
            ("/local/attachments/nested/paste-1.png", true),
            ("/local/attachments/../private.png", false),
            ("/local/attachments/nested/../../private.png", false),
            ("/local/attachments-other/paste-1.png", false),
            ("/remote/attachments/paste-1.png", false),
            ("/home/me/same-path-on-both-pcs.png", false),
            ("relative.png", false),
        ] {
            assert!(read_image_locally(false, Path::new(path), attachments), "{path}");
            assert_eq!(read_image_locally(true, Path::new(path), attachments), local_on_remote, "{path}");
        }
    }

    #[test]
    fn remote_graph_images_do_not_probe_colliding_local_paths() {
        let attachments = Path::new("/local/attachments");
        for (remote, target, expected_path, expected_local_calls, expected_remote_calls) in [
            (true, "file:///home/me/same.png", "cached.png", 0, 1),
            (true, "file:///local/attachments/paste-1.png", "/local/attachments/paste-1.png", 1, 0),
            (false, "file:///home/me/same.png", "/home/me/same.png", 1, 0),
        ] {
            let local_calls = std::cell::Cell::new(0);
            let remote_calls = std::cell::Cell::new(0);
            assert_eq!(
                local_image_path_with(
                    target,
                    remote,
                    attachments,
                    |_| {
                        local_calls.set(local_calls.get() + 1);
                        true
                    },
                    |_| {
                        remote_calls.set(remote_calls.get() + 1);
                        Some(PathBuf::from("cached.png"))
                    },
                ),
                Some(PathBuf::from(expected_path)),
                "remote={remote}, target={target}"
            );
            assert_eq!(local_calls.get(), expected_local_calls, "remote={remote}, target={target}");
            assert_eq!(remote_calls.get(), expected_remote_calls, "remote={remote}, target={target}");
        }
    }

    #[test]
    fn local_image_requires_an_existing_supported_file() {
        let path = std::env::temp_dir().join(format!(
            "ai-graph-image-{}-{}.PNG",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        ));
        std::fs::write(&path, []).unwrap();
        let resolved = local_image_path(&path.to_string_lossy());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(resolved.as_ref(), Some(&path));
        assert!(local_image_path(&path.to_string_lossy()).is_none());
    }

    #[test]
    fn parses_headings_lists_code_quotes_and_rules() {
        let md = "\
### 요약
일반 **굵은** 문장과 `inline_code` 포함.

- 첫 번째 항목
  - 중첩 항목
- [x] 완료된 작업
1. 순서 목록

> 인용문 테스트

```rust
fn hello() {
    println!(\"hi\");
}
```
---
";
        let blocks = parse_markdown(md);
        assert!(matches!(blocks[0], MdBlock::Heading { level: 3, .. }));
        assert!(matches!(blocks[1], MdBlock::Paragraph(_)));
        assert!(matches!(blocks[2], MdBlock::BulletItem { indent: 0, marker: "•", .. }));
        assert!(matches!(blocks[3], MdBlock::BulletItem { indent: 1, marker: "◦", .. }));
        assert!(matches!(blocks[4], MdBlock::BulletItem { indent: 0, marker: "☑", .. }));
        assert!(matches!(blocks[5], MdBlock::NumberedItem { indent: 0, ref number, .. } if number == "1."));
        assert!(matches!(blocks[6], MdBlock::Quote(_)));
        assert!(
            matches!(blocks[7], MdBlock::CodeBlock { ref lang, ref code, .. } if lang == "rust" && code.contains("fn hello"))
        );
        assert_eq!(blocks[8], MdBlock::Rule);
    }

    #[test]
    fn attachment_badges_change_only_the_visible_copy_name() {
        let root = crate::attachments::attachments_dir();
        let path = root.join("2026-12").join("1798022771422-0-메모.txt");
        let message = crate::attachments::compose_message("read it", &[], &[path]);
        let original = message.clone();
        let rich = parse_inline(&message);
        assert!(rich.plain.contains("메모.txt"));
        assert!(!rich.plain.contains("1798022771422-0-"));
        assert_eq!(message, original, "the link sent to the agent stays unchanged");
        assert!(message.contains("1798022771422-0-"));
        assert_eq!(rich.spans.iter().filter(|span| span.style == InlineStyle::FileLink).count(), 1);
    }

    #[test]
    fn cleans_file_links_and_bare_file_urls() {
        let rt = parse_inline(
            "수정된 파일: [editor.rs](file:///C:/Users/hyeon/projects/ai-graph/src/editor.rs#L10-L20) 및 file:///C:/Users/hyeon/projects/ai-graph/src/text_input.rs",
        );
        assert!(!rt.plain.contains("file:///"));
        assert!(rt.plain.contains("editor.rs"));
        assert!(rt.plain.contains("text_input.rs"));
        let file_spans: Vec<_> = rt.spans.iter().filter(|s| s.style == InlineStyle::FileLink).collect();
        assert_eq!(file_spans.len(), 2);
        assert!(rt.links.is_empty());
    }

    #[test]
    fn web_links_keep_visible_byte_ranges_and_normalized_destinations() {
        for (input, visible, linked, url, style) in [
            (
                "앞 https://a.com/b. 뒤",
                "앞 https://a.com/b. 뒤",
                "https://a.com/b",
                "https://a.com/b",
                InlineStyle::Link,
            ),
            (r"https://a.com/a\_b", "https://a.com/a_b", "https://a.com/a_b", "https://a.com/a_b", InlineStyle::Link),
            ("[글](https://a.com)", "글", "글", "https://a.com/", InlineStyle::Link),
            ("[글](<https://a.com> \"제목\")", "글", "글", "https://a.com/", InlineStyle::Link),
            ("[글](https://a.com \"닫는 ) 제목\")", "글", "글", "https://a.com/", InlineStyle::Link),
            (
                "<https://a.com/한국어>",
                "https://a.com/한국어",
                "https://a.com/한국어",
                "https://a.com/%ED%95%9C%EA%B5%AD%EC%96%B4",
                InlineStyle::Link,
            ),
            ("**[글](https://a.com)**", "글", "글", "https://a.com/", InlineStyle::BoldLink),
            ("**https://a.com**", "https://a.com", "https://a.com", "https://a.com/", InlineStyle::BoldLink),
            ("*[글](https://a.com)*", "글", "글", "https://a.com/", InlineStyle::ItalicLink),
            ("~~https://a.com~~", "https://a.com", "https://a.com", "https://a.com/", InlineStyle::StrikethroughLink),
            (
                "`curl https://a.com/x`",
                " curl https://a.com/x ",
                "https://a.com/x",
                "https://a.com/x",
                InlineStyle::CodeLink,
            ),
            (
                "**`curl https://a.com/x`**",
                " curl https://a.com/x ",
                "https://a.com/x",
                "https://a.com/x",
                InlineStyle::BoldCodeLink,
            ),
        ] {
            let rt = parse_inline(input);
            assert_eq!(rt.plain, visible, "{input}");
            assert_eq!(rt.links.len(), 1, "{input}");
            let start = visible.find(linked).unwrap();
            assert_eq!(rt.links[0].range, start..start + linked.len(), "{input}");
            assert_eq!(rt.links[0].url, url, "{input}");
            assert!(rt.spans.iter().any(|s| s.range == rt.links[0].range && s.style == style), "{input}");
        }
    }

    #[test]
    fn markdown_block_kinds_all_keep_web_destinations() {
        for input in [
            "앞 https://a.com/b 뒤",
            "# 앞 https://a.com/b 뒤",
            "- 앞 https://a.com/b 뒤",
            "1. 앞 https://a.com/b 뒤",
            "> 앞 https://a.com/b 뒤",
            "| 앞 https://a.com/b 뒤 |\n| --- |\n| 앞 https://a.com/b 뒤 |",
        ] {
            let blocks = parse_markdown(input);
            let texts: Vec<_> = blocks
                .iter()
                .flat_map(|block| match block {
                    MdBlock::Paragraph(text)
                    | MdBlock::Heading { text, .. }
                    | MdBlock::BulletItem { text, .. }
                    | MdBlock::NumberedItem { text, .. }
                    | MdBlock::Quote(text) => vec![text],
                    MdBlock::Table { headers, rows } => headers.iter().chain(rows.iter().flatten()).collect(),
                    _ => panic!("unexpected block: {block:?}"),
                })
                .collect();
            assert!(!texts.is_empty());
            for rt in texts {
                assert_eq!(rt.links.len(), 1, "{input}");
                assert_eq!(&rt.plain[rt.links[0].range.clone()], "https://a.com/b");
                assert_eq!(rt.links[0].url, "https://a.com/b");
            }
        }
    }

    #[test]
    fn invalid_destinations_remain_visible_without_link_styling() {
        for (input, visible) in [
            ("[글](javascript:alert(1))", "글 (javascript:alert(1))"),
            ("[글](mailto:a@b.com)", "글 (mailto:a@b.com)"),
            ("[글](https://a.com/a b)", "글 (https://a.com/a b)"),
            ("[글](https://github.com@evil.com)", "글 (https://github.com@evil.com)"),
        ] {
            let rt = parse_inline(input);
            assert_eq!(rt.plain, visible);
            assert!(rt.links.is_empty());
            assert!(rt.spans.is_empty());
        }
    }

    #[test]
    fn labels_are_not_linkified_and_host_notes_are_visible_separate_text() {
        let rt = parse_inline("[https://github.com](https://evil.com)");
        assert_eq!(rt.plain, "https://github.com (evil.com)");
        assert_eq!(rt.links.len(), 1);
        assert_eq!(&rt.plain[rt.links[0].range.clone()], "https://github.com");
        assert_eq!(rt.links[0].url, "https://evil.com/");
        assert_eq!(rt.links[0].host_note.as_deref(), Some("(evil.com)"));
        assert!(
            rt.spans
                .iter()
                .any(|span| span.style == InlineStyle::HostNote && &rt.plain[span.range.clone()] == " (evil.com)")
        );
        let cleaned = parse_inline("[git\u{200b}hub.com](https://evil.com)");
        assert_eq!(cleaned.plain, "github.com (evil.com)");
        let changed = parse_inline("[https://github.com](https://other.com)");
        assert_ne!(rt.links, changed.links);
    }

    #[test]
    fn draft_inline_options_delay_only_bare_addresses_at_the_end() {
        let options = InlineOptions { draft: true };
        assert!(parse_inline_with_options("앞 https://a.com/b", options).links.is_empty());
        assert_eq!(parse_inline_with_options("앞 https://a.com/b ", options).links.len(), 1);
        assert_eq!(parse_inline_with_options("앞 https://a.com/b\n", options).links.len(), 1);
        assert_eq!(parse_inline_with_options("[글](https://a.com/b)", options).links.len(), 1);
        assert_eq!(parse_inline_with_options("<https://a.com/b>", options).links.len(), 1);
        assert_eq!(parse_inline("앞 https://a.com/b").links.len(), 1);
        assert_eq!(parse_inline(&"[글](https://a.com/) ".repeat(501)).links.len(), 500);
        let blocks = parse_markdown(&"https://a.com/\n\n".repeat(501));
        let count: usize = blocks
            .iter()
            .map(|block| match block {
                MdBlock::Paragraph(text) => text.links.len(),
                _ => unreachable!(),
            })
            .sum();
        assert_eq!(count, 500);
    }

    #[test]
    fn draft_blocks_delay_only_the_document_end_and_cache_options_separately() {
        let draft = InlineOptions { draft: true };
        for input in ["https://a.com/b", "# https://a.com/b", "- https://a.com/b", "> https://a.com/b"] {
            let cache = MarkdownTextCache::default();
            let unfinished = cache.blocks("same", input, draft);
            let completed = cache.blocks("same", input, InlineOptions::default());
            let text = |block: &MdBlock| match block {
                MdBlock::Paragraph(text)
                | MdBlock::Heading { text, .. }
                | MdBlock::BulletItem { text, .. }
                | MdBlock::Quote(text) => text.links.len(),
                _ => unreachable!(),
            };
            assert_eq!(text(&unfinished[0]), 0, "{input}");
            assert_eq!(text(&completed[0]), 1, "{input}");
            assert_eq!(text(&parse_markdown_with_options(&format!("{input} "), draft)[0]), 1);
        }
        let blocks = parse_markdown_with_options("https://a.com/\n\nhttps://a.com/", draft);
        assert!(matches!(&blocks[0], MdBlock::Paragraph(text) if text.links.len() == 1));
        assert!(matches!(&blocks[1], MdBlock::Paragraph(text) if text.links.is_empty()));
    }

    #[test]
    fn draft_table_uses_the_unfinished_rows_actual_last_cell() {
        let base = "| PR | 상태 | 비고 |\n| --- | --- | --- |\n| https://github.com/ab";
        let count = |input: &str, draft| {
            let blocks = parse_markdown_with_options(input, InlineOptions { draft });
            let MdBlock::Table { rows, .. } = &blocks[0] else { panic!("expected table") };
            assert_eq!(rows[0].len(), 3);
            rows.iter().flatten().map(|text| text.links.len()).sum::<usize>()
        };
        assert_eq!(count(base, true), 0);
        assert_eq!(count(base, false), 1);
        for suffix in [" |", " | 대기", "\n", " "] {
            assert_eq!(count(&format!("{base}{suffix}"), true), 1, "{suffix:?}");
        }
        let second = format!("{base} | https://a.com/new");
        assert_eq!(count(&second, true), 1);
        assert_eq!(count(&second, false), 2);
        assert_eq!(count(&format!("{second} |"), true), 2);
    }

    #[test]
    fn random_inline_text_keeps_utf8_boundaries_without_panics() {
        let start = ThreadTime::now();
        let pieces = [
            "한글",
            "서버",
            "é",
            "і",
            "😀",
            "[",
            "]",
            "(",
            ")",
            "*",
            "_",
            "`",
            "~",
            "\\",
            "<",
            ">",
            " ",
            "\n",
            "…",
            "a.com",
            "https://",
            "http://",
            "github.com",
            "\u{202e}",
            "/wiki/도로",
            "/를",
            "{id}",
        ];
        let mut seed = 0x912a_8aee_4101_bccdu64;
        for index in 0..100_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let count = (seed % 12) as usize;
            let mut text = match index % 3 {
                0 => "http://서버:3000/",
                1 => "https://한글.kr/",
                _ => "",
            }
            .to_string();
            for _ in 0..count {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                text.push_str(pieces[(seed as usize) % pieces.len()]);
            }
            let rt = parse_inline_with_options(&text, InlineOptions { draft: index % 2 == 0 });
            for range in rt.spans.iter().map(|span| &span.range).chain(rt.links.iter().map(|link| &link.range)) {
                assert!(range.start < range.end && range.end <= rt.plain.len());
                assert!(rt.plain.is_char_boundary(range.start) && rt.plain.is_char_boundary(range.end));
            }
            for link in links::find_bare_web_urls(&text, true) {
                assert!(text.is_char_boundary(link.range.start) && text.is_char_boundary(link.range.end));
            }
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
    }

    /// The time this thread has run, where the system tells it: what a loop costs, not how busy
    /// the machine is with other tests. Elsewhere the wall clock.
    struct ThreadTime(std::time::Duration, std::time::Instant);

    impl ThreadTime {
        fn now() -> Self {
            Self(Self::cpu().unwrap_or_default(), std::time::Instant::now())
        }

        fn elapsed(&self) -> std::time::Duration {
            Self::cpu().map_or_else(|| self.1.elapsed(), |cpu| cpu.saturating_sub(self.0))
        }

        #[cfg(unix)]
        fn cpu() -> Option<std::time::Duration> {
            let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: `t` is a valid timespec for the call to fill.
            let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) } == 0;
            ok.then(|| std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
        }

        #[cfg(not(unix))]
        fn cpu() -> Option<std::time::Duration> {
            None
        }
    }

    /// qa: an attachment named `보고서[1].pdf` showed as the link's source instead of a badge.
    #[test]
    fn a_file_link_whose_label_has_escaped_brackets_is_a_badge() {
        let rt = parse_inline("보기: [보고서 \\[1\\].pdf](<file:///tmp/%EB%B3%B4%EA%B3%A0%EC%84%9C%20%5B1%5D.pdf>) 끝");
        assert_eq!(rt.plain, "보기:  보고서 [1].pdf  끝");
        assert!(
            rt.spans
                .iter()
                .any(|s| s.style == InlineStyle::FileLink && &rt.plain[s.range.clone()] == " 보고서 [1].pdf ")
        );
        // An unescaped `]` still ends the label, and a web link's label loses its escapes too.
        assert!(parse_inline("[a]b](https://example.com)").plain.contains("b]("));
        assert!(parse_inline("[x \\[1\\]](https://example.com)").plain.starts_with("x [1]"));
    }

    #[test]
    fn shortens_file_link_when_label_is_full_path() {
        let rt = parse_inline("[C:/Users/hyeon/src/theme.rs](file:///C:/Users/hyeon/src/theme.rs#L42)");
        assert!(rt.plain.contains("theme.rs:L42"));
        assert!(!rt.plain.contains("Users"));
    }

    #[test]
    fn inline_spans_are_sorted_non_overlapping_and_valid_utf8() {
        let rt = parse_inline("한글 **굵게** 그리고 `코드_123` *기울임* ~~취소~~ [링크](https://example.com) 😀");
        let mut prev_end = 0;
        for span in &rt.spans {
            assert!(span.range.start >= prev_end, "overlapping or unsorted span: {:?}", span);
            assert!(span.range.start < span.range.end);
            assert!(span.range.end <= rt.plain.len());
            assert!(rt.plain.is_char_boundary(span.range.start));
            assert!(rt.plain.is_char_boundary(span.range.end));
            prev_end = span.range.end;
        }
        assert_eq!(rt.spans.len(), 5);
    }

    #[test]
    fn parses_markdown_table_and_unclosed_code_fence() {
        let md = "\
| 항목 | 상태 |
| --- | --- |
| UI | 완료 |

```ts
const x = 1;
";
        let blocks = parse_markdown(md);
        assert_eq!(blocks.len(), 2);
        match &blocks[0] {
            MdBlock::Table { headers, rows } => {
                assert_eq!(headers.len(), 2);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0][1].plain, "완료");
            }
            other => panic!("expected table, got {:?}", other),
        }
        assert!(matches!(&blocks[1], MdBlock::CodeBlock { lang, code, .. } if lang == "ts" && code == "const x = 1;"));
    }

    /// The blocks of `text` in short: `code rust "a\nb"`, with `open` when it isn't closed and
    /// `in item` when it opened on an item's line.
    fn shapes(text: &str, draft: bool) -> Vec<String> {
        parse_markdown_with_options(text, InlineOptions { draft })
            .iter()
            .map(|block| match block {
                MdBlock::CodeBlock { lang, code, closed, in_item, .. } => {
                    let open = if *closed { "" } else { " open" };
                    let item = if *in_item { " in item" } else { "" };
                    format!("code {lang} {code:?}{open}{item}")
                }
                MdBlock::BulletItem { indent, marker, text } => format!("{indent} {marker} {}", text.plain),
                MdBlock::NumberedItem { indent, number, text } => format!("{indent} {number} {}", text.plain),
                MdBlock::Paragraph(text) => format!("p {}", text.plain),
                MdBlock::Quote(text) => format!("> {}", text.plain),
                MdBlock::Heading { text, .. } => format!("# {}", text.plain),
                MdBlock::Table { headers, rows } => format!("table {}x{}", headers.len(), rows.len()),
                other => format!("{other:?}"),
            })
            .collect()
    }

    /// What a selected drawing is copied as.
    #[test]
    fn a_chart_keeps_its_block_as_written() {
        let kept = |text: &str| -> Vec<(usize, Option<String>)> {
            let blocks = parse_markdown(text).into_iter();
            let kept = blocks.filter_map(|block| match block {
                MdBlock::CodeBlock { source_bytes, written, .. } => Some((source_bytes, written)),
                _ => None,
            });
            kept.collect()
        };
        let block = "  ~~~~Chart  x\n\t{}\n\n    []\n ~~~~~ ";
        let text = format!("앞\n{block}\n뒤\n\n```rust\na\n```\n- ```chart\n  {{}}\n  ```\n```chart\n{{}}\n```");
        let all = [(11, Some(block.to_string())), (1, None), (4, None), (2, Some("```chart\n{}\n```".to_string()))];
        assert_eq!(kept(&text), all);
        assert_eq!(kept(&text.replace('\n', "\r\n")), all);
    }

    #[test]
    fn an_indented_code_block_is_code_without_its_indentation() {
        for (text, blocks) in [
            ("   ```rust\n   a\n     b\n   ```\n뒤", &["code rust \"a\\n  b\"", "p 뒤"][..]),
            ("- 하나\n    ```rust\n    a\n      b\n    ```\n- 둘", &["0 • 하나", "code rust \"a\\n  b\"", "0 • 둘"]),
            ("1. 하나\n\n\t```\n\ta\n\t\tb\n\t```\n2. 둘", &["0 1. 하나", "code  \"a\\n\\tb\"", "0 2. 둘"]),
            ("            ```\n            a\n            ```", &["code  \"a\""]),
            // 13 columns: text, and so is its closing line, unless that is indented less.
            (
                "             ```\n             a\n             ```",
                &["p              ```\n             a\n             ```"],
            ),
            ("             ```\na\n```\nb", &["p              ```\na", "code  \"b\" open"]),
            // It ends the text before it, as one at the line's start does.
            ("앞 글\n      ~~~\n      a\n      ~~~\n뒤 글", &["p 앞 글", "code  \"a\"", "p 뒤 글"]),
            ("  ```\r\n  a\r\n  ```\r\n뒤", &["code  \"a\"", "p 뒤"]),
        ] {
            assert_eq!(shapes(text, false), blocks, "{text:?}");
        }
    }

    #[test]
    fn a_code_block_on_an_items_line_keeps_the_items_marker() {
        for (item, shown) in [
            ("- ", "0 • "),
            ("* ", "0 • "),
            ("+ ", "0 • "),
            ("  - ", "1 ◦ "),
            ("- [ ] ", "0 ☐ "),
            ("- [x] ", "0 ☑ "),
            ("1. ", "0 1. "),
            ("1) ", "0 1. "),
            ("-   ", "0 • "),
            // Only bullets have task marks here; a numbered item shows its own as written.
            ("1. [ ] ", "0 1. [ ]"),
        ] {
            let text = format!("{item}```chart\n{{}}\n```\n- 다음\n3. 셋");
            assert_eq!(shapes(&text, false), [shown, "code chart \"{}\" in item", "0 • 다음", "0 3. 셋"], "{text:?}");
        }
        // The item's columns go from the lines too.
        assert_eq!(
            shapes("1. ```rust\n   a\n     b\n   ```\n2. ~~~\n   c\n   ~~~", false),
            ["0 1. ", "code rust \"a\\n  b\" in item", "0 2. ", "code  \"c\" in item"]
        );
        // Lines indented less than the opening one's mark keep their places to each other.
        for (text, marker, item) in [
            ("- [ ] ```py\n  def f():\n      return 1\n  ```", Some("0 ☐ "), " in item"),
            ("- ```py\ndef f():\n    return 1\n```", Some("0 • "), " in item"),
            ("    ```py\ndef f():\n    return 1\n```", None, ""),
        ] {
            let code = format!("code py \"def f():\\n    return 1\"{item}");
            let blocks: Vec<&str> = marker.into_iter().chain([code.as_str()]).collect();
            assert_eq!(shapes(text, false), blocks, "{text:?}");
        }
        // Inline code that only looks like an opening line, in an item and indented.
        assert_eq!(shapes("- ```a``` 뒤\n- 둘", false), [&format!("0 • {}", parse_inline("`a` 뒤").plain), "0 • 둘"]);
        assert_eq!(shapes("    ```a``` 뒤", false), [format!("p {}", parse_inline("    `a` 뒤").plain)]);
    }

    #[test]
    fn a_block_inside_a_longer_fence_or_a_quote_is_not_a_block() {
        assert_eq!(
            shapes("````text\n```chart\n{}\n```\n````\n뒤", false),
            ["code text \"```chart\\n{}\\n```\"", "p 뒤"]
        );
        let quote = shapes("> ```chart\n> {}\n> ```\n뒤", false);
        assert_eq!(quote.len(), 2, "{quote:?}");
        assert!(quote[0].starts_with("> ") && quote[1] == "p 뒤", "{quote:?}");
    }

    #[test]
    fn a_drafts_code_block_closes_with_the_line_break_and_looks_the_same() {
        for (text, finished, draft) in [
            ("```chart\n{}", false, false),
            ("```chart\n{}\n```", true, false),
            ("```chart\n{}\n```\n", true, true),
            ("```chart\r\n{}\r\n```\r", true, false),
            ("```chart\r\n{}\r\n```\r\n", true, true),
            // A space is not a line break.
            ("```chart\n{}\n``` ", true, false),
        ] {
            let block = |closed: bool| [format!("code chart \"{{}}\"{}", if closed { "" } else { " open" })];
            assert_eq!(shapes(text, false), block(finished), "{text:?}");
            assert_eq!(shapes(text, true), block(draft), "{text:?}");
        }
        assert_eq!(shapes("```\na\n```\n뒤", true), ["code  \"a\"", "p 뒤"]);
    }

    /// The backend goes through a message's lines with `fence::block` alone, the inbox folds the
    /// reply, and here is what the user sees opened: all three have the same code blocks.
    #[test]
    fn every_reader_of_a_message_finds_the_same_code_blocks() {
        let kinds = [
            "```",
            "```chart",
            "```mermaid",
            "flowchart TD",
            "~~~",
            "````text",
            "    ```",
            "\t\t\t\t```",
            "- ```",
            "  1. ~~~",
            "- [ ] ```a|b",
            "```a```",
            "~~~ a | b",
            "> ```",
            "| a | b |",
            "|---|---|",
            "- 목록",
            "글",
            "# 제목",
            "",
            "    글",
            "-\t```",
            "---",
            "\u{200B}```",
            "![그림](a.png)",
        ];
        let mut seed = 7u64;
        for _ in 0..20_000 {
            let mut next = |n: usize| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize % n
            };
            let count = 1 + next(8);
            let text = (0..count).map(|_| kinds[next(kinds.len())]).collect::<Vec<_>>().join("\n");
            let shown: Vec<_> = parse_markdown(&text)
                .into_iter()
                .filter_map(|block| match block {
                    MdBlock::CodeBlock { lang, code, closed, in_item, .. } => Some((lang, code, closed, in_item)),
                    _ => None,
                })
                .collect();
            let lines: Vec<&str> = text.lines().collect();
            let (mut found, mut at) = (Vec::new(), 0);
            while at < lines.len() {
                let Some(b) = fence::block(&lines, at, false) else {
                    at += 1;
                    continue;
                };
                found.push((b.lang.to_string(), b.code.join("\n"), b.closed, b.item.is_some()));
                at = b.next;
            }
            assert_eq!(found, shown, "{text:?}");
            let glance = crate::inbox::view::reply_glance(&text, false);
            let folded: usize = ["(코드 ", "(차트", "(순서도)"].iter().map(|name| glance.matches(name).count()).sum();
            assert_eq!(folded, shown.len(), "{text:?}\n{glance}");
        }
    }

    #[test]
    fn underscore_bold_preserves_intraword_identifiers() {
        let ident = parse_inline("도구 mcp__graph__send_message 와 foo__bar__baz 호출");
        assert_eq!(ident.plain, "도구 mcp__graph__send_message 와 foo__bar__baz 호출");
        assert!(ident.spans.is_empty());

        let unclosed_word = parse_inline("앞 __foo__bar 뒤");
        assert_eq!(unclosed_word.plain, "앞 __foo__bar 뒤");
        assert!(unclosed_word.spans.is_empty());

        let valid = parse_inline("정상 __강조__ 와 (__굵게__) 그리고 한**글**강조");
        assert_eq!(valid.plain, "정상 강조 와 (굵게) 그리고 한글강조");
        let bolds: Vec<&str> = valid
            .spans
            .iter()
            .filter(|s| s.style == InlineStyle::Bold)
            .map(|s| &valid.plain[s.range.clone()])
            .collect();
        assert_eq!(bolds, vec!["강조", "굵게", "글"]);
    }

    #[test]
    fn normalizes_table_rows_to_header_column_count() {
        let md = "\
| A | B | C |
| --- | --- | --- |
| 1 |
| 1 | 2 | 3 | 4 |
";
        let blocks = parse_markdown(md);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            MdBlock::Table { headers, rows } => {
                assert_eq!(headers.len(), 3);
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].len(), 3);
                assert_eq!(rows[0][0].plain, "1");
                assert_eq!(rows[0][1].plain, "");
                assert_eq!(rows[0][2].plain, "");
                assert_eq!(rows[1].len(), 3);
                assert_eq!(rows[1][2].plain, "3");
            }
            other => panic!("expected table, got {:?}", other),
        }
    }

    #[test]
    fn block_cache_reparses_only_changed_text_and_prunes_unseen_keys() {
        let mut cache = BlockCache::default();
        let parses = std::cell::Cell::new(0);
        let get = |cache: &mut BlockCache, key: &str, text: &str| {
            cache.get(key, text, |t| {
                parses.set(parses.get() + 1);
                parse_markdown(t)
            })
        };

        cache.begin_frame(false);
        get(&mut cache, "msg-1", "# 제목");
        get(&mut cache, "msg-2", "본문");
        cache.finish_frame();
        assert_eq!(parses.get(), 2);

        // A new entry arrives: the old cards are served from the cache.
        cache.begin_frame(false);
        get(&mut cache, "msg-1", "# 제목");
        get(&mut cache, "msg-2", "본문");
        get(&mut cache, "msg-3", "새 항목");
        cache.finish_frame();
        assert_eq!(parses.get(), 3);

        // Changed text under the same key is parsed again; a card that is gone is dropped.
        cache.begin_frame(false);
        let blocks = get(&mut cache, "msg-1", "## 바뀜");
        cache.finish_frame();
        assert_eq!(parses.get(), 4);
        assert!(matches!(blocks[0], MdBlock::Heading { level: 2, .. }));
        assert_eq!(cache.map.len(), 1);

        // A new scope starts over.
        cache.begin_frame(true);
        get(&mut cache, "msg-1", "## 바뀜");
        assert_eq!(parses.get(), 5);
    }

    #[test]
    fn find_ranges_is_case_insensitive_and_char_safe() {
        assert_eq!(find_ranges("Panic: panic!", "PANIC"), vec![0..5, 7..12]);
        assert_eq!(find_ranges("에러 발생: 에러", "에러"), vec![0..6, 15..21]);
        assert!(find_ranges("abc", "").is_empty());
        assert!(find_ranges("abc", "xyz").is_empty());
        for r in find_ranges("İstanbul İ", "i") {
            assert!("İstanbul İ".is_char_boundary(r.start) && "İstanbul İ".is_char_boundary(r.end));
        }
    }
}
