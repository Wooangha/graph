//! `지금 전하기` (docs/steer-spec.md): the user's words join the request a running agent works
//! on. Its current step is stopped and the same request goes on in a new turn with those words.
//!
//! [`steer_allowed`] is the one place that says whether an agent takes them now: the API answers
//! with it, and the screen adds only what the backend can't know (`editor/steer_ui.rs`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::types::{KillReason, LogMeta, ReplyItem};
use super::{
    AgentRuntime, InboxItem, LogKind, NodeState, Party, ReqId, Request, RequestStatus, State, Status, scheduler,
    waiting_inbox,
};
use crate::model::{Project, Runtime};

/// Why an agent doesn't take the words now (steer spec 3, the table). The API's 409 says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteerRefusal {
    /// No turn runs, or it works on no request.
    NotWorking,
    /// The turn is being stopped for another reason.
    Stopping,
    /// Another CLI stands in (or the last turn of a stopped stand-in run still runs).
    StandingIn,
    /// The message to pass on isn't the user's waiting message to this agent.
    NotWaiting,
    /// The message to pass on has started.
    Started,
}

impl SteerRefusal {
    pub fn text(self) -> &'static str {
        match self {
            Self::NotWorking => "지금 일하는 중이 아니에요",
            Self::Stopping => "작업을 멈추는 중이에요",
            Self::StandingIn => "대신 실행 중이라 지금 전할 수 없어요",
            Self::NotWaiting => "대기 중인 내 메시지만 전할 수 있어요",
            Self::Started => "이미 시작한 요청이에요",
        }
    }
}

impl std::fmt::Display for SteerRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

impl std::error::Error for SteerRefusal {}

/// What became of the words: `{"joined": N}` or `{"queued": M}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerOutcome {
    /// They joined this request; its next turn reads them.
    Joined(ReqId),
    /// The work had just ended: they wait as this request of the user's.
    Queued(ReqId),
}

/// Whether agent `id` takes the user's words now; with `request`, that waiting message's. A
/// request the running turn has answered already is still `Ok`: the words are queued then.
pub fn steer_allowed(
    id: u64,
    node: &NodeState,
    requests: &HashMap<ReqId, Request>,
    request: Option<ReqId>,
) -> Result<(), SteerRefusal> {
    if let Some(m) = request {
        let req = requests
            .get(&m)
            .filter(|r| r.open && r.to == id && r.from == Party::User)
            .ok_or(SteerRefusal::NotWaiting)?;
        if req.started_ms.is_some() {
            return Err(SteerRefusal::Started);
        }
        if !waiting_inbox(node, requests).contains(&InboxItem::Request(m)) {
            return Err(SteerRefusal::NotWaiting);
        }
    }
    if node.status != Status::Running || node.active.is_none() {
        return Err(SteerRefusal::NotWorking);
    }
    if node.kill_reason.is_some_and(|why| why != KillReason::Steer) {
        return Err(SteerRefusal::Stopping);
    }
    if node.standin.is_some() || node.turn_standin {
        return Err(SteerRefusal::StandingIn);
    }
    Ok(())
}

impl NodeState {
    /// Its step is being stopped to pass the user's words on (`덧붙인 말로 바꾸는 중…`).
    pub fn steering(&self) -> bool {
        self.status == Status::Running && self.kill_reason == Some(KillReason::Steer)
    }

    /// Its turn is being stopped for any other reason.
    pub fn stopping(&self) -> bool {
        self.status == Status::Running && self.kill_reason.is_some_and(|why| why != KillReason::Steer)
    }

    /// The running turn is a stand-in run's.
    pub fn turn_standin(&self) -> bool {
        self.turn_standin
    }
}

impl AgentRuntime {
    /// Passes `text` on to the running turn of `node`, or with `request` that waiting message of
    /// the user's (its own text counts then). `working_on` is the request the user saw it work
    /// on: when the agent isn't on it any more, the words are queued instead of joining another
    /// request, or being refused. A refusal is a [`SteerRefusal`].
    pub fn steer(
        &self,
        node: u64,
        text: String,
        request: Option<ReqId>,
        working_on: Option<ReqId>,
    ) -> anyhow::Result<SteerOutcome> {
        if let Some(b) = &self.remote {
            let mut body = serde_json::json!({ "text": text });
            if let Some(m) = request {
                body["request"] = m.into();
            }
            if let Some(n) = working_on {
                body["working_on"] = n.into();
            }
            return Ok(serde_json::from_value(b.post_result(&format!("/node/{node}/steer"), body)?)?);
        }
        let mut s = self.lock();
        let outcome = steer_locked(&mut s, node, text, request, working_on)?;
        drop(s);
        self.bump();
        Ok(outcome)
    }
}

/// What a stopped turn may not have read, so the next one gets it again before the user's words.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SteerAgain {
    /// The request's own text.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub request: bool,
    /// The replies the turn was given.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<ReplyItem>,
}

/// The user's words a node's next turn reads, as saved: any save made before a turn has read them
/// gives them once after a restart (steer spec 3, 7b).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedSteer {
    /// The request they joined.
    pub request: ReqId,
    pub notes: Vec<String>,
    pub again: SteerAgain,
}

/// Between the words of several notes, in a prompt and in a request made of them.
const NOTE_BREAK: &str = "\n\n---\n\n";

fn steer_locked(
    s: &mut State,
    id: u64,
    text: String,
    request: Option<ReqId>,
    working_on: Option<ReqId>,
) -> anyhow::Result<SteerOutcome> {
    let st = s.nodes.get(&id).ok_or(SteerRefusal::NotWorking)?;
    let active = st.active.filter(|_| st.status == Status::Running);
    let refused = steer_allowed(id, st, &s.requests, request).err();
    // The message to pass on must be a waiting one, whatever the agent does now.
    if let Some(why @ (SteerRefusal::NotWaiting | SteerRefusal::Started)) = refused {
        return Err(why.into());
    }
    let moved_on = working_on.is_some() && active != working_on;
    if !moved_on && let Some(why) = refused {
        return Err(why.into());
    }
    let joins = active.filter(|n| {
        // Words for another request still wait here: nothing may take their place.
        let free = st.steer_notes.is_empty() || st.steer_for == Some(*n);
        !moved_on && free && s.requests.get(n).is_some_and(|r| r.open)
    });
    let Some(joined) = joins else {
        // The work the user saw has ended: a message of its own, or the one that waits already.
        let queued = match request {
            Some(m) => m,
            None => super::user_message_locked(s, id, text)?.request_id,
        };
        return Ok(SteerOutcome::Queued(queued));
    };
    let mut meta =
        LogMeta { turn_id: Some(st.turn_seq + 1), turn_req: Some(joined), joined: true, ..LogMeta::default() };
    let words = match request {
        Some(m) => {
            let sent_time = take_waiting_message(s, id, m, joined);
            (meta.req_id, meta.sent_time) = (Some(m), Some(sent_time));
            s.requests[&m].content.clone()
        }
        None => text,
    };
    anyhow::ensure!(!words.trim().is_empty(), "메시지를 입력해 주세요");
    // Only this line: `turn_id` is the turn that goes on with the words, not the one that stops.
    s.log_with(id, LogKind::UserIn, words.clone(), meta);
    let n = s.nodes.get_mut(&id).expect("just checked");
    n.steer_notes.push(words.clone());
    n.steer_for = Some(joined);
    // One stop, however many words come while it goes on.
    if n.kill_reason.is_none() {
        match n.process.clone() {
            Some(process) => scheduler::kill_turn(n, &process, KillReason::Steer),
            None => scheduler::mark_killed_at(n, KillReason::Steer, std::time::Instant::now()),
        }
    }
    if let Some(req) = s.requests.get_mut(&joined) {
        req.added.push(words);
    }
    s.close_orphan_questions();
    s.refresh_status(id);
    Ok(SteerOutcome::Joined(joined))
}

/// Takes the user's waiting message `m` out of `id`'s queue and closes it as joined into
/// `joined`. Its log line goes too: the caller writes it anew. Returns when it was sent.
fn take_waiting_message(s: &mut State, id: u64, m: ReqId, joined: ReqId) -> String {
    let req = s.requests.get_mut(&m).expect("steer_allowed found it");
    req.open = false;
    req.pending = 0;
    req.status = RequestStatus::Cancelled;
    req.joined_into = Some(joined);
    req.finished_ms = Some(chrono::Local::now().timestamp_millis());
    let (content, sent_ms, sent_time) = (req.content.clone(), req.created_ms, req.created_at.clone());
    if let Some(parent) = req.parent.and_then(|p| s.requests.get_mut(&p)) {
        parent.pending = parent.pending.saturating_sub(1);
    }
    if let Some(n) = s.nodes.get_mut(&id) {
        n.inbox.retain(|item| *item != InboxItem::Request(m));
        n.drop_sent_message(m, &content, sent_ms);
    }
    sent_time
}

impl NodeState {
    /// Whether the CLI the running (or next) turn runs on has a session to go on with.
    fn has_session(&self) -> bool {
        self.standin.as_ref().map_or(self.first_turn_done, |st| st.session_id.is_some())
    }

    /// The running turn started a session and stopped for the user's words before the model
    /// answered anything: the session may not even hold the request, or exist. It starts over.
    pub(super) fn unread_first_step(&self) -> bool {
        self.steering() && self.turn_first && !self.turn_read
    }

    /// The running turn (or the one ending now, on `item`) works on the request the words joined.
    fn steer_turn(&self, active: Option<ReqId>) -> bool {
        active.is_some() && self.steer_for == active && !self.steer_notes.is_empty()
    }

    /// What the next turn is given again if the turn on `item`, which got `given` of the words,
    /// is cut off now.
    fn cut_off(&self, item: Option<&InboxItem>, given: usize) -> SteerAgain {
        // A stand-in's turn: what it read is not in the agent's own session.
        if self.turn_read && self.has_session() && !self.turn_standin {
            return SteerAgain::default();
        }
        if given > 0 {
            return SteerAgain { request: self.steer_again.request || self.turn_first, ..self.steer_again.clone() };
        }
        let replies = item.filter(|item| !item.is_notice()).map(InboxItem::replies).unwrap_or_default();
        SteerAgain { request: matches!(item, Some(InboxItem::Request(_))), replies }
    }

    /// How many of the `given` words need no other turn once the turn that got them is cut off,
    /// where `req` is the request it works on. A step the user cut off for more words has read
    /// them if the model answered anything; one a shutdown cuts off runs again with all of them.
    fn done_with(&self, given: usize, steered: bool, req: Option<&Request>) -> usize {
        let closed = req.is_none_or(|r| !r.open);
        let answered = req.is_some_and(|r| r.status == RequestStatus::Answered);
        let done = if steered { answered || (self.turn_read && self.has_session()) } else { closed };
        if done { given } else { 0 }
    }

    fn forget_notes(&mut self, count: usize) {
        self.steer_notes.drain(..count.min(self.steer_notes.len()));
        if self.steer_notes.is_empty() {
            self.steer_for = None;
            self.steer_again = SteerAgain::default();
        }
    }

    /// The words go with the work: `line` says so unless the running turn has them all. The number
    /// their log lines have stays theirs (steer spec 3, 7a).
    fn drop_steer(&mut self, line: impl FnOnce(ReqId) -> String) {
        let request = self.steer_for.unwrap_or_default();
        let unread = self.steer_notes.len() > self.steer_sent;
        self.steer_sent = 0;
        self.forget_notes(usize::MAX);
        if !unread {
            return;
        }
        self.push_log(LogKind::System, line(request));
        self.skip_turn_number();
    }

    /// No turn may take the number the log has for a turn that will not come. A running turn is
    /// known by its number: it goes up when that turn ends.
    fn skip_turn_number(&mut self) {
        if self.status == Status::Running {
            self.steer_skip = true;
        } else {
            self.turn_seq += 1;
        }
    }

    /// Stopped, archived or discarded.
    pub(super) fn drop_steer_stopped(&mut self) {
        self.drop_steer(|_| "중지해서 덧붙인 말은 전하지 못했어요".into());
    }
}

/// The user's words at the end of a turn, before anything is decided about its request: which
/// ones are read, and what goes again. Returns how many the turn was given that count as read
/// once its request is closed (see [`State::settle_steer`]).
pub(super) fn turn_ended(
    s: &mut State,
    id: u64,
    active: Option<ReqId>,
    item: Option<&InboxItem>,
    killed: Option<KillReason>,
    failed: bool,
) -> usize {
    let req = active.and_then(|r| s.requests.get(&r));
    let Some(n) = s.nodes.get_mut(&id) else { return 0 };
    if std::mem::take(&mut n.steer_skip) {
        n.turn_seq += 1;
    }
    let given = std::mem::take(&mut n.steer_sent);
    if !n.steer_turn(active) {
        return 0;
    }
    if killed.is_none() && !failed {
        n.forget_notes(given);
        return 0;
    }
    let steered = killed == Some(KillReason::Steer);
    let again = n.cut_off(item, given);
    let done = n.done_with(given, steered, req);
    n.steer_again = again;
    n.forget_notes(done);
    if steered && n.turn_first && !n.turn_read {
        n.session_id = None;
        n.claude_cost = None;
        n.first_turn_done = false;
    }
    if steered
        && !n.turn_read
        && let Some(notice) = item.filter(|item| item.is_notice())
    {
        // News the agent may not have read: a turn of its own, after the words.
        n.inbox.push_front(notice.clone());
    }
    given - done
}

impl State {
    /// The turn on open request `r` was stopped for the user's words: the same request goes on
    /// next. Nothing is answered.
    pub(super) fn go_on_steered(&mut self, id: u64, active: Option<ReqId>) {
        let Some(r) = active.filter(|r| self.requests.get(r).is_some_and(|q| q.open)) else { return };
        self.log(id, LogKind::System, "↪ 하던 단계를 멈추고 덧붙인 말로 이어서 해요");
        if let Some(n) = self.nodes.get_mut(&id) {
            n.inbox.push_front(InboxItem::Request(r));
        }
    }

    /// Settles the words that wait at `id`, which runs no turn. While their request is open it is
    /// first in line; once it is closed (answered, failed, timed out, cancelled) they become a new
    /// request of the user's, without the first `given`, which the turn that ended with it had.
    /// Returns whether anything changed.
    pub(super) fn settle_steer(&mut self, id: u64, given: usize) -> bool {
        let Some(n) = self.nodes.get_mut(&id).filter(|n| n.status != Status::Running) else { return false };
        let Some(r) = n.steer_for else { return false };
        if self.graph.node(id).is_none_or(|cfg| cfg.archived) {
            n.drop_steer_stopped();
            return true;
        }
        let item = InboxItem::Request(r);
        if self.requests.get(&r).is_some_and(|q| q.open) {
            if n.inbox.contains(&item) {
                return false;
            }
            n.inbox.push_front(item);
            return true;
        }
        n.forget_notes(given);
        if n.steer_notes.is_empty() {
            return true;
        }
        let (words, count) = (n.steer_notes.join(NOTE_BREAK), n.steer_notes.len());
        n.forget_notes(usize::MAX);
        n.skip_turn_number();
        n.inbox.retain(|i| *i != item);
        // The flag was that request's: nothing cut this one off.
        n.resumed = false;
        // They are the new request's now: sending the old one again must not give them twice.
        if let Some(req) = self.requests.get_mut(&r) {
            req.added.truncate(req.added.len().saturating_sub(count));
        }
        let new = super::new_user_request(self, id, words);
        if let Some(req) = self.requests.get_mut(&new) {
            req.words_logged = true;
        }
        if let Some(n) = self.nodes.get_mut(&id)
            && let Some(item) = n.inbox.pop_back()
        {
            n.inbox.push_front(item);
        }
        let line = format!("작업이 막 끝나서 덧붙인 말을 새 요청 #{new}으로 보냈어요");
        self.log_with(id, LogKind::System, line, LogMeta { req_id: Some(new), ..LogMeta::default() });
        true
    }

    /// A turn or budget cap ended the request the words joined: a new request would fail on the
    /// same cap (steer spec 3, 8).
    pub(super) fn drop_steer_capped(&mut self, id: u64) {
        let open = |r: &ReqId| self.requests.get(r).is_some_and(|q| q.open);
        if let Some(n) = self.nodes.get_mut(&id)
            && n.steer_for.is_some_and(|r| !open(&r))
        {
            n.drop_steer(|r| format!("요청 #{r}가 한도로 끝나서 덧붙인 말은 전하지 못했어요"));
        }
    }

    /// The words of `n` as saved now. A turn that runs counts as cut off here.
    pub(super) fn saved_steer(&self, n: &NodeState) -> Option<SavedSteer> {
        let request = n.steer_for.filter(|_| !n.steer_notes.is_empty())?;
        if n.status != Status::Running || !n.steer_turn(n.active) {
            return Some(SavedSteer { request, notes: n.steer_notes.clone(), again: n.steer_again.clone() });
        }
        let done = n.done_with(n.steer_sent, n.steering(), self.requests.get(&request));
        let notes = n.steer_notes[done.min(n.steer_notes.len())..].to_vec();
        let again = n.cut_off(n.current.as_ref(), n.steer_sent);
        (!notes.is_empty()).then_some(SavedSteer { request, notes, again })
    }

    /// The work a restart runs again first: what the running turn is on. One that words joined
    /// goes on as that request, with them, instead of the replies it was given.
    pub(super) fn saved_running(&self, n: &NodeState) -> Vec<InboxItem> {
        let Some(current) = n.current.as_ref().filter(|_| n.status == Status::Running) else { return Vec::new() };
        let Some(r) = n.active.filter(|_| n.steer_turn(n.active)) else { return current.flat() };
        let mut work = vec![InboxItem::Request(r)];
        if current.is_notice() && !n.turn_read {
            work.extend(current.flat());
        }
        work
    }

    /// The message of a turn that goes on with request `r` and the words that joined it (steer
    /// spec 3, 6). `None` when none did.
    pub(super) fn steer_prompt(&mut self, id: u64, r: ReqId, nonce: &str) -> Option<String> {
        let n = self.nodes.get_mut(&id).filter(|n| n.steer_for == Some(r) && !n.steer_notes.is_empty())?;
        n.steer_sent = n.steer_notes.len();
        let (words, again, fresh) = (n.steer_notes.join(NOTE_BREAK), n.steer_again.clone(), !n.has_session());
        // Antigravity opens a new session by itself when it can't take the old one up (`acp.rs`),
        // which a killed step makes likelier: it always gets the request too.
        let may_forget = self.graph.node(id).is_some_and(|cfg| cfg.runtime == Runtime::Agy);
        let req = self.requests.get(&r)?;
        let sender = self.party_name(req.from);
        let mut prompt = String::new();
        if fresh || again.request || may_forget {
            prompt.push_str(&scheduler::request_text(req, &sender, nonce));
            prompt.push_str("\n\n");
        }
        for reply in &again.replies {
            prompt.push_str(&scheduler::reply_text(self, reply, Some(r), nonce));
        }
        let (from, to) = match req.from {
            Party::User => (String::new(), String::new()),
            _ => (format!(" from {sender}"), format!(" Your answer still goes to {sender}.")),
        };
        let kept = if fresh {
            "What it did in your folder is still there"
        } else {
            "Your session and the work you did so far are kept"
        };
        prompt.push_str(&format!(
            "[The user added this while you were working on request #{r}{from} · #{nonce}]\n\
             Your previous step was stopped so you could read it. {kept}; check the state of anything you were in the middle of.\n\
             Take this into account and continue request #{r}. When it is done and nothing you sent for it is still open, answer it as usual.{to}\n\n\
             {words}\n\
             --- end #{nonce}"
        ));
        if let Some(open) = scheduler::still_open_text(self, r) {
            prompt.push_str(&format!("\n\n{open}"));
        }
        Some(prompt)
    }
}

/// Puts the saved words back after `project`'s queues: their request runs first and tells its
/// agent the app was restarted, or they become a new request if it is closed.
pub(super) fn restore(s: &mut State, project: &Project) {
    let mut ids: Vec<u64> = project.steer.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        let SavedSteer { request, notes, again } = project.steer[&id].clone();
        let open = s.requests.get_mut(&request).filter(|r| r.open).map(|r| {
            r.started_ms.get_or_insert(r.created_ms);
        });
        let Some(n) = s.nodes.get_mut(&id).filter(|_| !notes.is_empty()) else { continue };
        (n.steer_for, n.steer_notes, n.steer_again) = (Some(request), notes, again);
        // The turn their lines are for has not begun, unless the log has more of it.
        let last = n.turn_seq;
        if last > 0 && n.log.iter().filter(|e| e.turn_id == Some(last)).all(|e| e.joined) {
            n.turn_seq -= 1;
        }
        if open.is_some() {
            n.inbox.retain(|item| *item != InboxItem::Request(request));
            n.inbox.push_front(InboxItem::Request(request));
            n.resumed = true;
        }
        s.settle_steer(id, 0);
    }
}
