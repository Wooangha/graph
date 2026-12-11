//! Activity log panel: deduplicating redundant ReplyOut entries, collapsing tool/thinking
//! noise, filter toggles, Markdown message cards, copy buttons, and the chat composer.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use gpui::{
    AnyElement, ClickEvent, Context, ElementId, Entity, FontWeight, Focusable, ScrollHandle, SharedString, Subscription,
    Window, div, img, point, prelude::*, px, relative, rgb,
};

use crate::runtime::{InboxItem, LogEntry, LogKind, Party, Request, RequestStatus, Status};
use crate::text_input::{Changed, Submit, TextInput};

use super::timeline::TimelineFilter;
use super::{GraphEditor, OverviewTab, Tab};
use super::components::{chip, copy_button, dot, ghost};
use super::markdown::render_markdown;
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, CODE_BG, FAINT, GREEN, LOG_RENDER_MAX, MUTED,
    PANEL, PURPLE, RAISED, RED, SURFACE, TEXT, USER_BUBBLE_BG, alpha, preview,
};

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
            if let Ok(id) = num_str.trim().parse::<u64>() {
                (before.trim(), Some(id))
            } else {
                (header.trim(), None)
            }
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

#[derive(Clone, Debug)]
pub enum ActivityItem {
    /// Normal chat / request / reply / error / system message.
    Message(LogEntry),
    /// A `ReplyOut` whose body duplicates the immediately preceding `Assistant` response.
    ReplyDelivered {
        entry: LogEntry,
        target: Option<String>,
        req_id: Option<u64>,
    },
    /// A single `Thinking` / `Tool` / `ToolResult` entry shown as a compact collapsible row.
    CompactWork(LogEntry),
    /// Two or more consecutive `Thinking` / `Tool` / `ToolResult` entries grouped together.
    WorkGroup {
        group_id: u64,
        entries: Vec<LogEntry>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivityStats {
    pub chat_count: usize,
    pub work_count: usize,
}

/// How far from the bottom (in px) the log still counts as "at the bottom".
const FOLLOW_TOLERANCE: f32 = 32.0;

/// True when a scroll view sits at (or within `tol` px of) its end, or has nothing to scroll.
/// `offset_y` is GPUI's scroll offset (0 at the top, negative further down).
pub fn is_near_bottom(offset_y: f32, max_y: f32, tol: f32) -> bool {
    max_y <= 0.0 || -offset_y >= max_y - tol
}

/// What the log view should do with its scroll position this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FollowAction {
    None,
    StickToBottom,
    /// Put back the offset this node's log had when it was last left.
    Restore(f32),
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
    saved: HashMap<(String, u64), f32>,
}

impl LogFollow {
    /// `total` is the log's end position (last seq + 1); `added_since(prev)` counts the visible
    /// entries that came after `prev`. `near_bottom` / `offset_y` describe the scroll view as it
    /// was drawn last frame, i.e. before this frame's new entries. `reset` jumps back to the
    /// bottom (log cleared).
    pub fn update(
        &mut self,
        key: (String, u64),
        total: usize,
        near_bottom: bool,
        offset_y: f32,
        reset: bool,
        added_since: impl FnOnce(usize) -> usize,
    ) -> FollowAction {
        if self.key.as_ref() != Some(&key) {
            if let Some(old) = self.key.take() {
                if near_bottom {
                    self.saved.remove(&old);
                } else {
                    self.saved.insert(old, offset_y);
                }
            }
            self.last_total = total;
            self.new_count = 0;
            let action = match self.saved.get(&key) {
                Some(y) => FollowAction::Restore(*y),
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

    /// The reader asked to jump to the newest entry.
    pub fn jumped_to_bottom(&mut self) {
        self.new_count = 0;
    }
}

fn scroll_position(h: &ScrollHandle) -> (bool, f32) {
    let off = f32::from(h.offset().y);
    (is_near_bottom(off, f32::from(h.max_offset().height), FOLLOW_TOLERANCE), off)
}

/// Entries after `since` (a log end position) that the current filter would show.
pub fn count_visible_since(log: &[LogEntry], since: usize, filter: ActivityFilter) -> usize {
    log.iter()
        .filter(|e| e.seq as usize >= since)
        .filter(|e| match filter {
            ActivityFilter::All => true,
            ActivityFilter::ChatOnly => !is_work_kind(e.kind) && !is_turn_summary_system(e),
        })
        .count()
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

/// "출력 없음 12분 / 30분" and whether it is at 75% of the idle timeout or more.
pub fn idle_state(idle_ms: u64, timeout_min: u32) -> (String, bool) {
    let limit_min = u64::from(timeout_min.max(1));
    let warn = idle_ms * 4 >= limit_min * 60_000 * 3;
    (format!("출력 없음 {} / {limit_min}분", fmt_span(idle_ms)), warn)
}

/// An unsent message and its attachments, kept per (graph, recipient) while another node is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatDraft {
    pub text: String,
    pub images: Vec<std::path::PathBuf>,
}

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

/// Whether `item` survives the kind filter. Tool/thinking groups only show under `Any`.
pub fn passes_kind(item: &ActivityItem, filter: KindFilter) -> bool {
    let kind = match item {
        ActivityItem::Message(e) | ActivityItem::CompactWork(e) => e.kind,
        ActivityItem::ReplyDelivered { .. } => LogKind::ReplyOut,
        ActivityItem::WorkGroup { .. } => return filter == KindFilter::Any,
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
        ActivityItem::Message(e) | ActivityItem::CompactWork(e) => has(&e.text),
        ActivityItem::ReplyDelivered { entry, .. } => has(&entry.text),
        ActivityItem::WorkGroup { entries, .. } => entries.iter().any(|e| has(&e.text)),
    }
}

/// The request id a card was routed under (`→ peer (req 7): …`), if any.
pub fn item_req_id(item: &ActivityItem) -> Option<u64> {
    match item {
        ActivityItem::Message(e) => parse_routed_message(e.kind, &e.text).and_then(|r| r.req_id),
        ActivityItem::ReplyDelivered { req_id, .. } => *req_id,
        _ => None,
    }
}

/// The first entry of a card: what its position in a merged feed is read from.
fn item_first(item: &ActivityItem) -> &LogEntry {
    match item {
        ActivityItem::Message(e) | ActivityItem::CompactWork(e) => e,
        ActivityItem::ReplyDelivered { entry, .. } => entry,
        ActivityItem::WorkGroup { entries, .. } => &entries[0],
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

fn status_text(s: Status) -> &'static str {
    match s {
        Status::Idle => "대기",
        Status::Running => "실행 중",
        Status::Waiting => "응답 대기",
        Status::Error => "오류",
        Status::Archived => "보관",
    }
}

/// Moves `id` to the wanted expanded state. `invert` is true while "expand all" flips what
/// membership in `set` means.
fn set_expanded(set: &mut HashSet<u64>, id: u64, want: bool, invert: bool) {
    let expanded = set.contains(&id) != invert;
    if expanded != want && !set.remove(&id) {
        set.insert(id);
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
}

impl SendFeedback {
    pub fn visible(&self, key: &(String, u64), current_text: &str) -> bool {
        self.key == *key && self.text == current_text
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
        Self { open: false, input, query: String::new(), current: 0, count: 0, jump: false, _subs: vec![changed, submit] }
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
        self.current = if forward { (self.current + 1) % self.count } else { (self.current + self.count - 1) % self.count };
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
    /// Timeline agent chips that are on (empty = everyone).
    pub tl_agents: HashSet<u64>,
    /// Signature of the log bottom (working card, draft length, queue size) last frame.
    pub last_view_sig: u64,
    /// Result of the last send: an error to show inline, or the "queued" note.
    pub send_feedback: Option<SendFeedback>,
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
            tl_agents: HashSet::new(),
            send_feedback: None,
            last_view_sig: 0,
        }
    }

    pub fn toggle_kind(&mut self, k: KindFilter) {
        self.kind = if self.kind == k { KindFilter::Any } else { k };
        self.focus_req = None;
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
    item: ActivityItem,
    meta: Option<(String, u32)>,
    sender: Option<(String, u32)>,
}

/// One line of the "처리 중 / 대기" panel above the composer.
#[derive(Clone, Debug, PartialEq)]
pub struct QueueRow {
    pub running: bool,
    pub who: String,
    pub preview: String,
    pub time: String,
    /// The request to cancel (only unstarted requests from the user).
    pub cancel: Option<u64>,
}

/// The item a node is working on plus its queue, as rows. `name_of` turns node ids into names.
pub fn queue_rows(
    current: Option<&InboxItem>,
    inbox: &std::collections::VecDeque<InboxItem>,
    requests: &HashMap<u64, Request>,
    resumed: bool,
    name_of: &dyn Fn(u64) -> String,
) -> Vec<QueueRow> {
    let row = |item: &InboxItem, running: bool| match item {
        InboxItem::Request(rid) => {
            let req = requests.get(rid);
            QueueRow {
                running,
                who: match req.map(|r| r.from) {
                    Some(Party::Node(n)) => format!("{} · 요청 #{rid}", name_of(n)),
                    _ => format!("사용자 · 요청 #{rid}"),
                },
                preview: req.map(|r| preview(&r.content, 80)).unwrap_or_default(),
                time: req.map(|r| r.created_at.clone()).unwrap_or_default(),
                cancel: (!running)
                    .then_some(req)
                    .flatten()
                    .filter(|r| r.from == Party::User && r.open && r.status == RequestStatus::Open && r.pending == 0)
                    .map(|r| r.id),
            }
        }
        InboxItem::Reply { child, from, content, error } => QueueRow {
            running,
            who: format!("{} {} · 요청 #{child}", name_of(*from), if *error { "오류" } else { "답장" }),
            preview: preview(content, 80),
            time: String::new(),
            cancel: None,
        },
    };
    let mut rows: Vec<QueueRow> = current.iter().map(|i| row(i, true)).chain(inbox.iter().map(|i| row(i, false))).collect();
    // After a restart the first waiting item is already being re-run: only "중지" applies to it.
    if resumed {
        if let Some(first) = rows.iter_mut().find(|r| !r.running) {
            first.cancel = None;
        }
    }
    rows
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

/// First line of the newest tool entry: what a running node is doing right now.
pub fn last_tool_line(log: &[LogEntry]) -> Option<String> {
    log.iter()
        .rev()
        .find(|e| e.kind == LogKind::Tool)
        .map(|e| preview(e.text.lines().next().unwrap_or(""), 70))
}

/// A node's log as Markdown, oldest first. `dropped` entries fell off the retained log.
pub fn export_markdown(name: &str, exported_at: &str, log: &[LogEntry], dropped: u64) -> String {
    let mut out = format!("# {name} 활동 로그\n\n- 내보낸 시각: {exported_at}\n- 항목 수: {}\n", log.len());
    if dropped > 0 {
        out.push_str(&format!("- 한도를 넘어 앞부분 {dropped}개는 포함되지 않았어요\n"));
    }
    out.push('\n');
    for e in log {
        let (label, code) = match e.kind {
            LogKind::UserIn => ("나", false),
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

/// What the log view reads from a node, copied out while the runtime is locked.
#[derive(Default)]
struct NodeSnap {
    log: Vec<LogEntry>,
    session: Option<String>,
    run: Option<RunInfo>,
    hidden_older: usize,
    dropped: u64,
    draft: Option<LogEntry>,
    failure: Option<crate::runtime::health::FailureKind>,
    quota_retry_at_ms: Option<i64>,
    queue: Vec<QueueRow>,
    retry: Option<(u64, RequestStatus)>,
    working_tool: Option<String>,
}

/// The "작업 중" card at the bottom of a running node's log.
struct Working {
    node: u64,
    tool: String,
    elapsed_ms: Option<u64>,
}

struct FeedParams<'a> {
    /// Scroll-memory key: (graph id, node or group id).
    key: (String, u64),
    /// End position of the log(s), to notice new entries.
    total: usize,
    /// Visible entries added after a given end position.
    added: &'a dyn Fn(usize) -> usize,
    stats: ActivityStats,
    /// Older entries not rendered ("더 보기").
    hidden_older: usize,
    /// Entries the runtime dropped past its log limit.
    dropped: u64,
    run_strip: Option<AnyElement>,
    /// One-line fix for a failed node ("터미널에서 해당 CLI에 로그인해 주세요").
    failure_hint: Option<&'static str>,
    /// Scheduled automatic revival after a quota limit: `(node_id, retry_at_ms)`.
    quota_retry: Option<(u64, i64)>,
    member_chips: Option<AnyElement>,
    /// Running + queued items above the composer.
    queue_panel: Option<AnyElement>,
    queue_len: usize,
    working: Option<Working>,
    /// The last request failed or was interrupted: offer "다시 보내기" at the end of the log.
    retry: Option<(u64, RequestStatus)>,
    /// The streaming text of the turn in progress, and whose it is.
    draft: Option<(LogEntry, Option<(String, u32)>)>,
    /// The node whose log "Markdown으로 내보내기" writes.
    export_node: Option<u64>,
    session: Option<String>,
    to_label: String,
    to_color: u32,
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
        .child(div().flex_none().text_xs().text_color(rgb(FAINT)).child(counter))
        .child(
            ghost(SharedString::from(format!("{id}-search-prev")))
                .flex_none()
                .px_2()
                .child("▲")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    which(this).step(false);
                    cx.notify();
                })),
        )
        .child(
            ghost(SharedString::from(format!("{id}-search-next")))
                .flex_none()
                .px_2()
                .child("▼")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    which(this).step(true);
                    cx.notify();
                })),
        )
        .child(
            ghost(SharedString::from(format!("{id}-search-close")))
                .flex_none()
                .px_2()
                .child("×")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    which(this).open = false;
                    cx.notify();
                })),
        )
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
        .text_size(px(11.))
        .font_family("Consolas")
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

/// A running node's timing, for the log header.
#[derive(Clone, Copy)]
struct RunInfo {
    elapsed_ms: Option<u64>,
    idle_ms: u64,
}

fn is_work_kind(kind: LogKind) -> bool {
    matches!(kind, LogKind::Thinking | LogKind::Tool | LogKind::ToolResult)
}

fn is_turn_summary_system(e: &LogEntry) -> bool {
    e.kind == LogKind::System && e.text.starts_with("턴 종료 ·")
}

fn normalize_body(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

/// Transforms raw runtime log entries into UI-ready items without mutating runtime data:
/// - Visually merges duplicate `ReplyOut` entries that repeat the latest `Assistant` body
///   into a compact `ReplyDelivered` badge.
/// - Filters or groups `Thinking` / `Tool` / `ToolResult` entries according to `filter`.
pub fn prepare_activity_items(log: &[LogEntry], filter: ActivityFilter) -> (Vec<ActivityItem>, ActivityStats) {
    let mut items = Vec::new();
    let mut stats = ActivityStats::default();
    let mut last_assistant: Option<String> = None;
    let mut work_buf: Vec<LogEntry> = Vec::new();

    let flush_work = |buf: &mut Vec<LogEntry>, out: &mut Vec<ActivityItem>| {
        if buf.len() == 1 {
            out.push(ActivityItem::CompactWork(buf.remove(0)));
        } else if buf.len() >= 2 {
            let group_id = buf[0].seq;
            let entries = std::mem::take(buf);
            out.push(ActivityItem::WorkGroup { group_id, entries });
        }
    };

    for entry in log {
        if is_work_kind(entry.kind) {
            stats.work_count += 1;
            if filter == ActivityFilter::All {
                work_buf.push(entry.clone());
            }
            continue;
        }

        // Flush any buffered work entries before a non-work item.
        if filter == ActivityFilter::All {
            flush_work(&mut work_buf, &mut items);
        }

        match entry.kind {
            LogKind::UserIn | LogKind::RequestIn | LogKind::ReplyIn => {
                last_assistant = None;
                stats.chat_count += 1;
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::Assistant => {
                last_assistant = Some(normalize_body(&entry.text));
                stats.chat_count += 1;
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::ReplyOut => {
                let routed = parse_routed_message(LogKind::ReplyOut, &entry.text);
                let body = normalize_body(routed.as_ref().map(|r| r.body).unwrap_or(&entry.text));
                let is_dup = last_assistant.as_deref().is_some_and(|prev| !prev.is_empty() && prev == body);
                last_assistant = None;
                if is_dup {
                    items.push(ActivityItem::ReplyDelivered {
                        entry: entry.clone(),
                        target: routed.as_ref().map(|r| r.peer.to_string()),
                        req_id: routed.as_ref().and_then(|r| r.req_id),
                    });
                } else {
                    stats.chat_count += 1;
                    items.push(ActivityItem::Message(entry.clone()));
                }
            }
            LogKind::SendOut | LogKind::Error => {
                stats.chat_count += 1;
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::System => {
                if filter == ActivityFilter::ChatOnly && is_turn_summary_system(entry) {
                    continue;
                }
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::Thinking | LogKind::Tool | LogKind::ToolResult => unreachable!(),
        }
    }

    if filter == ActivityFilter::All {
        flush_work(&mut work_buf, &mut items);
    }

    (items, stats)
}

/// Thin strip under the filter bar while the node runs: elapsed time and the idle countdown.
fn render_run_strip(run: RunInfo, timeout_min: u32) -> AnyElement {
    let (idle_text, warn) = idle_state(run.idle_ms, timeout_min);
    let mut head = "실행 중".to_string();
    if let Some(ms) = run.elapsed_ms {
        head.push_str(&format!(" · {} 경과", fmt_span(ms)));
    }
    div()
        .flex_none()
        .px_4()
        .py_1()
        .flex()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(rgb(BORDER))
        .bg(alpha(ACCENT, 0x0c))
        .text_xs()
        .child(dot(ACCENT, 6.))
        .child(div().text_color(rgb(MUTED)).child(head))
        .child(div().flex_1())
        .child(
            div()
                .font_weight(if warn { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .text_color(rgb(if warn { AMBER } else { FAINT }))
                .child(idle_text),
        )
        .into_any_element()
}

impl GraphEditor {
    /// Parks the composer's text and images under the current selection, so another node starts
    /// with an empty composer and this one gets its draft back on return.
    pub(super) fn stash_chat_draft(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.selected else { return };
        let mid = self.active_machine.clone();
        let gid = self.active_graph_id.clone();
        let draft = ChatDraft {
            text: self.chat.read(cx).text().to_string(),
            images: std::mem::take(&mut self.pending_images),
        };
        let graph = &self.graph;
        // Drafts of deleted nodes and groups go away with them.
        self.chat_drafts.retain(|(m, g, id), _| {
            *m != mid || *g != gid || graph.node(*id).is_some() || graph.group(*id).is_some()
        });
        let exists = graph.node(sel).is_some() || graph.group(sel).is_some();
        if exists && (!draft.text.trim().is_empty() || !draft.images.is_empty()) {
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
        self.chat.update(cx, |c, cx| c.set_text(draft.text, cx));
    }

    pub(super) fn render_activity(&mut self, id: u64, cx: &mut Context<Self>) -> AnyElement {
        self.log_views.begin_frame(format!("activity:{}:{id}", self.active_graph_id));
        let key = (self.active_graph_id.clone(), id);
        let now_ms = chrono::Local::now().timestamp_millis();
        let query = self.act.search.active_query();
        let limit = self.act.limit(&key);
        let name_of = |n: u64| self.graph.node(n).map_or_else(|| format!("#{n}"), |x| x.name.clone());
        let snap = {
            let s = self.runtime.lock();
            match s.nodes.get(&id) {
                Some(st) => {
                    let mut skip = st.log.len().saturating_sub(limit);
                    // Searching reaches back to the first hit, however old.
                    if !query.is_empty()
                        && let Some(first) = st.log.iter().position(|e| e.text.to_lowercase().contains(&query))
                    {
                        skip = skip.min(first);
                    }
                    let run = (st.status == Status::Running).then(|| RunInfo {
                        elapsed_ms: st
                            .active
                            .and_then(|r| s.requests.get(&r))
                            .filter(|r| r.created_ms > 0)
                            .map(|r| (now_ms - r.created_ms).max(0) as u64),
                        idle_ms: st.idle_ms(),
                    });
                    let log = st.log[skip..].to_vec();
                    NodeSnap {
                        working_tool: run.is_some().then(|| last_tool_line(&log).unwrap_or_default()),
                        log,
                        session: st.session_id.clone(),
                        run,
                        hidden_older: skip,
                        dropped: st.dropped_entries,
                        draft: st.draft.clone(),
                        failure: (st.status == Status::Error).then_some(st.failure_kind).flatten(),
                        quota_retry_at_ms: st.quota_retry_at_ms,
                        queue: queue_rows(st.current.as_ref(), &st.inbox, &s.requests, st.resumed, &name_of),
                        retry: retryable_request(id, s.requests.values()),
                    }
                }
                None => NodeSnap::default(),
            }
        };
        let NodeSnap { log, session, run, hidden_older, dropped, draft, failure, quota_retry_at_ms, queue, retry, working_tool } = snap;
        let node_meta = self.graph.node(id).map(|n| (n.name.clone(), n.runtime.color()));
        let timeout_min = self.graph.node(id).map_or(30, |n| n.timeout_min);
        let total = log.last().map_or(0, |e| e.seq as usize + 1);
        let filter = self.activity_filter;


        let (items, stats) = prepare_activity_items(&log, filter);
        let feed: Vec<FeedItem> = items
            .into_iter()
            .map(|item| FeedItem { item, meta: node_meta.clone(), sender: None })
            .collect();

        // Who the composer sends to: the node itself, or "group → leader" for a group.
        let to_name = node_meta.as_ref().map_or_else(|| "?".to_string(), |(n, _)| n.clone());
        let to_label = match self.selected.and_then(|s| self.graph.group(s)) {
            Some(g) => format!("{} → {}", g.name, to_name),
            None => to_name,
        };
        let queue_len = queue.len();
        let queue_panel = (!queue.is_empty()).then(|| self.render_queue_panel(queue, cx));
        let working = run.zip(working_tool).map(|(r, tool)| Working { node: id, tool, elapsed_ms: r.elapsed_ms });
        let added = |prev: usize| count_visible_since(&log, prev, filter);
        let params = FeedParams {
            key,
            total,
            added: &added,
            stats,
            hidden_older,
            dropped,
            run_strip: run.map(|r| render_run_strip(r, timeout_min)),
            failure_hint: if quota_retry_at_ms.is_some() { None } else { failure.map(|f| f.hint()) },
            quota_retry: quota_retry_at_ms.map(|at| (id, at)),
            member_chips: None,
            queue_panel,
            queue_len,
            working,
            retry,
            draft: draft.map(|d| (d, node_meta.clone())),
            export_node: Some(id),
            session,
            to_label,
            to_color: node_meta.as_ref().map_or(ACCENT, |(_, c)| *c),
            empty_hint: "아래에 메시지를 보내면 이 에이전트가 일을 시작해요",
        };
        self.render_feed(params, feed, cx)
    }

    /// "처리 중 / 대기 N" above the composer: what the node works on now and what waits, with a
    /// cancel button on requests that have not started and came from the user.
    fn render_queue_panel(&self, rows: Vec<QueueRow>, cx: &mut Context<Self>) -> AnyElement {
        let waiting = rows.iter().filter(|r| !r.running).count();
        let head = if waiting > 0 { format!("처리 중 · 대기 {waiting}개") } else { "처리 중".to_string() };
        let body = rows.into_iter().enumerate().map(|(i, r)| {
            let cancel = r.cancel;
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .flex_none()
                        .w(px(34.))
                        .text_color(rgb(if r.running { ACCENT } else { FAINT }))
                        .child(if r.running { "진행" } else { "대기" }),
                )
                .child(div().flex_none().max_w(px(150.)).overflow_hidden().whitespace_nowrap().text_color(rgb(MUTED)).child(r.who))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(TEXT))
                        .child(r.preview),
                )
                .child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(r.time))
                .when_some(cancel, |d, rid| {
                    d.child(
                        ghost(("queue-cancel", i))
                            .flex_none()
                            .px_1p5()
                            .py_0p5()
                            .text_xs()
                            .text_color(rgb(RED))
                            .child("취소")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                match this.runtime.cancel_queued(rid) {
                                    Ok(()) => this.notice(format!("요청 #{rid}을(를) 취소했어요.")),
                                    Err(e) => this.notice_error(e.to_string()),
                                }
                                cx.notify();
                            })),
                    )
                })
        });
        div()
            .flex_none()
            .mx_3()
            .mt_2()
            .px_3()
            .py_1p5()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_lg()
            .bg(alpha(SURFACE, 0xcc))
            .border_1()
            .border_color(rgb(BORDER))
            .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(MUTED)).child(head))
            .children(body)
            .into_any_element()
    }

    /// The reply being written right now: a dimmed assistant card labelled "작성 중…". It uses its
    /// own cache key (`draft-<node>`), so it never collides with a log entry's `msg-<seq>`.
    fn render_draft_card(&self, entry: LogEntry, meta: Option<&(String, u32)>, cx: &mut Context<Self>) -> AnyElement {
        let (name, color) = meta.cloned().unwrap_or_else(|| ("에이전트".to_string(), ACCENT));
        let key = format!("draft-{}", self.selected.unwrap_or(0));
        let md = render_markdown(&key, &entry.text, self.copied_key.as_deref(), &self.log_views, cx);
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
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(name))
                    .child(div().text_size(px(11.)).text_color(rgb(ACCENT)).child("작성 중…")),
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
            .child(div().flex_1().min_w_0().text_xs().text_color(rgb(RED)).child(format!("요청 #{rid} {what}")))
            .child(
                ghost(("retry-req", rid))
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .text_xs()
                    .text_color(rgb(ACCENT))
                    .child("↻ 다시 보내기")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.retry_request(rid, cx))),
            )
            .into_any_element()
    }

    /// "작업 중 · {last tool} · {elapsed} [■ 중지]" at the very end of a running node's log.
    fn render_working_card(&self, w: Working, cx: &mut Context<Self>) -> AnyElement {
        let node = w.node;
        let mut text = "작업 중".to_string();
        if !w.tool.is_empty() {
            text.push_str(&format!(" · {}", w.tool));
        }
        if let Some(ms) = w.elapsed_ms {
            text.push_str(&format!(" · {}", fmt_span(ms)));
        }
        div()
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .rounded_lg()
            .bg(alpha(ACCENT, 0x12))
            .border_1()
            .border_color(alpha(ACCENT, 0x44))
            .child(dot(ACCENT, 7.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .font_family("Consolas")
                    .text_color(rgb(MUTED))
                    .child(text),
            )
            .child(
                ghost("working-stop")
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .text_xs()
                    .text_color(rgb(RED))
                    .child("■ 중지")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.runtime.stop_node(node);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    /// Writes `node`'s retained log to a Markdown file the user picks.
    pub(super) fn export_log_markdown(&mut self, node: u64, cx: &mut Context<Self>) {
        let Some(name) = self.graph.node(node).map(|n| n.name.clone()) else { return };
        // Snapshot now: the dialog can stay open while another graph or node is shown, and the
        // file must hold the log that was on screen when "내보내기" was pressed.
        let (log, dropped) = {
            let s = self.runtime.lock();
            s.nodes.get(&node).map(|st| (st.log.clone(), st.dropped_entries)).unwrap_or_default()
        };
        let markdown = export_markdown(&name, &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(), &log, dropped);
        let dir = (!self.graph.workspace.trim().is_empty())
            .then(|| std::path::PathBuf::from(&self.graph.workspace))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("{name}-log.md")));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            this.update(cx, |this, cx| {
                match std::fs::write(&path, &markdown) {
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
        match self.runtime.retry_request(rid) {
            Ok(r) if r.queued => self.notice(format!("다시 보냈어요 · 대기열 · 요청 #{}", r.request_id)),
            Ok(r) => self.notice(format!("다시 보냈어요 · 요청 #{}", r.request_id)),
            Err(e) => self.notice_error(e.to_string()),
        }
        cx.notify();
    }

    /// The group's "팀" tab: every member's chat-level activity merged by time, with a sender
    /// badge on each card and member chips (status + show/hide) on top.
    pub(super) fn render_team_feed(&mut self, gid: u64, cx: &mut Context<Self>) -> AnyElement {
        self.log_views.begin_frame(format!("team:{}:{gid}", self.active_graph_id));
        let Some(group) = self.graph.group(gid).cloned() else { return div().into_any_element() };
        let filter = self.activity_filter;
        let mut rows: Vec<((u64, String), usize, FeedItem)> = Vec::new();
        let mut summary: Vec<(u64, String, Status)> = Vec::new();
        let mut stats = ActivityStats::default();
        let mut total = 0usize;
        let mut session = None;
        {
            let s = self.runtime.lock();
            for (mi, mid) in group.members.iter().enumerate() {
                let Some(node) = self.graph.node(*mid) else { continue };
                let color = node.runtime.color();
                let st = s.nodes.get(mid);
                summary.push((*mid, node.name.clone(), st.map_or(Status::Idle, |x| x.status)));
                let Some(st) = st else { continue };
                if mi == 0 {
                    session = st.session_id.clone();
                }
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
                let (items, st_stats) = prepare_activity_items(&log, filter);
                stats.chat_count += st_stats.chat_count;
                stats.work_count += st_stats.work_count;
                for item in items {
                    let sender = Some((node.name.clone(), color));
                    rows.push((item_time_key(&item), mi, FeedItem { item, meta: sender.clone(), sender }));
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
            .children(summary.into_iter().map(|(mid, name, status)| {
                let on = !self.act.team_hidden.contains(&mid);
                chip(("team-member", mid), format!("{name} · {}", status_text(status)), on).on_click(cx.listener(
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
            stats,
            hidden_older: 0,
            dropped: 0,
            run_strip: None,
            failure_hint: None,
            quota_retry: None,
            member_chips: Some(chips),
            queue_panel: None,
            queue_len: 0,
            working: None,
            retry: None,
            draft: None,
            export_node: None,
            session,
            to_label,
            to_color: leader.map_or(ACCENT, |(_, c)| c),
            empty_hint: "멤버들이 일을 시작하면 대화가 시간순으로 모여요",
        };
        self.render_feed(params, feed, cx)
    }

    /// Everything below the sidebar header: filters, search, the card list and the composer.
    fn render_feed(&mut self, mut p: FeedParams<'_>, mut feed: Vec<FeedItem>, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.act.kind;
        feed.retain(|f| passes_kind(&f.item, kind));

        // Search: which cards contain the query, and which one is current.
        let query = self.act.search.active_query();
        self.log_views.set_highlight(&query);
        let matches: Vec<usize> = if query.is_empty() {
            Vec::new()
        } else {
            feed.iter().enumerate().filter(|(_, f)| item_contains(&f.item, &query)).map(|(i, _)| i).collect()
        };
        self.act.search.count = matches.len();
        self.act.search.current = if matches.is_empty() { 0 } else { self.act.search.current % matches.len() };
        let current_item = matches.get(self.act.search.current).copied();

        // Scrolling: follow the bottom, or jump to a search hit / a request that was clicked.
        let (near_bottom, offset_y) = scroll_position(&self.log_scroll);
        let mut action = self.log_follow.update(
            p.key.clone(),
            p.total,
            near_bottom,
            offset_y,
            self.last_log_len == 0,
            |prev| (p.added)(prev),
        );
        self.last_log_len = p.total.max(1);
        let mut jump_to: Option<usize> = None;
        if self.act.search.jump {
            self.act.search.jump = false;
            jump_to = current_item;
        }
        let focus_rid = self.act.focus_req.filter(|(node, _)| *node == p.key.1).map(|(_, rid)| rid);
        if let Some(rid) = focus_rid
            && self.act.focus_jump
        {
            self.act.focus_jump = false;
            jump_to = feed.iter().position(|f| item_req_id(&f.item) == Some(rid)).or(jump_to);
        }
        if let Some(i) = jump_to {
            self.reveal_item(&feed[i].item, &query);
        }
        if !matches.is_empty() && action == FollowAction::StickToBottom {
            action = FollowAction::None; // do not pull the reader off a search hit
        }
        // A resized bottom (working card, draft, queue panel) must not drop a reader who was following.
        let sig = u64::from(p.working.is_some())
            | ((p.draft.as_ref().map_or(0, |d| d.0.text.len()) as u64) << 1)
            | (u64::from(p.retry.is_some()) << 62)
            | ((p.queue_len as u64) << 40);
        if sig != self.act.last_view_sig {
            self.act.last_view_sig = sig;
            if near_bottom && matches.is_empty() && action == FollowAction::None {
                action = FollowAction::StickToBottom;
            }
        }
        // The "더 보기" and dropped-entries notes, when present, come before the first card.
        let lead = usize::from(p.hidden_older > 0) + usize::from(p.dropped > 0);
        match (jump_to, action) {
            (Some(i), _) => self.log_scroll.scroll_to_top_of_item(i + lead),
            (None, FollowAction::StickToBottom) => self.log_scroll.scroll_to_bottom(),
            (None, FollowAction::Restore(y)) => self.log_scroll.set_offset(point(px(0.), px(y))),
            (None, FollowAction::None) => {}
        }
        let new_count = self.log_follow.new_count;

        let filter_bar = self.render_activity_filter_bar(p.stats, p.export_node, cx);
        let search_bar = self.act.search.open.then(|| self.render_search_bar(cx));
        let log_empty = feed.is_empty();
        let rendered_items: Vec<AnyElement> = feed
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let highlighted = current_item == Some(i)
                    || (focus_rid.is_some() && item_req_id(&f.item) == focus_rid);
                let sender = f.sender;
                let el = self.render_activity_item(f.item, f.meta.as_ref(), cx);
                if sender.is_none() && !highlighted {
                    return el;
                }
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when_some(sender, |d, (name, color)| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_size(px(11.))
                                .text_color(rgb(FAINT))
                                .child(dot(color, 6.))
                                .child(name),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .rounded_xl()
                            .when(highlighted, |d| {
                                d.border_2().border_color(alpha(ACCENT, 0xcc)).bg(alpha(ACCENT, 0x10))
                            })
                            .child(el),
                    )
                    .into_any_element()
            })
            .collect();
        // The turn in progress: streaming text (own cache key, never a log seq) and the working card.
        let draft_el = p.draft.take().map(|(entry, meta)| self.render_draft_card(entry, meta.as_ref(), cx));
        let working_el = p.working.take().map(|w| self.render_working_card(w, cx));
        let retry_el = p.retry.map(|(rid, status)| self.render_retry_row(rid, status, cx));
        self.log_views.finish_frame();

        let more_key = p.key.clone();
        let log_view = div()
            .id("log")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.log_scroll)
            .px_4()
            .py_4()
            .flex()
            .flex_col()
            .gap_3()
            .when(p.dropped > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child(format!("보관 한도를 넘어 더 오래된 항목 {}개는 삭제됐어요", p.dropped)),
                )
            })
            .when(p.hidden_older > 0, |d| {
                d.child(
                    ghost("log-more")
                        .justify_center()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_xs()
                        .child(format!("이전 항목 {}개 숨김 · 더 보기", p.hidden_older))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.act.show_more(&more_key);
                            cx.notify();
                        })),
                )
            })
            .when(log_empty, |d| {
                let (title, hint) = if !query.is_empty() || kind != KindFilter::Any {
                    ("조건에 맞는 항목이 없어요", "검색어나 상단의 필터를 바꿔 보세요")
                } else if p.stats.work_count > 0 && self.activity_filter == ActivityFilter::ChatOnly {
                    ("표시할 대화 메시지가 없어요", "상단의 '전체 로그'를 누르면 도구·생각 기록을 볼 수 있어요")
                } else {
                    ("아직 활동이 없어요", p.empty_hint)
                };
                d.child(
                    div()
                        .pt_10()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1p5()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child(title))
                        .child(div().text_xs().text_color(rgb(FAINT)).child(hint)),
                )
            })
            .children(rendered_items)
            .children(draft_el)
            .children(working_el)
            .children(retry_el);

        // The "↓ N개 새 항목" button floats over the bottom of the log.
        let log_area = div()
            .flex_1()
            .min_h_0()
            .relative()
            .flex()
            .flex_col()
            .child(log_view)
            .when(new_count > 0, |d| {
                d.child(
                    div().absolute().bottom(px(10.)).left_0().right_0().flex().justify_center().child(
                        div()
                            .id("log-new-items")
                            .px_3()
                            .py_1()
                            .rounded_full()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(BG))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0xec9578)))
                            .child(format!("↓ {new_count}개 새 항목"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.log_follow.jumped_to_bottom();
                                this.log_scroll.scroll_to_bottom();
                                cx.notify();
                            })),
                    ),
                )
            });

        let failure_banner = if let Some((nid, at_ms)) = p.quota_retry {
            let eta = crate::quota::format_retry_eta(at_ms / 1000, crate::quota::now_secs());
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
                    .text_xs()
                    .text_color(rgb(AMBER))
                    .child(div().flex_1().child(format!("⏳ 한도 복구 대기 · {eta} 자동 재개")))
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
                    .text_xs()
                    .text_color(rgb(RED))
                    .child(format!("⚠ {hint}"))
            })
        };
        let composer = self.render_composer(p.session.as_deref(), p.to_label, p.to_color, cx);
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(filter_bar)
            .children(p.member_chips)
            .children(search_bar)
            .children(p.run_strip)
            .children(failure_banner)
            .child(log_area)
            .children(p.queue_panel)
            .child(composer)
            .into_any_element()
    }

    fn render_composer(
        &self,
        session: Option<&str>,
        to_label: String,
        to_color: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat_text = self.chat.read(cx).text().to_string();
        let feedback_row = self
            .selected
            .map(|sel| (self.active_graph_id.clone(), sel))
            .zip(self.act.send_feedback.as_ref())
            .filter(|(key, fb)| fb.visible(key, &chat_text))
            .map(|(_, fb)| {
                let color = if fb.error { RED } else { AMBER };
                div()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .bg(alpha(color, 0x16))
                    .border_1()
                    .border_color(alpha(color, 0x55))
                    .text_xs()
                    .line_height(relative(1.45))
                    .text_color(rgb(color))
                    .child(format!("{} {}", if fb.error { "⚠" } else { "⏳" }, fb.message))
            });
        let to_row = div()
            .flex()
            .items_center()
            .gap_1p5()
            .text_xs()
            .child(div().flex_none().text_color(rgb(FAINT)).child("To:"))
            .child(dot(to_color, 7.))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child(to_label),
            );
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
                    .child(to_row)
                    .when(!self.pending_images.is_empty(), |d| d.child(self.render_pending_images(cx)))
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
                            .child(self.chat.clone()),
                    )
                    .children(feedback_row)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .child(
                                div().min_w_0().overflow_hidden().whitespace_nowrap().child(format!(
                                    "세션 {}",
                                    session.map(|s| preview(s, 14)).unwrap_or_else(|| "새로 시작".into())
                                )),
                            )
                            .child(div().flex_1())
                            .child(
                                ghost("attach-chat-image")
                                    .flex_none()
                                    .px_2()
                                    .text_xs()
                                    .child("🖼 이미지")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_chat_images(cx))),
                            )
                            .child(
                                div()
                                    .id("send")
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
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.send_chat(cx))),
                            ),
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
            self.act.search.open = false;
        } else {
            self.act.search.open = true;
            window.focus(&self.act.search.input.focus_handle(cx));
        }
        cx.notify();
    }

    /// Ctrl+F: the timeline's search when the timeline is showing, else the log's.
    pub(super) fn find_in_log(&mut self, _: &super::FindInLog, window: &mut Window, cx: &mut Context<Self>) {
        let timeline_showing = self.selected.is_none() && self.overview_tab == OverviewTab::Timeline;
        if timeline_showing {
            window.focus(&self.act.tl_search.input.focus_handle(cx));
        } else if self.selected.is_some() && self.tab != Tab::Settings {
            self.act.search.open = true;
            window.focus(&self.act.search.input.focus_handle(cx));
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
            ActivityItem::CompactWork(e) => {
                if hit(&e.text) {
                    set_expanded(&mut self.expanded_log_items, e.seq, true, invert);
                }
            }
            ActivityItem::WorkGroup { group_id, entries } => {
                let hits: Vec<u64> = entries.iter().filter(|e| hit(&e.text)).map(|e| e.seq).collect();
                if !hits.is_empty() {
                    set_expanded(&mut self.expanded_tool_groups, *group_id, true, invert);
                    for seq in hits {
                        set_expanded(&mut self.expanded_log_items, seq, true, invert);
                    }
                }
            }
            ActivityItem::Message(_) => {}
        }
    }

    /// A clicked `req N` badge: shows that request in the timeline, highlighted.
    pub(super) fn jump_to_timeline_request(&mut self, rid: u64, cx: &mut Context<Self>) {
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
        self.act.focus_jump = true;
        self.act.kind = KindFilter::Any;
        cx.notify();
    }

    fn render_pending_images(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("pending-chat-images")
            .w_full()
            .min_w_0()
            .flex_none()
            .overflow_x_scroll()
            .pb_1()
            .flex()
            .gap_2()
            .children(self.pending_images.iter().enumerate().map(|(idx, path)| {
                let filename = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
                let remove_path = path.clone();
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_1p5()
                    .rounded_lg()
                    .bg(rgb(CODE_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        img(path.clone())
                            .id(SharedString::from(format!("pending-chat-image-{idx}")))
                            .flex_none()
                            .size(px(48.))
                            .object_fit(gpui::ObjectFit::Contain)
                            .rounded_md()
                            .with_fallback(|| {
                                div().size(px(48.)).flex().items_center().justify_center()
                                    .text_color(rgb(FAINT)).child("🖼").into_any_element()
                            }),
                    )
                    .child(
                        div().w(px(112.)).overflow_hidden().whitespace_nowrap()
                            .text_xs().text_color(rgb(MUTED)).child(filename),
                    )
                    .child(
                        ghost(("remove-chat-image", idx)).flex_none().px_1().py_0p5().child("×")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.pending_images.retain(|image| image != &remove_path);
                                cx.notify();
                            })),
                    )
            }))
            .into_any_element()
    }

    fn render_activity_filter_bar(
        &self,
        stats: ActivityStats,
        export_node: Option<u64>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let chat_label = if stats.chat_count > 0 {
            format!("대화만 · {}", stats.chat_count)
        } else {
            "대화만".to_string()
        };
        let all_label = if stats.work_count > 0 {
            format!("전체 로그 · 도구·생각 {}", stats.work_count)
        } else {
            "전체 로그".to_string()
        };
        let show_expand_toggle = self.activity_filter == ActivityFilter::All && stats.work_count > 0;
        let kind = self.act.kind;

        div()
            .flex_none()
            .px_4()
            .py_2()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_1p5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(
                chip("act-chat", chat_label, self.activity_filter == ActivityFilter::ChatOnly).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.activity_filter = ActivityFilter::ChatOnly;
                        cx.notify();
                    }),
                ),
            )
            .child(
                chip("act-all", all_label, self.activity_filter == ActivityFilter::All).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.activity_filter = ActivityFilter::All;
                        cx.notify();
                    }),
                ),
            )
            .child(chip("act-errors", "오류만", kind == KindFilter::Errors).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    this.act.toggle_kind(KindFilter::Errors);
                    cx.notify();
                },
            )))
            .child(chip("act-peers", "에이전트 간 메시지", kind == KindFilter::Peers).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    this.act.toggle_kind(KindFilter::Peers);
                    cx.notify();
                },
            )))
            .child(div().flex_1())
            .when(show_expand_toggle, |d| {
                let label = if self.expand_all_tools { "도구·생각 접기" } else { "도구·생각 펼치기" };
                d.child(chip("act-expand-tools", label, self.expand_all_tools).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.expand_all_tools = !this.expand_all_tools;
                        this.expanded_log_items.clear();
                        this.expanded_tool_groups.clear();
                        cx.notify();
                    },
                )))
            })
            .when_some(export_node, |d, node| {
                d.child(chip("act-export", "⤓ Markdown", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| this.export_log_markdown(node, cx),
                )))
            })
            .child(chip("act-search", "🔍 찾기 Ctrl+F", self.act.search.open).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.toggle_log_search(window, cx),
            )))
    }

    fn render_activity_item(
        &self,
        item: ActivityItem,
        node_meta: Option<&(String, u32)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match item {
            ActivityItem::ReplyDelivered { entry, target, req_id } => {
                self.render_reply_delivered_badge(entry, target, req_id, cx)
            }
            ActivityItem::CompactWork(entry) => self.render_compact_work_row(entry, cx),
            ActivityItem::WorkGroup { group_id, entries } => self.render_work_group(group_id, entries, cx),
            ActivityItem::Message(entry) => self.render_message_card(entry, node_meta, cx),
        }
    }

    fn render_reply_delivered_badge(
        &self,
        entry: LogEntry,
        target: Option<String>,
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
        let body = parse_routed_message(LogKind::ReplyOut, &entry.text)
            .map(|r| r.body.to_string())
            .unwrap_or_else(|| entry.text.clone());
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
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(GREEN)).child(label))
                    .when_some(req_id, |d, rid| d.child(req_badge(("req-jump", seq), rid, cx)))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time.clone()))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(FAINT))
                            .child(if expanded { "▾" } else { "▸" }),
                    ),
            )
            .when(expanded, |d| {
                let md = render_markdown(&copy_key, &body, self.copied_key.as_deref(), &self.log_views, cx);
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
                                .child(div().text_xs().text_color(rgb(MUTED)).child("전송된 답장 전문"))
                                .child(
                                    copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(key_clone.clone(), copy_payload.clone(), cx);
                                        }),
                                    ),
                                ),
                        )
                        .child(md),
                )
            })
            .into_any_element()
    }

    fn render_work_group(&self, group_id: u64, entries: Vec<LogEntry>, cx: &mut Context<Self>) -> AnyElement {
        let toggled = self.expanded_tool_groups.contains(&group_id);
        let expanded = if self.expand_all_tools { !toggled } else { toggled };

        let mut think_n = 0usize;
        let mut tool_n = 0usize;
        let mut res_n = 0usize;
        let mut last_tool_preview = String::new();
        for e in &entries {
            match e.kind {
                LogKind::Thinking => think_n += 1,
                LogKind::Tool => {
                    tool_n += 1;
                    last_tool_preview = preview(&e.text, 44);
                }
                LogKind::ToolResult => res_n += 1,
                _ => {}
            }
        }
        let mut parts = Vec::new();
        if tool_n > 0 {
            parts.push(format!("도구 {tool_n}"));
        }
        if res_n > 0 {
            parts.push(format!("결과 {res_n}"));
        }
        if think_n > 0 {
            parts.push(format!("생각 {think_n}"));
        }
        let summary = format!("작업 과정 · {}", parts.join(" · "));
        let time = entries.last().map(|e| e.time.clone()).unwrap_or_default();

        let rows: Vec<AnyElement> = if expanded {
            entries.into_iter().map(|e| self.render_compact_work_row(e, cx)).collect()
        } else {
            Vec::new()
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .id(("work-grp", group_id))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .rounded_lg()
                    .bg(alpha(SURFACE, 0xcc))
                    .border_1()
                    .border_color(if expanded { rgb(BORDER_STRONG) } else { rgb(BORDER) })
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_tool_groups.remove(&group_id) {
                            this.expanded_tool_groups.insert(group_id);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(AMBER))
                            .child(if expanded { "▾" } else { "▸" }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(MUTED))
                            .child(summary),
                    )
                    .when(!expanded && !last_tool_preview.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_family("Consolas")
                                .text_color(rgb(FAINT))
                                .child(format!("— {last_tool_preview}")),
                        )
                    })
                    .when(expanded || last_tool_preview.is_empty(), |d| d.child(div().flex_1()))
                    .child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(time)),
            )
            .when(expanded, |d| {
                d.child(
                    div()
                        .ml_2()
                        .pl_2p5()
                        .border_l_2()
                        .border_color(rgb(BORDER_STRONG))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows),
                )
            })
            .into_any_element()
    }

    fn render_compact_work_row(&self, entry: LogEntry, cx: &mut Context<Self>) -> AnyElement {
        let seq = entry.seq;
        let toggled = self.expanded_log_items.contains(&seq);
        let expanded = if self.expand_all_tools { !toggled } else { toggled };

        let (icon, badge_label, accent_color, is_mono) = match entry.kind {
            LogKind::Thinking => ("💭", "생각", AMBER, false),
            LogKind::Tool => ("⚙", "도구", BLUE, true),
            LogKind::ToolResult => ("↳", "결과", MUTED, true),
            _ => ("•", "로그", FAINT, false),
        };

        let line_preview = preview(&entry.text, 76);
        let copy_key = format!("work-{seq}");
        let is_copied = self.copied_key.as_deref() == Some(copy_key.as_str());
        let raw_text = entry.text.clone();
        let key_clone = copy_key.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .id(("work-row", seq))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .bg(if expanded { rgb(SURFACE) } else { alpha(SURFACE, 0x88) })
                    .border_1()
                    .border_color(if expanded { rgb(BORDER_STRONG) } else { alpha(BORDER, 0x99) })
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_log_items.remove(&seq) {
                            this.expanded_log_items.insert(seq);
                        }
                        cx.notify();
                    }))
                    .child(div().flex_none().text_xs().text_color(rgb(accent_color)).child(icon))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(accent_color))
                            .child(badge_label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .when(is_mono, |d| d.font_family("Consolas"))
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(line_preview),
                    )
                    .child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(rgb(FAINT))
                            .child(if expanded { "▾" } else { "▸" }),
                    ),
            )
            .when(expanded, |d| {
                d.child(
                    div()
                        .ml_3()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(CODE_BG))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(format!("{badge_label} 전문")))
                                .child(
                                    copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(key_clone.clone(), raw_text.clone(), cx);
                                        }),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .when(is_mono, |d| d.font_family("Consolas"))
                                .when(entry.kind == LogKind::Thinking, |d| d.italic())
                                .text_xs()
                                .line_height(relative(1.55))
                                .text_color(rgb(MUTED))
                                .child(if is_mono {
                                    self.log_views.plain(&copy_key, &entry.text, cx).into_any_element()
                                } else {
                                    render_markdown(&copy_key, &entry.text, self.copied_key.as_deref(), &self.log_views, cx)
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_message_card(
        &self,
        entry: LogEntry,
        node_meta: Option<&(String, u32)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let seq = entry.seq;
        let copy_key = format!("msg-{seq}");
        let is_copied = self.copied_key.as_deref() == Some(copy_key.as_str());
        let raw_text = entry.text.clone();
        let key_for_copy = copy_key.clone();

        match entry.kind {
            LogKind::UserIn => div()
                .w_full()
                .flex()
                .flex_col()
                .items_end()
                .child(
                    div()
                        .max_w(relative(0.88))
                        .min_w(px(140.))
                        .px_3p5()
                        .py_2p5()
                        .rounded_xl()
                        .bg(rgb(USER_BUBBLE_BG))
                        .border_1()
                        .border_color(alpha(ACCENT, 0x66))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(ACCENT))
                                        .child("나"),
                                )
                                .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time))
                                .child(div().flex_1())
                                .child(
                                    copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(key_for_copy.clone(), raw_text.clone(), cx);
                                        }),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .line_height(relative(1.55))
                                .text_color(rgb(TEXT))
                                .child(render_markdown(&copy_key, &entry.text, self.copied_key.as_deref(), &self.log_views, cx)),
                        ),
                )
                .into_any_element(),

            LogKind::Assistant => {
                let (agent_name, agent_color) = node_meta
                    .map(|(n, c)| (n.clone(), *c))
                    .unwrap_or_else(|| ("에이전트".to_string(), ACCENT));
                let md = render_markdown(&copy_key, &entry.text, self.copied_key.as_deref(), &self.log_views, cx);
                div()
                    .w_full()
                    .px_4()
                    .py_3()
                    .rounded_xl()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER))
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
                            .child(dot(agent_color, 7.5))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(agent_name),
                            )
                            .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time))
                            .child(div().flex_1())
                            .child(
                                copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.copy_text(key_for_copy.clone(), raw_text.clone(), cx);
                                    }),
                                ),
                            ),
                    )
                    .child(md)
                    .into_any_element()
            }

            LogKind::RequestIn | LogKind::ReplyIn | LogKind::SendOut | LogKind::ReplyOut | LogKind::Error => {
                let (label, icon, color) = match entry.kind {
                    LogKind::RequestIn => ("요청 받음", "←", PURPLE),
                    LogKind::ReplyIn => ("답장 받음", "←", GREEN),
                    LogKind::SendOut => ("요청 보냄", "→", PURPLE),
                    LogKind::ReplyOut => ("답장 보냄", "→", GREEN),
                    _ => ("오류", "!", RED),
                };

                let routed = parse_routed_message(entry.kind, &entry.text);
                let peer_name = routed.as_ref().map(|r| r.peer.to_string());
                let req_id = routed.as_ref().and_then(|r| r.req_id);
                let body_str = routed.as_ref().map(|r| r.body).unwrap_or(&entry.text);
                let body_el = if entry.kind == LogKind::Error {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_sm()
                        .line_height(relative(1.55))
                        .text_color(rgb(TEXT))
                        .child(self.log_views.plain(&copy_key, body_str, cx))
                        .into_any_element()
                } else {
                    render_markdown(&copy_key, body_str, self.copied_key.as_deref(), &self.log_views, cx)
                };
                let copy_payload = body_str.to_string();

                div()
                    .w_full()
                    .px_3p5()
                    .py_3()
                    .rounded_xl()
                    .bg(alpha(color, 0x12))
                    .border_1()
                    .border_color(alpha(color, 0x48))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pb_1p5()
                            .border_b_1()
                            .border_color(alpha(color, 0x2a))
                            .child(
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(alpha(color, 0x24))
                                    .text_xs()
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
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(TEXT))
                                        .child(name),
                                )
                            })
                            .when_some(req_id, |d, rid| d.child(req_badge(("req-jump", seq), rid, cx)))
                            .child(div().flex_1())
                            .child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time))
                            .child(
                                copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.copy_text(key_for_copy.clone(), copy_payload.clone(), cx);
                                    }),
                                ),
                            ),
                    )
                    .child(body_el)
                    .into_any_element()
            }

            LogKind::System => div()
                .w_full()
                .py_0p5()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(alpha(SURFACE, 0xcc))
                        .border_1()
                        .border_color(alpha(BORDER, 0x88))
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child(self.log_views.plain(&copy_key, &format!("{} · {}", entry.text, entry.time), cx)),
                )
                .into_any_element(),

            LogKind::Thinking | LogKind::Tool | LogKind::ToolResult => {
                self.render_compact_work_row(entry, cx)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(seq: u64, kind: LogKind, text: &str) -> LogEntry {
        LogEntry { time: "12:00:00".into(), ms: 0, kind, text: text.into(), seq }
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
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All);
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
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All);
        assert_eq!(items.len(), 2);
        assert_eq!(stats.chat_count, 2);
        assert!(matches!(&items[1], ActivityItem::Message(e) if e.kind == LogKind::ReplyOut));
    }

    #[test]
    fn groups_consecutive_work_items_and_filters_in_chat_only_mode() {
        let log = vec![
            mk(1, LogKind::UserIn, "코드 확인"),
            mk(2, LogKind::Thinking, "생각 1"),
            mk(3, LogKind::Tool, "read_file src/main.rs"),
            mk(4, LogKind::ToolResult, "ok"),
            mk(5, LogKind::Assistant, "확인 완료"),
            mk(6, LogKind::Tool, "single tool"),
            mk(7, LogKind::System, "턴 종료 · 입력 20 / 출력 10 토큰"),
        ];

        let (all_items, stats) = prepare_activity_items(&log, ActivityFilter::All);
        assert_eq!(stats.work_count, 4);
        assert_eq!(all_items.len(), 5);
        assert!(matches!(&all_items[1], ActivityItem::WorkGroup { group_id: 2, entries } if entries.len() == 3));
        assert!(matches!(&all_items[3], ActivityItem::CompactWork(e) if e.seq == 6));

        let (chat_items, _) = prepare_activity_items(&log, ActivityFilter::ChatOnly);
        assert_eq!(chat_items.len(), 2);
        assert!(matches!(&chat_items[0], ActivityItem::Message(e) if e.kind == LogKind::UserIn));
        assert!(matches!(&chat_items[1], ActivityItem::Message(e) if e.kind == LogKind::Assistant));
    }

    #[test]
    fn near_bottom_detection_has_a_tolerance_and_handles_short_logs() {
        assert!(is_near_bottom(0.0, 0.0, 32.0)); // nothing to scroll
        assert!(is_near_bottom(-500.0, 500.0, 32.0)); // exactly at the end
        assert!(is_near_bottom(-470.0, 500.0, 32.0)); // within 32 px
        assert!(!is_near_bottom(-400.0, 500.0, 32.0)); // reading above
        assert!(!is_near_bottom(0.0, 500.0, 32.0)); // at the top
    }

    #[test]
    fn follow_sticks_only_when_at_bottom_and_counts_unseen_entries() {
        let key = ("g".to_string(), 1u64);
        let mut f = LogFollow::default();
        // First look at a node: go to the bottom.
        assert_eq!(f.update(key.clone(), 5, true, 0.0, false, |_| 0), FollowAction::StickToBottom);
        // New entries while at the bottom: keep following, nothing to count.
        assert_eq!(f.update(key.clone(), 7, true, -100.0, false, |_| 2), FollowAction::StickToBottom);
        assert_eq!(f.new_count, 0);
        // Reader scrolls up: the view stays put and the counter grows.
        assert_eq!(f.update(key.clone(), 9, false, -40.0, false, |prev| 9 - prev), FollowAction::None);
        assert_eq!(f.new_count, 2);
        assert_eq!(f.update(key.clone(), 10, false, -40.0, false, |prev| 10 - prev), FollowAction::None);
        assert_eq!(f.new_count, 3);
        // Nothing new: counter stays.
        assert_eq!(f.update(key.clone(), 10, false, -40.0, false, |_| 0), FollowAction::None);
        assert_eq!(f.new_count, 3);
        // Back at the bottom: counter clears.
        assert_eq!(f.update(key.clone(), 10, true, -300.0, false, |_| 0), FollowAction::None);
        assert_eq!(f.new_count, 0);
        // A cleared log goes back to the bottom.
        assert_eq!(f.update(key, 0, false, -300.0, true, |_| 0), FollowAction::StickToBottom);
    }

    #[test]
    fn follow_remembers_each_nodes_scroll_position() {
        let a = ("g".to_string(), 1u64);
        let b = ("g".to_string(), 2u64);
        let mut f = LogFollow::default();
        f.update(a.clone(), 5, true, 0.0, false, |_| 0);
        // Leave A while reading 120 px down; B has no history, so it starts at the bottom.
        assert_eq!(f.update(b.clone(), 3, false, -120.0, false, |_| 0), FollowAction::StickToBottom);
        // Leave B at its bottom, come back to A: its position is restored.
        assert_eq!(f.update(a.clone(), 5, true, -50.0, false, |_| 0), FollowAction::Restore(-120.0));
        // A was left at the bottom this time, so it is forgotten.
        assert_eq!(f.update(b, 3, true, -80.0, false, |_| 0), FollowAction::StickToBottom);
        assert_eq!(f.update(a, 5, true, 0.0, false, |_| 0), FollowAction::StickToBottom);
    }

    #[test]
    fn counts_only_entries_the_filter_would_show() {
        let log = vec![
            mk(1, LogKind::UserIn, "a"),
            mk(2, LogKind::Tool, "t"),
            mk(3, LogKind::System, "턴 종료 · 입력 1 / 출력 1 토큰"),
            mk(4, LogKind::Assistant, "b"),
        ];
        assert_eq!(count_visible_since(&log, 2, ActivityFilter::All), 3);
        assert_eq!(count_visible_since(&log, 2, ActivityFilter::ChatOnly), 1);
        assert_eq!(count_visible_since(&log, 5, ActivityFilter::All), 0);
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
        prepare_activity_items(&log, ActivityFilter::All).0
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
        let err = SendFeedback { key: key.clone(), error: true, message: "x".into(), text: "안녕".into() };
        assert!(err.visible(&key, "안녕"));
        assert!(!err.visible(&key, "안녕!")); // typing dismisses it
        assert!(!err.visible(&("g".to_string(), 4), "안녕")); // another node
        let queued = SendFeedback { key: key.clone(), error: false, message: "q".into(), text: String::new() };
        assert!(queued.visible(&key, ""));
    }

    fn req(id: u64, from: Party, to: u64, status: RequestStatus, open: bool, content: &str) -> Request {
        Request { id, from, to, status, open, content: content.into(), created_at: "12:00:00".into(), ..Default::default() }
    }

    #[test]
    fn queue_rows_list_running_then_waiting_and_only_user_requests_cancel() {
        let mut reqs = HashMap::new();
        reqs.insert(1, req(1, Party::User, 5, RequestStatus::Open, true, "지금 하는 일"));
        reqs.insert(2, req(2, Party::User, 5, RequestStatus::Open, true, "다음 일"));
        reqs.insert(3, req(3, Party::Node(9), 5, RequestStatus::Open, true, "동료의 요청"));
        let inbox = std::collections::VecDeque::from(vec![
            InboxItem::Request(2),
            InboxItem::Request(3),
            InboxItem::Reply { child: 7, from: 9, content: "끝났어요".into(), error: false },
        ]);
        let rows = queue_rows(Some(&InboxItem::Request(1)), &inbox, &reqs, false, &|n| format!("n{n}"));
        // A request that waits for child replies, or the first item after a restart, cannot be cancelled.
        reqs.get_mut(&2).unwrap().pending = 1;
        let blocked = queue_rows(Some(&InboxItem::Request(1)), &inbox, &reqs, false, &|n| format!("n{n}"));
        assert_eq!(blocked[1].cancel, None);
        reqs.get_mut(&2).unwrap().pending = 0;
        let resumed = queue_rows(None, &inbox, &reqs, true, &|n| format!("n{n}"));
        assert_eq!(resumed[0].cancel, None);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].running && rows[0].cancel.is_none()); // started: use stop instead
        assert_eq!(rows[1].cancel, Some(2));
        assert_eq!(rows[2].cancel, None); // a peer's request is not the user's to cancel
        assert_eq!(rows[2].who, "n9 · 요청 #3");
        assert!(rows[3].who.contains("답장") && rows[3].cancel.is_none());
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
    fn working_card_shows_the_newest_tool_line() {
        let log = vec![mk(1, LogKind::Tool, "Read a.rs"), mk(2, LogKind::ToolResult, "ok"), mk(3, LogKind::Tool, "$ cargo build\nmore")];
        assert_eq!(last_tool_line(&log).as_deref(), Some("$ cargo build"));
        assert_eq!(last_tool_line(&log[..0]), None);
    }

    #[test]
    fn markdown_export_keeps_order_and_fences_tool_output() {
        let log = vec![
            mk(1, LogKind::UserIn, "질문"),
            mk(2, LogKind::Tool, "$ echo ```hi```"),
            mk(3, LogKind::Assistant, "답변"),
        ];
        let md = export_markdown("lead", "2026-01-01 00:00:00", &log, 12);
        let (q, t, a) = (md.find("질문").unwrap(), md.find("echo").unwrap(), md.find("답변").unwrap());
        assert!(q < t && t < a);
        assert!(md.starts_with("# lead 활동 로그"));
        assert!(md.contains("12개는 포함되지 않았어요"));
        assert!(md.contains("````\n$ echo ```hi```\n````")); // fence longer than the backticks inside
        assert!(!export_markdown("lead", "t", &log, 0).contains("포함되지 않았어요"));
    }

    #[test]
    fn team_feed_orders_by_epoch_ms_then_clock_time() {
        let at = |ms: u64, time: &str| {
            ActivityItem::Message(LogEntry { time: time.into(), kind: LogKind::Assistant, text: String::new(), seq: 1, ms })
        };
        // 23:59 on day 1 (ms 100) comes before 00:01 on day 2 (ms 200) even though its label is "later".
        assert!(item_time_key(&at(100, "23:59:00")) < item_time_key(&at(200, "00:01:00")));
        // Legacy entries (ms 0) sort before timed ones and among themselves by label.
        assert!(item_time_key(&at(0, "23:00:00")) < item_time_key(&at(50, "00:00:01")));
        assert!(item_time_key(&at(0, "10:00:00")) < item_time_key(&at(0, "10:00:05")));
    }
}
