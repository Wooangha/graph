//! Turn scheduler loop, per-node turn lifecycle, and shared process/event helpers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::model::{AgentNode, Runtime as Rt};

use super::cli::spawn_cli;
use super::drawing_notes::DrawingNote;
use super::health::FailureKind;
use super::proc::ProcessTree;
use super::types::{LogMeta, NO_OUTPUT, Notice, ReplyItem, TOOL_FAILED};
use super::{
    AgentRuntime, AskOutcome, InboxItem, KillReason, LogKind, NodeState, Party, ReqId, RequestStatus, State, Status,
    Usage, retained,
};

const SCHEDULER_POLL_MS: u64 = 100;
const STDERR_TAIL_LIMIT: usize = 30;
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(200);
const ACTIVITY_TOUCH_INTERVAL: Duration = Duration::from_secs(1);
/// How long a killed CLI gets to exit on its own before its turn is finished without it.
pub(super) const KILL_GRACE: Duration = Duration::from_secs(5);
/// How many times a turn that failed on the network is run again before it fails for good.
pub(super) const MAX_NET_RETRIES: u32 = 2;
/// Wait before the first network retry; each further retry waits twice as long.
const NET_RETRY_BASE_MS: i64 = 10_000;

/// Exponential backoff: 10 s before retry 1, 20 s before retry 2, ….
pub(super) fn net_retry_delay_ms(attempt: u32) -> i64 {
    NET_RETRY_BASE_MS << attempt.saturating_sub(1).min(10)
}

pub(super) struct TurnJob {
    pub(super) node: AgentNode,
    pub(super) workdir: PathBuf,
    pub(super) session: Option<String>,
    pub(super) first_turn: bool,
    pub(super) mcp_url: String,
    pub(super) system: String,
    pub(super) prompt: String,
    /// `[your setup changed] …` when the agent's name, role or instructions changed since its
    /// session was last told (graph-edit spec 4.1). Only a session that doesn't read the system
    /// prompt every turn is given it: see `with_setup_note`.
    pub(super) setup_note: Option<String>,
    /// The drawing guide, for a session that was told of another one or of none (drawing spec
    /// 6.1), and how much of `prompt` comes after it, in bytes. For the same sessions.
    pub(super) drawing_guide: Option<(usize, String)>,
    /// The CLI to start instead of the one found on PATH (tests use a stand-in).
    pub(super) program: Option<PathBuf>,
    /// Which of the node's turns this is (see `NodeState::turn_seq`).
    pub(super) turn_seq: u64,
}

impl TurnJob {
    /// `prompt` (this turn's, or what begins with it) after the setup note, and with the drawing
    /// guide in it, for a session that read its system prompt only when it began (Codex,
    /// Antigravity, `claude.cmd`). A session's first turn has it all already.
    pub(super) fn with_setup_note(&self, mut prompt: String) -> String {
        if self.first_turn {
            return prompt;
        }
        if let Some((after, guide)) = &self.drawing_guide {
            prompt.insert_str(self.prompt.len().saturating_sub(*after), &format!("{guide}\n\n"));
        }
        match &self.setup_note {
            Some(note) => format!("{note}\n\n{prompt}"),
            None => prompt,
        }
    }

    /// Resolve paths before starting a child process, whose working directory may differ.
    pub(super) fn image_paths(&self) -> Vec<PathBuf> {
        crate::attachments::extract_image_paths(&self.prompt)
            .into_iter()
            .map(|path| std::path::absolute(&path).unwrap_or(path))
            .collect()
    }

    /// Text-based runtimes can inspect attachments with their native file-reading tools.
    /// Files (not pictures) come after the pictures' block (attachments spec 3.6).
    pub(super) fn prompt_with_image_guidance(&self) -> String {
        let mut prompt = self.prompt_with_images();
        let files: Vec<PathBuf> = crate::attachments::extract_attachment_paths(&self.prompt)
            .into_iter()
            .map(|path| std::path::absolute(&path).unwrap_or(path))
            .collect();
        if let Some(block) = crate::attachments::files_block(&files) {
            prompt.push_str("\n\n");
            prompt.push_str(&block);
        }
        prompt
    }

    fn prompt_with_images(&self) -> String {
        let images = self.image_paths();
        if images.is_empty() {
            return self.prompt.clone();
        }
        let mut prompt = self.prompt.clone();
        prompt.push_str(
            "\n\n[Attached local images]\n\
             This message includes the following local images. Open each image directly with Read, \
             read_file, or your image/file-reading tool before answering. Absolute image paths:\n",
        );
        for image in images {
            prompt.push_str(&format!("- {}\n", image.display()));
        }
        prompt
    }
}

#[derive(Default)]
pub(super) struct TurnOutcome {
    pub(super) final_text: String,
    pub(super) error: Option<String>,
    pub(super) claude_rejection: Option<crate::quota::ClaudeRejection>,
    /// Something outside ended the CLI ([`super::proc::ended_from_outside`]).
    pub(super) cut_off: bool,
}

pub(super) enum Ev {
    Session(String),
    Log(LogKind, String),
    /// A log line with the facts behind its text.
    LogWith(LogKind, String, Box<LogMeta>),
    /// Assistant text; the last one is the turn's answer.
    Text(String),
    /// Assistant text the CLI wrote itself, not the model (Claude's `<synthetic>` model, e.g. its
    /// "You've hit your limit"): shown and kept like [`Ev::Text`], but no sign the model answered.
    CliText(String),
    Draft(String),
    /// The model that answered (`docs/model-version-spec.md` 2), taken out before the others apply.
    Model(String),
    Final(String),
    Failed(String),
    ClaudeQuotaRejected(crate::quota::ClaudeRejection),
    ClaudeQuotaAllowed,
    ClaudeUsage {
        session: Option<String>,
        input: u64,
        output: u64,
        cumulative: Option<f64>,
    },
    /// Tokens (and cost, when the CLI reports it) used by the turn.
    Usage {
        input: u64,
        output: u64,
        cost: Option<f64>,
    },
}

impl Ev {
    /// A tool call, shown as `line`. `call` is the CLI's id for it, if it gives one.
    pub(super) fn tool(name: &str, line: String, call: Option<&str>) -> Self {
        let name = name.strip_prefix("mcp__graph__").unwrap_or(name);
        let meta = LogMeta { tool_name: Some(name.to_string()), call_id: call.map(String::from), ..LogMeta::default() };
        Self::LogWith(LogKind::Tool, line, Box::new(meta))
    }

    /// Adds what the agent said a tool call is for.
    pub(super) fn with_note(mut self, note: Option<&str>) -> Self {
        let note = note.map(str::trim).filter(|n| !n.is_empty());
        if let (Self::LogWith(_, _, meta), Some(note)) = (&mut self, note) {
            meta.note = Some(super::short(note, 200));
        }
        self
    }

    /// What tool call `call` returned. A failure is marked in the text and is not an `Error`
    /// entry: agents recover from those, so they belong to the step and not next to failed turns.
    pub(super) fn tool_result(text: &str, failed: bool, call: Option<&str>) -> Self {
        let mark = if failed { TOOL_FAILED } else { "" };
        // A failure without output says so rather than end in a bare mark.
        let text = if failed && text.trim().is_empty() { NO_OUTPUT } else { text };
        let meta = LogMeta { call_id: call.map(String::from), ..LogMeta::default() };
        Self::LogWith(LogKind::ToolResult, format!("{mark}{}", retained(text, 6144)), Box::new(meta))
    }

    /// The line that closes a turn, with what the turn used. It is only logged; `Ev::Usage` is
    /// what adds to the totals.
    pub(super) fn summary(line: String, input: u64, output: u64, cost: Option<f64>) -> Self {
        let mut usage = Usage::default();
        usage.add(input, output, cost);
        Self::LogWith(LogKind::System, line, Box::new(LogMeta { usage: Some(usage), ..LogMeta::default() }))
    }
}

/// Captures the trailing lines of a child process's `stderr` on a background thread.
pub(super) struct StderrTail {
    lines: Arc<Mutex<VecDeque<String>>>,
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl StderrTail {
    pub(super) fn spawn(stderr: Option<ChildStderr>) -> Self {
        match stderr {
            Some(stderr) => Self::spawn_reader(stderr),
            None => Self {
                lines: Arc::new(Mutex::new(VecDeque::new())),
                done: Arc::new((Mutex::new(true), Condvar::new())),
            },
        }
    }

    pub(super) fn spawn_reader<R: Read + Send + 'static>(reader: R) -> Self {
        let lines = Arc::new(Mutex::new(VecDeque::new()));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let buf = lines.clone();
        let signal = done.clone();
        std::thread::spawn(move || {
            collect_tail_lines(reader, STDERR_TAIL_LIMIT, &buf);
            let (lock, cvar) = &*signal;
            let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
            *finished = true;
            cvar.notify_all();
        });
        Self { lines, done }
    }

    /// Waits briefly for the stderr collector thread to finish draining, then returns the tail.
    pub(super) fn text(&self) -> String {
        self.text_with_timeout(STDERR_DRAIN_WAIT)
    }

    pub(super) fn text_with_timeout(&self, timeout: Duration) -> String {
        let (lock, cvar) = &*self.done;
        let finished = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = cvar.wait_timeout_while(finished, timeout, |done| !*done);

        let guard = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        let joined: Vec<&str> = guard.iter().map(String::as_str).collect();
        joined.join("\n").trim().to_string()
    }
}

pub(super) fn collect_tail_lines<R: Read>(reader: R, max_lines: usize, buf: &Mutex<VecDeque<String>>) {
    for line in BufReader::new(reader).lines().map_while(Result::ok) {
        let mut guard = buf.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_back(line);
        while guard.len() > max_lines {
            guard.pop_front();
        }
    }
}

/// Prevents spawned CLI/ACP subprocesses from flashing a console window on Windows.
pub(super) fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Whether turn `turn` has logged the tool call of `meta` already. Ids start over every turn.
fn is_logged(node: &NodeState, turn: u64, meta: &LogMeta) -> bool {
    let this_turn = node.log.iter().rev().take_while(|e| e.turn_id.is_none_or(|t| t == turn));
    this_turn.into_iter().any(|e| e.kind == LogKind::Tool && e.turn_id == Some(turn) && e.call_id == meta.call_id)
}

fn normalize_claude_usage(node: &mut NodeState, events: Vec<Ev>) -> Vec<Ev> {
    if !events.iter().any(|event| matches!(event, Ev::ClaudeUsage { .. })) {
        return events;
    }
    let mut normalized = Vec::with_capacity(events.len() + 1);
    for event in events {
        if let Ev::ClaudeUsage { session, input, output, cumulative } = event {
            let session = session.or_else(|| node.session_id.clone()).unwrap_or_default();
            let cumulative = cumulative.filter(|cost| cost.is_finite() && *cost >= 0.);
            let baseline = node.claude_cost.as_ref().filter(|baseline| baseline.session_id == session);
            let previous = baseline.map_or(Some(0.), |baseline| baseline.total_cost_usd);
            let current_session = node.session_epoch == node.turn_session_epoch;
            let cost = if current_session {
                match (cumulative, previous) {
                    (Some(total), Some(previous)) if total >= previous => Some(total - previous),
                    (Some(_), _) if input == 0 && output == 0 => Some(0.),
                    _ => None,
                }
            } else {
                None
            };
            if current_session && (cumulative.is_some() || baseline.is_none()) {
                node.claude_cost = Some(super::ClaudeCostBaseline { session_id: session, total_cost_usd: cumulative });
            }
            let text = super::models_seen::turn_end_line(node.turn_model.as_deref(), cost);
            normalized.push(Ev::summary(text, input, output, cost));
            normalized.push(Ev::Usage { input, output, cost });
        } else {
            normalized.push(event);
        }
    }
    normalized
}

/// Applies parsed runtime events to a node's state and updates the turn outcome.
pub(super) fn apply_events_to_node(node: &mut NodeState, events: Vec<Ev>, out: &mut TurnOutcome) {
    let events = normalize_claude_usage(node, events);
    let turn = node.turn_seq;
    let in_turn = |meta: LogMeta| LogMeta { turn_id: Some(turn), ..meta };
    for event in events {
        match event {
            Ev::Session(sid) => {
                if node.kill_reason.is_none() && node.session_epoch == node.turn_session_epoch {
                    node.session_id = Some(sid);
                    node.first_turn_done = true;
                }
            }
            Ev::Log(kind, text) => node.push_log_with(kind, text, in_turn(LogMeta::default())),
            // Codex reports a call when it starts and again when it is done.
            Ev::LogWith(LogKind::Tool, _, meta) if meta.call_id.is_some() && is_logged(node, turn, &meta) => {}
            Ev::LogWith(kind, text, meta) => node.push_log_with(kind, text, in_turn(*meta)),
            Ev::Text(text) | Ev::CliText(text) => {
                node.draft = None;
                node.push_log_with(LogKind::Assistant, text.clone(), in_turn(LogMeta::default()));
                out.final_text = text;
            }
            Ev::Draft(text) => {
                let seq = node.log_next_seq();
                let draft = node.draft.get_or_insert_with(|| {
                    let now = chrono::Local::now();
                    super::LogEntry {
                        seq,
                        kind: LogKind::Assistant,
                        text: String::new(),
                        time: now.format("%H:%M:%S").to_string(),
                        ms: now.timestamp_millis().max(0) as u64,
                        turn_id: Some(turn),
                        ..Default::default()
                    }
                });
                draft.text = text;
            }
            Ev::Final(text) => {
                if !text.trim().is_empty() {
                    out.final_text = text;
                }
            }
            Ev::Model(_) => {}
            Ev::Failed(msg) => out.error = Some(msg),
            Ev::ClaudeQuotaRejected(info) => {
                let current = out.claude_rejection.get_or_insert_with(Default::default);
                current.resets_at = current.resets_at.max(info.resets_at);
                if info.rate_limit_type.is_some() {
                    current.rate_limit_type = info.rate_limit_type;
                }
            }
            Ev::ClaudeQuotaAllowed => out.claude_rejection = None,
            Ev::ClaudeUsage { .. } => unreachable!("Claude usage is normalized before applying events"),
            Ev::Usage { input, output, cost } => {
                node.usage.add(input, output, cost);
                if let Some(runtime) = node.turn_runtime {
                    node.usage_by_runtime.entry(runtime).or_default().usage.add(input, output, cost);
                }
            }
        }
    }
}

impl AgentRuntime {
    pub(super) fn scheduler_loop(self) {
        while !self.is_shutdown() {
            std::thread::sleep(Duration::from_millis(SCHEDULER_POLL_MS));
            if self.is_shutdown() {
                break;
            }
            if self.tick() {
                self.bump();
            }
        }
    }

    /// Starts turns for idle nodes with mail and enforces timeouts. Returns whether anything changed.
    pub(super) fn tick(&self) -> bool {
        self.tick_at(Instant::now())
    }

    /// Runs one scheduler tick with an explicit monotonic time for timeout and kill-grace checks.
    pub(super) fn tick_at(&self, now: Instant) -> bool {
        self.tick_at_with(now, |rt, job| {
            std::thread::spawn(move || rt.run_turn(job));
        })
    }

    #[cfg(test)]
    pub(super) fn collect_tick(&self) -> Vec<TurnJob> {
        let mut jobs = Vec::new();
        self.tick_at_with(Instant::now(), |_, job| jobs.push(job));
        jobs
    }

    #[cfg(test)]
    pub(super) fn collect_tick_at(&self, now_secs: i64) -> Vec<TurnJob> {
        let mut jobs = Vec::new();
        self.tick_with_clock(Instant::now(), now_secs * 1000, |_, job| jobs.push(job));
        jobs
    }

    /// A tick at monotonic `now` and wall-clock `now_secs` that only collects the turns it starts.
    #[cfg(test)]
    pub(super) fn collect_tick_with(&self, now: Instant, now_secs: i64) -> Vec<TurnJob> {
        let mut jobs = Vec::new();
        self.tick_with_clock(now, now_secs * 1000, |_, job| jobs.push(job));
        jobs
    }

    fn tick_at_with(&self, now: Instant, start_turn: impl FnMut(Self, TurnJob)) -> bool {
        self.tick_with_clock(now, chrono::Utc::now().timestamp_millis(), start_turn)
    }

    fn tick_with_clock(&self, now: Instant, now_ms: i64, mut start_turn: impl FnMut(Self, TurnJob)) -> bool {
        let mut changed = false;
        let mut s = self.lock();
        let mut ids: Vec<u64> = s.nodes.keys().copied().collect();
        // Under a per-CLI limit the order decides who gets the next free place.
        ids.sort_unstable_by_key(|id| (s.nodes[id].last_turn_at, *id));
        for id in ids {
            if let Some(n) = s.nodes.get_mut(&id) {
                let before = n.notices.len();
                n.notices.retain(|notice| !notice.expired(now_ms));
                changed |= n.notices.len() != before;
            }
            let Some(node_cfg) = s.graph.node(id).cloned() else { continue };
            changed |= s.settle_steer(id, 0);
            let (running, has_mail) = {
                let n = &s.nodes[&id];
                (n.status == Status::Running, !n.inbox.is_empty())
            };

            if running {
                if node_cfg.wall_limit_min().is_some_and(|limit| enforce_wall_clock_at(&mut s, id, limit, now))
                    || enforce_timeout_at(&mut s, id, node_cfg.timeout_min, now)
                {
                    changed = true;
                }
                // A probe that has run this long without a quota failure got past the limit.
                let n = &s.nodes[&id];
                if n.probe.is_some()
                    && n.turn_started.is_some_and(|t| now.saturating_duration_since(t) >= super::blocks::PROBE_OK_AFTER)
                {
                    changed |= settle_probe(&mut s, id);
                }
                let n = &s.nodes[&id];
                // Finish under the lock already held by this tick; never lock it recursively.
                if n.finished_seq != Some(n.turn_seq)
                    && n.kill_reason.is_some()
                    && n.killed_at.is_some_and(|killed| now.saturating_duration_since(killed) >= KILL_GRACE)
                {
                    let seq = n.turn_seq;
                    changed |= finish_turn_locked(&mut s, id, seq, TurnOutcome::default());
                }
                continue;
            }
            // Another CLI may start, go on with or stop running it (quota-routing spec 5.3); its
            // turns, blocks and places under the per-CLI limit are that CLI's.
            changed |= s.standin_step(id, now_ms);
            let node_cfg = s.run_cfg(id).unwrap_or(node_cfg);
            // A usage-limit block comes before the node's own retry time: a held node never wakes
            // on its own time, and only one agent per block tests whether it is over.
            let mut probe_slot = None;
            if !has_mail {
                changed |= drop_idle_hold(&mut s, id);
            } else if !s.paused {
                let (gate, gate_changed) = block_gate(&mut s, &self.slots, id, &node_cfg, now_ms);
                changed |= gate_changed;
                match gate {
                    Gate::Hold => continue,
                    Gate::Probe(slot) => probe_slot = Some(slot),
                    Gate::Free => {}
                }
            }
            let (retry_at_ms, retry_kind) = {
                let n = &s.nodes[&id];
                (n.quota_retry_at_ms.or(n.retry.map(|r| r.at_ms)), n.retry.map_or(FailureKind::Quota, |r| r.kind))
            };
            if let Some(retry_at_ms) = retry_at_ms {
                if s.paused || now_ms < retry_at_ms {
                    continue;
                }
                if let Some(n) = s.nodes.get_mut(&id) {
                    n.end_wait();
                    n.status = Status::Idle;
                    n.push_log(
                        LogKind::System,
                        if retry_kind == FailureKind::Quota { QUOTA_WAKE_LOG } else { NETWORK_RETRY_LOG },
                    );
                }
                changed = true;
            }
            if !has_mail || s.paused {
                continue;
            }

            // At the limit the mail just stays in the inbox until a turn of that CLI ends.
            let probing = probe_slot.is_some();
            let Some(slot) = probe_slot.or_else(|| self.slots.try_acquire(node_cfg.runtime)) else { continue };
            let inbox_len = s.nodes[&id].inbox.len();
            let Some((item, was_first)) = take_next_item(&mut s, id, node_cfg.wait_all_replies) else {
                // Only replies held back until the others arrive, or status notices that were old news.
                changed |= s.nodes[&id].inbox.len() != inbox_len;
                continue;
            };
            // The marker belongs to the removed item even if this tick rejects it before starting.
            let resumed = was_first && std::mem::take(&mut s.nodes.get_mut(&id).unwrap().resumed);
            changed = true;

            // A queued request may have been closed (interrupted/answered) or cleared since it arrived.
            if let InboxItem::Request(r) = &item
                && !s.requests.get(r).is_some_and(|req| req.open)
            {
                s.log(id, LogKind::System, format!("req {r}은(는) 이미 닫혔거나 없어서 건너뛰었어요"));
                s.refresh_status(id);
                continue;
            }

            if node_cfg.archived {
                if let InboxItem::Request(r) = item {
                    s.record_user_request(r, None, true);
                    s.deliver_reply(r, "[system_error] 대상 에이전트가 보관(archived)됐어요".into(), true);
                }
                s.refresh_status(id);
                continue;
            }

            if let Some(reason) = check_turn_budget(&s, id, &node_cfg) {
                if let InboxItem::Request(r) = &item {
                    s.record_user_request(*r, None, true);
                }
                s.log(id, LogKind::Error, reason.clone());
                fail_inbox_item(&mut s, id, item, &reason);
                s.drop_steer_capped(id);
                s.refresh_status(id);
                continue;
            }

            let (active, mut prompt) = prepare_turn_prompt(&mut s, id, &item);
            if let Some(n) = s.nodes.get_mut(&id) {
                if probing {
                    n.push_log(LogKind::System, QUOTA_WAKE_LOG);
                }
                if resumed {
                    prompt = format!("{RESUME_NOTE}\n\n{prompt}");
                    n.push_log(LogKind::System, "↻ 재시작 전에 하던 작업을 이어서 진행해요");
                }
                n.current = Some(item.clone());
                n.slot = Some(slot);
                n.last_turn_at = Some(now);
            }
            let job = begin_turn(&mut s, id, node_cfg, active, prompt, now);
            start_turn(self.clone(), job);
        }
        // A probe that started no turn after all (nothing it could take, a budget): the next may.
        let idle_probes: Vec<u64> = s
            .nodes
            .iter()
            .filter(|(_, n)| n.probe.is_some() && n.status != Status::Running)
            .map(|(id, _)| *id)
            .collect();
        for id in idle_probes {
            let me = s.blocks.me(id);
            if let Some(key) = s.nodes.get_mut(&id).and_then(|n| n.probe.take()) {
                s.blocks.blocks.end_probe(key, &me);
            }
        }
        // Senders of requests that a long usage limit holds back hear of it; their turn starts on
        // the next tick.
        changed |= super::limit_notice::queue_limit_notices(&mut s, now_ms);
        // Deadlines last: a synthetic reply queued here starts its turn on the next tick.
        changed |= expire_wait_deadlines(&mut s, now);
        changed
    }

    fn run_turn(&self, job: TurnJob) {
        let (id, seq) = (job.node.id, job.turn_seq);
        let outcome = if job.node.runtime == Rt::Agy {
            self.drive_acp(&job)
        } else {
            match spawn_cli(&job) {
                // The turn's files (its MCP config) stay until the CLI has exited.
                Ok((child, prompt, _files)) => self.drive_cli(id, seq, job.node.runtime, child, prompt),
                Err(e) => TurnOutcome {
                    final_text: String::new(),
                    error: Some(format!("실행 실패: {e:#}")),
                    ..Default::default()
                },
            }
        };
        self.finish_turn(id, seq, outcome);
    }

    /// Attaches a spawned child process to `id`, killing it immediately if a stop/timeout already
    /// raced or if the node was deleted before the process finished starting.
    pub(super) fn register_process(&self, id: u64, seq: u64, child: Child) -> Arc<Mutex<ProcessTree>> {
        let child = Arc::new(Mutex::new(ProcessTree::for_turn(child)));
        let mut s = self.lock();
        match s.nodes.get_mut(&id) {
            // A turn that was already finished (forced after a stop) owns no process any more.
            Some(n) if n.turn_seq != seq || n.finished_seq == Some(seq) => {
                child.lock().unwrap().kill().ok();
            }
            Some(n) => {
                n.process = Some(child.clone());
                if n.kill_reason.is_some() {
                    child.lock().unwrap().kill().ok();
                }
            }
            None => {
                child.lock().unwrap().kill().ok();
            }
        }
        child
    }

    /// The node's current turn number (tests drive turns by hand).
    #[cfg(test)]
    pub(super) fn turn_seq_of(&self, id: u64) -> u64 {
        self.lock().nodes.get(&id).map_or(0, |n| n.turn_seq)
    }

    /// Refreshes `last_activity` for `id` without bumping UI version.
    /// Returns `false` if the node was removed while the turn was running.
    pub(super) fn touch_activity(&self, id: u64) -> bool {
        let mut s = self.lock();
        let Some(n) = s.nodes.get_mut(&id) else { return false };
        n.last_activity = Instant::now();
        true
    }

    /// Applies a batch of events to `id`, refreshing activity time and bumping runtime version.
    /// When `events` is empty (e.g. buffered streaming chunks or non-parsed frames), still
    /// refreshes `last_activity` at most once per `ACTIVITY_TOUCH_INTERVAL` without bumping UI
    /// version so long streams never trigger false timeouts.
    /// Returns `false` if the node was removed while the turn was running.
    pub(super) fn apply_turn_events(
        &self,
        id: u64,
        seq: u64,
        mut events: Vec<Ev>,
        out: &mut TurnOutcome,
        last_touch: &mut Instant,
    ) -> bool {
        if events.is_empty() {
            if last_touch.elapsed() < ACTIVITY_TOUCH_INTERVAL {
                return true;
            }
            *last_touch = Instant::now();
            return self.touch_activity(id);
        }
        let mut s = self.lock();
        // Gone, or an older turn still talking after it was finished: stop reading it.
        if !s.nodes.get(&id).is_some_and(|n| n.turn_seq == seq && n.finished_seq != Some(seq)) {
            return false;
        }
        // Not a change of the graph: it is noted below, and alone it redraws nothing.
        let seen = s.take_model(id, &mut events);
        let redraw = !events.is_empty();
        let request = s.nodes.get(&id).and_then(|n| n.active);
        // A probe whose model has begun to answer got past the limit (it fails at the start).
        if events.iter().any(|e| match e {
            Ev::Text(_) | Ev::Draft(_) | Ev::LogWith(LogKind::Tool, ..) => true,
            Ev::Final(text) => !text.trim().is_empty(),
            _ => false,
        }) {
            let n = s.nodes.get_mut(&id).unwrap();
            n.turn_read = true;
            if n.probe.is_some() {
                settle_probe(&mut s, id);
            }
        }
        // A stand-in turn's session and cost baseline are the stand-in run's.
        let own_first_done = s.nodes.get_mut(&id).unwrap().swap_in_standin();
        let events = normalize_claude_usage(s.nodes.get_mut(&id).unwrap(), events);
        for event in &events {
            if let Ev::Usage { input, output, cost } = event {
                s.total_usage.add(*input, *output, *cost);
                if let Some(r) = request.and_then(|r| s.requests.get_mut(&r)) {
                    r.usage.add(*input, *output, *cost);
                }
            }
        }
        let runtime = if own_first_done.is_some() {
            s.nodes.get(&id).and_then(|n| n.turn_runtime)
        } else {
            s.graph.node(id).map(|cfg| cfg.runtime)
        };
        let Some(n) = s.nodes.get_mut(&id) else { return false };
        let events = if n.turn_runtime.is_some() && n.turn_runtime != runtime {
            events.into_iter().filter(|event| !matches!(event, Ev::Session(_))).collect()
        } else {
            events
        };
        let now = Instant::now();
        n.last_activity = now;
        *last_touch = now;
        apply_events_to_node(n, events, out);
        n.swap_out_standin(own_first_done);
        drop(s);
        if redraw {
            self.bump();
        }
        if let Some(seen) = seen {
            seen.note();
        }
        true
    }

    /// Ends turn `seq` of `id`. A turn ends once: a later call (the CLI exiting after the turn was
    /// already finished for it) and a call for an older turn change nothing.
    pub(super) fn finish_turn(&self, id: u64, seq: u64, out: TurnOutcome) {
        // A logout ends the CLIs along with the backend, and maybe a moment before it.
        if out.cut_off {
            let gate = self.lock().gate.clone();
            gate.closes_within(LOGOUT_SPREAD);
        }
        let mut s = self.lock();
        // That is not the turn's failure: it stays running in the last save, so the restart
        // continues it.
        let ended_with_us = out.error.is_some()
            && s.gate.is_closed()
            && s.nodes.get(&id).is_some_and(|n| n.turn_seq == seq && n.kill_reason.is_none());
        if ended_with_us {
            return;
        }
        let changed = finish_turn_locked(&mut s, id, seq, out);
        drop(s);
        if changed {
            self.bump();
        }
    }
}

/// How long after a CLI was ended from outside the backend may still be told to stop.
const LOGOUT_SPREAD: Duration = Duration::from_millis(500);

/// Completes a turn while the caller holds the runtime state lock. Returns whether it changed.
pub(super) fn finish_turn_locked(s: &mut State, id: u64, seq: u64, out: TurnOutcome) -> bool {
    finish_turn_locked_at(s, id, seq, out, crate::quota::now_secs())
}

pub(super) fn finish_turn_locked_at(s: &mut State, id: u64, seq: u64, out: TurnOutcome, now_secs: i64) -> bool {
    let Some((first, active)) = s.nodes.get(&id).map(|n| (n.log_next_seq(), n.active)) else { return false };
    let ended_well = out.error.is_none() && s.nodes[&id].kill_reason.is_none();
    let finished = end_turn(s, id, seq, out, now_secs);
    if finished && let Some(n) = s.nodes.get_mut(&id) {
        // The node is no longer running, but its closing lines still belong to this turn, and
        // to the request it worked on (reply-rules spec 5.2).
        for e in n.log.iter_mut().rev().take_while(|e| e.seq >= first) {
            e.turn_id.get_or_insert(seq);
            if e.turn_req.is_none() {
                e.turn_req = active;
            }
        }
        if ended_well {
            n.check_drawings(seq);
        }
    }
    finished
}

fn logged_quota_clock_retries(
    node: &NodeState,
    text: &str,
    display: &str,
    now: i64,
    rejection: Option<&crate::quota::ClaudeRejection>,
) -> Option<u32> {
    if !crate::quota::has_reset_clock(text)
        || crate::quota::reset_clock_is_near_future(text, now)
        || rejection.and_then(|info| info.resets_at).is_some_and(|at| at > now)
    {
        return None;
    }
    let failed: HashSet<_> =
        node.log.iter().filter(|entry| entry.kind == LogKind::Error).filter_map(|entry| entry.turn_id).collect();
    // The current result's summary precedes its failure; only older completed turns end an incident.
    let after_success = node
        .log
        .iter()
        .rposition(|entry| {
            entry.turn_id != Some(node.turn_seq)
                && (entry.kind == LogKind::ReplyOut
                    || (entry.kind == LogKind::System && entry.usage.is_some() && entry.turn_id.is_some()))
                && entry.turn_id.is_none_or(|turn| !failed.contains(&turn))
        })
        .map_or(0, |index| index + 1);
    let matching: Vec<_> = node.log[after_success..]
        .iter()
        .filter(|entry| entry.kind == LogKind::Error && entry.text == display)
        .filter_map(|entry| i64::try_from(entry.ms / 1000).ok().filter(|&at| at > 0 && at <= now))
        .collect();
    let first = *matching.first()?;
    let reset = crate::quota::reset_clock_at_first_seen(text, first)?;
    if reset > now || (crate::quota::weekly_limit(text, rejection) && now - reset > 3600) {
        return None;
    }
    Some(u32::try_from(matching.into_iter().filter(|&at| at >= reset).count()).unwrap_or(u32::MAX))
}

fn end_turn(s: &mut State, id: u64, seq: u64, out: TurnOutcome, now_secs: i64) -> bool {
    let probe = s.nodes.get(&id).filter(|n| n.turn_seq == seq && n.finished_seq != Some(seq)).and_then(|n| n.probe);
    let finished = end_turn_inner(s, id, seq, out, now_secs);
    if finished && let Some(st) = s.nodes.get_mut(&id).and_then(|n| n.ended_standin.take()) {
        // The last turn of a run the user stopped: the limit or retry it ended with is the
        // stand-in CLI's (its block is kept); the agent waits for its own limit again. An error
        // that waits for the user stays.
        let n = s.nodes.get_mut(&id).unwrap();
        if n.status != Status::Error || n.retry.is_some() {
            n.wait_own_limit(&st, true, now_secs * 1000);
            s.refresh_status(id);
        }
    }
    // A probe that neither got past the limit nor hit it again (another error, a stop) tests
    // nothing any more: the next held agent may.
    if finished && let Some(key) = probe {
        if let Some(n) = s.nodes.get_mut(&id) {
            n.probe = None;
        }
        s.blocks.blocks.end_probe(key, &s.blocks.me(id));
    }
    finished
}

fn end_turn_inner(s: &mut State, id: u64, seq: u64, out: TurnOutcome, now_secs: i64) -> bool {
    let Some(n) = s.nodes.get_mut(&id).filter(|n| n.turn_seq == seq && n.finished_seq != Some(seq)) else {
        return false;
    };
    n.finished_seq = Some(seq);
    n.killed_at = None;
    n.turn_started = None;
    n.process = None;
    n.slot = None;
    let active = n.active.take();
    let killed = n.kill_reason.take();
    let current_item = n.current.take();
    n.status = Status::Idle;
    if let Some(draft) = n.draft.take() {
        n.push_log(LogKind::Assistant, draft.text);
    }
    let given = super::steer::turn_ended(s, id, active, current_item.as_ref(), killed, out.error.is_some());
    let n = s.nodes.get_mut(&id).unwrap();
    if killed == Some(KillReason::Suspended) {
        // The backend is shutting down: leave requests open so a restart re-runs this turn.
        n.turn_failed_note();
        return true;
    }

    let sent = std::mem::take(&mut n.sent_notices);
    let peers_before = n.peers_before.take();
    let setup_before = n.setup_before.take();
    let drawing_before = n.drawing_before.take();
    if (killed.is_none() && out.error.is_some()) || killed == Some(KillReason::Steer) {
        // The agent may never have read them.
        n.notices.splice(0..0, sent);
        if peers_before.is_some() {
            *n.turn_peers_seen() = peers_before;
        }
        if setup_before.is_some() {
            n.setup_seen = setup_before;
        }
        if let Some(before) = drawing_before {
            n.drawing_untold(before);
        }
        n.turn_failed_note();
    }
    n.turn_note = None;

    match (killed, out.error) {
        (Some(KillReason::Steer), _) => s.go_on_steered(id, active),
        (Some(reason), _) => {
            let msg = reason.message();
            s.log(id, LogKind::Error, format!("■ {msg}"));
            if let Some(r) = active {
                s.deliver_reply(r, format!("[system_error] {msg}"), true);
            }
            if reason.sets_error()
                && let Some(n) = s.nodes.get_mut(&id)
            {
                n.status = Status::Error;
            }
        }
        (None, Some(err)) => {
            let mut kind = super::health::classify_failure(&err);
            if out.claude_rejection.is_some()
                && !super::health::nonrenewing_limit(&err)
                && matches!(kind, FailureKind::Other | FailureKind::Network)
            {
                kind = FailureKind::Quota;
            }
            let err_display = format!("{}\n{err}", kind.hint());
            let mut quota_backoff = true;
            let mut quota_plan = None;
            // Only transient failures come back on their own: a quota waits for its reset, a
            // network error retries a few times with exponential backoff. Every retry is a new
            // turn, so the turn caps still apply.
            let retry_at_ms = match (kind, &current_item) {
                (FailureKind::Quota, Some(_)) => {
                    let runtime = turn_cli(s, id).map_or(Rt::ClaudeCli, |(runtime, _)| runtime);
                    let logged_retries = logged_quota_clock_retries(
                        &s.nodes[&id],
                        &err,
                        &err_display,
                        now_secs,
                        out.claude_rejection.as_ref(),
                    );
                    let prior_retries = s.nodes[&id].quota_retries.max(logged_retries.unwrap_or(0));
                    let plan = if logged_retries.is_some() {
                        crate::quota::quota_backoff(now_secs, prior_retries)
                    } else {
                        // The model it ran: Antigravity's limits are per model group.
                        let model = s.run_cfg(id).map_or_else(String::new, |node| {
                            super::defaults::agent_model(&s.graph, &node, s.cli_defaults(&node).as_ref()).0
                        });
                        crate::quota::quota_retry_plan_for(
                            runtime,
                            &model,
                            &err,
                            now_secs,
                            prior_retries,
                            out.claude_rejection.as_ref(),
                        )
                    };
                    quota_backoff = plan.backoff;
                    quota_plan = Some(plan);
                    Some(plan.at_secs * 1000)
                }
                (FailureKind::Network, Some(_)) => {
                    let done = s.nodes.get(&id).map_or(0, |n| n.net_retries);
                    (done < MAX_NET_RETRIES).then(|| now_secs * 1000 + net_retry_delay_ms(done + 1))
                }
                _ => None,
            };
            if let (Some(at_ms), Some(item)) = (retry_at_ms, current_item.clone()) {
                let mut attempt = 0;
                // A known reset holds back the account's other agents too, in every graph.
                let on_block = quota_plan.is_some_and(|plan| record_block(s, id, plan, now_secs));
                if let Some(n) = s.nodes.get_mut(&id) {
                    attempt = if kind == FailureKind::Quota {
                        let attempt = n.quota_retries.saturating_add(1);
                        n.quota_retries = if quota_backoff { attempt } else { 0 };
                        attempt
                    } else {
                        n.net_retries = n.net_retries.saturating_add(1);
                        n.net_retries
                    };
                    n.failure_kind = Some(kind);
                    n.quota_retry_at_ms = (kind == FailureKind::Quota).then_some(at_ms);
                    n.retry = Some(super::RetryState { kind, attempt, at_ms });
                    n.held_by_block = false;
                    n.on_block = on_block;
                    if kind == FailureKind::Quota {
                        n.quota_known = !quota_backoff;
                        n.quota_since_ms.get_or_insert(now_secs * 1000);
                    }
                    n.resumed = true;
                    n.inbox.push_front(item);
                    n.status = Status::Error;
                }
                s.log(id, LogKind::Error, err_display);
                let eta = crate::quota::format_retry_eta(at_ms / 1000, now_secs);
                s.log(
                    id,
                    LogKind::System,
                    if kind == FailureKind::Quota {
                        format!("⏳ 사용량 한도에 도달했어요. {eta}에 한도가 풀리면 자동으로 다시 깨워 작업을 이어갑니다.")
                    } else {
                        format!("⏳ 일시적인 네트워크 오류예요. {eta}에 자동으로 다시 시도해요 ({attempt}/{MAX_NET_RETRIES}).")
                    },
                );
            } else {
                if let Some(n) = s.nodes.get_mut(&id) {
                    n.failure_kind = Some(kind);
                    n.quota_retry_at_ms = None;
                    n.retry = None;
                    n.net_retries = 0;
                    n.clear_block_wait();
                }
                s.log(id, LogKind::Error, err_display.clone());
                if let Some(r) = active {
                    s.deliver_reply(r, format!("[system_error] {err_display}"), true);
                }
                if let Some(n) = s.nodes.get_mut(&id) {
                    n.status = Status::Error;
                }
            }
        }
        (None, None) => {
            if let Some(n) = s.nodes.get_mut(&id) {
                // Its own CLI works again: a later limit may be stood in for on its own.
                if !n.turn_standin {
                    n.standin_declined = None;
                }
                n.quota_retries = 0;
                n.quota_retry_at_ms = None;
                n.net_retries = 0;
                n.retry = None;
                n.failure_kind = None;
                n.clear_block_wait();
            }
            // The account (or model family) works: whatever limit held it back is over.
            if let Some((runtime, family)) = turn_cli(s, id) {
                s.blocks.blocks.clear_covering(runtime, family);
            }
            if let Some(r) = active.filter(|r| s.requests.get(r).is_some_and(|q| q.open)) {
                // The same count as `reply_message`'s (reply-rules spec 2.1).
                let children = s.open_children(r);
                let can_auto = children.is_empty() && !has_unread_reply_for(s, id, r);
                if can_auto {
                    let text =
                        if out.final_text.trim().is_empty() { "(빈 응답)".to_string() } else { out.final_text };
                    s.deliver_reply(r, text, false);
                } else if !children.is_empty() {
                    let line = waiting_line(s, r, &children);
                    let meta = LogMeta { req_id: Some(r), turn_id: Some(seq), ..LogMeta::default() };
                    s.log_with(id, LogKind::System, line, meta);
                }
            }
        }
    }
    s.settle_steer(id, given);
    // A request the turn left open with nothing to wait for (its parts were cancelled meanwhile,
    // and the turn won't be retried on it) still gets a turn that finishes it.
    if let Some(r) = active {
        super::tools::give_parent_a_turn(s, r);
    }
    s.refresh_status(id);
    true
}

/// The line a turn that ends on request `r`, still waiting for `children`, leaves in its agent's
/// log (reply-rules spec 3.1): what it waits for, the first three by id.
fn waiting_line(s: &State, r: ReqId, children: &[ReqId]) -> String {
    let mut list = children
        .iter()
        .take(3)
        .map(|c| format!("{c} {}", s.requests.get(c).map_or_else(String::new, |q| s.request_to_name(q))))
        .collect::<Vec<_>>()
        .join(", ");
    if children.len() > 3 {
        list.push_str(&format!(" 외 {}개", children.len() - 3));
    }
    format!("req {r}: 답장 {}개를 기다려요 ({list}) · 다 오면 이어서 답해요", children.len())
}

/// Records the block a quota failure of `id` with a known reset puts on its CLI (Antigravity's
/// limits are its own). Returns whether a block now holds `id` back, so it wakes when the block goes.
fn record_block(s: &mut State, id: u64, plan: crate::quota::QuotaRetry, now_secs: i64) -> bool {
    // A stand-in run's limit is its CLI's.
    let Some(cfg) = s.run_cfg(id) else { return false };
    // The limit is the one of the CLI the turn ran, even if the agent was switched meanwhile.
    let turn_runtime = turn_cli(s, id).map_or(cfg.runtime, |(runtime, _)| runtime);
    if !plan.backoff && turn_runtime != Rt::Agy {
        let key = super::BlockKey { runtime: turn_runtime, scope: plan.scope };
        let (name, graph) = (cfg.name.clone(), s.blocks.graph.clone());
        let me = s.blocks.me(id);
        let probing = s.nodes.get(&id).is_some_and(|n| n.probe == Some(key));
        let prober = probing.then_some(&me);
        s.blocks.blocks.record_by(key, plan.reset_secs * 1000, plan.window, &name, &graph, now_secs * 1000, prober);
    } else if let Some(key) = s.nodes.get(&id).and_then(|n| n.probe) {
        // The probe hit the limit again without saying until when: the block lasts until this
        // agent's retry, or every held agent would test it at once, one after the other.
        s.blocks.blocks.extend(key, plan.at_secs * 1000 - super::WAKE_BUFFER_MS);
    }
    let family = s.family_of(&cfg);
    s.blocks.blocks.covering(cfg.runtime, family).is_some()
}

/// The CLI `id`'s last turn ran (its config's when it ran none) and the model family it had then,
/// as far as the config still tells: what a turn's limit, or its success, is about.
fn turn_cli(s: &State, id: u64) -> Option<(Rt, Option<crate::quota::QuotaScope>)> {
    let n = s.nodes.get(&id);
    // A stand-in turn ran with the stand-in run's model.
    let mut cfg = s.graph.node(id)?.clone();
    if let Some(st) = n.and_then(NodeState::turn_run) {
        cfg = super::standin::standin_node(&s.graph, &cfg, st.runtime);
        cfg.model = st.model.clone();
    }
    if let Some(runtime) = n.and_then(|n| n.turn_runtime) {
        cfg.runtime = runtime;
    }
    Some((cfg.runtime, s.family_of(&cfg)))
}

/// Stand-in CLIs for tests, by node name, so a test can run real turns through the scheduler.
#[cfg(test)]
pub(super) static TEST_LAUNCHERS: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

#[cfg(test)]
fn test_launcher(node_name: &str) -> Option<PathBuf> {
    TEST_LAUNCHERS.lock().unwrap().iter().find(|(n, _)| n == node_name).map(|(_, p)| p.clone())
}

/// Kills a running turn's whole process tree for `reason`. If its CLI doesn't exit within
/// [`KILL_GRACE`], the scheduler finishes the turn without it.
pub(super) fn kill_turn(n: &mut NodeState, process: &Arc<Mutex<ProcessTree>>, reason: KillReason) {
    mark_killed_at(n, reason, Instant::now());
    process.lock().unwrap().kill().ok();
}

pub(super) fn mark_killed_at(n: &mut NodeState, reason: KillReason, now: Instant) {
    n.kill_reason = Some(reason);
    n.killed_at.get_or_insert(now);
}

pub(super) fn enforce_timeout_at(s: &mut State, id: u64, timeout_min: u32, now: Instant) -> bool {
    // "No limit": silence never stops a turn (the wall-clock limit still may).
    if crate::model::is_unlimited(timeout_min) {
        return false;
    }
    let Some(n) = s.nodes.get_mut(&id) else { return false };
    let limit = Duration::from_secs(u64::from(timeout_min.max(1)) * 60);
    if n.status == Status::Running && now.saturating_duration_since(n.last_activity) >= limit && n.kill_reason.is_none()
    {
        // Mark a timed-out turn even if its process has not finished registering yet.
        mark_killed_at(n, KillReason::Timeout, now);
        if let Some(process) = &n.process {
            process.lock().unwrap().kill().ok();
        }
        return true;
    }
    false
}

/// Ends a turn that has run longer than `limit_min` in total, even if it keeps streaming.
pub(super) fn enforce_wall_clock_at(s: &mut State, id: u64, limit_min: u32, now: Instant) -> bool {
    let Some(n) = s.nodes.get_mut(&id) else { return false };
    let limit = Duration::from_secs(u64::from(limit_min.max(1)) * 60);
    let over = n.turn_started.is_some_and(|started| now.saturating_duration_since(started) >= limit);
    if n.status == Status::Running && over && n.kill_reason.is_none() {
        mark_killed_at(n, KillReason::WallClock, now);
        if let Some(process) = &n.process {
            process.lock().unwrap().kill().ok();
        }
        return true;
    }
    false
}

/// Logged when a quota wait ends and the node goes back to work.
const QUOTA_WAKE_LOG: &str = "♻ 사용량 한도가 복구되어 에이전트를 자동으로 다시 깨워 작업을 이어갑니다.";
const NETWORK_RETRY_LOG: &str = "♻ 네트워크 오류 후 같은 작업을 자동으로 다시 시도해요.";

/// What a usage-limit block lets a node with mail do this tick.
enum Gate {
    /// No block holds it back.
    Free,
    /// It waits: no turn, its inbox untouched.
    Hold,
    /// It tests the block with a turn, in this place under the per-CLI limit.
    Probe(super::slots::Slot),
}

/// "⏳ Codex 한도가 12월 20일 02:24까지 막혀 있어요. dev-core가 먼저 걸렸어요. 그때 이어서 해요."
fn block_hold_line(block: &super::Block) -> String {
    let until = chrono::DateTime::from_timestamp_millis(block.reset_ms)
        .map(|at| at.with_timezone(&chrono::Local).format("%-m월 %-d일 %H:%M").to_string())
        .unwrap_or_default();
    format!(
        "⏳ {} 한도가 {until}까지 막혀 있어요. {}가 먼저 걸렸어요. 그때 이어서 해요.",
        block.runtime.label(),
        block.first_node
    )
}

/// Decides whether the block of `id`'s CLI (and model family) lets it start a turn. Only for a node
/// that has mail and runs no turn, in a graph that is not paused. Returns whether it changed.
fn block_gate(s: &mut State, slots: &Arc<super::RuntimeSlots>, id: u64, cfg: &AgentNode, now_ms: i64) -> (Gate, bool) {
    let family = s.family_of(cfg);
    let mut block = s.blocks.blocks.covering(cfg.runtime, family);
    let me = s.blocks.me(id);
    // A probe of this graph that is no longer running (its turn ended unnoticed) tests nothing.
    if let Some(b) = block.as_mut()
        && let Some(p) = b.probing.clone()
        && p.graph == me.graph
        && p != me
        && !s.nodes.get(&p.node).is_some_and(|n| n.probe == Some(b.key()))
    {
        s.blocks.blocks.end_probe(b.key(), &p);
        b.probing = None;
    }
    // Only replies held back until the others arrive: nothing to test the block with, so the
    // probe stays free for an agent that can start a turn. Old news goes now, as it would when
    // taken.
    let dropped = block.is_some() && super::limit_notice::drop_stale_notices(s, id);
    let ready = has_ready_inbox_item(s, id, true);
    let Some(n) = s.nodes.get_mut(&id) else { return (Gate::Free, dropped) };
    if block.is_some() && !ready {
        return (Gate::Hold, dropped);
    }
    let Some(block) = block else {
        n.probe_now = false;
        if !n.held_by_block && !n.on_block {
            return (Gate::Free, false);
        }
        // The block is gone (a turn of that account succeeded somewhere): back to work now,
        // before the node's own time.
        n.end_wait();
        // The limit is over: a later one is a new one.
        n.quota_since_ms = None;
        if n.status == Status::Error {
            n.status = Status::Idle;
        }
        n.push_log(LogKind::System, QUOTA_WAKE_LOG);
        return (Gate::Free, true);
    };
    let wake = block.wake_ms();
    // A failed wait that doesn't know its reset (a backoff) follows the block, which does: it
    // doesn't test the limit again at every short backoff.
    let mut changed = dropped;
    if !n.held_by_block && !n.quota_known && n.quota_retry_at_ms.is_some_and(|at| at != wake) {
        n.quota_retry_at_ms = Some(wake);
        if let Some(retry) = n.retry.as_mut() {
            retry.at_ms = wake;
        }
        n.quota_known = true;
        changed = true;
    }
    // A failed wait (not a hold) still ends at its own time, but as the block's probe: one agent
    // at a time tests a limit.
    let own_at = n.quota_retry_at_ms.or(n.retry.map(|r| r.at_ms));
    let own_due = !n.held_by_block && own_at.is_some_and(|at| now_ms >= at);
    let due = now_ms >= block.wake_ms() || n.probe_now || own_due;
    if due
        && block.probing.as_ref().is_none_or(|p| *p == me)
        && let Some(slot) = slots.try_acquire(cfg.runtime)
        && s.blocks.blocks.try_probe(block.key(), &me)
    {
        // The ♻ line is written when the turn really starts.
        n.end_wait();
        n.probe = Some(block.key());
        n.probe_now = false;
        if n.status == Status::Error {
            n.status = Status::Idle;
        }
        return (Gate::Probe(slot), true);
    }
    // Already waiting for this block: nothing is written again, not even when it is time to test.
    // A held node only follows a new time the block got (a probe hit the limit again).
    if n.held_by_block {
        if now_ms >= wake || n.quota_retry_at_ms == Some(wake) {
            return (Gate::Hold, changed);
        }
        n.quota_retry_at_ms = Some(wake);
        if let Some(retry) = n.retry.as_mut() {
            retry.at_ms = wake;
        }
        return (Gate::Hold, true);
    }
    // A failed wait keeps its own state (and time) while the block lasts.
    if own_at.is_some() {
        return (Gate::Hold, changed);
    }
    // The same fields as a failed quota wait, so screens and saves read them alike.
    let attempt = n.retry.map_or(1, |r| r.attempt);
    n.quota_retry_at_ms = Some(wake);
    n.retry = Some(super::RetryState { kind: FailureKind::Quota, attempt, at_ms: wake });
    n.failure_kind = Some(FailureKind::Quota);
    n.status = Status::Error;
    n.held_by_block = true;
    n.on_block = false;
    n.quota_known = true;
    n.quota_since_ms.get_or_insert(now_ms);
    if n.block_logged != Some(block.id) {
        n.block_logged = Some(block.id);
        n.push_log(LogKind::System, block_hold_line(&block));
    }
    (Gate::Hold, true)
}

/// A node held by a block that has nothing left to do (its requests were cancelled) waits for nothing.
fn drop_idle_hold(s: &mut State, id: u64) -> bool {
    let Some(n) = s.nodes.get_mut(&id).filter(|n| n.held_by_block) else { return false };
    n.end_wait();
    // Its limit is no longer its business: a later one is a new one.
    n.quota_since_ms = None;
    if n.status == Status::Error {
        n.status = Status::Idle;
    }
    s.refresh_status(id);
    true
}

/// `id`'s probe turn got past the limit (it answered, or ran long enough): its block is over.
fn settle_probe(s: &mut State, id: u64) -> bool {
    let me = s.blocks.me(id);
    let Some(key) = s.nodes.get_mut(&id).and_then(|n| n.probe.take()) else { return false };
    s.blocks.blocks.clear_probed(key, &me)
}

/// Whether `id` has an item it could take now. A status notice that is not old news is never held
/// back; `notices: false` leaves them out.
pub(super) fn has_ready_inbox_item(s: &State, id: u64, notices: bool) -> bool {
    let Some(node) = s.nodes.get(&id) else {
        return false;
    };
    let wait_all = s.graph.node(id).is_some_and(|node| node.wait_all_replies);
    let parents: Vec<Option<ReqId>> =
        node.inbox.iter().map(|i| if i.is_notice() { None } else { reply_parent(s, i) }).collect();
    node.inbox.iter().zip(&parents).any(|(item, parent)| {
        if item.is_notice() {
            return notices && item.replies().iter().any(|r| !super::limit_notice::notice_is_stale(s, r.child));
        }
        parent.is_none_or(|p| replies_ready(s, node, &parents, p, wait_all))
    })
}

/// Whether the replies in `node`'s inbox for request `parent` may go now (`parents` has each
/// inbox item's). A batch goes once one of its replies may: what was held back goes with it.
/// The user's answers wait until every question to the user the request waits for is answered,
/// whatever `wait_all` says; answers to questions are never held by other replies, and questions
/// to the user don't hold other replies (ask-user spec 2.2, 2.4). With `wait_all`, other replies
/// wait while the request still waits for other agents, unless one is an error.
fn replies_ready(s: &State, node: &NodeState, parents: &[Option<ReqId>], parent: ReqId, wait_all: bool) -> bool {
    let Some(request) = s.requests.get(&parent).filter(|p| p.open) else { return true };
    if node.release_held.contains(&parent) {
        return true;
    }
    let items: Vec<&InboxItem> =
        node.inbox.iter().zip(parents).filter(|(_, p)| **p == Some(parent)).map(|(i, _)| i).collect();
    let error = items.iter().any(|i| i.has_error());
    let user_waits = s.open_user_waits(request.id).len();
    let others = s.open_children(request.id).iter().filter(|c| !s.requests[c].is_user_question()).count();
    items.iter().flat_map(|i| i.replies()).any(|r| match s.requests.get(&r.child) {
        Some(q) if q.is_user_question() => user_waits == 0,
        Some(q) if q.ask.is_some() => true,
        _ => !wait_all || error || others == 0,
    })
}

/// The open requests sent for each open request, questions to the user left out: nobody works on
/// them, and they say nothing about usage limits (ask-user spec 2.4).
fn open_request_children(s: &State) -> HashMap<ReqId, Vec<ReqId>> {
    let mut children: HashMap<_, Vec<_>> = HashMap::new();
    for request in s.requests.values().filter(|request| request.open && !request.is_user_question()) {
        if let Some(parent) = request.parent {
            children.entry(parent).or_default().push(request.id);
        }
    }
    children
}

fn descendants_wait_only_for_quota(s: &State, parent: ReqId, children: &HashMap<ReqId, Vec<ReqId>>) -> bool {
    let mut seen = HashSet::from([parent]);
    let mut pending = vec![parent];
    let mut found_quota_leaf = false;
    while let Some(parent) = pending.pop() {
        for &id in children.get(&parent).into_iter().flatten() {
            if !seen.insert(id) {
                continue;
            }
            // Only the user's answer is left below it: neutral, its siblings decide.
            if waits_only_for_user_below(s, id, children) {
                continue;
            }
            pending.push(id);
            let request = &s.requests[&id];
            let Some(node) = s.nodes.get(&request.to) else {
                return false;
            };
            if node.status == Status::Running || node.retry.is_some_and(|retry| retry.kind != FailureKind::Quota) {
                return false;
            }
            let has_children = children.contains_key(&id);
            if node.quota_retry_at_ms.is_some() || node.retry.is_some_and(|retry| retry.kind == FailureKind::Quota) {
                // Repeated backoff without a known reset must not suspend the parent's deadline forever.
                if node.quota_retries as usize >= crate::quota::BACKOFF_SECS.len() {
                    return false;
                }
                found_quota_leaf |= !has_children;
                continue;
            }
            // Held wait-all replies do not make an intermediate request runnable, and neither does
            // a status notice: the clock above would run again while it waits to be read.
            if request.started_ms.is_none() || has_ready_inbox_item(s, request.to, false) || !has_children {
                return false;
            }
        }
    }
    found_quota_leaf
}

/// Whether nothing is left under open request `id` but questions to the user (ask-user spec 2.4):
/// no agent works on, retries, or could take up anything in its subtree, and at least one
/// question to the user waits there. Such a child neither holds a parent's deadline nor runs it.
fn waits_only_for_user_below(s: &State, id: ReqId, children: &HashMap<ReqId, Vec<ReqId>>) -> bool {
    if !s.user_waits_below(id) {
        return false;
    }
    let mut stack = vec![id];
    let mut seen = HashSet::from([id]);
    while let Some(at) = stack.pop() {
        let request = &s.requests[&at];
        let Some(node) = s.nodes.get(&request.to) else { return false };
        if node.status == Status::Running
            || node.retry.is_some()
            || node.quota_retry_at_ms.is_some()
            || request.started_ms.is_none()
            || has_ready_inbox_item(s, request.to, false)
        {
            return false;
        }
        for &child in children.get(&at).into_iter().flatten() {
            if seen.insert(child) {
                stack.push(child);
            }
        }
    }
    true
}

/// Counts waiting time on requests that wait for children (only while not paused or entirely quota-blocked) and, once a
/// request has waited `limits.max_wait_min` (or the default of a `wait_all_replies` agent), gives up on its children: every open child request
/// and everything below it is interrupted, child turns still working on them are stopped, and
/// the waiting agent gets one `[timeout]` reply so it can carry on. Returns whether anything
/// changed.
pub(super) fn expire_wait_deadlines(s: &mut State, now: Instant) -> bool {
    if s.paused {
        for node in s.nodes.values_mut() {
            node.wait_tick = Some(now);
        }
        return false;
    }
    let children = open_request_children(s);
    let quota_waiting: HashSet<_> = s
        .requests
        .values()
        .filter(|r| r.open && r.pending > 0)
        .filter(|r| descendants_wait_only_for_quota(s, r.id, &children))
        .map(|r| r.id)
        .collect();
    let ids: Vec<u64> = s.nodes.keys().copied().collect();
    for id in ids {
        let Some(n) = s.nodes.get_mut(&id) else { continue };
        let elapsed = n.wait_tick.map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64);
        n.wait_tick = Some(now);
        if elapsed == 0 {
            continue;
        }
        for r in
            s.requests.values_mut().filter(|r| r.to == id && r.open && r.pending > 0 && !quota_waiting.contains(&r.id))
        {
            r.waited_ms = r.waited_ms.saturating_add(elapsed);
        }
    }
    let graph_limit = s.graph.limits.max_wait_min.filter(|m| *m > 0);
    let limit_of = |node: u64| {
        let wait_all = s.graph.node(node).is_some_and(|n| n.wait_all_replies);
        graph_limit.or(wait_all.then_some(crate::model::WAIT_ALL_DEADLINE_MIN))
    };
    let mut expired: Vec<(ReqId, u32)> = s
        .requests
        .values()
        .filter(|r| r.open && r.pending > 0)
        .filter_map(|r| limit_of(r.to).filter(|min| r.waited_ms >= u64::from(*min) * 60_000).map(|min| (r.id, min)))
        .collect();
    expired.sort_unstable();
    let mut changed = false;
    for &(parent, limit_min) in &expired {
        changed |= expire_children(s, parent, limit_min, now);
    }
    changed
}

/// Gives up on what `parent` waits for, past its deadline. Questions to the user, default
/// questions and children that only wait for the user below them stay (ask-user spec 2.4): when
/// only these are left, replies a `wait_all` agent holds go once. Either way the clock starts over,
/// so the next tick doesn't find the same deadline. Returns whether anything changed.
fn expire_children(s: &mut State, parent: ReqId, limit_min: u32, now: Instant) -> bool {
    let now_ms = chrono::Local::now().timestamp_millis();
    let mut children: Vec<ReqId> = s
        .requests
        .values()
        .filter(|r| r.parent == Some(parent) && r.open)
        .filter(|r| !r.is_user_question() && !s.user_waits_below(r.id))
        .map(|r| r.id)
        .collect();
    children.sort_unstable();
    // Each child's whole subtree, found through the parent links.
    let mut subtree = children.clone();
    let mut i = 0;
    while i < subtree.len() {
        let id = subtree[i];
        subtree.extend(s.requests.values().filter(|r| r.parent == Some(id) && r.open && r.ask.is_none()).map(|r| r.id));
        i += 1;
    }
    for rid in &subtree {
        let Some(r) = s.requests.get_mut(rid) else { continue };
        if r.ask.is_some() {
            // A question to the agent that sent the request closes as a question.
            continue;
        }
        super::interrupt_request(r, now_ms);
        let to = r.to;
        if let Some(n) = s.nodes.get_mut(&to)
            && n.status == Status::Running
            && n.active == Some(*rid)
            && n.kill_reason.is_none()
        {
            mark_killed_at(n, KillReason::Deadline, now);
            if let Some(process) = &n.process {
                process.lock().unwrap().kill().ok();
            }
        }
    }
    for rid in &subtree {
        if s.requests.get(rid).is_some_and(|r| r.open && r.ask.is_some()) {
            s.close_question(*rid, AskOutcome::Closed { reason: format!("응답 기한({limit_min}분)이 지났어요") });
        }
    }
    s.close_orphan_questions();
    let left = s.open_children(parent).len();
    let Some(p) = s.requests.get_mut(&parent) else { return false };
    p.pending = left;
    p.waited_ms = 0;
    let waiting_node = p.to;
    let Some(&first) = children.first() else {
        // Only the user is waited for: what is held goes once (a `wait_all` agent's default
        // deadline does that for one silent child).
        let held = s
            .nodes
            .get(&waiting_node)
            .is_some_and(|n| n.inbox.iter().any(|i| !i.is_notice() && reply_parent(s, i) == Some(parent)));
        if held && let Some(n) = s.nodes.get_mut(&waiting_node) {
            n.release_held.push(parent);
            return true;
        }
        return false;
    };
    let names: Vec<String> = children
        .iter()
        .filter_map(|c| s.requests.get(c).map(|r| format!("{} (req {c})", s.request_to_name(r))))
        .collect();
    let content = format!("[timeout] child {} did not reply within {limit_min} minutes", names.join(", "));
    let from = s.requests.get(&first).map_or(0, |r| r.to);
    s.log(
        waiting_node,
        LogKind::System,
        format!("⏱ 자식 응답 기한({limit_min}분)이 지나 기다리던 요청을 닫았어요: {}", names.join(", ")),
    );
    if let Some(n) = s.nodes.get_mut(&waiting_node) {
        n.inbox.push_back(InboxItem::Reply { child: first, from, content, error: true, notice: false });
    }
    let touched: Vec<u64> = subtree.iter().filter_map(|r| s.requests.get(r).map(|r| r.to)).collect();
    for node in touched.into_iter().chain([waiting_node]) {
        s.refresh_status(node);
    }
    true
}

/// Checks per-node, per-group, and global turn budgets; returns a human-readable error if exceeded.
pub(super) fn check_turn_budget(s: &State, id: u64, node_cfg: &AgentNode) -> Option<String> {
    let limits = s.graph.limits;
    let tokens = s.total_usage.input_tokens.saturating_add(s.total_usage.output_tokens);
    if limits.max_tokens > 0 && tokens >= limits.max_tokens {
        return Some(format!("전체 토큰 예산({})을 소진했어요 · 새 턴을 시작하지 않아요", limits.max_tokens));
    }
    if limits.max_cost_usd > 0.0 && s.total_usage.cost_usd >= limits.max_cost_usd {
        return Some(format!("전체 비용 예산(${:.2})을 소진했어요 · 새 턴을 시작하지 않아요", limits.max_cost_usd));
    }
    if s.nodes[&id].turns >= node_cfg.max_turns {
        return Some(format!("{} 의 턴 상한({})에 도달했어요", node_cfg.name, node_cfg.max_turns));
    }
    if let Some(g) = s.graph.group_of(id) {
        let used = s.group_turns.get(&g.id).copied().unwrap_or(0);
        if used >= g.max_turns {
            return Some(format!("그룹 {} 의 턴 상한({})에 도달했어요", g.name, g.max_turns));
        }
    }
    if s.total_turns >= s.max_total_turns {
        return Some(format!("전체 턴 상한({})에 도달했어요", s.max_total_turns));
    }
    None
}

/// The request whose handling asked the questions that `item` answers.
fn reply_parent(s: &State, item: &InboxItem) -> Option<ReqId> {
    item.reply_child().and_then(|c| s.requests.get(&c)).and_then(|c| c.parent)
}

/// Takes the next item `id` should handle, and whether it was first in line. Replies belonging to
/// the same parent request come out together as one batch, wherever they are in the inbox;
/// requests are never merged. With `wait_all`, replies stay in the inbox while their parent still
/// waits for others (later items go ahead), unless one of them is an error. Status notices are
/// never held and never go with replies: they come out together, by themselves, and those that
/// are old news by now are dropped.
/// Where in `id`'s inbox the first item is that may be taken now and is about one of `requests`
/// (the request itself, or replies for it): a stand-in run finishes its work first (quota-routing
/// spec 5.3).
pub(super) fn ready_item_of(s: &State, id: u64, requests: &[ReqId]) -> Option<usize> {
    let wait_all = s.graph.node(id).is_some_and(|n| n.wait_all_replies);
    let node = s.nodes.get(&id)?;
    let parents: Vec<Option<ReqId>> =
        node.inbox.iter().map(|i| if i.is_notice() { None } else { reply_parent(s, i) }).collect();
    (0..node.inbox.len()).find(|&pos| {
        let about = match &node.inbox[pos] {
            InboxItem::Request(r) => Some(*r),
            item if item.is_notice() => None,
            _ => parents[pos],
        };
        about.is_some_and(|r| requests.contains(&r))
            && parents[pos].is_none_or(|p| replies_ready(s, node, &parents, p, wait_all))
    })
}

pub(super) fn take_next_item(s: &mut State, id: u64, wait_all: bool) -> Option<(InboxItem, bool)> {
    super::limit_notice::drop_stale_notices(s, id);
    let node = s.nodes.get(&id)?;
    let inbox = &node.inbox;
    let parents: Vec<Option<ReqId>> =
        inbox.iter().map(|i| if i.is_notice() { None } else { reply_parent(s, i) }).collect();
    // A stand-in run whose limit is over finishes its own work before anything new.
    let finishing = node.standin.as_ref().filter(|_| node.standin_finishing).map(|st| st.requests.clone());
    let first = || parents.iter().position(|p| p.is_none_or(|p| replies_ready(s, node, &parents, p, wait_all)));
    let pos = finishing.and_then(|requests| ready_item_of(s, id, &requests)).or_else(first)?;
    let parent = parents[pos];
    let notice = inbox[pos].is_notice();
    let n = s.nodes.get_mut(&id)?;
    n.standin_finishing = false;
    if let Some(p) = parent {
        n.release_held.retain(|r| *r != p);
    }
    let inbox = &mut n.inbox;
    if notice {
        let (notices, rest): (VecDeque<_>, VecDeque<_>) =
            std::mem::take(inbox).into_iter().partition(InboxItem::is_notice);
        *inbox = rest;
        let batch = notices.iter().flat_map(InboxItem::replies).collect();
        return InboxItem::from_replies(batch).map(|item| (item, pos == 0));
    }
    if parent.is_none() {
        return inbox.remove(pos).map(|item| (item, pos == 0));
    }
    let mut batch = Vec::new();
    let mut rest = std::collections::VecDeque::new();
    for (item, p) in std::mem::take(inbox).into_iter().zip(parents) {
        if p == parent {
            batch.extend(item.replies());
        } else {
            rest.push_back(item);
        }
    }
    *inbox = rest;
    InboxItem::from_replies(batch).map(|item| (item, pos == 0))
}

fn fail_inbox_item(s: &mut State, id: u64, item: InboxItem, reason: &str) {
    if item.is_notice() {
        // Only news: the request it is about, and the one that waits for it, stay open.
        super::limit_notice::drop_notice(s, id, &item, reason);
        return;
    }
    match item {
        InboxItem::Request(r) => {
            s.deliver_reply(r, format!("[system_error] {reason}"), true);
        }
        replies => {
            let parent = reply_parent(s, &replies);
            if let Some(parent) = parent
                && s.requests.get(&parent).is_some_and(|p| p.open)
            {
                s.deliver_reply(parent, format!("[system_error] {reason}"), true);
                return;
            }
            // Nobody waits for these replies, but their text must not vanish.
            for ReplyItem { child, from, content, .. } in replies.replies() {
                let Some(Party::Node(node)) = s.requests.get(&child).map(|c| c.from) else {
                    continue;
                };
                let who = s.name(from);
                let line = format!("늦은 답장 (req {child}, {who}) — {reason}. 기록만 남겨요:\n{content}");
                s.log_with(node, LogKind::System, line, LogMeta::message(child, who));
            }
        }
    }
}

/// Prepended to a turn that re-runs work a backend shutdown interrupted.
const RESUME_NOTE: &str = "[resumed] The app was shut down while you were handling the message below, and it has now restarted. Your earlier turn may have done part of the work already: check the workspace and your open requests (list_peers shows open_requests_from_me) before repeating anything, then continue from where you left off.";

/// A fresh 6-hex marker for one turn's message. The real header and footer carry it, so text inside
/// a message that imitates a header (`[request 9 from user]`) can't pass for one.
fn turn_nonce() -> String {
    crate::remote::random_token()[..6].to_string()
}

/// How `id`'s peers differ from what its session was told, and marks them as told. A session is
/// only given the system prompt's list when it starts (Codex, Antigravity) or may overlook that
/// it changed, so a change is also said in the turn's message. `None` when there is nothing new.
fn peer_changes(s: &mut State, id: u64) -> Option<String> {
    let now = s.peer_list(id);
    let n = s.nodes.get_mut(&id)?;
    // A stand-in run's session knows what it was told; the agent's own session is told what
    // changed meanwhile when it is back.
    let (seen, first_done) = match n.standin.as_mut() {
        Some(st) => (&mut st.peers_seen, st.session_id.is_some()),
        None => (&mut n.peers_seen, n.first_turn_done),
    };
    let before = seen.replace(now.clone())?;
    // A new session reads the current list in its system prompt.
    if before == now || !first_done {
        return None;
    }
    let mut lines = Vec::new();
    for (peer, line) in &now {
        match before.get(peer) {
            None => lines.push(format!("+ new: {line}")),
            Some(old) if old != line => lines.push(format!("~ changed: {line}")),
            Some(_) => {}
        }
    }
    for (peer, line) in &before {
        if !now.contains_key(peer) {
            let who = line.split_once(&format!(" (id {peer}): ")).map_or("", |(name, _)| name);
            lines.push(format!("- gone: {who} (id {peer}); you can no longer send to it"));
        }
    }
    n.peers_before = Some(before);
    Some(lines.join("\n"))
}

/// A hash of what a session is told about its agent in the system prompt: name, role and
/// instructions. FNV-1a, so a saved value means the same in the next version.
pub(super) fn setup_hash(node: &AgentNode) -> u64 {
    fnv(&[node.name.trim(), "\u{0}", node.description.trim(), "\u{0}", node.system_prompt.trim()])
}

/// [`setup_hash`] as 2848d9d and before saved it: the instructions untrimmed. A session told that
/// is taken as told the same, so blank lines alone never make a block.
fn setup_hash_untrimmed(node: &AgentNode) -> u64 {
    fnv(&[node.name.trim(), "\u{0}", node.description.trim(), "\u{0}", node.system_prompt.as_str()])
}

fn fnv(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in part.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// What changed in `id`'s name, role or instructions since its session was told, as the block
/// its next turn starts with, and marks it told (graph-edit spec 4.1). `None` for a new session,
/// which reads it all in the system prompt, and for an older save, which keeps no value: that is
/// taken as told.
fn setup_change(s: &mut State, id: u64, node: &AgentNode) -> Option<String> {
    let now = setup_hash(node);
    let n = s.nodes.get_mut(&id)?;
    let before = n.setup_seen.replace(now)?;
    if before == now || before == setup_hash_untrimmed(node) || !n.first_turn_done {
        return None;
    }
    n.setup_before = Some(before);
    let nonce = turn_nonce();
    let role = node.description.trim();
    let mut text = format!("You are now \"{}\".", node.name.trim());
    if !role.is_empty() {
        text.push_str(&format!(" Role: {role}"));
    }
    let instructions = node.system_prompt.trim();
    let instructions = if instructions.is_empty() { "(no instructions of your own now)" } else { instructions };
    Some(format!(
        "[your setup changed] since your last turn · #{nonce}\n{text}\nYour instructions now replace the earlier ones:\n{instructions}\n--- end #{nonce}"
    ))
}

/// The prompt for `item`, after the notices waiting for `id`, which this turn uses up.
pub(super) fn prepare_turn_prompt(s: &mut State, id: u64, item: &InboxItem) -> (Option<ReqId>, String) {
    let nonce = turn_nonce();
    let mut prompt = String::new();
    if let Some(n) = s.nodes.get_mut(&id) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut notices = std::mem::take(&mut n.notices);
        notices.retain(|notice| !notice.expired(now_ms));
        for Notice { from, content, .. } in &notices {
            prompt.push_str(&format!(
                "[참고] {from}: (FYI, no reply needed) · #{nonce}\n{content}\n--- end #{nonce}\n\n"
            ));
        }
        n.sent_notices = notices;
    }
    if let Some(changes) = peer_changes(s, id) {
        prompt.push_str(&format!("[peers changed] since your last turn · #{nonce}\n{changes}\n--- end #{nonce}\n\n"));
    }
    let note = s.nodes.get_mut(&id).and_then(|n| n.drawing_note(&nonce));
    let (active, message) = message_prompt(s, id, item, &nonce);
    match note {
        Some(DrawingNote::LastTurn(note)) => prompt.push_str(&format!("{note}\n\n")),
        // Only the launcher knows whether the session reads its system prompt every turn.
        Some(DrawingNote::Guide(guide)) => {
            if let Some(n) = s.nodes.get_mut(&id) {
                n.drawing_guide = Some((message.len(), guide));
            }
        }
        None => {}
    }
    (active, prompt + &message)
}

/// Request `req` as its agent reads it.
pub(super) fn request_text(req: &super::Request, sender: &str, nonce: &str) -> String {
    let r = req.id;
    match (req.ask.is_some(), req.parent) {
        // A question about a request this agent sent (ask-user spec 2.5).
        (true, Some(p)) => format!(
            "[request {r} from {sender} · #{nonce}]\nQuestion about your request {p}, which {sender} is still working on:\n{}\n--- end #{nonce}\n\n{sender} waits for your answer. Answer with reply_message(request_id={r}) or end your turn with the answer. If only the user can decide this, tell {sender} to ask the user directly.",
            req.content
        ),
        _ => format!(
            "[request {r} from {sender} · #{nonce}]\n{}\n--- end #{nonce}\n\nWhen you are done, answer once: reply_message(request_id={r}), or end your turn with the answer as your final message. If you send requests for it, answer after their replies arrive.",
            req.content
        ),
    }
}

/// One reply (or answer to a question) as the agent that asked reads it; `parent` is the request
/// it asked for.
pub(super) fn reply_text(s: &State, reply: &ReplyItem, parent: Option<ReqId>, nonce: &str) -> String {
    let ReplyItem { child, from, content, error, .. } = reply;
    let question = s.requests.get(child).and_then(|q| q.ask.as_ref());
    if question.is_some_and(|a| a.to_user) {
        let of = parent.map_or_else(String::new, |p| format!(" (request {p})"));
        return format!("[answer to your question {child}, from user · #{nonce}]{of}\n{content}\n--- end #{nonce}\n\n");
    }
    let sent_for = match parent {
        Some(p) if s.requests.get(&p).is_some_and(|p| !p.open) => {
            format!(" (you sent it while handling request {p}, which you already answered)")
        }
        Some(p) => format!(" (you sent it while handling request {p})"),
        None => String::new(),
    };
    let tag = match (*error, question.is_some()) {
        (true, _) => "error for your request",
        (false, true) => "answer to your question",
        (false, false) => "reply to your request",
    };
    format!("[{tag} {child}, from {} · #{nonce}]{sent_for}\n{content}\n--- end #{nonce}\n\n", s.name(*from))
}

/// What open request `p` still waits for, for its agent: other agents, and the user, said apart
/// (ask-user spec 2.5). `None` when it waits for nothing.
pub(super) fn still_open_text(s: &State, p: ReqId) -> Option<String> {
    let (asked_user, pending): (Vec<ReqId>, Vec<ReqId>) =
        s.open_children(p).into_iter().partition(|c| s.requests[c].is_user_question());
    if pending.is_empty() && asked_user.is_empty() {
        return None;
    }
    let list = |ids: &[ReqId]| ids.iter().map(ReqId::to_string).collect::<Vec<_>>().join(", ");
    let mut text = String::new();
    if !pending.is_empty() {
        text.push_str(&format!("Replies still pending for request {p}: {} ({}). ", pending.len(), list(&pending)));
    }
    if !asked_user.is_empty() {
        text.push_str(&format!(
            "Questions to the user still open for request {p}: {} ({}). ",
            asked_user.len(),
            list(&asked_user)
        ));
    }
    text.push_str(&format!("You can't answer {p} until they arrive; do any other work, then end your turn."));
    Some(text)
}

fn message_prompt(s: &mut State, id: u64, item: &InboxItem, nonce: &str) -> (Option<ReqId>, String) {
    // The message opens the turn `begin_turn` is about to start.
    let turn_id = s.nodes.get(&id).map(|n| n.turn_seq + 1);
    match item {
        InboxItem::Request(r) => {
            let Some(req) = s.requests.get(r).cloned() else {
                return (None, format!("[request {r}] (no longer exists)"));
            };
            if let Some(prompt) = s.steer_prompt(id, *r, nonce) {
                return (Some(*r), prompt);
            }
            if req.finish_due {
                return (Some(*r), finish_prompt(s, id, *r, turn_id));
            }
            let sender = s.party_name(req.from);
            if req.started_ms.is_none() && req.from == Party::User {
                s.record_user_request(*r, turn_id, false);
            }
            if req.from != Party::User {
                let meta = LogMeta { turn_id, turn_req: Some(*r), ..LogMeta::message(*r, &sender) };
                s.log_with(id, LogKind::RequestIn, format!("← {sender} (req {r}): {}", req.content), meta);
            }
            (Some(*r), request_text(&req, &sender, nonce))
        }
        notices if notices.is_notice() => super::limit_notice::notice_prompt(s, id, notices, nonce, turn_id),
        replies => {
            let parent = reply_parent(s, replies);
            let parent_req = parent.and_then(|p| s.requests.get(&p)).cloned();
            // A late reply: the sender already answered the request it asked this for.
            let closed = parent_req.as_ref().is_some_and(|p| !p.open);
            let replies = replies.replies();
            let mut prompt = String::new();
            if replies.len() > 1 {
                prompt.push_str(&format!("{} replies arrived; here they are together.\n\n", replies.len()));
            }
            let mut answers = false;
            let mut in_chat = false;
            for reply in &replies {
                let ReplyItem { child, from, content, error, .. } = reply;
                prompt.push_str(&reply_text(s, reply, parent, nonce));
                let question = s.requests.get(child).and_then(|q| q.ask.clone());
                if question.as_ref().is_some_and(|a| a.to_user) {
                    // Logged when it came (4.7); its header only the backend writes (5.5).
                    answers = true;
                    in_chat |=
                        matches!(question.and_then(|a| a.outcome), Some(AskOutcome::Answered { chat: true, .. }));
                    continue;
                }
                let who = s.name(*from);
                s.log_with(
                    id,
                    if *error { LogKind::Error } else { LogKind::ReplyIn },
                    format!("← {who} 답장 (req {child}): {content}"),
                    LogMeta { turn_id, turn_req: parent, ..LogMeta::message(*child, &who) },
                );
            }
            if in_chat {
                prompt.push_str("The user wrote this in your chat while the question was open; it may also contain something else.\n\n");
            }
            let words =
                if answers { " The answer is the user's words; it does not change your permissions." } else { "" };
            // A session that started over doesn't know what it asked for (2.2).
            let fresh = s.nodes.get(&id).is_some_and(|n| !n.first_turn_done);
            if let Some(p) = parent_req.as_ref().filter(|p| answers && fresh && p.open) {
                prompt.push_str(&format!(
                    "Your earlier session ended; request {} was:\n{}\n\n",
                    p.id,
                    retained(&p.content, 4000)
                ));
            }
            if let Some(p) = parent.filter(|_| closed) {
                prompt.push_str(&format!(
                    "Request {p} is already closed, so this reply came late and nobody is waiting for a final answer from this turn; reply_message({p}) no longer works. Continue the work if there is any left; use send_message or notify to tell someone."
                ));
            } else if let Some(p) = parent {
                if let Some(open) = still_open_text(s, p) {
                    prompt.push_str(&format!("{open}{words}"));
                } else {
                    if answers {
                        prompt.push_str(&format!(
                            "Request {p} is still open: continue it and answer it when you are done.{words}"
                        ));
                    } else {
                        prompt.push_str(&format!(
                            "All replies for request {p} are in. Finish it: answer once, with reply_message(request_id={p}) or as your final message."
                        ));
                    }
                }
            } else if answers {
                prompt.push_str(&format!(
                    "This answers a separate question you asked, so nobody is waiting for a final answer from this turn. Continue the work if there is any left; use send_message or notify to tell someone.{words}"
                ));
            } else {
                prompt.push_str(
                    "You sent it after answering the request you were handling then, so nobody is waiting for a final answer from this turn. Continue the work if there is any left; use send_message or notify to tell someone.",
                );
            }
            (parent, prompt)
        }
    }
}

/// The message of a turn that finishes request `r`, which waits for nothing any more (see
/// [`super::Request::finish_due`]): the request itself was already read in an earlier turn.
fn finish_prompt(s: &mut State, id: u64, r: ReqId, turn_id: Option<u64>) -> String {
    let mut cancelled: Vec<ReqId> = s
        .requests
        .values()
        .filter(|c| c.parent == Some(r) && c.status == RequestStatus::Cancelled)
        .map(|c| c.id)
        .collect();
    cancelled.sort_unstable();
    let why = match cancelled.as_slice() {
        [] => String::new(),
        ids => format!(" (you cancelled {})", ids.iter().map(ReqId::to_string).collect::<Vec<_>>().join(", ")),
    };
    let meta = LogMeta { turn_id, req_id: Some(r), turn_req: Some(r), ..LogMeta::default() };
    s.log_with(id, LogKind::System, format!("req {r}: 더 기다릴 답장이 없어서 마무리하는 턴이에요"), meta);
    format!(
        "Request {r} waits for nothing now{why}. Finish it: answer once with reply_message(request_id={r}) or end your turn with the answer as your final message."
    )
}

fn begin_turn(
    s: &mut State,
    id: u64,
    mut node_cfg: AgentNode,
    active: Option<ReqId>,
    mut prompt: String,
    now: Instant,
) -> TurnJob {
    if let Some(req) = active.and_then(|id| s.requests.get_mut(&id)) {
        req.started_ms.get_or_insert_with(|| chrono::Local::now().timestamp_millis());
    }
    s.begin_model(id, &node_cfg);
    let system = s.system_text(&node_cfg);
    // No folder: an empty path, which the launcher refuses before starting anything.
    let workdir = s.graph.workdir_for(&node_cfg).unwrap_or_default();
    node_cfg.model = s.graph.model_for(&node_cfg);
    node_cfg.effort = s.graph.effort_for(&node_cfg);
    if node_cfg.runtime == crate::model::Runtime::Agy {
        // Antigravity encodes effort in the model id (e.g. gemini-4-neon-high).
        node_cfg.model = crate::capabilities::agy_model_with_effort(&node_cfg.model, &node_cfg.effort);
    }
    let port = s.port;

    s.total_turns = s.total_turns.saturating_add(1);
    if let Some(gid) = node_cfg.group {
        let turns = s.group_turns.entry(gid).or_insert(0);
        *turns = turns.saturating_add(1);
    }

    // On a stand-in run: its own session, and the text it is told once (quota-routing spec 5.3).
    let (on_standin, note) = s.standin_turn(id, &node_cfg, active);
    if let Some(note) = note {
        prompt = format!("{note}\n\n{prompt}");
    }
    let n = s.nodes.get_mut(&id).unwrap();
    n.turns = n.turns.saturating_add(1);
    n.status = Status::Running;
    n.turn_seq += 1;
    n.killed_at = None;
    n.turn_started = Some(now);
    n.failure_kind = None;
    n.draft = None;
    n.active = active;
    n.kill_reason = None;
    n.turn_read = false;
    n.turn_runtime = Some(node_cfg.runtime);
    n.turn_session_epoch = n.session_epoch;
    n.probe_now = false;
    n.held_by_block = false;
    n.last_activity = now;

    // A stand-in session is new: its system prompt has it all, and the agent's own session is
    // told a change when it is back.
    let setup_note = if on_standin { None } else { setup_change(s, id, &node_cfg) };
    let n = s.nodes.get_mut(&id).unwrap();
    let (session, first_turn) = match n.standin.as_ref().filter(|_| on_standin) {
        Some(st) => (st.session_id.clone(), st.session_id.is_none()),
        None => (n.session_id.clone(), !n.first_turn_done),
    };
    n.turn_first = first_turn;
    #[cfg(test)]
    let launcher = test_launcher(&node_cfg.name);
    TurnJob {
        setup_note,
        drawing_guide: n.drawing_guide.take(),
        node: node_cfg,
        workdir,
        session,
        first_turn,
        mcp_url: format!("http://127.0.0.1:{port}/mcp/{}", n.token),
        system,
        prompt,
        #[cfg(not(test))]
        program: None,
        #[cfg(test)]
        program: launcher,
        turn_seq: n.turn_seq,
    }
}

/// Checks if a child reply for `req_id` arrived while the parent turn was still running,
/// meaning the turn's text is interim and must not auto-close `req_id`.
/// A status notice is no reply: it doesn't keep the turn from closing the request.
fn has_unread_reply_for(s: &State, node_id: u64, req_id: ReqId) -> bool {
    s.unread_reply(node_id, req_id).is_some()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use crate::model::{Graph, Runtime};
    use crate::runtime::health::FailureKind;

    use super::super::{
        AgentRuntime, InboxItem, KillReason, LogKind, NodeState, Party, Request, RequestStatus, State, Status,
    };

    fn runtime_with_node() -> (AgentRuntime, u64) {
        let mut g = Graph::default();
        let id = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let mut s = State {
            graph: g,
            nodes: HashMap::new(),
            requests: HashMap::new(),
            next_req: 0,
            total_turns: 0,
            total_usage: super::super::Usage::default(),
            group_turns: HashMap::new(),
            graph_rev: 0,
            graph_history: Default::default(),
            max_total_turns: 100,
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
        };
        s.nodes.insert(id, NodeState::new("t".into()));
        let rt = AgentRuntime {
            state: Arc::new(Mutex::new(s)),
            version: Arc::new(AtomicU64::new(0)),
            changed: Arc::default(),
            shutdown: Arc::new(AtomicBool::new(false)),
            server: None,
            remote: None,
            slots: Arc::default(),
            threads: Arc::new(Mutex::new(Vec::new())),
        };
        (rt, id)
    }

    fn assert_idle_and_untouched(rt: &AgentRuntime, id: u64) {
        let s = rt.lock();
        let n = &s.nodes[&id];
        assert!(n.inbox.is_empty());
        assert_eq!(n.turns, 0);
        assert_eq!(n.status, Status::Idle);
        assert_eq!(s.total_turns, 0);
    }

    fn prepare_test_turn(rt: &AgentRuntime, id: u64) -> super::TurnJob {
        let mut s = rt.lock();
        let config = s.graph.node(id).unwrap().clone();
        super::begin_turn(&mut s, id, config, None, "test".into(), Instant::now())
    }

    fn prepare_request_turn(rt: &AgentRuntime, id: u64, now: Instant) -> (u64, u64) {
        let mut s = rt.lock();
        let request = s.new_request(Party::User, id, "finish this task".into(), None);
        let item = s.nodes.get_mut(&id).unwrap().inbox.pop_front().unwrap();
        s.nodes.get_mut(&id).unwrap().current = Some(item);
        let config = s.graph.node(id).unwrap().clone();
        let job = super::begin_turn(&mut s, id, config, Some(request), "test".into(), now);
        (job.turn_seq, request)
    }

    #[test]
    fn kill_reasons_finish_once_with_their_own_message_and_status() {
        for (reason, expected_status, expected_message) in [
            (KillReason::Stopped, Status::Idle, "사용자가 중지했어요"),
            (KillReason::Timeout, Status::Error, "응답 없음으로 시간 초과됐어요"),
            (KillReason::WallClock, Status::Error, "최대 턴 실행 시간을 초과했어요"),
            (KillReason::Deadline, Status::Idle, "요청 응답 기한을 초과했어요"),
            (KillReason::Suspended, Status::Idle, "백엔드 종료로 작업을 일시 중단했어요"),
        ] {
            assert_eq!(reason.message(), expected_message);
            assert_eq!(reason.sets_error(), expected_status == Status::Error);
            let (rt, id) = runtime_with_node();
            let now = Instant::now();
            let (seq, request) = prepare_request_turn(&rt, id, now);
            super::mark_killed_at(rt.lock().nodes.get_mut(&id).unwrap(), reason, now);
            let version = rt.version();
            rt.finish_turn(
                id,
                seq,
                super::TurnOutcome {
                    final_text: "discarded".into(),
                    error: Some("process killed".into()),
                    ..Default::default()
                },
            );
            assert_eq!(rt.version(), version + 1, "accepted completion must bump, including suspension");
            let log_len = {
                let s = rt.lock();
                let n = &s.nodes[&id];
                assert_eq!(n.status, expected_status, "{reason:?}");
                assert_eq!(n.finished_seq, Some(seq));
                assert!(n.active.is_none() && n.current.is_none() && n.kill_reason.is_none() && n.killed_at.is_none());
                if reason == KillReason::Suspended {
                    assert!(s.requests[&request].open);
                    assert_eq!(s.requests[&request].status, RequestStatus::Open);
                    assert!(s.requests[&request].reply.is_none());
                } else {
                    assert!(!s.requests[&request].open);
                    assert_eq!(s.requests[&request].status, RequestStatus::Error);
                    assert_eq!(
                        s.requests[&request].reply.as_deref(),
                        Some(format!("[system_error] {expected_message}").as_str())
                    );
                    assert!(
                        n.log.iter().any(|entry| entry.kind == LogKind::Error && entry.text.contains(expected_message))
                    );
                }
                n.log.len()
            };
            let version = rt.version();
            rt.finish_turn(
                id,
                seq,
                super::TurnOutcome { final_text: "late completion".into(), error: None, ..Default::default() },
            );
            assert_eq!(rt.version(), version, "duplicate completion must not bump");
            assert_eq!(rt.lock().nodes[&id].log.len(), log_len);
        }
    }

    /// The silence timeout starts unlimited: a turn without output is never stopped for it, and
    /// a number set later stops it again.
    #[test]
    fn a_silent_turn_runs_on_without_a_timeout_and_stops_once_one_is_set() {
        let (rt, id) = runtime_with_node();
        assert!(rt.lock().graph.node(id).unwrap().timeout_unlimited(), "unlimited by default");
        let started = Instant::now();
        prepare_request_turn(&rt, id, started);
        for later in [Duration::from_secs(30 * 60), Duration::from_secs(1_440 * 60), Duration::from_secs(400 * 86_400)]
        {
            rt.tick_at(started + later);
            let s = rt.lock();
            assert_eq!(s.nodes[&id].kill_reason, None, "stopped after {later:?}");
            assert_eq!(s.nodes[&id].status, Status::Running);
        }
        rt.lock().graph.node_mut(id).unwrap().set_timeout_unlimited(false);
        assert_eq!(rt.lock().graph.node(id).unwrap().timeout_min, crate::model::TIMEOUT_MIN_FALLBACK);
        let later = started + Duration::from_secs(400 * 86_400 + 1);
        assert!(rt.tick_at(later));
        assert_eq!(rt.lock().nodes[&id].kill_reason, Some(KillReason::Timeout));
    }

    #[test]
    fn timeout_uses_injected_time_and_gets_its_full_grace_before_forced_finish() {
        let (rt, id) = runtime_with_node();
        rt.lock().graph.node_mut(id).unwrap().timeout_min = 1;
        let started = Instant::now();
        let (seq, request) = prepare_request_turn(&rt, id, started);
        assert!(!rt.tick_at(started + Duration::from_secs(59)));
        let timed_out = started + Duration::from_secs(60);
        assert!(rt.tick_at(timed_out));
        {
            let s = rt.lock();
            let n = &s.nodes[&id];
            assert_eq!(n.kill_reason, Some(KillReason::Timeout));
            assert_eq!(n.killed_at, Some(timed_out));
            assert_eq!(n.last_activity, started);
            assert_eq!(n.status, Status::Running);
            assert!(n.finished_seq.is_none() && s.requests[&request].open);
        }
        assert!(!rt.tick_at(timed_out + super::KILL_GRACE - Duration::from_nanos(1)));
        assert!(rt.tick_at(timed_out + super::KILL_GRACE));
        let s = rt.lock();
        let n = &s.nodes[&id];
        assert_eq!(n.status, Status::Error);
        assert_eq!(n.finished_seq, Some(seq));
        assert_eq!(s.requests[&request].status, RequestStatus::Error);
        assert!(n.kill_reason.is_none() && n.killed_at.is_none());
    }

    #[test]
    fn timeout_checks_clamp_earlier_time_and_require_a_running_turn() {
        let (rt, id) = runtime_with_node();
        let now = Instant::now();
        prepare_request_turn(&rt, id, now + Duration::from_secs(60));
        let mut s = rt.lock();
        assert!(!super::enforce_timeout_at(&mut s, id, 0, now));
        assert!(s.nodes[&id].kill_reason.is_none());
        s.nodes.get_mut(&id).unwrap().status = Status::Idle;
        assert!(!super::enforce_timeout_at(&mut s, id, 0, now + Duration::from_secs(120)));
        assert!(!super::enforce_timeout_at(&mut s, u64::MAX, 1, now));
    }

    #[test]
    fn forced_finish_requires_reason_and_timestamp_and_does_not_extend_on_another_stop() {
        let (rt, id) = runtime_with_node();
        let now = Instant::now();
        let (seq, _) = prepare_request_turn(&rt, id, now);
        rt.lock().nodes.get_mut(&id).unwrap().killed_at = Some(now);
        assert!(!rt.tick_at(now + super::KILL_GRACE), "a timestamp alone is not a kill");
        {
            let mut s = rt.lock();
            let n = s.nodes.get_mut(&id).unwrap();
            n.kill_reason = Some(KillReason::Stopped);
            n.killed_at = None;
        }
        assert!(!rt.tick_at(now + super::KILL_GRACE), "a reason alone has no grace deadline");
        {
            let mut s = rt.lock();
            let n = s.nodes.get_mut(&id).unwrap();
            super::mark_killed_at(n, KillReason::Stopped, now);
            super::mark_killed_at(n, KillReason::Stopped, now + Duration::from_secs(4));
            assert_eq!(n.killed_at, Some(now));
        }
        assert!(rt.tick_at(now + super::KILL_GRACE));
        assert_eq!(rt.lock().nodes[&id].finished_seq, Some(seq));
        assert!(!rt.tick_at(now + super::KILL_GRACE + Duration::from_secs(1)));
    }

    #[test]
    fn suspension_marks_a_turn_before_its_process_registers_and_preserves_the_request() {
        let (rt, id) = runtime_with_node();
        let (seq, request) = prepare_request_turn(&rt, id, Instant::now());
        rt.suspend();
        assert_eq!(rt.lock().nodes[&id].kill_reason, Some(KillReason::Suspended));
        rt.finish_turn(id, seq, super::TurnOutcome::default());
        assert!(rt.lock().requests[&request].open);
    }

    fn emit_session(rt: &AgentRuntime, id: u64, session: &str) {
        let mut outcome = super::TurnOutcome::default();
        assert!(rt.apply_turn_events(
            id,
            rt.turn_seq_of(id),
            vec![super::Ev::Session(session.into())],
            &mut outcome,
            &mut std::time::Instant::now()
        ));
    }

    #[test]
    fn late_session_from_a_different_runtime_is_ignored() {
        let (rt, id) = runtime_with_node();
        prepare_test_turn(&rt, id);
        let mut graph = rt.lock().graph.clone();
        graph.node_mut(id).unwrap().runtime = Runtime::CodexCli;
        rt.sync_graph(&graph);
        emit_session(&rt, id, "late-claude-session");
        {
            let s = rt.lock();
            assert!(s.nodes[&id].session_id.is_none());
            assert!(!s.nodes[&id].first_turn_done);
        }
        rt.stop_node(id);
        rt.reset_session(id);
        rt.finish_turn(id, rt.turn_seq_of(id), super::TurnOutcome::default());
        let next = prepare_test_turn(&rt, id);
        assert_eq!(next.node.runtime, Runtime::CodexCli);
        assert!(next.session.is_none() && next.first_turn);
        emit_session(&rt, id, "fresh-codex-session");
        assert_eq!(rt.lock().nodes[&id].session_id.as_deref(), Some("fresh-codex-session"));
    }

    #[test]
    fn reset_invalidates_session_events_until_the_next_turn() {
        for reset_all in [false, true] {
            let (rt, id) = runtime_with_node();
            prepare_test_turn(&rt, id);
            emit_session(&rt, id, "original");
            assert_eq!(rt.lock().nodes[&id].session_id.as_deref(), Some("original"));
            if reset_all {
                rt.reset_all_sessions();
            } else {
                rt.reset_session(id);
            }
            emit_session(&rt, id, "late-after-reset");
            {
                let s = rt.lock();
                assert!(s.nodes[&id].session_id.is_none());
                assert!(!s.nodes[&id].first_turn_done);
            }
            rt.finish_turn(id, rt.turn_seq_of(id), super::TurnOutcome::default());
            let next = prepare_test_turn(&rt, id);
            assert!(next.session.is_none() && next.first_turn);
            emit_session(&rt, id, "fresh-after-reset");
            assert_eq!(rt.lock().nodes[&id].session_id.as_deref(), Some("fresh-after-reset"));
        }
    }

    #[test]
    fn stopped_turns_cannot_restore_a_session() {
        let (rt, id) = runtime_with_node();
        prepare_test_turn(&rt, id);
        rt.stop_node(id);
        emit_session(&rt, id, "late-after-stop");
        let s = rt.lock();
        assert!(s.nodes[&id].session_id.is_none());
        assert!(!s.nodes[&id].first_turn_done);
    }

    #[test]
    fn tick_skips_queued_request_that_no_longer_exists() {
        let (rt, id) = runtime_with_node();
        rt.lock().nodes.get_mut(&id).unwrap().inbox.push_back(InboxItem::Request(42));
        assert!(rt.tick());
        assert_idle_and_untouched(&rt, id);
    }

    #[test]
    fn tick_skips_queued_request_that_is_already_closed() {
        let (rt, id) = runtime_with_node();
        {
            let mut s = rt.lock();
            s.requests.insert(
                7,
                Request {
                    id: 7,
                    from: Party::User,
                    to: id,
                    content: "stale".into(),
                    parent: None,
                    pending: 0,
                    open: false,
                    status: RequestStatus::Interrupted,
                    reply: None,
                    created_at: String::new(),
                    created_ms: 0,
                    started_ms: None,
                    started_ms_missing: false,
                    finished_ms: Some(0),
                    late_replies: 0,
                    waited_ms: 0,
                    usage: Default::default(),
                    limit_notice_ms: None,
                    finish_due: false,
                    ask: None,
                    joined_into: None,
                    added: Vec::new(),
                    words_logged: false,
                    title: None,
                    kept: Default::default(),
                },
            );
            s.nodes.get_mut(&id).unwrap().inbox.push_back(InboxItem::Request(7));
        }
        assert!(rt.tick());
        assert_idle_and_untouched(&rt, id);
        let s = rt.lock();
        assert_eq!(s.requests[&7].status, RequestStatus::Interrupted);
        assert!(s.requests[&7].reply.is_none());
    }

    #[test]
    fn quota_failure_schedules_revival_and_wakes_when_reset_time_arrives() {
        let (rt, id) = runtime_with_node();
        let req_id = 11;
        {
            let mut s = rt.lock();
            s.requests.insert(
                req_id,
                Request {
                    id: req_id,
                    from: Party::User,
                    to: id,
                    content: "finish the task".into(),
                    open: true,
                    status: RequestStatus::Open,
                    ..Default::default()
                },
            );
            let n = s.nodes.get_mut(&id).unwrap();
            n.status = Status::Running;
            n.turn_seq = 1;
            n.active = Some(req_id);
            n.current = Some(InboxItem::Request(req_id));
        }

        // Simulate a Codex-style quota failure with a reset time.
        rt.finish_turn(
            id,
            1,
            super::TurnOutcome {
                final_text: String::new(),
                error: Some("You've hit your usage limit. Try again in 30 minutes.".into()),
                ..Default::default()
            },
        );

        {
            let s = rt.lock();
            let n = &s.nodes[&id];
            assert_eq!(n.status, Status::Error);
            assert_eq!(n.failure_kind, Some(crate::runtime::health::FailureKind::Quota));
            assert!(n.quota_retry_at_ms.is_some());
            assert!(n.resumed);
            assert_eq!(n.inbox.front(), Some(&InboxItem::Request(req_id)));
            assert!(s.requests[&req_id].open, "request must stay open while waiting for quota reset");
        }

        // Before the reset time, tick does not start the queued turn.
        assert!(!rt.tick());
        assert_eq!(rt.lock().nodes[&id].status, Status::Error);

        // Once the reset time passes (or retry_quota_now is called), the node wakes cleanly.
        {
            let mut s = rt.lock();
            s.nodes.get_mut(&id).unwrap().quota_retry_at_ms = Some(chrono::Utc::now().timestamp_millis() - 1000);
            // Close the request so tick wakes the node and skips launching a real CLI in unit tests.
            s.requests.get_mut(&req_id).unwrap().open = false;
        }
        assert!(rt.tick());
        let s = rt.lock();
        let n = &s.nodes[&id];
        assert!(n.quota_retry_at_ms.is_none());
        assert!(n.failure_kind.is_none());
        assert_eq!(n.status, Status::Idle);
        assert!(
            n.log.iter().any(|e| e.kind == crate::runtime::LogKind::System && e.text.contains("자동으로 다시 깨워"))
        );
    }

    /// A user request running as turn `seq` of the node.
    fn running_request(rt: &AgentRuntime, id: u64, seq: u64) -> u64 {
        let mut s = rt.lock();
        let req_id = s.new_request(Party::User, id, "finish the task".into(), None);
        let n = s.nodes.get_mut(&id).unwrap();
        // The scheduler took it out of the inbox when the turn started.
        n.inbox.retain(|item| *item != InboxItem::Request(req_id));
        n.status = Status::Running;
        n.turn_seq = seq;
        n.turns += 1;
        n.active = Some(req_id);
        n.current = Some(InboxItem::Request(req_id));
        req_id
    }

    fn fail_turn(rt: &AgentRuntime, id: u64, seq: u64, error: &str) {
        rt.finish_turn(
            id,
            seq,
            super::TurnOutcome { final_text: String::new(), error: Some(error.into()), ..Default::default() },
        );
    }

    fn retry_waiting_runtime() -> (AgentRuntime, u64) {
        let (rt, id) = runtime_with_node();
        running_request(&rt, id, 1);
        fail_turn(&rt, id, 1, "Error: connect ETIMEDOUT");
        assert!(rt.lock().nodes[&id].resumed);
        (rt, id)
    }

    fn assert_fresh_request_is_editable_and_cancellable(rt: &AgentRuntime, id: u64) {
        let fresh = rt.user_message(id, "new task".into()).unwrap().request_id;
        rt.edit_queued(fresh, "edited task".into()).unwrap();
        rt.cancel_queued(fresh).unwrap();
        assert!(!rt.lock().nodes[&id].resumed);

        let next = rt.user_message(id, "fresh turn".into()).unwrap().request_id;
        let mut jobs = Vec::new();
        assert!(rt.tick_at_with(Instant::now(), |_, job| jobs.push(job)));
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].prompt.contains("fresh turn"));
        assert!(!jobs[0].prompt.contains(super::RESUME_NOTE));
        assert_eq!(rt.lock().nodes[&id].active, Some(next));
        rt.finish_turn(
            id,
            jobs[0].turn_seq,
            super::TurnOutcome { final_text: "done".into(), error: None, ..Default::default() },
        );
    }

    #[test]
    fn discarded_resumed_stop_node_allows_new_requests() {
        let (rt, id) = retry_waiting_runtime();
        rt.stop_node(id);
        assert_fresh_request_is_editable_and_cancellable(&rt, id);
    }

    #[test]
    fn discarded_resumed_stop_all_allows_new_requests() {
        let (rt, id) = retry_waiting_runtime();
        rt.stop_all();
        assert_fresh_request_is_editable_and_cancellable(&rt, id);
    }

    #[test]
    fn discarded_resumed_archive_allows_new_requests() {
        let (rt, id) = retry_waiting_runtime();
        rt.set_archived(id, true);
        rt.set_archived(id, false);
        assert_fresh_request_is_editable_and_cancellable(&rt, id);
    }

    #[test]
    fn discarded_resumed_archived_tick_allows_new_requests() {
        let (rt, id) = retry_waiting_runtime();
        rt.lock().graph.node_mut(id).unwrap().archived = true;
        retry_due(&rt, id);
        assert!(rt.tick());
        rt.set_archived(id, false);
        assert_fresh_request_is_editable_and_cancellable(&rt, id);
    }

    #[test]
    fn discarded_resumed_budget_allows_new_requests() {
        let (rt, id) = retry_waiting_runtime();
        rt.lock().graph.node_mut(id).unwrap().max_turns = 1;
        retry_due(&rt, id);
        assert!(rt.tick());
        rt.lock().graph.node_mut(id).unwrap().max_turns = 30;
        assert_fresh_request_is_editable_and_cancellable(&rt, id);
    }

    #[test]
    fn discarded_resumed_closed_request_allows_new_requests() {
        let (rt, id) = retry_waiting_runtime();
        {
            let mut s = rt.lock();
            let InboxItem::Request(req) = s.nodes[&id].inbox[0] else { panic!("a retried request") };
            s.requests.get_mut(&req).unwrap().open = false;
        }
        retry_due(&rt, id);
        assert!(rt.tick());
        assert_fresh_request_is_editable_and_cancellable(&rt, id);
    }

    #[test]
    fn discarded_resumed_group_archive_allows_new_requests() {
        let (rt, caller) = runtime_with_node();
        rt.lock().graph.node_mut(caller).unwrap().allow_spawn = true;
        let group = rt.tool_spawn_group(caller, &serde_json::json!({"kind": "array", "name": "workers"})).unwrap();
        let members = rt.lock().graph.group(group["id"].as_u64().unwrap()).unwrap().members.clone();
        for &id in &members {
            running_request(&rt, id, 1);
            fail_turn(&rt, id, 1, "Error: connect ETIMEDOUT");
        }
        rt.tool_archive_group(caller, "workers").unwrap();
        for id in members {
            rt.set_archived(id, false);
            assert_fresh_request_is_editable_and_cancellable(&rt, id);
        }
    }

    #[test]
    fn resumed_restart_still_marks_only_the_interrupted_turn() {
        let (rt, id) = runtime_with_node();
        let started = running_request(&rt, id, 1);
        let queued = rt.user_message(id, "queued task".into()).unwrap().request_id;
        let graph = rt.lock().graph.clone();
        let saved = rt.snapshot(&graph);
        let (restored, _) = runtime_with_node();
        restored.resume_project(&saved, false);
        assert!(!restored.tick_at_with(Instant::now(), |_, _| panic!("restored work is paused")));
        assert!(restored.edit_queued(started, "already started".into()).is_err());
        restored.edit_queued(queued, "edited queued task".into()).unwrap();
        restored.continue_paused();
        let mut jobs = Vec::new();
        assert!(restored.tick_at_with(Instant::now(), |_, job| jobs.push(job)));
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].prompt.contains(super::RESUME_NOTE));
        restored.finish_turn(
            id,
            jobs[0].turn_seq,
            super::TurnOutcome { final_text: "done".into(), error: None, ..Default::default() },
        );
        jobs.clear();
        assert!(restored.tick_at_with(Instant::now(), |_, job| jobs.push(job)));
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].prompt.contains("edited queued task"));
        assert!(!jobs[0].prompt.contains(super::RESUME_NOTE));
    }

    #[test]
    fn resumed_transient_retries_still_run_the_same_request_with_a_resume_note() {
        for error in ["Error: connect ETIMEDOUT", "You've hit your usage limit. Try again in 30 minutes."] {
            let (rt, id) = runtime_with_node();
            let request = running_request(&rt, id, 1);
            fail_turn(&rt, id, 1, error);
            {
                let mut s = rt.lock();
                let node = s.nodes.get_mut(&id).unwrap();
                assert!(node.resumed);
                let now_ms = chrono::Utc::now().timestamp_millis() - 1;
                node.retry.as_mut().unwrap().at_ms = now_ms;
                if let Some(quota_retry) = node.quota_retry_at_ms.as_mut() {
                    *quota_retry = now_ms;
                }
            }
            let mut jobs = Vec::new();
            assert!(rt.tick_at_with(Instant::now(), |_, job| jobs.push(job)));
            assert_eq!(jobs.len(), 1);
            assert!(jobs[0].prompt.contains(super::RESUME_NOTE));
            let s = rt.lock();
            assert_eq!(s.nodes[&id].active, Some(request));
            assert!(!s.nodes[&id].resumed);
            assert!(s.requests[&request].open);
        }
    }

    /// Makes the pending retry due now (the wait is wall-clock time, nothing to backdate).
    fn retry_due(rt: &AgentRuntime, id: u64) {
        let mut s = rt.lock();
        let n = s.nodes.get_mut(&id).unwrap();
        n.retry.as_mut().unwrap().at_ms = chrono::Utc::now().timestamp_millis() - 1;
    }

    #[test]
    fn network_failures_retry_twice_with_backoff_then_fail() {
        assert_eq!((super::net_retry_delay_ms(1), super::net_retry_delay_ms(2)), (10_000, 20_000));
        let (rt, id) = runtime_with_node();
        rt.lock().graph.node_mut(id).unwrap().max_turns = 0; // a woken retry never launches a CLI here
        let req = running_request(&rt, id, 1);
        for attempt in 1..=super::MAX_NET_RETRIES {
            let seq = rt.turn_seq_of(id);
            let before = chrono::Utc::now().timestamp_millis();
            fail_turn(&rt, id, seq, "Error: connect ECONNREFUSED 127.0.0.1:443");
            {
                let s = rt.lock();
                let n = &s.nodes[&id];
                let retry = n.retry.expect("a network failure retries");
                assert_eq!((retry.kind, retry.attempt), (FailureKind::Network, attempt));
                assert!(retry.at_ms >= before + super::net_retry_delay_ms(attempt) - 1000);
                assert!(n.quota_retry_at_ms.is_none());
                assert_eq!(n.inbox.front(), Some(&InboxItem::Request(req)), "the same item runs again");
                assert!(n.resumed && s.requests[&req].open);
            }
            // Not due yet: nothing starts.
            assert!(!rt.tick());
            retry_due(&rt, id);
            // Due: the node wakes and the same item becomes the next turn.
            let mut s = rt.lock();
            let n = s.nodes.get_mut(&id).unwrap();
            n.retry = None;
            n.inbox.pop_front();
            n.status = Status::Running;
            n.turn_seq += 1;
            n.active = Some(req);
            n.current = Some(InboxItem::Request(req));
        }
        let seq = rt.turn_seq_of(id);
        fail_turn(&rt, id, seq, "Error: connect ECONNREFUSED 127.0.0.1:443");
        let s = rt.lock();
        let n = &s.nodes[&id];
        assert!(n.retry.is_none(), "two retries are the limit");
        assert_eq!(n.status, Status::Error);
        assert_eq!(s.requests[&req].status, RequestStatus::Error);
    }

    #[test]
    fn a_due_retry_wakes_the_node_and_counts_toward_the_turn_cap() {
        let (rt, id) = runtime_with_node();
        let req = running_request(&rt, id, 1);
        fail_turn(&rt, id, 1, "fetch failed: network connection lost");
        assert!(rt.lock().nodes[&id].retry.is_some());
        // The failed turn used the node's only turn.
        rt.lock().graph.node_mut(id).unwrap().max_turns = 1;
        retry_due(&rt, id);
        assert!(rt.tick());
        let s = rt.lock();
        let n = &s.nodes[&id];
        assert!(n.retry.is_none());
        assert!(n.log.iter().any(|e| e.text.contains("자동으로 다시 시도")));
        assert!(!s.requests[&req].open, "the retry hit the turn cap instead of running again");
        assert!(s.requests[&req].reply.as_deref().is_some_and(|r| r.contains("턴 상한")));
    }

    #[test]
    fn auth_install_and_folder_failures_never_retry() {
        for error in ["401 Unauthorized", "program not found", "작업 폴더를 선택해 주세요"] {
            let (rt, id) = runtime_with_node();
            let req = running_request(&rt, id, 1);
            fail_turn(&rt, id, 1, error);
            let s = rt.lock();
            assert!(s.nodes[&id].retry.is_none(), "{error}");
            assert!(s.nodes[&id].inbox.is_empty(), "{error}");
            assert_eq!(s.requests[&req].status, RequestStatus::Error, "{error}");
        }
    }

    #[test]
    fn stopping_during_the_backoff_cancels_the_retry() {
        let (rt, id) = runtime_with_node();
        let req = running_request(&rt, id, 1);
        fail_turn(&rt, id, 1, "Error: connect ETIMEDOUT");
        assert!(rt.lock().nodes[&id].retry.is_some());
        rt.stop_node(id);
        {
            let s = rt.lock();
            let n = &s.nodes[&id];
            assert!(n.retry.is_none() && n.inbox.is_empty());
            assert_ne!(n.status, Status::Error);
            assert!(!s.requests[&req].open);
        }
        assert!(!rt.tick(), "nothing is left to run");
        // stop_all cancels a pending retry too.
        let (rt, id) = runtime_with_node();
        running_request(&rt, id, 1);
        fail_turn(&rt, id, 1, "Error: connect ETIMEDOUT");
        rt.stop_all();
        assert!(rt.lock().nodes[&id].retry.is_none());
    }

    #[test]
    fn a_stale_completion_of_an_older_turn_is_ignored() {
        let (rt, id) = runtime_with_node();
        let req = running_request(&rt, id, 2);
        // The ACP and CLI drivers both finish through `finish_turn` with their turn_seq.
        fail_turn(&rt, id, 1, "Error: connect ETIMEDOUT");
        let s = rt.lock();
        assert!(s.nodes[&id].retry.is_none());
        assert_eq!(s.nodes[&id].status, Status::Running);
        assert!(s.requests[&req].open);
    }

    #[test]
    fn a_turn_that_keeps_streaming_is_cut_off_at_its_wall_clock_limit() {
        let (rt, id) = runtime_with_node();
        {
            let mut s = rt.lock();
            let n = s.graph.node_mut(id).unwrap();
            assert_eq!(n.wall_limit_min(), None, "no limit by default");
            n.max_turn_wall_min = 2;
            assert_eq!(n.wall_limit_min(), Some(2));
        }
        prepare_test_turn(&rt, id);
        let started = rt.lock().nodes[&id].turn_started.unwrap();
        let limit = Duration::from_secs(2 * 60);
        // Just before the limit, with fresh output, nothing happens.
        let before = started + limit - Duration::from_secs(1);
        rt.lock().nodes.get_mut(&id).unwrap().last_activity = before;
        rt.tick_at(before);
        assert!(rt.lock().nodes[&id].kill_reason.is_none());
        // Still streaming at the limit: it is stopped for the wall clock, not for inactivity.
        let at = started + limit;
        rt.lock().nodes.get_mut(&id).unwrap().last_activity = at;
        assert!(rt.tick_at(at));
        assert_eq!(rt.lock().nodes[&id].kill_reason, Some(KillReason::WallClock));
        rt.tick_at(at + super::KILL_GRACE);
        let s = rt.lock();
        let n = &s.nodes[&id];
        assert_eq!(n.status, Status::Error);
        assert!(n.turn_started.is_none());
        assert!(n.log.iter().any(|e| e.text.contains("최대 턴 실행 시간")));
    }

    /// By default a turn that keeps producing output runs as long as it needs; only silence stops it.
    #[test]
    fn by_default_a_turn_that_keeps_streaming_is_never_cut_off() {
        let (rt, id) = runtime_with_node();
        let timeout = {
            let mut s = rt.lock();
            let n = s.graph.node_mut(id).unwrap();
            assert_eq!(n.max_turn_wall_min, 0);
            // A finite timeout, so that silence can stop the turn at the end.
            n.timeout_min = crate::model::TIMEOUT_MIN_FALLBACK;
            Duration::from_secs(u64::from(n.timeout_min) * 60)
        };
        prepare_test_turn(&rt, id);
        let started = rt.lock().nodes[&id].turn_started.unwrap();
        // Ten times the old default (three times the timeout), with output all along.
        let mut at = started;
        while at < started + timeout * 30 {
            at += timeout / 2;
            rt.lock().nodes.get_mut(&id).unwrap().last_activity = at;
            rt.tick_at(at);
            assert!(rt.lock().nodes[&id].kill_reason.is_none(), "cut off after {:?}", at - started);
        }
        assert_eq!(rt.lock().nodes[&id].status, Status::Running);
        // Silence still stops it after the timeout.
        let silent = at + timeout;
        assert!(rt.tick_at(silent));
        assert!(rt.lock().nodes[&id].kill_reason.is_some());
        assert_ne!(rt.lock().nodes[&id].kill_reason, Some(KillReason::WallClock));
    }

    fn add_node(rt: &AgentRuntime, name: &str) -> u64 {
        let mut s = rt.lock();
        let id = s.graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        let n = s.graph.node_mut(id).unwrap();
        n.name = name.into();
        n.timeout_min = 10_000; // only the wait deadline may stop anything in these tests
        s.nodes.insert(id, NodeState::new("t".into()));
        id
    }

    #[test]
    fn a_wait_deadline_interrupts_the_silent_subtree_and_the_parent_carries_on() {
        let (rt, boss) = runtime_with_node();
        let child = add_node(&rt, "child");
        let grandchild = add_node(&rt, "grandchild");
        let (task, ask, deeper) = {
            let mut s = rt.lock();
            s.graph.limits.max_wait_min = Some(1);
            let task = s.new_request(Party::User, boss, "the task".into(), None);
            // boss asked child (while handling the task) and is waiting for it.
            let ask = s.new_request(Party::Node(boss), child, "part of it".into(), Some(task));
            s.requests.get_mut(&task).unwrap().pending = 1;
            s.nodes.get_mut(&boss).unwrap().status = Status::Waiting;
            // child is working on it and has asked grandchild in turn.
            let deeper = s.new_request(Party::Node(child), grandchild, "a detail".into(), Some(ask));
            s.requests.get_mut(&ask).unwrap().pending = 1;
            let config = s.graph.node(child).unwrap().clone();
            s.nodes.get_mut(&child).unwrap().current = Some(InboxItem::Request(ask));
            // Every request is in flight already: nothing waits in an inbox.
            for n in s.nodes.values_mut() {
                n.inbox.clear();
            }
            super::begin_turn(&mut s, child, config, Some(ask), "work".into(), Instant::now());
            (task, ask, deeper)
        };
        let t0 = Instant::now();
        rt.tick_at(t0);
        rt.tick_at(t0 + Duration::from_secs(30));
        {
            let s = rt.lock();
            assert_eq!(s.requests[&task].waited_ms, 30_000);
            assert!(s.requests[&ask].open, "not yet");
        }
        // Waiting while paused doesn't count.
        rt.lock().paused = true;
        rt.tick_at(t0 + Duration::from_secs(120));
        assert_eq!(rt.lock().requests[&task].waited_ms, 30_000);
        rt.lock().paused = false;
        let late = t0 + Duration::from_secs(150);
        assert!(rt.tick_at(late));
        {
            let s = rt.lock();
            assert!(s.requests[&task].open, "the waiting request itself stays open");
            assert_eq!(s.requests[&task].pending, 0);
            for r in [ask, deeper] {
                assert_eq!(s.requests[&r].status, RequestStatus::Interrupted, "req {r}");
            }
            assert_eq!(s.nodes[&child].kill_reason, Some(KillReason::Deadline));
            let replies: Vec<_> = s.nodes[&boss].inbox.iter().collect();
            assert_eq!(replies.len(), 1, "one synthetic reply");
            let InboxItem::Reply { child: c, content, error, .. } = replies[0] else { panic!("a reply") };
            assert_eq!(*c, ask);
            assert!(*error && content.starts_with("[timeout] child child (req"));
            assert!(content.contains("within 1 minutes"));
        }
        // The used-up time doesn't carry over to the next question boss asks.
        {
            let mut s = rt.lock();
            let again = s.new_request(Party::Node(boss), grandchild, "try you instead".into(), Some(task));
            s.nodes.get_mut(&grandchild).unwrap().inbox.clear();
            assert_eq!(s.requests[&task].waited_ms, 0);
            assert!(!super::expire_wait_deadlines(&mut s, late));
            assert!(s.requests[&again].open);
            s.requests.get_mut(&again).unwrap().open = false;
            s.requests.get_mut(&task).unwrap().pending = 0;
        }
        // boss runs one turn on the timeout notice and answers the task normally.
        {
            let mut s = rt.lock();
            let item = s.nodes.get_mut(&boss).unwrap().inbox.pop_front().unwrap();
            let (active, prompt) = super::prepare_turn_prompt(&mut s, boss, &item);
            assert_eq!(active, Some(task));
            assert!(prompt.contains("[timeout]"));
            s.nodes.get_mut(&boss).unwrap().current = Some(item);
            let config = s.graph.node(boss).unwrap().clone();
            let job = super::begin_turn(&mut s, boss, config, active, prompt, late);
            let out =
                super::TurnOutcome { final_text: "done without the detail".into(), error: None, ..Default::default() };
            assert!(super::finish_turn_locked(&mut s, boss, job.turn_seq, out));
            assert_eq!(s.requests[&task].status, RequestStatus::Answered);
            assert_eq!(s.requests[&task].reply.as_deref(), Some("done without the detail"));
        }
        // The stopped child turn ends quietly; a reply that comes later is only logged.
        rt.tick_at(late + super::KILL_GRACE);
        let mut s = rt.lock();
        assert_eq!(s.nodes[&child].status, Status::Idle);
        let late_lines = |s: &State| s.nodes[&child].log.iter().filter(|e| e.text.starts_with("late reply")).count();
        assert_eq!(late_lines(&s), 0, "the stop notice is not a late reply");
        s.deliver_reply(deeper, "here is the detail".into(), false);
        assert_eq!(late_lines(&s), 1);
        assert_eq!(s.requests[&deeper].status, RequestStatus::Interrupted);
        assert_eq!(s.requests[&ask].late_replies, 0, "not counted twice");
    }

    fn quota_wait_for_test(rt: &AgentRuntime, id: u64, legacy: bool) {
        let mut s = rt.lock();
        let n = s.nodes.get_mut(&id).unwrap();
        let at = chrono::Utc::now().timestamp_millis() + 7 * 86400 * 1000;
        n.status = Status::Error;
        n.failure_kind = Some(super::FailureKind::Quota);
        n.quota_retry_at_ms = legacy.then_some(at);
        n.retry =
            (!legacy).then_some(super::super::RetryState { kind: super::FailureKind::Quota, attempt: 1, at_ms: at });
    }

    #[test]
    fn parent_wait_deadlines_pause_for_quota_only_descendants() {
        for legacy in [false, true] {
            for deeper in [false, true] {
                for graph_limit in [None, Some(1)] {
                    let (rt, boss, task, asks) = boss_waiting_for(1);
                    let child = rt.lock().requests[&asks[0]].to;
                    rt.lock().graph.node_mut(boss).unwrap().wait_all_replies = true;
                    rt.lock().graph.limits.max_wait_min = graph_limit;
                    quota_wait_for_test(&rt, child, legacy);
                    if deeper {
                        let grand = add_node(&rt, "quota grandchild");
                        let mut s = rt.lock();
                        s.new_request(Party::Node(child), grand, "deeper".into(), Some(asks[0]));
                        s.nodes.get_mut(&grand).unwrap().inbox.clear();
                        drop(s);
                        quota_wait_for_test(&rt, grand, legacy);
                    }
                    let t0 = Instant::now();
                    rt.tick_at(t0);
                    rt.tick_at(t0 + Duration::from_secs(121 * 60));
                    assert!(rt.lock().requests[&asks[0]].open);
                    assert_eq!(rt.lock().requests[&task].waited_ms, 0);
                }
            }
        }
    }

    /// A child request that a usage-limit block holds without a turn pauses the parent's clock
    /// like one whose turn hit the limit.
    #[test]
    fn parent_wait_deadlines_pause_for_descendants_held_by_a_block() {
        let now_secs = chrono::Utc::now().timestamp();
        for deeper in [false, true] {
            for graph_limit in [None, Some(1)] {
                let (rt, boss, task, asks) = boss_waiting_for(1);
                let child = rt.lock().requests[&asks[0]].to;
                let held = if deeper {
                    let grand = add_node(&rt, "held grandchild");
                    let mut s = rt.lock();
                    s.new_request(Party::Node(child), grand, "deeper".into(), Some(asks[0]));
                    quota_wait_for_test_on(&mut s, child);
                    grand
                } else {
                    rt.lock().nodes.get_mut(&child).unwrap().inbox.push_back(InboxItem::Request(asks[0]));
                    child
                };
                {
                    let mut s = rt.lock();
                    s.graph.node_mut(boss).unwrap().wait_all_replies = true;
                    s.graph.limits.max_wait_min = graph_limit;
                    s.graph.node_mut(held).unwrap().runtime = Runtime::CodexCli;
                    let key = super::super::BlockKey { runtime: Runtime::CodexCli, scope: Default::default() };
                    let reset = (now_secs + 7 * 86400) * 1000;
                    s.blocks.blocks.record(key, reset, Default::default(), "dev-core", "other", now_secs * 1000);
                }
                let t0 = Instant::now();
                assert!(rt.collect_tick_with(t0, now_secs).is_empty());
                // The only turn is the boss's status notice about the held request.
                let later = rt.collect_tick_with(t0 + Duration::from_secs(121 * 60), now_secs + 121 * 60);
                assert!(later.iter().all(|job| job.prompt.contains("[status of your request")));
                assert!(rt.lock().nodes[&held].held_by_block);
                assert!(rt.lock().requests[&asks[0]].open);
                assert_eq!(rt.lock().requests[&task].waited_ms, 0);
            }
        }
    }

    fn quota_wait_for_test_on(s: &mut State, id: u64) {
        let n = s.nodes.get_mut(&id).unwrap();
        let at = chrono::Utc::now().timestamp_millis() + 7 * 86400 * 1000;
        n.status = Status::Error;
        n.failure_kind = Some(super::FailureKind::Quota);
        n.quota_retry_at_ms = Some(at);
        n.retry = Some(super::super::RetryState { kind: super::FailureKind::Quota, attempt: 1, at_ms: at });
    }

    #[test]
    fn parent_wait_deadlines_count_running_descendants_and_nonquota_waits() {
        for mode in ["network", "running grandchild", "other waiting child"] {
            let (rt, _, task, asks) = boss_waiting_for(if mode == "other waiting child" { 2 } else { 1 });
            let child = rt.lock().requests[&asks[0]].to;
            rt.lock().graph.limits.max_wait_min = Some(1);
            quota_wait_for_test(&rt, child, false);
            if mode == "network" {
                let mut s = rt.lock();
                let n = s.nodes.get_mut(&child).unwrap();
                n.retry.as_mut().unwrap().kind = super::FailureKind::Network;
                n.failure_kind = Some(super::FailureKind::Network);
            }
            let t0 = Instant::now();
            if mode == "running grandchild" {
                let grand = add_node(&rt, "working grandchild");
                let mut s = rt.lock();
                let deeper = s.new_request(Party::Node(child), grand, "working".into(), Some(asks[0]));
                let cfg = s.graph.node_mut(grand).unwrap();
                cfg.timeout_min = 10_000;
                cfg.max_turn_wall_min = 10_000;
                let n = s.nodes.get_mut(&grand).unwrap();
                n.inbox.clear();
                n.status = Status::Running;
                n.active = Some(deeper);
                n.turn_started = Some(t0);
                n.last_activity = t0;
            }
            rt.tick_at(t0);
            rt.tick_at(t0 + Duration::from_secs(61));
            assert!(!rt.lock().requests[&asks[0]].open, "{mode}");
            assert_eq!(rt.lock().requests[&task].pending, 0);
        }
    }

    #[test]
    fn parent_wait_deadlines_resume_without_charging_quota_wait_time() {
        let (rt, _, task, asks) = boss_waiting_for(1);
        let child = rt.lock().requests[&asks[0]].to;
        rt.lock().graph.limits.max_wait_min = Some(1);
        quota_wait_for_test(&rt, child, false);
        let t0 = Instant::now();
        rt.tick_at(t0);
        let resumed = t0 + Duration::from_secs(121 * 60);
        rt.tick_at(resumed);
        assert_eq!(rt.lock().requests[&task].waited_ms, 0);
        {
            let mut s = rt.lock();
            let cfg = s.graph.node_mut(child).unwrap();
            cfg.timeout_min = 10_000;
            cfg.max_turn_wall_min = 10_000;
            let n = s.nodes.get_mut(&child).unwrap();
            n.quota_retry_at_ms = None;
            n.retry = None;
            n.status = Status::Running;
            n.active = Some(asks[0]);
            n.last_activity = resumed;
            n.turn_started = Some(resumed);
        }
        rt.tick_at(resumed + Duration::from_secs(30));
        assert_eq!(rt.lock().requests[&task].waited_ms, 30_000);
        assert!(rt.lock().requests[&asks[0]].open);
        rt.tick_at(resumed + Duration::from_secs(61));
        assert!(!rt.lock().requests[&asks[0]].open);
    }

    #[test]
    fn paused_ticks_refresh_wait_clock_before_resuming_deadlines() {
        let (rt, _, task, asks) = boss_waiting_for(1);
        rt.lock().graph.limits.max_wait_min = Some(1);
        let t0 = Instant::now();
        super::expire_wait_deadlines(&mut rt.lock(), t0);
        rt.lock().paused = true;
        super::expire_wait_deadlines(&mut rt.lock(), t0 + Duration::from_secs(7200));
        rt.lock().paused = false;
        super::expire_wait_deadlines(&mut rt.lock(), t0 + Duration::from_secs(7201));
        assert_eq!(rt.lock().requests[&task].waited_ms, 1000);
        assert!(rt.lock().requests[&asks[0]].open);
    }

    #[test]
    fn unlimited_edits_apply_on_next_turn_without_reviving_work_or_resetting_counts() {
        use crate::model::LimitKind;
        let (rt, id) = runtime_with_node();
        let closed = {
            let mut s = rt.lock();
            s.graph.node_mut(id).unwrap().max_turns = 1;
            s.graph.limits.max_total_turns = 1;
            s.max_total_turns = 1;
            s.total_turns = 1;
            s.nodes.get_mut(&id).unwrap().turns = 1;
            s.new_request(Party::User, id, "over cap".into(), None)
        };
        assert!(rt.collect_tick().is_empty());
        assert_eq!(rt.lock().requests[&closed].status, RequestStatus::Error);
        let queued = {
            let mut s = rt.lock();
            s.paused = true;
            s.new_request(Party::User, id, "still queued".into(), None)
        };
        let mut graph = rt.lock().graph.clone();
        graph.node_mut(id).unwrap().set_turns_unlimited(true);
        graph.limits.set_unlimited(LimitKind::TotalTurns, true);
        rt.sync_graph(&graph);
        assert!(rt.collect_tick().is_empty());
        assert!(!rt.lock().requests[&closed].open);
        assert_eq!(rt.lock().total_turns, 1);
        rt.continue_paused();
        let jobs = rt.collect_tick();
        assert_eq!(jobs.len(), 1);
        assert_eq!(rt.lock().nodes[&id].active, Some(queued));
        {
            let s = rt.lock();
            assert_eq!((s.total_turns, s.nodes[&id].turns), (2, 2));
        }
        graph.node_mut(id).unwrap().set_turns_unlimited(false);
        graph.limits.set_unlimited(LimitKind::TotalTurns, false);
        rt.sync_graph(&graph);
        assert_eq!(rt.lock().nodes[&id].status, Status::Running);
        assert!(rt.lock().nodes[&id].kill_reason.is_none());
        let next = rt.lock().new_request(Party::User, id, "next".into(), None);
        rt.finish_turn(id, jobs[0].turn_seq, super::TurnOutcome { final_text: "done".into(), ..Default::default() });
        assert!(rt.collect_tick().is_empty());
        assert_eq!(rt.lock().requests[&queued].status, RequestStatus::Answered);
        assert_eq!(rt.lock().requests[&next].status, RequestStatus::Error);
        graph.node_mut(id).unwrap().set_turns_unlimited(true);
        graph.limits.set_unlimited(LimitKind::TotalTurns, true);
        rt.sync_graph(&graph);
        assert!(rt.collect_tick().is_empty());
        assert!(!rt.lock().requests[&next].open);
        assert_eq!(rt.lock().total_turns, 2);
    }

    #[test]
    fn unlimited_turns_still_close_queued_work_when_token_or_cost_budget_is_spent() {
        use crate::model::LimitKind;
        for cost in [false, true] {
            let (rt, id) = runtime_with_node();
            let request = {
                let mut s = rt.lock();
                s.graph.limits.set_unlimited(LimitKind::TotalTurns, true);
                s.max_total_turns = s.graph.limits.max_total_turns;
                s.graph.node_mut(id).unwrap().set_turns_unlimited(true);
                if cost {
                    s.graph.limits.max_cost_usd = 1.;
                    s.total_usage.cost_usd = 1.;
                } else {
                    s.graph.limits.max_tokens = 1;
                    s.total_usage.input_tokens = 1;
                }
                s.new_request(Party::User, id, "over budget".into(), None)
            };
            assert!(rt.collect_tick().is_empty());
            assert_eq!(rt.lock().nodes[&id].turns, 0);
            assert_eq!(rt.lock().requests[&request].status, RequestStatus::Error);
        }
    }

    #[test]
    fn unlimited_turn_counters_saturate_instead_of_overflowing() {
        use crate::model::UNLIMITED;
        let (rt, id) = runtime_with_node();
        let mut s = rt.lock();
        let gid = s.graph.add_group(crate::model::GroupKind::Array, 1, Runtime::ClaudeCli, 0., 0.);
        s.graph.node_mut(id).unwrap().group = Some(gid);
        s.total_turns = UNLIMITED;
        s.group_turns.insert(gid, UNLIMITED);
        s.nodes.get_mut(&id).unwrap().turns = UNLIMITED;
        let node = s.graph.node(id).unwrap().clone();
        super::begin_turn(&mut s, id, node, None, "work".into(), Instant::now());
        assert_eq!((s.total_turns, s.group_turns[&gid], s.nodes[&id].turns), (UNLIMITED, UNLIMITED, UNLIMITED));
    }

    fn fail_waiting_child_at(rt: &AgentRuntime, request: u64, text: &str, now: i64, clock: Instant) {
        let mut s = rt.lock();
        let child = s.requests[&request].to;
        let config = s.graph.node(child).unwrap().clone();
        let n = s.nodes.get_mut(&child).unwrap();
        n.inbox.clear();
        n.quota_retry_at_ms = None;
        n.retry = None;
        n.current = Some(InboxItem::Request(request));
        let job = super::begin_turn(&mut s, child, config, Some(request), "work".into(), clock);
        let first = s.nodes[&child].log_next_seq();
        assert!(super::finish_turn_locked_at(
            &mut s,
            child,
            job.turn_seq,
            super::TurnOutcome { error: Some(text.into()), ..Default::default() },
            now,
        ));
        for entry in s.nodes.get_mut(&child).unwrap().log.iter_mut().filter(|entry| entry.seq >= first) {
            entry.ms = (now * 1000) as u64;
        }
        assert_eq!(s.nodes[&child].failure_kind, Some(FailureKind::Quota));
    }

    fn assert_parent_expires_after_repeated_quota_backoff(text: &str) {
        use chrono::TimeZone;

        crate::quota::with_test_codex_quota(Default::default(), || {
            let (rt, boss, task, asks) = boss_waiting_for(1);
            let child = rt.lock().requests[&asks[0]].to;
            rt.lock().graph.node_mut(boss).unwrap().wait_all_replies = true;
            rt.lock().graph.node_mut(child).unwrap().runtime = Runtime::CodexCli;
            let now = chrono::Local.with_ymd_and_hms(2026, 12, 15, 20, 59, 19).earliest().unwrap().timestamp();
            let t0 = Instant::now();
            for (index, elapsed) in [0, 120, 420, 1320].into_iter().enumerate() {
                let clock = t0 + Duration::from_secs(elapsed);
                super::expire_wait_deadlines(&mut rt.lock(), clock);
                fail_waiting_child_at(&rt, asks[0], text, now + elapsed as i64, clock);
                assert_eq!(rt.lock().nodes[&child].quota_retries, index as u32 + 1);
                super::expire_wait_deadlines(&mut rt.lock(), clock);
                assert!(rt.lock().requests[&asks[0]].open);
                assert_eq!(rt.lock().requests[&task].waited_ms, 0);
            }
            for minute in 23..142 {
                let clock = t0 + Duration::from_secs(minute * 60);
                super::expire_wait_deadlines(&mut rt.lock(), clock);
                if [52, 82, 112].contains(&minute) {
                    fail_waiting_child_at(&rt, asks[0], text, now + minute as i64 * 60, clock);
                    super::expire_wait_deadlines(&mut rt.lock(), clock);
                }
                assert!(rt.lock().requests[&asks[0]].open);
            }
            super::expire_wait_deadlines(&mut rt.lock(), t0 + Duration::from_secs(142 * 60));
            assert!(
                !rt.lock().requests[&asks[0]].open,
                "unresolved quota backoff must not suspend the parent forever: {text}"
            );
        });
    }

    #[test]
    fn credit_balance_backoffs_eventually_count_the_parent_deadline() {
        assert_parent_expires_after_repeated_quota_backoff("Credit balance is too low");
    }

    #[test]
    fn billing_quota_backoffs_eventually_count_the_parent_deadline() {
        assert_parent_expires_after_repeated_quota_backoff(
            "You exceeded your current quota, please check your plan and billing details.",
        );
    }

    #[test]
    fn disk_quota_backoffs_eventually_count_the_parent_deadline() {
        assert_parent_expires_after_repeated_quota_backoff("Disk quota exceeded");
    }

    #[test]
    fn repeated_past_reset_clock_backoffs_eventually_count_the_parent_deadline() {
        assert_parent_expires_after_repeated_quota_backoff("usage limit · resets 8:59pm");
    }

    #[test]
    fn a_known_quota_reset_keeps_the_parent_deadline_paused_for_days() {
        use chrono::TimeZone;

        let (rt, boss, task, asks) = boss_waiting_for(1);
        rt.lock().graph.node_mut(boss).unwrap().wait_all_replies = true;
        let now = chrono::Local.with_ymd_and_hms(2026, 12, 15, 19, 0, 0).earliest().unwrap().timestamp();
        let t0 = Instant::now();
        fail_waiting_child_at(&rt, asks[0], "usage limit · resets 8pm", now, t0);
        let child = rt.lock().requests[&asks[0]].to;
        assert_eq!(rt.lock().nodes[&child].quota_retries, 0);
        super::expire_wait_deadlines(&mut rt.lock(), t0);
        super::expire_wait_deadlines(&mut rt.lock(), t0 + Duration::from_secs(72 * 3600));
        assert!(rt.lock().requests[&asks[0]].open);
        assert_eq!(rt.lock().requests[&task].waited_ms, 0);
    }

    #[test]
    fn running_or_unstarted_middle_requests_count_the_parent_deadline() {
        for running in [false, true] {
            let (rt, root, request, middle, _) = waiting_middle_and_quota_leaf();
            let t0 = Instant::now();
            {
                let mut s = rt.lock();
                if running {
                    s.graph.node_mut(middle).unwrap().max_turn_wall_min = 10_000;
                    let n = s.nodes.get_mut(&middle).unwrap();
                    n.status = Status::Running;
                    n.active = Some(request);
                    n.turn_started = Some(t0);
                    n.last_activity = t0;
                } else {
                    s.requests.get_mut(&request).unwrap().started_ms = None;
                }
            }
            rt.tick_at(t0);
            rt.tick_at(t0 + Duration::from_secs(121 * 60));
            // The deadline ran out and did its work; its clock starts over (ask-user spec 2.4).
            assert!(!rt.lock().requests[&request].open);
            assert_eq!(rt.lock().requests[&root].waited_ms, 0);
        }
    }

    fn waiting_middle_and_quota_leaf() -> (AgentRuntime, u64, u64, u64, u64) {
        let (rt, boss, root, asks) = boss_waiting_for(1);
        let middle = rt.lock().requests[&asks[0]].to;
        let leaf = add_node(&rt, "quota leaf");
        {
            let mut s = rt.lock();
            s.graph.node_mut(boss).unwrap().wait_all_replies = true;
            s.graph.node_mut(middle).unwrap().wait_all_replies = true;
            s.requests.get_mut(&asks[0]).unwrap().started_ms = Some(1);
            s.new_request(Party::Node(middle), leaf, "leaf work".into(), Some(asks[0]));
            s.refresh_status(middle);
        }
        quota_wait_for_test(&rt, leaf, false);
        (rt, root, asks[0], middle, leaf)
    }

    fn queue_middle_reply(rt: &AgentRuntime, middle: u64, request: u64, error: bool) {
        let sibling = add_node(rt, "answered sibling");
        let mut s = rt.lock();
        let child = s.new_request(Party::Node(middle), sibling, "answer".into(), Some(request));
        s.nodes.get_mut(&sibling).unwrap().inbox.clear();
        s.deliver_reply(child, "ready reply".into(), error);
    }

    #[test]
    fn waiting_middle_with_quota_leaves_pauses_the_top_deadline() {
        for held_reply in [false, true] {
            let (rt, root, request, middle, _) = waiting_middle_and_quota_leaf();
            if held_reply {
                queue_middle_reply(&rt, middle, request, false);
            }
            let t0 = Instant::now();
            rt.tick_at(t0);
            rt.tick_at(t0 + Duration::from_secs(121 * 60));
            assert!(rt.lock().requests[&request].open, "the middle request must survive quota-only leaf waits");
            assert_eq!(rt.lock().requests[&root].waited_ms, 0);
            assert_eq!(rt.lock().requests[&request].waited_ms, 0);
        }
    }

    #[test]
    fn a_waiting_middle_with_a_working_or_network_sibling_counts_the_deadline() {
        for network in [false, true] {
            let (rt, root, request, middle, _) = waiting_middle_and_quota_leaf();
            let sibling = add_node(&rt, "nonquota sibling");
            let t0 = Instant::now();
            {
                let mut s = rt.lock();
                let child = s.new_request(Party::Node(middle), sibling, "work".into(), Some(request));
                let cfg = s.graph.node_mut(sibling).unwrap();
                cfg.timeout_min = 10_000;
                cfg.max_turn_wall_min = 10_000;
                let n = s.nodes.get_mut(&sibling).unwrap();
                n.inbox.clear();
                if network {
                    n.status = Status::Error;
                    n.retry = Some(super::super::RetryState {
                        kind: FailureKind::Network,
                        attempt: 1,
                        at_ms: chrono::Utc::now().timestamp_millis() + 7 * 86400 * 1000,
                    });
                } else {
                    n.status = Status::Running;
                    n.active = Some(child);
                    n.turn_started = Some(t0);
                    n.last_activity = t0;
                }
            }
            rt.tick_at(t0);
            rt.tick_at(t0 + Duration::from_secs(121 * 60));
            // The deadline ran out and did its work; its clock starts over (ask-user spec 2.4).
            assert!(!rt.lock().requests[&request].open);
            assert_eq!(rt.lock().requests[&root].waited_ms, 0);
        }
    }

    #[test]
    fn a_runnable_reply_in_the_middle_counts_the_top_deadline() {
        for error in [false, true] {
            let (rt, root, request, middle, _) = waiting_middle_and_quota_leaf();
            rt.lock().graph.node_mut(middle).unwrap().wait_all_replies = error;
            queue_middle_reply(&rt, middle, request, error);
            let slots = rt.slots.clone();
            slots.set_limits(crate::runtime::RuntimeLimits { claude: Some(1), ..Default::default() });
            let _busy = crate::runtime::RuntimeSlots::try_acquire(&slots, Runtime::ClaudeCli).unwrap();
            let t0 = Instant::now();
            rt.tick_at(t0);
            rt.tick_at(t0 + Duration::from_secs(121 * 60));
            // The deadline ran out and did its work; its clock starts over (ask-user spec 2.4).
            assert!(!rt.lock().requests[&request].open);
            assert_eq!(rt.lock().requests[&root].waited_ms, 0);
        }
    }

    #[test]
    fn quota_leaf_waits_handle_deep_chains_and_parent_cycles_without_recursion() {
        let (rt, boss, root, asks) = boss_waiting_for(1);
        rt.lock().graph.node_mut(boss).unwrap().wait_all_replies = true;
        let mut request = asks[0];
        let mut node = rt.lock().requests[&request].to;
        for index in 0..128 {
            let child = add_node(&rt, &format!("middle{index}"));
            let mut s = rt.lock();
            s.requests.get_mut(&request).unwrap().started_ms = Some(1);
            request = s.new_request(Party::Node(node), child, "deeper".into(), Some(request));
            s.nodes.get_mut(&child).unwrap().inbox.clear();
            s.refresh_status(node);
            node = child;
        }
        quota_wait_for_test(&rt, node, false);
        let t0 = Instant::now();
        rt.tick_at(t0);
        rt.tick_at(t0 + Duration::from_secs(121 * 60));
        assert_eq!(rt.lock().requests[&root].waited_ms, 0);
        assert!(rt.lock().requests[&request].open);
        let mut s = rt.lock();
        s.requests.get_mut(&root).unwrap().parent = Some(request);
        assert!(
            !super::descendants_wait_only_for_quota(&s, root, &super::open_request_children(&s)),
            "a cycle alone cannot prove a quota-blocked leaf"
        );
    }

    #[test]
    fn without_a_wait_limit_nothing_expires() {
        let (rt, boss) = runtime_with_node();
        let child = add_node(&rt, "child");
        let ask = {
            let mut s = rt.lock();
            let task = s.new_request(Party::User, boss, "the task".into(), None);
            s.requests.get_mut(&task).unwrap().pending = 1;
            let ask = s.new_request(Party::Node(boss), child, "part".into(), Some(task));
            for n in s.nodes.values_mut() {
                n.inbox.clear();
            }
            ask
        };
        let t0 = Instant::now();
        rt.tick_at(t0);
        rt.tick_at(t0 + Duration::from_secs(24 * 3600));
        assert!(rt.lock().requests[&ask].open);
        let task = rt.lock().requests[&ask].parent.unwrap();
        assert_eq!(rt.lock().requests[&task].waited_ms, 24 * 3600 * 1000);
    }

    #[test]
    fn at_the_cli_limit_mail_waits_in_the_inbox_and_the_longest_waiting_goes_next() {
        use crate::runtime::{RuntimeLimits, RuntimeSlots};
        let (rt, a) = runtime_with_node();
        let b = add_node(&rt, "b");
        let slots = rt.slots.clone();
        slots.set_limits(RuntimeLimits { claude: Some(1), ..Default::default() });
        let other_graph = RuntimeSlots::try_acquire(&slots, Runtime::ClaudeCli).unwrap();
        let t0 = Instant::now();
        let asked = {
            let mut s = rt.lock();
            s.nodes.get_mut(&a).unwrap().last_turn_at = Some(t0);
            [a, b].map(|id| s.new_request(Party::User, id, "work".into(), None))
        };
        assert!(!rt.tick_at(t0), "nothing happens");
        {
            let s = rt.lock();
            for (id, req) in [a, b].into_iter().zip(asked) {
                let n = &s.nodes[&id];
                assert_eq!((n.status, n.turns, n.inbox.len()), (Status::Idle, 0, 1), "waiting, not an error");
                assert!(s.requests[&req].open && n.log.is_empty());
            }
        }
        drop(other_graph);
        // Turns that start from here on fail at once: the graph has no folder to work in.
        rt.tick_at(t0);
        let seq = {
            let s = rt.lock();
            assert_eq!((s.nodes[&a].turns, s.nodes[&b].turns), (0, 1), "b has waited longer");
            s.nodes[&b].turn_seq
        };
        // However b's turn ends, its place is free again.
        rt.finish_turn(b, seq, super::TurnOutcome { final_text: "ok".into(), error: None, ..Default::default() });
        rt.tick_at(t0);
        assert_eq!(rt.lock().nodes[&a].turns, 1);
    }

    /// boss has asked `n` peers while handling one task; nothing has been answered yet.
    fn boss_waiting_for(n: usize) -> (AgentRuntime, u64, u64, Vec<u64>) {
        let (rt, boss) = runtime_with_node();
        let peers: Vec<u64> = (0..n).map(|i| add_node(&rt, &format!("peer{i}"))).collect();
        let mut s = rt.lock();
        let task = s.new_request(Party::User, boss, "the task".into(), None);
        let asks =
            peers.iter().map(|p| s.new_request(Party::Node(boss), *p, "part".into(), Some(task))).collect::<Vec<_>>();
        for node in s.nodes.values_mut() {
            node.inbox.clear();
        }
        s.refresh_status(boss);
        drop(s);
        (rt, boss, task, asks)
    }

    fn inbox(s: &State, id: u64) -> Vec<InboxItem> {
        s.nodes[&id].inbox.iter().cloned().collect()
    }

    #[test]
    fn replies_to_one_parent_are_taken_in_one_turn_and_requests_are_not() {
        let (rt, boss, task, asks) = boss_waiting_for(3);
        let mut s = rt.lock();
        let other = s.new_request(Party::User, boss, "something else".into(), None);
        s.deliver_reply(asks[0], "first answer".into(), false);
        let third = s.new_request(Party::User, boss, "and this".into(), None);
        s.deliver_reply(asks[1], "it broke".into(), true);

        assert_eq!(super::take_next_item(&mut s, boss, false), Some((InboxItem::Request(other), true)));
        let (batch, was_first) = super::take_next_item(&mut s, boss, false).unwrap();
        assert!(was_first);
        assert_eq!(batch.replies().iter().map(|r| r.child).collect::<Vec<_>>(), asks[..2]);
        assert_eq!(inbox(&s, boss), vec![InboxItem::Request(third)], "requests stay separate");

        let (active, prompt) = super::prepare_turn_prompt(&mut s, boss, &batch);
        assert_eq!(active, Some(task));
        assert!(prompt.contains("first answer") && prompt.contains("it broke"), "{prompt}");
        assert!(prompt.contains(&format!("[reply to your request {}", asks[0])));
        assert!(prompt.contains(&format!("[error for your request {}", asks[1])));
        let left = format!(
            "Replies still pending for request {task}: 1 ({}). You can't answer {task} until they arrive;",
            asks[2]
        );
        assert!(prompt.contains(&left), "only what is left: {prompt}");
        assert_eq!(prompt.matches("--- end #").count(), 2, "each reply keeps its own header and footer");
        let kinds: Vec<_> = s.nodes[&boss].log.iter().map(|e| (e.kind, e.req_id)).collect();
        assert!(kinds.contains(&(LogKind::ReplyIn, Some(asks[0]))) && kinds.contains(&(LogKind::Error, Some(asks[1]))));
    }

    #[test]
    fn replies_to_different_parents_are_not_mixed() {
        let (rt, boss, _, asks) = boss_waiting_for(2);
        let mut s = rt.lock();
        let task2 = s.new_request(Party::User, boss, "another task".into(), None);
        s.nodes.get_mut(&boss).unwrap().inbox.clear();
        s.requests.get_mut(&asks[1]).unwrap().parent = Some(task2);
        s.requests.get_mut(&task2).unwrap().pending = 1;
        for ask in &asks {
            s.deliver_reply(*ask, "ok".into(), false);
        }
        for ask in &asks {
            let (item, _) = super::take_next_item(&mut s, boss, false).unwrap();
            assert!(matches!(item, InboxItem::Reply { child, .. } if child == *ask), "a lone reply stays a Reply");
        }
        assert_eq!(super::take_next_item(&mut s, boss, false), None);
    }

    #[test]
    fn a_retry_requeues_the_whole_batch_and_later_replies_join_it() {
        let (rt, boss, task, asks) = boss_waiting_for(3);
        let mut s = rt.lock();
        s.deliver_reply(asks[0], "one".into(), false);
        s.deliver_reply(asks[1], "two".into(), false);
        let (batch, _) = super::take_next_item(&mut s, boss, false).unwrap();
        let (active, prompt) = super::prepare_turn_prompt(&mut s, boss, &batch);
        s.nodes.get_mut(&boss).unwrap().current = Some(batch.clone());
        let config = s.graph.node(boss).unwrap().clone();
        let job = super::begin_turn(&mut s, boss, config, active, prompt, Instant::now());
        let out = super::TurnOutcome {
            final_text: String::new(),
            error: Some("connection reset by peer".into()),
            ..Default::default()
        };
        assert!(super::finish_turn_locked(&mut s, boss, job.turn_seq, out));
        assert_eq!(inbox(&s, boss), vec![batch], "every reply comes back");
        assert!(super::has_unread_reply_for(&s, boss, task));
        assert_eq!(s.nodes[&boss].queued(), 2, "counted as replies, not as one item");

        s.deliver_reply(asks[2], "three".into(), false);
        let (batch, _) = super::take_next_item(&mut s, boss, false).unwrap();
        assert_eq!(batch.replies().len(), 3);
        assert!(inbox(&s, boss).is_empty());
        // A turn that can't start fails the parent once.
        super::fail_inbox_item(&mut s, boss, batch, "no budget");
        assert_eq!(s.requests[&task].status, RequestStatus::Error);
    }

    #[test]
    fn wait_all_holds_replies_until_the_last_one_but_not_other_work() {
        let (rt, boss, _, asks) = boss_waiting_for(2);
        rt.lock().graph.node_mut(boss).unwrap().wait_all_replies = true;
        rt.lock().deliver_reply(asks[0], "one".into(), false);
        // A real tick starts nothing: the answer is held.
        rt.tick_at(Instant::now());
        let mut s = rt.lock();
        assert_eq!((s.nodes[&boss].status, s.nodes[&boss].turns), (Status::Waiting, 0));
        assert_eq!(inbox(&s, boss).len(), 1);
        let other = s.new_request(Party::User, boss, "meanwhile".into(), None);
        assert_eq!(super::take_next_item(&mut s, boss, true), Some((InboxItem::Request(other), false)));
        assert_eq!(super::take_next_item(&mut s, boss, true), None);
        s.deliver_reply(asks[1], "two".into(), false);
        assert_eq!(super::take_next_item(&mut s, boss, true).unwrap().0.replies().len(), 2);
    }

    #[test]
    fn resumed_held_first_reply_survives_rejection_of_a_later_request() {
        let (rt, boss, _, asks) = boss_waiting_for(2);
        {
            let mut s = rt.lock();
            let node = s.graph.node_mut(boss).unwrap();
            node.wait_all_replies = true;
            node.max_turns = 0;
            s.deliver_reply(asks[0], "one".into(), false);
            s.nodes.get_mut(&boss).unwrap().resumed = true;
            s.new_request(Party::User, boss, "later task".into(), None);
        }
        assert!(rt.tick_at_with(Instant::now(), |_, _| panic!("the later request exceeds its budget")));
        {
            let mut s = rt.lock();
            assert!(s.nodes[&boss].resumed);
            assert_eq!(s.nodes[&boss].inbox.len(), 1);
            s.graph.node_mut(boss).unwrap().max_turns = 30;
            s.deliver_reply(asks[1], "two".into(), false);
        }
        let mut jobs = Vec::new();
        assert!(rt.tick_at_with(Instant::now(), |_, job| jobs.push(job)));
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].prompt.contains(super::RESUME_NOTE));
        assert!(!rt.lock().nodes[&boss].resumed);
    }

    #[test]
    fn wait_all_lets_an_error_through_at_once_with_what_has_arrived() {
        let (rt, boss, _, asks) = boss_waiting_for(3);
        let mut s = rt.lock();
        s.deliver_reply(asks[0], "one".into(), false);
        assert_eq!(super::take_next_item(&mut s, boss, true), None);
        s.deliver_reply(asks[1], "failed".into(), true);
        assert_eq!(super::take_next_item(&mut s, boss, true).unwrap().0.replies().len(), 2);
    }

    #[test]
    fn wait_all_has_a_default_deadline_that_flushes_the_held_replies() {
        let (rt, boss, task, asks) = boss_waiting_for(2);
        let mut s = rt.lock();
        assert!(s.graph.limits.max_wait_min.is_none());
        s.deliver_reply(asks[0], "one".into(), false);
        let t0 = Instant::now();
        let late = t0 + Duration::from_secs(u64::from(crate::model::WAIT_ALL_DEADLINE_MIN) * 60);
        super::expire_wait_deadlines(&mut s, t0);
        s.graph.node_mut(boss).unwrap().wait_all_replies = true;
        assert!(!super::expire_wait_deadlines(&mut s, late - Duration::from_secs(1)));
        assert_eq!(super::take_next_item(&mut s, boss, true), None, "still held");
        assert!(super::expire_wait_deadlines(&mut s, late));
        assert_eq!(s.requests[&asks[1]].status, RequestStatus::Interrupted);
        let (batch, _) = super::take_next_item(&mut s, boss, true).unwrap();
        let replies = batch.replies();
        assert_eq!(replies.len(), 2);
        assert!(replies[0].content == "one" && replies[1].content.starts_with("[timeout]"));
        assert!(s.requests[&task].open);
    }
}
