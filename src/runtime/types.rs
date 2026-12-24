//! Public data types and per-node runtime state.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

pub type ReqId = u64;

/// A message accepted by the backend before the scheduler starts its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageReceipt {
    pub request_id: ReqId,
    pub queued: bool,
}

/// Log entries kept in memory; a backend's log files hold the rest.
pub const MAX_LOG_ENTRIES: usize = 2000;
/// Unread notices a node keeps; past this the oldest go (the log still has them).
pub(super) const MAX_NOTICES: usize = 50;
const LOG_TRIM_BATCH: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Party {
    #[default]
    User,
    Node(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Running,
    Waiting,
    Error,
    Archived,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Idle => "idle",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Error => "error",
            Status::Archived => "archived",
        }
    }
}

/// Why a running turn was interrupted. Only execution limits leave the node in Error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillReason {
    Stopped,
    Timeout,
    #[allow(dead_code)] // Used by the upcoming per-turn wall-clock limit.
    WallClock,
    #[allow(dead_code)] // Used by the upcoming child-reply deadline.
    Deadline,
    Suspended,
    /// The user's words join the request (`지금 전하기`, docs/steer-spec.md): the same request goes
    /// on in a new turn. Not an error.
    Steer,
}

impl KillReason {
    pub fn message(self) -> &'static str {
        match self {
            Self::Stopped => "사용자가 중지했어요",
            Self::Timeout => "응답 없음으로 시간 초과됐어요",
            Self::WallClock => "최대 턴 실행 시간을 초과했어요",
            Self::Deadline => "요청 응답 기한을 초과했어요",
            Self::Suspended => "백엔드 종료로 작업을 일시 중단했어요",
            Self::Steer => "덧붙인 말을 전하려고 멈췄어요",
        }
    }

    pub fn sets_error(self) -> bool {
        matches!(self, Self::Timeout | Self::WallClock)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RequestStatus {
    #[default]
    Open,
    Answered,
    Error,
    Interrupted,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub has_usage: bool,
    pub has_cost: bool,
}

impl Usage {
    pub(super) fn add(&mut self, input: u64, output: u64, cost: Option<f64>) {
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output);
        self.has_usage = true;
        if let Some(c) = cost.filter(|c| c.is_finite() && *c >= 0.0) {
            self.cost_usd += c;
            self.has_cost = true;
        }
    }

    /// Adds what another part of the work used.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub(super) fn merge(&mut self, other: &Usage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cost_usd += other.cost_usd;
        self.has_usage |= other.has_usage;
        self.has_cost |= other.has_cost;
    }
}

/// Last cumulative Claude cost for one session; `None` means an unmeasured starting point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClaudeCostBaseline {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogKind {
    UserIn,
    RequestIn,
    ReplyIn,
    Assistant,
    Thinking,
    Tool,
    ToolResult,
    SendOut,
    ReplyOut,
    #[default]
    System,
    Error,
}

/// Starts the text of a `ToolResult` whose call failed.
pub const TOOL_FAILED: &str = "실패: ";

/// The text of a failed `ToolResult` that came without output.
pub(crate) const NO_OUTPUT: &str = "(출력 없음)";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LogEntry {
    pub time: String,
    /// Epoch milliseconds for merging logs across nodes; 0 in legacy saved logs.
    #[serde(default)]
    pub ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_time: Option<String>,
    pub kind: LogKind,
    pub text: String,
    /// Position in the node's log, unique per node; the UI keys its views on it.
    #[serde(default)]
    pub seq: u64,
    /// The request a sent or received message belongs to. This and the fields below are absent
    /// in logs saved before they existed; the text then carries the same facts for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_id: Option<ReqId>,
    /// Who a message went to or came from, as the text names them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Ties a tool's result to its call: the CLI's own id, on both entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// What a tool call is for, in the agent's own words (Claude describes its commands).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The turn (the node's `turn_seq`) this entry was written in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    /// The request the turn works on, on the lines that open and close it (reply-rules spec
    /// 5.2): in a turn of replies the ids of the lines are the children's, so this tells which
    /// request a `reply_message` of that turn answers as the turn's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_req: Option<ReqId>,
    /// What the turn used, on its closing summary line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// The whole of what a short line stands for, shown when the line is opened (an agent's
    /// instructions before and after a graph edit). Not in the text: `peek_log` and older
    /// editors show the short line only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// The graph edit (`edit_graph`) this line records, by its number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_edit: Option<u64>,
    /// Which record line of that graph edit this is. Absent from older backends and logs: the
    /// editor then tells them apart by their words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_edit_kind: Option<GraphEditLine>,
    /// The user's words that joined the request `turn_req` while its agent worked on it
    /// (docs/steer-spec.md 3). `turn_id` is the turn that reads them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub joined: bool,
}

/// The record lines of an agent's graph edit (`docs/graph-edit-mcp-spec.md` 6.2, 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphEditLine {
    /// On the agent that made the edit: `그래프 편집 · …`.
    Caller,
    /// On an agent the edit changed: `head가 지시사항을 바꿨어요`.
    Changed,
    /// On the caller, when the user undid the edit.
    Undone,
    /// A kind from a newer backend: read by the line's words, as without a kind.
    #[serde(other)]
    Other,
}

impl LogEntry {
    /// Whether this is the message `text` sent at `ms`: the entry and its request are made
    /// together, a moment apart at most.
    pub fn sent_at(&self, text: &str, ms: i64) -> bool {
        !self.joined && self.text == text && (self.ms as i64 - ms).abs() <= 1000
    }
}

/// A waiting message that was edited is logged again under the same request. Takes the earlier
/// texts out of `log`: no agent received them, so nothing that shows a log may show them. Logs are
/// append-only in files and on the way to clients, hence at every place that puts one together.
pub fn drop_superseded(log: &mut Vec<LogEntry>) {
    let sent = |e: &LogEntry| e.req_id.filter(|_| e.kind == LogKind::UserIn);
    let newest: HashMap<ReqId, u64> = log.iter().filter_map(|e| Some((sent(e)?, e.seq))).collect();
    log.retain(|e| sent(e).is_none_or(|rid| newest[&rid] == e.seq));
}

/// The structured part of a [`LogEntry`]. `turn_id` is filled in while a turn runs.
#[derive(Clone, Debug, Default)]
pub(super) struct LogMeta {
    pub sent_time: Option<String>,
    pub req_id: Option<ReqId>,
    pub peer: Option<String>,
    pub tool_name: Option<String>,
    pub call_id: Option<String>,
    pub note: Option<String>,
    pub turn_id: Option<u64>,
    pub turn_req: Option<ReqId>,
    pub usage: Option<Usage>,
    pub details: Option<String>,
    pub graph_edit: Option<u64>,
    pub graph_edit_kind: Option<GraphEditLine>,
    pub joined: bool,
}

impl LogMeta {
    pub(super) fn message(req_id: ReqId, peer: impl Into<String>) -> Self {
        Self { req_id: Some(req_id), peer: Some(peer.into()), ..Self::default() }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub id: ReqId,
    pub from: Party,
    pub to: u64,
    pub content: String,
    /// The request the sender was handling when it sent this one.
    pub parent: Option<ReqId>,
    /// Children of this request that haven't been answered yet.
    pub pending: usize,
    pub open: bool,
    pub status: RequestStatus,
    pub reply: Option<String>,
    pub created_at: String,
    pub created_ms: i64,
    #[serde(default)]
    pub started_ms: Option<i64>,
    /// Only mirrors of older backends use the legacy waiting heuristic.
    #[serde(skip)]
    pub started_ms_missing: bool,
    pub finished_ms: Option<i64>,
    pub late_replies: u32,
    /// How long the current wait for children's replies has lasted (ms), counted only while not
    /// paused; `limits.max_wait_min` is checked against it.
    pub waited_ms: u64,
    /// What the turns that worked on this request used, without the requests it led to (see
    /// `subtree_usage`). A usage reset doesn't clear it.
    pub usage: Usage,
    /// Unix epoch milliseconds when the sender was told that a usage limit holds this request
    /// back (a status notice, or a warning when it was sent). Once per limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_notice_ms: Option<i64>,
    /// It waits for nothing any more (its requests were cancelled), yet no turn of its agent would
    /// answer it: it is queued again for a short turn asking its agent to finish it, not to read
    /// the request anew. Cleared when it sends another request for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub finish_due: bool,
    /// A question asked with `ask` (docs/ask-user-spec.md 2.1): to the user (`to` 0) or to whoever
    /// sent the request its agent was handling. The request stays an ordinary request otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<Ask>,
    /// The user passed this waiting message on to the request its agent worked on
    /// (docs/steer-spec.md 3): closed as `Cancelled`, with no answer of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joined_into: Option<ReqId>,
    /// The user's words that joined this request while its agent worked on it, oldest first
    /// (steer spec 3). Sending it again takes them along.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    /// The user's words that came too late to join a request (steer spec 3, 5): the log has them
    /// already, where they were passed on, so this request writes no message line of its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub words_logged: bool,
    /// What its sender called it in `send_message` or `post_group`, for the user's screens
    /// (docs/phone-screens-spec.md 2.1): the agent it goes to isn't told. Never of the user's own
    /// request. Read it with [`super::title_of`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Chosen once from its texts, as that takes long; on no disk and in no answer.
    #[serde(skip)]
    pub kept: KeptLines,
}

/// Lines made of a request's texts (phone-screens spec 2): dropped when `content` changes.
#[derive(Clone, Debug, Default)]
pub struct KeptLines {
    pub(super) title: std::sync::OnceLock<Option<String>>,
    pub(super) first: std::sync::OnceLock<Option<String>>,
}

impl Request {
    /// A question to the user: only the backend's API closes it, never an agent.
    pub fn is_user_question(&self) -> bool {
        self.ask.as_ref().is_some_and(|a| a.to_user)
    }

    /// A reply the inbox lists (ask-user spec 3, 4.5): an answer to a request of the user, or a
    /// question closed with its default. Pruning keeps the newest of them by the same rule.
    pub fn is_inbox_reply(&self) -> bool {
        !self.open
            && ((self.from == Party::User && self.status == RequestStatus::Answered)
                || (matches!(self.from, Party::Node(_))
                    && matches!(self.ask.as_ref().and_then(|a| a.outcome.as_ref()), Some(AskOutcome::Default))))
    }

    /// Whether this went to the user: a question to the user, or a request to 0 that an older
    /// backend saved without its `ask`, in a graph with no agent 0 (ask-user spec 2.1, 6).
    pub fn went_to_user(&self, graph: &crate::model::Graph) -> bool {
        self.is_user_question() || (self.to == 0 && self.ask.is_none() && graph.node(0).is_none())
    }

    /// A question its agent waits for (no default to go on with).
    pub fn is_blocking_question(&self) -> bool {
        self.ask.as_ref().is_some_and(|a| a.default.is_none())
    }
}

/// What `ask` asked (docs/ask-user-spec.md 1.1, 2.1).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ask {
    /// Asked with `to: "user"` (or of the user as the sender of the request): `to` is 0.
    pub to_user: bool,
    pub question: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub context: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommend: Option<String>,
    /// What the agent goes on with until an answer comes: a default question, which doesn't block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// How it was closed; `None` while it is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<AskOutcome>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskOption {
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// How a question was closed (docs/ask-user-spec.md 2.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AskOutcome {
    /// The chosen label and the words written, either or both.
    Answered {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Written in the agent's chat rather than answered on the question.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        chat: bool,
    },
    /// "알아서 해 주세요".
    Delegated,
    /// The request ended while the agent went on with its default.
    Default,
    /// The agent took it back (`withdraw_questions`).
    Withdrawn,
    /// Closed with its request: stopped, failed, cancelled, expired, archived, deleted.
    Closed {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum InboxItem {
    Request(ReqId),
    /// An answer (or failure) for a request this node sent. With `notice`, only news about it:
    /// a usage limit holds it back. The request stays open and its parent keeps waiting.
    Reply {
        child: ReqId,
        from: u64,
        content: String,
        error: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        notice: bool,
    },
    /// Replies to requests sent while handling one parent request, taken in a single turn. Only
    /// made when a turn starts (and kept for its retry): saved files and the wire carry the
    /// separate replies (see [`InboxItem::flat`]), so older versions can read both.
    Replies(Vec<ReplyItem>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplyItem {
    pub child: ReqId,
    pub from: u64,
    pub content: String,
    pub error: bool,
    /// A status notice (see [`InboxItem::Reply`]); a batch holds notices only, or none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notice: bool,
}

impl InboxItem {
    /// The replies this item carries (none for a request).
    pub fn replies(&self) -> Vec<ReplyItem> {
        match self {
            Self::Request(_) => Vec::new(),
            Self::Reply { child, from, content, error, notice } => {
                vec![ReplyItem { child: *child, from: *from, content: content.clone(), error: *error, notice: *notice }]
            }
            Self::Replies(all) => all.clone(),
        }
    }

    /// The first request whose reply this is; every reply of a batch has the same parent.
    pub fn reply_child(&self) -> Option<ReqId> {
        match self {
            Self::Request(_) => None,
            Self::Reply { child, .. } => Some(*child),
            Self::Replies(all) => all.first().map(|r| r.child),
        }
    }

    /// A status notice about a request held back by a usage limit, not a reply.
    pub fn is_notice(&self) -> bool {
        match self {
            Self::Request(_) => false,
            Self::Reply { notice, .. } => *notice,
            Self::Replies(all) => all.first().is_some_and(|r| r.notice),
        }
    }

    pub(super) fn has_error(&self) -> bool {
        match self {
            Self::Request(_) => false,
            Self::Reply { error, .. } => *error,
            Self::Replies(all) => all.iter().any(|r| r.error),
        }
    }

    /// This item with a batch split into its separate replies.
    pub fn flat(&self) -> Vec<InboxItem> {
        match self {
            Self::Replies(all) => all.iter().cloned().map(InboxItem::from).collect(),
            item => vec![item.clone()],
        }
    }

    /// A batch from `replies`, or a plain reply when there is only one.
    pub(super) fn from_replies(mut replies: Vec<ReplyItem>) -> Option<Self> {
        match replies.len() {
            0 => None,
            1 => replies.pop().map(InboxItem::from),
            _ => Some(Self::Replies(replies)),
        }
    }
}

impl From<ReplyItem> for InboxItem {
    fn from(r: ReplyItem) -> Self {
        Self::Reply { child: r.child, from: r.from, content: r.content, error: r.error, notice: r.notice }
    }
}

/// An FYI from another agent (`notify`, `post_group` with `fyi`). It starts no turn and wants no
/// reply: the receiver reads it at the top of its next turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    /// The sender's name when it was sent.
    pub from: String,
    pub content: String,
    /// Unix epoch milliseconds after which an unread notice is dropped; `None` = never.
    #[serde(default)]
    pub expires_ms: Option<i64>,
}

impl Notice {
    pub(super) fn expired(&self, now_ms: i64) -> bool {
        self.expires_ms.is_some_and(|at| now_ms >= at)
    }
}

/// A node's unfinished work, saved so a restarted backend can continue it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedQueue {
    #[serde(default)]
    pub resumed: bool,
    /// The item the node was working on when it was saved (runs again first).
    pub running: Option<InboxItem>,
    pub inbox: Vec<InboxItem>,
    /// Unix epoch milliseconds when a quota-limited node should automatically revive.
    #[serde(default)]
    pub quota_retry_at_ms: Option<i64>,
    /// The quota wait knows when the limit resets (not a backoff).
    #[serde(default)]
    pub quota_known: bool,
    /// Unix epoch milliseconds when the quota wait began.
    #[serde(default)]
    pub quota_since_ms: Option<i64>,
    /// The quota wait is a backend-wide block's: no turn of it has started.
    #[serde(default)]
    pub held_by_block: bool,
}

/// A node's peers by id, each as the line its system prompt has for it.
pub type PeerList = std::collections::BTreeMap<u64, String>;

pub struct NodeState {
    pub status: Status,
    pub inbox: VecDeque<InboxItem>,
    /// Notices for the next turn, oldest first.
    pub notices: Vec<Notice>,
    /// The notices the running turn was given; a failed turn puts them back.
    pub(super) sent_notices: Vec<Notice>,
    /// The peers the agent has been told about; `None` before its first turn.
    pub(super) peers_seen: Option<PeerList>,
    /// What `peers_seen` was before the running turn announced a change; a failed turn goes back.
    pub(super) peers_before: Option<PeerList>,
    /// The name, role and instructions its session was last told (`setup_hash`); `None` before
    /// its first turn and in an older save (graph-edit spec 4.1).
    pub(super) setup_seen: Option<u64>,
    /// What `setup_seen` was before the running turn told a change; a failed turn goes back.
    pub(super) setup_before: Option<u64>,
    /// What its session was told about drawings (drawing spec 6), and what that was before the
    /// running turn was told more; a failed turn goes back.
    pub(super) drawing: super::DrawingTold,
    pub(super) drawing_before: Option<super::DrawingTold>,
    /// The drawing guide for the turn about to start, and how much of the turn's prompt comes
    /// after it, in bytes.
    pub(super) drawing_guide: Option<(usize, String)>,
    pub log: Vec<LogEntry>,
    /// Log cursor survives clearing; a clear reserves a sequence number as a reset marker.
    pub(super) next_seq: u64,
    /// Live assistant text; replaced by the final log entry when the segment completes.
    pub draft: Option<LogEntry>,
    /// Entries that are no longer in `log`.
    pub dropped_entries: u64,
    /// Entries omitted from a mirror reset; UI-only, never part of saved project state.
    pub omitted_older: u64,
    /// Those of them that no log file has: they were dropped before logs had files.
    pub(super) lost_entries: u64,
    /// Entries from this seq on are not in the log file yet; `None` until a backend saves the log.
    pub(super) log_saved: Option<u64>,
    /// Unsaved entries that `log` had no room for any more.
    pub(super) unsaved_log: Vec<LogEntry>,
    /// How often the log was cleared, and the count the log file knows about.
    pub(super) log_clears: u32,
    pub(super) log_clears_saved: u32,
    /// Where the mirrored backend keeps the whole log (see [`super::State::log_file`]).
    pub log_file: Option<String>,
    pub failure_kind: Option<super::health::FailureKind>,
    /// Unix epoch milliseconds when a quota-limited node will automatically revive.
    pub quota_retry_at_ms: Option<i64>,
    /// Consecutive quota retry attempts (reset on success or manual stop).
    pub(super) quota_retries: u32,
    /// The quota wait knows when the limit resets (not a backoff).
    pub quota_known: bool,
    /// Unix epoch milliseconds when the quota wait began (kept over consecutive retries).
    pub quota_since_ms: Option<i64>,
    /// Waits, without having started a turn, for a backend-wide block of its CLI
    /// ([`super::RuntimeBlocks`]): it starts when the block is gone or it is the block's probe.
    pub held_by_block: bool,
    /// A failed quota wait that a block knows about: it wakes as soon as that block is gone.
    pub(super) on_block: bool,
    /// The running turn tests whether this block is over.
    pub(super) probe: Option<super::BlockKey>,
    /// The user asked to try now: the node probes its block at the next chance.
    pub(super) probe_now: bool,
    /// The block whose hold this node has logged already.
    pub(super) block_logged: Option<u64>,
    /// A transient failure (network or quota) the node will retry on its own; `None` otherwise.
    pub retry: Option<RetryState>,
    /// Consecutive network retries of the current item (reset on success or manual stop).
    pub(super) net_retries: u32,
    pub turns: u32,
    pub usage: Usage,
    pub active: Option<ReqId>,
    pub session_id: Option<String>,
    pub(super) claude_cost: Option<ClaudeCostBaseline>,
    /// Reset invalidates session events still arriving from an older turn.
    pub(super) session_epoch: u64,
    pub(super) turn_session_epoch: u64,
    pub(super) turn_runtime: Option<crate::model::Runtime>,
    /// The model the running turn asked its CLI for, and the one its CLI last said answered
    /// (`docs/model-version-spec.md` 2). Never saved.
    pub(super) turn_asked: String,
    pub(super) turn_model: Option<String>,
    pub token: String,
    pub(super) process: Option<Arc<Mutex<super::proc::ProcessTree>>>,
    /// Numbers this node's turns: answers from an older turn (a CLI still exiting after a stop)
    /// are ignored.
    pub(super) turn_seq: u64,
    /// The last turn that was finished; a turn is finished once.
    pub(super) finished_seq: Option<u64>,
    /// When the running turn's process was killed (it is finished anyway if it doesn't exit).
    pub(super) killed_at: Option<Instant>,
    /// When the running turn started, for its wall-clock limit.
    pub(super) turn_started: Option<Instant>,
    /// When the last turn started: agents that waited longest go first.
    pub(super) last_turn_at: Option<Instant>,
    /// The running turn's place under the per-CLI limit.
    pub(super) slot: Option<super::slots::Slot>,
    /// The last tick that counted waiting time for this node's requests.
    pub(super) wait_tick: Option<Instant>,
    pub(super) last_activity: Instant,
    /// Why the running process was killed, if we killed it.
    pub(super) kill_reason: Option<KillReason>,
    pub(super) first_turn_done: bool,
    /// The inbox item the running turn is handling, so a restart can run it again.
    pub current: Option<InboxItem>,
    /// The first inbox item re-runs a turn interrupted by a shutdown or transient failure.
    pub resumed: bool,
    /// Inbox length reported by a backend this state mirrors (0 in a real runtime).
    pub mirror_queued: usize,
    /// The requests `reply_message` refused to answer in turn `.0`, because requests sent for
    /// them are open: the same refusal again in that turn gets a short text.
    pub(super) refused_replies: (u64, Vec<ReqId>),
    /// Requests whose held replies go once even though the request still waits: a deadline found
    /// only questions to the user left to wait for (ask-user spec 2.4).
    pub(super) release_held: Vec<ReqId>,
    /// Another CLI runs this agent while a usage limit holds its own back (quota-routing spec 5.3).
    pub standin: Option<super::standin::Standin>,
    /// Turns and usage by the CLI that ran them (5.3 `usage_by_runtime`).
    pub usage_by_runtime: HashMap<crate::model::Runtime, super::standin::RuntimeUsage>,
    /// What the agent's own CLI is told at its next turn after a stand-in run (5.3).
    pub standin_return: Option<String>,
    /// The running turn runs on the stand-in CLI: its session and cost go to `standin`.
    pub(super) turn_standin: bool,
    /// What the running turn was told once; a failed turn tells it again.
    pub(super) turn_note: Option<super::standin_engine::TurnNote>,
    /// The limit whose stand-in run the user stopped: it is not started again on its own until
    /// that limit is over (or another holds the agent back), or the agent's own CLI ran a turn.
    pub(super) standin_declined: Option<super::standin::StandinBlock>,
    /// Its stand-in run's limit is over: the next turn takes the run's own work first.
    pub(super) standin_finishing: bool,
    /// The stand-in run the user stopped while a turn of it ran: the rest of that turn is still
    /// the run's (its session and cost). Gone when the turn ends.
    pub(super) ended_standin: Option<super::standin::Standin>,
    /// The user's words that joined request `steer_for` and no finished turn has read yet, oldest
    /// first (steer spec 3). Kept until then: a retry or a restart gives them again.
    pub(super) steer_notes: Vec<String>,
    pub(super) steer_for: Option<ReqId>,
    /// What the stopped turn may not have read: it goes again, before the words.
    pub(super) steer_again: super::steer::SteerAgain,
    /// How many of `steer_notes`, from the first, the running turn was given.
    pub(super) steer_sent: usize,
    /// Words that no turn will read are in the log under the next turn's number: skip it.
    pub(super) steer_skip: bool,
    /// The model has answered something in the running turn, so it has read its message.
    pub(super) turn_read: bool,
    /// The running turn started a new session.
    pub(super) turn_first: bool,
}

impl NodeState {
    /// An idle node for the screen's tests.
    #[cfg(all(test, feature = "gui"))]
    pub fn for_test() -> Self {
        Self::new(String::new())
    }

    pub(super) fn new(token: String) -> Self {
        Self {
            status: Status::Idle,
            inbox: VecDeque::new(),
            notices: Vec::new(),
            sent_notices: Vec::new(),
            peers_seen: None,
            peers_before: None,
            setup_seen: None,
            setup_before: None,
            drawing: super::DrawingTold::default(),
            drawing_before: None,
            drawing_guide: None,
            log: Vec::new(),
            next_seq: 0,
            draft: None,
            dropped_entries: 0,
            omitted_older: 0,
            lost_entries: 0,
            log_saved: None,
            unsaved_log: Vec::new(),
            log_clears: 0,
            log_clears_saved: 0,
            log_file: None,
            failure_kind: None,
            quota_retry_at_ms: None,
            quota_retries: 0,
            quota_known: false,
            quota_since_ms: None,
            held_by_block: false,
            on_block: false,
            probe: None,
            probe_now: false,
            block_logged: None,
            retry: None,
            net_retries: 0,
            turns: 0,
            usage: Usage::default(),
            active: None,
            session_id: None,
            claude_cost: None,
            session_epoch: 0,
            turn_session_epoch: 0,
            turn_runtime: None,
            turn_asked: String::new(),
            turn_model: None,
            token,
            process: None,
            turn_seq: 0,
            finished_seq: None,
            killed_at: None,
            turn_started: None,
            last_turn_at: None,
            slot: None,
            wait_tick: None,
            last_activity: Instant::now(),
            kill_reason: None,
            first_turn_done: false,
            current: None,
            resumed: false,
            mirror_queued: 0,
            refused_replies: (0, Vec::new()),
            release_held: Vec::new(),
            standin: None,
            usage_by_runtime: HashMap::new(),
            standin_return: None,
            turn_standin: false,
            turn_note: None,
            standin_declined: None,
            standin_finishing: false,
            ended_standin: None,
            steer_notes: Vec::new(),
            steer_for: None,
            steer_again: Default::default(),
            steer_sent: 0,
            steer_skip: false,
            turn_read: false,
            turn_first: false,
        }
    }

    /// Ends a quota (or other retry) wait, failed or held by a block, without a log line.
    pub(super) fn end_wait(&mut self) {
        self.quota_retry_at_ms = None;
        self.retry = None;
        self.failure_kind = None;
        self.held_by_block = false;
        self.on_block = false;
    }

    /// Forgets what ties this node to a usage-limit block (a stop drops its work). A running
    /// probe keeps `probe` until its turn ends.
    pub(super) fn clear_block_wait(&mut self) {
        self.quota_known = false;
        self.quota_since_ms = None;
        self.held_by_block = false;
        self.on_block = false;
        self.probe_now = false;
    }

    pub fn queued(&self) -> usize {
        self.flat_inbox().len() + self.mirror_queued
    }

    /// Every notice no finished turn has read: the running turn's, then the waiting ones.
    pub(super) fn unread_notices(&self) -> Vec<Notice> {
        self.sent_notices.iter().chain(&self.notices).cloned().collect()
    }

    /// The inbox as clients see it: no batches, and no status notices (older apps would show one
    /// as a reply).
    pub fn flat_inbox(&self) -> Vec<InboxItem> {
        self.inbox.iter().filter(|item| !item.is_notice()).flat_map(InboxItem::flat).collect()
    }

    /// The inbox as it is saved: no batches, status notices included.
    pub fn flat_inbox_with_notices(&self) -> Vec<InboxItem> {
        self.inbox.iter().flat_map(InboxItem::flat).collect()
    }

    pub fn log_next_seq(&self) -> u64 {
        self.next_seq.max(self.log.last().map_or(0, |entry| entry.seq.saturating_add(1)))
    }

    pub(super) fn clear_log(&mut self) {
        self.next_seq = self.log_next_seq().saturating_add(1);
        self.log.clear();
        self.draft = None;
        self.dropped_entries = 0;
        self.omitted_older = 0;
        self.lost_entries = 0;
        self.unsaved_log.clear();
        self.log_clears = self.log_clears.wrapping_add(1);
    }

    /// Forgets the logged text of a user request that is about to be replaced. Messages logged by
    /// older versions don't name their request, so those go by their text and time.
    pub(super) fn drop_sent_message(&mut self, request: ReqId, text: &str, sent_ms: i64) {
        let is_it = |e: &LogEntry| {
            e.kind == LogKind::UserIn
                && match e.req_id {
                    Some(rid) => rid == request,
                    None => e.sent_at(text, sent_ms),
                }
        };
        self.log.retain(|e| !is_it(e));
        self.unsaved_log.retain(|e| !is_it(e));
    }

    /// The turn running now, whose lines aren't judged yet ([`super::fold_marks`]).
    pub fn running_turn(&self) -> Option<u64> {
        (self.status == Status::Running).then_some(self.turn_seq)
    }

    pub(crate) fn push_log(&mut self, kind: LogKind, text: impl Into<String>) {
        self.push_log_with(kind, text, LogMeta::default());
    }

    pub(super) fn push_log_with(&mut self, kind: LogKind, text: impl Into<String>, meta: LogMeta) {
        let seq = self.log_next_seq();
        self.next_seq = seq.saturating_add(1);
        let now = chrono::Local::now();
        let turn_id = meta.turn_id.or_else(|| self.running_turn());
        // The first line of the running turn names its request too (reply-rules spec 5.2): a
        // user's message that waited for no other line keeps its arrival line, of no turn.
        let first_of_turn =
            turn_id.is_some() && turn_id == self.running_turn() && self.log.last().is_none_or(|e| e.turn_id != turn_id);
        self.log.push(LogEntry {
            time: now.format("%H:%M:%S").to_string(),
            ms: now.timestamp_millis().max(0) as u64,
            sent_time: meta.sent_time,
            kind,
            text: text.into(),
            seq,
            req_id: meta.req_id,
            peer: meta.peer,
            tool_name: meta.tool_name,
            call_id: meta.call_id,
            note: meta.note,
            turn_id,
            turn_req: meta.turn_req.or(self.active.filter(|_| first_of_turn)),
            usage: meta.usage,
            details: meta.details,
            graph_edit: meta.graph_edit,
            graph_edit_kind: meta.graph_edit_kind,
            joined: meta.joined,
        });
        if let Some(draft) = &mut self.draft {
            draft.seq = self.next_seq;
        }
        if self.log.len() > MAX_LOG_ENTRIES {
            let trimmed = self.log.drain(..LOG_TRIM_BATCH);
            match self.log_saved {
                Some(saved) => self.unsaved_log.extend(trimmed.filter(|e| e.seq >= saved)),
                None => self.lost_entries += trimmed.len() as u64,
            }
            self.dropped_entries += LOG_TRIM_BATCH as u64;
        }
    }
}

impl NodeState {
    /// Milliseconds since this node last showed activity.
    pub fn idle_ms(&self) -> u64 {
        self.last_activity.elapsed().as_millis() as u64
    }
}

impl Status {
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn from_label(s: &str) -> Status {
        match s {
            "running" => Status::Running,
            "waiting" => Status::Waiting,
            "error" => Status::Error,
            "archived" => Status::Archived,
            _ => Status::Idle,
        }
    }
}

/// An automatic retry the node is waiting for (R4). The node's status stays as it was when the
/// turn failed; status counts list it as "retrying", never as an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryState {
    pub kind: super::health::FailureKind,
    /// 1 for the first retry.
    pub attempt: u32,
    /// Unix epoch milliseconds when the turn runs again.
    pub at_ms: i64,
}
