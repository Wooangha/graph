//! The stand-in run (`docs/quota-routing-spec.md` 5.3): when another CLI starts running an agent
//! whose own CLI a long usage limit holds back, what its turns run with, and the way back.
//!
//! A run lasts for one agent and one limit. Its CLI has a session and a cost baseline of its own
//! (in [`Standin`]); the agent's own session stays as it was. When the limit is over, the requests
//! the run works on are finished by it, and the agent's next new work goes to its own CLI again,
//! which is told once what was done meanwhile.

use super::limit_notice::{long_blocked, waits_long};
use super::standin::{Lost, Standin, StandinBlock, choose, refusal_line, standin_node};
use super::{AgentRuntime, LogKind, NodeState, ReqId, State, Status};
use crate::model::{AgentNode, LongBlock, Runtime};
use crate::quota::QuotaWindow;

/// The handover text's summary of the request so far (5.3).
const HANDOVER_CHARS: usize = 4000;
/// The summary the agent's own CLI is told when it is back (5.3).
const RETURN_CHARS: usize = 2000;

/// The CLI that may stand in, with what it runs without; or why each candidate may not.
use super::standin::Choice;

/// What a turn was told once, so a failed turn tells it again.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TurnNote {
    /// The stand-in run's first turn got the handover text.
    Handover,
    /// The agent's own CLI got this text about the stand-in run.
    Return(String),
}

/// Why a stand-in run ends.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The agent's own limit is over.
    Over,
    /// The user stopped it (`대신하기 그만`).
    Stopped,
    /// The stand-in CLI is held back for long too, and the graph asks before standing in.
    StandinBlocked,
}

fn window_ko(w: QuotaWindow) -> &'static str {
    match w {
        QuotaWindow::FiveHour => "5시간 한도",
        QuotaWindow::Weekly => "주간 한도",
        QuotaWindow::Unknown => "한도",
    }
}

fn window_en(w: QuotaWindow) -> &'static str {
    match w {
        QuotaWindow::FiveHour => "5-hour limit",
        QuotaWindow::Weekly => "weekly limit",
        QuotaWindow::Unknown => "usage limit",
    }
}

fn local(ms: i64, format: &str) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.with_timezone(&chrono::Local).format(format).to_string())
        .unwrap_or_default()
}

/// `12월 20일 02:24`
fn until_ko(ms: i64) -> String {
    local(ms, "%-m월 %-d일 %H:%M")
}

/// `Dec 20 02:24`
fn until_en(ms: i64) -> String {
    local(ms, "%b %-d %H:%M")
}

/// 은 after a final consonant, 는 otherwise.
fn topic_particle(word: &str) -> &'static str {
    if super::graph_edits::subject_particle(word) == "이" { "은" } else { "는" }
}

/// The last `max` characters of `text`, with `…` in front when it was longer.
fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let rest: String = text.chars().skip(count - max + 1).collect();
    format!("…{rest}")
}

/// What `n` did in the turns `turns` picks: its tool calls, and the last thing it said.
fn summary(n: &NodeState, turns: impl Fn(u64) -> bool, max: usize) -> String {
    let mut lines = Vec::new();
    let mut last = None;
    for e in n.log.iter().filter(|e| e.turn_id.is_some_and(&turns)) {
        match e.kind {
            LogKind::Tool => lines.push(format!("- {}", e.text.lines().next().unwrap_or_default())),
            LogKind::Assistant if !e.text.trim().is_empty() => last = Some(e.text.trim().to_string()),
            _ => {}
        }
    }
    if let Some(last) = last {
        lines.push(format!("Last message: {last}"));
    }
    if lines.is_empty() {
        return "(nothing yet)".into();
    }
    tail(&lines.join("\n"), max)
}

/// The turns of `n` that worked on request `r`: those whose opening line names it.
fn turns_on(n: &NodeState, r: ReqId) -> Vec<u64> {
    let mut turns: Vec<u64> = n.log.iter().filter(|e| e.turn_req == Some(r)).filter_map(|e| e.turn_id).collect();
    turns.dedup();
    turns
}

impl State {
    /// What `id`'s turns run with now: its own settings, or its stand-in run's CLI and model.
    pub(super) fn run_cfg(&self, id: u64) -> Option<AgentNode> {
        let cfg = self.graph.node(id)?;
        match self.nodes.get(&id).and_then(|n| n.standin.as_ref()) {
            Some(st) => {
                let mut on = standin_node(&self.graph, cfg, st.runtime);
                on.model = st.model.clone();
                Some(on)
            }
            None => Some(cfg.clone()),
        }
    }

    /// The limit that holds `id`'s own CLI back: a block of its account (or model family), or its
    /// own quota wait.
    fn own_block(&self, id: u64, now_ms: i64) -> Option<StandinBlock> {
        let cfg = self.graph.node(id)?;
        let family = self.family_of(cfg);
        if let Some(b) = self.blocks.blocks.covering_at(cfg.runtime, family, now_ms) {
            return Some(StandinBlock {
                runtime: b.runtime,
                scope: b.scope,
                reset_ms: b.reset_ms,
                window: b.window,
                shared: true,
                known: true,
            });
        }
        let n = self.nodes.get(&id).filter(|n| n.status != Status::Running && n.standin.is_none())?;
        let at = n.quota_retry_at_ms.filter(|at| *at > now_ms)?;
        Some(StandinBlock {
            runtime: cfg.runtime,
            scope: family.unwrap_or_default(),
            reset_ms: at,
            window: QuotaWindow::Unknown,
            shared: false,
            known: n.quota_known,
        })
    }

    /// Whether the limit a stand-in run lasts for still holds the agent's own CLI back.
    fn own_limit_on(&self, id: u64, block: &StandinBlock, now_ms: i64) -> bool {
        let Some(cfg) = self.graph.node(id) else { return false };
        if self.blocks.blocks.covering_at(cfg.runtime, self.family_of(cfg), now_ms).is_some() {
            return true;
        }
        !block.shared && now_ms < block.reset_ms
    }

    /// The CLI that may stand in for `id` now, other than `not`.
    fn choice_besides(&self, id: u64, not: Runtime) -> Choice {
        let Some(node) = self.graph.node(id) else { return Err(Vec::new()) };
        choose(
            &self.graph,
            node,
            |r| self.ready.get(r),
            |on| on.runtime == not || self.blocks.blocks.covering(on.runtime, self.family_of(on)).is_some(),
        )
    }

    /// Starts (or moves) `id`'s stand-in run on `target` for `block`. The work it waited with
    /// goes now (quota-routing spec 7: the deadline clock runs again).
    fn begin_standin(&mut self, id: u64, target: Runtime, lost: &[Lost], block: StandinBlock, now_ms: i64) {
        let Some(cfg) = self.graph.node(id).cloned() else { return };
        let model = self.graph.model_for(&standin_node(&self.graph, &cfg, target));
        let me = self.blocks.me(id);
        let Some(n) = self.nodes.get_mut(&id) else { return };
        if let Some(key) = n.probe.take() {
            self.blocks.blocks.end_probe(key, &me);
        }
        let n = self.nodes.get_mut(&id).unwrap();
        n.end_wait();
        n.clear_block_wait();
        n.quota_retries = 0;
        n.standin_declined = None;
        if n.status == Status::Error {
            n.status = Status::Idle;
        }
        // Moving to the next CLI keeps what the run did: its requests, and what it was told.
        let earlier = n.standin.take();
        n.standin = Some(Standin {
            runtime: target,
            model,
            session_id: None,
            since_ms: earlier.as_ref().map_or(now_ms, |st| st.since_ms),
            block,
            requests: earlier.map(|st| st.requests).unwrap_or_default(),
            handed_over: false,
            claude_cost: None,
            peers_seen: None,
            drawing: super::DrawingTold::default(),
        });
        n.push_log(
            LogKind::System,
            format!(
                "↪ {}로 대신 실행을 시작했어요 ({} {}, {}까지)",
                target.label(),
                block.runtime.label(),
                window_ko(block.window),
                until_ko(block.reset_ms)
            ),
        );
        for lost in lost {
            n.push_log(LogKind::System, lost.line(target));
        }
        self.refresh_status(id);
    }

    /// Starts a stand-in run for `id`, which a limit holds back (5.3). `Err`: the line screens show.
    pub(super) fn try_standin(&mut self, id: u64, now_ms: i64) -> Result<Runtime, String> {
        let cfg = self.graph.node(id).filter(|c| !c.archived).ok_or("에이전트를 찾을 수 없어요")?.clone();
        if let Some(st) = self.nodes.get(&id).and_then(|n| n.standin.as_ref()) {
            return Ok(st.runtime);
        }
        // A running turn is on its own CLI (a probe of the limit, say): what it ends with is that
        // CLI's, and would be read as the stand-in's.
        if self.nodes.get(&id).is_some_and(|n| n.status == Status::Running) {
            return Err("지금 도는 턴이 끝난 뒤에 대신할 수 있어요".into());
        }
        let block = self.own_block(id, now_ms).ok_or("한도로 기다리는 중이 아니에요")?;
        match self.standin_choice(id) {
            Ok((target, lost)) => {
                self.begin_standin(id, target, &lost, block, now_ms);
                Ok(target)
            }
            Err(refused) => Err(refusal_line(cfg.runtime, &refused)),
        }
    }

    /// Ends `id`'s stand-in run. Its own CLI is told what was done at its next turn.
    fn end_standin(&mut self, id: u64, why: End, now_ms: i64) {
        let Some(own) = self.graph.node(id).map(|c| c.runtime) else { return };
        let Some(n) = self.nodes.get_mut(&id) else { return };
        let Some(st) = n.standin.take() else { return };
        // A turn of the run that still runs ends as the run's: its session and cost, and the limit
        // or error it ends with, are not the agent's own. It waits for its own limit after it.
        let running = n.status == Status::Running && n.turn_standin;
        if running {
            n.ended_standin = Some(st.clone());
        }
        let since = st.since_ms;
        let turns: Vec<u64> = n.log.iter().filter(|e| e.ms as i64 >= since).filter_map(|e| e.turn_id).collect();
        let done = summary(n, |t| turns.contains(&t), RETURN_CHARS);
        let handled = match st.requests.as_slice() {
            [] => String::new(),
            ids => format!(" and handled requests {}", ids.iter().map(ReqId::to_string).collect::<Vec<_>>().join(", ")),
        };
        n.standin_return = Some(format!(
            "While {} was limited you ran on {}{handled}. Summary: {done}",
            own.label(),
            st.runtime.label()
        ));
        let line = match why {
            End::Over => format!("↩ {} 한도가 풀려서 돌아왔어요", own.label()),
            End::Stopped => format!("↩ 대신하기를 그만뒀어요. {} 한도가 풀리면 이어서 해요", own.label()),
            End::StandinBlocked => {
                format!("↩ {}도 한도에 걸렸어요. {} 한도가 풀리면 이어서 해요", st.runtime.label(), own.label())
            }
        };
        n.push_log(LogKind::System, line);
        if why == End::Stopped {
            n.standin_declined = Some(st.block);
        }
        if !running {
            n.wait_own_limit(&st, why != End::Over, now_ms);
        }
        self.refresh_status(id);
    }

    /// Whether `id` has an item it may take now for a request its stand-in run works on.
    fn standin_work_ready(&self, id: u64, st: &Standin) -> bool {
        let open: Vec<ReqId> =
            st.requests.iter().copied().filter(|r| self.requests.get(r).is_some_and(|q| q.open)).collect();
        super::scheduler::ready_item_of(self, id, &open).is_some()
    }

    /// Starts, moves or ends `id`'s stand-in run before its next turn (5.3). For an agent that
    /// runs no turn, in a graph that is not paused. Returns whether anything changed.
    pub(super) fn standin_step(&mut self, id: u64, now_ms: i64) -> bool {
        if self.paused {
            return false;
        }
        let Some(cfg) = self.graph.node(id).cloned() else { return false };
        let Some(n) = self.nodes.get(&id).filter(|n| n.status != Status::Running) else { return false };
        let mode = self.graph.limits.long_block;
        let Some(st) = n.standin.clone() else {
            let declined = n.standin_declined;
            if let Some(declined) = declined {
                // The user stopped standing in for this limit. Its own wait may go before the limit
                // does (new work, `지금 재시도`, a backoff), so only another limit, a turn of its own
                // CLI that works, or the button lets a run start again.
                // A limit whose known reset has passed is over even without such a turn: the same
                // weekly limit next week is a new one.
                match self.own_block(id, now_ms) {
                    Some(block) if !declined.same_limit(&block) => {
                        self.nodes.get_mut(&id).unwrap().standin_declined = None;
                    }
                    Some(block) => {
                        // The same limit going on: the mark follows its later reset.
                        if block.known && block.reset_ms > declined.reset_ms {
                            let mark = self.nodes.get_mut(&id).unwrap().standin_declined.as_mut().unwrap();
                            (mark.reset_ms, mark.known) = (block.reset_ms, true);
                        }
                        return false;
                    }
                    None if declined.known && declined.reset_ms > 0 && now_ms > declined.reset_ms => {
                        self.nodes.get_mut(&id).unwrap().standin_declined = None;
                    }
                    None => return false,
                }
            }
            if cfg.archived || mode != LongBlock::StandIn || !long_blocked(self, id, now_ms) {
                return declined.is_some();
            }
            return self.try_standin(id, now_ms).is_ok() || declined.is_some();
        };
        let waiting = n.quota_retry_at_ms.is_some();
        if !self.own_limit_on(id, &st.block, now_ms) {
            // Over: what the run works on and may go on with now is finished by it, first; then
            // new work goes back to the agent's own CLI.
            let finishing = !waiting && self.standin_work_ready(id, &st);
            if !finishing {
                self.end_standin(id, End::Over, now_ms);
                return true;
            }
            self.nodes.get_mut(&id).unwrap().standin_finishing = true;
            return false;
        }
        if !(waiting && waits_long(n, now_ms)) {
            return false;
        }
        // The stand-in CLI is held back for long too.
        match mode {
            LongBlock::StandIn => match self.choice_besides(id, st.runtime) {
                Ok((target, lost)) => {
                    self.begin_standin(id, target, &lost, st.block, now_ms);
                    true
                }
                // Nothing else may: whichever limit is over first lets it go on.
                Err(_) => false,
            },
            LongBlock::Ask | LongBlock::Wait => {
                self.end_standin(id, End::StandinBlocked, now_ms);
                true
            }
        }
    }

    /// The handover text the stand-in run's first turn starts with (5.3).
    fn handover(&self, id: u64, cfg: &AgentNode, st: &Standin, active: Option<ReqId>) -> String {
        let own = self.graph.node(id).map_or(cfg.runtime, |c| c.runtime);
        let n = &self.nodes[&id];
        let work = match active {
            Some(r) => {
                let turns = turns_on(n, r);
                format!("this summary of request {r} so far:\n{}", summary(n, |t| turns.contains(&t), HANDOVER_CHARS))
            }
            None => "this summary of your last work:\n(nothing yet)".into(),
        };
        format!(
            "You are {}. Your usual runtime ({}) hit its {} until {}, so you run on {} until then. You don't have your earlier conversation. Work from the request, the files in your folder, and {work}",
            cfg.name,
            own.label(),
            window_en(st.block.window),
            until_en(st.block.reset_ms),
            st.runtime.label()
        )
    }

    /// For the turn `begin_turn` starts for `id` on `cfg`: whether it runs on the stand-in CLI,
    /// and the text it starts with, once (the handover, or what the agent's own CLI is told when
    /// it is back). Counts the turn for its CLI.
    pub(super) fn standin_turn(&mut self, id: u64, cfg: &AgentNode, active: Option<ReqId>) -> (bool, Option<String>) {
        let st = self.nodes.get(&id).and_then(|n| n.standin.clone()).filter(|st| st.runtime == cfg.runtime);
        let note = match &st {
            Some(st) if !st.handed_over => Some((TurnNote::Handover, self.handover(id, cfg, st, active))),
            Some(_) => None,
            None => {
                let n = self.nodes.get_mut(&id).unwrap();
                n.standin_return.take().map(|text| (TurnNote::Return(text.clone()), text))
            }
        };
        let n = self.nodes.get_mut(&id).unwrap();
        n.usage_by_runtime.entry(cfg.runtime).or_default().turns += 1;
        n.turn_standin = st.is_some();
        if let Some(run) = n.standin.as_mut().filter(|_| st.is_some()) {
            if let Some(r) = active.filter(|r| !run.requests.contains(r)) {
                run.requests.push(r);
            }
            if note.is_some() {
                run.handed_over = true;
            }
        }
        let (kind, text) = note.unzip();
        n.turn_note = kind;
        (st.is_some(), text)
    }
}

impl NodeState {
    /// The stand-in run the running turn runs on: the run, or the run the user stopped during
    /// the turn. `None` for a turn on the agent's own CLI.
    pub(super) fn turn_run(&self) -> Option<&Standin> {
        let turn_runtime = self.turn_runtime;
        [self.standin.as_ref(), self.ended_standin.as_ref()]
            .into_iter()
            .flatten()
            .find(|st| self.turn_standin && Some(st.runtime) == turn_runtime)
    }

    pub(super) fn turn_run_mut(&mut self) -> Option<&mut Standin> {
        let (on, turn_runtime) = (self.turn_standin, self.turn_runtime);
        [self.standin.as_mut(), self.ended_standin.as_mut()]
            .into_iter()
            .flatten()
            .find(|st| on && Some(st.runtime) == turn_runtime)
    }

    /// Puts the stand-in run's session and cost baseline in the node's own places while a turn's
    /// events are applied, if the running turn runs on it. Returns what to put back.
    pub(super) fn swap_in_standin(&mut self) -> Option<bool> {
        self.turn_run()?;
        self.swap_run_session();
        let own_first_done = self.first_turn_done;
        self.first_turn_done = self.session_id.is_some();
        Some(own_first_done)
    }

    /// Undoes [`Self::swap_in_standin`].
    pub(super) fn swap_out_standin(&mut self, own_first_done: Option<bool>) {
        let Some(own_first_done) = own_first_done else { return };
        self.swap_run_session();
        self.first_turn_done = own_first_done;
    }

    fn swap_run_session(&mut self) {
        let (mut session, mut cost) = (self.session_id.take(), self.claude_cost.take());
        if let Some(st) = self.turn_run_mut() {
            std::mem::swap(&mut st.session_id, &mut session);
            std::mem::swap(&mut st.claude_cost, &mut cost);
        }
        (self.session_id, self.claude_cost) = (session, cost);
    }

    /// Where the peers the running turn was told were kept: its stand-in run's, or its own.
    pub(super) fn turn_peers_seen(&mut self) -> &mut Option<super::PeerList> {
        if self.turn_run().is_some() {
            return &mut self.turn_run_mut().unwrap().peers_seen;
        }
        &mut self.peers_seen
    }

    /// Back from stand-in run `st`: a wait of the stand-in CLI is not the agent's own. `wait`: it
    /// waits for its own limit again; a block holds it again on its own, its own wait is set here.
    pub(super) fn wait_own_limit(&mut self, st: &Standin, wait: bool, now_ms: i64) {
        self.end_wait();
        self.clear_block_wait();
        self.quota_retries = 0;
        if self.status == Status::Error {
            self.status = Status::Idle;
        }
        if wait && !st.block.shared && now_ms < st.block.reset_ms {
            let at = st.block.reset_ms;
            self.quota_retry_at_ms = Some(at);
            self.retry = Some(super::RetryState { kind: super::health::FailureKind::Quota, attempt: 1, at_ms: at });
            self.failure_kind = Some(super::health::FailureKind::Quota);
            // A backoff's next try stays one: only a known reset is said as the limit's.
            self.quota_known = st.block.known;
            self.quota_since_ms = Some(st.since_ms);
            self.status = Status::Error;
        }
    }

    /// A failed turn tells again what it was told once.
    pub(super) fn turn_failed_note(&mut self) {
        match self.turn_note.take() {
            Some(TurnNote::Handover) => {
                if let Some(st) = self.standin.as_mut() {
                    st.handed_over = false;
                }
            }
            Some(TurnNote::Return(text)) => self.standin_return = Some(text),
            None => {}
        }
    }
}

/// `자식 qa-2는 Claude로 만들었어요 (Codex 한도 동안)`
pub(super) fn child_line(child: &str, on: Runtime, own: Runtime) -> String {
    format!("자식 {child}{} {}로 만들었어요 ({} 한도 동안)", topic_particle(child), on.label(), own.label())
}

// The API's routes call these (quota-routing spec 5.3).
impl AgentRuntime {
    /// The user's `[Claude로 대신하기]` (an agent's activity band): the CLI it started on. `Ok(None)`:
    /// a backend started it on a CLI this version doesn't know (or didn't say which). `Err`: the
    /// line screens show (why nothing may stand in, or "한도로 기다리는 중이 아니에요").
    pub fn standin_on(&self, id: u64) -> Result<Option<Runtime>, String> {
        if let Some(b) = &self.remote {
            let v = b
                .post_result(&format!("/node/{id}/standin"), serde_json::json!({ "on": true }))
                .map_err(remote_line)?;
            return standin_on_answer(&v);
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut s = self.lock();
        if let Some(n) = s.nodes.get_mut(&id) {
            n.standin_declined = None;
        }
        let result = s.try_standin(id, now_ms);
        drop(s);
        self.bump();
        result.map(Some)
    }

    /// `[대신하기 그만]`: from the next turn on, the agent runs on its own CLI again and waits for
    /// its limit. `Err` when it runs on no other CLI.
    pub fn standin_off(&self, id: u64) -> Result<(), String> {
        if let Some(b) = &self.remote {
            return b
                .post_result(&format!("/node/{id}/standin"), serde_json::json!({ "on": false }))
                .map(drop)
                .map_err(remote_line);
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut s = self.lock();
        if !s.nodes.get(&id).is_some_and(|n| n.standin.is_some()) {
            return Err("대신 실행 중이 아니에요".into());
        }
        s.end_standin(id, End::Stopped, now_ms);
        drop(s);
        self.bump();
        Ok(())
    }

    /// The inbox item's button: every agent of this graph that `key` holds back. Returns how many
    /// started, and how many may not (they wait).
    pub fn standin_block(&self, key: super::BlockKey) -> (usize, usize) {
        if self.remote.is_some() {
            return (0, 0);
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut s = self.lock();
        let held: Vec<u64> =
            super::held_agents(&s, now_ms).into_iter().filter(|(k, _)| *k == key).map(|(_, id)| id).collect();
        let (mut started, mut left) = (0, 0);
        for id in held {
            if let Some(n) = s.nodes.get_mut(&id) {
                n.standin_declined = None;
            }
            match s.try_standin(id, now_ms) {
                Ok(_) => started += 1,
                Err(_) => left += 1,
            }
        }
        drop(s);
        self.bump();
        (started, left)
    }
}

/// What `POST …/node/{id}/standin {"on": true}` answered (5.5: `{ ok, runtime }`): the CLI it
/// started on, `None` for one this version doesn't know or none named (it started all the same).
/// `Err` only when the answer says it didn't (`ok: false`); a refusal comes as a 409 before this.
pub(super) fn standin_on_answer(v: &serde_json::Value) -> Result<Option<Runtime>, String> {
    if v["ok"].as_bool() == Some(false) {
        let why = v["error"].as_str().map(str::trim).filter(|w| !w.is_empty());
        return Err(why.unwrap_or("대신 실행을 시작하지 못했어요").to_string());
    }
    Ok(serde_json::from_value(v["runtime"].clone()).ok())
}

fn remote_line(e: anyhow::Error) -> String {
    match e.downcast_ref::<crate::remote::RemoteApiError>() {
        Some(api) => api.message.clone(),
        None => format!("{e:#}"),
    }
}
