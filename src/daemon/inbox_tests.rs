//! `GET /api/inbox`, `inbox_rev` and the whole reply (docs/ask-user-spec.md 3, 5.2, 8 stage 2
//! check 1).

use super::*;
use crate::inbox::ReplyKind;
use crate::runtime::{Ask, AskOption, AskOutcome, Request};

/// A store in its own folder.
struct TempStore {
    dir: PathBuf,
}

impl TempStore {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wovi-inbox-{tag}-{}", crate::remote::random_token()));
        Self { dir }
    }

    fn store(&self) -> Store {
        Store::in_dir(self.dir.clone())
    }

    /// A graph with agents `names`, saved with `requests`; answers its id and its agents' ids.
    fn graph(&self, name: &str, names: &[&str], requests: Vec<Request>) -> (String, Vec<u64>) {
        let store = self.store();
        let mut index = store.load_index().unwrap();
        let (graph, ids) = agents(names);
        let next_req = requests.iter().map(|r| r.id).max().unwrap_or(0);
        let project = Project { graph, requests, next_req, ..Default::default() };
        let id = store.create_graph(&mut index, "", name, &project).unwrap().id;
        // As a backend saved it: making a graph from a file closes its questions.
        store.write_state(&id, &serde_json::to_vec(&project).unwrap()).unwrap();
        (id, ids)
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn agents(names: &[&str]) -> (Graph, Vec<u64>) {
    let mut graph = Graph::default();
    let ids = names
        .iter()
        .map(|name| {
            let id = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
            let node = graph.node_mut(id).unwrap();
            node.name = name.to_string();
            node.max_turns = 0;
            id
        })
        .collect();
    (graph, ids)
}

/// A request the user sent to `to`, answered at `ms` with `reply`.
fn answered(id: u64, to: u64, reply: &str, ms: i64) -> Request {
    Request {
        id,
        from: Party::User,
        to,
        content: format!("일 {id}"),
        open: false,
        status: RequestStatus::Answered,
        reply: Some(reply.into()),
        created_ms: ms - 1,
        finished_ms: Some(ms),
        ..Default::default()
    }
}

/// An open request from `from` to `to`, below `parent`.
fn open(id: u64, from: Party, to: u64, parent: Option<u64>, content: &str) -> Request {
    Request { id, from, to, content: content.into(), parent, open: true, created_ms: id as i64, ..Default::default() }
}

fn ask(question: &str, default: Option<&str>) -> Ask {
    Ask {
        to_user: true,
        question: question.into(),
        options: ["가", "나"].iter().map(|l| AskOption { label: l.to_string(), detail: String::new() }).collect(),
        default: default.map(String::from),
        ..Default::default()
    }
}

/// A question `node` asks the user while handling `parent`.
fn question(id: u64, node: u64, parent: Option<u64>, ask: Ask) -> Request {
    Request { ask: Some(ask), ..open(id, Party::Node(node), 0, parent, "") }
}

fn change(g: &Loaded, f: impl FnOnce(&mut crate::runtime::State)) {
    f(&mut g.rt.lock());
    g.rt.bump();
}

fn ids(inbox: &crate::inbox::InboxResponse) -> (Vec<u64>, Vec<u64>) {
    (inbox.questions.iter().map(|q| q.id).collect(), inbox.replies.iter().map(|r| r.id).collect())
}

#[test]
fn inbox_rev_moves_with_questions_and_replies_only() {
    let t = TempStore::new("rev");
    let (id, nodes) = t.graph("g", &["dev"], vec![]);
    let hub = Hub::open(t.store()).unwrap();
    let g = hub.graph(&id).unwrap();
    let dev = nodes[0];
    let start = hub.inbox_rev();
    assert_eq!(hub.inbox_rev(), start, "asking again changes nothing");
    let empty = hub.inbox();
    assert_eq!((empty.inbox_rev, empty.started_ms), (start, hub.started_ms));
    assert!(empty.questions.is_empty() && empty.replies.is_empty());

    // Logs, turns and other requests are not the inbox's.
    change(&g, |s| {
        s.nodes.get_mut(&dev).unwrap().push_log(LogKind::System, "일하는 중");
        s.nodes.get_mut(&dev).unwrap().status = Status::Running;
        s.total_turns += 3;
        s.requests.insert(1, open(1, Party::User, dev, None, "결제 화면 고쳐 줘"));
    });
    assert_eq!(hub.inbox_rev(), start);

    // A question comes.
    change(&g, |s| {
        s.requests.insert(2, question(2, dev, Some(1), ask("무엇을 먼저?", None)));
    });
    let asked = hub.inbox_rev();
    assert_eq!(asked, start + 1);
    let inbox = hub.inbox();
    assert_eq!(ids(&inbox), (vec![2], vec![]));
    assert!(inbox.questions[0].blocking && !inbox.questions[0].paused);
    assert_eq!((inbox.questions[0].graph.as_str(), inbox.questions[0].name.as_str()), (id.as_str(), "dev"));

    // It is answered and the request is done: the question goes and a reply comes.
    change(&g, |s| {
        let q = s.requests.get_mut(&2).unwrap();
        q.open = false;
        q.ask.as_mut().unwrap().outcome = Some(AskOutcome::Delegated);
        s.requests.insert(1, answered(1, dev, "고쳤어요", 50));
    });
    let replied = hub.inbox_rev();
    assert_eq!(replied, asked + 1);
    assert_eq!(ids(&hub.inbox()), (vec![], vec![1]));
    change(&g, |s| s.nodes.get_mut(&dev).unwrap().push_log(LogKind::System, "끝"));
    assert_eq!(hub.inbox_rev(), replied);

    // A limit the asking agent waits for is on its card, and moves the number too.
    change(&g, |s| {
        s.requests.insert(3, question(3, dev, None, ask("이름은?", Some("guide.md"))));
    });
    let defaulted = hub.inbox_rev();
    let q = &hub.inbox().questions[0];
    assert!(!q.blocking && q.limit_until_ms.is_none());
    change(&g, |s| s.nodes.get_mut(&dev).unwrap().quota_retry_at_ms = Some(9_000));
    assert_eq!(hub.inbox_rev(), defaulted + 1);
    assert_eq!(hub.inbox().questions[0].limit_until_ms, Some(9_000));
    change(&g, |s| s.paused = true);
    assert!(hub.inbox().questions[0].paused);
    hub.shutdown();
}

#[test]
fn graphs_not_loaded_bring_their_questions_and_replies() {
    let t = TempStore::new("unloaded");
    let mut default_question = question(4, 1, None, ask("파일 이름", Some("guide.md")));
    default_question.open = false;
    default_question.status = RequestStatus::Answered;
    default_question.finished_ms = Some(40);
    default_question.reply = Some("guide.md".into());
    default_question.ask.as_mut().unwrap().outcome = Some(AskOutcome::Default);
    let mut stopped = answered(5, 1, "중지됨", 60);
    stopped.status = RequestStatus::Error;
    // One with an open question is loaded as the backend starts (first, it is the active one
    // too); its question is there as well.
    let (busy, _) = t.graph(
        "일하는 그래프",
        &["head"],
        vec![
            open(1, Party::User, 1, None, "결제 화면 고쳐 줘\n자세히는…"),
            question(2, 1, Some(1), ask("무엇을 먼저?", None)),
        ],
    );
    let (quiet, _) =
        t.graph("쉬는 그래프", &["docs"], vec![answered(3, 1, "다 썼어요", 30), default_question, stopped]);
    let hub = Hub::open(t.store()).unwrap();
    let loaded = |id: &str| hub.graphs.lock().unwrap().contains_key(id);
    assert!(!loaded(&quiet) && loaded(&busy));

    let inbox = hub.inbox();
    assert_eq!(ids(&inbox), (vec![2], vec![4, 3]), "newest first; an error is no reply");
    let (reply, default) = (&inbox.replies[1], &inbox.replies[0]);
    assert_eq!((reply.kind, reply.graph_name.as_str(), reply.name.as_str()), (ReplyKind::Reply, "쉬는 그래프", "docs"));
    assert_eq!(reply.preview, "다 썼어요");
    assert_eq!(default.kind, ReplyKind::Default);
    assert_eq!(default.ask.as_ref().unwrap().default.as_deref(), Some("guide.md"));
    assert_eq!(inbox.questions[0].path.first_line.as_deref(), Some("결제 화면 고쳐 줘"));
    assert!(!loaded(&quiet), "the inbox doesn't load a graph");

    // The whole reply, read from the file: the graph stays unloaded.
    let text = hub.request_text(&quiet, 3).unwrap();
    assert_eq!((text.content.as_str(), text.reply.as_deref()), ("일 3", Some("다 썼어요")));
    assert!(!loaded(&quiet));
    // An unknown request and an unknown graph are not there.
    assert!(hub.request_text(&quiet, 99).is_none());
    assert!(hub.request_text("nope", 3).is_none());

    // Loaded later, it comes from the runtime, the same.
    let rev = hub.inbox_rev();
    hub.graph(&quiet).unwrap();
    assert_eq!(hub.inbox_rev(), rev);
    assert_eq!(ids(&hub.inbox()), (vec![2], vec![4, 3]));
    hub.shutdown();
}

#[test]
fn a_long_reply_has_its_start_and_is_whole_on_its_own() {
    let t = TempStore::new("long");
    let long = "가".repeat(250);
    let (id, _) = t.graph("g", &["dev"], vec![answered(1, 1, &long, 10)]);
    let hub = Hub::open(t.store()).unwrap();
    let reply = &hub.inbox().replies[0];
    assert_eq!(reply.preview.chars().count(), crate::inbox::PREVIEW_CHARS);
    assert!(reply.truncated);
    assert_eq!(hub.request_text(&id, 1).unwrap().reply, Some(long));
    hub.shutdown();
}

#[test]
fn the_latest_replies_stay_when_more_than_500_requests_are_pruned() {
    let t = TempStore::new("prune");
    let (id, nodes) = t.graph("g", &["head", "dev"], vec![]);
    let (head, dev) = (nodes[0], nodes[1]);
    let hub = Hub::open(t.store()).unwrap();
    let g = hub.graph(&id).unwrap();
    // Twenty-five answers to the user, then six hundred requests between the agents.
    change(&g, |s| {
        for id in 1..=25 {
            s.requests.insert(id, answered(id, head, &format!("답 {id}"), id as i64));
        }
        for id in 26..=625 {
            let mut r = answered(id, dev, "내부", id as i64);
            r.from = Party::Node(head);
            s.requests.insert(id, r);
        }
    });
    hub.save_changed();
    let left = g.rt.lock().requests.len();
    assert!(left <= 520, "pruned: {left}");
    let inbox = hub.inbox();
    assert_eq!(inbox.replies.iter().map(|r| r.id).collect::<Vec<_>>(), (6..=25).rev().collect::<Vec<_>>());
    assert!(hub.request_text(&id, 25).is_some());
    // A pruned request is not there any more, loaded or not.
    assert!(hub.request_text(&id, 26).is_none());
    hub.shutdown();
    let hub = Hub::open(t.store()).unwrap();
    assert!(hub.request_text(&id, 26).is_none());
    assert_eq!(hub.inbox().replies.len(), crate::inbox::REPLIES_PER_GRAPH);
    hub.shutdown();
}

#[test]
fn making_renaming_moving_and_deleting_a_graph_make_its_part_again() {
    let t = TempStore::new("store");
    let (id, _) = t.graph("처음", &["dev"], vec![answered(1, 1, "답", 10)]);
    let hub = Hub::open(t.store()).unwrap();
    let rev = hub.inbox_rev();

    hub.store_op("rename_graph", &json!({ "id": id, "name": "새 이름" })).unwrap();
    let renamed = hub.inbox_rev();
    assert!(renamed > rev);
    assert_eq!(hub.inbox().replies[0].graph_name, "새 이름");

    hub.store_op("move_graph_workspace", &json!({ "id": id, "workspace": t.dir.join("ws").to_string_lossy() }))
        .unwrap();
    let moved = hub.inbox_rev();
    assert!(moved > renamed);

    let (graph, _) = agents(&["docs"]);
    let project = Project { graph, requests: vec![answered(7, 1, "다른 답", 70)], ..Default::default() };
    let made = hub.store_op("create_graph", &json!({ "name": "둘째", "project": project })).unwrap();
    let second = made["graph"].as_str().unwrap().to_string();
    let created = hub.inbox_rev();
    assert!(created > moved);
    let inbox = hub.inbox();
    let replies: Vec<(&str, u64)> = inbox.replies.iter().map(|r| (r.graph.as_str(), r.id)).collect();
    assert_eq!(replies, [(second.as_str(), 7), (id.as_str(), 1)]);

    hub.store_op("delete_graph", &json!({ "id": second })).unwrap();
    assert!(hub.inbox_rev() > created);
    assert_eq!(ids(&hub.inbox()), (vec![], vec![1]));
    assert!(hub.request_text(&second, 7).is_none());
    hub.shutdown();
}

#[test]
fn what_agents_wrote_comes_plain_and_names_on_one_line() {
    let t = TempStore::new("plain");
    let long_name = format!("이름\n둘째 줄{}", "가".repeat(60));
    let (id, nodes) = t.graph("g", &[&long_name], vec![]);
    let dev = nodes[0];
    let hub = Hub::open(t.store()).unwrap();
    let g = hub.graph(&id).unwrap();
    let hidden = "\u{202E}\u{200B}\u{7}";
    let mut a =
        ask(&format!("{hidden}**굵게** [링크](https://example.com) 볼까요?\n둘째 줄"), Some(&format!("a{hidden}b")));
    a.context = format!("맥락{hidden}");
    a.options[0].label = format!("가{hidden}");
    a.options[0].detail = format!("`코드`{hidden}");
    a.recommend = Some(format!("가{hidden}"));
    change(&g, |s| {
        s.requests.insert(1, open(1, Party::User, dev, None, &format!("{hidden}첫 줄\r\n둘째")));
        s.requests.insert(2, question(2, dev, Some(1), a));
        s.requests.insert(3, answered(3, dev, &format!("**끝**{hidden} https://example.com"), 5));
    });
    let inbox = hub.inbox();
    let q = &inbox.questions[0];
    assert_eq!(q.ask.question, "**굵게** [링크](https://example.com) 볼까요?\n둘째 줄");
    assert_eq!(q.ask.context, "맥락");
    assert_eq!((q.ask.options[0].label.as_str(), q.ask.options[0].detail.as_str()), ("가", "`코드`"));
    assert_eq!((q.ask.recommend.as_deref(), q.ask.default.as_deref()), (Some("가"), Some("ab")));
    assert_eq!(q.path.first_line.as_deref(), Some("첫 줄"));
    assert!(!q.name.contains('\n') && q.name.chars().count() == crate::inbox::NAME_CHARS, "{}", q.name);
    assert!(q.name.starts_with("이름 둘째 줄"));
    assert_eq!(q.path.agents, std::slice::from_ref(&q.name));
    assert_eq!(inbox.replies[0].preview, "**끝** https://example.com");
    assert_eq!(inbox.replies[0].name, q.name);
    hub.shutdown();
}

#[test]
fn a_question_three_agents_down_names_its_way_and_says_when_above_is_done() {
    let t = TempStore::new("path");
    let (id, nodes) = t.graph("g", &["head", "dev", "qa"], vec![]);
    let (a, b, c) = (nodes[0], nodes[1], nodes[2]);
    let hub = Hub::open(t.store()).unwrap();
    let g = hub.graph(&id).unwrap();
    change(&g, |s| {
        s.requests.insert(1, open(1, Party::User, a, None, "결제 화면 고쳐 줘\n자세히는…"));
        s.requests.insert(2, open(2, Party::Node(a), b, Some(1), "화면 고쳐"));
        s.requests.insert(3, open(3, Party::Node(b), c, Some(2), "시험해"));
        s.requests.insert(4, question(4, c, Some(3), ask("어느 쪽?", None)));
        // A question of its own, and one under work an agent started.
        s.requests.insert(5, question(5, c, None, ask("따로?", None)));
        s.requests.insert(6, open(6, Party::Node(b), c, None, "직접 맡김"));
        s.requests.insert(7, question(7, c, Some(6), ask("이건?", None)));
    });
    let inbox = hub.inbox();
    assert_eq!(ids(&inbox).0, [4, 5, 7]);
    let (down, own, started) = (&inbox.questions[0], &inbox.questions[1], &inbox.questions[2]);
    assert_eq!(down.path.first_line.as_deref(), Some("결제 화면 고쳐 줘"));
    assert_eq!(down.path.agents, ["head", "dev", "qa"]);
    assert_eq!((down.parent, down.upstream_closed), (Some(3), false));
    assert_eq!((own.parent, own.path.first_line.as_deref()), (None, None));
    assert_eq!(own.path.agents, ["qa"]);
    assert_eq!((started.parent, started.path.first_line.as_deref()), (Some(6), None));
    assert_eq!(started.path.agents, ["qa"]);

    // The user's request ends (a deadline, a stop) while the agents below still work.
    let rev = hub.inbox_rev();
    change(&g, |s| s.requests.get_mut(&1).unwrap().open = false);
    assert!(hub.inbox_rev() > rev);
    assert!(hub.inbox().questions[0].upstream_closed);
    hub.shutdown();
}
