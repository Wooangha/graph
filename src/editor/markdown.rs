//! Lightweight Markdown parser and GPUI renderer for agent messages and timeline cards.
//! Renders headings, lists, code blocks, inline code, bold/italic, quotes, rules, tables,
//! and cleans up verbose `file:///` links into readable file badges.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use gpui::{AnyElement, ClickEvent, Context, Entity, FontWeight, SharedString, div, prelude::*, px, relative, rgb};

use crate::text_input::select::{Piece, TextGroup};
use crate::text_input::{TextInput, TextStyleSpan};

use super::GraphEditor;
use super::components::copy_button;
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdBlock {
    Heading { level: u8, text: RichText },
    Paragraph(RichText),
    CodeBlock { lang: String, code: String },
    Image { alt: String, target: String },
    BulletItem { indent: usize, marker: &'static str, text: RichText },
    NumberedItem { indent: usize, number: String, text: RichText },
    Quote(RichText),
    Rule,
    Table { headers: Vec<RichText>, rows: Vec<Vec<RichText>> },
}

/// Retains focus and drag selection across editor refreshes, pruning hidden blocks each frame.
#[derive(Default)]
pub(crate) struct MarkdownTextCache {
    state: RefCell<MarkdownTextCacheState>,
    /// Selecting across the texts drawn from this cache.
    pub group: TextGroup,
}

#[derive(Default)]
struct MarkdownTextCacheState {
    scope: String,
    views: HashMap<String, Entity<TextInput>>,
    visible: HashSet<String>,
    blocks: BlockCache,
    /// Lowercased search text whose occurrences get a highlight this frame (empty = none).
    highlight: String,
}

impl MarkdownTextCacheState {
    /// Drops the views and parsed blocks that were not drawn since the last `begin_frame`.
    fn prune(&mut self) {
        let visible = &self.visible;
        self.views.retain(|key, _| visible.contains(key));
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
            self.group.reset();
            state.scope = scope;
        } else if state.views.len() > KEEP_VIEWS {
            // `visible` still holds what the last frame drew.
            state.prune();
        }
        state.visible.clear();
        state.highlight.clear();
        state.blocks.begin_frame(new_scope);
        self.group.begin_frame();
    }

    /// Highlights `query` in everything rendered until the next `begin_frame`.
    pub fn set_highlight(&self, query: &str) {
        self.state.borrow_mut().highlight = query.trim().to_lowercase();
    }

    /// Drops everything this frame did not draw. Only for views built entirely inside `render`;
    /// a lazily drawn list relies on `begin_frame` instead.
    pub fn finish_frame(&self) {
        self.state.borrow_mut().prune();
    }

    /// The parsed blocks of `text`, cached under `key` until the text changes.
    fn blocks(&self, key: &str, text: &str) -> Rc<Vec<MdBlock>> {
        self.state.borrow_mut().blocks.get(key, text, parse_markdown)
    }

    pub fn plain(&self, key: &str, text: &str, cx: &mut Context<GraphEditor>) -> Entity<TextInput> {
        self.styled(key, text, Vec::new(), Piece::Block, cx)
    }

    fn styled(
        &self,
        key: &str,
        text: &str,
        spans: Vec<TextStyleSpan>,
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
            view.update(cx, |input, cx| input.set_read_only_styled(text, spans, cx));
            self.group.add(view, piece);
            return view.clone();
        }
        let view = cx.new(|cx| TextInput::read_only_styled(cx, text, spans).in_group(&self.group));
        self.group.add(&view, piece);
        state.views.insert(key.to_string(), view.clone());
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

/// Parses inline markdown (`**bold**`, `*italic*`, `` `code` ``, `~~strike~~`, `[label](url)`,
/// bare `file:///...` links) into plain text + non-overlapping sorted byte ranges.
pub fn parse_inline(input: &str) -> RichText {
    let mut plain = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &input[i..];

        // Escaped markdown punctuation.
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if matches!(next, b'\\' | b'`' | b'*' | b'_' | b'[' | b']' | b'(' | b')' | b'~' | b'#') {
                plain.push(next as char);
                i += 2;
                continue;
            }
        }

        // Inline code: ``code`` or `code`
        if bytes[i] == b'`' {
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
                    let start = plain.len();
                    plain.push(' ');
                    plain.push_str(content);
                    plain.push(' ');
                    spans.push(StyledSpan { range: start..plain.len(), style: InlineStyle::Code });
                    i = after_open + rel_end + ticks;
                    continue;
                }
            }
        }

        // Markdown link: [label](url)
        if bytes[i] == b'['
            && let Some((label, url, consumed)) = parse_md_link(rest)
        {
            let is_file = url.starts_with("file://") || url.starts_with("FILE://");
            let display = if is_file {
                if label.trim().is_empty() || looks_like_raw_path(label) {
                    shorten_file_ref(url)
                } else {
                    label.trim().to_string()
                }
            } else if label.trim().is_empty() {
                url.to_string()
            } else {
                label.trim().to_string()
            };
            let start = plain.len();
            if is_file {
                plain.push(' ');
                plain.push_str(&display);
                plain.push(' ');
            } else {
                plain.push_str(&display);
            }
            spans.push(StyledSpan {
                range: start..plain.len(),
                style: if is_file { InlineStyle::FileLink } else { InlineStyle::Link },
            });
            i += consumed;
            continue;
        }

        // Bare file:///... URL
        if (rest.starts_with("file:///") || rest.starts_with("FILE:///"))
            && let Some(end_rel) = find_bare_url_end(rest)
        {
            let raw_url = &rest[..end_rel];
            let label = shorten_file_ref(raw_url);
            let start = plain.len();
            plain.push(' ');
            plain.push_str(&label);
            plain.push(' ');
            spans.push(StyledSpan { range: start..plain.len(), style: InlineStyle::FileLink });
            i += end_rel;
            continue;
        }

        // Bold: **text** or __text__ (including **`code`**).
        // Per CommonMark, `__` only opens/closes outside word characters so identifiers like
        // `mcp__graph__send_message` remain intact, while `**` allows intraword emphasis.
        if (rest.starts_with("**") || rest.starts_with("__")) && rest.len() > 4 {
            let marker = &rest[..2];
            let is_underscore = marker == "__";
            let prev_is_word = input[..i].chars().next_back().is_some_and(is_word_char);
            let rel_end = if is_underscore {
                if prev_is_word { None } else { find_underscore_bold_closing(&rest[2..]) }
            } else {
                find_inline_closing(&rest[2..], marker)
            };
            if let Some(rel_end) = rel_end {
                let inner = &rest[2..2 + rel_end];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    let start = plain.len();
                    if inner.starts_with('`')
                        && inner.ends_with('`')
                        && inner.len() > 2
                        && !inner[1..inner.len() - 1].contains('`')
                    {
                        plain.push(' ');
                        plain.push_str(&inner[1..inner.len() - 1]);
                        plain.push(' ');
                        spans.push(StyledSpan { range: start..plain.len(), style: InlineStyle::BoldCode });
                    } else {
                        plain.push_str(inner);
                        spans.push(StyledSpan { range: start..plain.len(), style: InlineStyle::Bold });
                    }
                    i += 2 + rel_end + 2;
                    continue;
                }
            }
        }

        // Strikethrough: ~~text~~
        if rest.starts_with("~~")
            && rest.len() > 4
            && let Some(rel_end) = find_inline_closing(&rest[2..], "~~")
        {
            let inner = &rest[2..2 + rel_end];
            if !inner.is_empty() {
                let start = plain.len();
                plain.push_str(inner);
                spans.push(StyledSpan { range: start..plain.len(), style: InlineStyle::Strikethrough });
                i += 2 + rel_end + 2;
                continue;
            }
        }

        // Italic: *text* (single asterisk, not followed by space)
        if bytes[i] == b'*'
            && !rest.starts_with("**")
            && rest.len() > 2
            && let Some(rel_end) = find_inline_closing(&rest[1..], "*")
        {
            let inner = &rest[1..1 + rel_end];
            if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                let start = plain.len();
                plain.push_str(inner);
                spans.push(StyledSpan { range: start..plain.len(), style: InlineStyle::Italic });
                i += 1 + rel_end + 1;
                continue;
            }
        }

        let ch = rest.chars().next().unwrap();
        plain.push(ch);
        i += ch.len_utf8();
    }

    RichText { plain, spans }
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
    let close_bracket = s.find(']')?;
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
    for (idx, ch) in url_part.char_indices() {
        match ch {
            '\n' => return None,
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

fn parse_fence_open(line: &str) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start();
    let leading = line.len() - trimmed.len();
    if leading > 3 {
        return None;
    }
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if ch == '`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().unwrap_or("").to_string();
    Some((ch, count, lang))
}

fn is_fence_close(line: &str, ch: char, min_count: usize) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= min_count && trimmed.chars().all(|c| c == ch)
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
    parse_fence_open(line).is_some()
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
    let normalized = input.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block
        if let Some((ch, count, lang)) = parse_fence_open(line) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() && !is_fence_close(lines[i], ch, count) {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1; // skip closing fence
            }
            blocks.push(MdBlock::CodeBlock { lang, code: code_lines.join("\n") });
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
            blocks.push(MdBlock::Heading { level, text: parse_inline(title) });
            i += 1;
            continue;
        }

        // Table
        if i + 1 < lines.len() && trimmed.contains('|') && is_table_separator(lines[i + 1]) {
            let headers: Vec<RichText> = split_table_cells(trimmed).into_iter().map(parse_inline).collect();
            let col_count = headers.len();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_trim = lines[i].trim();
                if row_trim.is_empty() || !row_trim.contains('|') {
                    break;
                }
                let mut cells: Vec<RichText> = split_table_cells(row_trim).into_iter().map(parse_inline).collect();
                cells.truncate(col_count);
                while cells.len() < col_count {
                    cells.push(RichText { plain: String::new(), spans: Vec::new() });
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
            blocks.push(MdBlock::Quote(parse_inline(&q_lines.join("\n"))));
            continue;
        }

        // Bullet list item
        if let Some((indent, marker, body)) = parse_bullet(line) {
            blocks.push(MdBlock::BulletItem { indent, marker, text: parse_inline(body) });
            i += 1;
            continue;
        }

        // Ordered list item
        if let Some((indent, number, body)) = parse_numbered(line) {
            blocks.push(MdBlock::NumberedItem { indent, number, text: parse_inline(body) });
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
        blocks.push(MdBlock::Paragraph(parse_inline(&para.join("\n"))));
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
    cache.styled(key, &rt.plain, spans, piece, cx)
}

/// Renders Markdown into structured GPUI elements with copy buttons on code blocks.
pub fn render_markdown(
    id_prefix: &str,
    text: &str,
    copied_key: Option<&str>,
    cache: &MarkdownTextCache,
    cx: &mut Context<GraphEditor>,
) -> AnyElement {
    let blocks = cache.blocks(id_prefix, text);
    if blocks.is_empty() {
        return div()
            .text_size(px(FS_BODY))
            .text_color(rgb(MUTED))
            .child(cache.plain(id_prefix, text, cx))
            .into_any_element();
    }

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
                        .text_color(rgb(TEXT)),
                    2 => h.pt_1p5().text_size(px(FS_TITLE)).font_weight(FontWeight::BOLD).text_color(rgb(TEXT)),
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
                .text_color(rgb(TEXT))
                .child(rich_text_element(&key, rt, Piece::Block, cache, cx))
                .into_any_element(),
            MdBlock::CodeBlock { lang, code } => {
                let copy_id = format!("{id_prefix}-code-{idx}");
                let is_copied = copied_key == Some(copy_id.as_str());
                let code_for_copy = code.clone();
                let key_for_copy = copy_id.clone();
                let header_label = if lang.is_empty() { "code".to_string() } else { lang.clone() };
                div()
                    .w_full()
                    .min_w_0()
                    .my_0p5()
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(rgb(CODE_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .bg(rgb(CODE_HEADER_BG))
                            .border_b_1()
                            .border_color(rgb(BORDER))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(FS_META))
                                    .font_family(MONO)
                                    .text_color(rgb(MUTED))
                                    .child(header_label),
                            )
                            .child(copy_button(SharedString::from(copy_id), is_copied).on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text(key_for_copy.clone(), code_for_copy.clone(), cx);
                                },
                            ))),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .font_family(MONO)
                            .text_size(px(FS_BODY_SM))
                            .line_height(relative(1.5))
                            .text_color(rgb(TEXT))
                            .child(cache.plain(&key, code, cx)),
                    )
                    .into_any_element()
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
                            .text_color(rgb(TEXT))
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
                            .text_color(rgb(TEXT))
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
                                .text_color(rgb(TEXT))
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
            matches!(blocks[7], MdBlock::CodeBlock { ref lang, ref code } if lang == "rust" && code.contains("fn hello"))
        );
        assert_eq!(blocks[8], MdBlock::Rule);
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
        assert!(matches!(&blocks[1], MdBlock::CodeBlock { lang, code } if lang == "ts" && code == "const x = 1;"));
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
