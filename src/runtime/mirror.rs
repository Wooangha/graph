//! A runtime that mirrors a graph running in a backend (local daemon or a remote PC through an
//! SSH tunnel). Its [`State`] is filled from the backend's long-poll `mirror` endpoint, so the
//! desktop UI reads it exactly like a local runtime; actions are forwarded over HTTP. Closing a
//! mirror never stops the backend's agents.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::backoff::{roll, with_jitter};
use crate::graph_diff::GraphDiff;
use crate::model::Graph;
use crate::remote::{RemoteApiError, RemoteClient, log_original, no_answer_reason, plain_error, timed_out};

use super::types::{InboxItem, KillReason, LogEntry, LogKind, NodeState, Notice, Request, Status, drop_superseded};
use super::{AgentRuntime, State};

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const MAX_MIRROR_LOG: usize = 4000;

#[derive(Clone, Debug)]
pub struct OlderPage {
    pub entries: Vec<LogEntry>,
    pub older: Option<u64>,
    pub lost: u64,
}

/// How long one mirror long-poll waits for news. Short enough that a tunnel that stopped
/// answering (without closing) is noticed within seconds, not half a minute.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const MIRROR_WAIT_S: u64 = 8;

/// Before sending again what didn't reach the backend (plus jitter).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const RESEND_WAIT: Duration = Duration::from_millis(500);

/// Before polling again after a failed poll (plus jitter).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const REPOLL_WAIT: Duration = Duration::from_secs(1);

/// The request never got a real answer from the backend: refused, reset, timed out, or cut off
/// mid-response (a server going away can do any of these). Only a backend that answered with
/// an error status refused the request; everything else is sent again (edits and actions are
/// safe to repeat).
fn is_transport_error(error: &anyhow::Error) -> bool {
    error.chain().all(|c| c.downcast_ref::<RemoteApiError>().is_none())
}

/// Whether to send again what failed with `error`: it never arrived, or the backend is stopping
/// and took nothing more (503). The backend that comes next gets it.
fn is_sent_again(error: &anyhow::Error) -> bool {
    is_transport_error(error)
        || error.chain().any(|c| c.downcast_ref::<RemoteApiError>().is_some_and(|api| api.status == 503))
}

pub(super) fn action_error(error: &anyhow::Error) -> String {
    if error.is::<RemoteApiError>() {
        return plain_error(error);
    }
    log_original(error);
    no_answer_reason(error).into()
}

/// The most log text the first answer brings: the newest of every agent. The rest comes when the
/// user asks for older entries. An older backend sends up to 4 MB, as it did.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const FIRST_LOG_BYTES: usize = 2 << 20;

/// The first answer, which is by far the largest. When nothing comes in time it is asked for
/// again, twice, waiting longer: a busy computer may need more than the usual limit to begin.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn first_mirror(client: &RemoteClient, path: &str, log_bytes: usize) -> anyhow::Result<Value> {
    let body = json!({ "wait_ms": 0, "log_bytes": log_bytes, "requests_have": {} });
    let mut answer = client.call("POST", path, Some(&body));
    for _ in 0..2 {
        match &answer {
            Err(e) if timed_out(e) => log_original(e),
            _ => break,
        }
        answer = client.clone().with_timeout(client.timeout() * 2).call("POST", path, Some(&body));
    }
    answer
}

/// Most diffs one save request carries: the backend takes bodies up to 5 MB.
const SAVE_BATCH_BYTES: usize = 2 << 20;

/// Ask the backend for more ids when fewer than this many are left.
const POOL_LOW: usize = 20;

/// A diff the editor made that the backend has not answered yet.
struct Pending {
    save_id: String,
    diff: GraphDiff,
    /// The backend's revision of the graph the editor changed: the backend keeps what someone
    /// else made after it.
    base_rev: u64,
    /// Went out at least once (the answer may have been lost on the way) or a newer graph came
    /// in meanwhile: no longer joined with later typing, so what the backend may have applied
    /// stays what this save is.
    closed: bool,
}

/// What the editor has done that the backend has not confirmed, and the backend graph it applies
/// to. The graph on screen is always `base` with `pending` applied in order, so a graph that
/// arrives while a save is on its way does not take the edit away.
#[derive(Default)]
struct Edits {
    base: Graph,
    base_rev: u64,
    /// The graph the editor last took (or saved), which what it saves next is compared with. The
    /// graph on screen may have moved on meanwhile (an agent made something): the editor's edit is
    /// then applied to that, and does not undo it.
    view: Option<Graph>,
    /// The backend's revision of `view`.
    view_rev: u64,
    pending: VecDeque<Pending>,
    /// What the user should be told about how the backend took their saves.
    notes: Vec<String>,
    /// Ids reserved with the backend for what the editor creates.
    pool: Vec<u64>,
    /// A save was refused, so the editor's own graph still shows it: the editor takes the graph
    /// on screen again even though the backend's revision did not move.
    refused: bool,
    saves: u64,
}

impl Edits {
    fn visible(&self) -> Graph {
        let mut g = self.base.clone();
        for p in &self.pending {
            p.diff.apply(&mut g);
        }
        g
    }
}

/// The app as it names itself to a backend, for the record of what its saves deleted.
fn client_name() -> String {
    format!("Wovi {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS)
}

/// Where a mirror forwards its actions.
pub struct Binding {
    pub client: RemoteClient,
    pub graph_id: String,
    stop: AtomicBool,
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    connected: AtomicBool,
    /// Increments when a snapshot establishes a new backend baseline, under the state lock.
    snapshot_generation: AtomicU64,
    /// Backend version of the last applied snapshot, also written under the state lock.
    snapshot_version: AtomicU64,
    last_error: Mutex<Option<String>>,
    /// Actions and graph pushes waiting for the sender thread, so the UI never waits on the network.
    outbox: Mutex<Outbox>,
    outbox_ready: Condvar,
    /// A job taken from the outbox is being sent.
    sending: AtomicBool,
    /// That job is something the user did, not the asking for ids.
    sending_work: AtomicBool,
    /// No window shows this graph: an action the backend refuses is noted (`take_notes`).
    tells_refused: AtomicBool,
    /// Saves the backend refused (not lost on the way): the editor drops its undo history.
    graph_rejections: AtomicU64,
    edits: Mutex<Edits>,
    /// Tells this connection's save ids from every other's (another editor, an earlier run).
    session: String,
    /// Tests keep the sender from sending anything, to see what happens meanwhile.
    #[cfg(test)]
    hold: AtomicBool,
    /// The backend takes `changes` and reserves ids (it says so in its mirror answer).
    new_backend: AtomicBool,
    /// The backend's graph has the stand-in settings (`limits.long_block`): it runs agents on
    /// another CLI through a long limit (quota-routing spec 5, 9).
    standin_api: AtomicBool,
    /// The backend's agents have `no_sandbox`: it knows the switch and runs Codex by it
    /// (`docs/security-gaps-spec.md` 8). An older one would drop it; the screen hides it.
    no_sandbox_api: AtomicBool,
    /// The backend's tag of each request here: it sends only those that changed since.
    request_tags: Mutex<HashMap<u64, String>>,
}

/// What the user calls the action posted to `rest`.
fn action_name(rest: &str) -> &'static str {
    match rest.rsplit('/').next().unwrap_or_default() {
        "stop" => "중지",
        "stop_all" => "모두 중지",
        "archive" => "보관 바꾸기",
        "reset" | "reset_all_sessions" => "세션 초기화",
        "reset_usage" => "사용량 초기화",
        "clear_log" => "로그 지우기",
        "continue" => "이어서 하기",
        "discard" => "남은 일 버리기",
        "retry_now" => "지금 다시 시도",
        _ => "요청한 동작",
    }
}

/// Queued work for the backend, sent in order. One queued graph push sends every diff waiting.
#[derive(Default)]
struct Outbox {
    jobs: VecDeque<Job>,
    /// The binding that took over after a reconnect: a send that fails here afterwards goes there.
    successor: Option<std::sync::Weak<Binding>>,
}

enum Job {
    Post(String, Value),
    PushGraph,
    /// Asks the backend for a range of ids.
    Reserve,
}

impl Binding {
    fn path(&self, rest: &str) -> String {
        format!("/api/g/{}{rest}", self.graph_id)
    }

    /// Queues an action for the sender thread; failures are remembered for the UI.
    pub(super) fn post(&self, rest: &str, body: Value) {
        self.enqueue(Job::Post(rest.to_string(), body));
    }

    fn enqueue(&self, job: Job) {
        let mut out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        // One queued push is enough: it sends every diff waiting when its turn comes.
        let queued =
            |out: &Outbox, job: &Job| out.jobs.iter().any(|j| std::mem::discriminant(j) == std::mem::discriminant(job));
        if !(matches!(job, Job::PushGraph | Job::Reserve) && queued(&out, &job)) {
            out.jobs.push_back(job);
        }
        self.outbox_ready.notify_one();
    }

    /// Next queued job, or `None` once the mirror is closed and everything queued was sent
    /// (switching graphs right after an edit or a stop still delivers it).
    ///
    /// While the backend is unreachable nothing is handed out (checked here, under the lock, so
    /// a job queued just as the connection drops can't slip out to a dead backend); it is sent
    /// when the connection returns, or stays for the next connection's mirror to take over.
    fn next_job(&self) -> Option<Job> {
        let mut out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            #[cfg(test)]
            let held = self.hold.load(Ordering::Relaxed);
            #[cfg(not(test))]
            let held = false;
            let connected = self.connected.load(Ordering::Relaxed) && !held;
            if connected && let Some(job) = out.jobs.pop_front() {
                self.sending.store(true, Ordering::Relaxed);
                self.sending_work.store(!matches!(job, Job::Reserve), Ordering::Relaxed);
                return Some(job);
            }
            if self.stop.load(Ordering::Relaxed) && (!connected || out.jobs.is_empty()) {
                return None;
            }
            out = self.outbox_ready.wait_timeout(out, Duration::from_millis(300)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Puts a job that could not be delivered back at the head of the queue.
    fn requeue_front(&self, job: Job) {
        let mut out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        // Handed over while this one was on its way: it belongs to the new connection now.
        if let Some(next) = out.successor.as_ref().and_then(std::sync::Weak::upgrade) {
            drop(out);
            next.requeue_front(job);
            next.outbox_ready.notify_one();
            return;
        }
        let same = |j: &Job| std::mem::discriminant(j) == std::mem::discriminant(&job);
        if !(matches!(job, Job::PushGraph | Job::Reserve) && out.jobs.iter().any(same)) {
            out.jobs.push_front(job);
        }
    }

    /// Actions or edits not yet sent.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn unsent(&self) -> bool {
        let out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        !out.jobs.is_empty() || !self.edits.lock().unwrap_or_else(|e| e.into_inner()).pending.is_empty()
    }

    /// [`Binding::unsent`] without the ids it asks for, and with what is being sent right now:
    /// something the user did may still be lost.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn unsent_work(&self) -> bool {
        let out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        self.sending_work.load(Ordering::Relaxed)
            || out.jobs.iter().any(|j| !matches!(j, Job::Reserve))
            || !self.edits.lock().unwrap_or_else(|e| e.into_inner()).pending.is_empty()
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn is_sending(&self) -> bool {
        self.sending.load(Ordering::Relaxed)
    }

    /// What of the user's is unsent, in a few words: the agents and groups edited, or how much.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn unsent_summary(&self) -> Option<String> {
        let out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        let actions = out.jobs.iter().filter(|j| matches!(j, Job::Post(..))).count();
        let e = self.edits.lock().unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<&str> = Vec::new();
        for p in &e.pending {
            let nodes = p.diff.node_changes().iter().filter_map(|(_, was, is)| is.as_ref().or(was.as_ref()));
            let groups = p.diff.group_changes().iter().filter_map(|(_, was, is)| is.as_ref().or(was.as_ref()));
            for name in nodes.map(|n| n.name.as_str()).chain(groups.map(|g| g.name.as_str())) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let mut parts = Vec::new();
        match names.len() {
            0 if e.pending.is_empty() => {}
            0 => parts.push("연결이나 설정".to_string()),
            1..=3 => parts.push(names.join(", ")),
            n => parts.push(format!("{} 외 {}개", names[..2].join(", "), n - 2)),
        }
        if actions > 0 {
            parts.push(format!("동작 {actions}개"));
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    fn note(&self, said: String) {
        self.edits.lock().unwrap_or_else(|e| e.into_inner()).notes.push(said);
    }

    /// From now on refused actions are noted too, as nobody sees the graph.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn tell_refused(&self) {
        self.tells_refused.store(true, Ordering::Relaxed);
    }

    /// Takes back the actions not sent yet, with a note that says so: what the user wanted then
    /// (stop everything, say) may do harm now. Edits stay.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn drop_actions(&self) {
        let mut names: Vec<&str> = Vec::new();
        self.outbox.lock().unwrap_or_else(|e| e.into_inner()).jobs.retain(|job| {
            let Job::Post(rest, _) = job else { return true };
            names.push(action_name(rest));
            false
        });
        names.dedup();
        if !names.is_empty() {
            self.note(format!("연결이 오래 끊겨 있어서 하지 않은 동작이 있어요: {}", names.join(", ")));
        }
    }

    /// Keeps the sender from sending anything.
    #[cfg(test)]
    pub fn hold_sending(&self, on: bool) {
        self.hold.store(on, Ordering::Relaxed);
    }

    /// The editor took `graph` (the one on screen) as its own.
    pub(super) fn note_editor_view(&self, graph: &Graph, rev: u64) {
        let mut e = self.edits.lock().unwrap_or_else(|e| e.into_inner());
        e.view = Some(graph.clone());
        e.view_rev = rev;
        e.refused = false;
    }

    /// A save was refused since the editor last took the graph: its own copy still shows it.
    pub(super) fn editor_is_behind(&self) -> bool {
        self.edits.lock().unwrap_or_else(|e| e.into_inner()).refused
    }

    /// What the user should be told about how the backend took their saves (a refusal, a name
    /// given, an edge left out), once.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut self.edits.lock().unwrap_or_else(|e| e.into_inner()).notes)
    }

    /// Asks the backend for a range of ids. `true` when the answer never came and it should be
    /// asked again.
    fn reserve_ids(&self) -> bool {
        match self.client.call("POST", &self.path("/reserve_ids"), Some(&json!({}))) {
            Ok(v) => {
                if let (Some(start), Some(count)) = (v["start"].as_u64(), v["count"].as_u64()) {
                    let mut e = self.edits.lock().unwrap_or_else(|e| e.into_inner());
                    let fresh: Vec<u64> =
                        (start..start.saturating_add(count.min(1000))).filter(|id| !e.pool.contains(id)).collect();
                    e.pool.extend(fresh);
                }
                false
            }
            Err(e) => is_sent_again(&e),
        }
    }

    /// Moves everything not yet sent to `to` (the same graph on a new connection), including
    /// a send still in flight here if it fails later. The diffs not yet answered go along with
    /// their ids: one that did arrive is answered again, not applied twice.
    fn hand_over(&self, to: &Arc<Binding>) {
        let taken_jobs = {
            let mut mine = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
            mine.successor = Some(Arc::downgrade(to));
            std::mem::take(&mut mine.jobs)
        };
        let (taken, notes) = {
            let mut mine = self.edits.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut mine.pending), std::mem::take(&mut mine.notes))
        };
        let moved = !taken.is_empty();
        {
            let mut e = to.edits.lock().unwrap_or_else(|e| e.into_inner());
            let mut pending = taken;
            pending.extend(std::mem::take(&mut e.pending));
            e.pending = pending;
            e.notes.extend(notes);
        }
        let mut out = to.outbox.lock().unwrap_or_else(|e| e.into_inner());
        let mut jobs = taken_jobs;
        if moved && !jobs.iter().chain(out.jobs.iter()).any(|j| matches!(j, Job::PushGraph)) {
            jobs.push_back(Job::PushGraph);
        }
        jobs.extend(std::mem::take(&mut out.jobs));
        out.jobs = jobs;
        to.outbox_ready.notify_one();
    }

    pub(crate) fn post_result(&self, rest: &str, body: Value) -> anyhow::Result<Value> {
        match self.client.call("POST", &self.path(rest), Some(&body)) {
            Ok(v) => {
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Ok(v)
            }
            Err(e) => {
                let message = action_error(&e);
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.clone());
                // The message for the user on top; the cause stays below for `is_sent_again`.
                Err(e.context(message))
            }
        }
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// How many graph pushes the backend refused so far. Transport failures don't count: those
    /// are sent again.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn graph_rejections(&self) -> u64 {
        self.graph_rejections.load(Ordering::Relaxed)
    }

    /// The connection under this mirror is known to be gone (its SSH tunnel died): stop sending
    /// and say so now instead of waiting for the next request to time out.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn mark_disconnected(&self, why: &str) {
        if self.connected.swap(false, Ordering::Relaxed) {
            *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_string());
        }
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }
}

impl AgentRuntime {
    /// An empty stand-in for when no graph is shown (loading, no graphs, backend unreachable).
    /// Unlike [`AgentRuntime::start`] it runs nothing: no scheduler, no MCP server, no agents.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn inert() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                graph: Graph::default(),
                graph_rev: 0,
                graph_history: Default::default(),
                nodes: HashMap::new(),
                requests: HashMap::new(),
                next_req: 0,
                total_turns: 0,
                total_usage: super::Usage::default(),
                group_turns: HashMap::new(),
                max_total_turns: crate::model::Limits::default().max_total_turns,
                paused: false,
                port: 0,
                backend_budget: None,
                backend_budget_warning: false,
                saving: Default::default(),
                create_graph: None,
                blocks: Default::default(),
                gate: Default::default(),
                defaults: Default::default(),
                models: Default::default(),
                trim_keep: Default::default(),
                ready: Default::default(),
            })),
            version: Arc::new(AtomicU64::new(0)),
            changed: Arc::default(),
            shutdown: Arc::new(AtomicBool::new(true)),
            server: None,
            remote: None,
            slots: Arc::default(),
            #[cfg(test)]
            threads: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// A runtime mirroring graph `graph_id` of the backend `client` talks to. Blocks for the first
    /// snapshot so callers start with real data.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn attach(client: RemoteClient, graph_id: &str) -> anyhow::Result<Self> {
        Self::attach_with(client, graph_id, FIRST_LOG_BYTES)
    }

    /// The same for a graph no one looks at, to send what an earlier mirror of it couldn't.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn attach_to_send(client: RemoteClient, graph_id: &str) -> anyhow::Result<Self> {
        Self::attach_with(client, graph_id, 0)
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    fn attach_with(client: RemoteClient, graph_id: &str, log_bytes: usize) -> anyhow::Result<Self> {
        let binding = Arc::new(Binding {
            client,
            graph_id: graph_id.to_string(),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            snapshot_generation: AtomicU64::new(0),
            snapshot_version: AtomicU64::new(0),
            last_error: Mutex::new(None),
            outbox: Mutex::new(Outbox::default()),
            outbox_ready: Condvar::new(),
            sending: AtomicBool::new(false),
            sending_work: AtomicBool::new(false),
            tells_refused: AtomicBool::new(false),
            graph_rejections: AtomicU64::new(0),
            edits: Mutex::new(Edits::default()),
            session: super::new_token().chars().take(12).collect(),
            #[cfg(test)]
            hold: AtomicBool::new(false),
            new_backend: AtomicBool::new(false),
            standin_api: AtomicBool::new(false),
            no_sandbox_api: AtomicBool::new(false),
            request_tags: Mutex::default(),
        });
        let rt = Self {
            state: Arc::new(Mutex::new(State {
                graph: Graph::default(),
                graph_rev: 0,
                graph_history: Default::default(),
                nodes: HashMap::new(),
                requests: HashMap::new(),
                next_req: 0,
                total_turns: 0,
                total_usage: super::Usage::default(),
                group_turns: HashMap::new(),
                max_total_turns: crate::model::Limits::default().max_total_turns,
                backend_budget: None,
                backend_budget_warning: false,
                saving: Default::default(),
                create_graph: None,
                blocks: Default::default(),
                gate: Default::default(),
                defaults: Default::default(),
                models: Default::default(),
                trim_keep: Default::default(),
                ready: Default::default(),
                paused: false,
                port: 0,
            })),
            version: Arc::new(AtomicU64::new(0)),
            changed: Arc::default(),
            shutdown: Arc::new(AtomicBool::new(false)),
            server: None,
            remote: Some(binding.clone()),
            slots: Arc::default(),
            #[cfg(test)]
            threads: Arc::new(Mutex::new(Vec::new())),
        };
        let first = first_mirror(&binding.client, &binding.path("/mirror"), log_bytes)?;
        let mut backend_version = rt.apply_mirror(&first);
        binding.connected.store(true, Ordering::Relaxed);
        if first["graph_changes"].as_bool() == Some(true) {
            binding.new_backend.store(true, Ordering::Relaxed);
            binding.enqueue(Job::Reserve);
        }
        let sender = rt.clone();
        std::thread::spawn(move || {
            let b = sender.remote.clone().expect("mirror binding");
            // Waits while the backend is unreachable (see `next_job`).
            while let Some(job) = b.next_job() {
                // A send that never reached the backend (the tunnel just died) is kept and
                // retried, or handed to the next connection, as is what a stopping backend no longer
                // takes; any other refusal by the backend is final.
                let lost = match job {
                    Job::Post(rest, body) => match b.post_result(&rest, body.clone()) {
                        Err(e) if is_sent_again(&e) => Some(Job::Post(rest, body)),
                        Err(e) => {
                            if b.tells_refused.load(Ordering::Relaxed) {
                                b.note(format!("{} 실패: {}", action_name(&rest), action_error(&e)));
                            }
                            None
                        }
                        Ok(_) => None,
                    },
                    Job::PushGraph => sender.send_graph(&b).then_some(Job::PushGraph),
                    Job::Reserve => b.reserve_ids().then_some(Job::Reserve),
                };
                if let Some(job) = lost {
                    b.requeue_front(job);
                    std::thread::sleep(with_jitter(RESEND_WAIT, roll()));
                }
                b.sending_work.store(false, Ordering::Relaxed);
                b.sending.store(false, Ordering::Relaxed);
            }
        });
        let poller = rt.clone();
        std::thread::spawn(move || {
            let long =
                poller.remote.as_ref().unwrap().client.clone().with_timeout(Duration::from_secs(MIRROR_WAIT_S + 6));
            loop {
                let b = poller.remote.as_ref().unwrap();
                if b.stop.load(Ordering::Relaxed) {
                    break;
                }
                let logs: serde_json::Map<String, Value> =
                    poller.lock().nodes.iter().map(|(id, n)| (id.to_string(), json!(n.log_next_seq()))).collect();
                let have = b.request_tags.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let body = json!({
                    "version": backend_version, "wait_ms": MIRROR_WAIT_S * 1000, "logs": logs, "requests_have": have,
                });
                match long.call("POST", &b.path("/mirror"), Some(&body)) {
                    Ok(v) => {
                        if b.stop.load(Ordering::Relaxed) {
                            break;
                        }
                        backend_version = poller.apply_mirror(&v);
                        if !b.connected.swap(true, Ordering::Relaxed) {
                            *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            poller.bump();
                        }
                    }
                    Err(e) => {
                        if b.connected.swap(false, Ordering::Relaxed) {
                            *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(format!("백엔드 연결 끊김: {}", action_error(&e)));
                            poller.bump();
                        }
                        std::thread::sleep(with_jitter(REPOLL_WAIT, roll()));
                    }
                }
            }
        });
        Ok(rt)
    }

    /// Takes over what `old` (the same graph, mirrored over a connection that dropped) could
    /// not send yet, so edits and actions made just before a drop still arrive.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn adopt_unsent(&self, old: &AgentRuntime) {
        if let (Some(from), Some(to)) = (&old.remote, &self.remote)
            && from.graph_id == to.graph_id
        {
            from.hand_over(to);
            let mut s = self.lock();
            let e = to.edits.lock().unwrap_or_else(|e| e.into_inner());
            s.graph = e.visible();
        }
    }

    /// Waits until everything queued for the backend has been sent (tests check the backend
    /// right after an action). A send that timed out on a busy machine is sent again; this waits
    /// for that too.
    #[cfg(test)]
    pub fn wait_sent(&self) {
        let Some(b) = &self.remote else { return };
        let deadline = Instant::now() + Duration::from_secs(60);
        while (b.unsent() || b.sending.load(Ordering::Relaxed)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The backend binding, when this runtime is a mirror.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn binding(&self) -> Option<&Arc<Binding>> {
        self.remote.as_ref()
    }

    /// Whether the backend runs agents on another CLI through a long limit (quota-routing spec 5):
    /// an older one has no such settings in its graph, and the screen hides them (9).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn backend_has_standin(&self) -> bool {
        self.remote.as_ref().is_none_or(|b| b.standin_api.load(Ordering::Relaxed))
    }

    /// Whether the backend knows the `샌드박스 없이 실행` switch (security-gaps spec 8): an older
    /// one, even on this PC, would drop it, and the screen hides it.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn backend_has_no_sandbox(&self) -> bool {
        self.remote.as_ref().is_none_or(|b| b.no_sandbox_api.load(Ordering::Relaxed))
    }

    /// Reads `node`'s whole log from the backend, and how many older entries are lost. Blocks on
    /// the network. Fails on a backend that doesn't keep log files yet.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn fetch_full_log(&self, node: u64) -> anyhow::Result<(Vec<LogEntry>, u64)> {
        let b = self.remote.as_ref().ok_or_else(|| anyhow::anyhow!("no backend"))?;
        let client = b.client.clone().with_timeout(Duration::from_secs(30));
        collect_full_log(|since| client.call("GET", &b.path(&format!("/node/{node}/full_log?since={since}")), None))
    }

    /// Reads one earlier page through the binding shared by local and SSH-backed app views.
    #[allow(dead_code)] // The UI does not use this API in headless builds.
    pub fn fetch_older_log(&self, node: u64, before: u64, limit: usize) -> Result<OlderPage, String> {
        let binding = self.remote.as_ref().ok_or("no backend")?;
        let client = binding.client.clone().with_timeout(Duration::from_secs(30));
        let path = binding.path(&format!("/node/{node}/full_log?before={before}&limit={limit}"));
        let (status, body) = client.request_raw("GET", &path, None).map_err(|error| plain_error(&error))?;
        decode_older_page(status, &body)
    }

    /// One poll's wire payload, also used by the headless persistence tests.
    #[cfg(test)]
    pub(crate) fn apply_test_mirror(&self, value: &Value) -> u64 {
        self.apply_mirror(value)
    }

    /// Identifies this mirror's current backend baseline; local runtimes always return zero.
    /// Read alongside usage while holding the runtime state lock for a consistent snapshot.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn snapshot_generation(&self) -> u64 {
        self.remote.as_ref().map_or(0, |binding| binding.snapshot_generation.load(Ordering::Relaxed))
    }

    #[allow(dead_code)]
    pub fn is_mirror(&self) -> bool {
        self.remote.is_some()
    }

    /// Stops following the backend (its agents keep running).
    pub(super) fn detach(&self) {
        if let Some(b) = &self.remote {
            b.stop.store(true, Ordering::Relaxed);
        }
        self.shutdown.store(true, Ordering::Relaxed);
        self.wake_waiters();
    }

    /// Queues what the editor changed for the backend; the merged result comes back through the
    /// runtime's version like any other backend change. The editor keeps its edit meanwhile: the
    /// graph shown is the backend's with every diff not yet answered applied.
    pub(super) fn push_graph(&self, b: &Binding, graph: &mut Graph, seen_rev: &mut u64) {
        let mut s = self.lock();
        let mut e = b.edits.lock().unwrap_or_else(|e| e.into_inner());
        let (before, base_rev) = match e.view.take() {
            Some(view) => (view, e.view_rev),
            None => (s.graph.clone(), s.graph_rev),
        };
        // The backend deletes nothing made after the graph the editor last took: a connection
        // made since (after a restart, say) has no view of its own yet.
        let base_rev = base_rev.min(*seen_rev);
        // The editor's graph is the view now; what it was based on stays.
        e.view = Some(graph.clone());
        e.view_rev = base_rev;
        let Some(diff) = GraphDiff::between(&before, graph) else { return };
        let low = {
            for id in diff.added_ids() {
                e.pool.retain(|p| *p != id);
            }
            // Typing joins the diff before it that was not sent yet, so a slow connection does
            // not collect a diff for every key.
            let key = diff.single_text_field();
            let joins = key.is_some()
                && e.pending.back().is_some_and(|last| !last.closed && last.diff.single_text_field() == key);
            if joins {
                let last = e.pending.pop_back().expect("checked");
                if let Some(joined) = last.diff.then(diff) {
                    let base_rev = last.base_rev.min(base_rev);
                    e.pending.push_back(Pending { save_id: last.save_id, diff: joined, base_rev, closed: false });
                }
            } else {
                e.saves += 1;
                let save_id = format!("{}-{}", b.session, e.saves);
                e.pending.push_back(Pending { save_id, diff, base_rev, closed: false });
            }
            s.graph = e.visible();
            b.new_backend.load(Ordering::Relaxed) && e.pool.len() < POOL_LOW
        };
        drop(e);
        drop(s);
        b.enqueue(Job::PushGraph);
        if low {
            b.enqueue(Job::Reserve);
        }
    }

    /// The graph on screen and its revision, for an editor that takes it as its own. What it saves
    /// next is compared with this.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn editor_graph(&self) -> (Graph, u64) {
        let s = self.lock();
        if let Some(b) = &self.remote {
            b.note_editor_view(&s.graph, s.graph_rev);
        }
        (s.graph.clone(), s.graph_rev)
    }

    /// Gives the editor's graph the ids reserved with the backend, so what it creates can't take
    /// a number an agent makes meanwhile.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn fill_id_pool(&self, graph: &mut Graph) {
        let Some(b) = &self.remote else { return };
        if graph.id_pool.is_empty() {
            let e = b.edits.lock().unwrap_or_else(|e| e.into_inner());
            graph.id_pool =
                e.pool.iter().copied().filter(|id| graph.node(*id).is_none() && graph.group(*id).is_none()).collect();
        }
    }

    /// Sends the diffs waiting (on the sender thread) and adopts the merged result. Returns `true`
    /// when they never reached the backend and should be sent again.
    fn send_graph(&self, b: &Binding) -> bool {
        let new = b.new_backend.load(Ordering::Relaxed);
        let (batch, body) = {
            let mut e = b.edits.lock().unwrap_or_else(|e| e.into_inner());
            let mut batch: Vec<(String, GraphDiff, u64)> = Vec::new();
            let mut bytes = 0;
            for p in e.pending.iter_mut() {
                let size = serde_json::to_vec(&p.diff).map_or(0, |v| v.len());
                if !batch.is_empty() && bytes + size > SAVE_BATCH_BYTES {
                    break;
                }
                bytes += size;
                p.closed = true;
                batch.push((p.save_id.clone(), p.diff.clone(), p.base_rev));
            }
            if batch.is_empty() {
                return false;
            }
            let body = if new {
                let list: Vec<Value> = batch
                    .iter()
                    .map(|(id, diff, base_rev)| json!({ "save_id": id, "diff": diff, "base_rev": base_rev }))
                    .collect();
                json!({ "changes": list, "client": client_name() })
            } else {
                // A backend of 0.3.0 or older: the graph it sent last with these diffs applied,
                // and that graph's revision.
                let mut g = e.base.clone();
                for (_, diff, _) in &batch {
                    diff.apply(&mut g);
                }
                json!({ "graph": g, "seen_rev": e.base_rev })
            };
            (batch, body)
        };
        let answered = |s: &mut State, e: &mut Edits| {
            let ids: Vec<&str> = batch.iter().map(|(id, ..)| id.as_str()).collect();
            e.pending.retain(|p| !ids.contains(&p.save_id.as_str()));
            s.graph = e.visible();
        };
        match b.client.call("PUT", &b.path("/graph"), Some(&body)) {
            Ok(v) => {
                *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let merged = Graph::deserialize(&v["graph"]).ok();
                let rev = v["rev"].as_u64().or_else(|| v["graph_rev"].as_u64());
                let mut s = self.lock();
                let mut e = b.edits.lock().unwrap_or_else(|e| e.into_inner());
                if new {
                    for (id, ..) in &batch {
                        let r = v["results"].as_array().and_then(|rs| rs.iter().find(|r| r["save_id"] == id.as_str()));
                        let Some(r) = r else { continue };
                        if r["ok"].as_bool() == Some(false) {
                            b.graph_rejections.fetch_add(1, Ordering::Relaxed);
                            e.refused = true;
                            let why = r["error"].as_str().unwrap_or("알 수 없는 이유");
                            e.notes.push(format!("저장하지 못해서 되돌렸어요: {why}"));
                            continue;
                        }
                        for pair in r["renamed"].as_array().into_iter().flatten() {
                            if let (Some(old), Some(new)) = (pair[0].as_str(), pair[1].as_str()) {
                                e.notes.push(format!("이름이 겹쳐서 '{old}'을(를) '{new}'(으)로 바꿨어요"));
                            }
                        }
                        if let Some(n) = r["skipped"].as_u64().filter(|n| *n > 0) {
                            e.notes.push(format!("그 사이 구성이 바뀌어서 연결 {n}개를 넣지 못했어요"));
                        }
                        if let Some(n) = r["left_out"].as_u64().filter(|n| *n > 0) {
                            e.notes.push(format!("그 사이 같은 번호가 쓰여서 새로 만든 항목 {n}개를 넣지 못했어요"));
                        }
                        if let Some(n) = r["kept"].as_u64().filter(|n| *n > 0) {
                            e.notes.push(format!(
                                "그 사이 다른 쪽이 만들었거나 백엔드가 다시 시작해서, 지우려던 항목 {n}개는 지우지 않았어요"
                            ));
                        }
                    }
                }
                if let (Some(merged), Some(rev)) = (merged, rev)
                    && rev >= e.base_rev
                {
                    e.base = merged;
                    e.base_rev = rev;
                    s.graph_rev = s.graph_rev.max(rev);
                }
                answered(&mut s, &mut e);
                // More than one request takes: the rest goes next.
                let more = !e.pending.is_empty();
                drop(e);
                drop(s);
                if more {
                    b.enqueue(Job::PushGraph);
                }
                self.bump();
                false
            }
            Err(err) => {
                *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("그래프 저장 실패: {}", action_error(&err)));
                let again = is_sent_again(&err);
                if !again {
                    // Refused as a whole (an older backend, or one that took none of it): what was
                    // sent is dropped, and what the editor shows goes back to what the backend has.
                    b.graph_rejections.fetch_add(1, Ordering::Relaxed);
                    let mut s = self.lock();
                    let mut e = b.edits.lock().unwrap_or_else(|e| e.into_inner());
                    e.notes.push(format!("저장하지 못해서 되돌렸어요: {}", action_error(&err)));
                    e.refused = true;
                    answered(&mut s, &mut e);
                    let more = !e.pending.is_empty();
                    drop(e);
                    drop(s);
                    if more {
                        b.enqueue(Job::PushGraph);
                    }
                }
                self.bump();
                again
            }
        }
    }

    /// Folds one mirror response into the local state. Returns the backend's version.
    ///
    /// The UI thread renders from this same state lock, so everything is decoded first and the
    /// lock is held only to swap fields in. A response that brings nothing new (an empty
    /// long-poll at the same version) updates the state quietly, without a UI refresh.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub(super) fn apply_mirror(&self, v: &Value) -> u64 {
        let version = v["version"].as_u64().unwrap_or(0);
        let rev = v["graph_rev"].as_u64().unwrap_or(0);
        let known_rev = self.lock().graph_rev;
        let graph = if rev >= known_rev { Graph::deserialize(&v["graph"]).ok() } else { None };
        if let (Some(b), Some(limits)) = (&self.remote, v["graph"].get("limits")) {
            b.standin_api.store(limits.get("long_block").is_some(), Ordering::Relaxed);
        }
        // Every agent of a backend that knows the switch has the key; with no agent, nothing is known.
        if let (Some(b), Some(agent)) = (&self.remote, v["graph"]["nodes"].get(0)) {
            b.no_sandbox_api.store(agent.get("no_sandbox").is_some(), Ordering::Relaxed);
        }
        let total_usage: super::Usage = decode(&v["total_usage"]);
        let group_turns: HashMap<u64, u32> = decode(&v["group_turns"]);
        let mut requests = Vec::<Request>::deserialize(&v["requests"]).ok().map(|mut reqs| {
            for (req, raw) in reqs.iter_mut().zip(v["requests"].as_array().into_iter().flatten()) {
                req.started_ms_missing = raw.get("started_ms").is_none();
            }
            let last = reqs.iter().map(|r| r.id).max().unwrap_or(0);
            (last, reqs.into_iter().map(|r| (r.id, r)).collect::<HashMap<_, _>>())
        });
        // What the backend didn't send again, as this has it already.
        let same: Vec<u64> = decode(&v["requests_same"]);
        let mut tags: HashMap<u64, String> = decode(&v["request_tags"]);
        let mut lost_some = false;
        let nodes: Vec<MirrorNode> =
            v["nodes"].as_array().into_iter().flatten().filter_map(MirrorNode::decode).collect();
        // `None` from a backend without agents' graph edits.
        let graph_edits = v.get("graph_edits").map(super::graph_edits::decode_edits);

        let mut s = self.lock();
        let locked_at = Instant::now();
        let mut news = true;
        if let Some(binding) = &self.remote {
            let previous = binding.snapshot_version.load(Ordering::Relaxed);
            let generation = binding.snapshot_generation.load(Ordering::Relaxed);
            if generation == 0 || !binding.connected.load(Ordering::Relaxed) || version < previous {
                binding.snapshot_generation.fetch_add(1, Ordering::Relaxed);
            }
            binding.snapshot_version.store(version, Ordering::Relaxed);
            news = version != previous || binding.snapshot_generation.load(Ordering::Relaxed) != generation;
        }
        if let Some(g) = graph
            && rev >= s.graph_rev
        {
            news |= rev != s.graph_rev;
            s.graph = match &self.remote {
                Some(b) => {
                    // What the editor did that the backend has not answered yet stays on screen.
                    let mut e = b.edits.lock().unwrap_or_else(|e| e.into_inner());
                    if rev > e.base_rev {
                        for p in &mut e.pending {
                            p.closed = true;
                        }
                    }
                    e.base = g;
                    e.base_rev = rev;
                    e.visible()
                }
                None => g,
            };
            s.graph_rev = rev;
        }
        s.graph_history.mirror_edits(graph_edits);
        s.paused = v["paused"].as_bool().unwrap_or(false);
        s.total_turns = v["total_turns"].as_u64().unwrap_or(0) as u32;
        s.total_usage = total_usage;
        // Every client computes its guardrails from the same mirrored limits and usage.
        s.backend_budget = None;
        s.backend_budget_warning = false;
        s.max_total_turns = v["max_total_turns"].as_u64().unwrap_or(200) as u32;
        s.group_turns = group_turns;
        if let Some((last, reqs)) = &mut requests {
            for id in same {
                match s.requests.remove(&id) {
                    Some(r) => drop(reqs.insert(id, r)),
                    None => lost_some = true,
                }
                *last = (*last).max(id);
            }
            s.next_req = *last;
            // The old map is freed after the lock is released.
            std::mem::swap(&mut s.requests, reqs);
        }
        let seen: Vec<u64> = nodes.iter().map(|n| n.id).collect();
        news |= s.nodes.len() != seen.len() || seen.iter().any(|id| !s.nodes.contains_key(id));
        for n in nodes {
            let s = &mut *s;
            let keep = s.trim_keep.keeps(n.id).then_some(&mut s.trim_keep);
            let st = s.nodes.entry(n.id).or_insert_with(|| NodeState::new(String::new()));
            news |= n.apply(st, keep);
        }
        s.nodes.retain(|id, _| seen.contains(id));
        let held = locked_at.elapsed();
        drop(s);
        record_mirror_lock(held);
        if let Some(b) = &self.remote {
            let mut known = b.request_tags.lock().unwrap_or_else(|e| e.into_inner());
            // Unreadable ones (of a newer backend) are asked for again too, but with the next news:
            // at once would be over and over.
            if lost_some || requests.is_none() {
                tags.clear();
            } else {
                for id in decode::<Vec<u64>>(&v["requests_same"]) {
                    if let Some(tag) = known.remove(&id) {
                        tags.insert(id, tag);
                    }
                }
            }
            *known = tags;
        }
        if news {
            self.bump();
        }
        // One it should have isn't here: ask for all of them, without waiting for news.
        if lost_some && self.remote.is_some() { 0 } else { version }
    }

    /// The longest time a mirror update held the state lock, and how many updates there were,
    /// since the last call (for `AI_GRAPH_PERF`).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn take_mirror_lock_stats() -> (Duration, u64) {
        let max = MIRROR_LOCK_MAX_US.swap(0, Ordering::Relaxed);
        let count = MIRROR_LOCK_COUNT.swap(0, Ordering::Relaxed);
        (Duration::from_micros(max), count)
    }
}

static MIRROR_LOCK_MAX_US: AtomicU64 = AtomicU64::new(0);
static MIRROR_LOCK_COUNT: AtomicU64 = AtomicU64::new(0);

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn record_mirror_lock(held: Duration) {
    MIRROR_LOCK_MAX_US.fetch_max(held.as_micros() as u64, Ordering::Relaxed);
    MIRROR_LOCK_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Decodes `v` in place (no clone of the JSON tree), falling back to the default.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn decode<T: serde::de::DeserializeOwned + Default>(v: &Value) -> T {
    T::deserialize(v).unwrap_or_default()
}

#[allow(dead_code)] // The UI does not use this decoder in headless builds.
fn decode_older_page(status: u16, body: &str) -> Result<OlderPage, String> {
    if status == 404 {
        let value = serde_json::from_str::<Value>(body).ok();
        let message =
            value.as_ref().and_then(|value| value["error"].as_str().or_else(|| value.as_str())).unwrap_or(body).trim();
        return if message == "not found" {
            Ok(OlderPage { entries: Vec::new(), older: None, lost: 0 })
        } else {
            Err(message.into())
        };
    }
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {body}"));
    }
    let value: Value = serde_json::from_str(body).map_err(|error| format!("invalid log response: {error}"))?;
    let entries =
        Vec::<LogEntry>::deserialize(&value["entries"]).map_err(|error| format!("invalid log entries: {error}"))?;
    let older = value.get("older").map(|value| value.as_u64().ok_or("invalid older count")).transpose()?;
    Ok(OlderPage { entries, older, lost: value["lost"].as_u64().unwrap_or(0) })
}

/// Collects all pages before dropping earlier versions, including entries read before a rewrite.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(super) fn collect_full_log(
    mut fetch: impl FnMut(u64) -> anyhow::Result<Value>,
) -> anyhow::Result<(Vec<LogEntry>, u64)> {
    let mut log: Vec<LogEntry> = Vec::new();
    let mut since = 0;
    loop {
        let value = fetch(since)?;
        let entries = Vec::<LogEntry>::deserialize(&value["entries"])?;
        let next = entries.last().map(|entry| entry.seq + 1);
        log.extend(entries);
        match next {
            Some(next) if value["more"].as_bool() == Some(true) => since = next,
            _ => {
                drop_superseded(&mut log);
                return Ok((log, value["lost"].as_u64().unwrap_or(0)));
            }
        }
    }
}

/// One node of a mirror response, decoded before the state lock is taken.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
struct MirrorNode {
    id: u64,
    status: Status,
    turns: u32,
    usage: super::Usage,
    active: Option<u64>,
    session_id: Option<String>,
    queued: usize,
    inbox: VecDeque<InboxItem>,
    notices: Vec<Notice>,
    current: Option<InboxItem>,
    dropped_entries: u64,
    omitted_older: Option<u64>,
    log_file: Option<String>,
    resumed: bool,
    failure_kind: Option<super::health::FailureKind>,
    quota_retry_at_ms: Option<i64>,
    quota_known: bool,
    quota_since_ms: Option<i64>,
    held_by_block: bool,
    /// Another CLI runs it through a long limit (quota-routing spec 5.3); `None` from an older
    /// backend.
    standin: Option<super::Standin>,
    usage_by_runtime: std::collections::HashMap<crate::model::Runtime, super::RuntimeUsage>,
    turn_standin: bool,
    /// Why the running turn is being stopped, as far as the screen needs it: `Steer`, or
    /// `Stopped` for every other reason (steer spec 2).
    kill_reason: Option<KillReason>,
    retry: Option<super::types::RetryState>,
    draft: Option<LogEntry>,
    first_seq: Option<u64>,
    idle: Duration,
    log: Vec<LogEntry>,
    reset: bool,
    next_seq: Option<u64>,
    /// The backend's number of the turn running; an older backend doesn't say (0 then: the
    /// newest turn in the log is taken for it, `running_turn_of` in the activity panel).
    running_turn: u64,
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl MirrorNode {
    fn decode(n: &Value) -> Option<Self> {
        let u = &n["usage"];
        let usage = super::Usage {
            input_tokens: u["input_tokens"].as_u64().unwrap_or(0),
            output_tokens: u["output_tokens"].as_u64().unwrap_or(0),
            cost_usd: u["cost_usd"].as_f64().unwrap_or(0.0),
            has_usage: u["has_usage"].as_bool().unwrap_or(false),
            has_cost: u["has_cost"].as_bool().unwrap_or(false),
        };
        Some(Self {
            id: n["id"].as_u64()?,
            status: Status::from_label(n["status"].as_str().unwrap_or("idle")),
            turns: n["turns"].as_u64().unwrap_or(0) as u32,
            usage,
            active: n["active"].as_u64(),
            session_id: n["session_id"].as_str().map(String::from),
            // A backend that sends the inbox itself counts it there.
            queued: if n["inbox"].is_array() { 0 } else { n["queued"].as_u64().unwrap_or(0) as usize },
            inbox: decode(&n["inbox"]),
            notices: decode(&n["notices"]),
            current: {
                let first: Option<InboxItem> = decode(&n["current"]);
                let more: Vec<InboxItem> = decode(&n["current_more"]);
                if more.is_empty() {
                    first
                } else {
                    InboxItem::from_replies(first.iter().chain(&more).flat_map(InboxItem::replies).collect())
                }
            },
            dropped_entries: n["dropped_entries"].as_u64().unwrap_or(0),
            omitted_older: n["omitted_older"].as_u64(),
            log_file: n["log_file"].as_str().map(String::from),
            resumed: n["resumed"].as_bool().unwrap_or(false),
            failure_kind: decode(&n["failure_kind"]),
            quota_retry_at_ms: n["quota_retry_at_ms"].as_i64(),
            quota_known: n["quota_known"].as_bool().unwrap_or(false),
            quota_since_ms: n["quota_since_ms"].as_i64(),
            held_by_block: n["held_by_block"].as_bool().unwrap_or(false),
            // A run on a CLI this version doesn't know reads as none; such a CLI's usage is left
            // out, the rest kept (quota-routing spec 5.1).
            standin: decode(&n["standin"]),
            usage_by_runtime: super::standin::known_runtimes(decode(&n["usage_by_runtime"])),
            turn_standin: n["turn_standin"] == true,
            kill_reason: match (&n["steering"], &n["stopping"]) {
                (Value::Bool(true), _) => Some(KillReason::Steer),
                (_, Value::Bool(true)) => Some(KillReason::Stopped),
                _ => None,
            },
            retry: decode(&n["retry"]),
            draft: decode(&n["draft"]),
            first_seq: n["first_seq"].as_u64(),
            idle: Duration::from_millis(n["idle_ms"].as_u64().unwrap_or(0)),
            log: decode(&n["log"]),
            reset: n["reset"].as_bool().unwrap_or(false),
            next_seq: n["next_seq"].as_u64(),
            running_turn: n["running_turn"].as_u64().unwrap_or(0),
        })
    }

    /// Writes this node into `st`. Returns whether anything the UI shows changed, apart from the
    /// idle clock and usage (both only move along with other news). With `keep`, what is cut
    /// from the front of the log is kept for the editor's older history, and any other change
    /// of the front breaks it off (`docs/log-history-spec.md` 5.1).
    fn apply(self, st: &mut NodeState, mut keep: Option<&mut super::trimmed::TrimKeep>) -> bool {
        let omitted_older = self.omitted_older.unwrap_or(if self.reset { 0 } else { st.omitted_older });
        let news = st.status != self.status
            || st.turns != self.turns
            || st.active != self.active
            || st.session_id != self.session_id
            || st.mirror_queued != self.queued
            || st.inbox != self.inbox
            || st.notices != self.notices
            || st.current != self.current
            || st.dropped_entries != self.dropped_entries
            || st.omitted_older != omitted_older
            || st.resumed != self.resumed
            || st.failure_kind != self.failure_kind
            || st.quota_retry_at_ms != self.quota_retry_at_ms
            || st.quota_known != self.quota_known
            || st.quota_since_ms != self.quota_since_ms
            || st.held_by_block != self.held_by_block
            || st.standin != self.standin
            || st.usage_by_runtime != self.usage_by_runtime
            || st.turn_standin != self.turn_standin
            || st.kill_reason != self.kill_reason
            || st.retry != self.retry
            || st.draft.as_ref().map(|d| &d.text) != self.draft.as_ref().map(|d| &d.text)
            || st.turn_seq != self.running_turn
            || self.reset
            || !self.log.is_empty();
        let resent = self.log.iter().any(|e| e.kind == LogKind::UserIn && e.req_id.is_some());
        st.status = self.status;
        st.turns = self.turns;
        st.usage = self.usage;
        st.active = self.active;
        st.session_id = self.session_id;
        st.mirror_queued = self.queued;
        st.inbox = self.inbox;
        st.notices = self.notices;
        st.current = self.current;
        st.dropped_entries = self.dropped_entries;
        st.omitted_older = omitted_older;
        st.log_file = self.log_file;
        st.resumed = self.resumed;
        st.failure_kind = self.failure_kind;
        st.quota_retry_at_ms = self.quota_retry_at_ms;
        st.quota_known = self.quota_known;
        st.quota_since_ms = self.quota_since_ms;
        st.held_by_block = self.held_by_block;
        st.standin = self.standin;
        st.usage_by_runtime = self.usage_by_runtime;
        st.turn_standin = self.turn_standin;
        st.kill_reason = self.kill_reason;
        st.retry = self.retry;
        st.draft = self.draft;
        // `running_turn()` reads it while the node runs.
        st.turn_seq = self.running_turn;
        // The backend let go of its oldest entries: the same cut, from its side.
        if let Some(first) = self.first_seq {
            let cut = st.log.partition_point(|e| e.seq < first);
            let cut = st.log.drain(..cut);
            match keep.as_deref_mut() {
                Some(keep) if !self.reset => keep.cut(cut),
                _ => drop(cut),
            }
        }
        st.last_activity = Instant::now().checked_sub(self.idle).unwrap_or_else(Instant::now);
        if self.reset {
            st.log = self.log;
            if let Some(keep) = keep.as_deref_mut() {
                keep.break_off();
            }
        } else {
            let next = st.log.last().map_or(0, |l| l.seq + 1);
            st.log.extend(self.log.into_iter().filter(|e| e.seq >= next));
        }
        if resent {
            let first = st.log.first().map(|e| e.seq);
            drop_superseded(&mut st.log);
            if st.log.first().map(|e| e.seq) != first
                && let Some(keep) = keep.as_deref_mut()
            {
                keep.break_off();
            }
        }
        if st.log.len() > MAX_MIRROR_LOG {
            let drop_n = st.log.len() - MAX_MIRROR_LOG;
            let cut = st.log.drain(..drop_n);
            match keep {
                Some(keep) => keep.cut(cut),
                None => drop(cut),
            }
        }
        st.next_seq = self.next_seq.unwrap_or_else(|| st.log.last().map_or(0, |e| e.seq + 1));
        news
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long a test waits for something to happen, and how long its requests may take in all.
    /// A real client gives up after 5 s; a test machine under load can take longer than that to
    /// answer, which is no failure of the code tested.
    const TEST_TIMEOUT: Duration = Duration::from_secs(60);

    fn test_client(port: u16, token: String) -> RemoteClient {
        RemoteClient::new(port, token).with_timeout(TEST_TIMEOUT)
    }

    /// The wait in ms before each piece, and the piece.
    type Pieces = Vec<(u64, Vec<u8>)>;

    /// A backend on a port of its own that answers each request in turn with `answer`: pieces, each
    /// sent after its wait. After them the connection stays open and silent if `stall`.
    fn slow_backend(answers: Vec<(Pieces, bool)>) -> (u16, Arc<AtomicU64>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(AtomicU64::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for (pieces, stall) in answers {
                let Ok((mut c, _)) = listener.accept() else { return };
                count.fetch_add(1, Ordering::Relaxed);
                // The whole request: closing on unread bytes would reset the connection.
                c.set_read_timeout(Some(Duration::from_millis(50))).ok();
                let mut request = [0; 4096];
                while c.read(&mut request).is_ok_and(|n| n > 0) {}
                for (wait_ms, piece) in pieces {
                    std::thread::sleep(Duration::from_millis(wait_ms));
                    if c.write_all(&piece).is_err() {
                        break;
                    }
                }
                if stall {
                    held.push(c);
                }
            }
            std::thread::sleep(Duration::from_secs(20));
            drop(held);
        });
        (port, asked)
    }

    /// `usage_snapshot` as an HTTP answer in ten pieces, 100 ms apart.
    fn slow_snapshot() -> Pieces {
        let body = usage_snapshot(1, 5).to_string();
        let whole = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes();
        whole.chunks(whole.len().div_ceil(10)).map(|p| (100, p.to_vec())).collect()
    }

    /// Request 597: a large graph over a slow line. The answer takes twice the limit in all, and
    /// something comes all the time.
    #[test]
    fn a_graph_that_comes_slowly_but_steadily_opens() {
        let (port, asked) = slow_backend(vec![(slow_snapshot(), false)]);
        let client = RemoteClient::new(port, "t".into()).with_timeout(Duration::from_millis(500));
        let start = Instant::now();
        let rt = AgentRuntime::attach(client, "g").unwrap();
        assert!(start.elapsed() > Duration::from_millis(900), "it took longer than the limit");
        assert_eq!(rt.lock().total_usage.input_tokens, 5);
        assert!(asked.load(Ordering::Relaxed) >= 1);
        rt.shutdown();
    }

    #[test]
    fn a_backend_that_stops_halfway_is_noticed_in_time_and_told_in_plain_words() {
        let half = || (slow_snapshot().into_iter().take(3).collect::<Vec<_>>(), true);
        let (port, _) = slow_backend(vec![half()]);
        let client = RemoteClient::new(port, "secret".into()).with_timeout(Duration::from_millis(500));
        let start = Instant::now();
        let e = client.call("POST", "/api/g/g/mirror", None).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
        assert!(timed_out(&e) && is_sent_again(&e), "{e:#}");
        assert_eq!(plain_error(&e), "백엔드의 응답이 너무 늦어요. 잠시 뒤 다시 시도해 주세요");
        // The log has the rest.
        assert!(format!("{e:#}").contains("/api/g/g/mirror") && !format!("{e:#}").contains("secret"));
    }

    #[test]
    fn opening_a_graph_asks_again_when_nothing_came_in_time_and_gives_up_after_the_third() {
        let silent = || (Vec::new(), true);
        let limit = Duration::from_millis(400);
        let (port, asked) = slow_backend(vec![silent(), silent(), (slow_snapshot(), false)]);
        let rt = AgentRuntime::attach(RemoteClient::new(port, "t".into()).with_timeout(limit), "g").unwrap();
        assert!(asked.load(Ordering::Relaxed) >= 3);
        rt.shutdown();

        let (port, asked) = slow_backend((0..9).map(|_| silent()).collect());
        let e = AgentRuntime::attach(RemoteClient::new(port, "t".into()).with_timeout(limit), "g").err().unwrap();
        assert!(timed_out(&e));
        assert_eq!(asked.load(Ordering::Relaxed), 3);

        // What the backend refused is not asked again.
        let gone = b"HTTP/1.1 404 Not Found\r\nContent-Length: 16\r\n\r\n{\"error\":\"gone\"}".to_vec();
        let (port, asked) = slow_backend((0..3).map(|_| (vec![(0, gone.clone())], false)).collect());
        let e =
            AgentRuntime::attach(RemoteClient::new(port, "t".into()).with_timeout(TEST_TIMEOUT), "g").err().unwrap();
        assert_eq!((plain_error(&e).as_str(), asked.load(Ordering::Relaxed)), ("gone", 1));
    }

    #[test]
    fn an_answer_has_an_upper_limit_and_a_part_of_one_is_not_taken_for_it() {
        let (port, _) = slow_backend(vec![(slow_snapshot(), false)]);
        let client = RemoteClient::new(port, "t".into())
            .with_timeout(Duration::from_millis(300))
            .with_whole_limit(Duration::from_millis(500));
        let e = client.call("GET", "/x", None).unwrap_err();
        assert!(format!("{e:#}").contains("longer than"), "{e:#}");
        assert!(!timed_out(&e), "opening a graph doesn't start such an answer over");
        assert!(plain_error(&e).starts_with("백엔드의 응답이 너무 늦어요"));

        let cut = slow_snapshot().into_iter().take(9).collect();
        let (port, _) = slow_backend(vec![(cut, false)]);
        let before = Instant::now();
        let client = RemoteClient::new(port, "t".into()).with_timeout(TEST_TIMEOUT);
        let e = client.request_raw_bytes("GET", "/x", None).unwrap_err();
        assert!(format!("{e:#}").contains("cut off"), "{e:#}");
        // A status poll that failed meanwhile: held up by that answer, or really failed.
        let late = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        assert!(client.clone().held_up(&late, before) && !client.held_up(&late, Instant::now()));
        assert!(!client.held_up(&RemoteApiError::refused(401, "no").into(), before), "answered, but refused");
    }

    /// Requests the backend says are the same stay as they are here; one that isn't here has the
    /// mirror ask for all of them.
    #[test]
    fn requests_that_did_not_change_are_kept_and_a_missing_one_is_asked_for() {
        let mut rt = AgentRuntime::inert();
        let b = Arc::new(binding("g"));
        rt.remote = Some(b.clone());
        let request = |id: u64, text: &str| Request { id, content: text.into(), ..Default::default() };
        let tags = || b.request_tags.lock().unwrap().clone();
        let mut v = usage_snapshot(100, 0);
        v["requests"] = json!([request(1, "one"), request(2, "two")]);
        v["request_tags"] = json!({ "1": "a", "2": "b" });
        assert_eq!(rt.apply_mirror(&v), 100);

        let mut v = usage_snapshot(101, 0);
        v["requests"] = json!([request(1, "changed")]);
        v["request_tags"] = json!({ "1": "c" });
        v["requests_same"] = json!([2]);
        assert_eq!(rt.apply_mirror(&v), 101);
        let text = |id: u64| rt.lock().requests[&id].content.clone();
        assert_eq!((text(1), text(2)), ("changed".into(), "two".into()));
        assert_eq!(rt.lock().next_req, 2);
        assert_eq!(tags(), HashMap::from([(1, "c".into()), (2, "b".into())]));

        // 1 was pruned there; 9 never came here.
        let mut v = usage_snapshot(102, 0);
        v["requests_same"] = json!([2, 9]);
        assert_eq!(rt.apply_mirror(&v), 0, "the next poll is answered at once");
        assert!(tags().is_empty(), "and with all requests");
        assert!(!rt.lock().requests.contains_key(&1));

        // A newer backend's that this app can't read: no rush, as asking again won't help.
        let mut v = usage_snapshot(103, 0);
        v["requests"] = json!([{ "id": "not a number" }]);
        v["request_tags"] = json!({ "1": "a" });
        assert_eq!(rt.apply_mirror(&v), 103);
        assert!(tags().is_empty());

        // An older backend sends them all, without tags.
        let mut v = usage_snapshot(103, 0);
        v["requests"] = json!([request(3, "three")]);
        assert_eq!(rt.apply_mirror(&v), 103);
        assert_eq!(rt.lock().requests.keys().copied().collect::<Vec<_>>(), [3]);
        assert!(tags().is_empty());
    }

    #[test]
    fn older_log_client_decodes_pages_and_recognizes_old_backends() {
        let entry = LogEntry { seq: 7, text: "entry".into(), ..Default::default() };
        let body = json!({"entries":[entry],"older":9,"lost":4}).to_string();
        let page = decode_older_page(200, &body).unwrap();
        assert_eq!(page.entries[0].seq, 7);
        assert_eq!(page.older, Some(9));
        assert_eq!(page.lost, 4);
        let old = decode_older_page(200, &json!({"entries":[],"lost":5}).to_string()).unwrap();
        assert_eq!(old.older, None);
        assert_eq!(old.lost, 5);
    }

    #[test]
    fn older_log_client_only_treats_missing_routes_as_old_backends() {
        for body in ["not found", r#"{"error":"not found"}"#, r#""not found""#] {
            let page = decode_older_page(404, body).unwrap();
            assert!(page.entries.is_empty());
            assert_eq!(page.older, None);
            assert_eq!(page.lost, 0);
        }
        for message in ["unknown graph \"gone\"", "unknown node", "unknown node 7", "no route", "unrelated error"] {
            for body in [message.to_string(), json!({"error": message}).to_string()] {
                assert_eq!(decode_older_page(404, &body).map(|_| ()), Err(message.to_string()), "body: {body}");
            }
        }
        assert!(decode_older_page(404, "<html>not found</html>").is_err());
    }

    #[test]
    fn older_log_client_reports_malformed_pages_and_other_http_failures() {
        for body in [
            "not json",
            r#"{"entries":"wrong","older":0}"#,
            r#"{"entries":[],"older":null}"#,
            r#"{"entries":[],"older":-1}"#,
        ] {
            assert!(decode_older_page(200, body).is_err());
        }
        let error = decode_older_page(503, r#"{"error":"unavailable"}"#).unwrap_err();
        assert!(error.contains("503") && error.contains("unavailable"));
    }

    #[test]
    fn older_log_reader_requires_a_binding_without_contacting_a_live_backend() {
        let rt = AgentRuntime::inert();
        assert_eq!(rt.fetch_older_log(1, 10, 500).unwrap_err(), "no backend");
    }

    #[test]
    fn omitted_older_changes_are_visible_to_the_mirror() {
        let mut node = NodeState::new("test".into());
        let payload = json!({"id":1,"status":"idle","omitted_older":42,"log":[]});
        assert!(MirrorNode::decode(&payload).unwrap().apply(&mut node, None));
        assert_eq!(node.omitted_older, 42);
    }

    /// Quota-routing spec 5.1: a CLI a later backend added reads as not there, the rest as sent.
    #[test]
    fn a_mirror_leaves_out_a_cli_this_version_doesnt_know() {
        use crate::model::Runtime;
        let run = |runtime: &str, block: &str| {
            json!({"runtime": runtime, "model": "", "since_ms": 1,
                   "block": {"runtime": block, "scope": "account", "reset_ms": 2}})
        };
        let usage = json!({"ClaudeCli": {"turns": 2}, "FutureCli": {"turns": 3}, "Agy": {"turns": 4}});
        let mut node = NodeState::new("test".into());
        let payload = json!({"id": 1, "standin": run("ClaudeCli", "CodexCli"), "usage_by_runtime": usage});
        MirrorNode::decode(&payload).unwrap().apply(&mut node, None);
        assert_eq!(
            node.standin.as_ref().map(|st| (st.runtime, st.block.runtime)),
            Some((Runtime::ClaudeCli, Runtime::CodexCli))
        );
        let mut turns: Vec<_> = node.usage_by_runtime.iter().map(|(rt, u)| (*rt, u.turns)).collect();
        turns.sort_by_key(|(rt, _)| rt.label());
        assert_eq!(turns, [(Runtime::Agy, 4), (Runtime::ClaudeCli, 2)]);
        for (runtime, block) in [("FutureCli", "CodexCli"), ("ClaudeCli", "FutureCli")] {
            let payload = json!({"id": 1, "standin": run(runtime, block)});
            MirrorNode::decode(&payload).unwrap().apply(&mut node, None);
            assert!(node.standin.is_none(), "{runtime} for {block}");
        }
    }

    #[test]
    fn omitted_older_survives_incremental_updates_and_resets_when_a_reset_omits_it() {
        let mut node = NodeState::new("test".into());
        assert_eq!(node.omitted_older, 0);
        MirrorNode::decode(&json!({"id":1,"reset":true,"omitted_older":12})).unwrap().apply(&mut node, None);
        assert_eq!(node.omitted_older, 12);
        MirrorNode::decode(&json!({"id":1})).unwrap().apply(&mut node, None);
        assert_eq!(node.omitted_older, 12);
        MirrorNode::decode(&json!({"id":1,"reset":true})).unwrap().apply(&mut node, None);
        assert_eq!(node.omitted_older, 0);
        node.omitted_older = 5;
        node.clear_log();
        assert_eq!(node.omitted_older, 0);
    }

    #[test]
    fn omitted_older_is_not_saved_in_a_project() {
        let rt = AgentRuntime::inert();
        let mut graph = Graph::default();
        let node = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        rt.sync_graph(&graph);
        rt.lock().nodes.get_mut(&node).unwrap().omitted_older = 17;
        let saved = serde_json::to_string(&rt.snapshot(&graph)).unwrap();
        assert!(!saved.contains("omitted_older"));
    }

    #[test]
    fn resumed_marker_clears_when_the_backend_sends_false() {
        let mut node = NodeState::new("test".into());
        let mut payload = json!({"id": 1, "status": "idle", "resumed": true, "inbox": []});
        assert!(MirrorNode::decode(&payload).unwrap().apply(&mut node, None));
        assert!(node.resumed);
        payload["resumed"] = json!(false);
        assert!(MirrorNode::decode(&payload).unwrap().apply(&mut node, None));
        assert!(!node.resumed);
        assert!(!MirrorNode::decode(&payload).unwrap().apply(&mut node, None));
    }

    fn binding(graph_id: &str) -> Binding {
        Binding {
            client: RemoteClient::new(1, "t".into()),
            graph_id: graph_id.into(),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(true),
            snapshot_generation: AtomicU64::new(0),
            snapshot_version: AtomicU64::new(0),
            last_error: Mutex::new(None),
            outbox: Mutex::new(Outbox::default()),
            outbox_ready: Condvar::new(),
            sending: AtomicBool::new(false),
            sending_work: AtomicBool::new(false),
            tells_refused: AtomicBool::new(false),
            graph_rejections: AtomicU64::new(0),
            edits: Mutex::new(Edits::default()),
            session: super::super::new_token().chars().take(12).collect(),
            #[cfg(test)]
            hold: AtomicBool::new(false),
            new_backend: AtomicBool::new(false),
            standin_api: AtomicBool::new(false),
            no_sandbox_api: AtomicBool::new(false),
            request_tags: Mutex::default(),
        }
    }

    fn graph(name: &str) -> Graph {
        Graph { workspace: name.into(), ..Graph::default() }
    }

    fn usage_snapshot(version: u64, tokens: u64) -> Value {
        let mut graph = graph("snapshot");
        let id = graph.add_agent(crate::model::Runtime::ClaudeCli, 0.0, 0.0);
        graph.limits.max_tokens = 1000;
        graph.limits.max_cost_usd = 0.0;
        json!({
            "version": version,
            "graph_rev": version,
            "graph": graph,
            "total_turns": 0,
            "total_usage": { "input_tokens": tokens, "has_usage": true },
            "max_total_turns": 200,
            "requests": [],
            "nodes": [{
                "id": id,
                "status": "idle",
                "next_seq": 501,
                "log": [{ "seq": 500, "time": "12:00:00", "kind": "System", "text": "before reset" }],
            }],
            "budget_fraction": 99.0,
            "budget_warning": true,
        })
    }

    /// Steer spec 2: the screen judges `지금 전하기` by the same function as the backend.
    #[test]
    fn why_a_turn_is_being_stopped_comes_over_as_far_as_steering_needs_it() {
        use crate::runtime::{SteerRefusal, steer_allowed};
        let mut rt = AgentRuntime::inert();
        rt.remote = Some(Arc::new(binding("g")));
        let mut rev = 100;
        let mut judged = |fields: Value| {
            rev += 1;
            let mut v = usage_snapshot(rev, 0);
            let node = &mut v["nodes"][0];
            node["status"] = json!("running");
            node["active"] = json!(7);
            for (k, x) in fields.as_object().unwrap() {
                node[k] = x.clone();
            }
            rt.apply_mirror(&v);
            let s = rt.lock();
            let (id, st) = s.nodes.iter().next().unwrap();
            (steer_allowed(*id, st, &s.requests, None), st.steering())
        };
        assert_eq!(judged(json!({})), (Ok(()), false), "an older backend, or nothing being stopped");
        assert_eq!(judged(json!({ "steering": true, "stopping": false })), (Ok(()), true));
        assert_eq!(judged(json!({ "steering": false, "stopping": true })), (Err(SteerRefusal::Stopping), false));
        assert_eq!(judged(json!({ "turn_standin": true })), (Err(SteerRefusal::StandingIn), false));
        assert_eq!(judged(json!({ "steering": false, "stopping": false })), (Ok(()), false), "it goes away again");
        assert_eq!(judged(json!({ "status": "waiting" })).0, Err(SteerRefusal::NotWorking));
    }

    /// Steer spec 6, S7: what a backend adds is passed over by an app that doesn't know it.
    #[test]
    fn a_mirror_with_fields_of_a_newer_backend_still_reads() {
        let mut rt = AgentRuntime::inert();
        rt.remote = Some(Arc::new(binding("g")));
        let mut v = usage_snapshot(100, 0);
        v["nodes"][0]["steering_like"] = json!(true);
        let request = Request { id: 7, joined_into: Some(5), ..Default::default() };
        let mut request = serde_json::to_value(&request).unwrap();
        request["newer"] = json!({ "x": 1 });
        v["requests"] = json!([request]);
        let line = LogEntry { seq: 501, kind: LogKind::UserIn, joined: true, ..Default::default() };
        let mut line = serde_json::to_value(&line).unwrap();
        line["newer"] = json!(1);
        v["nodes"][0]["log"] = json!([line]);
        rt.apply_mirror(&v);
        let s = rt.lock();
        assert_eq!(s.requests[&7].joined_into, Some(5));
        assert!(s.nodes.values().next().unwrap().log.iter().any(|e| e.joined));
        // Without them nothing is written, as before.
        assert!(serde_json::to_value(Request::default()).unwrap().get("joined_into").is_none());
        assert!(serde_json::to_value(LogEntry::default()).unwrap().get("joined").is_none());
    }

    /// Security-gaps spec 8: the switch comes from the backend with its agents; a backend whose
    /// agents lack the key doesn't know it, and the screen hides it.
    #[test]
    fn the_no_sandbox_switch_comes_over_and_an_older_backend_hides_it() {
        assert!(AgentRuntime::inert().backend_has_no_sandbox(), "a graph run here knows it");
        let mut rt = AgentRuntime::inert();
        let binding = Arc::new(binding("g"));
        rt.remote = Some(binding.clone());
        assert!(!rt.backend_has_no_sandbox(), "not known before the first answer");
        let mut v = usage_snapshot(100, 0);
        v["graph"]["nodes"][0]["runtime"] = json!("CodexCli");
        v["graph"]["nodes"][0]["no_sandbox"] = json!(true);
        rt.apply_mirror(&v);
        assert!(rt.backend_has_no_sandbox());
        assert!(rt.lock().graph.nodes[0].no_sandbox);
        // What the app sends back has it.
        let sent = serde_json::to_value(&rt.lock().graph).unwrap();
        assert_eq!(sent["nodes"][0]["no_sandbox"], json!(true));

        let mut old = usage_snapshot(101, 0);
        old["graph"]["nodes"][0].as_object_mut().unwrap().remove("no_sandbox");
        rt.apply_mirror(&old);
        assert!(!rt.backend_has_no_sandbox());
        assert!(!rt.lock().graph.nodes[0].no_sandbox);
        // A graph without agents says nothing either way.
        let mut empty = usage_snapshot(102, 0);
        empty["graph"]["nodes"] = json!([]);
        rt.apply_mirror(&empty);
        assert!(!rt.backend_has_no_sandbox());
    }

    #[test]
    fn snapshot_generation_tracks_backend_baselines_without_treating_log_resets_as_reconnects() {
        let mut rt = AgentRuntime::inert();
        assert_eq!(rt.snapshot_generation(), 0, "a local runtime has no backend baseline");
        let binding = Arc::new(binding("g"));
        binding.connected.store(false, Ordering::Relaxed);
        rt.remote = Some(binding.clone());
        assert_eq!(rt.snapshot_generation(), 0);

        assert_eq!(rt.apply_mirror(&usage_snapshot(100, 900)), 100);
        {
            let s = rt.lock();
            // The UI reads generation and usage under this same lock, even for an initially high baseline.
            assert_eq!(rt.snapshot_generation(), 1);
            assert_eq!(binding.snapshot_version.load(Ordering::Relaxed), 100);
            assert_eq!(s.total_usage.input_tokens, 900);
            assert_eq!(s.budget_fraction(), Some(0.9), "ignore the backend's bogus 99.0 fraction");
            assert!(s.backend_budget.is_none());
            assert!(!s.backend_budget_warning);
        }
        binding.connected.store(true, Ordering::Relaxed);

        rt.apply_mirror(&usage_snapshot(101, 950));
        assert_eq!(rt.snapshot_generation(), 1, "an ordinary poll keeps the baseline");
        let mut reset = usage_snapshot(102, 1000);
        reset["nodes"][0]["reset"] = json!(true);
        reset["nodes"][0]["first_seq"] = json!(0);
        reset["nodes"][0]["next_seq"] = json!(1);
        reset["nodes"][0]["log"] = json!([{ "seq": 0, "time": "12:00:01", "kind": "System", "text": "after reset" }]);
        rt.apply_mirror(&reset);
        {
            let s = rt.lock();
            assert_eq!(rt.snapshot_generation(), 1, "a log reset must not hide a real budget crossing");
            assert_eq!(s.budget_fraction(), Some(1.0));
            let node = s.nodes.values().next().unwrap();
            assert_eq!(node.log.len(), 1);
            assert_eq!(node.log[0].text, "after reset");
            assert_eq!(node.log_next_seq(), 1);
        }

        binding.mark_disconnected("test reconnect");
        assert_eq!(rt.snapshot_generation(), 1, "a drop alone does not apply a new usage snapshot");
        rt.apply_mirror(&usage_snapshot(103, 1500));
        {
            let s = rt.lock();
            assert_eq!(rt.snapshot_generation(), 2);
            assert_eq!(s.total_usage.input_tokens, 1500);
            assert_eq!(s.budget_fraction(), Some(1.5));
        }
        binding.connected.store(true, Ordering::Relaxed);
        rt.apply_mirror(&usage_snapshot(104, 1600));
        assert_eq!(rt.snapshot_generation(), 2);

        rt.apply_mirror(&usage_snapshot(2, 800));
        {
            let s = rt.lock();
            assert_eq!(rt.snapshot_generation(), 3, "a backend version rollback establishes a new baseline");
            assert_eq!(binding.snapshot_version.load(Ordering::Relaxed), 2);
            assert_eq!(s.total_usage.input_tokens, 800);
            assert_eq!(s.budget_fraction(), Some(0.8));
        }
        rt.apply_mirror(&usage_snapshot(2, 850));
        assert_eq!(rt.snapshot_generation(), 3, "equal backend versions do not create a new baseline");
    }

    #[test]
    fn graph_pushes_coalesce_and_actions_keep_their_order() {
        let b = binding("g");
        b.enqueue(Job::PushGraph);
        b.post("/node/1/stop", json!({}));
        b.enqueue(Job::PushGraph);
        b.enqueue(Job::PushGraph);
        // One push (it sends every diff waiting), then the stop.
        assert!(matches!(b.next_job().unwrap(), Job::PushGraph));
        assert!(matches!(b.next_job().unwrap(), Job::Post(ref p, _) if p == "/node/1/stop"));
        assert!(!b.unsent());
    }

    #[test]
    fn unsent_work_moves_to_the_next_connection_ahead_of_newer_work() {
        let (old, new) = (binding("g"), Arc::new(binding("g")));
        old.post("/node/1/stop", json!({}));
        old.edits.lock().unwrap().pending.push_back(Pending {
            save_id: "old-1".into(),
            diff: GraphDiff::between(&graph("a"), &graph("edit")).unwrap(),
            base_rev: 0,
            closed: true,
        });
        new.post("/node/2/reset", json!({}));
        old.hand_over(&new);
        assert!(!old.unsent());
        assert!(matches!(new.next_job().unwrap(), Job::Post(ref p, _) if p == "/node/1/stop"));
        assert!(matches!(new.next_job().unwrap(), Job::PushGraph), "the diffs not answered are sent again");
        assert!(matches!(new.next_job().unwrap(), Job::Post(ref p, _) if p == "/node/2/reset"));
        let kept: Vec<String> = new.edits.lock().unwrap().pending.iter().map(|p| p.save_id.clone()).collect();
        assert_eq!(kept, ["old-1"], "with the same id, so one that did arrive is not applied twice");
    }

    #[test]
    fn a_send_that_fails_after_the_handover_follows_to_the_new_connection() {
        let (old, new) = (binding("g"), Arc::new(binding("g")));
        old.post("/node/1/stop", json!({}));
        // The sender took the stop, then the tunnel died; the handover happens meanwhile.
        let in_flight = old.next_job().unwrap();
        old.hand_over(&new);
        old.requeue_front(in_flight);
        assert!(!old.unsent(), "nothing may be left behind on the dead connection");
        assert!(matches!(new.next_job().unwrap(), Job::Post(ref p, _) if p == "/node/1/stop"));
    }

    /// The reconnect path end to end over real HTTP: edits made while the backend is gone are
    /// held, handed to the mirror of the new connection (as the app does after a reconnect,
    /// `adopt_unsent`), and arrive.
    #[test]
    fn edits_made_while_the_backend_is_gone_arrive_after_reconnecting() {
        use crate::model::Runtime;
        use crate::remote::RemoteServer;

        let dir = std::env::temp_dir().join(format!("aig-reconnect-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let store = crate::store::Store::in_dir(dir.clone());
        let mut index = crate::store::StoreIndex::default();
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        g.node_mut(node).unwrap().max_turns = 0; // never launches a CLI
        let meta =
            store.create_graph(&mut index, "", "t", &crate::model::Project { graph: g, ..Default::default() }).unwrap();
        let hub = crate::daemon::Hub::open(store).unwrap();
        let backend_rt = hub.graph(&meta.id).unwrap().rt.clone();
        let first = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        let token = first.token().to_string();
        let old = AgentRuntime::attach(test_client(first.port(), token.clone()), &meta.id).unwrap();

        // The connection dies (the tunnel's server side goes away), then the user edits.
        first.stop();
        let mut edited = old.lock().graph.clone();
        let mut rev = old.lock().graph_rev;
        let second = edited.add_agent(Runtime::CodexCli, 100.0, 0.0);
        edited.node_mut(second).unwrap().name = "made-offline".into();
        old.sync_editor(&mut edited, &mut rev);
        old.set_archived(node, true);
        let b = old.binding().unwrap().clone();
        let deadline = Instant::now() + TEST_TIMEOUT;
        // The sender tried, found nobody, and kept both for later.
        while (b.is_connected() || b.sending.load(Ordering::Relaxed)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!b.is_connected(), "a dead backend must be noticed");
        assert!(b.unsent(), "the edit and the action must be held, not dropped");
        assert!(backend_rt.lock().graph.node(second).is_none());

        // Reconnect: a new server (another port, as a new tunnel has), a new mirror, the handover.
        let again = RemoteServer::start("127.0.0.1:0", Some(token.clone()), hub.clone()).unwrap();
        let new = AgentRuntime::attach(test_client(again.port(), token), &meta.id).unwrap();
        new.adopt_unsent(&old);
        old.shutdown();
        new.wait_sent();

        let s = backend_rt.lock();
        assert!(s.graph.node(second).is_some_and(|n| n.name == "made-offline"), "the offline edit arrived");
        assert!(s.graph.node(node).is_some_and(|n| n.archived), "the offline action arrived");
        drop(s);
        new.shutdown();
        again.stop();
        hub.shutdown();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_undelivered_job_goes_back_first() {
        let b = binding("g");
        b.post("/node/2/reset", json!({}));
        b.enqueue(Job::PushGraph);
        // The stop and a push failed on a dead tunnel.
        b.requeue_front(Job::Post("/node/1/stop".into(), json!({})));
        b.requeue_front(Job::PushGraph);
        assert!(matches!(b.next_job().unwrap(), Job::Post(ref p, _) if p == "/node/1/stop"));
        assert!(matches!(b.next_job().unwrap(), Job::Post(ref p, _) if p == "/node/2/reset"));
        assert!(matches!(b.next_job().unwrap(), Job::PushGraph));
        assert!(!b.unsent(), "a push that is already queued is not queued twice");
    }

    #[test]
    fn transport_failures_are_retried_but_backend_refusals_are_not() {
        let io =
            anyhow::Error::new(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset")).context("메시지");
        assert!(is_transport_error(&io));
        let cut_off = anyhow::anyhow!("PUT /graph: invalid JSON response").context("메시지");
        assert!(is_transport_error(&cut_off), "a reply cut off by a dying server was never answered");
        let refused = anyhow::Error::new(RemoteApiError::refused(409, "보관한 에이전트예요")).context("메시지");
        assert!(!is_transport_error(&refused) && !is_sent_again(&refused));
        assert!(is_sent_again(&io) && is_sent_again(&cut_off));
        let stopping = anyhow::Error::new(RemoteApiError::refused(503, "종료하는 중")).context("메시지");
        assert!(is_sent_again(&stopping), "the backend that comes next gets it");
    }

    #[test]
    fn a_closed_mirror_still_delivers_what_was_queued() {
        let b = binding("g");
        b.post("/stop_all", json!({}));
        b.stop.store(true, Ordering::Relaxed);
        assert!(b.next_job().is_some(), "a stop right before switching graphs must still go out");
        assert!(b.next_job().is_none());
    }

    #[test]
    fn an_inert_runtime_runs_nothing() {
        let rt = AgentRuntime::inert();
        assert!(rt.is_shutdown());
        assert!(rt.binding().is_none());
        assert!(rt.lock().graph.nodes.is_empty());
    }

    /// A backend with two agents (`alpha`, which may spawn, and `beta`) and an editor mirroring it
    /// over real HTTP.
    struct Live {
        dir: std::path::PathBuf,
        hub: Arc<crate::daemon::Hub>,
        server: crate::remote::RemoteServer,
        backend: AgentRuntime,
        client: AgentRuntime,
        ids: [u64; 2],
        /// The editor's own copy of the graph and the revision it has seen.
        editor: Mutex<(Graph, u64)>,
    }

    impl Live {
        fn new(tag: &str) -> Self {
            use crate::model::Runtime;
            let dir = std::env::temp_dir().join(format!("aig-live-{tag}-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            let store = crate::store::Store::in_dir(dir.clone());
            let mut index = crate::store::StoreIndex::default();
            let mut g = Graph::default();
            let a = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
            let b = g.add_agent(Runtime::ClaudeCli, 0.0, 100.0);
            for (id, name) in [(a, "alpha"), (b, "beta")] {
                let n = g.node_mut(id).unwrap();
                n.name = name.into();
                n.max_turns = 0; // never launches a CLI
            }
            g.node_mut(a).unwrap().allow_spawn = true;
            let meta = store
                .create_graph(&mut index, "", "t", &crate::model::Project { graph: g, ..Default::default() })
                .unwrap();
            let hub = crate::daemon::Hub::open(store).unwrap();
            let backend = hub.graph(&meta.id).unwrap().rt.clone();
            let server = crate::remote::RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
            let client =
                AgentRuntime::attach(test_client(server.port(), server.token().to_string()), &meta.id).unwrap();
            let editor = Mutex::new(client.editor_graph());
            Self { dir, hub, server, backend, client, ids: [a, b], editor }
        }

        fn binding(&self) -> &Arc<Binding> {
            self.client.binding().unwrap()
        }

        fn hold(&self, on: bool) {
            self.binding().hold.store(on, Ordering::Relaxed);
            self.binding().outbox_ready.notify_all();
        }

        /// What the editor does: change its graph and save it.
        fn edit(&self, change: impl FnOnce(&mut Graph)) {
            let mut editor = self.editor.lock().unwrap();
            let (graph, rev) = &mut *editor;
            // Takes in what the backend sent first, as the editor does before it acts.
            if let Some(g) = self.client.take_graph_update(rev) {
                *graph = g;
            }
            change(graph);
            self.client.sync_editor(graph, rev);
        }

        fn shown(&self) -> Graph {
            self.client.lock().graph.clone()
        }

        fn stored(&self) -> Graph {
            self.backend.lock().graph.clone()
        }

        fn pending(&self) -> usize {
            self.binding().edits.lock().unwrap().pending.len()
        }

        fn wait(&self, what: &str, done: impl Fn(&Live) -> bool) {
            let deadline = Instant::now() + TEST_TIMEOUT;
            while !done(self) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(done(self), "{what}");
        }

        fn sent(&self) {
            self.hold(false);
            self.client.wait_sent();
        }
    }

    impl Drop for Live {
        fn drop(&mut self) {
            self.client.shutdown();
            self.server.stop();
            self.hub.shutdown();
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    #[test]
    fn a_new_client_learns_from_the_backend_that_it_can_send_changes() {
        let live = Live::new("cap");
        assert!(live.binding().new_backend.load(Ordering::Relaxed));
        live.wait("ids are reserved", |l| l.binding().edits.lock().unwrap().pool.len() >= 100);
    }

    #[test]
    fn a_save_waiting_to_be_sent_survives_what_agents_make_meanwhile() {
        for new in [true, false] {
            let live = Live::new(if new { "wait-new" } else { "wait-old" });
            live.binding().new_backend.store(new, Ordering::Relaxed);
            let [a, b] = live.ids;
            live.hold(true);
            live.edit(|g| g.node_mut(a).unwrap().system_prompt = "A's new instructions".into());
            assert_eq!(live.pending(), 1);
            // An agent makes D, and the client gets it.
            let d = live.backend.tool_spawn_node(a, &json!({"name":"dee","description":"work"})).unwrap()["id"]
                .as_u64()
                .unwrap();
            live.wait("the client sees D", |l| l.shown().node(d).is_some());
            assert_eq!(
                live.shown().node(a).unwrap().system_prompt,
                "A's new instructions",
                "new={new}: not taken away"
            );
            // The editor then edits D's role and connects D.
            live.edit(|g| {
                g.node_mut(d).unwrap().description = "D's role".into();
                g.add_edge(b, d).unwrap();
            });
            live.sent();
            let g = live.stored();
            assert_eq!(g.node(a).unwrap().system_prompt, "A's new instructions", "new={new}");
            assert_eq!(g.node(d).unwrap().description, "D's role", "new={new}");
            assert!(g.edges.iter().any(|e| e.from == b && e.to == d), "new={new}");
            assert!(g.edges.iter().any(|e| e.from == a && e.to == d), "new={new}: the agent's own edge");
            assert_eq!(live.pending(), 0);
            live.wait("the client shows the same graph", |l| {
                serde_json::to_value(&l.shown().nodes).unwrap() == serde_json::to_value(&l.stored().nodes).unwrap()
            });
        }
    }

    #[test]
    fn a_switch_turned_on_and_off_ends_off_and_an_agent_added_and_deleted_is_gone() {
        let live = Live::new("toggle");
        let [a, _] = live.ids;
        live.hold(true);
        live.edit(|g| g.node_mut(a).unwrap().allow_shell = !g.node(a).unwrap().allow_shell);
        let original = !live.shown().node(a).unwrap().allow_shell;
        live.edit(|g| g.node_mut(a).unwrap().allow_shell = original);
        assert_eq!(live.pending(), 2, "not joined: turning something on and off is two saves");
        let mut extra = None;
        live.edit(|g| extra = Some(g.add_agent(crate::model::Runtime::CodexCli, 5.0, 5.0)));
        live.edit(|g| g.remove_node(extra.unwrap()));
        assert_eq!(live.pending(), 4);
        live.sent();
        assert_eq!(live.stored().node(a).unwrap().allow_shell, original);
        assert!(live.stored().node(extra.unwrap()).is_none());
        assert_eq!(live.stored().nodes.len(), 2);
    }

    #[test]
    fn text_an_agent_changed_and_the_user_puts_back_stays_put_back() {
        let live = Live::new("revert");
        let [a, _] = live.ids;
        live.backend
            .lock()
            .change_graph(crate::runtime::ChangeSource::agent(a), |g| {
                g.node_mut(a).unwrap().system_prompt = "agent's text".into();
                Ok::<_, ()>(())
            })
            .unwrap();
        live.wait("the client sees it", |l| l.shown().node(a).unwrap().system_prompt == "agent's text");
        live.hold(true);
        live.edit(|g| g.node_mut(a).unwrap().system_prompt = "the old text".into());
        live.sent();
        assert_eq!(live.stored().node(a).unwrap().system_prompt, "the old text");
    }

    #[test]
    fn a_hundred_keystrokes_are_one_save_and_leave_what_an_agent_changed_in_another_field() {
        let live = Live::new("typing");
        let [a, _] = live.ids;
        live.hold(true);
        let text: String = "x".repeat(100);
        for n in 1..=100 {
            live.edit(|g| g.node_mut(a).unwrap().description = text[..n].to_string());
        }
        assert_eq!(live.pending(), 1, "typing joins the save that was not sent");
        live.backend
            .lock()
            .change_graph(crate::runtime::ChangeSource::agent(a), |g| {
                g.node_mut(a).unwrap().system_prompt = "agent's text".into();
                Ok::<_, ()>(())
            })
            .unwrap();
        live.wait("the client sees the agent's change", |l| l.shown().node(a).unwrap().system_prompt == "agent's text");
        assert_eq!(live.shown().node(a).unwrap().description, text, "and its own typing");
        // A graph came in: typing after it is a new save.
        live.edit(|g| g.node_mut(a).unwrap().description.push('!'));
        assert_eq!(live.pending(), 2);
        live.sent();
        assert_eq!(live.stored().node(a).unwrap().description, format!("{text}!"));
        assert_eq!(live.stored().node(a).unwrap().system_prompt, "agent's text");
    }

    #[test]
    fn a_save_that_arrived_but_whose_answer_was_lost_is_not_applied_twice() {
        let live = Live::new("lost-answer");
        live.hold(true);
        live.edit(|g| {
            g.add_agent(crate::model::Runtime::CodexCli, 5.0, 5.0);
        });
        let (save_id, diff) = {
            let e = live.binding().edits.lock().unwrap();
            (e.pending[0].save_id.clone(), e.pending[0].diff.clone())
        };
        // It reaches the backend (the answer is "lost"), then the client sends it again.
        live.backend.apply_editor_diffs(&[(save_id, diff)]).unwrap();
        assert_eq!(live.stored().nodes.len(), 3);
        live.sent();
        assert_eq!(live.stored().nodes.len(), 3, "answered again, not applied again");
        assert_eq!(live.pending(), 0);
    }

    #[test]
    fn a_refused_save_among_three_is_dropped_and_the_next_edit_is_still_saved() {
        for new in [true, false] {
            let live = Live::new(if new { "refuse-new" } else { "refuse-old" });
            live.binding().new_backend.store(new, Ordering::Relaxed);
            let [a, b] = live.ids;
            live.hold(true);
            live.edit(|g| g.node_mut(a).unwrap().x = 10.0);
            live.edit(|g| g.node_mut(b).unwrap().name = "alpha".into());
            live.edit(|g| g.node_mut(b).unwrap().y = 30.0);
            live.sent();
            let stored = live.stored();
            assert_eq!(stored.node(b).unwrap().name, "beta", "new={new}: the name taken was refused");
            assert!(live.binding().graph_rejections() > 0);
            let notes = live.binding().take_notes();
            assert!(notes.iter().any(|n| n.starts_with("저장하지 못해서 되돌렸어요")), "{notes:?}");
            if new {
                assert_eq!(
                    (stored.node(a).unwrap().x, stored.node(b).unwrap().y),
                    (10.0, 30.0),
                    "the others went through"
                );
            }
            live.wait("the editor shows the backend's graph", |l| {
                serde_json::to_value(l.shown().nodes).unwrap() == serde_json::to_value(l.stored().nodes).unwrap()
            });
            assert_eq!(live.shown().node(b).unwrap().name, "beta");
            // And what comes next is saved.
            live.edit(|g| g.node_mut(a).unwrap().y = 77.0);
            live.client.wait_sent();
            assert_eq!(live.stored().node(a).unwrap().y, 77.0, "new={new}");
        }
    }

    #[test]
    fn what_the_editor_makes_takes_ids_from_its_reserved_range_not_the_agents() {
        let live = Live::new("ids");
        let [a, _] = live.ids;
        live.wait("ids are reserved", |l| l.binding().edits.lock().unwrap().pool.len() >= 100);
        let (mut g, _) = live.client.editor_graph();
        live.client.fill_id_pool(&mut g);
        assert!(g.id_pool.len() >= 100);
        // An agent makes agents meanwhile; the editor makes one from its range.
        let spawned: Vec<u64> = (0..3)
            .map(|i| {
                live.backend.tool_spawn_node(a, &json!({"name":format!("agent-{i}"),"description":"work"})).unwrap()
                        ["id"]
                        .as_u64()
                        .unwrap()
            })
            .collect();
        let mine = g.add_agent(crate::model::Runtime::CodexCli, 5.0, 5.0);
        assert!(!spawned.contains(&mine));
        let mut rev = 0;
        live.client.sync_editor(&mut g, &mut rev);
        live.client.wait_sent();
        let stored = live.stored();
        assert!(stored.node(mine).is_some());
        assert!(spawned.iter().all(|id| stored.node(*id).is_some()));
        assert_eq!(stored.nodes.len(), 2 + 3 + 1);
        assert!(!live.binding().edits.lock().unwrap().pool.contains(&mine), "the used id leaves the pool");
    }

    #[test]
    fn a_lone_refused_save_is_taken_back_on_the_editors_own_graph_too() {
        for new in [true, false] {
            let live = Live::new(if new { "lone-new" } else { "lone-old" });
            live.binding().new_backend.store(new, Ordering::Relaxed);
            let [_, b] = live.ids;
            live.hold(true);
            live.edit(|g| g.node_mut(b).unwrap().name = "alpha".into());
            assert_eq!(live.editor.lock().unwrap().0.node(b).unwrap().name, "alpha");
            live.sent();
            assert_eq!(live.stored().node(b).unwrap().name, "beta");
            // The editor takes the graph again although the backend's revision did not move.
            let mut editor = live.editor.lock().unwrap();
            let (graph, rev) = &mut *editor;
            let again = live.client.take_graph_update(rev).expect("new={new}: the editor must take the graph again");
            *graph = again;
            assert_eq!(graph.node(b).unwrap().name, "beta", "new={new}");
            assert_eq!(
                serde_json::to_value(&graph.nodes).unwrap(),
                serde_json::to_value(&live.stored().nodes).unwrap()
            );
            assert!(live.client.take_graph_update(rev).is_none(), "only once");
            drop(editor);
            // Its next edit is saved, and the refused name is not sent along.
            live.edit(|g| g.node_mut(b).unwrap().x = 42.0);
            live.client.wait_sent();
            assert_eq!(live.stored().node(b).unwrap().x, 42.0);
            assert_eq!(live.stored().node(b).unwrap().name, "beta");
        }
    }

    #[test]
    fn an_agent_added_and_deleted_before_sending_is_not_reported_as_left_out() {
        let live = Live::new("add-del");
        live.wait("ids are reserved", |l| l.binding().edits.lock().unwrap().pool.len() >= 100);
        live.hold(true);
        let mut extra = None;
        live.edit(|g| extra = Some(g.add_agent(crate::model::Runtime::CodexCli, 5.0, 5.0)));
        live.edit(|g| g.remove_node(extra.unwrap()));
        assert_eq!(live.pending(), 2);
        live.sent();
        assert!(live.stored().node(extra.unwrap()).is_none());
        assert!(live.binding().take_notes().is_empty(), "nothing was lost");
    }

    #[test]
    fn an_agent_the_backend_left_out_is_reported() {
        let live = Live::new("left-out");
        let [a, _] = live.ids;
        live.wait("ids are reserved", |l| l.binding().edits.lock().unwrap().pool.len() >= 100);
        live.hold(true);
        // Made without a reserved id, under the number an agent takes meanwhile.
        let next = live.stored().next_free_id();
        let mut mine = None;
        live.edit(|g| {
            g.id_pool.clear();
            g.next_id_hint = next;
            mine = Some(g.add_agent(crate::model::Runtime::CodexCli, 5.0, 5.0));
        });
        let spawned =
            live.backend.tool_spawn_node(a, &json!({"name":"agent-made","description":"work"})).unwrap()["id"]
                .as_u64()
                .unwrap();
        assert_eq!(Some(spawned), mine);
        live.sent();
        let notes = live.binding().take_notes();
        assert!(notes.iter().any(|n| n.contains("넣지 못했어요")), "{notes:?}");
        assert_eq!(live.stored().node(spawned).unwrap().name, "agent-made");
    }

    #[test]
    fn a_connection_without_the_editors_view_still_deletes_nothing_the_editor_never_took() {
        let live = Live::new("no-view");
        let [a, _] = live.ids;
        // The editor's copy, from before an agent adds D.
        let (mut mine, mut seen) = live.editor.lock().unwrap().clone();
        let d = live.backend.tool_spawn_node(a, &json!({"name":"dee","description":"work"})).unwrap()["id"]
            .as_u64()
            .unwrap();
        live.wait("the client sees D", |l| l.shown().node(d).is_some());
        // A new connection knows only the backend's graph, which has D; the editor didn't take
        // it and switches a limit off.
        live.binding().edits.lock().unwrap().view = None;
        mine.limits.max_nodes = 7;
        live.hold(true);
        live.client.sync_editor(&mut mine, &mut seen);
        let bases: Vec<u64> = live.binding().edits.lock().unwrap().pending.iter().map(|p| p.base_rev).collect();
        assert_eq!(bases, [seen], "the diff says the editor's revision, not the connection's");
        live.sent();
        let g = live.stored();
        assert!(g.node(d).is_some(), "an agent the editor never took is not deleted");
        assert!(g.edges.iter().any(|e| e.from == a && e.to == d));
        assert_eq!(g.limits.max_nodes, 7);
        let notes = live.binding().take_notes();
        assert!(notes.iter().any(|n| n.contains("지우지 않았어요")), "{notes:?}");
    }

    use crate::runtime::fold_marks;

    /// The turn the activity panel takes for the running one (`running_turn_in` in
    /// `src/editor/activity.rs`): the node's number, or the newest turn in the log if that is
    /// later.
    fn shown_running_turn(st: &NodeState) -> Option<u64> {
        let newest = st.log.iter().rev().find_map(|e| e.turn_id);
        st.running_turn().map(|t| newest.map_or(t, |n| n.max(t)))
    }

    /// One answered turn `turn`: the request, the answer, a closing text, the turn's end.
    fn answered_turn(st: &mut NodeState, turn: u64) {
        let line = |kind, text: &str| LogEntry { kind, text: text.into(), turn_id: Some(turn), ..Default::default() };
        let lines = [
            LogEntry {
                req_id: Some(5),
                peer: Some("lead".into()),
                turn_req: Some(5),
                ..line(LogKind::RequestIn, "← lead (req 5): do it")
            },
            LogEntry {
                req_id: Some(5), peer: Some("lead".into()), ..line(LogKind::ReplyOut, "→ lead (req 5): done")
            },
            line(LogKind::Assistant, "정리했어요"),
            line(LogKind::System, "턴 종료 · 3s"),
        ];
        for (seq, mut e) in (st.log_next_seq()..).zip(lines) {
            e.seq = seq;
            st.log.push(e);
        }
        st.next_seq = st.log_next_seq();
    }

    #[test]
    fn a_mirror_does_not_take_the_ended_turn_for_the_one_just_started() {
        let live = Live::new("running-turn");
        let [a, _] = live.ids;
        let set = |status: Status, turn: u64, lines: bool| {
            {
                let mut s = live.backend.lock();
                let st = s.nodes.get_mut(&a).unwrap();
                st.status = status;
                st.turn_seq = turn;
                if lines {
                    answered_turn(st, turn);
                }
            }
            live.backend.bump();
        };
        // The mirror's log and the turn the panel takes for the running one.
        let mirrored = |what: &str, done: &dyn Fn(&NodeState) -> bool| {
            live.wait(what, |l| l.client.lock().nodes.get(&a).is_some_and(done));
            let s = live.client.lock();
            let st = &s.nodes[&a];
            (st.log.clone(), shown_running_turn(st))
        };
        // Turn 1 runs and writes its lines; the backend says which turn runs.
        set(Status::Running, 1, true);
        let (log, running) = mirrored("turn 1's lines", &|st| st.status == Status::Running && st.log.len() == 4);
        assert_eq!(running, Some(1));
        assert!(fold_marks(&log, running).is_empty(), "the running turn isn't judged");
        // Turn 1 ends; turn 2 starts and has no line yet.
        set(Status::Idle, 1, false);
        mirrored("turn 1 ends", &|st| st.status == Status::Idle);
        set(Status::Running, 2, false);
        let (log, running) = mirrored("turn 2 starts", &|st| st.status == Status::Running);
        assert_eq!(log.len(), 4, "no line of turn 2 yet");
        assert_eq!(running, Some(2), "turn 1 has ended");
        let marks = fold_marks(&log, running);
        assert!(marks.iter().any(|m| m.kind == crate::runtime::FoldKind::Closing), "turn 1 folds: {marks:?}");
        // What the backend sends: the number while the node runs, nothing once it stops.
        let gid = live.hub.active().unwrap().id.clone();
        let call = || live.binding().client.call("POST", &format!("/api/g/{gid}/mirror"), Some(&json!({}))).unwrap();
        let of = |v: &Value| v["nodes"].as_array().unwrap().iter().find(|n| n["id"] == a).unwrap().clone();
        assert_eq!(of(&call())["running_turn"], 2);
        set(Status::Idle, 2, false);
        assert!(of(&call()).get("running_turn").is_none());
    }

    #[test]
    fn a_mirror_of_a_backend_that_does_not_say_the_running_turn_takes_the_newest_one() {
        let mut st = NodeState::new("test".into());
        let mut lines = NodeState::new("lines".into());
        answered_turn(&mut lines, 7);
        let log = serde_json::to_value(&lines.log).unwrap();
        // An older backend: running, without `running_turn`. The newest turn in the log runs.
        let old = json!({"id": 1, "status": "running", "reset": true, "log": log});
        MirrorNode::decode(&old).unwrap().apply(&mut st, None);
        assert_eq!(st.running_turn(), Some(0));
        assert_eq!(shown_running_turn(&st), Some(7));
        // A newer backend says it; going back to an older one (say, after an update) forgets it.
        let new = json!({"id": 1, "status": "running", "running_turn": 8});
        assert!(MirrorNode::decode(&new).unwrap().apply(&mut st, None), "a new turn is news");
        assert_eq!(shown_running_turn(&st), Some(8));
        MirrorNode::decode(&json!({"id": 1, "status": "running"})).unwrap().apply(&mut st, None);
        assert_eq!(shown_running_turn(&st), Some(7));
        MirrorNode::decode(&json!({"id": 1, "status": "idle"})).unwrap().apply(&mut st, None);
        assert_eq!(shown_running_turn(&st), None);
    }
}
