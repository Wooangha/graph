//! Questions after stage 1 of docs/ask-user-spec.md: a request to 0 an older backend kept is the
//! user's everywhere (2.1, 8 test 14), and an agent archived by a saved graph or an undo closes
//! its separate questions like the archive button does (2.2, 8 test 9).

use serde_json::json;

use super::graph_change::ChangeSource;
use super::graph_merge::{EditorChange, Received};
use super::scheduler::TurnOutcome;
use super::{AgentRuntime, AskOutcome, Party, ReqId};
use crate::graph_diff::GraphDiff;
use crate::model::{Graph, Project, Runtime};

fn one_agent(name: &str) -> (AgentRuntime, u64) {
    let mut g = Graph::default();
    let id = g.add_agent(Runtime::ClaudeCli, 0., 0.);
    let n = g.node_mut(id).unwrap();
    n.name = name.into();
    n.timeout_min = 10_000;
    n.max_turn_wall_min = 10_000;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    (rt, id)
}

/// `dev` handles a request of the user and asks the user; the turn ends.
fn asked_user(rt: &AgentRuntime, dev: u64) -> (ReqId, ReqId) {
    let now = crate::quota::now_secs();
    let task = rt.user_message(dev, "the task".into()).unwrap().request_id;
    let job = rt.collect_tick_at(now).into_iter().next().unwrap();
    let q =
        rt.tool_ask(dev, &json!({ "question": "which one?", "to": "user" })).unwrap()["question_id"].as_u64().unwrap();
    rt.finish_turn(dev, job.turn_seq, TurnOutcome { final_text: "I asked".into(), ..Default::default() });
    (task, q)
}

fn separate_question(rt: &AgentRuntime, node: u64) -> ReqId {
    rt.tool_ask(node, &json!({ "question": "alone?", "to": "user" })).unwrap()["question_id"].as_u64().unwrap()
}

fn closed_as(rt: &AgentRuntime, q: ReqId) -> Option<String> {
    let s = rt.lock();
    let r = &s.requests[&q];
    match r.ask.as_ref().and_then(|a| a.outcome.clone()) {
        Some(AskOutcome::Closed { reason }) if !r.open => Some(reason),
        _ => None,
    }
}

/// A question an older backend saved without its `ask` is closed as an error when the file is
/// opened; who it went to is the user in the agent's prompt and log, the state's names, and it
/// can't be sent again.
#[test]
fn an_older_backends_question_is_the_users_everywhere_and_cant_be_sent_again() {
    let (rt, dev) = one_agent("dev");
    let (task, q) = asked_user(&rt, dev);
    let graph = rt.lock().graph.clone();
    let mut project: Project = rt.snapshot(&graph);
    for r in &mut project.requests {
        r.ask = None;
    }
    let again = AgentRuntime::inert();
    again.resume_project(&project, true);

    let job = again.collect_tick_at(crate::quota::now_secs()).into_iter().next().expect("a turn for dev");
    let header = format!("[error for your request {q}, from 사용자 · #");
    let at = job.prompt.find(&header).unwrap_or_else(|| panic!("{}", job.prompt)) + header.len();
    // The turn's nonce may start with 0 (one turn in 16): it is no agent 0.
    let nonce: String = job.prompt[at..].chars().take(6).collect();
    let without_nonce = job.prompt.replace(&format!("#{nonce}"), "#nonce");
    assert!(!without_nonce.contains("#0"), "{}", job.prompt);
    let s = again.lock();
    let log = &s.nodes[&dev].log;
    assert!(log.iter().any(|e| e.text.starts_with(&format!("← 사용자 답장 (req {q}): "))), "{log:?}");
    assert!(log.iter().all(|e| !e.text.contains("#0")), "{log:?}");
    let legacy = s.requests[&q].clone();
    assert!(legacy.ask.is_none() && legacy.went_to_user(&s.graph));
    assert_eq!(s.request_to_name(&legacy), "사용자");
    assert_eq!(s.request_to_name(&s.requests[&task]), "dev");
    drop(s);
    let refused = again.retry_request(q).unwrap_err().to_string();
    assert_eq!(refused, "질문은 다시 보낼 수 없어요. 물었던 요청을 다시 보내 주세요");

    // In a graph that has an agent 0 (saved before it was refused), a request to it is its own.
    let mut g = Graph::default();
    g.add_agent(Runtime::ClaudeCli, 0., 0.);
    g.nodes[0].id = 0;
    let r = super::Request { to: 0, from: Party::User, ..Default::default() };
    assert!(!r.went_to_user(&g));
}

/// The three saves that can archive an agent without the archive button close its separate
/// question as the button does: an older app's whole graph, another client's diff, and an undo
/// that archives an agent it added.
#[test]
fn an_agent_archived_by_a_save_or_an_undo_closes_its_separate_question() {
    const REASON: &str = "물은 에이전트를 보관했어요";
    let archived = |rt: &AgentRuntime, id: u64| {
        let mut g = rt.lock().graph.clone();
        g.node_mut(id).unwrap().archived = true;
        g
    };

    // An older app sends the whole graph.
    let (rt, dev) = one_agent("dev");
    let q = separate_question(&rt, dev);
    let seen = rt.lock().graph_rev;
    let whole = archived(&rt, dev);
    rt.apply_editor_received(Received::Typed(&whole), seen).unwrap();
    assert!(rt.lock().graph.node(dev).unwrap().archived);
    assert_eq!(closed_as(&rt, q).as_deref(), Some(REASON));
    assert_eq!(rt.lock().open_user_questions(), 0);

    // Another client sends a diff.
    let (rt, dev) = one_agent("dev");
    let q = separate_question(&rt, dev);
    let (before, rev) = {
        let s = rt.lock();
        (s.graph.clone(), s.graph_rev)
    };
    let diff = GraphDiff::between(&before, &archived(&rt, dev)).unwrap();
    let change = EditorChange { save_id: "other-1".into(), diff, base_rev: Some(rev) };
    let out = rt.apply_editor_changes(&[change], Some("other client")).unwrap();
    assert!(out.graph.node(dev).unwrap().archived);
    assert_eq!(closed_as(&rt, q).as_deref(), Some(REASON));
    assert_eq!(rt.lock().open_user_questions(), 0);

    // An undo archives the agent an edit added, as it has a conversation now.
    let (rt, head) = one_agent("head");
    rt.lock().graph.node_mut(head).unwrap().allow_edit_graph = true;
    let mut qa = 0;
    let edit = {
        let mut s = rt.lock();
        s.change_graph(ChangeSource::agent(head), |g| {
            qa = g.add_agent(Runtime::ClaudeCli, 0., 300.);
            g.node_mut(qa).unwrap().name = "qa".into();
            Ok::<_, ()>(())
        })
        .unwrap();
        let rev = s.graph_rev;
        s.remember_graph_edit(head, rev, &["added qa".to_string()], &[]);
        s.nodes.get_mut(&qa).unwrap().session_id = Some("s-1".into());
        rev
    };
    let q = separate_question(&rt, qa);
    assert_eq!(rt.undo_graph_edit(edit).unwrap(), "head의 변경을 되돌렸어요 · qa는 대화가 있어서 보관했어요");
    assert!(rt.lock().graph.node(qa).unwrap().archived);
    assert_eq!(closed_as(&rt, q).as_deref(), Some(REASON));
    assert_eq!(rt.lock().open_user_questions(), 0);

    // Saving an agent that was archived already closes nothing more: its question asked since
    // (by a test, as an archived agent runs no turn) stays.
    let (rt, dev) = one_agent("dev");
    let seen = rt.lock().graph_rev;
    let whole = archived(&rt, dev);
    rt.apply_editor_received(Received::Typed(&whole), seen).unwrap();
    let q = separate_question(&rt, dev);
    let mut moved = rt.lock().graph.clone();
    moved.node_mut(dev).unwrap().x = 40.;
    let seen = rt.lock().graph_rev;
    rt.apply_editor_received(Received::Typed(&moved), seen).unwrap();
    assert_eq!(closed_as(&rt, q), None);
}

/// Spec 5.2: no agent or group is called `사용자` or gets a name with a line break, a hidden or
/// direction character, or over 40 characters; an older graph's `사용자` is renamed like `user`;
/// what an agent asks for is made a name it can have; a name from before isn't refused for that
/// when it has to be made free.
#[test]
fn names_are_one_short_line_and_never_the_users() {
    use crate::model::{NewAgent, is_reserved};
    assert!(is_reserved("사용자") && is_reserved(" 사용자 ") && !is_reserved("사용자-2"));
    let mut g = Graph::default();
    let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
    for bad in ["사용자", "a\nb", "a\u{202E}b", "a\u{200B}b"] {
        assert!(g.validate_name(bad, Some(a)).is_err(), "{bad:?}");
    }
    assert_eq!(g.validate_name(&"n".repeat(41), Some(a)).unwrap_err(), "이름은 40자까지예요");
    assert!(g.validate_name(&"n".repeat(40), Some(a)).is_ok());

    // An agent's new agent gets a name it can have.
    g.node_mut(a).unwrap().allow_spawn = true;
    let wanted = format!("evil\u{202E}name\n{}", "x".repeat(60));
    let child = g.spawn_child(a, NewAgent { name: Some(wanted), ..Default::default() }).unwrap();
    let name = g.node(child).unwrap().name.clone();
    assert!(g.validate_name(&name, Some(child)).is_ok(), "{name:?}");
    assert!(name.starts_with("evilname"), "{name:?}");
    let user = g.spawn_child(a, NewAgent { name: Some("사용자".into()), ..Default::default() }).unwrap();
    assert!(!is_reserved(&g.node(user).unwrap().name));

    // A name saved before the rules: made free without looping, and kept until it is changed.
    let long = "l".repeat(45);
    assert_eq!(crate::graph_diff::free_name(&g, &long), Some("l".repeat(36)));
    let taken = g.node(a).unwrap().name.clone();
    assert_eq!(crate::graph_diff::free_name(&g, &taken), Some(format!("{taken}-2")));

    // An older graph's `사용자` and `user`.
    let mut legacy = Graph::default();
    let (ko, en) = (legacy.add_agent(Runtime::ClaudeCli, 0., 0.), legacy.add_agent(Runtime::ClaudeCli, 0., 0.));
    legacy.node_mut(ko).unwrap().name = "사용자".into();
    legacy.node_mut(en).unwrap().name = "user".into();
    let project = Project { graph: legacy, ..Default::default() };
    let rt = AgentRuntime::inert();
    rt.resume_project(&project, false);
    let s = rt.lock();
    assert_eq!(s.graph.node(ko).unwrap().name, "사용자-2");
    assert_eq!(s.graph.node(en).unwrap().name, "user-2");
    assert!(s.nodes[&ko].log.iter().any(|e| e.text == "이름 '사용자'는 사용자 전용이라 '사용자-2'(으)로 바꿨어요"));
    assert!(s.nodes[&en].log.iter().any(|e| e.text == "이름 'user'는 사용자 전용이라 'user-2'(으)로 바꿨어요"));
}

/// What pruning keeps for the inbox is what the inbox lists: answers to the user's requests and
/// defaults, not the user's requests that failed, so twenty answers stay (ask-user spec 2.2, 3).
#[test]
fn pruning_keeps_the_replies_the_inbox_lists() {
    use super::{Request, RequestStatus};
    let (rt, dev) = one_agent("dev");
    let mut s = rt.lock();
    for id in 1..=30u64 {
        let status = if id % 2 == 0 { RequestStatus::Error } else { RequestStatus::Answered };
        let r = Request {
            id,
            from: Party::User,
            to: dev,
            status,
            reply: Some("done".into()),
            finished_ms: Some(id as i64),
            ..Default::default()
        };
        s.requests.insert(id, r);
    }
    let kept = s.inbox_replies(5);
    assert_eq!(kept, vec![29, 27, 25, 23, 21]);
    assert!(kept.iter().all(|id| s.requests[id].is_inbox_reply()));
    assert!(!s.requests[&30].is_inbox_reply());
}

/// Undoing a rename to a name from before names were checked says why it kept the name, not
/// that another agent has it (ask-user spec 5.2).
#[test]
fn an_undo_that_cant_give_back_an_older_name_says_why() {
    let (rt, head) = one_agent("head");
    let long = "l".repeat(45);
    rt.lock().graph.node_mut(head).unwrap().name = long.clone();
    let edit = {
        let mut s = rt.lock();
        s.change_graph(ChangeSource::agent(head), |g| {
            g.node_mut(head).unwrap().name = "short".into();
            Ok::<_, ()>(())
        })
        .unwrap();
        let rev = s.graph_rev;
        s.remember_graph_edit(head, rev, &["head: name changed".to_string()], &[]);
        rev
    };
    let said = rt.undo_graph_edit(edit).unwrap();
    assert!(said.contains(&format!("이름 {long}로 되돌리지 않았어요: 이름은 40자까지예요")), "{said}");
    assert_eq!(rt.lock().graph.node(head).unwrap().name, "short");
}
