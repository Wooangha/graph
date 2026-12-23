//! Activity log panel: deduplicating redundant ReplyOut entries, collapsing tool/thinking
//! noise, filter toggles, Markdown message cards, copy buttons, and the chat composer.

mod feed_list;
mod history;
mod history_ui;
pub mod waiting;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, ClickEvent, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, MouseButton,
    MouseDownEvent, ScrollEvent, ScrollHandle, SharedString, Subscription, Window, anchored, deferred, div, list,
    point, prelude::*, px, relative, rgb,
};

use crate::drawing::figure::Place;
use crate::runtime::{
    FoldKind, JoinedMessages, LogEntry, LogKind, NodeState, Piece, Request, RequestStatus, Status, Step, TOOL_FAILED,
    fold_marks, fold_marks_in, log_pieces, pair_steps, reply_body,
};
use crate::text_input::select::selection_layer;
use crate::text_input::{Changed, Submit, TextInput};

use self::feed_list::{Anchor, FeedList, RowId, RowKey};
use self::history::{OlderHistory, OlderRow, OlderState, history_counts, joined_entries, older_row};
use self::waiting::{MyWaiting, OthersWaiting, WaitingView};
use super::components::{OneLine, chip, copy_button, dot, ghost, status_word, tip};
use super::markdown::{render_markdown, render_markdown_muted};
use super::message_menu::{MessageTarget, Rewrite};
use super::palette::pretty_key;
use super::steer_ui::{ChatKey, SteerButton};
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, CODE_BG, FAINT, FS_BODY, FS_BODY_SM, FS_META, GREEN,
    LOG_RENDER_MAX, MONO, MUTED, PANEL, PURPLE, RAISED, RED, SURFACE, TEXT, USER_BUBBLE_BG, alpha, preview,
};
use super::timeline::TimelineFilter;
use super::{GraphEditor, OverviewTab, Tab};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityFilter {
    All,
    ChatOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedMessage<'a> {
    pub peer: &'a str,
    pub req_id: Option<u64>,
    pub body: &'a str,
}

/// Parses runtime-formatted routed log prefixes such as:
/// - `→ user (req 4): body`
/// - `← lead (req 2): body`
/// - `← helper 답장 (req 3): body`
/// - `→ 그룹 team [m1, m2]: body`
pub fn parse_routed_message(kind: LogKind, text: &str) -> Option<RoutedMessage<'_>> {
    let rest = match kind {
        LogKind::ReplyOut | LogKind::SendOut => text.strip_prefix("→ ")?,
        LogKind::RequestIn | LogKind::ReplyIn => text.strip_prefix("← ")?,
        _ => return None,
    };

    let (header, body) = match rest.split_once(": ") {
        Some((h, b)) => (h, b),
        None => match rest.split_once(':') {
            Some((h, b)) => (h, b.trim_start()),
            None => return None,
        },
    };

    let (peer_part, req_id) = if let Some((before, after)) = header.rsplit_once(" (req ") {
        if let Some(num_str) = after.strip_suffix(')') {
            if let Ok(id) = num_str.trim().parse::<u64>() { (before.trim(), Some(id)) } else { (header.trim(), None) }
        } else {
            (header.trim(), None)
        }
    } else {
        (header.trim(), None)
    };

    let peer = if kind == LogKind::ReplyIn {
        peer_part.strip_suffix(" 답장").unwrap_or(peer_part).trim()
    } else {
        peer_part
    };

    Some(RoutedMessage { peer, req_id, body })
}

/// Who `e` went to or came from, its request and its body. The fields the runtime filled in win
/// over the text, where a name containing ": " or " (req 1)" would be misread; entries logged
/// before those fields existed are parsed ([`parse_routed_message`]).
pub fn routed_message(e: &LogEntry) -> Option<RoutedMessage<'_>> {
    let parsed = parse_routed_message(e.kind, &e.text);
    let Some(peer) = e.peer.as_deref() else {
        return parsed.map(|r| RoutedMessage { req_id: e.req_id.or(r.req_id), ..r });
    };
    let rest = match e.kind {
        LogKind::ReplyOut | LogKind::SendOut => e.text.strip_prefix("→ "),
        LogKind::RequestIn | LogKind::ReplyIn => e.text.strip_prefix("← "),
        _ => return None,
    };
    // After the name comes " (req 4): ", " 답장 (req 4): ", " (알림): " or just ": ".
    let split = rest.and_then(|r| r.strip_prefix(peer)?.split_once(": ").map(|(mark, body)| (r, mark, body)));
    Some(match split {
        // A notice keeps its mark: it is what tells it from a request.
        Some((rest, NOTICE_MARK, body)) => {
            RoutedMessage { peer: &rest[..peer.len() + NOTICE_MARK.len()], req_id: e.req_id, body }
        }
        Some((_, _, body)) => RoutedMessage { peer, req_id: e.req_id, body },
        None => RoutedMessage { peer, req_id: e.req_id, body: parsed.map_or(&e.text, |r| r.body) },
    })
}

/// Whether a routed log line's body is drawn as plain text: an error, and a question to the user
/// (its card is drawn instead while its request is there; without it, the words stay plain, 5.2).
fn body_is_plain(kind: LogKind, peer: Option<&str>) -> bool {
    kind == LogKind::Error || (kind == LogKind::SendOut && peer == Some(crate::runtime::USER_NAME))
}

/// Follows the receiver's name in the line of a sent notice.
const NOTICE_MARK: &str = " (알림)";

#[derive(Clone, Debug)]
pub enum ActivityItem {
    /// Normal chat / request / reply / error / system message.
    Message(LogEntry),
    /// A `ReplyOut` whose body duplicates the immediately preceding `Assistant` response.
    ReplyDelivered { entry: LogEntry, target: Option<String>, req_id: Option<u64> },
    /// A `ReplyOut` card with the text its turn ended with after it (reply-rules spec 5.2): drawn
    /// under the card, closed until opened.
    ReplyWithClosing { entry: LogEntry, closing: Vec<LogEntry> },
    /// The work of a turn folded into one summary line: `Thinking` / `Tool` / `ToolResult`
    /// entries plus the `Assistant` narration between them. The turn's last `Assistant` entry is
    /// not in here; it is the answer and shows as a `Message`.
    Turn {
        group_id: u64,
        steps: Vec<LogEntry>,
        /// "비용 $0.0123" from the turn-end system line, shown when expanded.
        end_note: Option<String>,
    },
}

/// What a folded turn did, in one line: "명령 3개 실행, README.md 편집 · 1분 12초".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnSummary {
    pub text: String,
    /// Tool results that reported a failure.
    pub failed: usize,
    pub span_ms: Option<u64>,
}

fn file_name_of(path: &str) -> &str {
    let path = path.trim().trim_end_matches(['/', '\\']);
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Counts the steps of a turn by what they did. Tool lines come from the runtime's `tool_brief`
/// ("$ cmd", "Read path", "Edit path", "파일 변경: a, b"); messaging tools ("→ …", "↩ …") are left
/// out because their request/reply cards already show in the log.
pub fn summarize_turn(steps: &[LogEntry]) -> TurnSummary {
    let mut commands = 0usize;
    let mut other = 0usize;
    let mut thoughts = 0usize;
    let mut messaging = 0usize;
    let mut failed = 0usize;
    let mut reads: Vec<String> = Vec::new();
    let mut edits: Vec<String> = Vec::new();
    let note = |list: &mut Vec<String>, path: &str| {
        let name = file_name_of(path).to_string();
        if !name.is_empty() && !list.contains(&name) {
            list.push(name);
        }
    };
    for e in steps {
        match e.kind {
            LogKind::Thinking => thoughts += 1,
            LogKind::ToolResult if e.text.starts_with(TOOL_FAILED) => failed += 1,
            LogKind::Tool => {
                let line = e.text.lines().next().unwrap_or("");
                if line.starts_with("$ ") {
                    commands += 1;
                } else if let Some(path) = line.strip_prefix("Read ") {
                    note(&mut reads, path);
                } else if let Some(path) = line.strip_prefix("Edit ") {
                    note(&mut edits, path);
                } else if let Some(files) = line.strip_prefix("파일 변경: ") {
                    for f in files.split(", ") {
                        note(&mut edits, f);
                    }
                } else if line.starts_with("→ ") || line.starts_with("↩ ") {
                    messaging += 1;
                } else {
                    other += 1;
                }
            }
            _ => {}
        }
    }
    let files = |list: &[String], verb: &str| match list {
        [] => None,
        [one] => Some(format!("{one} {verb}")),
        many => Some(format!("파일 {}개 {verb}", many.len())),
    };
    let mut parts: Vec<String> = Vec::new();
    if commands > 0 {
        parts.push(format!("명령 {commands}개 실행"));
    }
    parts.extend(files(&edits, "편집"));
    parts.extend(files(&reads, "읽음"));
    if other > 0 {
        parts.push(format!("도구 {other}개 사용"));
    }
    if parts.is_empty() {
        parts.push(
            if messaging > 0 {
                "메시지 전송"
            } else if thoughts > 0 {
                "생각함"
            } else {
                "작업 과정"
            }
            .to_string(),
        );
    }
    let first = steps.iter().map(|e| e.ms).find(|ms| *ms > 0);
    let last = steps.iter().rev().map(|e| e.ms).find(|ms| *ms > 0);
    let span_ms = first.zip(last).map(|(a, b)| b.saturating_sub(a)).filter(|ms| *ms >= 1000);
    TurnSummary { text: parts.join(", "), failed, span_ms }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivityStats {
    pub chat_count: usize,
    pub work_count: usize,
}

/// Tallest an opened step's output gets (px) before it scrolls.
const STEP_BOX_H: f32 = 280.0;

/// Hover group of a message card: its copy button shows while the card is hovered.
const MSG_GROUP: &str = "msg-card";

/// What the log view should do with its scroll position this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FollowAction {
    None,
    StickToBottom,
    /// Put back the row this node's log showed when it was last left.
    Restore(Anchor),
}

/// Follow-the-bottom state of the activity log: it only chases new entries while the reader is at
/// the bottom, counts what arrived while they were reading above, and remembers where each node's
/// log was scrolled to.
#[derive(Default)]
pub struct LogFollow {
    key: Option<(String, u64)>,
    last_total: usize,
    /// Entries (visible under the current filter) that arrived while scrolled up.
    pub new_count: usize,
    saved: HashMap<(String, u64), Anchor>,
}

impl LogFollow {
    /// `total` is the log's end position (last seq + 1); `added_since(prev)` counts the visible
    /// entries that came after `prev`. `near_bottom` / `anchor` describe the scroll view as it
    /// was drawn last frame, i.e. before this frame's new entries. `reset` jumps back to the
    /// bottom (log cleared).
    pub fn update(
        &mut self,
        key: (String, u64),
        total: usize,
        near_bottom: bool,
        anchor: Option<Anchor>,
        reset: bool,
        added_since: impl FnOnce(usize) -> usize,
    ) -> FollowAction {
        if self.key.as_ref() != Some(&key) {
            if let Some(old) = self.key.take() {
                match anchor {
                    Some(a) if !near_bottom => self.saved.insert(old, a),
                    _ => self.saved.remove(&old),
                };
            }
            self.last_total = total;
            self.new_count = 0;
            let action = match self.saved.get(&key) {
                Some(a) => FollowAction::Restore(*a),
                None => FollowAction::StickToBottom,
            };
            self.key = Some(key);
            return action;
        }
        let prev = std::mem::replace(&mut self.last_total, total);
        if reset {
            self.new_count = 0;
            return FollowAction::StickToBottom;
        }
        if near_bottom {
            self.new_count = 0;
            return if total > prev { FollowAction::StickToBottom } else { FollowAction::None };
        }
        if total > prev {
            self.new_count += added_since(prev);
        }
        FollowAction::None
    }

    /// Whether `key`'s log is the one shown last frame.
    pub fn is_showing(&self, key: &(String, u64)) -> bool {
        self.key.as_ref() == Some(key)
    }

    /// The reader asked to jump to the newest entry.
    pub fn jumped_to_bottom(&mut self) {
        self.new_count = 0;
    }
}

/// Cards that gained entries at or after `since` (a log end position): what "N개 새 항목" counts.
pub fn count_cards_since<'a>(items: impl Iterator<Item = &'a ActivityItem>, since: usize) -> usize {
    items.filter(|i| item_last_seq(i) as usize >= since).count()
}

/// "45초", "4분 12초", "12분".
pub fn fmt_span(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}초")
    } else if s < 600 {
        format!("{}분 {:02}초", s / 60, s % 60)
    } else {
        format!("{}분", s / 60)
    }
}

/// "출력 없음 12분 / 30분" and whether it is at 75% of the idle timeout or more. Without a
/// timeout: "출력 없음 12분", never a warning.
pub fn idle_state(idle_ms: u64, timeout_min: u32) -> (String, bool) {
    if crate::model::is_unlimited(timeout_min) {
        return (format!("출력 없음 {}", fmt_span(idle_ms)), false);
    }
    let limit_min = u64::from(timeout_min.max(1));
    let warn = idle_ms * 4 >= limit_min * 60_000 * 3;
    (format!("출력 없음 {} / {limit_min}분", fmt_span(idle_ms)), warn)
}

/// An unsent message and its attachments, kept per (graph, recipient) while another node is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatDraft {
    pub text: String,
    pub images: Vec<std::path::PathBuf>,
    /// Files (not pictures) to copy and attach when it is sent.
    pub files: Vec<PendingFile>,
    /// Set while `text` rewrites a message that was sent before.
    pub(super) rewrite: Option<Box<Rewrite>>,
}

/// An edited in-place rewrite still owns its chips until that newer text is sent.
pub(super) fn remove_sent_attachments(in_place: bool, current: &str, sent: &str) -> bool {
    !in_place || current == sent
}

impl ChatDraft {
    /// The draft of a message that was sent while another agent was open: the attachments that
    /// went are taken out unless an in-place rewrite's text changed, and the text when it is
    /// still what was sent (a rewrite then gives back the message it put aside, with chips added
    /// meanwhile). Returns whether nothing is left.
    pub fn sent(&mut self, raw: &str, images: &[std::path::PathBuf], files: &[PendingFile]) -> bool {
        if remove_sent_attachments(self.rewrite.as_ref().is_some_and(|r| r.in_place), &self.text, raw) {
            self.images.retain(|p| !images.contains(p));
            self.files.retain(|f| !files.contains(f));
        }
        if self.text != raw {
            return false;
        }
        let added = (std::mem::take(&mut self.images), std::mem::take(&mut self.files));
        match self.rewrite.take() {
            Some(rewrite) => *self = rewrite.prior,
            None => self.text.clear(),
        }
        // Like `end_rewrite`: chips added while it was being sent join the message put aside.
        self.images.extend(added.0.into_iter().filter(|p| !self.images.contains(p)).collect::<Vec<_>>());
        let files: Vec<PendingFile> = added.1.into_iter().filter(|f| !self.files.contains(f)).collect();
        self.files.extend(files);
        self.text.trim().is_empty() && self.images.is_empty() && self.files.is_empty() && self.rewrite.is_none()
    }
}

/// A file waiting in the composer (attachments spec 5): where it is now and its size then.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingFile {
    pub path: std::path::PathBuf,
    pub size: u64,
}

/// The chip's kind letters: `PDF`, `TXT`, `ZIP`, else the extension's first 4 in capitals, else
/// `FILE`.
pub fn chip_kind(path: &std::path::Path) -> String {
    let ext: String = path.extension().and_then(|e| e.to_str()).unwrap_or_default().chars().take(4).collect();
    if ext.is_empty() { "FILE".into() } else { ext.to_uppercase() }
}

/// The tooltip of a chip whose name looks like it may hold secrets (attachments spec 2).
pub const SECRET_TIP: &str = "비밀 정보가 든 파일일 수 있어요. 에이전트가 이 내용을 읽어요";

/// Two rows of chips (64 px each) and the gap between them.
const CHIP_ROWS_MAX_H: f32 = 64. * 2. + 8.;

/// Extra filter on top of 대화만 / 전체 로그.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
    #[default]
    Any,
    /// "오류만"
    Errors,
    /// "에이전트 간 메시지": requests and replies exchanged with other agents.
    Peers,
}

/// Whether `item` survives the kind filter. Folded turns show under `Any`, and under `Errors` when
/// a tool failed in them.
pub fn passes_kind(item: &ActivityItem, filter: KindFilter) -> bool {
    let kind = match item {
        ActivityItem::Message(e) => e.kind,
        ActivityItem::ReplyDelivered { .. } | ActivityItem::ReplyWithClosing { .. } => LogKind::ReplyOut,
        ActivityItem::Turn { steps, .. } => {
            let failed = || steps.iter().any(|e| e.kind == LogKind::ToolResult && e.text.starts_with(TOOL_FAILED));
            return filter == KindFilter::Any || (filter == KindFilter::Errors && failed());
        }
    };
    match filter {
        KindFilter::Any => true,
        KindFilter::Errors => kind == LogKind::Error,
        KindFilter::Peers => {
            matches!(kind, LogKind::RequestIn | LogKind::ReplyIn | LogKind::SendOut | LogKind::ReplyOut)
        }
    }
}

/// Case-insensitive search over everything the card holds (`query_lower` is already lowercase).
pub fn item_contains(item: &ActivityItem, query_lower: &str) -> bool {
    let has = |t: &str| t.to_lowercase().contains(query_lower);
    match item {
        ActivityItem::Message(e) => has(&e.text),
        ActivityItem::ReplyDelivered { entry, .. } => has(&entry.text),
        ActivityItem::ReplyWithClosing { entry, closing } => has(&entry.text) || closing_has(closing, query_lower),
        ActivityItem::Turn { steps, .. } => steps.iter().any(|e| has(&e.text)),
    }
}

/// Whether a closing text has the search (`query_lower`, lowercase; empty: no search).
fn closing_has(closing: &[LogEntry], query_lower: &str) -> bool {
    !query_lower.is_empty() && closing.iter().any(|e| e.text.to_lowercase().contains(query_lower))
}

/// Whether the closing text under sent answer `reply` is drawn open (5.2): opened by hand, or the
/// search is in it. The search doesn't open it for good: once closed, it is as it was. `folded`:
/// the answers whose closing text the user folded during this search; their click wins over it.
pub fn closing_open(
    opened: &HashSet<u64>,
    folded: &HashSet<u64>,
    reply: u64,
    closing: &[LogEntry],
    query_lower: &str,
) -> bool {
    opened.contains(&reply) || (closing_has(closing, query_lower) && !folded.contains(&reply))
}

/// `마무리 글 보기 / 접기` was pressed: opens what is drawn closed and folds what is drawn open. A
/// text the search holds open stays folded (in `folded`, never by leaving `opened`) until the
/// search closes; one opened by hand leaves `opened`.
fn toggle_closing(
    opened: &mut HashSet<u64>,
    folded: &mut HashSet<u64>,
    reply: u64,
    closing: &[LogEntry],
    query_lower: &str,
) {
    if closing_open(opened, folded, reply, closing, query_lower) {
        opened.remove(&reply);
        if closing_has(closing, query_lower) {
            folded.insert(reply);
        }
    } else {
        folded.remove(&reply);
        opened.insert(reply);
    }
}

/// Whether the closing texts folded during the search are still remembered: only while the same
/// log shows and its search stays open. Changing the query or moving to another hit keeps them;
/// closing the search (and so opening a new one) forgets them.
fn keeps_closing_folds(same_log: bool, search_open: bool) -> bool {
    same_log && search_open
}

/// What is open in the feed, which a card's height depends on.
struct Opened<'a> {
    items: &'a HashSet<u64>,
    /// Closing texts the user folded during the search.
    folded: &'a HashSet<u64>,
    groups: &'a HashSet<u64>,
    expand_all: bool,
    live_turn: Option<u64>,
    /// The search, lowercase (empty: none).
    query: &'a str,
}

/// What a card's height depends on, besides which card it is: its last line, and what is open.
fn card_sig(item: &ActivityItem, opened: &Opened) -> (u64, u8) {
    let first = item_first(item).seq;
    match item {
        ActivityItem::Turn { group_id, .. } => {
            let flags = u8::from(opened.groups.contains(group_id))
                | (u8::from(opened.expand_all) << 1)
                | (u8::from(opened.live_turn == Some(*group_id)) << 2);
            (item_last_seq(item), flags)
        }
        // The closing text is part of the card: which one, and whether it is open.
        ActivityItem::ReplyWithClosing { closing, .. } => {
            let open = closing_open(opened.items, opened.folded, first, closing, opened.query);
            (closing.last().map_or(first, |e| e.seq), u8::from(opened.items.contains(&first)) | (u8::from(open) << 1))
        }
        _ => (item_last_seq(item), u8::from(opened.items.contains(&first))),
    }
}

/// The request a card belongs to, if any: also an error or a late reply, when the entry says so.
pub fn item_req_id(item: &ActivityItem) -> Option<u64> {
    match item {
        ActivityItem::Message(e) | ActivityItem::ReplyWithClosing { entry: e, .. } => {
            e.req_id.or_else(|| routed_message(e)?.req_id)
        }
        ActivityItem::ReplyDelivered { req_id, .. } => *req_id,
        _ => None,
    }
}

/// The first entry of a card: what its position in a merged feed is read from.
fn item_first(item: &ActivityItem) -> &LogEntry {
    match item {
        ActivityItem::Message(e) => e,
        ActivityItem::ReplyDelivered { entry, .. } | ActivityItem::ReplyWithClosing { entry, .. } => entry,
        ActivityItem::Turn { steps, .. } => &steps[0],
    }
}

/// The last log position a card covers. A closing text under an answer doesn't count: the card is
/// new once, when the answer came.
fn item_last_seq(item: &ActivityItem) -> u64 {
    match item {
        ActivityItem::Message(e) => e.seq,
        ActivityItem::ReplyDelivered { entry, .. } | ActivityItem::ReplyWithClosing { entry, .. } => entry.seq,
        ActivityItem::Turn { steps, .. } => steps.last().map_or(0, |e| e.seq),
    }
}

/// Sort key for merging several members' cards in time order: epoch ms when the entry has it,
/// else (legacy entries, ms = 0) the clock-time label. Legacy entries sort before timed ones.
fn item_time_key(item: &ActivityItem) -> (u64, String) {
    let e = item_first(item);
    (e.ms, e.time.clone())
}

/// Makes a log seq unique across the members of a group (seqs restart at 0 for every node).
fn team_seq(node: u64, seq: u64) -> u64 {
    (node << 40) | seq
}

/// Moves `id` to the wanted expanded state. `invert` is true while "expand all" flips what
/// membership in `set` means.
fn set_expanded(set: &mut HashSet<u64>, id: u64, want: bool, invert: bool) {
    let expanded = set.contains(&id) != invert;
    if expanded != want && !set.remove(&id) {
        set.insert(id);
    }
}

/// A long error cut to its first line and its last few, where the cause usually is; `None` when it
/// is short enough to show whole. A failed command's output can run to thousands of characters.
fn error_preview(text: &str) -> Option<String> {
    const TAIL_LINES: usize = 3;
    const LINE_CHARS: usize = 160;
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() <= TAIL_LINES + 2 && lines.iter().all(|l| l.chars().count() <= LINE_CHARS * 2) {
        return None;
    }
    let cut = |l: &str| match l.char_indices().nth(LINE_CHARS) {
        Some((i, _)) => format!("{}…", &l[..i]),
        None => l.to_string(),
    };
    let tail = lines.len().saturating_sub(TAIL_LINES).max(1);
    let mut out = vec![cut(lines[0])];
    if tail > 1 {
        out.push(format!("⋯ {}줄 생략", tail - 1));
    }
    out.extend(lines[tail..].iter().map(|l| cut(l)));
    Some(out.join("\n"))
}

/// The note under the composer after a chat message went (pending-messages spec 4.5): that it
/// waits, or, when it answered questions (`answered`), that the agent goes on after its turn.
/// `request_id` is then a question's number, not a new request's.
pub fn queued_note(request_id: u64, queued: bool, answered: &[u64]) -> Option<String> {
    match (queued, answered.is_empty()) {
        (false, _) => None,
        (true, false) => Some("질문에 답했어요. 지금 작업이 끝나면 이어서 해요".to_string()),
        (true, true) => Some(format!("대기열 · 요청 #{request_id} — 앞선 작업이 끝나면 처리돼요")),
    }
}

/// What the last send attempt said, shown under the composer while it still applies.
#[derive(Clone, Debug, PartialEq)]
pub struct SendFeedback {
    /// The (graph, node/group) whose composer it belongs to.
    pub key: (String, u64),
    pub error: bool,
    pub message: String,
    /// The composer text when it was set; typing anything else dismisses it.
    pub text: String,
    /// It goes by itself then (`지금 전하기`'s line).
    pub until: Option<Instant>,
}

impl SendFeedback {
    pub fn visible(&self, key: &(String, u64), current_text: &str) -> bool {
        self.key == *key && self.text == current_text && self.until.is_none_or(|t| Instant::now() < t)
    }
}

/// A search field (Ctrl+F in a log, the timeline's search row) with its hit counter.
pub struct SearchBox {
    pub open: bool,
    pub input: Entity<TextInput>,
    pub query: String,
    /// Index of the current hit among `count` hits (set while rendering).
    pub current: usize,
    pub count: usize,
    /// Scroll to the current hit on the next frame.
    pub jump: bool,
    _subs: Vec<Subscription>,
}

impl SearchBox {
    pub fn new(placeholder: &str, which: fn(&mut ActivityUi) -> &mut SearchBox, cx: &mut Context<GraphEditor>) -> Self {
        let input = cx.new(|cx| TextInput::new(cx, "", placeholder).bare());
        let changed = cx.subscribe(&input, move |this: &mut GraphEditor, input, _: &Changed, cx| {
            let text = input.read(cx).text().trim().to_string();
            let b = which(&mut this.act);
            if b.query != text {
                b.query = text;
                b.current = 0;
                b.jump = true;
                cx.notify();
            }
        });
        let submit = cx.subscribe(&input, move |this: &mut GraphEditor, _, _: &Submit, cx| {
            which(&mut this.act).step(true);
            cx.notify();
        });
        Self {
            open: false,
            input,
            query: String::new(),
            current: 0,
            count: 0,
            jump: false,
            _subs: vec![changed, submit],
        }
    }

    /// The lowercased query while the box is open, else empty (no highlighting, no hits).
    pub fn active_query(&self) -> String {
        if self.open { self.query.to_lowercase() } else { String::new() }
    }

    /// Moves to the next / previous hit, wrapping around.
    pub fn step(&mut self, forward: bool) {
        if self.count == 0 {
            return;
        }
        self.current =
            if forward { (self.current + 1) % self.count } else { (self.current + self.count - 1) % self.count };
        self.jump = true;
    }
}

fn log_search_box(a: &mut ActivityUi) -> &mut SearchBox {
    &mut a.search
}

fn timeline_search_box(a: &mut ActivityUi) -> &mut SearchBox {
    &mut a.tl_search
}

/// Log, team feed and timeline view state owned by this module.
pub struct ActivityUi {
    pub search: SearchBox,
    pub tl_search: SearchBox,
    pub kind: KindFilter,
    /// Members hidden in the group's team feed.
    pub team_hidden: HashSet<u64>,
    /// How many entries each node's log renders (grows with "더 보기").
    limits: HashMap<(String, u64), usize>,
    /// A request to bring into view and highlight in `node`'s log: (node, request id).
    pub focus_req: Option<(u64, u64)>,
    pub focus_jump: bool,
    /// A request to bring into view and highlight in the timeline.
    pub tl_focus: Option<u64>,
    pub tl_jump: Cell<bool>,
    pub tl_scroll: ScrollHandle,
    /// The composer's scroll box, kept on the caret line while typing.
    chat_scroll: ScrollHandle,
    /// Timeline agent chips that are on (empty = everyone).
    pub tl_agents: HashSet<u64>,
    /// Signature of the log bottom (working card, draft length, queue size) last frame.
    pub last_view_sig: u64,
    /// Result of the last send: an error to show inline, or the "queued" note.
    pub send_feedback: Option<SendFeedback>,
    /// The waiting message whose `지금 전하기` hasn't come back yet.
    pub steering_wait: Option<u64>,
    /// When the screen first saw each waiting message (pending-messages spec 3, "시작할 때").
    pub waiting_grace: RefCell<waiting::Grace>,
    /// Waiting messages of the user opened in full (`전체 보기`), by request.
    wait_open: HashSet<u64>,
    /// The line for other agents' waiting requests and replies is open.
    wait_others_open: bool,
    /// The keyboard focus of the waiting area's buttons and `대기 N ↓` (spec 5), by [`WaitButton`].
    wait_focus: RefCell<HashMap<WaitButton, FocusHandle>>,
    /// The log toolbar's ⋯ menu is open.
    pub menu_open: bool,
    /// Cards of the node log last shown.
    prepared: Option<PreparedLog>,
    /// Scroll state of the feed, and this frame's rows (drawn lazily, only those on screen).
    list: FeedList,
    /// Where the output box of each opened step is scrolled to, by the step's seq.
    step_scrolls: RefCell<HashMap<u64, ScrollHandle>>,
    /// The keyboard focus of each `마무리 글 보기` button, by the seq of its answer card.
    closing_focus: RefCell<HashMap<u64, FocusHandle>>,
    /// Closing texts the search holds open that the user folded: they stay folded until the
    /// search closes (by the seq of the answer card).
    closing_folded: HashSet<u64>,
    /// A graph edit to bring into view and highlight in `node`'s log: (node, edit id).
    pub focus_edit: Option<(u64, u64)>,
    rows: FeedRows,
    older: OlderHistory,
    /// The mirror told to keep what it cuts from the log whose history is loaded (5.1).
    older_mirror: Option<crate::runtime::AgentRuntime>,
    older_anchor: Option<Anchor>,
    older_menu: Option<history_ui::OlderMenu>,
}

impl ActivityUi {
    pub fn new(cx: &mut Context<GraphEditor>) -> Self {
        let mut tl_search = SearchBox::new("요청·응답 검색…", timeline_search_box, cx);
        tl_search.open = true;
        Self {
            search: SearchBox::new("로그에서 찾기…", log_search_box, cx),
            tl_search,
            kind: KindFilter::Any,
            team_hidden: HashSet::new(),
            limits: HashMap::new(),
            focus_req: None,
            focus_jump: false,
            tl_focus: None,
            tl_jump: Cell::new(false),
            tl_scroll: ScrollHandle::new(),
            chat_scroll: ScrollHandle::new(),
            tl_agents: HashSet::new(),
            send_feedback: None,
            steering_wait: None,
            last_view_sig: 0,
            waiting_grace: RefCell::default(),
            wait_open: HashSet::new(),
            wait_others_open: false,
            wait_focus: RefCell::default(),
            menu_open: false,
            prepared: None,
            list: FeedList::new(),
            step_scrolls: RefCell::default(),
            closing_focus: RefCell::default(),
            closing_folded: HashSet::new(),
            focus_edit: None,
            rows: FeedRows::default(),
            older: OlderHistory::default(),
            older_mirror: None,
            older_anchor: None,
            older_menu: None,
        }
    }

    /// Opens the log search; a new search forgets the closing texts folded during the last.
    fn open_log_search(&mut self) {
        if !self.search.open {
            self.search.open = true;
            self.closing_folded.clear();
        }
    }

    /// Closes the log search: the closing texts it held open close, folded or not (5.2).
    fn close_log_search(&mut self) {
        self.search.open = false;
        self.closing_folded.clear();
    }

    pub fn toggle_kind(&mut self, k: KindFilter) {
        self.kind = if self.kind == k { KindFilter::Any } else { k };
        self.focus_req = None;
        self.focus_edit = None;
    }

    pub fn limit(&self, key: &(String, u64)) -> usize {
        self.limits.get(key).copied().unwrap_or(LOG_RENDER_MAX)
    }

    pub fn show_more(&mut self, key: &(String, u64)) {
        let next = self.limit(key) + LOG_RENDER_MAX;
        self.limits.insert(key.clone(), next);
    }
}

/// One card of the feed: what to draw, whose agent colors it uses, and (team feed) who sent it.
struct FeedItem {
    item: Rc<ActivityItem>,
    meta: Option<(String, u32)>,
    sender: Option<(String, u32)>,
}

/// One row of the feed.
enum FeedRow {
    Older(OlderRow),
    Empty {
        title: &'static str,
        hint: &'static str,
    },
    Card(FeedItem),
    /// The streaming text of the turn in progress.
    Draft(Box<LogEntry>, Option<(String, u32)>),
    Retry(u64, RequestStatus),
    /// The waiting area (pending-messages spec 3): the line above it, ...
    WaitHead(&'static str),
    /// ... other agents' requests and replies in one line, ...
    WaitOthers(Box<OthersWaiting>),
    /// ... and each message of the user: folded to `lines` lines, or `open` in full.
    WaitMine {
        msg: Box<MyWaiting>,
        lines: usize,
        open: bool,
    },
}

/// A button of the waiting area, or the status strip's `대기 N ↓`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum WaitButton {
    ToBottom,
    Others,
    Steer(u64),
    Edit(u64),
    Cancel(u64),
    Whole(u64),
}

/// This frame's rows, plus what drawing them needs to know.
#[derive(Default)]
struct FeedRows {
    key: (String, u64),
    rows: Vec<FeedRow>,
    live_turn: Option<u64>,
    running: Option<RunningTurn>,
    /// The row of the current search hit.
    current: Option<usize>,
    /// The request whose cards are highlighted.
    focus_rid: Option<u64>,
    /// The graph edit whose record line is highlighted.
    focus_edit: Option<u64>,
    /// The search, lowercase (empty: none): it opens the closing texts it is in.
    query: String,
}

/// One line of other agents' waiting requests and replies, under the waiting area's line for
/// them (pending-messages spec 3).
#[derive(Clone, Debug, PartialEq)]
pub struct QueueRow {
    pub who: String,
    pub preview: String,
    pub time: String,
}

/// The newest failed or interrupted request sent to `node` that nothing newer has followed, i.e.
/// the one a "다시 보내기" button should retry.
pub fn retryable_request<'a>(node: u64, requests: impl Iterator<Item = &'a Request>) -> Option<(u64, RequestStatus)> {
    let mine: Vec<&Request> = requests.filter(|r| r.to == node).collect();
    let last = mine.iter().map(|r| r.id).max()?;
    mine.iter()
        .find(|r| r.id == last && matches!(r.status, RequestStatus::Error | RequestStatus::Interrupted))
        .map(|r| (r.id, r.status))
}

/// What the newest tool call is: what a running node is doing right now.
pub fn last_tool_line(log: &[LogEntry]) -> Option<String> {
    let e = log.iter().rev().find(|e| e.kind == LogKind::Tool)?;
    let line = e.text.lines().next().unwrap_or("").trim();
    // A call without a description still has a name.
    let line = if line.is_empty() { e.tool_name.clone().unwrap_or_default() } else { step_title(e).0 };
    Some(preview(line.lines().next().unwrap_or(""), 70))
}

/// The one line a tool call is shown as, and whether it is code: what the agent said the call is
/// for, else the command without the setup in front of it.
pub fn step_title(e: &LogEntry) -> (String, bool) {
    match (&e.note, e.text.strip_prefix("$ ")) {
        (Some(note), _) => (note.clone(), false),
        (None, Some(cmd)) => (format!("$ {}", command_gist(cmd)), true),
        (None, None) => (e.text.clone(), true),
    }
}

/// `cmd` from its first step that does something: agents start most commands with the same
/// `cd <folder>;` or `export A=b;`, which would hide the rest of a one-line row.
fn command_gist(cmd: &str) -> &str {
    let mut rest = cmd.trim_start();
    while let Some((step, after)) = split_step(rest) {
        let first = step.split_whitespace().next().unwrap_or("");
        let assigns = first.split_once('=').is_some_and(|(name, _)| {
            let name = name.trim_start_matches("$env:");
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        let after = after.trim_start();
        // `A=b` alone only sets up; `A=b cmd` runs something.
        let setup = matches!(first, "" | "cd" | "export" | "set" | "Set-Location")
            || assigns && find_unquoted(step.trim(), char::is_whitespace).is_none();
        if !setup || after.is_empty() {
            break;
        }
        rest = after;
    }
    rest
}

/// Splits `cmd` after its first step (`;`, `&&` or a new line outside quotes).
fn split_step(cmd: &str) -> Option<(&str, &str)> {
    let end = find_unquoted(cmd, |c| matches!(c, ';' | '\n'));
    let and = cmd.match_indices("&&").map(|(i, _)| i).find(|&i| find_unquoted(&cmd[..=i], |c| c == '&') == Some(i));
    match (end, and) {
        (Some(e), Some(a)) if a < e => Some((&cmd[..a], &cmd[a + 2..])),
        (Some(e), _) => Some((&cmd[..e], &cmd[e + 1..])),
        (None, Some(a)) => Some((&cmd[..a], &cmd[a + 2..])),
        (None, None) => None,
    }
}

/// Where the first character `is` accepts stands outside quotes.
fn find_unquoted(s: &str, is: impl Fn(char) -> bool) -> Option<usize> {
    let mut quote = None;
    s.char_indices().find_map(|(i, c)| {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None if is(c) => return Some(i),
            None => {}
        }
        None
    })
}

/// The whole log when available and nonempty; otherwise the retained snapshot and its loss count.
fn whole_log(full: Option<(Vec<LogEntry>, u64)>, retained: Vec<LogEntry>, dropped: u64) -> (Vec<LogEntry>, u64) {
    match full {
        Some((log, lost)) if !log.is_empty() => (log, lost),
        _ => (retained, dropped),
    }
}

/// A node's log as Markdown, oldest first. `dropped` entries fell off the retained log. Nothing
/// folds here, but a text a turn ended with after its answer (5.2) is headed as such, not as the
/// agent's message (`running_turn`: not judged yet).
pub fn export_markdown(
    name: &str,
    exported_at: &str,
    log: &[LogEntry],
    dropped: u64,
    running_turn: Option<u64>,
) -> String {
    let closing: HashSet<u64> =
        fold_marks(log, running_turn).into_iter().filter(|m| m.kind != FoldKind::Delivered).map(|m| m.seq).collect();
    let mut out = format!("# {name} 활동 로그\n\n- 내보낸 시각: {exported_at}\n- 항목 수: {}\n", log.len());
    if dropped > 0 {
        out.push_str(&format!("- 한도를 넘어 앞부분 {dropped}개는 포함되지 않았어요\n"));
    }
    out.push('\n');
    // An empty result only says that a command is done.
    for e in log.iter().filter(|e| e.kind != LogKind::ToolResult || !e.text.trim().is_empty()) {
        let (label, code) = match e.kind {
            LogKind::UserIn if e.joined => ("나 (작업 중에 덧붙임)", false),
            LogKind::UserIn => ("나", false),
            LogKind::Assistant if closing.contains(&e.seq) => ("마무리 글", false),
            LogKind::Assistant => (name, false),
            LogKind::RequestIn => ("요청 받음", false),
            LogKind::ReplyIn => ("답장 받음", false),
            LogKind::SendOut => ("요청 보냄", false),
            LogKind::ReplyOut => ("답장 보냄", false),
            LogKind::System => ("시스템", false),
            LogKind::Error => ("오류", false),
            LogKind::Thinking => ("생각", true),
            LogKind::Tool => ("도구", true),
            LogKind::ToolResult => ("도구 결과", true),
        };
        out.push_str(&format!("## {} · {label}\n\n", e.time));
        if code {
            let longest = e.text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat((longest + 1).max(3));
            out.push_str(&format!("{fence}\n{}\n{fence}\n\n", e.text.trim_end()));
        } else {
            out.push_str(e.text.trim_end());
            out.push_str("\n\n");
        }
    }
    out
}

/// What identifies the cards of a shown log: the same entries under the same filter give the
/// same cards, so they are only rebuilt when the log grows, is trimmed or cleared, or the turn
/// running ends (its lines fold then, with no new line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrepKey {
    machine: crate::machines::MachineId,
    graph: String,
    node: u64,
    filter: ActivityFilter,
    len: usize,
    first: Option<u64>,
    last: Option<u64>,
    older_len: usize,
    older_first: Option<u64>,
    running_turn: Option<u64>,
    /// The messages the waiting area shows instead of the log (their requests and texts):
    /// the cards change when one starts or is edited, even with the same log (spec 8.1).
    waiting: u64,
}

/// Cards made from a log, and their counts.
type Prepared = (Vec<ActivityItem>, ActivityStats);

/// The cards of the log on screen, kept between frames (typing in the composer re-renders the
/// panel on every key).
pub struct PreparedLog {
    key: PrepKey,
    items: Vec<Rc<ActivityItem>>,
    stats: ActivityStats,
}

/// What the log view reads from a node, copied out while the runtime is locked.
#[derive(Default)]
struct NodeSnap {
    /// End position of the log (last seq + 1).
    total: usize,
    /// The cache key of the shown log, and its cards when the cache did not have them.
    prepared: Option<(PrepKey, Option<Prepared>)>,
    run: Option<RunInfo>,
    running: Option<RunningTurn>,
    hidden_older: usize,
    dropped: u64,
    omitted: u64,
    /// Where the backend keeps the whole log.
    log_file: Option<String>,
    draft: Option<LogEntry>,
    failure: Option<crate::runtime::health::FailureKind>,
    quota_retry_at_ms: Option<i64>,
    /// What waits at the end of the log, and how many.
    waiting: WaitingView,
    /// Unread notices waiting for the next turn.
    notices: usize,
    retry: Option<(u64, RequestStatus)>,
    working_tool: Option<String>,
    steering: bool,
}

/// What the status strip above the composer shows.
struct StripInfo {
    run: Option<RunInfo>,
    /// The step is being stopped to pass the user's words on (steer spec 4).
    steering: bool,
    timeout_min: u32,
    /// The tool call in progress.
    tool: String,
    /// The head word while no turn runs (`멈춤`, `한도 대기`, `재시도 대기`, `시작 대기`).
    head: Option<&'static str>,
    /// How many wait; `counts_only`: an older backend sent only that, so `대기 N` goes nowhere.
    waiting: usize,
    counts_only: bool,
    notices: usize,
}

struct FeedParams<'a> {
    /// Scroll-memory key: (graph id, node or group id).
    key: (String, u64),
    /// End position of the log(s), to notice new entries.
    total: usize,
    /// Visible entries added after a given end position.
    added: &'a dyn Fn(usize) -> usize,
    /// The folded turn a running node is working on (shows its latest steps).
    live_turn: Option<u64>,
    /// The turn whose unanswered calls are still going.
    running: Option<RunningTurn>,
    stats: ActivityStats,
    older: Option<OlderRow>,
    /// One-line fix for a failed node ("터미널에서 해당 CLI에 로그인해 주세요").
    failure_hint: Option<&'static str>,
    /// Scheduled automatic revival after a quota limit: `(node_id, retry_at_ms)`.
    quota_retry: Option<(u64, i64)>,
    /// The dim line under it: which limit, and who else waits for it.
    quota_note: Option<String>,
    /// While another CLI runs the agent: `↪ Codex 주간 한도로 Claude가 대신 일해요` and
    /// `[대신하기 그만]` (quota-routing spec 5.4).
    standin_band: Option<AnyElement>,
    member_chips: Option<AnyElement>,
    /// "● 실행 중 · 대기 N ↓" above the composer (running node or a queue).
    status_strip: Option<AnyElement>,
    /// How many wait (the composer's "queued" note only shows without any).
    queue_len: usize,
    /// The waiting area at the end of a node's log; none in the team feed (spec 7).
    waiting: Option<WaitingView>,
    /// The last request failed or was interrupted: offer "다시 보내기" at the end of the log.
    retry: Option<(u64, RequestStatus)>,
    /// The streaming text of the turn in progress, and whose it is.
    draft: Option<(LogEntry, Option<(String, u32)>)>,
    /// The node whose log "Markdown으로 내보내기" writes.
    export_node: Option<u64>,
    /// The composer's "To:" line, only when it is not plainly the open node: (label, color).
    to: Option<(String, u32)>,
    empty_hint: &'static str,
}

/// The Ctrl+F row: input, "3/12" counter, previous / next, close.
fn search_row(
    sb: &SearchBox,
    id: &'static str,
    cx: &mut Context<GraphEditor>,
    which: fn(&mut GraphEditor) -> &mut SearchBox,
) -> AnyElement {
    let counter = if sb.query.is_empty() {
        String::new()
    } else if sb.count == 0 {
        "0건".to_string()
    } else {
        format!("{}/{}", sb.current + 1, sb.count)
    };
    div()
        .flex_none()
        .px_4()
        .py_1p5()
        .flex()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(rgb(BORDER))
        .bg(rgb(PANEL))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(BG))
                .border_1()
                .border_color(rgb(BORDER_STRONG))
                .child(sb.input.clone()),
        )
        .child(div().flex_none().text_size(px(FS_BODY_SM)).text_color(rgb(FAINT)).child(counter))
        .child(ghost(SharedString::from(format!("{id}-search-prev"))).flex_none().px_2().child("▲").on_click(
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                which(this).step(false);
                cx.notify();
            }),
        ))
        .child(ghost(SharedString::from(format!("{id}-search-next"))).flex_none().px_2().child("▼").on_click(
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                which(this).step(true);
                cx.notify();
            }),
        ))
        .child(ghost(SharedString::from(format!("{id}-search-close"))).flex_none().px_2().child("×").on_click(
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                which(this).open = false;
                // The search closed: what was folded during it is forgotten (5.2).
                this.act.closing_folded.clear();
                cx.notify();
            }),
        ))
        .into_any_element()
}

fn log_box(e: &mut GraphEditor) -> &mut SearchBox {
    &mut e.act.search
}

/// A clickable `req N` chip: jumps to that request in the timeline.
fn req_badge(id: impl Into<ElementId>, rid: u64, cx: &mut Context<GraphEditor>) -> impl IntoElement {
    div()
        .id(id.into())
        .flex_none()
        .px_1p5()
        .rounded_md()
        .text_size(px(FS_META))
        .font_family(MONO)
        .text_color(rgb(BLUE))
        .bg(alpha(BLUE, 0x18))
        .border_1()
        .border_color(alpha(BLUE, 0x44))
        .cursor_pointer()
        .hover(|s| s.bg(alpha(BLUE, 0x30)))
        .child(format!("req {rid}"))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.jump_to_timeline_request(rid, cx);
        }))
}

/// What a running node works on, for the time next to its open calls.
#[derive(Clone, Copy)]
struct RunningTurn {
    id: u64,
    now_ms: i64,
}

impl RunningTurn {
    /// How long tool call `e` has been going.
    fn elapsed(self, e: &LogEntry) -> Option<u64> {
        let same = e.kind == LogKind::Tool && e.call_id.is_some() && e.turn_id == Some(self.id);
        same.then(|| (self.now_ms - e.ms as i64).max(0) as u64)
    }
}

/// A running node's timing, for the log header.
#[derive(Clone, Copy)]
struct RunInfo {
    elapsed_ms: Option<u64>,
    idle_ms: u64,
}

/// A number for a text, for row signatures.
fn text_hash(text: &impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// A message's time: `22:08:22 보냄 · 22:31:05 시작` for one that waited before it started
/// (pending-messages spec 3, "시작할 때"), its one time otherwise.
fn sent_and_started(e: &LogEntry) -> String {
    match &e.sent_time {
        // One that joined running work never started by itself (steer spec 4).
        Some(sent) if *sent != e.time => format!("{sent} 보냄 · {} {}", e.time, if e.joined { "전함" } else { "시작" }),
        _ => e.time.clone(),
    }
}

/// The small head over the user's words that joined a request (steer spec 4).
fn joined_head(e: &LogEntry) -> Option<String> {
    e.joined.then(|| match e.turn_req {
        Some(req) => format!("작업 중에 덧붙임 · 요청 #{req}"),
        None => "작업 중에 덧붙임".to_string(),
    })
}

fn is_turn_summary_system(e: &LogEntry) -> bool {
    e.kind == LogKind::System && (e.usage.is_some() || e.text.starts_with("턴 종료 ·"))
}

/// Whether `message` came in while `turn` was running: it waits, and the turn goes on after it.
/// Judged by the turn's steps before it (a result can join the turn later).
fn came_during(message: &LogEntry, turn: &ActivityItem) -> bool {
    let ActivityItem::Turn { steps, .. } = turn else { return false };
    let before = steps.iter().rev().find(|s| s.seq < message.seq);
    // Words that joined the work carry the number of the turn that reads them (steer spec 3).
    message.joined || message.turn_id.is_some() && before.is_some_and(|s| s.turn_id == message.turn_id)
}

/// A line among a turn's steps as the turn shows it: a failed call an older log wrote as an error
/// is a failed result.
fn shown_step(e: &LogEntry) -> LogEntry {
    match e.kind {
        LogKind::Error => LogEntry { kind: LogKind::ToolResult, text: format!("{TOOL_FAILED}{}", e.text), ..e.clone() },
        _ => e.clone(),
    }
}

/// Puts `text` under the sent answer card `item` as (part of) its closing text.
fn attach_closing(item: &mut ActivityItem, text: LogEntry) {
    match item {
        ActivityItem::Message(entry) => {
            let entry = std::mem::take(entry);
            *item = ActivityItem::ReplyWithClosing { entry, closing: vec![text] };
        }
        ActivityItem::ReplyWithClosing { closing, .. } => closing.push(text),
        _ => {}
    }
}

/// Transforms raw runtime log entries into UI-ready items without mutating runtime data. The log
/// is read as the web console reads it ([`log_pieces`]) and folds as it does ([`fold_marks_in`]),
/// whatever `filter` then leaves out:
/// - steps (`Thinking` / `Tool` / `ToolResult`) fold into a `Turn` (left out under `ChatOnly`);
/// - a `ReplyOut` that repeats the text before it is a compact `ReplyDelivered` badge;
/// - the text a turn ended with after answering its request goes under that answer's card, and
///   is left out when it says what the answer says. Not for `running_turn`: it may go on.
pub fn prepare_activity_items(
    log: &[LogEntry],
    filter: ActivityFilter,
    running_turn: Option<u64>,
) -> (Vec<ActivityItem>, ActivityStats) {
    let pieces = log_pieces(log);
    let folds: HashMap<u64, (u64, FoldKind)> =
        fold_marks_in(log, &pieces, running_turn).into_iter().map(|m| (m.seq, (m.into, m.kind))).collect();
    let mut items = Vec::new();
    let mut stats = ActivityStats::default();
    // The newest folded turn since the last incoming message: where a turn-end note goes.
    let mut turn_at: Option<usize> = None;
    // Where each sent answer's card is: closing texts go under it.
    let mut card_of: HashMap<u64, usize> = HashMap::new();

    for piece in &pieces {
        match piece {
            Piece::Steps(steps) => {
                let narration = steps.iter().filter(|&&i| log[i].kind == LogKind::Assistant).count();
                stats.chat_count += narration;
                stats.work_count += steps.len() - narration;
                if filter == ActivityFilter::All {
                    turn_at = Some(items.len());
                    let steps: Vec<LogEntry> = steps.iter().map(|&i| shown_step(&log[i])).collect();
                    items.push(ActivityItem::Turn { group_id: steps[0].seq, steps, end_note: None });
                }
            }
            Piece::Texts(texts) => {
                for e in texts.iter().map(|&i| &log[i]) {
                    let under = folds.get(&e.seq).filter(|(_, kind)| *kind != FoldKind::Delivered);
                    match under.and_then(|(into, kind)| Some((*card_of.get(into)?, *kind))) {
                        // Not a message of its own: not counted either.
                        Some((at, FoldKind::Closing)) => attach_closing(&mut items[at], e.clone()),
                        Some(_) => {}
                        None => {
                            stats.chat_count += 1;
                            items.push(ActivityItem::Message(e.clone()));
                        }
                    }
                }
            }
            Piece::Line(i) => {
                let entry = &log[*i];
                match entry.kind {
                    LogKind::UserIn | LogKind::RequestIn | LogKind::ReplyIn => {
                        turn_at = turn_at.filter(|&i| items.get(i).is_some_and(|turn| came_during(entry, turn)));
                        stats.chat_count += 1;
                        items.push(ActivityItem::Message(entry.clone()));
                    }
                    LogKind::ReplyOut if folds.get(&entry.seq).is_some_and(|(_, k)| *k == FoldKind::Delivered) => {
                        let routed = routed_message(entry);
                        items.push(ActivityItem::ReplyDelivered {
                            entry: entry.clone(),
                            target: routed.as_ref().map(|r| r.peer.to_string()),
                            req_id: routed.as_ref().and_then(|r| r.req_id),
                        });
                    }
                    LogKind::ReplyOut => {
                        stats.chat_count += 1;
                        card_of.insert(entry.seq, items.len());
                        items.push(ActivityItem::Message(entry.clone()));
                    }
                    LogKind::SendOut | LogKind::Error => {
                        stats.chat_count += 1;
                        items.push(ActivityItem::Message(entry.clone()));
                    }
                    LogKind::System if is_turn_summary_system(entry) => {
                        if filter == ActivityFilter::ChatOnly {
                            continue;
                        }
                        if let Some(ActivityItem::Turn { end_note, .. }) = turn_at.and_then(|i| items.get_mut(i)) {
                            *end_note = Some(entry.text.trim_start_matches("턴 종료 ·").trim().to_string());
                            continue;
                        }
                        items.push(ActivityItem::Message(entry.clone()));
                    }
                    // Other lines (`log_pieces` puts steps and texts elsewhere).
                    _ => items.push(ActivityItem::Message(entry.clone())),
                }
            }
        }
    }
    (items, stats)
}

/// The turn `st` is running, whose lines don't fold yet (5.2). A machine's mirror gets the turn's
/// number from its backend (`running_turn`); from an older backend it has only the lines: there
/// it is the newest turn in the log.
fn running_turn_of(st: &NodeState) -> Option<u64> {
    running_turn_in(st.running_turn(), &st.log)
}

/// [`running_turn_of`]: `running`, the node's own number while it runs.
fn running_turn_in(running: Option<u64>, log: &[LogEntry]) -> Option<u64> {
    let newest = log.iter().rev().find_map(|e| e.turn_id);
    running.map(|t| newest.map_or(t, |n| n.max(t)))
}

/// The newest folded turn when nothing but messages that wait for its end has come in after it,
/// i.e. the turn a running node is working on right now (its latest steps stay visible).
fn live_turn_id<'a>(items: impl DoubleEndedIterator<Item = &'a ActivityItem>) -> Option<u64> {
    let mut waiting: Vec<&LogEntry> = Vec::new();
    for item in items.rev() {
        match item {
            ActivityItem::Turn { group_id, .. } => {
                return waiting.iter().all(|m| came_during(m, item)).then_some(*group_id);
            }
            ActivityItem::Message(e) if matches!(e.kind, LogKind::UserIn | LogKind::RequestIn | LogKind::ReplyIn) => {
                waiting.push(e);
            }
            _ => {}
        }
    }
    None
}

impl GraphEditor {
    /// The node whose log the card with this seq is in.
    pub(super) fn entry_node(&self, seq: u64) -> u64 {
        match seq >> 40 {
            0 => self.act.rows.key.1,
            node => node,
        }
    }

    /// Parks the composer's text and images under the current selection, so another node starts
    /// with an empty composer and this one gets its draft back on return.
    pub(super) fn stash_chat_draft(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.selected else { return };
        let mid = self.active_machine.clone();
        let gid = self.active_graph_id.clone();
        let draft = ChatDraft {
            text: self.chat.read(cx).text().to_string(),
            images: std::mem::take(&mut self.pending_images),
            files: std::mem::take(&mut self.pending_files),
            rewrite: self.rewrite.take(),
        };
        let graph = &self.graph;
        // Drafts of deleted nodes and groups go away with them.
        self.chat_drafts
            .retain(|(m, g, id), _| *m != mid || *g != gid || graph.node(*id).is_some() || graph.group(*id).is_some());
        let exists = graph.node(sel).is_some() || graph.group(sel).is_some();
        let attached = !draft.images.is_empty() || !draft.files.is_empty();
        if exists && (!draft.text.trim().is_empty() || attached || draft.rewrite.is_some()) {
            self.chat_drafts.insert((mid, gid, sel), draft);
        } else {
            self.chat_drafts.remove(&(mid, gid, sel));
        }
    }

    /// Fills the composer with the current selection's draft (empty when there is none).
    pub(super) fn restore_chat_draft(&mut self, cx: &mut Context<Self>) {
        let draft = self
            .selected
            .and_then(|sel| self.chat_drafts.remove(&(self.active_machine.clone(), self.active_graph_id.clone(), sel)))
            .unwrap_or_default();
        self.pending_images = draft.images;
        self.pending_files = draft.files;
        self.attach_failed = None;
        self.rewrite = draft.rewrite;
        self.chat.update(cx, |c, cx| c.set_text(draft.text, cx));
    }

    /// For the band of agent `id` that waits for a usage limit: the limit of its machine that
    /// holds it back, and who else waits for it. `None` without such a limit (an older backend,
    /// a limit of its own).
    fn limit_note(&self, id: u64) -> Option<String> {
        let node = self.graph.node(id)?;
        let blocks = &self.machine(&self.active_machine)?.blocks;
        let family = crate::runtime::model_family(&self.graph, node, self.node_cli_defaults(node));
        let block = super::attention::block_for(blocks, &self.active_graph_id, id, node.runtime, family)?;
        Some(super::attention::limit_band_note(block, &self.active_graph_id, id))
    }

    /// What waits at agent `id` of the graph shown (pending-messages spec 3, 4): one judgment, with
    /// one grace, for the log, the canvas card and the overview, so all three count the same.
    pub(super) fn waiting_at(&self, s: &crate::runtime::State, id: u64) -> WaitingView {
        let Some(st) = s.nodes.get(&id) else { return WaitingView::default() };
        // 0 is no agent: what came from there came from the user (ask-user spec 2.1).
        let name_of = |n: u64| {
            self.graph
                .node(n)
                .map_or_else(|| if n == 0 { "사용자".into() } else { format!("#{n}") }, |x| x.name.clone())
        };
        let graph = format!("{:?}/{}", self.active_machine, self.active_graph_id);
        let wait_all = self.graph.node(id).is_some_and(|n| n.wait_all_replies);
        waiting::waiting_view(
            st,
            &s.requests,
            &graph,
            id,
            s.paused,
            wait_all,
            &mut self.act.waiting_grace.borrow_mut(),
            std::time::Instant::now(),
            &name_of,
        )
    }

    pub(super) fn render_activity(&mut self, id: u64, cx: &mut Context<Self>) -> AnyElement {
        self.log_views.begin_frame(format!("activity:{}:{id}", self.active_graph_id));
        let key = (self.active_graph_id.clone(), id);
        let now_ms = chrono::Local::now().timestamp_millis();
        let query = self.act.search.active_query();
        let filter = self.activity_filter;
        let history_key = (self.active_machine.clone(), self.active_graph_id.clone(), id);
        let snap = {
            let mut s = self.runtime.lock();
            let (first, discarded) = history::sync_with_mirror(&mut self.act.older, &mut s, &history_key);
            self.act.older_mirror = self.act.older.keeping().map(|_| self.runtime.clone());
            match s.nodes.get(&id) {
                Some(st) => {
                    let anchor = self.act.list.card_anchor();
                    if discarded {
                        self.act.limits.remove(&key);
                        if let (Some(anchor), Some(first)) = (anchor, first)
                            && matches!(anchor.id, RowId::Card(seq) if seq < first)
                        {
                            self.act.older_anchor = Some(Anchor { id: RowId::Card(first), offset: 0. });
                        }
                    }
                    let limit = self.act.limit(&key);
                    let waiting = self.waiting_at(&s, id);
                    let older = &self.act.older.log.as_ref().unwrap().entries;
                    // Plan the visible window by reference; clone text only when its cards change.
                    // The user's waiting messages are drawn at the end instead (spec 3, 5).
                    let joined: Vec<&LogEntry> = joined_entries(older, &st.log)
                        .into_iter()
                        .filter(|e| !waiting::hides(e, &waiting.mine))
                        .collect();
                    let mut skip = joined.len().saturating_sub(limit);
                    // Searching reaches back to the first hit, however old.
                    if !query.is_empty()
                        && let Some(first) = joined.iter().position(|e| e.text.to_lowercase().contains(&query))
                    {
                        skip = skip.min(first);
                    }
                    // So does `보기` to a graph edit's record line.
                    if let Some((_, edit)) = self.act.focus_edit.filter(|(node, _)| *node == id)
                        && let Some(at) = joined.iter().position(|e| super::graph_edit_ui::records_edit_line(e, edit))
                    {
                        skip = skip.min(at);
                    }
                    let run = (st.status == Status::Running).then(|| RunInfo {
                        // From when it started, not when it was sent (spec 4.3).
                        elapsed_ms: st
                            .active
                            .and_then(|r| s.requests.get(&r))
                            .and_then(|r| waiting::run_clock_ms(r.created_ms, r.started_ms, now_ms)),
                        idle_ms: st.idle_ms(),
                    });
                    let log = &joined[skip..];
                    let running_turn = running_turn_of(st);
                    let prep_key = PrepKey {
                        machine: self.active_machine.clone(),
                        graph: self.active_graph_id.clone(),
                        node: id,
                        filter,
                        len: log.len(),
                        first: log.first().map(|e| e.seq),
                        last: log.last().map(|e| e.seq),
                        older_len: older.len(),
                        older_first: older.first().map(|e| e.seq),
                        running_turn,
                        waiting: waiting::mine_hash(&waiting.mine),
                    };
                    // Only a changed log (or filter) is turned into cards again.
                    let fresh = (self.act.prepared.as_ref().map(|p| &p.key) != Some(&prep_key)).then(|| {
                        let log: Vec<LogEntry> = log.iter().map(|e| (**e).clone()).collect();
                        prepare_activity_items(&log, filter, running_turn)
                    });
                    NodeSnap {
                        working_tool: run.is_some().then(|| last_tool_line(&st.log).unwrap_or_default()),
                        total: log.last().map_or(0, |e| e.seq as usize + 1),
                        prepared: Some((prep_key, fresh)),
                        running: run.and_then(|_| Some(RunningTurn { id: log.last()?.turn_id?, now_ms })),
                        run,
                        hidden_older: skip,
                        dropped: st.dropped_entries,
                        omitted: st.omitted_older,
                        log_file: st.log_file.clone(),
                        draft: st.draft.clone(),
                        failure: (st.status == Status::Error).then_some(st.failure_kind).flatten(),
                        quota_retry_at_ms: st.quota_retry_at_ms,
                        waiting,
                        notices: st.notices.len(),
                        retry: retryable_request(id, s.requests.values()),
                        steering: st.steering(),
                    }
                }
                None => {
                    self.act.older.ensure(history_key.clone(), None);
                    self.act.prepared = None;
                    NodeSnap::default()
                }
            }
        };
        let NodeSnap {
            total,
            prepared,
            run,
            running,
            hidden_older,
            dropped,
            omitted,
            log_file,
            draft,
            failure,
            quota_retry_at_ms,
            waiting,
            notices,
            retry,
            working_tool,
            steering,
        } = snap;
        let node_meta = self.graph.node(id).map(|n| (n.name.clone(), n.runtime.color()));
        let timeout_min = self.graph.node(id).map_or(30, |n| n.timeout_min);
        if let Some((key, Some((items, stats)))) = prepared {
            self.act.prepared = Some(PreparedLog { key, items: items.into_iter().map(Rc::new).collect(), stats });
        }
        let (items, stats) = self
            .act
            .prepared
            .as_ref()
            .filter(|p| p.key.graph == self.active_graph_id && p.key.node == id)
            .map(|p| (p.items.clone(), p.stats))
            .unwrap_or_default();
        let live_turn = run.and_then(|_| live_turn_id(items.iter().map(|i| &**i)));
        let added = {
            let items = items.clone();
            move |prev: usize| count_cards_since(items.iter().map(|i| &**i), prev)
        };
        let feed: Vec<FeedItem> =
            items.into_iter().map(|item| FeedItem { item, meta: node_meta.clone(), sender: None }).collect();

        // Who the composer sends to: only worth a line for a group ("group → leader"); a node's
        // composer obviously talks to the node whose panel it sits in.
        let to_name = node_meta.as_ref().map_or_else(|| "?".to_string(), |(n, _)| n.clone());
        let group_to = self.selected.and_then(|s| self.graph.group(s)).map(|g| format!("{} → {}", g.name, to_name));
        let queue_len = waiting.count;
        let status_strip =
            (run.is_some() || waiting.count > 0 || waiting.strip_head.is_some() || notices > 0).then(|| {
                let info = StripInfo {
                    run,
                    steering,
                    timeout_min,
                    tool: working_tool.unwrap_or_default(),
                    head: waiting.strip_head,
                    waiting: waiting.count,
                    counts_only: waiting.counts_only,
                    notices,
                };
                self.render_status_strip(id, info, cx)
            });
        let params = FeedParams {
            key,
            total,
            added: &added,
            live_turn,
            running,
            stats,
            older: {
                let history = self.act.older.log.as_ref();
                let state = history.map_or(&OlderState::Idle, |h| &h.state);
                let (backend, lost) = history_counts(history, log_file.is_some(), dropped, omitted);
                older_row(
                    hidden_older,
                    Some(backend),
                    lost,
                    state,
                    self.act.older.old_backends.contains(&self.active_machine),
                )
                .map(|mut row| {
                    row.file = log_file;
                    row
                })
            },
            failure_hint: if quota_retry_at_ms.is_some() { None } else { failure.map(|f| f.hint()) },
            quota_retry: quota_retry_at_ms.map(|at| (id, at)),
            quota_note: quota_retry_at_ms.and_then(|_| self.limit_note(id)),
            standin_band: self.render_standin_band(id, cx),
            member_chips: None,
            status_strip,
            queue_len,
            waiting: Some(waiting),
            retry,
            draft: draft.map(|d| (d, node_meta.clone())),
            export_node: Some(id),
            to: group_to.map(|label| (label, node_meta.as_ref().map_or(ACCENT, |(_, c)| *c))),
            empty_hint: "아래에 메시지를 보내면 이 에이전트가 일을 시작해요",
        };
        self.render_feed(params, feed, cx)
    }

    /// The one status line above the composer: "● 실행 중 1:53 · {last tool} · 알림 3 · 대기 2 ↓ ·
    /// ■ 중지" (pending-messages spec 4). The idle countdown only shows from 75% of the timeout
    /// on. Without a turn the head word says why nothing starts (`멈춤`, `한도 대기`, ...).
    /// "대기 N ↓" goes to the waiting area at the end of the log. Unread notices add a faint
    /// "알림 N", which is all an idle node shows.
    fn render_status_strip(&self, node: u64, info: StripInfo, cx: &mut Context<Self>) -> AnyElement {
        let StripInfo { run, steering, timeout_min, tool, head, waiting, counts_only, notices } = info;
        let head = match (run, head) {
            (Some(_), _) if steering => Some("덧붙인 말로 바꾸는 중…".to_string()),
            (Some(run), _) => Some(match run.elapsed_ms {
                Some(ms) => format!("실행 중 {}", fmt_span(ms)),
                None => "실행 중".to_string(),
            }),
            (None, head) => head.map(str::to_string),
        };
        let idle = run.map(|r| idle_state(r.idle_ms, timeout_min)).filter(|(_, warn)| *warn).map(|(text, _)| text);
        let line = div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(FS_BODY_SM))
            .when_some(head, |d, head| {
                d.child(dot(if run.is_some() { ACCENT } else { FAINT }, 6.))
                    .child(div().flex_none().whitespace_nowrap().text_color(rgb(MUTED)).child(head))
            })
            // The tool's name gives way first when the panel is narrow (spec 4.4).
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(MONO)
                    .text_color(rgb(FAINT))
                    .when(!tool.is_empty(), |d| d.child(tool)),
            )
            .when_some(idle, |d, text| {
                d.child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(rgb(AMBER)).child(text))
            })
            .when(notices > 0, |d| {
                d.child(
                    div()
                        .id("notice-count")
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(rgb(FAINT))
                        .child(format!("알림 {notices}"))
                        .tooltip(tip("답장이 필요 없는 알림 · 다음 턴에 함께 전달돼요")),
                )
            })
            .when(waiting > 0 && counts_only, |d| {
                // An older backend sent only the count: nothing to go to (spec 5).
                d.child(div().flex_none().whitespace_nowrap().text_color(rgb(MUTED)).child(format!("대기 {waiting}")))
            })
            .when(waiting > 0 && !counts_only, |d| {
                d.child(
                    self.wait_button("queue-to-bottom", WaitButton::ToBottom, cx)
                        .text_color(rgb(MUTED))
                        .child(format!("대기 {waiting} ↓"))
                        .tooltip(tip("대기 중인 메시지로 가기 · 로그 맨 아래"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.log_follow.jumped_to_bottom();
                            this.act.list.scroll_to_bottom();
                            cx.notify();
                        })),
                )
            })
            .when(run.is_some(), |d| {
                d.child(
                    ghost("working-stop")
                        .flex_none()
                        .whitespace_nowrap()
                        .px_1p5()
                        .py_0p5()
                        .text_size(px(FS_BODY_SM))
                        .text_color(rgb(RED))
                        .child("■ 중지")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.runtime.stop_node(node);
                            cx.notify();
                        })),
                )
            });
        div()
            .flex_none()
            .px_4()
            .py_1()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(line)
            .into_any_element()
    }

    /// A small button of the waiting area: it takes the keyboard focus on a click, and Enter or
    /// Space press it then (spec 5).
    fn wait_button(
        &self,
        id: impl Into<ElementId>,
        key: WaitButton,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let focus =
            self.act.wait_focus.borrow_mut().entry(key).or_insert_with(|| cx.focus_handle().tab_stop(true)).clone();
        div()
            .id(id.into())
            .track_focus(&focus)
            .flex_none()
            .whitespace_nowrap()
            .px_1p5()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(gpui::transparent_black())
            .focus(|s| s.border_color(alpha(ACCENT, 0x99)))
            .text_size(px(FS_BODY_SM))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
    }

    /// The divider and the line that says when the waiting messages start (spec 3, "머리 줄").
    fn render_wait_head(&self, text: &'static str) -> AnyElement {
        div()
            .w_full()
            .pt_1()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(div().w_full().h(px(1.)).bg(rgb(BORDER)))
            .child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(text))
            .into_any_element()
    }

    /// `다른 에이전트 · 요청 2 · 답장 1 ▸`, opening to one line per request or reply.
    fn render_wait_others(&self, others: &OthersWaiting, cx: &mut Context<Self>) -> AnyElement {
        let open = self.act.wait_others_open;
        let (summary, errors) = others.summary();
        let toggle = self
            .wait_button("wait-others", WaitButton::Others, cx)
            .flex()
            .items_center()
            .gap_1p5()
            .text_color(rgb(MUTED))
            .child(summary)
            .when_some(errors, |d, errors| d.child(div().text_color(rgb(RED)).child(format!("· {errors}"))))
            .child(if open { "▾" } else { "▸" })
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.act.wait_others_open = !this.act.wait_others_open;
                cx.notify();
            }));
        let rows = open.then(|| {
            others.rows.iter().map(|r| {
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_2()
                    .text_size(px(FS_BODY_SM))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(150.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(rgb(MUTED))
                            .child(r.who.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(rgb(TEXT))
                            .child(r.preview.clone()),
                    )
                    .child(div().flex_none().text_size(px(FS_META)).text_color(rgb(FAINT)).child(r.time.clone()))
            })
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(toggle)
            .when_some(rows, |d, rows| d.children(rows))
            .into_any_element()
    }

    /// One waiting message of the user (spec 3, "내 메시지"): where its bubble would be, dashed and
    /// unfilled, `대기 중` with when it was sent, `수정` and `취소`. Folded to `lines` lines, or
    /// `open` in full as the log shows it; attachments are `📎 첨부 N` until it opens.
    fn render_wait_mine(
        &self,
        node: u64,
        msg: &MyWaiting,
        (lines, open): (usize, bool),
        highlighted: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let req = msg.req;
        let editing = self.rewriting(req);
        let (text, images) = waiting::text_and_images(&super::figure::fold_figures(&msg.text));
        let folds = waiting::folds(&msg.text, lines);
        // Into the running work instead (steer spec 4), only while that can be.
        let steer = (self.steer_view(node, Some(req)).button == SteerButton::Ready).then(|| {
            self.wait_button(("wait-steer", req), WaitButton::Steer(req), cx)
                .text_color(rgb(MUTED))
                .child("지금 전하기")
                .tooltip(tip("지금 하던 단계를 멈추고, 한 일은 둔 채 이 말로 이어서 해요"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.steer_waiting(node, req, cx)))
        });
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .text_size(px(FS_BODY_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child(if editing { "수정 중" } else { "대기 중" }),
            )
            .child(div().flex_none().text_size(px(FS_META)).text_color(rgb(FAINT)).child(msg.sent.clone()))
            .child(div().flex_1())
            .children(steer)
            .child(
                self.wait_button(("wait-edit", req), WaitButton::Edit(req), cx)
                    .text_color(rgb(MUTED))
                    .child("수정")
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.edit_waiting(node, req, window, cx);
                    })),
            )
            .child(
                self.wait_button(("wait-cancel", req), WaitButton::Cancel(req), cx)
                    .text_color(rgb(RED))
                    .child("취소")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.guard_edit(cx) {
                            this.cancel_request(req, cx);
                        }
                    })),
            );
        let body = if open {
            div()
                .text_size(px(FS_BODY))
                .line_height(relative(1.55))
                .text_color(rgb(TEXT))
                .child(render_markdown(
                    &format!("wait-{req}"),
                    &msg.text,
                    Place::Finished,
                    self.copied_key.as_deref(),
                    &self.log_views,
                    cx,
                ))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(px(FS_BODY))
                        .line_height(relative(1.55))
                        .text_color(rgb(TEXT))
                        .line_clamp(lines)
                        .child(text),
                )
                .when(images > 0, |d| {
                    d.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(format!("📎 첨부 {images}")))
                })
                .into_any_element()
        };
        let whole = folds.then(|| {
            self.wait_button(("wait-whole", req), WaitButton::Whole(req), cx)
                .text_size(px(FS_META))
                .text_color(rgb(FAINT))
                .child(if open { "접기 ▴" } else { "전체 보기 ▾" })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !this.act.wait_open.remove(&req) {
                        this.act.wait_open.insert(req);
                    }
                    cx.notify();
                }))
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .child(
                div()
                    .on_mouse_down(MouseButton::Right, Self::open_message_menu(MessageTarget::Request(req), cx))
                    .max_w(relative(0.88))
                    .min_w(px(140.))
                    .px_3p5()
                    .py_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_dashed()
                    .border_color(rgb(BORDER_STRONG))
                    .when(highlighted, |d| d.border_2().border_color(alpha(ACCENT, 0xcc)).bg(alpha(ACCENT, 0x10)))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(header)
                    .child(body)
                    .when_some(whole, |d, b| d.child(div().flex().justify_end().child(b))),
            )
            .into_any_element()
    }

    /// The reply being written right now: a dimmed assistant card labelled "작성 중…". It uses its
    /// own cache key (`draft-<node>`), so it never collides with a log entry's `msg-<seq>`.
    fn render_draft_card(&self, entry: &LogEntry, meta: Option<&(String, u32)>, cx: &mut Context<Self>) -> AnyElement {
        let (name, color) = meta.cloned().unwrap_or_else(|| ("에이전트".to_string(), ACCENT));
        let key = format!("draft-{}", self.selected.unwrap_or(0));
        let md = render_markdown(&key, &entry.text, Place::Draft, self.copied_key.as_deref(), &self.log_views, cx);
        div()
            .w_full()
            .px_4()
            .py_3()
            .rounded_xl()
            .bg(alpha(SURFACE, 0xaa))
            .border_1()
            .border_color(alpha(BORDER, 0xaa))
            .opacity(0.8)
            .flex()
            .flex_col()
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pb_1p5()
                    .border_b_1()
                    .border_color(alpha(BORDER, 0x88))
                    .child(dot(color, 7.5))
                    .child(
                        div()
                            .text_size(px(FS_BODY_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(name),
                    )
                    .child(div().text_size(px(FS_META)).text_color(rgb(ACCENT)).child("작성 중…")),
            )
            .child(md)
            .into_any_element()
    }

    /// "요청 #N 실패/중단 · ↻ 다시 보내기" at the end of the log (where the working card sits while
    /// a turn runs). Tied to the request itself, so it works for interrupted requests too.
    fn render_retry_row(&self, rid: u64, status: RequestStatus, cx: &mut Context<Self>) -> AnyElement {
        let what = if status == RequestStatus::Interrupted { "중단됨" } else { "실패" };
        div()
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .rounded_lg()
            .bg(alpha(RED, 0x12))
            .border_1()
            .border_color(alpha(RED, 0x44))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(RED))
                    .child(format!("요청 #{rid} {what}")),
            )
            .child(
                ghost(("retry-req", rid))
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(ACCENT))
                    .child("↻ 다시 보내기")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.retry_request(rid, cx))),
            )
            .into_any_element()
    }

    /// Writes `node`'s whole log, read from the backend's log file, to a Markdown file the user
    /// picks.
    pub(super) fn export_log_markdown(&mut self, node: u64, cx: &mut Context<Self>) {
        let Some(name) = self.graph.node(node).map(|n| n.name.clone()) else { return };
        // Keep this node's retained log as a fallback: the dialog can stay open while another
        // graph or node is shown.
        let (log, dropped, running) = {
            let s = self.runtime.lock();
            s.nodes.get(&node).map(|st| (st.log.clone(), st.dropped_entries, running_turn_of(st))).unwrap_or_default()
        };
        let exported_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let rt = self.runtime.clone();
        let full = cx.background_executor().spawn(async move { rt.fetch_full_log(node) });
        let dir = (!self.graph.workspace.trim().is_empty())
            .then(|| std::path::PathBuf::from(&self.graph.workspace))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("{name}-log.md")));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let full = full.await;
            this.update(cx, |this, cx| {
                // Without the file (an older backend, a lost connection) the retained part is all
                // there is.
                let partial = full.is_err() && dropped > 0;
                let (log, dropped) = whole_log(full.ok(), log, dropped);
                match std::fs::write(&path, export_markdown(&name, &exported_at, &log, dropped, running)) {
                    Ok(()) if partial => {
                        this.notice(format!("전체 로그를 읽지 못해 최근 항목만 내보냈어요: {}", path.display()))
                    }
                    Ok(()) => this.notice(format!("로그를 내보냈어요: {}", path.display())),
                    Err(e) => this.notice_error(format!("로그를 저장하지 못했어요: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "↻ 다시 보내기": sends the failed request again as a new request.
    pub(super) fn retry_request(&mut self, rid: u64, cx: &mut Context<Self>) {
        let sent = self.runtime.retry_request(rid);
        self.report_resent(sent, cx);
    }

    /// The group's "팀" tab: every member's chat-level activity merged by time, with a sender
    /// badge on each card and member chips (status + show/hide) on top.
    pub(super) fn render_team_feed(&mut self, gid: u64, cx: &mut Context<Self>) -> AnyElement {
        self.act.clear_older();
        self.log_views.begin_frame(format!("team:{}:{gid}", self.active_graph_id));
        let Some(group) = self.graph.group(gid).cloned() else { return div().into_any_element() };
        let filter = self.activity_filter;
        let mut rows: Vec<((u64, String), usize, FeedItem)> = Vec::new();
        let mut summary: Vec<(u64, String, Status, bool)> = Vec::new();
        let mut stats = ActivityStats::default();
        let mut total = 0usize;
        {
            let s = self.runtime.lock();
            for (mi, mid) in group.members.iter().enumerate() {
                let Some(node) = self.graph.node(*mid) else { continue };
                let color = node.runtime.color();
                let st = s.nodes.get(mid);
                // `질문 대기` from the guard held here, not from a helper that locks again.
                summary.push((*mid, node.name.clone(), st.map_or(Status::Idle, |x| x.status), s.waits_for_user(*mid)));
                let Some(st) = st else { continue };
                total += st.log.last().map_or(0, |e| e.seq as usize + 1);
                if self.act.team_hidden.contains(mid) {
                    continue;
                }
                let skip = st.log.len().saturating_sub(LOG_RENDER_MAX);
                // Seqs are per node: tag them with the node so cards and expand state stay distinct.
                let log: Vec<LogEntry> = st.log[skip..]
                    .iter()
                    .cloned()
                    .map(|mut e| {
                        e.seq = team_seq(*mid, e.seq);
                        e
                    })
                    .collect();
                // Each member's log folds as its own log does (5.2).
                let (items, st_stats) = prepare_activity_items(&log, filter, running_turn_of(st));
                stats.chat_count += st_stats.chat_count;
                stats.work_count += st_stats.work_count;
                for item in items {
                    let sender = Some((node.name.clone(), color));
                    rows.push((
                        item_time_key(&item),
                        mi,
                        FeedItem { item: Rc::new(item), meta: sender.clone(), sender },
                    ));
                }
            }
        }
        // Stable sort: entries of one member keep their own order.
        rows.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        let feed: Vec<FeedItem> = rows.into_iter().map(|(_, _, f)| f).collect();

        let leader = group.leader().and_then(|l| self.graph.node(l)).map(|n| (n.name.clone(), n.runtime.color()));
        let to_label = format!("{} → {}", group.name, leader.as_ref().map_or("?", |(n, _)| n.as_str()));
        let chips = div()
            .flex_none()
            .px_4()
            .py_1p5()
            .flex()
            .flex_wrap()
            .gap_1p5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .children(summary.into_iter().map(|(mid, name, status, asks)| {
                let on = !self.act.team_hidden.contains(&mid);
                chip(("team-member", mid), format!("{name} · {}", status_word(status, asks)), on).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        if !this.act.team_hidden.remove(&mid) {
                            this.act.team_hidden.insert(mid);
                        }
                        cx.notify();
                    },
                ))
            }))
            .into_any_element();
        let added = move |prev: usize| total.saturating_sub(prev);
        let params = FeedParams {
            key: (self.active_graph_id.clone(), gid),
            total,
            added: &added,
            live_turn: None,
            running: None,
            stats,
            older: None,
            failure_hint: None,
            quota_retry: None,
            quota_note: None,
            standin_band: None,
            member_chips: Some(chips),
            status_strip: None,
            queue_len: 0,
            waiting: None,
            retry: None,
            draft: None,
            export_node: None,
            to: Some((to_label, leader.map_or(ACCENT, |(_, c)| c))),
            empty_hint: "멤버들이 일을 시작하면 대화가 시간순으로 모여요",
        };
        self.render_feed(params, feed, cx)
    }

    /// Everything below the sidebar header: filters, search, the card list and the composer.
    fn render_feed(&mut self, mut p: FeedParams<'_>, mut feed: Vec<FeedItem>, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.act.kind;
        feed.retain(|f| passes_kind(&f.item, kind));

        // The waiting area: none while nothing waits, or when an older backend sent only a count.
        let waiting = p.waiting.take().filter(|w| !w.counts_only && w.count > 0);
        let mine: Vec<u64> = waiting.iter().flat_map(|w| &w.mine).map(|m| m.req).collect();
        self.act.wait_open.retain(|req| mine.contains(req));

        // Search: which cards contain the query, and which one is current. The user's waiting
        // messages come last (spec 5).
        let query = self.act.search.active_query();
        self.log_views.set_highlight(&query);
        let matches: Vec<usize> = if query.is_empty() {
            Vec::new()
        } else {
            feed.iter().enumerate().filter(|(_, f)| item_contains(&f.item, &query)).map(|(i, _)| i).collect()
        };
        let wait_hits: Vec<u64> = waiting
            .iter()
            .flat_map(|w| &w.mine)
            .filter(|m| !query.is_empty() && m.text.to_lowercase().contains(&query))
            .map(|m| m.req)
            .collect();
        let hits = matches.len() + wait_hits.len();
        self.act.search.count = hits;
        self.act.search.current = if hits == 0 { 0 } else { self.act.search.current % hits };
        let current_item = matches.get(self.act.search.current).copied();
        let current_wait = self.act.search.current.checked_sub(matches.len()).and_then(|i| wait_hits.get(i)).copied();

        // Scrolling: follow the bottom, or jump to a search hit / a request that was clicked.
        let near_bottom = self.act.list.near_bottom();
        let anchor = self.act.list.anchor();
        let same_log = self.log_follow.is_showing(&p.key);
        if !same_log {
            self.act.step_scrolls.borrow_mut().clear();
            self.act.closing_focus.borrow_mut().clear();
            self.act.wait_focus.borrow_mut().clear();
        }
        // What the user folded during a search counts until the search closes (a new query or
        // the next hit keeps it), or another log shows.
        if !keeps_closing_folds(same_log, self.act.search.open) {
            self.act.closing_folded.clear();
        }
        let mut action =
            self.log_follow
                .update(p.key.clone(), p.total, near_bottom, anchor, self.last_log_len == 0, |prev| (p.added)(prev));
        self.last_log_len = p.total.max(1);
        let mut jump_to: Option<usize> = None;
        // A waiting message to go to, by its request.
        let mut jump_wait: Option<u64> = None;
        if self.act.search.jump {
            self.act.search.jump = false;
            jump_to = current_item;
            jump_wait = current_wait;
        }
        let focus_rid = self.act.focus_req.filter(|(node, _)| *node == p.key.1).map(|(_, rid)| rid);
        if let Some(rid) = focus_rid
            && self.act.focus_jump
        {
            self.act.focus_jump = false;
            // From the timeline to a request that waits: to its place in the waiting area (spec 5).
            match feed.iter().position(|f| item_req_id(&f.item) == Some(rid)) {
                Some(i) => (jump_to, jump_wait) = (Some(i), None),
                None if mine.contains(&rid) => (jump_to, jump_wait) = (None, Some(rid)),
                None => {}
            }
        }
        let focus_edit = self.act.focus_edit.filter(|(node, _)| *node == p.key.1).map(|(_, edit)| edit);
        if let Some(edit) = focus_edit
            && self.act.focus_jump
        {
            self.act.focus_jump = false;
            jump_to = feed.iter().position(|f| super::graph_edit_ui::records_edit(&f.item, edit)).or(jump_to);
        }
        if let Some(i) = jump_to {
            self.reveal_item(&feed[i].item, &query);
        }
        if hits > 0 && action == FollowAction::StickToBottom {
            action = FollowAction::None; // do not pull the reader off a search hit
        }
        let toolbar = self.render_feed_toolbar(p.member_chips.take(), p.export_node, cx);
        let search_bar = self.act.search.open.then(|| self.render_search_bar(cx));

        let mut rows: Vec<FeedRow> = Vec::with_capacity(feed.len() + 4 + mine.len());
        rows.extend(p.older.take().map(FeedRow::Older));
        let lead = rows.len();
        let no_search_hits = !query.is_empty() && hits == 0;
        // Only waiting messages: no "아직 활동이 없어요" above them (spec 5).
        if (feed.is_empty() && waiting.is_none()) || no_search_hits {
            let (title, hint) = if !query.is_empty() || kind != KindFilter::Any {
                ("조건에 맞는 항목이 없어요", "검색어나 상단의 필터를 바꿔 보세요")
            } else if p.stats.work_count > 0 && self.activity_filter == ActivityFilter::ChatOnly {
                ("표시할 대화 메시지가 없어요", "⋯ 메뉴에서 '대화만 보기'를 끄면 작업 과정도 보여요")
            } else {
                ("아직 활동이 없어요", p.empty_hint)
            };
            rows.push(FeedRow::Empty { title, hint });
        }
        if !no_search_hits {
            rows.extend(feed.into_iter().map(FeedRow::Card));
        }
        rows.extend(p.draft.take().map(|(entry, meta)| FeedRow::Draft(Box::new(entry), meta)));
        rows.extend(p.retry.map(|(rid, status)| FeedRow::Retry(rid, status)));
        // The waiting area, below everything else; filters don't hide it (spec 3, 5).
        if let Some(w) = waiting {
            rows.push(FeedRow::WaitHead(w.head.unwrap_or("곧 시작해요")));
            if !w.others.rows.is_empty() {
                rows.push(FeedRow::WaitOthers(Box::new(w.others)));
            }
            let lines = waiting::folded_lines(w.mine.len());
            for msg in w.mine {
                // A search hit in a folded message opens it (spec 5).
                let open = self.act.wait_open.contains(&msg.req) || wait_hits.contains(&msg.req);
                rows.push(FeedRow::WaitMine { msg: Box::new(msg), lines, open });
            }
        }
        let wait_row =
            |req: u64| rows.iter().position(|r| matches!(r, FeedRow::WaitMine { msg, .. } if msg.req == req));
        let jump_row = jump_to.map(|i| i + lead).or_else(|| jump_wait.and_then(wait_row));
        let current_row = current_item.map(|i| i + lead).or_else(|| current_wait.and_then(wait_row));

        let keys: Vec<RowKey> = rows.iter().map(|r| self.row_key(r, p.live_turn, &query)).collect();
        // A resized bottom (status strip, draft, the waiting area) must not drop a reader who was
        // following (spec 8.5).
        let sig = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            p.status_strip.is_some().hash(&mut h);
            p.draft.as_ref().map(|d| d.0.text.len()).hash(&mut h);
            p.retry.is_some().hash(&mut h);
            p.queue_len.hash(&mut h);
            for key in keys.iter().filter(|k| k.id.is_waiting() || k.id == RowId::Draft) {
                (key.id.num(), key.sig).hash(&mut h);
            }
            // Not what the user opened: that is read from where it was opened.
            self.log_views.drawn_sig().hash(&mut h);
            h.finish()
        };
        if sig != self.act.last_view_sig {
            self.act.last_view_sig = sig;
            if near_bottom && hits == 0 && action == FollowAction::None {
                action = FollowAction::StickToBottom;
            }
        }
        self.log_views.group.set_rows(keys.iter().map(|k| k.id.num()));
        if let Some(folded) = self.log_views.take_folded() {
            self.act.list.shorten(folded.row, folded.by);
        }
        let keys = keys.into_iter().map(|k| k.with_figures(self.log_views.figures_sig(k.id.num()))).collect();
        self.act.list.sync(keys, same_log);
        match (jump_row, action) {
            (Some(row), _) => self.act.list.scroll_to_row(row),
            (None, FollowAction::StickToBottom) => self.act.list.scroll_to_bottom(),
            (None, FollowAction::Restore(a)) => self.act.list.restore(a),
            (None, FollowAction::None) => {}
        }
        if let Some(anchor) = self.act.older_anchor.take() {
            let anchor = history_ui::remap_anchor(anchor, &rows);
            self.act.list.restore(anchor);
        }
        self.act.rows = FeedRows {
            key: p.key.clone(),
            rows,
            live_turn: p.live_turn,
            running: p.running,
            current: current_row,
            focus_rid,
            focus_edit,
            query,
        };
        let new_count = self.log_follow.new_count;

        // Rows are built while the list lays itself out, so only the ones on screen cost anything.
        let log_view =
            list(self.act.list.state.clone(), cx.processor(|this, ix: usize, _, cx| this.render_feed_row(ix, cx)))
                .flex_1()
                .min_h_0()
                .w_full();

        // The "↓ N개 새 항목" button floats over the bottom of the log.
        let list_state = self.act.list.state.clone();
        let selection = selection_layer(&self.log_views.group, move |dy| list_state.scroll_by(dy), cx);
        let log_area = div().flex_1().min_h_0().relative().flex().flex_col().child(log_view).child(selection).when(
            new_count > 0,
            |d| {
                d.child(
                    div().absolute().bottom(px(10.)).left_0().right_0().flex().justify_center().child(
                        div()
                            .id("log-new-items")
                            // The log text behind would otherwise take the press as a selection and swallow
                            // the click.
                            .block_mouse_except_scroll()
                            .px_3()
                            .py_1()
                            .rounded_full()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(BG))
                            .text_size(px(FS_BODY_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0xec9578)))
                            .child(format!("↓ {new_count}개 새 항목"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.log_follow.jumped_to_bottom();
                                this.act.list.scroll_to_bottom();
                                cx.notify();
                            })),
                    ),
                )
            },
        );

        let failure_banner = if let Some((nid, at_ms)) = p.quota_retry {
            let eta = crate::quota::format_retry_eta(at_ms / 1000, crate::quota::now_secs());
            // `[Claude로 대신하기]` beside `[지금 재시도]`, and why it can't (quota-routing spec 5.3).
            let (standin_button, standin_lines) = self.quota_standin_offer(nid, cx);
            Some(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_1p5()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .bg(alpha(AMBER, 0x18))
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(AMBER))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(format!("⏳ 한도 복구 대기 · {eta} 자동 재개"))
                            .when_some(p.quota_note.take(), |d, note| {
                                d.child(div().text_size(px(FS_META)).text_color(rgb(FAINT)).child(note))
                            })
                            .children(standin_lines),
                    )
                    .children(standin_button)
                    .child(
                        div()
                            .id("quota-retry-now")
                            .flex_none()
                            .px_2()
                            .py(px(2.))
                            .rounded_sm()
                            .bg(alpha(AMBER, 0x2a))
                            .border_1()
                            .border_color(alpha(AMBER, 0x77))
                            .text_color(rgb(TEXT))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(AMBER, 0x44)))
                            .child("지금 재시도")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.runtime.retry_quota_now(nid);
                                cx.notify();
                            })),
                    ),
            )
        } else {
            p.failure_hint.map(|hint| {
                div()
                    .flex_none()
                    .px_4()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .bg(alpha(RED, 0x12))
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(RED))
                    .child(format!("⚠ {hint}"))
            })
        };
        let composer = self.render_composer(p.to.take(), p.queue_len, cx);
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(toolbar)
            .children(search_bar)
            .children(p.standin_band.take())
            .children(failure_banner)
            .child(log_area)
            .children(p.status_strip.take())
            .child(composer)
            .into_any_element()
    }

    /// A row's identity and what its height depends on, but for its drawings (`query`: the search,
    /// lowercase).
    fn row_key(&self, row: &FeedRow, live_turn: Option<u64>, query: &str) -> RowKey {
        let (id, sig) = match row {
            FeedRow::Older(row) => (RowId::Older, (row.text.len() as u64, u8::from(row.failed))),
            FeedRow::Empty { .. } => (RowId::Empty, (0, 0)),
            FeedRow::Card(f) => {
                let opened = Opened {
                    items: &self.expanded_log_items,
                    folded: &self.act.closing_folded,
                    groups: &self.expanded_tool_groups,
                    expand_all: self.expand_all_tools,
                    live_turn,
                    query,
                };
                let (last, mut flags) = card_sig(&f.item, &opened);
                // A graph edit's record line: its undo button's state is part of its look.
                flags |= self.graph_edit_sig(&f.item) << 2;
                (RowId::Card(item_first(&f.item).seq), (last, flags))
            }
            FeedRow::Draft(entry, _) => (RowId::Draft, (entry.text.len() as u64, 0)),
            FeedRow::Retry(rid, _) => (RowId::Retry(*rid), (0, 0)),
            FeedRow::WaitHead(text) => (RowId::WaitHead, (text_hash(text), 0)),
            FeedRow::WaitOthers(others) => {
                let (summary, errors) = others.summary();
                let rows = if self.act.wait_others_open { others.rows.len() as u8 + 1 } else { 0 };
                (RowId::WaitOthers, (text_hash(&(summary, errors)), rows))
            }
            // Its height: the text (an edit changes it), folded or open, how far, and `수정 중`.
            FeedRow::WaitMine { msg, lines, open } => {
                let flags = (*lines as u8).min(15) | u8::from(*open) << 4 | u8::from(self.rewriting(msg.req)) << 5;
                (RowId::WaitMine(msg.req), (text_hash(&msg.text), flags))
            }
        };
        RowKey { id, sig }
    }

    /// Draws row `ix` of the feed. Side padding and the gap below are part of the row, because the
    /// list itself only stacks rows.
    fn render_feed_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let this = &*self;
        let feed = &this.act.rows;
        let Some(row) = feed.rows.get(ix) else { return div().into_any_element() };
        this.log_views.group.enter_row(this.row_key(row, feed.live_turn, &feed.query).id.num());
        let el = match row {
            FeedRow::Older(row) => this.render_older_row(row, &feed.key, cx),
            FeedRow::Empty { title, hint } => div()
                .pt_10()
                .flex()
                .flex_col()
                .items_center()
                .gap_1p5()
                .child(
                    div().text_size(px(FS_BODY)).font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child(*title),
                )
                .child(div().text_size(px(FS_BODY_SM)).text_color(rgb(FAINT)).child(*hint))
                .into_any_element(),
            FeedRow::Card(f) => {
                let highlighted = feed.current == Some(ix)
                    || (feed.focus_rid.is_some() && item_req_id(&f.item) == feed.focus_rid)
                    || feed.focus_edit.is_some_and(|edit| super::graph_edit_ui::records_edit(&f.item, edit));
                this.render_feed_card(f, highlighted, feed.live_turn, cx)
            }
            FeedRow::Draft(entry, meta) => this.render_draft_card(entry, meta.as_ref(), cx),
            FeedRow::Retry(rid, status) => this.render_retry_row(*rid, *status, cx),
            FeedRow::WaitHead(text) => this.render_wait_head(text),
            FeedRow::WaitOthers(others) => this.render_wait_others(others, cx),
            FeedRow::WaitMine { msg, lines, open } => {
                let highlighted = feed.current == Some(ix) || feed.focus_rid == Some(msg.req);
                this.render_wait_mine(feed.key.1, msg, (*lines, *open), highlighted, cx)
            }
        };
        div().w_full().min_w_0().px_4().when(ix == 0, |d| d.pt_4()).pb_3().child(el).into_any_element()
    }

    /// A card with its sender line (team feed) and the search / jump highlight.
    fn render_feed_card(
        &self,
        f: &FeedItem,
        highlighted: bool,
        live_turn: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let el = self.render_activity_item(&f.item, f.meta.as_ref(), live_turn, cx);
        if f.sender.is_none() && !highlighted {
            return el;
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .when_some(f.sender.clone(), |d, (name, color)| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(FS_META))
                        .text_color(rgb(FAINT))
                        .child(dot(color, 6.))
                        .child(name),
                )
            })
            .child(
                div()
                    .w_full()
                    .rounded_xl()
                    .when(highlighted, |d| d.border_2().border_color(alpha(ACCENT, 0xcc)).bg(alpha(ACCENT, 0x10)))
                    .child(el),
            )
            .into_any_element()
    }

    /// The chat box. `to` is the "To:" line (groups only); `queue_len` hides the "queued" note
    /// while the status strip above already shows the queue.
    fn render_composer(&self, to: Option<(String, u32)>, queue_len: usize, cx: &mut Context<Self>) -> AnyElement {
        self.chat.update(cx, |chat, _| chat.reveal_caret_in(&self.act.chat_scroll));
        let chat_text = self.chat.read(cx).text().to_string();
        let feedback_row = self
            .selected
            .map(|sel| (self.active_graph_id.clone(), sel))
            .zip(self.act.send_feedback.as_ref())
            .filter(|(key, fb)| fb.visible(key, &chat_text) && (fb.error || fb.until.is_some() || queue_len == 0))
            .map(|(_, fb)| {
                let (icon, color) = match (fb.error, fb.until) {
                    (true, _) => ("⚠", RED),
                    (false, Some(_)) => ("✓", GREEN),
                    (false, None) => ("⏳", AMBER),
                };
                div()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .bg(alpha(color, 0x16))
                    .border_1()
                    .border_color(alpha(color, 0x55))
                    .text_size(px(FS_BODY_SM))
                    .line_height(relative(1.45))
                    .text_color(rgb(color))
                    .child(format!("{icon} {}", fb.message))
            });
        let to_row = to.map(|(label, color)| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(px(FS_BODY_SM))
                .child(div().flex_none().text_color(rgb(FAINT)).child("To:"))
                .child(dot(color, 7.))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .child(label),
                )
        });
        // Whether this answers the agent's questions or is a new request (4.6): drawn first, the
        // button reads what it shows.
        let answer_strip = self.render_answer_strip(cx);
        let steer = self.selected.map(|sel| self.steer_view(self.graph.recipient(sel).unwrap_or(sel), None));
        let empty = chat_text.trim().is_empty() && self.pending_images.is_empty() && self.pending_files.is_empty();
        let steer_button = steer.as_ref().and_then(|view| self.render_steer_button(view, empty, cx));
        div()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_3()
            .pt_2()
            .pb_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3p5()
                    .pt_2p5()
                    .pb_2()
                    .rounded_xl()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER_STRONG))
                    .children(to_row)
                    .children(self.render_rewrite_row(cx))
                    .children(answer_strip)
                    .children(steer.as_ref().and_then(|view| self.render_joins_line(view)))
                    .when(!self.pending_images.is_empty() || !self.pending_files.is_empty(), |d| {
                        d.child(self.render_pending_attachments(cx))
                    })
                    // A definite width all the way down lets the composer wrap (even URLs
                    // without spaces) instead of growing past the panel.
                    .child(
                        div()
                            .id("chat-scroll")
                            .w_full()
                            .min_w_0()
                            .max_h(px(140.))
                            .overflow_x_hidden()
                            .overflow_y_scroll()
                            .track_scroll(&self.act.chat_scroll)
                            .child(self.chat.clone()),
                    )
                    .children(feedback_row)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(FS_BODY_SM))
                            .text_color(rgb(FAINT))
                            .child(
                                ghost("attach-chat-file")
                                    .flex_none()
                                    .px_2()
                                    .text_size(px(FS_BODY_SM))
                                    .child("📎 첨부")
                                    .tooltip(tip("파일 첨부 (끌어다 놓아도 돼요)"))
                                    .on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| this.pick_chat_attachments(cx)),
                                    ),
                            )
                            .child(div().flex_1())
                            .children(steer_button)
                            .children(self.upload_progress.map(|(done, all)| {
                                div()
                                    .flex_none()
                                    .text_size(px(FS_BODY_SM))
                                    .text_color(rgb(MUTED))
                                    .child(format!("올리는 중 {done}/{all}"))
                            }))
                            .when(self.upload_progress.is_none(), |d| {
                                d.child(
                                    div()
                                        .id("send")
                                        .flex_none()
                                        .size(px(28.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(rgb(ACCENT))
                                        .text_color(rgb(BG))
                                        .font_weight(FontWeight::BOLD)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(0xec9578)))
                                        .child("↑")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.chat_key(ChatKey::Enter, cx);
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// The Ctrl+F row: input, "3/12" counter, previous / next, close.
    fn render_search_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        search_row(&self.act.search, "log", cx, log_box)
    }

    /// Opens the log search and focuses it; closes it when it is already open.
    pub(super) fn toggle_log_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.act.search.open {
            self.act.close_log_search();
        } else {
            self.act.open_log_search();
            window.focus(&self.act.search.input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Ctrl+F: the timeline's search when the timeline is showing, else the log's.
    pub(super) fn find_in_log(&mut self, _: &super::FindInLog, window: &mut Window, cx: &mut Context<Self>) {
        let timeline_showing = self.selected.is_none() && self.overview_tab == OverviewTab::Timeline;
        if timeline_showing {
            window.focus(&self.act.tl_search.input.focus_handle(cx), cx);
        } else if self.selected.is_some() && self.tab != Tab::Settings {
            self.act.open_log_search();
            window.focus(&self.act.search.input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Opens what a search hit points at: collapsed tool rows / delivered replies that contain
    /// the text are expanded so the match is visible.
    fn reveal_item(&mut self, item: &ActivityItem, query: &str) {
        let invert = self.expand_all_tools;
        let hit = |text: &str| !query.is_empty() && text.to_lowercase().contains(query);
        match item {
            ActivityItem::ReplyDelivered { entry, .. } => {
                if hit(&entry.text) {
                    set_expanded(&mut self.expanded_log_items, entry.seq, true, false);
                }
            }
            ActivityItem::Turn { group_id, steps: entries, .. } => {
                let hits: Vec<u64> = pair_steps(entries)
                    .iter()
                    .filter(|s| hit(&s.entry.text) || s.result.is_some_and(|r| hit(&r.text)))
                    .map(|s| s.entry.seq)
                    .collect();
                if !hits.is_empty() {
                    set_expanded(&mut self.expanded_tool_groups, *group_id, true, invert);
                    for seq in hits {
                        set_expanded(&mut self.expanded_log_items, seq, true, invert);
                    }
                }
            }
            // A closing text the search is in shows open while searching, and closes after.
            ActivityItem::Message(_) | ActivityItem::ReplyWithClosing { .. } => {}
        }
    }

    /// A clicked `req N` badge: shows that request in the timeline, highlighted. A message that
    /// joined another request is shown inside that one (steer spec 4).
    pub(super) fn jump_to_timeline_request(&mut self, rid: u64, cx: &mut Context<Self>) {
        let rid = JoinedMessages::of(self.runtime.lock().requests.values()).shown_in(rid).unwrap_or(rid);
        self.multi.clear();
        self.select(None, cx);
        self.overview_tab = OverviewTab::Timeline;
        self.timeline_filter = TimelineFilter::All;
        self.act.tl_agents.clear();
        if !self.act.tl_search.query.is_empty() {
            // `set_text` does not emit Changed, so the stored query is cleared by hand too.
            self.act.tl_search.input.update(cx, |t, cx| t.set_text("", cx));
            self.act.tl_search.query.clear();
            self.act.tl_search.current = 0;
        }
        self.expanded_requests.insert(rid);
        self.act.tl_focus = Some(rid);
        self.act.tl_jump.set(true);
        cx.notify();
    }

    /// From the timeline: opens `node`'s log scrolled to request `rid`, highlighted.
    pub(super) fn jump_to_log_request(&mut self, node: u64, rid: u64, cx: &mut Context<Self>) {
        self.select(Some(node), cx);
        self.tab = Tab::Activity;
        self.act.focus_req = Some((node, rid));
        self.act.focus_edit = None;
        self.act.focus_jump = true;
        self.act.kind = KindFilter::Any;
        cx.notify();
    }

    /// The composer's attachments as chips (attachments spec 5): pictures as they were, files
    /// with their kind letters, name and size. Rows wrap; two rows at most, then they scroll.
    fn render_pending_attachments(&self, cx: &mut Context<Self>) -> AnyElement {
        let sending = self.sending_chat;
        let remove = |id: (&'static str, usize), path: std::path::PathBuf, cx: &mut Context<Self>| {
            ghost(id)
                .flex_none()
                .px_1()
                .py_0p5()
                .child("×")
                .when(sending, |d| d.opacity(0.4).cursor_default())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if this.sending_chat {
                        return;
                    }
                    this.pending_images.retain(|p| p != &path);
                    this.pending_files.retain(|f| f.path != path);
                    if this.attach_failed.as_ref() == Some(&path) {
                        this.attach_failed = None;
                    }
                    cx.notify();
                }))
        };
        let frame = |id: (&'static str, usize), path: &std::path::Path| {
            let failed = self.attach_failed.as_deref() == Some(path);
            div()
                .id(id)
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .p_1p5()
                .rounded_lg()
                .bg(rgb(CODE_BG))
                .border_1()
                .border_color(rgb(if failed { RED } else { BORDER }))
                .tooltip(tip(path.display().to_string()))
        };
        let name_of =
            |path: &std::path::Path| path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let images: Vec<AnyElement> = self
            .pending_images
            .iter()
            .enumerate()
            .map(|(idx, path)| {
                frame(("pending-chat-image", idx), path)
                    .child(div().flex_none().size(px(50.)).flex().items_center().justify_center().child(
                        match super::image_view::message_image(format!("pending-chat-image-{idx}"), path, 48., cx) {
                            Some(picture) => picture.into_any_element(),
                            None => div().text_color(rgb(FAINT)).child("🖼").into_any_element(),
                        },
                    ))
                    .child(
                        div()
                            .w(px(112.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(FS_BODY_SM))
                            .text_color(rgb(MUTED))
                            .child(name_of(path)),
                    )
                    .child(remove(("remove-chat-image", idx), path.clone(), cx))
                    .into_any_element()
            })
            .collect();
        let files: Vec<AnyElement> = self
            .pending_files
            .iter()
            .enumerate()
            .map(|(idx, file)| {
                let name = name_of(&file.path);
                let secret = crate::attachments::looks_secret(&name);
                frame(("pending-chat-file", idx), &file.path)
                    .child(
                        div()
                            .flex_none()
                            .size(px(50.))
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(FS_META))
                            .text_color(rgb(MUTED))
                            .child(chip_kind(&file.path)),
                    )
                    .child(
                        div()
                            .w(px(112.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .when(secret, |d| {
                                        d.child(
                                            div()
                                                .id(("secret-chat-file", idx))
                                                .flex_none()
                                                .font_weight(FontWeight::BOLD)
                                                .text_size(px(FS_BODY_SM))
                                                .text_color(rgb(ACCENT))
                                                .child("!")
                                                .tooltip(tip(SECRET_TIP)),
                                        )
                                    })
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(FS_BODY_SM))
                                            .text_color(rgb(MUTED))
                                            .child(name),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(FS_META))
                                    .text_color(rgb(FAINT))
                                    .child(crate::attachments::format_size(file.size)),
                            ),
                    )
                    .child(remove(("remove-chat-file", idx), file.path.clone(), cx))
                    .into_any_element()
            })
            .collect();
        div()
            .id("pending-chat-attachments")
            .w_full()
            .min_w_0()
            .flex_none()
            .max_h(px(CHIP_ROWS_MAX_H))
            .overflow_y_scroll()
            .pb_1()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(images)
            .children(files)
            .into_any_element()
    }

    /// The thin row above the log: a group's member chips, a removable chip per active filter,
    /// and 🔍 / ⋯ on the right. Filters, "expand all" and the export live in the ⋯ menu.
    fn render_feed_toolbar(
        &self,
        member_chips: Option<AnyElement>,
        export_node: Option<u64>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let kind = self.act.kind;
        let chat_only = self.activity_filter == ActivityFilter::ChatOnly;
        let mut active: Vec<AnyElement> = Vec::new();
        if chat_only {
            active.push(
                chip("act-chat-on", "대화만 ×", true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.activity_filter = ActivityFilter::All;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if kind != KindFilter::Any {
            let label = if kind == KindFilter::Errors { "오류만 ×" } else { "에이전트 간 메시지만 ×" };
            active.push(
                chip("act-kind-on", label, true)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.act.toggle_kind(kind);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if self.expand_all_tools {
            active.push(
                chip("act-expand-on", "모두 펼침 ×", true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_expand_all(cx)))
                    .into_any_element(),
            );
        }

        let menu = self.act.menu_open.then(|| {
            let row = |id: &'static str, label: &'static str, on: bool| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)))
                    .child(div().w(px(12.)).text_color(rgb(ACCENT)).child(if on { "✓" } else { "" }))
                    .child(div().flex_1().child(label))
            };
            let panel = div()
                .id("act-menu")
                .occlude()
                .min_w(px(210.))
                .p_1()
                .flex()
                .flex_col()
                .gap_0p5()
                .rounded_lg()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .shadow_lg()
                .text_size(px(FS_BODY))
                .text_color(rgb(TEXT))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.act.menu_open = false;
                    this.popup_dismissed = Some(("act-menu".to_string(), std::time::Instant::now()));
                    cx.notify();
                }))
                .child(row("act-m-chat", "대화만 보기", chat_only).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.act.menu_open = false;
                        this.activity_filter = if this.activity_filter == ActivityFilter::ChatOnly {
                            ActivityFilter::All
                        } else {
                            ActivityFilter::ChatOnly
                        };
                        cx.notify();
                    },
                )))
                .child(row("act-m-errors", "오류만", kind == KindFilter::Errors).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.act.menu_open = false;
                        this.act.toggle_kind(KindFilter::Errors);
                        cx.notify();
                    },
                )))
                .child(row("act-m-peers", "에이전트 간 메시지만", kind == KindFilter::Peers).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.act.menu_open = false;
                        this.act.toggle_kind(KindFilter::Peers);
                        cx.notify();
                    },
                )))
                .child(row("act-m-expand", "작업 과정 모두 펼치기", self.expand_all_tools).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.act.menu_open = false;
                        this.toggle_expand_all(cx);
                    },
                )))
                .when_some(export_node, |d, node| {
                    d.child(div().my_1().h(px(1.)).bg(rgb(BORDER))).child(
                        row("act-m-export", "Markdown으로 내보내기…", false).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.act.menu_open = false;
                                this.export_log_markdown(node, cx);
                            },
                        )),
                    )
                });
            deferred(
                anchored().anchor(gpui::Anchor::TopRight).offset(point(px(0.), px(26.))).snap_to_window().child(panel),
            )
        });

        div()
            .flex_none()
            .px_4()
            .py_1()
            .flex()
            .items_center()
            .gap_1p5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .children(member_chips)
                    .children(active),
            )
            .child(
                ghost("act-search")
                    .flex_none()
                    .px_2()
                    .when(self.act.search.open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .child("🔍")
                    .tooltip(tip(format!("로그에서 찾기 · {}", pretty_key("secondary-f"))))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_log_search(window, cx))),
            )
            .child(
                div()
                    .flex_none()
                    .relative()
                    .child(
                        ghost("act-more")
                            .px_2()
                            .when(self.act.menu_open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .child("⋯")
                            .when(!self.act.menu_open, |d| d.tooltip(tip("필터 · 펼치기 · 내보내기")))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                let just_closed = this.popup_dismissed.as_ref().is_some_and(|(k, at)| {
                                    k == "act-menu" && at.elapsed() < std::time::Duration::from_millis(250)
                                });
                                if !just_closed {
                                    this.act.menu_open = !this.act.menu_open;
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().absolute().top_0().right_0().children(menu)),
            )
    }

    /// "작업 과정 모두 펼치기": flips every folded turn and step (per-item toggles start over).
    fn toggle_expand_all(&mut self, cx: &mut Context<Self>) {
        self.expand_all_tools = !self.expand_all_tools;
        self.expanded_log_items.clear();
        self.expanded_tool_groups.clear();
        cx.notify();
    }

    fn render_activity_item(
        &self,
        item: &ActivityItem,
        node_meta: Option<&(String, u32)>,
        live_turn: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match item {
            ActivityItem::ReplyDelivered { entry, target, req_id } => {
                self.render_reply_delivered_badge(entry, target.as_deref(), *req_id, cx)
            }
            ActivityItem::Turn { group_id, steps, end_note } => {
                self.render_turn(*group_id, steps, end_note.as_deref(), live_turn == Some(*group_id), cx)
            }
            ActivityItem::Message(entry) => self.render_message_card(entry, None, node_meta, cx),
            ActivityItem::ReplyWithClosing { entry, closing } => {
                self.render_message_card(entry, Some(closing), node_meta, cx)
            }
        }
    }

    fn render_reply_delivered_badge(
        &self,
        entry: &LogEntry,
        target: Option<&str>,
        req_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let seq = entry.seq;
        let expanded = self.expanded_log_items.contains(&seq);
        let mut label = "✓ 답장 전송됨".to_string();
        if let Some(t) = target.filter(|t| !t.is_empty()) {
            label.push_str(&format!(" · {t}"));
        }

        let copy_key = format!("log-{seq}");
        let is_copied = self.copied_key.as_deref() == Some(copy_key.as_str());
        let body = reply_body(entry).to_string();
        let copy_payload = body.clone();
        let key_clone = copy_key.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .id(("reply-badge", seq))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .rounded_lg()
                    .bg(alpha(GREEN, 0x14))
                    .border_1()
                    .border_color(alpha(GREEN, 0x44))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(GREEN, 0x20)).border_color(alpha(GREEN, 0x66)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_log_items.remove(&seq) {
                            this.expanded_log_items.insert(seq);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(FS_BODY_SM))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(GREEN))
                            .child(label),
                    )
                    .when_some(req_id, |d, rid| d.child(req_badge(("req-jump", seq), rid, cx)))
                    .child(div().flex_1())
                    .child(div().text_size(px(FS_META)).text_color(rgb(FAINT)).child(entry.time.clone()))
                    .child(div().text_size(px(FS_META)).text_color(rgb(FAINT)).child(if expanded {
                        "▾"
                    } else {
                        "▸"
                    })),
            )
            .when(expanded, |d| {
                let md =
                    render_markdown(&copy_key, &body, Place::Finished, self.copied_key.as_deref(), &self.log_views, cx);
                d.child(
                    div()
                        .ml_2()
                        .px_3p5()
                        .py_2p5()
                        .rounded_lg()
                        .bg(rgb(SURFACE))
                        .border_1()
                        .border_color(alpha(GREEN, 0x44))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child("전송된 답장 전문"))
                                .child(copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.copy_text(key_clone.clone(), copy_payload.clone(), cx);
                                    }),
                                )),
                        )
                        .child(md),
                )
            })
            .into_any_element()
    }

    /// A folded turn: one faint line "명령 3개 실행, README.md 편집 · 1분 12초 ▸" (a red "실패 N" when
    /// a tool failed). Expanded, it lists the steps with the narration between them dimmed; while
    /// the turn runs and it is folded, the latest three steps stay visible under the line.
    fn render_turn(
        &self,
        group_id: u64,
        steps: &[LogEntry],
        end_note: Option<&str>,
        live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let toggled = self.expanded_tool_groups.contains(&group_id);
        let expanded = self.expand_all_tools != toggled;
        let summary = summarize_turn(steps);
        let mut shown = if expanded || live { pair_steps(steps) } else { Vec::new() };
        if !expanded {
            shown.drain(..shown.len().saturating_sub(3));
        }
        let mut meta = Vec::new();
        if let Some(ms) = summary.span_ms {
            meta.push(fmt_span(ms));
        }
        if expanded && let Some(note) = end_note.filter(|n| !n.is_empty()) {
            meta.push(note.to_string());
        }
        let rows: Vec<AnyElement> = shown
            .iter()
            .map(|step| {
                let e = step.entry;
                if e.kind == LogKind::Assistant {
                    let key = format!("msg-{}", e.seq);
                    div()
                        .w_full()
                        .min_w_0()
                        .px_2p5()
                        .opacity(0.62)
                        .child(render_markdown(
                            &key,
                            &e.text,
                            Place::Nowhere,
                            self.copied_key.as_deref(),
                            &self.log_views,
                            cx,
                        ))
                        .into_any_element()
                } else {
                    self.render_work_row(*step, cx)
                }
            })
            .collect();
        let has_rows = !rows.is_empty();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .id(("turn", group_id))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .py_0p5()
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(FAINT))
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(MUTED)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_tool_groups.remove(&group_id) {
                            this.expanded_tool_groups.insert(group_id);
                        }
                        cx.notify();
                    }))
                    .child(div().min_w_0().overflow_hidden().whitespace_nowrap().child(summary.text))
                    .when(summary.failed > 0, |d| {
                        d.child(div().flex_none().text_color(rgb(RED)).child(format!("실패 {}", summary.failed)))
                    })
                    .when(!meta.is_empty(), |d| d.child(div().flex_none().child(format!("· {}", meta.join(" · ")))))
                    .child(div().flex_none().child(if expanded { "▾" } else { "▸" })),
            )
            .when(has_rows, |d| {
                d.child(
                    div()
                        .ml_1()
                        .pl_2p5()
                        .border_l_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows),
                )
            })
            .into_any_element()
    }

    /// A step of a turn in one line. A tool call carries its result: the line turns red-marked when
    /// it failed, and opens to the command with its output in a box that scrolls when it is long.
    fn render_work_row(&self, step: Step<'_>, cx: &mut Context<Self>) -> AnyElement {
        let Step { entry, result } = step;
        let seq = entry.seq;
        let expanded = self.expand_all_tools != self.expanded_log_items.contains(&seq);

        let (icon, color, label) = match entry.kind {
            LogKind::Thinking => ("💭", AMBER, Some("생각")),
            LogKind::Tool => ("⚙", BLUE, None),
            LogKind::ToolResult => ("↳", MUTED, Some("결과")),
            _ => ("•", FAINT, Some("로그")),
        };
        // What was asked (tool calls only) and what came back.
        let output = match entry.kind {
            LogKind::Tool => result,
            _ => Some(entry),
        };
        let output_text = output.map(|e| e.text.strip_prefix(TOOL_FAILED).unwrap_or(&e.text));
        let failed = output.is_some_and(|e| e.kind == LogKind::ToolResult && e.text.starts_with(TOOL_FAILED));
        let (line, is_mono) = match entry.kind {
            LogKind::ToolResult => (output_text.unwrap_or_default().to_string(), true),
            LogKind::Tool => step_title(entry),
            _ => (entry.text.clone(), entry.kind != LogKind::Thinking),
        };

        let going = self.act.rows.running.filter(|_| result.is_none()).and_then(|t| t.elapsed(entry));

        let row = div()
            .id(("work-row", seq))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2p5()
            .py_1()
            .rounded_md()
            .when(expanded, |d| d.bg(rgb(SURFACE)))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(RAISED)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if !this.expanded_log_items.remove(&seq) {
                    this.expanded_log_items.insert(seq);
                }
                cx.notify();
            }))
            .child(div().flex_none().text_size(px(FS_BODY_SM)).text_color(rgb(color)).child(icon))
            .when_some(label, |d, label| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(FS_META))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(color))
                        .child(label),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .one_line()
                    .when(is_mono, |d| d.font_family(MONO))
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(MUTED))
                    .child(preview(&line, 160)),
            )
            .when(failed, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(FS_META))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(RED))
                        .child("실패"),
                )
            })
            .when_some(going, |d, ms| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(FS_META))
                        .text_color(rgb(ACCENT))
                        .child(format!("실행 중 · {}", fmt_span(ms))),
                )
            })
            .child(div().flex_none().text_size(px(FS_META)).text_color(rgb(FAINT)).child(entry.time.clone()))
            .child(div().flex_none().text_size(px(FS_META)).text_color(rgb(FAINT)).child(if expanded {
                "▾"
            } else {
                "▸"
            }));

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(row)
            .when(expanded, |d| d.child(self.render_step_detail(entry, output_text, failed, going.is_some(), cx)))
            .into_any_element()
    }

    /// The opened part of a work row: the whole command (tool calls), then the output or thought.
    fn render_step_detail(
        &self,
        entry: &LogEntry,
        output: Option<&str>,
        failed: bool,
        going: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let seq = entry.seq;
        let key = format!("work-{seq}");
        let is_tool = entry.kind == LogKind::Tool;
        let is_copied = self.copied_key.as_deref() == Some(key.as_str());
        let copy_text = match output {
            Some(out) if is_tool => format!("{}\n\n{out}", entry.text),
            Some(out) => out.to_string(),
            None => entry.text.clone(),
        };
        let copy_key = key.clone();
        let copy = copy_button(SharedString::from(format!("cp-{key}")), is_copied).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.copy_text(copy_key.clone(), copy_text.clone(), cx);
            },
        ));

        // Made before the output: that is the order a selection runs through them.
        let command = is_tool.then(|| self.log_views.plain(&key, &entry.text, cx));
        let body = match output {
            Some(out) if entry.kind == LogKind::Thinking => div()
                .italic()
                .child(render_markdown(&key, out, Place::Nowhere, self.copied_key.as_deref(), &self.log_views, cx))
                .into_any_element(),
            Some(out) if !out.trim().is_empty() => {
                div().font_family(MONO).child(self.log_views.plain(&format!("{key}-out"), out, cx)).into_any_element()
            }
            Some(_) => div().text_color(rgb(FAINT)).child("출력 없음").into_any_element(),
            None => {
                let note = if going {
                    "실행 중이에요. 결과는 끝나면 나와요"
                } else {
                    "결과를 받지 못했어요"
                };
                div().text_color(rgb(FAINT)).child(note).into_any_element()
            }
        };

        div()
            .ml_3()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(CODE_BG))
            .border_1()
            .border_color(if failed { alpha(RED, 0x48) } else { rgb(BORDER) })
            .flex()
            .flex_col()
            .gap_1p5()
            .text_size(px(FS_BODY_SM))
            .line_height(relative(1.55))
            .text_color(rgb(MUTED))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(div().flex_1().min_w_0().font_family(MONO).text_color(rgb(TEXT)).children(command))
                    .child(copy),
            )
            .child(self.step_scroll_box(seq, body, cx))
            .into_any_element()
    }

    /// A box that is as tall as `body` up to `STEP_BOX_H`, then scrolls, with a thumb showing where.
    /// It keeps the wheel to itself until it reaches an end; what is left over moves the log.
    pub(super) fn step_scroll_box(&self, seq: u64, body: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let handle = self.act.step_scrolls.borrow_mut().entry(seq).or_default().clone();
        // As of the last frame.
        let max = f32::from(handle.max_offset().y);
        let view = f32::from(handle.bounds().size.height);
        let scrolled = -f32::from(handle.offset().y);
        let thumb = (max > 0. && view > 0.).then(|| {
            let h = (view * view / (view + max)).max(18.);
            let y = (scrolled / max).clamp(0., 1.) * (view - h);
            div().absolute().top(px(y)).right(px(-6.)).w(px(3.)).h(px(h)).rounded_full().bg(rgb(BORDER_STRONG))
        });
        let wheel = handle.clone();
        div()
            .relative()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .id(("step-box", seq))
                    .w_full()
                    .min_w_0()
                    .max_h(px(STEP_BOX_H))
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .when(max > 0., |d| d.occlude())
                    .on_scroll(cx.listener(move |this, _: &ScrollEvent, _, cx| {
                        let max = wheel.max_offset().y;
                        let off = wheel.offset();
                        if max <= px(0.) {
                            return;
                        }
                        // Runs after the box itself took the whole wheel step, so `off` can be past an end.
                        let inside = off.y.clamp(-max, px(0.));
                        if inside != off.y {
                            wheel.set_offset(point(off.x, inside));
                            this.act.list.state.scroll_by(inside - off.y);
                        }
                        cx.notify();
                    }))
                    .child(body),
            )
            .children(thumb)
            .into_any_element()
    }

    /// `closing`: the text the turn ended with after this answer (5.2), drawn closed under it.
    fn render_message_card(
        &self,
        entry: &LogEntry,
        closing: Option<&[LogEntry]>,
        node_meta: Option<&(String, u32)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let seq = entry.seq;
        let copy_key = format!("msg-{seq}");
        let is_copied = self.copied_key.as_deref() == Some(copy_key.as_str());
        let raw_text = entry.text.clone();
        let key_for_copy = copy_key.clone();
        // Copy shows while the card is hovered (and stays while it reports "copied").
        let copy = |payload: String, cx: &mut Context<Self>| {
            copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied)
                .when(!is_copied, |d| d.opacity(0.).group_hover(MSG_GROUP, |s| s.opacity(1.)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.copy_text(key_for_copy.clone(), payload.clone(), cx);
                }))
        };
        let time = |t: String| div().flex_none().text_size(px(FS_META)).text_color(rgb(FAINT)).child(t);
        // A question to the user: found by its number and drawn as its card (ask-user spec 4.6, 4.7).
        let asked = (entry.kind == LogKind::SendOut)
            .then(|| routed_message(entry).filter(|r| r.peer == crate::runtime::USER_NAME)?.req_id)
            .flatten()
            .and_then(|rid| {
                let s = self.runtime.lock();
                let q = s.requests.get(&rid).filter(|q| q.is_user_question())?;
                Some((rid, q.ask.clone()?, q.open))
            });
        if let Some((rid, ask, open)) = asked {
            return self.render_chat_question(rid, &ask, open, entry.time.clone(), cx);
        }

        match entry.kind {
            LogKind::UserIn => div()
                .w_full()
                .flex()
                .flex_col()
                .items_end()
                .child(
                    div()
                        .group(MSG_GROUP)
                        .on_mouse_down(
                            MouseButton::Right,
                            Self::open_message_menu(MessageTarget::Entry(Box::new(entry.clone())), cx),
                        )
                        .max_w(relative(0.88))
                        .min_w(px(140.))
                        .px_3p5()
                        .py_2p5()
                        .rounded_xl()
                        .bg(rgb(USER_BUBBLE_BG))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(joined_head(entry).map(time))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(time(sent_and_started(entry)))
                                .child(div().flex_1())
                                .child(copy(raw_text, cx)),
                        )
                        .child(div().text_size(px(FS_BODY)).line_height(relative(1.55)).text_color(rgb(TEXT)).child(
                            render_markdown(
                                &copy_key,
                                &entry.text,
                                Place::Finished,
                                self.copied_key.as_deref(),
                                &self.log_views,
                                cx,
                            ),
                        )),
                )
                .into_any_element(),

            // The answer: no frame, full-contrast text; the name line is quiet metadata.
            LogKind::Assistant => {
                let (agent_name, agent_color) =
                    node_meta.map(|(n, c)| (n.clone(), *c)).unwrap_or_else(|| ("에이전트".to_string(), ACCENT));
                let md = render_markdown(
                    &copy_key,
                    &entry.text,
                    Place::Finished,
                    self.copied_key.as_deref(),
                    &self.log_views,
                    cx,
                );
                div()
                    .group(MSG_GROUP)
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(dot(agent_color, 6.))
                            .child(
                                div()
                                    .text_size(px(FS_META))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(MUTED))
                                    .child(agent_name),
                            )
                            .child(time(entry.time.clone()))
                            .child(div().flex_1())
                            .child(copy(raw_text, cx)),
                    )
                    .child(md)
                    .into_any_element()
            }

            // Requests and replies: a colored rule on the left instead of a tinted box; errors
            // keep the tinted box so they never blend in.
            LogKind::RequestIn | LogKind::ReplyIn | LogKind::SendOut | LogKind::ReplyOut | LogKind::Error => {
                let (label, icon, color) = match entry.kind {
                    LogKind::RequestIn => ("요청 받음", "←", PURPLE),
                    LogKind::ReplyIn => ("답장 받음", "←", GREEN),
                    LogKind::SendOut => ("요청 보냄", "→", PURPLE),
                    LogKind::ReplyOut => ("답장 보냄", "→", GREEN),
                    _ => ("오류", "!", RED),
                };
                let is_error = entry.kind == LogKind::Error;
                let short = if is_error { error_preview(&entry.text) } else { None };
                let expanded = self.expanded_log_items.contains(&seq);

                let routed = routed_message(entry);
                let peer_name = routed.as_ref().map(|r| r.peer.to_string());
                let req_id = routed.as_ref().and_then(|r| r.req_id);
                let body_str = routed.as_ref().map(|r| r.body).unwrap_or(&entry.text);
                let body_el = if body_is_plain(entry.kind, routed.as_ref().map(|r| r.peer)) && !is_error {
                    // A question to the user whose request is gone: still the agent's words,
                    // plain (ask-user spec 5.2), never markdown with links.
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(FS_BODY))
                        .line_height(relative(1.55))
                        .text_color(rgb(TEXT))
                        .child(self.log_views.plain(&copy_key, &crate::inbox::plain_text(body_str), cx))
                        .into_any_element()
                } else if is_error {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(FS_BODY))
                        .line_height(relative(1.55))
                        .text_color(rgb(TEXT))
                        .child(self.log_views.plain(
                            &copy_key,
                            short.as_deref().filter(|_| !expanded).unwrap_or(body_str),
                            cx,
                        ))
                        .into_any_element()
                } else {
                    render_markdown(
                        &copy_key,
                        body_str,
                        Place::Finished,
                        self.copied_key.as_deref(),
                        &self.log_views,
                        cx,
                    )
                };
                let copy_payload = body_str.to_string();

                div()
                    .group(MSG_GROUP)
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .when(is_error, |d| {
                        d.px_3p5()
                            .py_2p5()
                            .rounded_xl()
                            .bg(alpha(color, 0x12))
                            .border_1()
                            .border_color(alpha(color, 0x48))
                    })
                    .when(!is_error, |d| d.pl_3().border_l_2().border_color(alpha(color, 0x88)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(px(FS_META))
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(color))
                                    .child(format!("{icon} {label}")),
                            )
                            .when_some(peer_name, |d, name| {
                                d.child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(MUTED))
                                        .child(name),
                                )
                            })
                            .when_some(req_id, |d, rid| d.child(req_badge(("req-jump", seq), rid, cx)))
                            .child(time(entry.time.clone()))
                            .child(div().flex_1())
                            .child(copy(copy_payload, cx)),
                    )
                    .child(body_el)
                    .when_some(closing, |d, texts| d.child(self.render_closing(seq, texts, cx)))
                    .when(short.is_some(), |d| {
                        d.child(
                            div()
                                .id(("error-more", seq))
                                .cursor_pointer()
                                .text_size(px(FS_META))
                                .text_color(rgb(MUTED))
                                .hover(|s| s.text_color(rgb(TEXT)))
                                .child(if expanded { "접기 ▴" } else { "전체 보기 ▾" })
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    if !this.expanded_log_items.remove(&seq) {
                                        this.expanded_log_items.insert(seq);
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .into_any_element()
            }

            // An agent's graph edit (graph-edit spec 6.2): it opens, and the caller's line undoes.
            LogKind::System if super::graph_edit_ui::ge_line(entry).is_some() => self.render_graph_edit_line(entry, cx),
            LogKind::System => {
                let full = format!("{} · {}", entry.text, entry.time);
                let is_long = entry.text.contains('\n') || entry.text.chars().count() > 72;
                let pill = div()
                    .max_w_full()
                    .min_w_0()
                    .px_3()
                    .py_1()
                    .when(is_long, |d| d.w_full().rounded_lg().py_1p5())
                    .when(!is_long, |d| d.rounded_full())
                    .bg(alpha(SURFACE, 0xcc))
                    .border_1()
                    .border_color(alpha(BORDER, 0x88))
                    .text_size(px(FS_BODY_SM))
                    .line_height(relative(1.45))
                    .text_color(rgb(FAINT))
                    .child(self.log_views.plain(&copy_key, &full, cx));
                div().w_full().min_w_0().py_0p5().flex().justify_center().child(pill).into_any_element()
            }

            LogKind::Thinking | LogKind::Tool | LogKind::ToolResult => {
                self.render_work_row(Step { entry, result: None }, cx)
            }
        }
    }

    /// The faint `마무리 글 보기 ▸` line under sent answer `reply` (5.2), and the text when open:
    /// muted, body size, Markdown as messages. The line is a button that takes the focus; Enter
    /// and Space open and close it as a click does. gpui itself turns Enter or Space pressed and
    /// released on the focused button into one keyboard click (`ClickEvent::Keyboard`), so
    /// `on_click` is the only listener: a key-down listener of our own toggled it a second time.
    fn render_closing(&self, reply: u64, texts: &[LogEntry], cx: &mut Context<Self>) -> AnyElement {
        let open = closing_open(&self.expanded_log_items, &self.act.closing_folded, reply, texts, &self.act.rows.query);
        let focus = self
            .act
            .closing_focus
            .borrow_mut()
            .entry(reply)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let button = div()
            .id(("closing-toggle", reply))
            .track_focus(&focus)
            .flex_none()
            .px_1()
            .rounded_md()
            .border_1()
            .border_color(gpui::transparent_black())
            .focus(|s| s.border_color(alpha(ACCENT, 0x99)))
            .whitespace_nowrap()
            .text_size(px(FS_META))
            .text_color(rgb(FAINT))
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(MUTED)))
            .child(if open { "마무리 글 접기 ▾" } else { "마무리 글 보기 ▸" })
            .on_click({
                let texts = texts.to_vec();
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let query = this.act.rows.query.clone();
                    toggle_closing(&mut this.expanded_log_items, &mut this.act.closing_folded, reply, &texts, &query);
                    cx.notify();
                })
            });
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .gap_1p5()
            .child(button)
            .when(open, |d| {
                d.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .text_size(px(FS_BODY))
                        .text_color(rgb(MUTED))
                        .children(texts.iter().map(|e| {
                            let key = format!("msg-{}", e.seq);
                            render_markdown_muted(&key, &e.text, self.copied_key.as_deref(), &self.log_views, cx)
                        })),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{FoldMark, Party};

    fn mk(seq: u64, kind: LogKind, text: &str) -> LogEntry {
        LogEntry { time: "12:00:00".into(), ms: 0, kind, text: text.into(), seq, ..Default::default() }
    }

    /// Review 474: an in-flight in-place rewrite keeps the newer draft's attachments.
    #[test]
    fn changed_in_place_rewrites_keep_their_sent_chips_until_the_next_send() {
        for in_place in [false, true] {
            for changed in [false, true] {
                assert_eq!(
                    remove_sent_attachments(in_place, if changed { "new" } else { "sent" }, "sent"),
                    !(in_place && changed)
                );
            }
        }
        let image = std::path::PathBuf::from("/tmp/p.png");
        let file = PendingFile { path: "/tmp/a.txt".into(), size: 1 };
        let later = PendingFile { path: "/tmp/b.txt".into(), size: 2 };
        let prior = ChatDraft { text: "prior draft".into(), ..Default::default() };
        for in_place in [false, true] {
            let mut draft = ChatDraft {
                text: "new edit".into(),
                images: vec![image.clone()],
                files: vec![file.clone(), later.clone()],
                rewrite: Some(Box::new(Rewrite { request: Some(1), in_place, prior: prior.clone() })),
            };
            assert!(!draft.sent("first edit", std::slice::from_ref(&image), std::slice::from_ref(&file)));
            assert_eq!(draft.text, "new edit");
            assert_eq!(draft.images.contains(&image), in_place);
            assert_eq!(draft.files.contains(&file), in_place);
            assert!(draft.files.contains(&later));
            assert!(draft.rewrite.is_some());
            assert!(!draft.sent("new edit", std::slice::from_ref(&image), std::slice::from_ref(&file)));
            assert_eq!(draft.text, "prior draft");
            assert!(draft.images.is_empty());
            assert_eq!(draft.files, vec![later.clone()]);
            assert!(draft.rewrite.is_none());
        }
    }

    /// Review 460, 9: a message sent while another agent was opened leaves no draft behind;
    /// what was added after sending stays.
    #[test]
    fn a_sent_message_leaves_its_draft() {
        let pic = std::path::PathBuf::from("/tmp/p.png");
        let doc = PendingFile { path: "/tmp/a.pdf".into(), size: 3 };
        let later = PendingFile { path: "/tmp/b.txt".into(), size: 1 };
        let mut d =
            ChatDraft { text: "봐 줘".into(), images: vec![pic.clone()], files: vec![doc.clone()], rewrite: None };
        assert!(d.sent("봐 줘", std::slice::from_ref(&pic), std::slice::from_ref(&doc)));
        let mut d = ChatDraft {
            text: "봐 줘".into(),
            images: vec![pic.clone()],
            files: vec![doc.clone(), later.clone()],
            rewrite: None,
        };
        assert!(!d.sent("봐 줘", std::slice::from_ref(&pic), std::slice::from_ref(&doc)));
        assert_eq!((d.text.as_str(), d.images.len(), d.files.as_slice()), ("", 0, std::slice::from_ref(&later)));
        // Review 465, A4: the text changed since; it stays, the chips that went do not.
        let mut d = ChatDraft {
            text: "다른 글".into(),
            images: vec![pic.clone()],
            files: vec![later.clone()],
            ..Default::default()
        };
        assert!(!d.sent("봐 줘", std::slice::from_ref(&pic), &[]));
        assert_eq!((d.text.as_str(), d.images.len(), d.files.len()), ("다른 글", 0, 1));
        // Review 465, A3: a rewrite gives back the message it put aside, with the chip added
        // while it was being sent.
        let prior = ChatDraft { text: "쓰던 글".into(), files: vec![doc.clone()], ..Default::default() };
        let rewrite = Box::new(Rewrite { request: None, in_place: true, prior });
        let mut d = ChatDraft {
            text: "고친 글".into(),
            files: vec![later.clone()],
            rewrite: Some(rewrite),
            ..Default::default()
        };
        assert!(!d.sent("고친 글", &[], &[]));
        assert_eq!(d.text, "쓰던 글");
        assert_eq!(d.files, vec![doc, later]);
        assert!(d.rewrite.is_none());
    }

    #[test]
    fn older_entries_receive_the_same_filters_and_search_as_memory() {
        let old = vec![mk(1, LogKind::Error, "ancient failure"), mk(2, LogKind::UserIn, "older question")];
        let memory = vec![mk(10, LogKind::Assistant, "recent answer")];
        let joined = history::join_older(&old, &memory);
        let (items, _) = prepare_activity_items(&joined, ActivityFilter::All, None);
        assert!(items.iter().any(|item| item_contains(item, "ancient")));
        assert_eq!(items.iter().filter(|item| passes_kind(item, KindFilter::Errors)).count(), 1);
        let (chat, _) = prepare_activity_items(&joined, ActivityFilter::ChatOnly, None);
        assert!(chat.iter().any(|item| item_contains(item, "older question")));
        assert!(chat.iter().any(|item| item_contains(item, "recent answer")));
    }

    #[test]
    fn long_errors_are_cut_to_the_first_and_last_lines() {
        assert_eq!(error_preview("프로세스 종료 코드 1\nboom"), None);
        let long: String = (1..=40).map(|i| format!("line {i}\n")).collect();
        assert_eq!(error_preview(&long).unwrap(), "line 1\n⋯ 36줄 생략\nline 38\nline 39\nline 40");
        // One huge line (a printed PATH) is cut too, on a character boundary.
        let wide = format!("Exit code 127\n{}", "가".repeat(5000));
        let cut = error_preview(&wide).unwrap();
        assert!(cut.starts_with("Exit code 127\n가") && cut.ends_with('…') && cut.chars().count() < 200);
        assert!(error_preview(&"x".repeat(5000)).unwrap().chars().count() < 200);
    }

    /// The same line with and without the fields the runtime fills in draws the same card.
    #[test]
    fn structured_fields_and_the_text_parser_agree() {
        let with = |kind, text: &str, req_id: Option<u64>, peer: &str| LogEntry {
            req_id,
            peer: Some(peer.into()),
            ..mk(1, kind, text)
        };
        for e in [
            with(LogKind::ReplyOut, "→ user (req 4): 안녕: 하세요", Some(4), "user"),
            with(LogKind::RequestIn, "← lead (req 12): 작업 요청", Some(12), "lead"),
            with(LogKind::ReplyIn, "← reviewer 답장 (req 7): 검토 끝", Some(7), "reviewer"),
            with(LogKind::SendOut, "→ bob (req 9): 여러\n줄", Some(9), "bob"),
            with(LogKind::SendOut, "→ 그룹 team [m1, m2]: 시작하세요", None, "그룹 team [m1, m2]"),
            with(LogKind::SendOut, "→ bob (알림): 참고하세요", None, "bob"),
        ] {
            let old = mk(1, e.kind, &e.text);
            assert_eq!(routed_message(&e), routed_message(&old), "{}", e.text);
            assert_eq!(routed_message(&old), parse_routed_message(old.kind, &old.text));
            assert_eq!(item_req_id(&ActivityItem::Message(e)), item_req_id(&ActivityItem::Message(old)));
        }
        let none = LogEntry { peer: Some("lead".into()), ..mk(1, LogKind::System, "알림 · lead: x") };
        assert_eq!(routed_message(&none), None);
    }

    /// Review item 11: a question to the user whose request is gone is drawn plain, not as
    /// markdown; what agents send each other stays markdown.
    #[test]
    fn a_question_line_without_its_request_is_plain() {
        let user = crate::runtime::USER_NAME;
        let line = LogEntry {
            req_id: Some(31),
            peer: Some(user.into()),
            ..mk(1, LogKind::SendOut, &format!("→ {user} (req 31): [눌러](http://x) **굵게**"))
        };
        let routed = routed_message(&line).unwrap();
        assert_eq!(routed.peer, user);
        assert!(body_is_plain(line.kind, Some(routed.peer)));
        assert!(!body_is_plain(LogKind::SendOut, Some("bob")));
        assert!(!body_is_plain(LogKind::ReplyOut, Some(user)), "an answer to the user's request");
        assert!(body_is_plain(LogKind::Error, None));
    }

    #[test]
    fn structured_fields_win_where_the_text_is_ambiguous() {
        let odd = LogEntry {
            req_id: Some(5),
            peer: Some("QA: web (req 1)".into()),
            ..mk(1, LogKind::SendOut, "→ QA: web (req 1) (req 5): 확인해 주세요")
        };
        let r = routed_message(&odd).unwrap();
        assert_eq!((r.peer, r.req_id, r.body), ("QA: web (req 1)", Some(5), "확인해 주세요"));

        // An error's text was never parsed, so only the field links it to its request.
        let failed = LogEntry { req_id: Some(8), ..mk(2, LogKind::Error, "→ user (req 8): [system_error] 중지") };
        assert_eq!(item_req_id(&ActivityItem::Message(failed)), Some(8));

        let usage = Some(crate::runtime::Usage::default());
        assert!(is_turn_summary_system(&LogEntry { usage, ..mk(3, LogKind::System, "turn ended") }));
        assert!(is_turn_summary_system(&mk(3, LogKind::System, "턴 종료 · 비용 $0.01")));
        // With the model that ran (`docs/model-version-spec.md` V10), also from a log without `usage`.
        for text in ["턴 종료 · Opus 5.6 · 비용 $0.0123", "턴 종료 · Opus 5.6 · 비용을 확인하지 못했어요"]
        {
            assert!(is_turn_summary_system(&mk(3, LogKind::System, text)), "{text}");
        }
        assert!(!is_turn_summary_system(&mk(3, LogKind::System, "알림 · lead: 턴 종료 · 아님")));

        let unnamed = LogEntry { tool_name: Some("list_peers".into()), ..mk(4, LogKind::Tool, "") };
        assert_eq!(last_tool_line(&[unnamed]).as_deref(), Some("list_peers"));
    }

    #[test]
    fn parses_all_routed_message_formats() {
        let r1 = parse_routed_message(LogKind::ReplyOut, "→ user (req 4): 안녕하세요").unwrap();
        assert_eq!(r1.peer, "user");
        assert_eq!(r1.req_id, Some(4));
        assert_eq!(r1.body, "안녕하세요");

        let r2 = parse_routed_message(LogKind::RequestIn, "← lead (req 12): 작업 요청").unwrap();
        assert_eq!(r2.peer, "lead");
        assert_eq!(r2.req_id, Some(12));
        assert_eq!(r2.body, "작업 요청");

        let r3 = parse_routed_message(LogKind::ReplyIn, "← reviewer 답장 (req 7): 검토 끝").unwrap();
        assert_eq!(r3.peer, "reviewer");
        assert_eq!(r3.req_id, Some(7));
        assert_eq!(r3.body, "검토 끝");

        let r4 = parse_routed_message(LogKind::SendOut, "→ 그룹 team [m1, m2]: 시작하세요").unwrap();
        assert_eq!(r4.peer, "그룹 team [m1, m2]");
        assert_eq!(r4.req_id, None);
        assert_eq!(r4.body, "시작하세요");
    }

    #[test]
    fn merges_duplicate_reply_out_even_across_turn_summary_system_log() {
        let log = vec![
            mk(1, LogKind::UserIn, "질문"),
            mk(2, LogKind::Assistant, "### 답변\n완료했어요."),
            mk(3, LogKind::System, "턴 종료 · 입력 100 / 출력 50 토큰"),
            mk(4, LogKind::ReplyOut, "→ user (req 9): ### 답변\n완료했어요."),
        ];
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 4);
        assert_eq!(stats.chat_count, 2); // UserIn + Assistant (duplicate ReplyOut does not double-count)
        assert!(matches!(
            &items[3],
            ActivityItem::ReplyDelivered { target: Some(t), req_id: Some(9), .. } if t == "user"
        ));
    }

    #[test]
    fn keeps_distinct_reply_out_as_full_message() {
        let log = vec![
            mk(1, LogKind::Assistant, "중간 설명 텍스트"),
            mk(2, LogKind::ReplyOut, "→ lead (req 5): 최종 요약 결과"),
        ];
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 2);
        assert_eq!(stats.chat_count, 2);
        assert!(matches!(&items[1], ActivityItem::Message(e) if e.kind == LogKind::ReplyOut));
    }

    #[test]
    fn folds_a_turn_into_one_item_and_keeps_the_last_answer_as_a_message() {
        let log = vec![
            mk(1, LogKind::UserIn, "코드 확인"),
            mk(2, LogKind::Assistant, "먼저 파일을 볼게요"),
            mk(3, LogKind::Thinking, "생각 1"),
            mk(4, LogKind::Tool, "Read src/main.rs"),
            mk(5, LogKind::ToolResult, "ok"),
            mk(6, LogKind::Assistant, "이제 테스트를 돌려요"),
            mk(7, LogKind::Tool, "$ cargo test"),
            mk(8, LogKind::Assistant, "확인 완료"),
            mk(9, LogKind::ReplyOut, "→ user (req 3): 확인 완료"),
            mk(10, LogKind::System, "턴 종료 · 입력 20 / 출력 10 토큰"),
        ];

        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(stats.work_count, 4);
        assert_eq!(items.len(), 4, "user, turn, answer, delivered badge: {items:?}");
        match &items[1] {
            ActivityItem::Turn { group_id, steps, end_note } => {
                assert_eq!(*group_id, 2);
                // Narration before and between the tools is folded in; the answer is not.
                assert_eq!(steps.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3, 4, 5, 6, 7]);
                assert_eq!(end_note.as_deref(), Some("입력 20 / 출력 10 토큰"));
            }
            other => panic!("expected a turn, got {other:?}"),
        }
        assert!(matches!(&items[2], ActivityItem::Message(e) if e.seq == 8));
        assert!(matches!(&items[3], ActivityItem::ReplyDelivered { req_id: Some(3), .. }));

        // "대화만" drops the folded work (narration included) and the turn-end line.
        let (chat, _) = prepare_activity_items(&log, ActivityFilter::ChatOnly, None);
        let seqs: Vec<u64> = chat.iter().map(|i| item_first(i).seq).collect();
        assert_eq!(seqs, vec![1, 8, 9]);
    }

    #[test]
    fn a_result_sits_on_the_row_of_its_call() {
        let rows = |steps: &[LogEntry]| {
            pair_steps(steps).iter().map(|s| (s.entry.seq, s.result.map(|r| r.seq))).collect::<Vec<_>>()
        };
        let with_id = |seq, kind, id: &str| LogEntry { call_id: Some(id.into()), ..mk(seq, kind, "x") };
        // Calls made in parallel, answered in another order.
        assert_eq!(
            rows(&[
                with_id(1, LogKind::Tool, "a"),
                with_id(2, LogKind::Tool, "b"),
                with_id(3, LogKind::ToolResult, "b"),
                mk(4, LogKind::Thinking, "음"),
                with_id(5, LogKind::ToolResult, "a"),
            ]),
            vec![(1, Some(5)), (2, Some(3)), (4, None)]
        );
        // No ids (older logs): one open call is unambiguous, several are left apart.
        let (t, r) = (LogKind::Tool, LogKind::ToolResult);
        assert_eq!(rows(&[mk(1, t, "a"), mk(2, r, ""), mk(3, t, "b"), mk(4, r, "")]), vec![(1, Some(2)), (3, Some(4))]);
        assert_eq!(
            rows(&[mk(1, t, "a"), mk(2, t, "b"), mk(3, r, "ok"), mk(4, r, ""), mk(5, t, "c"), mk(6, r, "ok")]),
            vec![(1, None), (2, None), (3, None), (5, Some(6))]
        );
    }

    #[test]
    fn the_result_of_sending_a_message_joins_the_call_before_its_card() {
        let log = vec![
            mk(1, LogKind::Tool, "→ bob: hi"),
            mk(2, LogKind::SendOut, "→ bob (req 3): hi"),
            mk(3, LogKind::ToolResult, "sent"),
            mk(4, LogKind::ToolResult, "stray"),
        ];
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 3, "turn, card, stray result: {items:?}");
        let ActivityItem::Turn { steps, .. } = &items[0] else { panic!("expected a turn: {items:?}") };
        assert_eq!(pair_steps(steps)[0].result.map(|r| r.seq), Some(3));
    }

    #[test]
    fn a_stopped_step_the_words_that_joined_and_the_next_turn_are_three_blocks() {
        let at = |seq, kind, turn, id: &str| LogEntry {
            call_id: (!id.is_empty()).then(|| id.into()),
            turn_id: Some(turn),
            turn_req: Some(12),
            ..mk(seq, kind, "x")
        };
        let log = vec![
            at(1, LogKind::Tool, 4, "a"),
            LogEntry { joined: true, ..at(2, LogKind::UserIn, 5, "") },
            at(3, LogKind::ToolResult, 4, "a"),
            at(4, LogKind::System, 4, ""),
            at(5, LogKind::Tool, 5, "b"),
            at(6, LogKind::ToolResult, 5, "b"),
        ];
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, Some(5));
        let steps = |item: &ActivityItem| match item {
            ActivityItem::Turn { steps, .. } => steps.iter().map(|s| s.seq).collect(),
            _ => vec![],
        };
        assert_eq!(items.iter().map(steps).collect::<Vec<_>>(), [vec![1, 3], vec![], vec![], vec![5, 6]]);
        assert!(matches!(&items[1], ActivityItem::Message(e) if e.joined));
    }

    #[test]
    fn only_calls_of_the_running_turn_show_how_long_they_take() {
        let call = |turn| LogEntry { ms: 1_000, turn_id: turn, call_id: Some("a".into()), ..mk(1, LogKind::Tool, "x") };
        let running = RunningTurn { id: 4, now_ms: 81_000 };
        assert_eq!(running.elapsed(&call(Some(4))), Some(80_000));
        assert_eq!(running.elapsed(&call(Some(3))), None, "cut off in an earlier turn");
        assert_eq!(running.elapsed(&call(None)), None);
        // A remote machine's clock may be ahead.
        assert_eq!(RunningTurn { id: 4, now_ms: 0 }.elapsed(&call(Some(4))), Some(0));
    }

    #[test]
    fn a_message_sent_during_a_turn_does_not_cut_off_its_results() {
        let during = |seq, kind, id: &str| LogEntry {
            call_id: (!id.is_empty()).then(|| id.into()),
            turn_id: Some(4),
            ..mk(seq, kind, "x")
        };
        let mut log = vec![
            during(1, LogKind::Tool, "a"),
            during(2, LogKind::Tool, "b"),
            during(3, LogKind::UserIn, ""),
            during(4, LogKind::ToolResult, "b"),
        ];
        let turn = |item: &ActivityItem| match item {
            ActivityItem::Turn { steps, .. } => {
                pair_steps(steps).iter().map(|s| (s.entry.seq, s.result.map(|r| r.seq))).collect::<Vec<_>>()
            }
            _ => panic!("expected a turn: {item:?}"),
        };
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 2, "turn, message: {items:?}");
        assert_eq!(turn(&items[0]), [(1, None), (2, Some(4))]);
        assert_eq!(live_turn_id(items.iter()), Some(1), "still the running turn");

        // Other steps come first, and another message: "a" still gets its own result.
        log.extend([
            during(5, LogKind::Thinking, ""),
            during(6, LogKind::UserIn, ""),
            during(7, LogKind::Tool, "c"),
            during(8, LogKind::ToolResult, "a"),
            during(9, LogKind::ToolResult, "c"),
        ]);
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(turn(&items[0]), [(1, Some(8)), (2, Some(4))]);
        assert_eq!(turn(&items[4]), [(7, Some(9))]);

        // A message that starts the next turn: the turn above it is over.
        log.push(mk(10, LogKind::UserIn, "next"));
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(live_turn_id(items.iter()), None);
    }

    #[test]
    fn an_old_tool_error_joins_its_turn_but_a_failed_turn_stays_a_card() {
        let log = vec![
            mk(1, LogKind::UserIn, "go"),
            mk(2, LogKind::Tool, "$ false"),
            mk(3, LogKind::Error, "Exit code 1"),
            mk(4, LogKind::Tool, "$ sleep 99"),
            mk(5, LogKind::Error, "응답이 없어 중단했어요"),
        ];
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 3, "user, turn, error: {items:?}");
        let ActivityItem::Turn { steps, .. } = &items[1] else { panic!("expected a turn: {items:?}") };
        assert_eq!(summarize_turn(steps).failed, 1);
        assert_eq!(pair_steps(steps)[0].result.map(|r| r.text.as_str()), Some("실패: Exit code 1"));
        assert!(passes_kind(&items[1], KindFilter::Errors), "failed steps show under the error filter");
        assert!(matches!(&items[2], ActivityItem::Message(e) if e.seq == 5));
    }

    #[test]
    fn a_turn_without_tools_stays_plain_messages() {
        let log = vec![
            mk(1, LogKind::UserIn, "안녕"),
            mk(2, LogKind::Assistant, "안녕하세요"),
            mk(3, LogKind::System, "턴 종료 · 비용 $0.0100"),
        ];
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|i| matches!(i, ActivityItem::Message(_))));
    }

    #[test]
    fn the_running_turn_is_marked_live_until_new_input_arrives() {
        let items = prepare_activity_items(
            &[mk(1, LogKind::UserIn, "go"), mk(2, LogKind::Tool, "$ ls"), mk(3, LogKind::Assistant, "보는 중")],
            ActivityFilter::All,
            None,
        )
        .0;
        assert_eq!(live_turn_id(items.iter()), Some(2));

        let items = prepare_activity_items(
            &[mk(1, LogKind::Tool, "$ ls"), mk(2, LogKind::UserIn, "다음")],
            ActivityFilter::All,
            None,
        )
        .0;
        assert_eq!(live_turn_id(items.iter()), None);
    }

    #[test]
    fn turn_summary_names_what_the_tools_did() {
        let mut steps = vec![
            mk(1, LogKind::Tool, "$ cargo build"),
            mk(2, LogKind::ToolResult, "ok"),
            mk(3, LogKind::Tool, "$ cargo test"),
            mk(4, LogKind::ToolResult, "실패: exit 101"),
            mk(5, LogKind::Tool, "Edit C:\\repo\\README.md"),
            mk(6, LogKind::Tool, "파일 변경: README.md"),
            mk(7, LogKind::Tool, "Read src/a.rs"),
            mk(8, LogKind::Tool, "Read src/b.rs"),
            mk(9, LogKind::Tool, "→ helper: 조사해 줘"),
            mk(10, LogKind::Tool, "list_peers"),
            mk(11, LogKind::Thinking, "음"),
        ];
        steps[0].ms = 1_000;
        steps[10].ms = 73_000;
        let s = summarize_turn(&steps);
        assert_eq!(s.text, "명령 2개 실행, README.md 편집, 파일 2개 읽음, 도구 1개 사용");
        assert_eq!(s.failed, 1);
        assert_eq!(s.span_ms, Some(72_000));

        assert_eq!(summarize_turn(&[mk(1, LogKind::Thinking, "음")]).text, "생각함");
        assert_eq!(summarize_turn(&[mk(1, LogKind::Tool, "↩ req 4: 끝")]).text, "메시지 전송");
        assert_eq!(summarize_turn(&[mk(1, LogKind::Tool, "$ ls")]).span_ms, None);
    }

    fn anchor(seq: u64, offset: f32) -> Option<Anchor> {
        Some(Anchor { id: RowId::Card(seq), offset })
    }

    #[test]
    fn follow_sticks_only_when_at_bottom_and_counts_unseen_entries() {
        let key = ("g".to_string(), 1u64);
        let mut f = LogFollow::default();
        // First look at a node: go to the bottom.
        assert_eq!(f.update(key.clone(), 5, true, None, false, |_| 0), FollowAction::StickToBottom);
        // New entries while at the bottom: keep following, nothing to count.
        assert_eq!(f.update(key.clone(), 7, true, anchor(3, 100.0), false, |_| 2), FollowAction::StickToBottom);
        assert_eq!(f.new_count, 0);
        // Reader scrolls up: the view stays put and the counter grows.
        assert_eq!(f.update(key.clone(), 9, false, anchor(3, 40.0), false, |prev| 9 - prev), FollowAction::None);
        assert_eq!(f.new_count, 2);
        assert_eq!(f.update(key.clone(), 10, false, anchor(3, 40.0), false, |prev| 10 - prev), FollowAction::None);
        assert_eq!(f.new_count, 3);
        // Nothing new: counter stays.
        assert_eq!(f.update(key.clone(), 10, false, anchor(3, 40.0), false, |_| 0), FollowAction::None);
        assert_eq!(f.new_count, 3);
        // Back at the bottom: counter clears.
        assert_eq!(f.update(key.clone(), 10, true, anchor(3, 300.0), false, |_| 0), FollowAction::None);
        assert_eq!(f.new_count, 0);
        // A cleared log goes back to the bottom.
        assert_eq!(f.update(key, 0, false, anchor(3, 300.0), true, |_| 0), FollowAction::StickToBottom);
    }

    #[test]
    fn follow_remembers_each_nodes_scroll_position() {
        let a = ("g".to_string(), 1u64);
        let b = ("g".to_string(), 2u64);
        let mut f = LogFollow::default();
        f.update(a.clone(), 5, true, None, false, |_| 0);
        // Leave A while reading card 3; B has no history, so it starts at the bottom.
        assert_eq!(f.update(b.clone(), 3, false, anchor(3, 120.0), false, |_| 0), FollowAction::StickToBottom);
        // Leave B at its bottom, come back to A: its position is restored.
        assert_eq!(
            f.update(a.clone(), 5, true, anchor(3, 50.0), false, |_| 0),
            FollowAction::Restore(anchor(3, 120.0).unwrap())
        );
        // A was left at the bottom this time, so it is forgotten.
        assert_eq!(f.update(b, 3, true, anchor(3, 80.0), false, |_| 0), FollowAction::StickToBottom);
        assert_eq!(f.update(a, 5, true, None, false, |_| 0), FollowAction::StickToBottom);
    }

    #[test]
    fn counts_only_cards_the_filter_shows() {
        let log = vec![
            mk(1, LogKind::UserIn, "a"),
            mk(2, LogKind::Tool, "t"),
            mk(3, LogKind::System, "턴 종료 · 입력 1 / 출력 1 토큰"),
            mk(4, LogKind::Assistant, "b"),
        ];
        let all = prepare_activity_items(&log, ActivityFilter::All, None).0;
        let chat = prepare_activity_items(&log, ActivityFilter::ChatOnly, None).0;
        assert_eq!(count_cards_since(all.iter(), 2), 2); // the turn (with its end note) and the answer
        assert_eq!(count_cards_since(chat.iter(), 2), 1);
        assert_eq!(count_cards_since(all.iter(), 5), 0);
    }

    #[test]
    fn formats_spans_and_flags_idle_at_three_quarters_of_the_timeout() {
        assert_eq!(fmt_span(45_000), "45초");
        assert_eq!(fmt_span(252_000), "4분 12초");
        assert_eq!(fmt_span(12 * 60_000 + 5_000), "12분");
        assert_eq!(idle_state(12 * 60_000, 30), ("출력 없음 12분 / 30분".to_string(), false));
        assert!(idle_state(22 * 60_000 + 30_000, 30).1);
        assert!(!idle_state(22 * 60_000, 30).1);
        // The runtime treats 0 as 1 minute.
        assert!(idle_state(50_000, 0).1);
        // Without a timeout: no denominator and never a warning.
        let unlimited = crate::model::UNLIMITED;
        assert_eq!(idle_state(12 * 60_000, unlimited), ("출력 없음 12분".to_string(), false));
        assert!(!idle_state(u64::from(u32::MAX) * 60_000, unlimited).1);
    }

    fn items_for_filters() -> Vec<ActivityItem> {
        let log = vec![
            mk(1, LogKind::UserIn, "질문"),
            mk(2, LogKind::Error, "Panic in parser"),
            mk(3, LogKind::RequestIn, "← lead (req 7): 리뷰 부탁해요"),
            mk(4, LogKind::Tool, "t1"),
            mk(5, LogKind::ToolResult, "t2"),
            mk(6, LogKind::SendOut, "→ helper (req 8): 조사해 줘"),
        ];
        prepare_activity_items(&log, ActivityFilter::All, None).0
    }

    #[test]
    fn kind_filters_keep_errors_or_agent_messages() {
        let items = items_for_filters();
        let any = items.iter().filter(|i| passes_kind(i, KindFilter::Any)).count();
        let errors: Vec<_> = items.iter().filter(|i| passes_kind(i, KindFilter::Errors)).collect();
        let peers = items.iter().filter(|i| passes_kind(i, KindFilter::Peers)).count();
        assert_eq!(any, items.len());
        assert_eq!(errors.len(), 1);
        assert!(matches!(errors[0], ActivityItem::Message(e) if e.kind == LogKind::Error));
        assert_eq!(peers, 2); // the work group is hidden, the user message is not agent-to-agent
    }

    #[test]
    fn search_finds_text_in_cards_and_work_groups_and_reads_request_ids() {
        let items = items_for_filters();
        let hits: Vec<usize> =
            items.iter().enumerate().filter(|(_, i)| item_contains(i, "panic")).map(|(n, _)| n).collect();
        assert_eq!(hits, vec![1]);
        assert!(items.iter().any(|i| item_contains(i, "t2"))); // inside the tool group
        let ids: Vec<Option<u64>> = items.iter().map(item_req_id).collect();
        assert_eq!(ids, vec![None, None, Some(7), None, Some(8)]);
    }

    #[test]
    fn expanded_state_respects_expand_all_inversion() {
        let mut set = HashSet::new();
        set_expanded(&mut set, 5, true, false);
        assert!(set.contains(&5));
        set_expanded(&mut set, 5, true, false); // already open: unchanged
        assert!(set.contains(&5));
        let mut inverted = HashSet::new();
        set_expanded(&mut inverted, 9, true, true); // expand-all already shows it
        assert!(inverted.is_empty());
        set_expanded(&mut inverted, 9, false, true);
        assert!(inverted.contains(&9));
    }

    #[test]
    fn team_seqs_stay_unique_across_members() {
        assert_ne!(team_seq(1, 5), team_seq(2, 5));
        assert_eq!(team_seq(3, 0) >> 40, 3);
        assert_eq!(team_seq(3, 77) & ((1 << 40) - 1), 77);
    }

    #[test]
    fn send_feedback_shows_only_for_its_composer_and_text() {
        let key = ("g".to_string(), 3u64);
        let err =
            SendFeedback { key: key.clone(), error: true, message: "x".into(), text: "안녕".into(), until: None };
        assert!(err.visible(&key, "안녕"));
        assert!(!err.visible(&key, "안녕!")); // typing dismisses it
        assert!(!err.visible(&("g".to_string(), 4), "안녕")); // another node
        let queued =
            SendFeedback { key: key.clone(), error: false, message: "q".into(), text: String::new(), until: None };
        assert!(queued.visible(&key, ""));
        // `지금 전하기`'s line goes by itself.
        let ends = |until| SendFeedback { until: Some(until), ..queued.clone() };
        assert!(ends(Instant::now() + std::time::Duration::from_secs(60)).visible(&key, ""));
        assert!(!ends(Instant::now()).visible(&key, ""));
    }

    fn req(id: u64, from: Party, to: u64, status: RequestStatus, open: bool, content: &str) -> Request {
        Request {
            id,
            from,
            to,
            status,
            open,
            content: content.into(),
            created_at: "12:00:00".into(),
            ..Default::default()
        }
    }

    #[test]
    fn retry_applies_only_to_the_last_request_when_it_failed() {
        let failed = req(4, Party::User, 5, RequestStatus::Error, false, "x");
        let older_ok = req(3, Party::User, 5, RequestStatus::Answered, false, "x");
        assert_eq!(retryable_request(5, [&failed, &older_ok].into_iter()), Some((4, RequestStatus::Error)));
        let newer = req(6, Party::User, 5, RequestStatus::Open, true, "y");
        assert_eq!(retryable_request(5, [&failed, &newer].into_iter()), None); // already retried
        assert_eq!(retryable_request(8, [&failed].into_iter()), None); // another node
        let interrupted = req(7, Party::User, 5, RequestStatus::Interrupted, false, "z");
        assert_eq!(retryable_request(5, [&failed, &interrupted].into_iter()), Some((7, RequestStatus::Interrupted)));
    }

    #[test]
    fn a_command_row_shows_what_the_command_does_not_its_setup() {
        let gist = |cmd: &str| step_title(&mk(1, LogKind::Tool, &format!("$ {cmd}"))).0;
        assert_eq!(gist("cd /c/Users/me/app; git status --short; git log"), "$ git status --short; git log");
        assert_eq!(gist("cd \"C:/a; b\" && export A=1 B='x; y'\ncargo test"), "$ cargo test");
        assert_eq!(gist("R='a b'; $env:X = 1; ls"), "$ $env:X = 1; ls");
        assert_eq!(gist("RUST_LOG=debug cargo run; ls"), "$ RUST_LOG=debug cargo run; ls");
        assert_eq!(gist("A=1 cargo test 'x'; ls"), "$ A=1 cargo test 'x'; ls");
        // Only setup, or nothing after it: shown as it is.
        assert_eq!(gist("cd /tmp"), "$ cd /tmp");
        assert_eq!(gist("cd /tmp;"), "$ cd /tmp;");
        assert_eq!(gist("echo 'cd x; y'"), "$ echo 'cd x; y'");
        let noted = LogEntry { note: Some("Run the tests".into()), ..mk(1, LogKind::Tool, "$ cd /x; cargo test") };
        assert_eq!(step_title(&noted), ("Run the tests".to_string(), false));
        assert_eq!(last_tool_line(&[noted]).as_deref(), Some("Run the tests"));
        assert_eq!(step_title(&mk(1, LogKind::Tool, "Read a.rs")).0, "Read a.rs");
    }

    #[test]
    fn working_card_shows_the_newest_tool_line() {
        let log = vec![
            mk(1, LogKind::Tool, "Read a.rs"),
            mk(2, LogKind::ToolResult, "ok"),
            mk(3, LogKind::Tool, "$ cargo build\nmore"),
        ];
        assert_eq!(last_tool_line(&log).as_deref(), Some("$ cargo build"));
        assert_eq!(last_tool_line(&log[..0]), None);
    }

    #[test]
    fn the_export_takes_the_whole_log() {
        let all: Vec<LogEntry> = (0..6).map(|i| mk(i, LogKind::Assistant, &format!("항목 {i}"))).collect();
        // Entry 5 came after the export was started and stays in the whole log.
        let (log, lost) = whole_log(Some((all.clone(), 0)), all[3..5].to_vec(), 3);
        assert_eq!((log.len(), lost), (6, 0));
        let md = export_markdown("lead", "t", &log, lost, None);
        assert!(md.contains("항목 0") && md.contains("항목 4") && md.contains("항목 5"));
        assert!(!md.contains("포함되지 않았어요"));
        // An older backend has no file to read.
        assert_eq!(whole_log(None, all[3..5].to_vec(), 3).1, 3);
    }

    #[test]
    fn markdown_export_keeps_a_queued_message_that_started_after_export_was_requested_once() {
        let queued = LogEntry { req_id: Some(42), ..mk(10, LogKind::UserIn, "내보내는 동안 시작한 요청") };
        let work = mk(11, LogKind::Tool, "$ previous-work");
        let retained = vec![queued.clone(), work.clone()];
        let started = LogEntry {
            seq: 12,
            time: "12:01:00".into(),
            sent_time: Some(queued.time.clone()),
            turn_id: Some(7),
            ..queued
        };
        // The full-log reader keeps only the latest entry for the request.
        let full = vec![work, started, mk(13, LogKind::Thinking, "새 작업")];
        let (log, lost) = whole_log(Some((full, 0)), retained, 3);
        assert_eq!(lost, 0);
        assert_eq!(log.iter().filter(|e| e.kind == LogKind::UserIn && e.req_id == Some(42)).count(), 1);
        let md = export_markdown("lead", "t", &log, lost, None);
        assert_eq!(md.matches("내보내는 동안 시작한 요청").count(), 1);
        assert!(md.contains("## 12:01:00 · 나"));
        assert!(md.find("previous-work").unwrap() < md.find("내보내는 동안 시작한 요청").unwrap());
        assert!(md.find("내보내는 동안 시작한 요청").unwrap() < md.find("새 작업").unwrap());
    }

    #[test]
    fn whole_log_uses_retained_only_when_full_read_failed_or_was_empty() {
        let retained = vec![mk(3, LogKind::Assistant, "화면에 있던 항목")];
        for full in [None, Some((Vec::new(), 99))] {
            let (log, lost) = whole_log(full, retained.clone(), 3);
            assert_eq!(lost, 3);
            assert_eq!(log.len(), 1);
            assert_eq!(log[0].seq, 3);
            assert_eq!(log[0].text, "화면에 있던 항목");
        }
        let (log, lost) = whole_log(Some((retained, 2)), Vec::new(), 0);
        assert_eq!((log.len(), lost), (1, 2));
        assert_eq!(log[0].seq, 3);
    }

    #[test]
    fn markdown_export_keeps_order_and_fences_tool_output() {
        let log = vec![
            mk(1, LogKind::UserIn, "질문"),
            mk(2, LogKind::Tool, "$ echo ```hi```"),
            mk(3, LogKind::Assistant, "답변"),
        ];
        let md = export_markdown("lead", "2026-01-01 00:00:00", &log, 12, None);
        let (q, t, a) = (md.find("질문").unwrap(), md.find("echo").unwrap(), md.find("답변").unwrap());
        assert!(q < t && t < a);
        assert!(md.starts_with("# lead 활동 로그"));
        assert!(md.contains("12개는 포함되지 않았어요"));
        assert!(md.contains("````\n$ echo ```hi```\n````")); // fence longer than the backticks inside
        assert!(!export_markdown("lead", "t", &log, 0, None).contains("포함되지 않았어요"));
    }

    #[test]
    fn team_feed_orders_by_epoch_ms_then_clock_time() {
        let at = |ms: u64, time: &str| {
            ActivityItem::Message(LogEntry {
                time: time.into(),
                kind: LogKind::Assistant,
                text: String::new(),
                seq: 1,
                ms,
                ..Default::default()
            })
        };
        // 23:59 on day 1 (ms 100) comes before 00:01 on day 2 (ms 200) even though its label is "later".
        assert!(item_time_key(&at(100, "23:59:00")) < item_time_key(&at(200, "00:01:00")));
        // Legacy entries (ms 0) sort before timed ones and among themselves by label.
        assert!(item_time_key(&at(0, "23:00:00")) < item_time_key(&at(50, "00:00:01")));
        assert!(item_time_key(&at(0, "10:00:00")) < item_time_key(&at(0, "10:00:05")));
    }

    // Reply-rules spec 5.2, stage 3: the activity log folds by `fold_marks`.

    const R: u64 = 5;

    fn in_turn(seq: u64, kind: LogKind, text: &str, turn: Option<u64>) -> LogEntry {
        LogEntry { turn_id: turn, ..mk(seq, kind, text) }
    }

    fn request_line(seq: u64, turn: u64) -> LogEntry {
        LogEntry {
            req_id: Some(R),
            peer: Some("lead".into()),
            turn_req: Some(R),
            ..in_turn(seq, LogKind::RequestIn, "← lead (req 5): do it", Some(turn))
        }
    }

    fn answer_line(seq: u64, req: u64, body: &str, turn: Option<u64>) -> LogEntry {
        let text = format!("→ lead (req {req}): {body}");
        LogEntry { req_id: Some(req), peer: Some("lead".into()), ..in_turn(seq, LogKind::ReplyOut, &text, turn) }
    }

    fn call(seq: u64, kind: LogKind, id: &str, turn: u64) -> LogEntry {
        LogEntry { call_id: Some(id.into()), ..in_turn(seq, kind, "↩ reply_message", Some(turn)) }
    }

    /// Request R's turn answers it with `reply_message`, then ends with `last`.
    fn answered_then(last: &str) -> Vec<LogEntry> {
        vec![
            request_line(1, 1),
            call(2, LogKind::Tool, "c1", 1),
            answer_line(3, R, "the result", Some(1)),
            call(4, LogKind::ToolResult, "c1", 1),
            in_turn(5, LogKind::Assistant, last, Some(1)),
            in_turn(6, LogKind::System, "턴 종료 · 3s", Some(1)),
        ]
    }

    /// U3: a message that came in during a turn and waits is drawn in the waiting area, not in the
    /// log: the turn and its closing text fold as if it had not come (pending-messages spec 5).
    #[test]
    fn u3_a_waiting_message_does_not_cut_the_turn_it_came_in() {
        let spread = |mut e: LogEntry| {
            e.seq *= 10;
            e
        };
        let without: Vec<LogEntry> = answered_then("정리했어요").into_iter().map(spread).collect();
        let mut with = without.clone();
        let message = LogEntry { req_id: Some(9), turn_id: Some(1), ..mk(35, LogKind::UserIn, "다음 일") };
        with.insert(3, message);
        let mine = [waiting::MyWaiting { req: 9, text: "다음 일".into(), sent: "12:00:00".into(), created_ms: 1 }];
        let shown: Vec<LogEntry> = with.iter().filter(|e| !waiting::hides(e, &mine)).cloned().collect();
        assert_eq!(fold_marks(&shown, None), fold_marks(&without, None));
        let (cards, _) = prepare_activity_items(&shown, ActivityFilter::All, None);
        assert!(
            !cards
                .iter()
                .any(|c| matches!(c, ActivityItem::Message(e) if e.kind == LogKind::UserIn && e.req_id == Some(9)))
        );
        // An older entry without its request is found by its text and time.
        let old = LogEntry { req_id: None, ms: 1, ..mk(35, LogKind::UserIn, "다음 일") };
        assert!(waiting::hides(&old, &mine));
        assert!(!waiting::hides(&LogEntry { ms: 900_000, ..old }, &mine), "the same words, sent another time");
    }

    /// U16: an answer to a working agent's question isn't "queued as request #31".
    #[test]
    fn u16_a_chat_answer_says_it_answered_not_that_it_queued() {
        assert_eq!(queued_note(31, true, &[31]).as_deref(), Some("질문에 답했어요. 지금 작업이 끝나면 이어서 해요"));
        assert_eq!(queued_note(31, false, &[31]), None);
        assert_eq!(queued_note(7, true, &[]).as_deref(), Some("대기열 · 요청 #7 — 앞선 작업이 끝나면 처리돼요"));
        assert_eq!(queued_note(7, false, &[]), None);
    }

    #[test]
    fn a_message_that_waited_says_when_it_was_sent_and_when_it_started() {
        let started = LogEntry { time: "22:31:05".into(), sent_time: Some("22:08:22".into()), ..Default::default() };
        assert_eq!(sent_and_started(&started), "22:08:22 보냄 · 22:31:05 시작");
        assert_eq!(sent_and_started(&LogEntry { sent_time: None, ..started.clone() }), "22:31:05");
        let joined = LogEntry { joined: true, turn_req: Some(12), ..started.clone() };
        assert_eq!(sent_and_started(&joined), "22:08:22 보냄 · 22:31:05 전함");
        assert_eq!(joined_head(&joined).as_deref(), Some("작업 중에 덧붙임 · 요청 #12"));
        assert_eq!(joined_head(&started), None);
        let md = export_markdown("a", "", &[LogEntry { kind: LogKind::UserIn, ..joined }], 0, None);
        assert!(md.contains("나 (작업 중에 덧붙임)"), "{md}");
    }

    /// The folds the cards show, as `fold_marks` names them.
    fn shown_folds(items: &[ActivityItem], log: &[LogEntry]) -> Vec<FoldMark> {
        let mut marks = Vec::new();
        for item in items {
            match item {
                ActivityItem::ReplyWithClosing { entry, closing } => marks.extend(closing.iter().map(|e| FoldMark {
                    seq: e.seq,
                    into: entry.seq,
                    kind: FoldKind::Closing,
                })),
                ActivityItem::ReplyDelivered { entry, .. } => {
                    let text = log.iter().rev().find(|e| e.seq < entry.seq && e.kind == LogKind::Assistant).unwrap();
                    marks.push(FoldMark { seq: entry.seq, into: text.seq, kind: FoldKind::Delivered });
                }
                _ => {}
            }
        }
        // A text that repeats its answer is no card at all.
        let shown: HashSet<u64> = items
            .iter()
            .flat_map(|i| match i {
                ActivityItem::Turn { steps, .. } => steps.iter().map(|e| e.seq).collect::<Vec<_>>(),
                ActivityItem::ReplyWithClosing { entry, closing } => {
                    std::iter::once(entry.seq).chain(closing.iter().map(|e| e.seq)).collect()
                }
                other => vec![item_first(other).seq],
            })
            .collect();
        for e in log.iter().filter(|e| e.kind == LogKind::Assistant && !shown.contains(&e.seq)) {
            let into = log.iter().rev().find(|r| r.seq < e.seq && r.kind == LogKind::ReplyOut).unwrap();
            marks.push(FoldMark { seq: e.seq, into: into.seq, kind: FoldKind::SameAsReply });
        }
        marks.sort_by_key(|m| m.seq);
        marks
    }

    #[test]
    fn rr_t19_a_text_after_the_answer_goes_under_its_card_and_is_not_counted() {
        let log = answered_then("정리했어요");
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 3, "request, turn, answer: {items:?}");
        let ActivityItem::ReplyWithClosing { entry, closing } = &items[2] else { panic!("{items:?}") };
        assert_eq!((entry.seq, closing.iter().map(|e| e.seq).collect::<Vec<_>>()), (3, vec![5]));
        assert_eq!(stats.chat_count, 2, "the request and the answer");
        assert!(matches!(&items[1], ActivityItem::Turn { end_note: Some(_), .. }));
        assert_eq!(shown_folds(&items, &log), fold_marks(&log, None));
        // Drawn as an answer card, found by its request.
        assert!(passes_kind(&items[2], KindFilter::Peers));
        assert_eq!(item_req_id(&items[2]), Some(R));
    }

    #[test]
    fn rr_t20_a_text_that_says_what_the_answer_said_is_not_shown() {
        let log = answered_then("  the result\r\n");
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(items.len(), 3, "{items:?}");
        assert!(matches!(&items[2], ActivityItem::Message(e) if e.seq == 3));
        assert!(!items.iter().any(|i| item_first(i).seq == 5));
        assert_eq!(stats.chat_count, 2);
        assert_eq!(shown_folds(&items, &log), fold_marks(&log, None));
    }

    #[test]
    fn rr_t25_the_running_turn_folds_when_it_ends_without_a_new_line() {
        let log = answered_then("정리했어요");
        let (running, _) = prepare_activity_items(&log, ActivityFilter::All, Some(1));
        assert!(matches!(running.last(), Some(ActivityItem::Message(e)) if e.seq == 5), "{running:?}");
        let (ended, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert!(matches!(ended.last(), Some(ActivityItem::ReplyWithClosing { .. })));
        // The cards are made again when only the running turn changes.
        let key = |running_turn| PrepKey {
            machine: crate::machines::MachineId::Local,
            graph: "g".into(),
            node: 1,
            filter: ActivityFilter::All,
            len: log.len(),
            first: Some(1),
            last: Some(6),
            older_len: 0,
            older_first: None,
            running_turn,
            waiting: 0,
        };
        assert_ne!(key(Some(1)), key(None));
        // A machine's mirror doesn't know the turn's number: its newest turn in the log runs.
        assert_eq!(running_turn_in(Some(0), &log), Some(1));
        assert_eq!(running_turn_in(Some(7), &log), Some(7), "this PC's number, before its first line");
        assert_eq!(running_turn_in(None, &log), None);
    }

    #[test]
    fn rr_t27_a_search_in_a_closing_text_opens_it_until_the_search_closes() {
        let log = answered_then("숨은 단어가 여기 있어요");
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        let card = &items[2];
        let ActivityItem::ReplyWithClosing { entry, closing } = card else { panic!("{items:?}") };
        assert!(item_contains(card, "숨은"), "the card is a search result");
        let none = HashSet::new();
        let opened =
            |query| Opened { items: &none, folded: &none, groups: &none, expand_all: false, live_turn: None, query };
        assert!(closing_open(&none, &none, entry.seq, closing, "숨은"), "drawn open while searching");
        assert!(!closing_open(&none, &none, entry.seq, closing, ""), "closed again after");
        assert!(!closing_open(&none, &none, entry.seq, closing, "the result"), "only a hit in the closing text");
        let (searching, closed) = (card_sig(card, &opened("숨은")), card_sig(card, &opened("")));
        assert_ne!(searching, closed, "the row is measured again");
        assert_eq!(closed.0, 5, "the closing text is part of the row");
    }

    #[test]
    fn rr_t28_a_card_with_a_closing_text_counts_once() {
        let log = answered_then("정리했어요");
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        assert_eq!(item_last_seq(&items[2]), 3);
        // From the answer on: the turn its call's result joined (4), and the answer card once.
        assert_eq!(count_cards_since(items.iter(), 3), 2);
        assert_eq!(count_cards_since(items.iter(), 5), 0, "the closing text is no new card");
    }

    #[test]
    fn rr_t29_the_export_heads_a_closing_text_as_such() {
        let log = answered_then("정리했어요");
        let md = export_markdown("lead", "t", &log, 0, None);
        assert!(md.contains("## 12:00:00 · 마무리 글\n\n정리했어요"), "{md}");
        assert!(md.find("the result").unwrap() < md.find("정리했어요").unwrap(), "in order, not folded");
        // Not judged while its turn runs; other texts keep the agent's name.
        assert!(export_markdown("lead", "t", &log, 0, Some(1)).contains("· lead\n\n정리했어요"));
        let plain = vec![mk(1, LogKind::UserIn, "q"), mk(2, LogKind::Assistant, "a")];
        assert!(export_markdown("lead", "t", &plain, 0, None).contains("· lead\n\na"));
    }

    #[test]
    fn rr_t31_the_closing_button_opens_with_enter_or_space_and_expand_all_leaves_it() {
        // Enter or Space on the focused button reaches `on_click` once, as gpui's keyboard click
        // (key down then key up); there is no key-down listener of ours, so a press is one
        // toggle. A gpui test of the key path needs gpui's `test-support` feature, which this
        // build doesn't have (it would add crates to Cargo.lock), so the toggle is tested here.
        let log = answered_then("정리했어요");
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        let ActivityItem::ReplyWithClosing { entry, closing } = &items[2] else { panic!("{items:?}") };
        let (mut opened, mut folded) = (HashSet::new(), HashSet::new());
        toggle_closing(&mut opened, &mut folded, entry.seq, closing, "");
        assert!(closing_open(&opened, &folded, entry.seq, closing, ""));
        toggle_closing(&mut opened, &mut folded, entry.seq, closing, "");
        assert!(!closing_open(&opened, &folded, entry.seq, closing, ""));
        assert!(folded.is_empty(), "no search: nothing to remember");
        // "모두 펼치기" opens the work, not closing texts (and clears what was opened by hand).
        let none = HashSet::new();
        let all = Opened { items: &none, folded: &none, groups: &none, expand_all: true, live_turn: None, query: "" };
        assert_eq!(card_sig(&items[2], &all).1 & 2, 0);
        // "대화만 보기" keeps it folded.
        let (chat, _) = prepare_activity_items(&log, ActivityFilter::ChatOnly, None);
        assert!(matches!(chat.last(), Some(ActivityItem::ReplyWithClosing { .. })), "{chat:?}");
    }

    #[test]
    fn rr_t27a_folding_a_closing_text_the_search_opened_holds_until_the_search_closes() {
        let log = answered_then("숨은 단어가 여기 있어요");
        let (items, _) = prepare_activity_items(&log, ActivityFilter::All, None);
        let card = &items[2];
        let ActivityItem::ReplyWithClosing { entry, closing } = card else { panic!("{items:?}") };
        let reply = entry.seq;
        // `render_feed` forgets the folds when this says so (the search closed, another log).
        let frame = |folded: &mut HashSet<u64>, same_log, search_open| {
            if !keeps_closing_folds(same_log, search_open) {
                folded.clear();
            }
        };
        let (mut opened, mut folded) = (HashSet::new(), HashSet::new());
        assert!(closing_open(&opened, &folded, reply, closing, "숨은"), "the search opens it");
        // `마무리 글 접기` while only the search holds it open: folded, not left as opened by hand.
        toggle_closing(&mut opened, &mut folded, reply, closing, "숨은");
        assert!(!closing_open(&opened, &folded, reply, closing, "숨은"), "the user's click wins");
        assert!(opened.is_empty() && folded.contains(&reply));
        let sig = |opened: &HashSet<u64>, folded: &HashSet<u64>, query| {
            let none = HashSet::new();
            card_sig(card, &Opened { items: opened, folded, groups: &none, expand_all: false, live_turn: None, query })
        };
        assert_ne!(sig(&opened, &folded, "숨은"), sig(&opened, &HashSet::new(), "숨은"), "the row is measured again");
        // Another query, an empty one on the way, then the next hit: the same search, still folded.
        for query in ["숨은 단", "", "단어", "단어"] {
            frame(&mut folded, true, true);
            assert!(!closing_open(&opened, &folded, reply, closing, query), "{query:?}");
        }
        // The search closes: folded, as it was before it (not opened by hand).
        frame(&mut folded, true, false);
        assert!(folded.is_empty() && opened.is_empty());
        assert!(!closing_open(&opened, &folded, reply, closing, ""), "closed after the search");
        // A new search with a hit opens it again.
        frame(&mut folded, true, true);
        assert!(closing_open(&opened, &folded, reply, closing, "숨은"), "a new search opens it again");
        // Opened by hand during the search: it stays open after the search closes.
        toggle_closing(&mut opened, &mut folded, reply, closing, "숨은");
        toggle_closing(&mut opened, &mut folded, reply, closing, "숨은");
        assert!(opened.contains(&reply) && folded.is_empty(), "folded, then opened by hand");
        frame(&mut folded, true, false);
        assert!(closing_open(&opened, &folded, reply, closing, ""), "opened by hand: open after the search");
        // Opened by hand, then folded during a search: it leaves `opened`, and is closed after.
        frame(&mut folded, true, true);
        toggle_closing(&mut opened, &mut folded, reply, closing, "숨은");
        assert!(!closing_open(&opened, &folded, reply, closing, "숨은"));
        assert!(opened.is_empty());
        frame(&mut folded, true, false);
        assert!(!closing_open(&opened, &folded, reply, closing, ""), "as it was: closed");
        // Another log forgets the folds even with the search open.
        frame(&mut folded, true, true);
        toggle_closing(&mut opened, &mut folded, reply, closing, "숨은");
        assert!(folded.contains(&reply));
        frame(&mut folded, false, true);
        assert!(folded.is_empty());
    }

    #[test]
    fn rr_delivered_merges_only_within_one_turn_when_both_lines_know_theirs() {
        let delivered = |text_turn, answer_turn| {
            let log = vec![
                mk(1, LogKind::UserIn, "q"),
                in_turn(2, LogKind::Assistant, "done", text_turn),
                answer_line(3, 9, "done", answer_turn),
            ];
            let items = prepare_activity_items(&log, ActivityFilter::All, None).0;
            matches!(items.last(), Some(ActivityItem::ReplyDelivered { .. }))
        };
        assert!(delivered(Some(1), Some(1)));
        assert!(!delivered(Some(1), Some(2)), "two turns");
        assert!(delivered(Some(1), None), "an older backend's automatic answer");
        assert!(delivered(None, None), "as before turn ids");
    }

    #[test]
    fn rr_the_judgment_does_not_depend_on_the_filter() {
        // A result that comes after the answer's card goes back to its call: both texts are the
        // closing text, under either filter (and as the web console has it).
        let log = vec![
            request_line(1, 1),
            call(2, LogKind::Tool, "c1", 1),
            answer_line(3, R, "the result", Some(1)),
            in_turn(4, LogKind::Assistant, "one", Some(1)),
            call(5, LogKind::ToolResult, "c1", 1),
            in_turn(6, LogKind::Assistant, "two", Some(1)),
        ];
        let closing = |filter| {
            let (items, _) = prepare_activity_items(&log, filter, None);
            assert_eq!(shown_folds(&items, &log), fold_marks(&log, None), "{filter:?}");
            items.iter().find_map(|i| match i {
                ActivityItem::ReplyWithClosing { closing, .. } => Some(closing.iter().map(|e| e.seq).collect()),
                _ => None,
            })
        };
        assert_eq!(closing(ActivityFilter::All), Some(vec![4, 6]));
        assert_eq!(closing(ActivityFilter::ChatOnly), Some(vec![4, 6]));
    }

    #[test]
    fn rr_the_group_feed_folds_each_member_by_the_same_rule() {
        let node = 3;
        let member: Vec<LogEntry> = answered_then("정리했어요")
            .into_iter()
            .map(|mut e| {
                e.seq = team_seq(node, e.seq);
                e
            })
            .collect();
        let (items, stats) = prepare_activity_items(&member, ActivityFilter::ChatOnly, None);
        let ActivityItem::ReplyWithClosing { entry, closing } = items.last().unwrap() else { panic!("{items:?}") };
        assert_eq!((entry.seq, closing[0].seq), (team_seq(node, 3), team_seq(node, 5)));
        assert_eq!(stats.chat_count, 2);
        assert_eq!(shown_folds(&items, &member), fold_marks(&member, None));
    }

    #[test]
    fn rr_the_app_and_fold_marks_agree() {
        let text = |seq, body: &str, turn| in_turn(seq, LogKind::Assistant, body, turn);
        let end = |seq, turn| in_turn(seq, LogKind::System, "턴 종료 · 3s", Some(turn));
        let logs = vec![
            // 21: the last text sent as the answer when the turn ended.
            vec![request_line(1, 1), text(2, "done", Some(1)), end(3, 1), answer_line(4, R, "done", Some(1))],
            // 22: another request answered; R still waits.
            vec![request_line(1, 1), answer_line(2, 7, "for Q", Some(1)), text(3, "still on R", Some(1)), end(4, 1)],
            // 23: the text is sent again later in the turn.
            vec![
                request_line(1, 1),
                answer_line(2, R, "the result", Some(1)),
                text(3, "more", Some(1)),
                end(4, 1),
                answer_line(5, 8, "more", Some(1)),
            ],
            // 26: two answers, two texts.
            vec![
                request_line(1, 1),
                answer_line(2, 7, "for Q", Some(1)),
                answer_line(3, R, "for R", Some(1)),
                text(4, "one", Some(1)),
                text(5, "two", Some(1)),
                end(6, 1),
            ],
            // 24: older lines.
            vec![request_line(1, 1), answer_line(2, R, "x", None), text(3, "y", None)],
        ];
        for log in logs {
            for filter in [ActivityFilter::All, ActivityFilter::ChatOnly] {
                let (items, _) = prepare_activity_items(&log, filter, None);
                assert_eq!(shown_folds(&items, &log), fold_marks(&log, None), "{log:?}");
            }
        }
    }
}
