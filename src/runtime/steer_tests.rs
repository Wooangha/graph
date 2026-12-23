//! `지금 전하기`, the engine (docs/steer-spec.md 6: S1–S4b and the `steer_allowed` part of S5).
//! Turns are driven by hand; no CLI runs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::resume_tests::restarted;
use super::scheduler::{Ev, TurnJob, TurnOutcome, finish_turn_locked_at};
use super::standin::{Readiness, ReadySource};
use super::types::KillReason;
use super::{
    AgentRuntime, BlockKey, InboxItem, JoinedMessages, LogEntry, LogKind, ReqId, Request, RequestStatus, RuntimeBlocks,
    Status, SteerOutcome, SteerRefusal, UserAnswer, steer_allowed,
};
use crate::model::{Graph, LongBlock, Runtime};
use crate::quota::{QuotaScope, QuotaWindow};

const GO_ON: &str = "↪ 하던 단계를 멈추고 덧붙인 말로 이어서 해요";
const NOT_TOLD: &str = "중지해서 덧붙인 말은 전하지 못했어요";
const RESUMED: &str = "[resumed] The app was shut down";

/// lead can send to dev, dev to qa.
struct T {
    rt: AgentRuntime,
    blocks: Arc<RuntimeBlocks>,
    lead: u64,
    dev: u64,
    qa: u64,
    now: i64,
}

fn team() -> T {
    team_with(|_, _| {})
}

fn team_with(change: impl FnOnce(&mut Graph, u64)) -> T {
    let mut g = Graph::default();
    let mut agent = |name: &str, runtime| {
        let id = g.add_agent(runtime, 0., 0.);
        let n = g.node_mut(id).unwrap();
        n.name = name.into();
        n.timeout_min = 10_000;
        n.max_turn_wall_min = 10_000;
        id
    };
    let lead = agent("lead", Runtime::ClaudeCli);
    let dev = agent("dev", Runtime::CodexCli);
    let qa = agent("qa", Runtime::ClaudeCli);
    g.add_edge(lead, dev).unwrap();
    g.add_edge(dev, qa).unwrap();
    change(&mut g, dev);
    let blocks = Arc::<RuntimeBlocks>::default();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "g");
    rt.sync_graph(&g);
    T { rt, blocks, lead, dev, qa, now: crate::quota::now_secs() }
}

impl T {
    fn send(&self, text: &str) -> ReqId {
        self.rt.user_message(self.dev, text.into()).unwrap().request_id
    }

    fn turn_of(&self, node: u64) -> TurnJob {
        let mut jobs = self.rt.collect_tick_at(self.now);
        assert_eq!(jobs.iter().map(|j| j.node.id).collect::<Vec<_>>(), [node], "one turn");
        jobs.remove(0)
    }

    fn turn(&self) -> TurnJob {
        self.turn_of(self.dev)
    }

    fn events(&self, job: &TurnJob, events: Vec<Ev>) -> bool {
        let mut out = TurnOutcome::default();
        self.rt.apply_turn_events(job.node.id, job.turn_seq, events, &mut out, &mut Instant::now())
    }

    /// The CLI gives its session and the model says something.
    fn works(&self, job: &TurnJob) {
        self.events(job, vec![Ev::Session("s1".into()), Ev::Text("reading".into())]);
    }

    /// A turn of dev's on a new request, at work in session s1.
    fn working(&self) -> (ReqId, TurnJob) {
        let r = self.send("the task");
        let job = self.turn();
        self.works(&job);
        (r, job)
    }

    fn end(&self, job: &TurnJob, out: TurnOutcome) {
        assert!(finish_turn_locked_at(&mut self.rt.lock(), job.node.id, job.turn_seq, out, self.now));
    }

    fn done(&self, job: &TurnJob, text: &str) {
        self.end(job, TurnOutcome { final_text: text.into(), ..Default::default() });
    }

    fn fails(&self, job: &TurnJob, why: &str) {
        self.end(job, TurnOutcome { error: Some(why.into()), ..Default::default() });
    }

    /// The killed CLI exits.
    fn stops(&self, job: &TurnJob) {
        self.fails(job, "killed");
    }

    fn steer(&self, text: &str) -> SteerOutcome {
        self.rt.steer(self.dev, text.into(), None, None).unwrap()
    }

    fn pass_on(&self, m: ReqId) -> anyhow::Result<SteerOutcome> {
        self.rt.steer(self.dev, String::new(), Some(m), None)
    }

    fn reopened(&self) -> T {
        let rt = restarted(&self.rt);
        rt.share_blocks(self.blocks.clone(), "g");
        T { rt, blocks: self.blocks.clone(), ..*self }
    }

    fn log(&self) -> Vec<LogEntry> {
        self.rt.lock().nodes[&self.dev].log.clone()
    }

    fn lines(&self, text: &str) -> usize {
        self.log().iter().filter(|e| e.text == text).count()
    }

    fn joined_line(&self, text: &str) -> LogEntry {
        let mut found: Vec<_> =
            self.log().into_iter().filter(|e| e.kind == LogKind::UserIn && e.text == text).collect();
        assert_eq!(found.len(), 1, "{text:?} is in the log once");
        assert!(found[0].joined);
        found.remove(0)
    }

    fn req(&self, id: ReqId) -> Request {
        self.rt.lock().requests[&id].clone()
    }

    fn inbox(&self) -> Vec<InboxItem> {
        self.rt.lock().nodes[&self.dev].inbox.iter().cloned().collect()
    }

    fn no_words_left(&self) {
        let s = self.rt.lock();
        let n = &s.nodes[&self.dev];
        assert!(n.steer_notes.is_empty() && n.steer_for.is_none() && n.steer_again == Default::default());
    }

    /// The request the words became, first in line, and the line that says so.
    fn became_request(&self, words: &str) -> ReqId {
        let Some(InboxItem::Request(new)) = self.inbox().first().cloned() else { panic!("nothing queued") };
        assert_eq!(self.req(new).content, words);
        assert!(self.req(new).open && self.req(new).from == super::Party::User);
        assert_eq!(self.lines(&format!("작업이 막 끝나서 덧붙인 말을 새 요청 #{new}으로 보냈어요")), 1);
        self.no_words_left();
        new
    }
}

fn count(text: &str, part: &str) -> usize {
    text.matches(part).count()
}

fn refusal(result: anyhow::Result<SteerOutcome>) -> SteerRefusal {
    *result.unwrap_err().downcast_ref::<SteerRefusal>().expect("a refusal")
}

/// The words' block without its marker, which differs every turn.
fn plain(prompt: &str) -> String {
    let nonce = prompt.rsplit("--- end #").find_map(|p| p.get(..6)).unwrap();
    prompt.replace(nonce, "NONCE")
}

// ---- S1: the step stops, the same request goes on ----

#[test]
fn the_words_stop_the_step_and_the_same_request_goes_on_with_them_in_its_session() {
    let t = team();
    let (r, job) = t.working();
    let child = t.rt.tool_send(t.dev, "qa", "check").unwrap()["request_id"].as_u64().unwrap();
    let later = t.send("another task");
    assert_eq!(t.steer("look in docs"), SteerOutcome::Joined(r));
    {
        let s = t.rt.lock();
        let n = &s.nodes[&t.dev];
        assert!(n.steering() && !n.stopping() && n.killed_at.is_some());
        assert_eq!(n.kill_reason, Some(KillReason::Steer));
        assert!(!KillReason::Steer.sets_error());
    }
    let line = t.joined_line("look in docs");
    assert_eq!((line.req_id, line.turn_req, line.turn_id), (None, Some(r), Some(job.turn_seq + 1)));

    t.events(&job, vec![Ev::Draft("half a senten".into())]);
    t.stops(&job);
    assert_eq!(t.lines("half a senten"), 1, "what it was writing stays");
    let line = t.log().into_iter().find(|e| e.text == GO_ON).unwrap();
    assert_eq!((line.kind, line.turn_id, line.turn_req), (LogKind::System, Some(job.turn_seq), Some(r)));
    assert!(!t.log().iter().any(|e| e.kind == LogKind::Error || e.text.starts_with('■')));
    assert!(t.req(r).open && t.req(r).status == RequestStatus::Open && t.req(r).reply.is_none());
    assert!(t.req(child).open && t.req(r).pending == 1);
    assert_eq!(t.inbox(), [InboxItem::Request(r), InboxItem::Request(later)]);
    {
        let s = t.rt.lock();
        assert_eq!(s.nodes[&t.dev].status, Status::Waiting, "worked out again: it waits for qa");
        assert!(!super::waiting_inbox(&s.nodes[&t.dev], &s.requests).contains(&InboxItem::Request(r)));
    }

    let jobs = t.rt.collect_tick_at(t.now);
    let next = jobs.into_iter().find(|j| j.node.id == t.dev).expect("at once");
    assert_eq!((next.turn_seq, next.session.as_deref()), (job.turn_seq + 1, Some("s1")));
    assert_eq!(
        plain(&next.prompt),
        format!(
            "[The user added this while you were working on request #{r} · #NONCE]\n\
             Your previous step was stopped so you could read it. Your session and the work you did so far are kept; check the state of anything you were in the middle of.\n\
             Take this into account and continue request #{r}. When it is done and nothing you sent for it is still open, answer it as usual.\n\n\
             look in docs\n--- end #NONCE\n\n\
             Replies still pending for request {r}: 1 ({child}). You can't answer {r} until they arrive; do any other work, then end your turn."
        )
    );
    assert_eq!(t.lines("↻ 재시작 전에 하던 작업을 이어서 진행해요"), 0);
    // It read them: no later turn gets them again.
    t.done(&next, "waiting");
    t.no_words_left();
    assert!(t.req(r).open);
}

#[test]
fn without_a_session_the_request_goes_again_before_the_words() {
    let t = team();
    let dir = std::env::temp_dir().join(format!("wovi-steer-{}", super::new_token()));
    std::fs::create_dir_all(&dir).unwrap();
    let image = |name: &str| {
        std::fs::write(dir.join(name), "x").unwrap();
        format!("![{name}]({})", dir.join(name).display())
    };
    let r = t.send(&format!("the task\n\n{}", image("a.png")));
    let job = t.turn();
    t.steer(&format!("{} use this one", image("b.png")));
    // The session comes while the step is being stopped: not one to go on with.
    t.works(&job);
    t.stops(&job);
    let next = t.turn();
    assert!(next.first_turn && next.session.is_none());
    let (task, words) = (next.prompt.find("the task").unwrap(), next.prompt.find("use this one").unwrap());
    assert!(next.prompt.starts_with(&format!("[request {r} from user · #")) && task < words, "{}", next.prompt);
    assert!(!next.prompt.contains("Your session"), "{}", next.prompt);
    assert_eq!(next.image_paths(), [dir.join("a.png"), dir.join("b.png")], "attachments of both go along");
    std::fs::remove_dir_all(&dir).unwrap();
    t.works(&next);
    t.done(&next, "all done");
    assert_eq!(t.req(r).reply.as_deref(), Some("all done"));
    assert_eq!(t.log().iter().filter(|e| e.kind == LogKind::ReplyOut).count(), 1);
}

/// A session id alone doesn't say the model has read the request: the first turn starts over.
#[test]
fn a_first_step_that_answered_nothing_starts_a_new_session_with_the_whole_request() {
    let t = team();
    t.send("the task");
    let job = t.turn();
    t.events(&job, vec![Ev::Session("s1".into())]);
    t.steer("and docs");
    let again = t.reopened();
    t.stops(&job);
    for t in [&t, &again] {
        let next = t.turn();
        assert!(next.first_turn && next.session.is_none());
        assert!(next.prompt.contains("the task") && next.prompt.contains("and docs"), "{}", next.prompt);
    }
}

/// The same in a session that goes on: the text goes again, the session stays.
#[test]
fn a_step_stopped_before_the_model_answered_is_given_its_message_again() {
    let t = team();
    let (_, job) = t.working();
    t.done(&job, "ok");
    let r = t.send("second task");
    let job = t.turn();
    t.steer("alpha");
    t.stops(&job);
    // Stopped again at once: the request and the first words are still unread.
    let next = t.turn();
    assert_eq!(next.session.as_deref(), Some("s1"));
    assert!(next.prompt.starts_with(&format!("[request {r} from user · #")), "{}", next.prompt);
    t.steer("beta");
    t.stops(&next);
    let next = t.turn();
    assert_eq!(count(&next.prompt, "second task"), 1, "{}", next.prompt);
    assert!(next.prompt.contains("alpha\n\n---\n\nbeta\n--- end #"), "{}", next.prompt);
    // Now it reads them: only the third goes.
    t.works(&next);
    t.steer("three");
    t.stops(&next);
    let next = t.turn();
    assert!(next.prompt.starts_with("[The user added this"), "{}", next.prompt);
    assert!(!next.prompt.contains("alpha") && !next.prompt.contains("beta") && next.prompt.contains("\n\nthree\n"));
}

#[test]
fn another_agents_request_is_named_and_still_answered_to_it() {
    let t = team();
    t.rt.user_message(t.lead, "lead's task".into()).unwrap();
    let lead = t.turn_of(t.lead);
    let r = t.rt.tool_send(t.lead, "dev", "the part").unwrap()["request_id"].as_u64().unwrap();
    let job = t.turn();
    t.works(&job);
    t.steer("in French");
    t.stops(&job);
    let next = t.turn();
    assert!(
        next.prompt.starts_with(&format!("[The user added this while you were working on request #{r} from lead · #")),
        "{}",
        next.prompt
    );
    assert!(next.prompt.contains("answer it as usual. Your answer still goes to lead."));
    t.done(&next, "voilà");
    assert_eq!(t.req(r).reply.as_deref(), Some("voilà"));
    let replies: Vec<_> = t.rt.lock().nodes[&t.lead].inbox.iter().flat_map(InboxItem::replies).collect();
    assert_eq!(replies.iter().map(|r| r.content.as_str()).collect::<Vec<_>>(), ["voilà"]);
    t.done(&lead, "…");
}

// ---- S2: a waiting message ----

#[test]
fn a_waiting_message_joins_with_its_own_line_moved_and_is_never_answered() {
    let t = team();
    let (r, job) = t.working();
    let (m, other) = (t.send("use tabs"), t.send("later"));
    let sent = t.req(m).created_at;
    assert_eq!(t.pass_on(m).unwrap(), SteerOutcome::Joined(r));
    let closed = t.req(m);
    assert!(!closed.open && closed.reply.is_none() && closed.finished_ms.is_some());
    assert_eq!((closed.status, closed.joined_into, closed.pending), (RequestStatus::Cancelled, Some(r), 0));
    assert_eq!(t.inbox(), [InboxItem::Request(other)]);
    let line = t.joined_line("use tabs");
    assert_eq!((line.req_id, line.turn_req, line.turn_id), (Some(m), Some(r), Some(job.turn_seq + 1)));
    assert_eq!(line.sent_time.as_deref(), Some(sent.as_str()));
    assert_eq!(t.lines(&format!("요청 #{m} · 대기 취소")), 0);
    // Older entries of a log file go by the same rule.
    let mut whole = t.log();
    whole.insert(0, LogEntry { joined: false, seq: 0, ..line.clone() });
    super::drop_superseded(&mut whole);
    assert_eq!(whole.iter().filter(|e| e.text == "use tabs").count(), 1);

    t.stops(&job);
    for t in [t.reopened(), t] {
        t.joined_line("use tabs");
        let next = t.turn();
        assert_eq!(next.turn_seq, line.turn_id.unwrap(), "the line is the turn's that goes on");
        assert_eq!(count(&next.prompt, "use tabs"), 1);
        t.works(&next);
        t.done(&next, "done");
        assert_eq!(t.req(r).reply.as_deref(), Some("done"));
        assert!(t.turn().prompt.contains("later"));
        assert_eq!(t.req(m).status, RequestStatus::Cancelled);
    }
}

// ---- S3: races ----

#[test]
fn words_that_come_after_the_turn_are_a_new_request_and_answer_no_question() {
    let t = team();
    let (r, job) = t.working();
    let q = t.rt.tool_ask(t.dev, &json!({ "to": "user", "question": "which?" })).unwrap()["question_id"].as_u64();
    let q = q.or_else(|| t.rt.lock().requests.values().find(|r| r.is_user_question()).map(|r| r.id)).unwrap();
    let waiting = t.send("queued before");
    t.done(&job, "asked");
    let by = |request, on| t.rt.steer(t.dev, "words".into(), request, on);
    // Without the request the user saw, there is nothing to join.
    assert_eq!(refusal(by(None, None)), SteerRefusal::NotWorking);
    // The message waits already: it stays as it is.
    assert_eq!(by(Some(waiting), Some(r)).unwrap(), SteerOutcome::Queued(waiting));
    assert_eq!(t.inbox(), [InboxItem::Request(waiting)]);
    let SteerOutcome::Queued(new) = by(None, Some(r)).unwrap() else { panic!("queued") };
    assert_eq!(t.req(new).content, "words");
    assert!(t.req(q).open, "not an answer");
    // It works on another request now: neither joins it nor stops it.
    let next = t.turn();
    t.works(&next);
    let SteerOutcome::Queued(more) = by(None, Some(r)).unwrap() else { panic!("queued") };
    assert_eq!(refusal(by(Some(waiting), Some(r))), SteerRefusal::Started);
    assert_eq!(by(Some(new), Some(r)).unwrap(), SteerOutcome::Queued(new));
    assert!(t.rt.lock().nodes[&t.dev].kill_reason.is_none());
    assert_eq!(t.inbox(), [InboxItem::Request(new), InboxItem::Request(more)]);
    // One it does work on, named, is joined.
    assert_eq!(by(None, Some(waiting)).unwrap(), SteerOutcome::Joined(waiting));
    t.no_question_answered(q);
}

impl T {
    fn no_question_answered(&self, q: ReqId) {
        assert!(self.req(q).open && self.req(q).ask.unwrap().outcome.is_none());
    }
}

/// `joined`, and then the turn answers its request before the stop reaches it.
#[test]
fn words_that_joined_a_request_that_just_ended_become_a_new_request_at_the_front() {
    let t = team();
    let (r, job) = t.working();
    let (m, other) = (t.send("use tabs"), t.send("later"));
    t.steer("in docs");
    t.pass_on(m).unwrap();
    t.rt.tool_reply(t.dev, r, "answer").unwrap();
    t.done(&job, "bye");
    assert_eq!(t.req(r).reply.as_deref(), Some("answer"));
    assert_eq!(t.lines(GO_ON), 0);
    let new = t.became_request("in docs\n\n---\n\nuse tabs");
    assert_eq!(t.inbox(), [InboxItem::Request(new), InboxItem::Request(other)]);
    assert!(!t.req(m).open && t.req(m).joined_into == Some(r), "M stays closed");
    let next = t.turn();
    assert!(next.prompt.starts_with(&format!("[request {new} from user · #")), "{}", next.prompt);
    assert!(!next.prompt.contains("[resumed]") && !next.prompt.contains("The user added this"));
    // The lines are there once, where they were written, of a turn that never came.
    for text in ["in docs", "use tabs"] {
        assert!(t.joined_line(text).turn_id.unwrap() < next.turn_seq);
    }
    assert!(!t.log().iter().any(|e| e.kind == LogKind::UserIn && e.req_id == Some(new)));
    t.works(&next);
    t.done(&next, "tabs it is");
    assert_eq!(t.req(new).reply.as_deref(), Some("tabs it is"));
    assert!(t.turn().prompt.contains("later"));
}

/// The turn that goes on answers with the first words before any of its output is seen, and more
/// words come: only those are left to do, also after a restart.
#[test]
fn words_the_answer_took_into_account_are_not_sent_again() {
    let t = team();
    let (r, job) = t.working();
    t.steer("alpha");
    t.stops(&job);
    let next = t.turn();
    assert_eq!(t.steer("beta"), SteerOutcome::Joined(r));
    t.rt.tool_reply(t.dev, r, "answer").unwrap();
    let again = t.reopened();
    t.stops(&next);
    for t in [&t, &again] {
        t.became_request("beta");
    }
}

/// The new request can be edited and cancelled like any waiting one.
#[test]
fn a_request_made_of_the_words_has_a_line_of_its_own_once_edited() {
    let t = team();
    let (r, job) = t.working();
    t.steer("in docs");
    t.rt.tool_reply(t.dev, r, "answer").unwrap();
    t.done(&job, "");
    let new = t.became_request("in docs");
    t.rt.edit_queued(new, "in src".into()).unwrap();
    t.joined_line("in docs");
    t.rt.cancel_queued(new).unwrap();
    let edited: Vec<_> = t.log().into_iter().filter(|e| e.text == "in src").collect();
    assert_eq!(edited.iter().map(|e| (e.req_id, e.joined)).collect::<Vec<_>>(), [(Some(new), false)]);
}

/// Its request closes for another reason while the step stops, or before the next turn.
#[test]
fn words_outlive_a_request_that_is_cancelled_or_expires() {
    for before_the_turn_ends in [true, false] {
        let t = team();
        t.rt.user_message(t.lead, "lead's task".into()).unwrap();
        let _lead = t.turn_of(t.lead);
        let r = t.rt.tool_send(t.lead, "dev", "the part").unwrap()["request_id"].as_u64().unwrap();
        let job = t.turn();
        t.works(&job);
        t.steer("in docs");
        if !before_the_turn_ends {
            t.stops(&job);
            assert_eq!(t.inbox(), [InboxItem::Request(r)]);
        }
        super::interrupt_request(t.rt.lock().requests.get_mut(&r).unwrap(), 1);
        if before_the_turn_ends {
            t.stops(&job);
        }
        let next = t.turn();
        assert!(next.prompt.contains("\nin docs\n") && !next.prompt.contains(&format!("request {r}")));
        assert_eq!(t.lines(&format!("req {r}은(는) 이미 닫혔거나 없어서 건너뛰었어요")), 0);
        t.no_words_left();
    }
}

/// The agent has answered and is only wrapping up: its turn isn't cut off.
#[test]
fn an_answered_request_is_not_joined_and_its_turn_goes_on() {
    let t = team();
    let (r, job) = t.working();
    t.rt.tool_reply(t.dev, r, "answer").unwrap();
    for on in [None, Some(r)] {
        let out = t.rt.steer(t.dev, "words".into(), None, on).unwrap();
        assert!(matches!(out, SteerOutcome::Queued(new) if t.req(new).content == "words"), "{out:?}");
    }
    let m = t.send("waits");
    assert_eq!(t.pass_on(m).unwrap(), SteerOutcome::Queued(m));
    assert!(t.req(m).open && t.req(m).joined_into.is_none());
    assert!(t.rt.lock().nodes[&t.dev].kill_reason.is_none());
    t.no_words_left();
    t.done(&job, "bye");
    assert_eq!(t.inbox().len(), 3);
}

/// The CLI doesn't exit: the turn ends after the grace, and what it says later is ignored.
#[test]
fn a_cli_that_doesnt_exit_is_left_behind() {
    let t = team();
    let (r, job) = t.working();
    t.steer("in docs");
    let soon = Instant::now() + Duration::from_secs(1);
    assert!(t.rt.collect_tick_with(soon, t.now).is_empty());
    assert!(t.rt.lock().nodes[&t.dev].steering());
    let late = Instant::now() + Duration::from_secs(60);
    let ended = t.rt.collect_tick_with(late, t.now);
    let next = ended.into_iter().chain(t.rt.collect_tick_with(late, t.now)).next().unwrap();
    assert!(next.prompt.contains("in docs"));
    assert!(!t.events(&job, vec![Ev::Session("old".into()), Ev::Text("late".into())]));
    t.rt.finish_turn(t.dev, job.turn_seq, TurnOutcome { final_text: "late".into(), ..Default::default() });
    let s = t.rt.lock();
    let n = &s.nodes[&t.dev];
    assert_eq!((n.active, n.steer_notes.len(), n.steer_sent), (Some(r), 1, 1));
    assert!(s.requests[&r].open && !n.turn_read);
    assert_eq!(n.session_id.as_deref(), Some("s1"));
}

// ---- S3a: what a stopped turn leaves ----

#[test]
fn notices_and_what_changed_are_told_again_after_the_stop() {
    let t = team();
    let (_, job) = t.working();
    t.done(&job, "ok");
    t.send("second");
    {
        let mut s = t.rt.lock();
        s.add_notice(t.qa, t.dev, "tests are red", None);
        s.graph.node_mut(t.dev).unwrap().system_prompt = "Be brief.".into();
        s.graph.node_mut(t.qa).unwrap().description = "checks everything".into();
    }
    let told = |job: &TurnJob| {
        assert!(job.prompt.contains("tests are red") && job.prompt.contains("checks everything"), "{}", job.prompt);
        assert!(job.setup_note.as_ref().unwrap().contains("Be brief."));
    };
    let job = t.turn();
    told(&job);
    t.works(&job);
    t.steer("in docs");
    t.stops(&job);
    let job = t.turn();
    told(&job);
    t.works(&job);
    t.done(&job, "ok");
    t.send("third");
    let job = t.turn();
    assert!(job.setup_note.is_none() && !job.prompt.contains("tests are red"));
}

#[test]
fn replies_a_stopped_turn_may_not_have_read_go_again_with_the_request() {
    let t = team();
    let (r, job) = t.working();
    let child = t.rt.tool_send(t.dev, "qa", "check").unwrap()["request_id"].as_u64().unwrap();
    t.done(&job, "waiting");
    let qa = t.turn_of(t.qa);
    t.done(&qa, "it is fine");
    // Its session is gone: the replies' turn starts a new one, and is stopped.
    t.rt.reset_session(t.dev);
    let job = t.turn();
    assert!(job.prompt.contains("it is fine"));
    t.steer("in docs");
    let again = t.reopened();
    t.stops(&job);
    for t in [&t, &again] {
        let next = t.turn();
        assert_eq!(t.rt.lock().nodes[&t.dev].active, Some(r));
        let at = |text: &str| next.prompt.find(text).unwrap_or_else(|| panic!("{text}: {}", next.prompt));
        assert!(at("the task") < at(&format!("[reply to your request {child}, from qa")));
        assert!(at("it is fine") < at("The user added this"));
        assert_eq!(count(&next.prompt, "it is fine"), 1);
        t.works(&next);
        t.done(&next, "all good");
        assert_eq!(t.req(r).reply.as_deref(), Some("all good"));
        assert!(t.rt.collect_tick_at(t.now).is_empty(), "the replies start no turn of their own");
    }
}

#[test]
fn a_cap_ends_the_request_and_makes_no_new_one_of_the_words() {
    let t = team_with(|g, dev| g.node_mut(dev).unwrap().max_turns = 1);
    let (r, job) = t.working();
    t.steer("in docs");
    t.stops(&job);
    let requests = t.rt.lock().requests.len();
    assert!(t.rt.collect_tick_at(t.now).is_empty() && t.rt.collect_tick_at(t.now).is_empty());
    assert_eq!(t.req(r).status, RequestStatus::Error);
    assert_eq!(t.rt.lock().requests.len(), requests);
    assert_eq!(t.lines(&format!("요청 #{r}가 한도로 끝나서 덧붙인 말은 전하지 못했어요")), 1);
    assert!(t.inbox().is_empty());
    t.no_words_left();
}

// ---- S4, S4a, S4b ----

#[test]
fn words_sent_one_after_another_make_one_stop_and_go_together_in_order() {
    let t = team();
    let (r, job) = t.working();
    t.steer("first");
    let killed_at = t.rt.lock().nodes[&t.dev].killed_at;
    let m = t.send("second");
    assert_eq!(t.pass_on(m).unwrap(), SteerOutcome::Joined(r));
    t.steer("third");
    assert_eq!(t.rt.lock().nodes[&t.dev].killed_at, killed_at);
    t.stops(&job);
    assert_eq!(t.lines(GO_ON), 1);
    let next = t.turn();
    assert!(next.prompt.contains("first\n\n---\n\nsecond\n\n---\n\nthird\n--- end #"), "{}", next.prompt);
    for text in ["first", "second", "third"] {
        assert_eq!(t.joined_line(text).turn_id, Some(next.turn_seq));
    }
}

/// Saved at any point, the words go exactly once after the app is opened again.
#[test]
fn a_restart_at_any_point_gives_the_words_once() {
    for point in ["stopping", "suspended", "suspended and ended", "stopped", "going on", "read"] {
        let t = team();
        let (r, job) = t.working();
        t.send("later");
        t.steer("in docs");
        match point {
            "suspended" => t.rt.suspend(),
            "suspended and ended" => {
                t.rt.suspend();
                t.stops(&job);
            }
            "stopped" => t.stops(&job),
            "going on" => {
                t.stops(&job);
                t.turn();
            }
            "read" => {
                t.stops(&job);
                t.works(&t.turn());
            }
            _ => {}
        }
        let t = t.reopened().reopened();
        let next = t.turn();
        assert!(next.prompt.starts_with(RESUMED), "{point}: {}", next.prompt);
        assert!(next.prompt.contains("\n\n[The user added this while you were working"), "{point}");
        assert_eq!((count(&next.prompt, "in docs"), count(&next.prompt, "the task")), (1, 0), "{point}");
        assert_eq!(next.session.as_deref(), Some("s1"));
        if point != "read" {
            assert_eq!(t.joined_line("in docs").turn_id, Some(next.turn_seq), "{point}");
        }
        t.works(&next);
        t.done(&next, "done");
        assert_eq!(t.req(r).reply.as_deref(), Some("done"), "{point}");
        // Neither the words nor the request run again.
        let t = t.reopened();
        assert!(t.turn().prompt.contains("later"), "{point}");
        assert!(t.inbox().is_empty(), "{point}");
    }
}

/// Answered, and saved before its turn ended: only words no turn was given are left to do.
#[test]
fn a_restart_after_the_answer_doesnt_run_what_was_read() {
    let t = team();
    let (r, job) = t.working();
    t.steer("one");
    t.stops(&job);
    let next = t.turn();
    t.works(&next);
    t.rt.tool_reply(t.dev, r, "answer").unwrap();
    let again = t.reopened();
    assert!(again.rt.collect_tick_at(t.now).is_empty(), "nothing is left");
    again.no_words_left();

    let t = team();
    let (r, _job) = t.working();
    t.steer("one");
    t.rt.tool_reply(t.dev, r, "answer").unwrap();
    let again = t.reopened();
    again.became_request("one");
    let next = again.turn();
    assert!(!next.prompt.contains("[resumed]"), "{}", next.prompt);
    assert!(again.joined_line("one").turn_id.unwrap() < next.turn_seq);
}

#[test]
fn with_auto_continue_off_the_words_wait_for_the_user_and_can_be_dropped() {
    let t = team();
    let (r, _job) = t.working();
    t.steer("in docs");
    t.rt.suspend();
    let paused = || {
        let t = t.reopened();
        t.rt.lock().paused = true;
        assert!(t.rt.collect_tick_at(t.now).is_empty());
        t
    };
    let go_on = paused();
    go_on.rt.continue_paused();
    let next = go_on.turn();
    assert!(next.prompt.starts_with(RESUMED) && next.prompt.contains("in docs"));

    let dropped = paused();
    dropped.rt.discard_paused();
    assert_eq!(dropped.lines(NOT_TOLD), 1);
    assert!(!dropped.req(r).open);
    dropped.no_words_left();
    dropped.send("new");
    let next = dropped.turn();
    assert!(!next.prompt.contains("in docs") && dropped.joined_line("in docs").turn_id.unwrap() < next.turn_seq);
}

/// A save from before (or one without words) has nothing new in it and opens.
#[test]
fn a_save_without_words_is_as_before() {
    let t = team();
    t.working();
    let graph = t.rt.lock().graph.clone();
    let saved = serde_json::to_value(t.rt.snapshot(&graph)).unwrap();
    assert!(saved.get("steer").is_none());
    assert!(!saved.to_string().contains("words_logged") && !saved.to_string().contains("joined"));
    let again = AgentRuntime::inert();
    again.resume_project(&serde_json::from_value(saved).unwrap(), true);
    let prompt = again.collect_tick_at(t.now).remove(0).prompt;
    assert!(prompt.starts_with(RESUMED) && prompt.contains("the task") && !prompt.contains("The user added"));
}

#[test]
fn a_stop_takes_the_words_along_and_no_turn_takes_their_number() {
    type Stop = fn(&T);
    let stops: [(&str, Stop); 3] = [
        ("stop", |t| t.rt.stop_node(t.dev)),
        ("stop all", |t| t.rt.stop_all()),
        ("archive", |t| t.rt.set_archived(t.dev, true)),
    ];
    for (name, stop) in stops {
        for still_stopping in [true, false] {
            let t = team();
            let (r, job) = t.working();
            t.steer("in docs");
            if !still_stopping {
                t.stops(&job);
            }
            stop(&t);
            t.no_words_left();
            assert_eq!(t.lines(NOT_TOLD), 1, "{name}");
            // Saved now, nothing comes back.
            assert!(t.reopened().rt.collect_tick_at(t.now).is_empty(), "{name}");
            if still_stopping {
                assert_eq!(refusal(t.rt.steer(t.dev, "more".into(), None, Some(r))), SteerRefusal::Stopping);
                t.stops(&job);
            }
            assert!(!t.req(r).open && t.rt.collect_tick_at(t.now).is_empty(), "{name}");
            assert_eq!(t.lines(GO_ON), usize::from(!still_stopping));
            t.rt.set_archived(t.dev, false);
            t.send("new");
            let next = t.turn();
            assert!(!next.prompt.contains("in docs"));
            assert_eq!(next.turn_seq, t.joined_line("in docs").turn_id.unwrap() + 1, "{name}");
            assert_eq!(t.lines(NOT_TOLD), 1, "{name}");
        }
    }
}

/// Archived by a graph an app sent, which stops no turn.
#[test]
fn words_for_an_agent_archived_meanwhile_go_with_its_request() {
    let t = team();
    let (r, job) = t.working();
    // Its request still waits for qa: only its own place in the queue closes it.
    t.rt.tool_send(t.dev, "qa", "check").unwrap();
    t.rt.lock().nodes.get_mut(&t.qa).unwrap().inbox.clear();
    t.steer("in docs");
    let mut graph = t.rt.lock().graph.clone();
    graph.node_mut(t.dev).unwrap().archived = true;
    t.rt.sync_graph(&graph);
    t.stops(&job);
    assert!(t.rt.collect_tick_at(t.now).is_empty() && t.rt.collect_tick_at(t.now).is_empty());
    assert!(!t.req(r).open && t.inbox().is_empty());
    assert_eq!(t.lines(NOT_TOLD), 1);
    t.no_words_left();
}

/// A stop of the turn that has the words is an ordinary stop.
#[test]
fn a_stop_of_the_turn_that_goes_on_says_nothing_about_the_words() {
    let t = team();
    let (r, job) = t.working();
    t.steer("in docs");
    t.stops(&job);
    let next = t.turn();
    t.rt.stop_node(t.dev);
    t.stops(&next);
    assert_eq!(t.lines(NOT_TOLD), 0);
    assert!(!t.req(r).open);
    t.send("new");
    assert_eq!(t.turn().turn_seq, next.turn_seq + 1);
}

/// The time limits of the turn neither add a second stop nor change why it stops.
#[test]
fn a_timeout_while_stopping_changes_nothing() {
    let t = team();
    let (r, _job) = t.working();
    t.steer("in docs");
    let mut s = t.rt.lock();
    let late = Instant::now() + Duration::from_secs(3600);
    assert!(!super::scheduler::enforce_timeout_at(&mut s, t.dev, 1, late));
    assert!(!super::scheduler::enforce_wall_clock_at(&mut s, t.dev, 1, late));
    assert!(s.nodes[&t.dev].steering() && s.requests[&r].open);
}

/// The turn that has the words fails for good or times out: they were given, and end with it.
#[test]
fn words_of_a_turn_that_failed_for_good_make_no_request() {
    for timeout in [true, false] {
        let t = team();
        let (r, job) = t.working();
        t.steer("in docs");
        t.stops(&job);
        let next = t.turn();
        if timeout {
            let now = Instant::now();
            super::scheduler::mark_killed_at(t.rt.lock().nodes.get_mut(&t.dev).unwrap(), KillReason::Timeout, now);
        }
        t.fails(&next, "it broke");
        assert_eq!(t.req(r).status, RequestStatus::Error);
        t.no_words_left();
        assert!(t.rt.collect_tick_at(t.now).is_empty());
        // `다시 보내기` takes them along, also after a restart.
        for t in [&t, &t.reopened()] {
            let again = t.rt.retry_request(r).unwrap().request_id;
            let first = t.req(r).content;
            assert_eq!(t.req(again).content, format!("{first}\n\n작업 중에 덧붙인 말:\nin docs"));
        }
    }
}

/// Spec 4: the timeline finds the words of a passed on message in the request they joined, also
/// after a restart, next to words typed right in.
#[test]
fn a_message_passed_on_shows_inside_the_request_it_joined() {
    let t = team();
    let (r, job) = t.working();
    let (first, second) = (t.send("use tabs"), t.send("use tabs"));
    t.steer("look in docs");
    t.pass_on(second).unwrap();
    t.pass_on(first).unwrap();
    t.stops(&job);
    for t in [&t, &t.reopened()] {
        let s = t.rt.lock();
        let joined = JoinedMessages::of(s.requests.values());
        assert_eq!((joined.shown_in(first), joined.shown_in(second), joined.len()), (Some(r), Some(r), 2));
        let mut from = joined.added_from(&s.requests[&r]);
        assert_eq!(from.remove(0), None);
        from.sort_unstable();
        assert_eq!(from, [Some(first), Some(second)]);
    }
}

/// Spec 4: clearing the finished requests leaves a message that joined one still being worked on,
/// and takes both once that one is closed.
#[test]
fn clearing_finished_requests_keeps_a_message_inside_an_open_one() {
    let t = team();
    let (r, job) = t.working();
    let m = t.send("use tabs");
    t.pass_on(m).unwrap();
    t.stops(&job);
    let next = t.turn();
    let before = t.req(m);
    t.rt.clear_completed_requests();
    assert!(t.req(r).open);
    assert_eq!((t.req(m).content, t.req(m).created_at), (before.content, before.created_at));
    {
        let s = t.rt.lock();
        let joined = JoinedMessages::of(s.requests.values());
        assert_eq!((joined.shown_in(m), joined.added_from(&s.requests[&r])), (Some(r), vec![Some(m)]));
    }
    t.done(&next, "done");
    assert!(!t.req(r).open);
    t.rt.clear_completed_requests();
    let s = t.rt.lock();
    assert!(!s.requests.contains_key(&r) && !s.requests.contains_key(&m));
}

/// Its words became a request of their own: the message is not in the other one, so it keeps its
/// card, and one that was read before stays inside.
#[test]
fn a_message_whose_words_became_another_request_keeps_its_card() {
    let t = team();
    let (r, job) = t.working();
    let (read, late) = (t.send("alpha"), t.send("beta"));
    t.pass_on(read).unwrap();
    t.stops(&job);
    let next = t.turn();
    t.pass_on(late).unwrap();
    super::interrupt_request(t.rt.lock().requests.get_mut(&r).unwrap(), 1);
    t.stops(&next);
    let new = t.became_request("beta");
    let s = t.rt.lock();
    let joined = JoinedMessages::of(s.requests.values());
    assert_eq!((joined.shown_in(read), joined.shown_in(late), joined.shown_in(new)), (Some(r), None, None));
    assert_eq!(joined.added_from(&s.requests[&r]), [Some(read)]);
}

/// Words that became a request of their own don't go a second time with the one they were for.
#[test]
fn sending_a_failed_request_again_leaves_out_words_that_became_another() {
    let t = team();
    let (r, job) = t.working();
    t.steer("alpha");
    t.stops(&job);
    let next = t.turn();
    t.steer("beta");
    // The request closes while its turn stops: only `beta` wasn't given yet.
    super::interrupt_request(t.rt.lock().requests.get_mut(&r).unwrap(), 1);
    t.stops(&next);
    t.became_request("beta");
    assert_eq!(t.req(r).added, ["alpha"]);
    let again = t.rt.retry_request(r).unwrap().request_id;
    let content = t.req(again).content;
    assert!(content.ends_with("작업 중에 덧붙인 말:\nalpha"), "{content}");
}

// ---- Retries, limits, a stand-in ----

#[test]
fn a_retry_gives_the_words_again() {
    let limit = "You've hit your usage limit.";
    for why in ["connection reset by peer", limit] {
        let mut t = team();
        let (r, job) = t.working();
        t.steer("in docs");
        // The step it stopped had just hit the limit itself: its words are not lost either.
        t.fails(&job, why);
        let next = t.turn();
        t.works(&next);
        t.fails(&next, why);
        assert!(t.req(r).open, "{why}");
        assert!(t.rt.lock().nodes[&t.dev].retry.is_some(), "{why}");
        assert_eq!(t.inbox(), [InboxItem::Request(r)]);
        t.now += 86_400;
        let again = t.turn();
        assert_eq!(count(&again.prompt, "in docs"), 1, "{why}: {}", again.prompt);
        t.done(&again, "done");
        t.no_words_left();
        assert_eq!(t.req(r).reply.as_deref(), Some("done"));
    }
}

#[test]
fn a_stand_in_that_takes_the_request_over_is_given_the_words_last() {
    let t = team_with(|g, _| g.limits.long_block = LongBlock::StandIn);
    t.rt.lock().ready = ReadySource::fixed(Runtime::ALL.map(|r| (r, Readiness::READY)));
    let (r, job) = t.working();
    t.steer("in docs");
    t.stops(&job);
    let key = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    t.blocks.record(key, (t.now + 3 * 86_400) * 1000, QuotaWindow::Weekly, "x", "g", t.now * 1000);
    let next = (0..3).find_map(|_| t.rt.collect_tick_at(t.now).pop()).expect("stands in");
    assert_eq!(next.node.runtime, Runtime::ClaudeCli);
    let at = |text: &str| next.prompt.find(text).unwrap_or_else(|| panic!("{text}: {}", next.prompt));
    assert!(next.prompt.starts_with("You are dev."));
    assert!(at("[request") < at("[The user added this") && next.prompt.contains("\nin docs\n--- end #"));
    assert_eq!(count(&next.prompt, "[The user added this"), 1);
    assert_eq!(refusal(t.rt.steer(t.dev, "more".into(), None, None)), SteerRefusal::StandingIn);
    t.works(&next);
    t.done(&next, "done");
    assert_eq!(t.req(r).reply.as_deref(), Some("done"));
    t.no_words_left();
}

// ---- S5: the table ----

/// A stand-in reads what a stopped step hadn't, then fails: the agent's own session still has to be
/// given it (review 438).
#[test]
fn what_only_a_stand_in_read_goes_again_to_the_agents_own_session() {
    for replies in [true, false] {
        let t = team_with(|g, _| g.limits.long_block = LongBlock::StandIn);
        t.rt.lock().ready = ReadySource::fixed(Runtime::ALL.map(|r| (r, Readiness::READY)));
        let (_, job) = t.working();
        let unread = if replies {
            t.rt.tool_send(t.dev, "qa", "check").unwrap();
            t.done(&job, "waiting");
            let qa = t.turn_of(t.qa);
            t.done(&qa, "it is fine");
            "it is fine"
        } else {
            t.done(&job, "done");
            t.send("the second task");
            "the second task"
        };
        let job = t.turn();
        t.steer("in docs");
        t.stops(&job);
        let key = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
        t.blocks.record(key, (t.now + 3 * 86_400) * 1000, QuotaWindow::Weekly, "x", "g", t.now * 1000);
        let next = (0..3).find_map(|_| t.rt.collect_tick_at(t.now).pop()).expect("it stands in");
        assert_eq!(next.node.runtime, Runtime::ClaudeCli);
        assert!(next.prompt.contains(unread) && next.prompt.contains("in docs"), "{}", next.prompt);
        t.works(&next);
        t.rt.standin_off(t.dev).unwrap();
        t.fails(&next, "error: connection reset by peer");
        t.blocks.clear_covering(Runtime::CodexCli, None);
        let later = t.now + 4 * 86_400;
        let own = (0..20).find_map(|i| t.rt.collect_tick_at(later + i * 600).pop()).expect("a turn of its own");
        assert_eq!(own.node.runtime, Runtime::CodexCli);
        assert!(own.prompt.contains(unread) && own.prompt.contains("in docs"), "{}", own.prompt);
    }
}

/// Antigravity may start a new session without saying so: the request goes along every time.
#[test]
fn antigravity_is_given_the_request_with_the_words() {
    for (runtime, times) in [(Runtime::Agy, 1), (Runtime::CodexCli, 0)] {
        let t = team_with(|g, dev| g.node_mut(dev).unwrap().runtime = runtime);
        let (r, job) = t.working();
        t.steer("in docs");
        t.stops(&job);
        let prompt = t.turn().prompt;
        assert_eq!(count(&prompt, "the task"), times, "{prompt}");
        assert_eq!(count(&prompt, "in docs"), 1);
        assert!(prompt.contains(&format!("continue request #{r}")));
    }
}

#[test]
fn steer_allowed_refuses_as_the_table_says() {
    type Set = fn(&mut super::NodeState);
    let check = |t: &T, m| {
        let s = t.rt.lock();
        steer_allowed(t.dev, &s.nodes[&t.dev], &s.requests, m)
    };
    let block = super::StandinBlock {
        runtime: Runtime::CodexCli,
        scope: QuotaScope::Account,
        window: QuotaWindow::Weekly,
        reset_ms: 1,
        shared: false,
        known: true,
    };
    let rows: [(&str, Set, Result<(), SteerRefusal>); 12] = [
        ("working", |_| {}, Ok(())),
        ("already steering", |n| n.kill_reason = Some(KillReason::Steer), Ok(())),
        ("idle", |n| (n.status, n.active) = (Status::Idle, None), Err(SteerRefusal::NotWorking)),
        ("waiting for replies", |n| (n.status, n.active) = (Status::Waiting, None), Err(SteerRefusal::NotWorking)),
        ("waiting to retry", |n| (n.status, n.active) = (Status::Error, None), Err(SteerRefusal::NotWorking)),
        ("on no request", |n| n.active = None, Err(SteerRefusal::NotWorking)),
        ("stopped", |n| n.kill_reason = Some(KillReason::Stopped), Err(SteerRefusal::Stopping)),
        ("timed out", |n| n.kill_reason = Some(KillReason::Timeout), Err(SteerRefusal::Stopping)),
        ("over its time", |n| n.kill_reason = Some(KillReason::WallClock), Err(SteerRefusal::Stopping)),
        ("past its deadline", |n| n.kill_reason = Some(KillReason::Deadline), Err(SteerRefusal::Stopping)),
        ("shutting down", |n| n.kill_reason = Some(KillReason::Suspended), Err(SteerRefusal::Stopping)),
        ("a stopped stand-in's last turn", |n| n.turn_standin = true, Err(SteerRefusal::StandingIn)),
    ];
    for (name, set, expected) in rows {
        let t = team();
        t.working();
        let m = t.send("waits");
        set(t.rt.lock().nodes.get_mut(&t.dev).unwrap());
        assert_eq!((check(&t, None), check(&t, Some(m))), (expected, expected), "{name}");
        // The same answer from the call itself, and nothing done.
        if let Err(why) = expected {
            assert_eq!(refusal(t.rt.steer(t.dev, "words".into(), None, None)), why, "{name}");
            assert_eq!(refusal(t.pass_on(m)), why, "{name}");
            assert!(t.req(m).open && t.lines("words") == 0);
        }
    }
    let t = team();
    let (r, _job) = t.working();
    let theirs = t.rt.user_message(t.lead, "for lead".into()).unwrap().request_id;
    let from_agent = t.rt.lock().new_request(super::Party::Node(t.lead), t.dev, "from lead".into(), None);
    let closed = t.send("cancelled");
    t.rt.cancel_queued(closed).unwrap();
    for (m, why) in [
        (999, SteerRefusal::NotWaiting),
        (closed, SteerRefusal::NotWaiting),
        (theirs, SteerRefusal::NotWaiting),
        (from_agent, SteerRefusal::NotWaiting),
        (r, SteerRefusal::Started),
    ] {
        assert_eq!(check(&t, Some(m)), Err(why));
        // Whatever the user saw it work on.
        for on in [None, Some(r), Some(999)] {
            assert_eq!(refusal(t.rt.steer(t.dev, String::new(), Some(m), on)), why);
        }
    }
    t.rt.lock().nodes.get_mut(&t.dev).unwrap().standin = Some(super::Standin {
        runtime: Runtime::ClaudeCli,
        model: String::new(),
        session_id: None,
        claude_cost: None,
        since_ms: 0,
        requests: Vec::new(),
        block,
        handed_over: false,
        peers_seen: None,
        drawing: Default::default(),
    });
    assert_eq!(check(&t, None), Err(SteerRefusal::StandingIn));
    let text = [
        (SteerRefusal::NotWorking, "지금 일하는 중이 아니에요"),
        (SteerRefusal::Stopping, "작업을 멈추는 중이에요"),
        (SteerRefusal::StandingIn, "대신 실행 중이라 지금 전할 수 없어요"),
        (SteerRefusal::NotWaiting, "대기 중인 내 메시지만 전할 수 있어요"),
        (SteerRefusal::Started, "이미 시작한 요청이에요"),
    ];
    assert!(text.iter().all(|(why, text)| why.to_string() == *text));
}

/// A question the request waits for stays open, and its answer still reaches the agent.
#[test]
fn an_open_question_stays_and_its_answer_comes_after_the_words() {
    let t = team();
    let (r, job) = t.working();
    t.rt.tool_ask(t.dev, &json!({ "to": "user", "question": "which?" })).unwrap();
    let q = t.rt.lock().requests.values().find(|r| r.is_user_question()).map(|r| r.id).unwrap();
    t.steer("in docs");
    t.no_question_answered(q);
    t.stops(&job);
    let next = t.turn();
    assert!(next.prompt.contains(&format!("Questions to the user still open for request {r}: 1 ({q}).")));
    t.works(&next);
    t.done(&next, "waiting");
    let answer = UserAnswer { choice: None, text: Some("the blue one".into()), delegate: false };
    t.rt.answer_question(q, answer).unwrap();
    assert!(t.turn().prompt.contains("the blue one"));
}

/// News of a usage limit the stopped turn may not have read gets a turn of its own afterwards.
#[test]
fn a_limit_notice_the_stopped_turn_may_not_have_read_comes_after_the_words() {
    let t = team();
    let (r, job) = t.working();
    let child = t.rt.tool_send(t.dev, "qa", "check").unwrap()["request_id"].as_u64().unwrap();
    t.done(&job, "waiting");
    let news = InboxItem::Reply { child, from: t.qa, content: "held until 5 pm".into(), error: false, notice: true };
    {
        let mut s = t.rt.lock();
        s.nodes.get_mut(&t.qa).unwrap().quota_retry_at_ms = Some((t.now + 3600) * 1000);
        s.nodes.get_mut(&t.dev).unwrap().inbox.push_back(news.clone());
    }
    let job = t.turn();
    assert!(job.prompt.contains("held until 5 pm"));
    assert_eq!(t.steer("in docs"), SteerOutcome::Joined(r));
    let again = t.reopened();
    t.stops(&job);
    for t in [&t, &again] {
        assert_eq!(t.inbox(), [InboxItem::Request(r), news.clone()]);
    }
    let next = t.turn();
    assert!(next.prompt.contains("in docs") && !next.prompt.contains("held until 5 pm"));
    t.works(&next);
    t.done(&next, "ok");
    assert!(t.turn().prompt.contains("held until 5 pm"));
}

/// Real processes: the running CLI is killed, and the next one is given the words.
#[cfg(unix)]
#[test]
fn a_running_cli_is_killed_and_the_next_one_reads_the_words() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("wovi-steer-cli-{}", super::new_token()));
    std::fs::create_dir_all(&dir).unwrap();
    let cli = dir.join("claude");
    // The first run answers something and hangs with a child of its own; the next keeps its prompt.
    std::fs::write(
        &cli,
        "#!/bin/sh\nd=$(dirname \"$0\")\nif [ -f \"$d/first\" ]; then cat > \"$d/second\"; echo \"$@\" > \"$d/args\"; echo '{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"ok\"}'; exit; fi\ncat > \"$d/first\"\necho '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-real\"}'\necho '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"reading\"}]}}'\nsleep 60\n",
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let name = format!("steer-{}", super::new_token());
    super::scheduler::TEST_LAUNCHERS.lock().unwrap().push((name.clone(), cli));
    let mut g = Graph::default();
    let node = g.add_agent(Runtime::ClaudeCli, 0., 0.);
    let n = g.node_mut(node).unwrap();
    (n.name, n.workdir) = (name, dir.display().to_string());
    let rt = AgentRuntime::start().expect("start runtime");
    rt.sync_graph(&g);
    let wait = |what: &str, done: &dyn Fn(&super::State) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(&rt.lock()) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let r = rt.user_message(node, "the task".into()).unwrap().request_id;
    wait("the first answer", &|s| s.nodes[&node].log.iter().any(|e| e.text == "reading"));
    assert_eq!(rt.steer(node, "in docs".into(), None, Some(r)).unwrap(), SteerOutcome::Joined(r));
    wait("the answer", &|s| !s.requests[&r].open);
    let s = rt.lock();
    assert_eq!(s.requests[&r].reply.as_deref(), Some("ok"));
    assert_eq!(s.nodes[&node].turn_seq, 2);
    assert!(!s.nodes[&node].log.iter().any(|e| e.kind == LogKind::Error));
    drop(s);
    let second = std::fs::read_to_string(dir.join("second")).unwrap();
    assert!(second.starts_with("[The user added this") && second.contains("\nin docs\n"), "{second}");
    assert!(std::fs::read_to_string(dir.join("args")).unwrap().contains("--resume s-real"));
    rt.shutdown();
    std::fs::remove_dir_all(&dir).ok();
}
