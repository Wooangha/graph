//! Public data types and per-node runtime state.

use std::collections::VecDeque;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

pub type ReqId = u64;

const MAX_LOG_ENTRIES: usize = 2000;
const LOG_TRIM_BATCH: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Party {
    User,
    Node(u64),
}

impl Default for Party {
    fn default() -> Self {
        Party::User
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RequestStatus {
    #[default]
    Open,
    Answered,
    Error,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub has_usage: bool,
    pub has_cost: bool,
}

impl Usage {
    pub(super) fn add(&mut self, input: u64, output: u64, cost: Option<f64>) {
        self.input_tokens += input;
        self.output_tokens += output;
        self.has_usage = true;
        if let Some(c) = cost {
            self.cost_usd += c;
            self.has_cost = true;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    System,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub time: String,
    pub kind: LogKind,
    pub text: String,
    /// Position in the node's log, unique per node; the UI keys its views on it.
    #[serde(default)]
    pub seq: u64,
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
    pub finished_ms: Option<i64>,
    pub late_replies: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum InboxItem {
    Request(ReqId),
    /// An answer (or failure) for a request this node sent.
    Reply { child: ReqId, from: u64, content: String, error: bool },
}

/// A node's unfinished work, saved so a restarted backend can continue it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedQueue {
    /// The item the node was working on when it was saved (runs again first).
    pub running: Option<InboxItem>,
    pub inbox: Vec<InboxItem>,
}

pub struct NodeState {
    pub status: Status,
    pub(super) inbox: VecDeque<InboxItem>,
    pub log: Vec<LogEntry>,
    pub turns: u32,
    pub usage: Usage,
    pub active: Option<ReqId>,
    pub session_id: Option<String>,
    pub token: String,
    pub(super) process: Option<Arc<Mutex<Child>>>,
    pub(super) last_activity: Instant,
    /// Why the running process was killed, if we killed it.
    pub(super) kill_reason: Option<&'static str>,
    pub(super) first_turn_done: bool,
    /// The inbox item the running turn is handling, so a restart can run it again.
    pub(super) current: Option<InboxItem>,
    /// The next turn re-runs an item that a shutdown cut off.
    pub(super) resumed: bool,
    /// Inbox length reported by a backend this state mirrors (0 in a real runtime).
    pub mirror_queued: usize,
}

impl NodeState {
    pub(super) fn new(token: String) -> Self {
        Self {
            status: Status::Idle,
            inbox: VecDeque::new(),
            log: Vec::new(),
            turns: 0,
            usage: Usage::default(),
            active: None,
            session_id: None,
            token,
            process: None,
            last_activity: Instant::now(),
            kill_reason: None,
            first_turn_done: false,
            current: None,
            resumed: false,
            mirror_queued: 0,
        }
    }

    pub fn queued(&self) -> usize {
        self.inbox.len() + self.mirror_queued
    }

    pub(super) fn push_log(&mut self, kind: LogKind, text: impl Into<String>) {
        let seq = self.log.last().map_or(0, |l| l.seq + 1);
        self.log.push(LogEntry {
            time: chrono::Local::now().format("%H:%M:%S").to_string(),
            kind,
            text: text.into(),
            seq,
        });
        if self.log.len() > MAX_LOG_ENTRIES {
            self.log.drain(..LOG_TRIM_BATCH);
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
