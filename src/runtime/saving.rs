//! What an autosave takes out of a running graph: everything is copied under the state lock, and
//! the files are written after it is released (see `daemon.rs` and `graph_logs.rs`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use crate::model::{Graph, Project};

use super::types::{InboxItem, LogEntry, NodeState, ReqId, Request, SavedQueue, Status};
use super::{AgentRuntime, State};

/// Closed requests a graph keeps; past this, finished request trees move to `requests.jsonl`.
pub const MAX_CLOSED_REQUESTS: usize = 500;
/// Replies the user's inbox keeps per graph, whatever is pruned (ask-user spec 3) [추정].
pub const INBOX_REPLIES: usize = 20;

/// Where a graph's history goes, and what still has to be written there.
#[derive(Default)]
pub struct SaveState {
    /// The folder with the graph's log files, when a backend keeps them.
    pub log_dir: Option<PathBuf>,
    /// Requests that were pruned but are not in `requests.jsonl` yet.
    pruned: Vec<Request>,
}

/// What a node's log file holds when the graph is loaded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogFileInfo {
    /// Entries from this seq on are not in the file yet.
    pub next_seq: u64,
    /// Entries that are only in the file, not loaded.
    pub older: u64,
}

/// The entries of one node that its log file doesn't have.
pub struct NodeLogBatch {
    pub node: u64,
    /// The log was cleared since the last save: the file starts over.
    pub clear: bool,
    pub entries: Vec<LogEntry>,
    /// Which node state this came from: a deleted node's id can come back as another agent.
    token: String,
    clears: u32,
}

pub struct SaveBatch {
    /// Without logs.
    pub project: Project,
    pub graph_rev: u64,
    pub logs: Vec<NodeLogBatch>,
    pub pruned: Vec<Request>,
}

/// Logs saved before entries had a position carry 0 everywhere: number those. Any other log keeps
/// its numbers, because clients remember how far they have read.
pub fn number_legacy_log(log: &mut [LogEntry]) {
    if log.iter().all(|e| e.seq == 0) {
        for (i, e) in log.iter_mut().enumerate() {
            e.seq = i as u64;
        }
    }
}

impl NodeState {
    /// Entries that are not in the node's log file yet, oldest first.
    fn unsaved_entries(&self) -> Vec<LogEntry> {
        let from = self.log_saved.unwrap_or(0);
        let start = self.log.partition_point(|e| e.seq < from);
        self.unsaved_log.iter().chain(&self.log[start..]).cloned().collect()
    }
}

impl State {
    /// The file with `node`'s whole log, for people to open.
    pub fn log_file(&self, node: u64) -> Option<String> {
        let dir = self.saving.log_dir.as_ref()?;
        Some(dir.join(crate::graph_logs::node_file(node)).display().to_string())
    }

    /// Requests some node is working on or will still hear about.
    pub(super) fn referenced_requests(&self) -> HashSet<ReqId> {
        let mut out = HashSet::new();
        for n in self.nodes.values() {
            out.extend(n.active);
            out.extend(n.steer_for);
            out.extend(n.steer_again.replies.iter().map(|r| r.child));
            for item in n.inbox.iter().chain(&n.current) {
                match item {
                    InboxItem::Request(r) => {
                        out.insert(*r);
                    }
                    replies => out.extend(replies.replies().iter().map(|r| r.child)),
                }
            }
        }
        out
    }

    /// The latest `count` replies the user's inbox shows (ask-user spec 3): answers to the user's
    /// requests, and questions closed with the agent's default.
    pub(super) fn inbox_replies(&self, count: usize) -> Vec<ReqId> {
        let mut replies: Vec<&Request> = self.requests.values().filter(|r| r.is_inbox_reply()).collect();
        replies.sort_unstable_by_key(|r| std::cmp::Reverse((r.finished_ms.unwrap_or(r.created_ms), r.id)));
        replies.into_iter().take(count).map(|r| r.id).collect()
    }

    /// Takes closed requests beyond `cap` out, oldest first and only as whole trees: one that has
    /// an open request, or one that anything still refers to, stays complete. Returns whether any
    /// left; they wait in `saving` to be written to `requests.jsonl`.
    pub(super) fn prune_closed_requests(&mut self, cap: usize) -> bool {
        let closed = self.requests.values().filter(|r| !r.open).count();
        let Some(mut excess) = closed.checked_sub(cap).filter(|n| *n > 0) else { return false };
        let mut referenced = self.referenced_requests();
        // The latest replies the inbox shows stay, with their trees (ask-user spec 2.2).
        referenced.extend(self.inbox_replies(INBOX_REPLIES));
        // By root id, which is also by age. A parent that is gone makes its child a root.
        let mut trees: BTreeMap<ReqId, (Vec<ReqId>, bool)> = BTreeMap::new();
        for r in self.requests.values() {
            let mut root = r;
            for _ in 0..self.requests.len() {
                match root.parent.and_then(|p| self.requests.get(&p)) {
                    Some(parent) => root = parent,
                    None => break,
                }
            }
            let tree = trees.entry(root.id).or_insert_with(|| (Vec::new(), true));
            tree.0.push(r.id);
            tree.1 &= !r.open && !referenced.contains(&r.id);
        }
        let before = self.saving.pruned.len();
        for (mut ids, done) in trees.into_values() {
            if excess == 0 {
                break;
            }
            if !done {
                continue;
            }
            excess = excess.saturating_sub(ids.len());
            ids.sort_unstable();
            self.saving.pruned.extend(ids.iter().filter_map(|id| self.requests.remove(id)));
        }
        self.saving.pruned.len() > before
    }
}

impl AgentRuntime {
    /// The graph with session ids filled in, plus logs, request timeline and unfinished work.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn snapshot(&self, graph: &Graph) -> Project {
        snapshot_locked(&self.lock(), graph, true)
    }

    /// Copies what the next save writes. Nothing counts as written until [`Self::log_written`] and
    /// [`Self::pruned_written`] say so, so a failed save loses nothing.
    pub fn take_save(&self) -> SaveBatch {
        let mut s = self.lock();
        let pruned_now = s.prune_closed_requests(MAX_CLOSED_REQUESTS);
        let mut logs = Vec::new();
        for (id, n) in &mut s.nodes {
            n.log_saved.get_or_insert(0);
            let (clear, entries) = (n.log_clears != n.log_clears_saved, n.unsaved_entries());
            if clear || !entries.is_empty() {
                logs.push(NodeLogBatch { node: *id, clear, entries, token: n.token.clone(), clears: n.log_clears });
            }
        }
        let batch = SaveBatch {
            project: snapshot_locked(&s, &s.graph, false),
            graph_rev: s.graph_rev,
            logs,
            pruned: s.saving.pruned.clone(),
        };
        drop(s);
        if pruned_now {
            self.bump();
        }
        batch
    }

    /// `batch` is in its log file.
    pub fn log_written(&self, batch: &NodeLogBatch) {
        let mut s = self.lock();
        let Some(n) = s.nodes.get_mut(&batch.node).filter(|n| n.token == batch.token) else { return };
        n.log_clears_saved = batch.clears;
        if let Some(last) = batch.entries.last() {
            n.log_saved = Some(last.seq + 1);
            n.unsaved_log.retain(|e| e.seq > last.seq);
        }
    }

    /// The first `count` pruned requests are in `requests.jsonl`.
    pub fn pruned_written(&self, count: usize) {
        let pruned = &mut self.lock().saving.pruned;
        pruned.drain(..count.min(pruned.len()));
    }

    /// `node`'s whole log: `saved` (what its file holds) with what has not been written yet, and
    /// how many entries were lost before logs had files. `None` for an unknown node.
    pub fn with_unsaved_log(&self, node: u64, mut saved: Vec<LogEntry>) -> Option<(Vec<LogEntry>, u64)> {
        let s = self.lock();
        let n = s.nodes.get(&node)?;
        let unsaved = n.unsaved_entries();
        let next = saved.last().map_or(0, |e| e.seq + 1);
        // A cleared log, or a file left by a deleted agent that had this id.
        if n.log_clears != n.log_clears_saved || unsaved.first().is_some_and(|e| e.seq < next) {
            saved.clear();
        }
        saved.extend(unsaved);
        Some((saved, n.lost_entries))
    }
}

fn snapshot_locked(s: &State, graph: &Graph, with_logs: bool) -> Project {
    let mut graph = graph.clone();
    let mut logs = HashMap::new();
    let mut next_seq = HashMap::new();
    let mut queues = HashMap::new();
    let mut notices = HashMap::new();
    let mut peers_seen = HashMap::new();
    let mut setup_seen = HashMap::new();
    let mut drawing_told = HashMap::new();
    let mut usage = HashMap::new();
    let mut claude_cost = HashMap::new();
    let mut standin = HashMap::new();
    let mut usage_by_runtime = HashMap::new();
    let mut standin_return = HashMap::new();
    let mut standin_declined = HashMap::new();
    let mut steer = HashMap::new();
    let mut dropped_entries = HashMap::new();
    for n in &mut graph.nodes {
        if let Some(st) = s.nodes.get(&n.id) {
            n.session_id = st.session_id.clone().filter(|_| !st.unread_first_step());
            next_seq.insert(n.id, st.log_next_seq());
            usage.insert(n.id, st.usage);
            if let Some(baseline) = &st.claude_cost {
                claude_cost.insert(n.id, baseline.clone());
            }
            // A turn cut off here runs again, so what it announced counts as not yet said: the
            // peers its stand-in run was told, or its own session.
            let on_run = st.status == Status::Running && st.turn_standin;
            if let Some(run) = &st.standin {
                let mut run = run.clone();
                if on_run && st.peers_before.is_some() {
                    run.peers_seen = st.peers_before.clone();
                }
                // A first turn cut off here runs again, and gets the handover again.
                if st.status == Status::Running && st.turn_note == Some(super::standin_engine::TurnNote::Handover) {
                    run.handed_over = false;
                }
                if let Some(before) = st.drawing_before.as_ref().filter(|_| st.turn_standin) {
                    run.drawing = before.clone();
                }
                standin.insert(n.id, run);
            }
            if !st.usage_by_runtime.is_empty() {
                usage_by_runtime.insert(n.id, st.usage_by_runtime.clone());
            }
            // A turn cut off here runs again, and is told it again.
            let told = match &st.turn_note {
                Some(super::standin_engine::TurnNote::Return(text)) if st.status == Status::Running => Some(text),
                _ => None,
            };
            if let Some(text) = told.or(st.standin_return.as_ref()) {
                standin_return.insert(n.id, text.clone());
            }
            if let Some(block) = st.standin_declined {
                standin_declined.insert(n.id, block);
            }
            if let Some(words) = s.saved_steer(st) {
                steer.insert(n.id, words);
            }
            if with_logs {
                logs.insert(n.id, st.log.clone());
                dropped_entries.insert(n.id, st.dropped_entries);
            } else if st.lost_entries > 0 {
                // The rest of what memory dropped is in the log file.
                dropped_entries.insert(n.id, st.lost_entries);
            }
            let own_before = st.peers_before.as_ref().filter(|_| !on_run);
            if let Some(peers) = own_before.or(st.peers_seen.as_ref()) {
                peers_seen.insert(n.id, peers.clone());
            }
            if let Some(setup) = st.setup_before.or(st.setup_seen) {
                setup_seen.insert(n.id, setup);
            }
            let drawing = st.drawing_before.as_ref().filter(|_| !st.turn_standin).unwrap_or(&st.drawing);
            if !drawing.is_empty() {
                drawing_told.insert(n.id, drawing.clone());
            }
            let unread = st.unread_notices();
            if !unread.is_empty() {
                notices.insert(n.id, unread);
            }
            // A batch is saved as separate replies; they are batched again on resume.
            let mut running = s.saved_running(st).into_iter();
            let first = running.next();
            if first.is_some() || !st.inbox.is_empty() || st.quota_retry_at_ms.is_some() {
                queues.insert(
                    n.id,
                    SavedQueue {
                        resumed: st.resumed,
                        running: first,
                        inbox: running.chain(st.flat_inbox_with_notices()).collect(),
                        quota_retry_at_ms: st.quota_retry_at_ms,
                        quota_known: st.quota_retry_at_ms.is_some() && st.quota_known,
                        quota_since_ms: st.quota_retry_at_ms.and(st.quota_since_ms),
                        held_by_block: st.quota_retry_at_ms.is_some() && st.held_by_block,
                    },
                );
            }
        }
    }
    let mut requests: Vec<Request> = s.requests.values().cloned().collect();
    requests.sort_by_key(|r| r.id);
    Project {
        graph,
        rev: s.graph_rev,
        logs,
        next_seq,
        requests,
        next_req: s.next_req,
        queues,
        notices,
        peers_seen,
        setup_seen,
        drawing_told,
        total_turns: s.total_turns,
        group_turns: s.group_turns.clone(),
        total_usage: s.total_usage,
        usage,
        claude_cost,
        standin,
        usage_by_runtime,
        standin_return,
        standin_declined,
        steer,
        dropped_entries,
        log_files: HashMap::new(),
    }
}
