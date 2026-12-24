//! `brief` and `open` (mobile spec 3.1): what a list and a chat show, in little, and never by
//! opening a graph.

use super::*;
use crate::runtime::health::FailureKind;
use crate::runtime::{LogEntry, Request, RequestStatus, RetryState, Status};

type Answer = Result<Value, (u16, String)>;

fn call(f: &Fixture, method: &str, path: &str) -> Answer {
    client(f).call(method, path, None).map_err(|e| {
        let e = e.downcast::<RemoteApiError>().expect("an answer");
        (e.status, e.message)
    })
}

fn gid(f: &Fixture) -> String {
    f.hub.active().unwrap().id.clone()
}

/// `brief` of the fixture's graph with `query` after the `?`.
fn brief(f: &Fixture, query: &str) -> Value {
    call(f, "GET", &format!("/api/g/{}/brief?{query}", gid(f))).unwrap()
}

/// The fixture's agent as the list has it.
fn boss(f: &Fixture) -> Value {
    brief(f, "")["nodes"][0].clone()
}

/// Changes the fixture's agent.
fn set(f: &Fixture, change: impl FnOnce(&mut crate::runtime::NodeState)) {
    change(f.rt.lock().nodes.get_mut(&f.node).unwrap());
}

/// A message to `id` that waits: an agent at work, as an idle one would refuse it (a fixture's
/// agents have no turns).
fn waits(f: &Fixture, id: u64, text: &str) -> u64 {
    f.rt.lock().nodes.get_mut(&id).unwrap().status = Status::Running;
    f.rt.user_message(id, text.into()).unwrap().request_id
}

/// The turn a fixture's agent runs when it is made to: it has finished none.
const TURN: u64 = 0;

/// A turn runs and has written `lines`.
fn running(f: &Fixture, lines: Vec<LogEntry>) {
    set(f, |st| {
        st.status = Status::Running;
        assert_eq!(st.running_turn(), Some(TURN));
        st.log.clear();
        for (seq, e) in (10..).zip(lines) {
            st.log.push(LogEntry { seq, ..e });
        }
    });
}

fn line(kind: LogKind, text: &str) -> LogEntry {
    LogEntry { kind, text: text.into(), turn_id: Some(TURN), ..Default::default() }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A fixture whose store has another graph that isn't open, `later`, with work left in it: a
/// request that waits, and a question to the user.
fn with_an_unopened_graph() -> (Fixture, String) {
    let mut first = fixture();
    let later = {
        let store = crate::store::Store::in_dir(first.dir.clone());
        let mut index = first.hub.index();
        let mut graph = Graph::default();
        let node = graph.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        graph.node_mut(node).unwrap().max_turns = 0;
        let mut project = crate::model::Project { graph, ..Default::default() };
        let meta = store.create_graph(&mut index, "", "later", &project).unwrap();
        // The backend starts again and finds nothing left to do in it: it stays closed.
        first.server.stop();
        first.hub.shutdown();
        store.save_index(&index).unwrap();
        std::fs::write(first.dir.join("settings.json"), r#"{"auto_resume":true}"#).unwrap();
        let hub = Hub::open(crate::store::Store::in_dir(first.dir.clone())).unwrap();
        first.rt = hub.active().unwrap().rt.clone();
        first.server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        first.hub = hub;

        let task = Request { id: 1, to: node, content: "left".into(), open: true, ..Default::default() };
        let ask = crate::runtime::Ask { to_user: true, question: "어느 쪽?".into(), ..Default::default() };
        let from = Party::Node(node);
        let q = Request { id: 2, from, parent: Some(1), open: true, ask: Some(ask), ..Default::default() };
        project.requests = vec![task, q];
        project.next_req = 2;
        let queue = crate::runtime::SavedQueue { inbox: vec![InboxItem::Request(1)], ..Default::default() };
        project.queues.insert(node, queue);
        store.write_state(&meta.id, &serde_json::to_vec(&project).unwrap()).unwrap();
        // Any change of the store's graphs makes the inbox read its file again.
        first.hub.store_op("rename_graph", &json!({ "id": meta.id, "name": "later" })).unwrap();
        meta.id
    };
    assert!(first.hub.loaded(&later).is_none());
    (first, later)
}

/// Criterion 12.
#[test]
fn only_open_opens_a_graph_with_work_left() {
    let (f, later) = with_an_unopened_graph();
    let closed = json!({ "open": false, "name": "later", "auto_resume": true });
    for query in ["", "?tag=x", "?node=1", "?node=1&tag=x"] {
        assert_eq!(call(&f, "GET", &format!("/api/g/{later}/brief{query}")), Ok(closed.clone()), "{query}");
    }
    // Its question counts in another graph's answer, still without opening it.
    assert_eq!(brief(&f, "")["questions"], 1);
    assert!(f.hub.loaded(&later).is_none());
    let mut settings = f.hub.settings();
    settings.auto_resume = false;
    f.hub.set_settings(settings).unwrap();
    assert_eq!(call(&f, "GET", &format!("/api/g/{later}/brief")).unwrap()["auto_resume"], false);

    let open = |gid: &str| call(&f, "POST", &format!("/api/g/{gid}/open"));
    assert_eq!(open("nope").unwrap_err().0, 404);
    assert_eq!(call(&f, "GET", "/api/g/nope/brief").unwrap_err().0, 404);
    assert_eq!((open(&later), open(&later)), (Ok(json!({ "ok": true })), Ok(json!({ "ok": true }))));
    let g = f.hub.loaded(&later).expect("open now");
    assert!(g.rt.is_paused(), "as `auto_resume` says");
    let b = call(&f, "GET", &format!("/api/g/{later}/brief")).unwrap();
    assert_eq!((&b["open"], &b["name"], &b["paused"]), (&json!(true), &json!("later"), &json!(true)));
    assert_eq!((&b["questions"], &b["nodes"][0]["queued"]), (&json!(1), &json!(1)));

    f.hub.shutdown();
    assert_eq!(open(&later).unwrap_err().0, 503, "opening is a change: not while stopping");
}

/// Criterion 1: whatever is private is marked `SECRET`, everywhere it can be.
#[test]
fn a_brief_shows_nothing_private() {
    let (f, others) = fixture_with_nodes(1);
    let message = waits(&f, others[0], "SECRET request");
    boss_asks(&f, 900, 901, &["SECRET option"]);
    {
        let mut s = f.rt.lock();
        s.graph.workspace = "/SECRET/workspace".into();
        for id in [f.node, others[0]] {
            let n = s.graph.node_mut(id).unwrap();
            n.system_prompt = "SECRET instructions".into();
            n.description = "SECRET role".into();
            n.workdir = "/SECRET/folder".into();
            s.nodes.get_mut(&id).unwrap().session_id = Some("SECRET-session".into());
        }
        for r in s.requests.values_mut() {
            r.content = "SECRET request".into();
            r.reply = Some("SECRET reply".into());
        }
        s.requests.get_mut(&901).unwrap().ask.as_mut().unwrap().context = "SECRET context".into();
    }
    let tool = LogEntry { tool_name: Some("Bash".into()), ..line(LogKind::Tool, "$ cat SECRET") };
    let result = LogEntry { details: Some("SECRET details".into()), ..line(LogKind::ToolResult, "SECRET result") };
    running(&f, vec![line(LogKind::UserIn, "SECRET request"), tool, result, line(LogKind::System, "SECRET")]);
    let b = brief(&f, &format!("node={}", f.node));
    assert!(!b.to_string().contains("SECRET"), "{b}");
    assert_eq!(b["nodes"][0]["now"], "Bash");
    // Only the chat that is open has the user's own words that wait there.
    let b = brief(&f, &format!("node={}", others[0]));
    assert_eq!(b["node"]["waiting"], json!([{ "id": message, "text": "SECRET request" }]));
    assert_eq!(b.to_string().matches("SECRET").count(), 1, "{b}");
}

#[test]
fn the_graph_and_each_agent_are_there_in_short() {
    let (f, others) = fixture_with_nodes(1);
    f.rt.set_archived(others[0], true);
    boss_asks(&f, 900, 901, &[]);
    f.rt.lock().total_turns = 7;
    let b = brief(&f, "");
    let limit = f.rt.lock().max_total_turns;
    let rev = client(&f).call("GET", "/api/graphs", None).unwrap()["inbox_rev"].clone();
    let state = client(&f).fetch_state().unwrap();
    assert_eq!(b["build"], crate::client::build_id());
    assert_eq!((&b["open"], &b["name"], &b["paused"]), (&json!(true), &json!("test"), &json!(false)));
    assert_eq!((&b["total_turns"], &b["max_total_turns"]), (&json!(7), &json!(limit)));
    assert_eq!((&b["questions"], &b["inbox_rev"], &b["started_ms"]), (&json!(1), &rev, &json!(f.hub.started_ms)));
    assert!(b["tag"].is_string() && b.get("node").is_none());
    let boss = json!({
        "id": f.node, "name": "boss", "runtime_label": "Claude", "status": "waiting", "waiting_for_user": true,
    });
    assert_eq!(b["nodes"][0], boss);
    // What it shares with `/api/state` says the same there.
    for (short, whole) in b["nodes"].as_array().unwrap().iter().zip(state["nodes"].as_array().unwrap()) {
        for (key, value) in short.as_object().unwrap() {
            assert_eq!(*value, whole[key], "{key}");
        }
    }
    assert_eq!((&b["nodes"][1]["archived"], &b["nodes"][1]["status"]), (&json!(true), &json!("archived")));
}

#[test]
fn now_says_what_the_running_turn_does() {
    let f = fixture();
    let tool = |note: Option<&str>| LogEntry {
        tool_name: Some("Bash".into()),
        note: note.map(String::from),
        ..line(LogKind::Tool, "$ cargo test")
    };
    let long = "가".repeat(100);
    let table: Vec<(Vec<LogEntry>, Option<String>)> = vec![
        (vec![], None),
        (vec![line(LogKind::RequestIn, "a request")], None),
        (vec![tool(Some("Run the\n tests"))], Some("Run the tests".into())),
        (vec![tool(None), line(LogKind::ToolResult, "ok")], Some("Bash".into())),
        (vec![tool(None), line(LogKind::Thinking, "hmm")], Some("생각 중".into())),
        (vec![line(LogKind::Thinking, "hmm"), line(LogKind::Assistant, "done")], Some("답을 쓰는 중".into())),
        (vec![tool(Some(&long))], Some(format!("{}…", "가".repeat(79)))),
        // Lines of the turn before, and one of no turn.
        (vec![LogEntry { turn_id: Some(4), ..tool(None) }], None),
        (vec![tool(None), LogEntry { turn_id: None, ..line(LogKind::Thinking, "x") }], Some("Bash".into())),
    ];
    for (lines, now) in table {
        let shown = format!("{lines:?}");
        running(&f, lines);
        assert_eq!(boss(&f).get("now").cloned(), now.map(Value::from), "{shown}");
    }
    running(&f, vec![tool(None)]);
    set(&f, |st| st.draft = Some(line(LogKind::Assistant, "so far")));
    assert_eq!(boss(&f)["now"], "답을 쓰는 중");
    set(&f, |st| st.status = Status::Waiting);
    assert!(boss(&f).get("now").is_none(), "no turn runs");
}

/// Criterion 1: a reset nobody knows is `null`, not the time of the next try.
#[test]
fn a_limit_tells_its_reset_only_when_it_is_known() {
    let f = fixture();
    let (now, hour) = (now_ms(), 3_600_000);
    let wait = |at: i64, known: bool, since: i64| {
        set(&f, |st| {
            st.status = Status::Error;
            st.failure_kind = Some(FailureKind::Quota);
            st.quota_retry_at_ms = Some(at);
            st.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms: at });
            st.quota_known = known;
            st.quota_since_ms = Some(since);
        });
        let b = boss(&f);
        assert_eq!(b["failure_kind"], "quota");
        (b["limited"] == true, b.get("retry_at_ms").cloned())
    };
    assert_eq!(wait(now + 2 * hour, true, now), (true, Some(json!(now + 2 * hour))));
    assert_eq!(wait(now + hour / 2, true, now), (true, Some(json!(now + hour / 2))), "a short one too");
    assert_eq!(f.hub.graphs_status()[&gid(&f)]["limited"], 0, "there only the long ones count");
    assert_eq!(wait(now + 60_000, false, now - hour), (true, Some(Value::Null)));
    assert_eq!(wait(now + 60_000, false, now), (true, Some(Value::Null)));
    set(&f, |st| st.status = Status::Running);
    assert!(boss(&f).get("limited").is_none(), "a turn runs");
    set(&f, |st| st.status = Status::Error);
    // Another failure's next try is known. Still to come: a time that has passed is tried at once.
    let next = now + hour;
    set(&f, |st| {
        st.quota_retry_at_ms = None;
        st.failure_kind = Some(FailureKind::Network);
        st.retry = Some(RetryState { kind: FailureKind::Network, attempt: 1, at_ms: next });
    });
    let b = boss(&f);
    assert_eq!((&b["failure_kind"], &b["limited"]), (&json!("network"), &Value::Null));
    assert_eq!(b["retry_at_ms"], next);
}

#[test]
fn the_same_tag_gets_only_same_until_something_changes() {
    let f = fixture();
    let node = format!("node={}", f.node);
    let mut tag = brief(&f, "")["tag"].as_str().unwrap().to_string();
    assert_ne!(brief(&f, &node)["tag"], tag.as_str(), "with a chat it is another answer");
    let mut changed = |what: &str| {
        assert_eq!(brief(&f, "tag=other").get("same"), None);
        let b = brief(&f, &format!("tag={tag}"));
        assert!(b.get("same").is_none() && b["nodes"].is_array(), "{what}");
        tag = b["tag"].as_str().unwrap().to_string();
        assert_eq!(brief(&f, &format!("tag={tag}")), json!({ "same": true }), "{what}");
    };
    running(&f, vec![line(LogKind::Thinking, "x")]);
    changed("its status");
    running(&f, vec![line(LogKind::Assistant, "x")]);
    changed("now");
    f.rt.lock().graph.node_mut(f.node).unwrap().name = "chief".into();
    changed("a name");
    f.rt.user_message(f.node, "more".into()).unwrap();
    changed("the queue");
    f.rt.lock().paused = true;
    changed("the pause");
    f.hub.store_op("rename_graph", &json!({ "id": gid(&f), "name": "other" })).unwrap();
    changed("the graph's name");
    boss_asks(&f, 900, 901, &[]);
    changed("a question");
    let of_chat = brief(&f, &node)["tag"].as_str().unwrap().to_string();
    assert_eq!(brief(&f, &format!("{node}&tag={of_chat}")), json!({ "same": true }));
    set(&f, |st| st.push_log(LogKind::System, "a line"));
    assert!(brief(&f, &format!("{node}&tag={of_chat}")).get("same").is_none(), "a line more");
}

#[test]
fn an_open_chat_gets_its_log_place_draft_waiting_messages_and_questions() {
    let f = fixture();
    let node = |id: u64| brief(&f, &format!("node={id}"))["node"].clone();
    let empty = node(f.node);
    let zero = json!({ "input_tokens": 0, "output_tokens": 0, "cost_usd": 0.0, "has_usage": false, "has_cost": false });
    assert_eq!(
        empty,
        json!({
            "id": f.node, "log_next_seq": 0, "running_from": null, "usage": zero, "draft": null,
            "waiting": [], "questions": [], "retry_request": null,
        })
    );
    assert_eq!(node(999), Value::Null);
    assert!(brief(&f, "node=999").get("node").is_some(), "null, not left out");
    assert_eq!(call(&f, "GET", &format!("/api/g/{}/brief?node=x", gid(&f))).unwrap_err().0, 400);

    let words = "가".repeat(250);
    let mine = waits(&f, f.node, &words);
    boss_asks(&f, 900, 901, &[]);
    boss_asks(&f, 900, 902, &[]);
    // An older request's question: the chat box doesn't answer that one.
    boss_asks(&f, 800, 801, &[]);
    {
        let mut s = f.rt.lock();
        let ask = |s: &mut crate::runtime::State, id: u64, change: &dyn Fn(&mut crate::runtime::Ask)| {
            change(s.requests.get_mut(&id).unwrap().ask.as_mut().unwrap())
        };
        ask(&mut s, 901, &|a| a.question = "나".repeat(90));
        // One it goes on with by itself doesn't hold it up.
        ask(&mut s, 902, &|a| a.default = Some("a".into()));
    }
    running(&f, vec![LogEntry { turn_id: None, ..line(LogKind::System, "x") }, line(LogKind::Thinking, "x")]);
    set(&f, |st| {
        st.draft = Some(line(LogKind::Assistant, &format!("앞{}", "다".repeat(2000))));
        st.usage.input_tokens = 5;
    });
    let chat = node(f.node);
    assert_eq!(chat["waiting"], json!([{ "id": mine, "text": words.chars().take(200).collect::<String>() }]));
    assert_eq!(chat["questions"], json!([{ "id": 901, "text": "나".repeat(80) }]));
    assert_eq!(chat["draft"], "다".repeat(2000));
    assert_eq!((&chat["running_from"], &chat["log_next_seq"]), (&json!(11), &json!(12)));
    assert_eq!(chat["usage"]["input_tokens"], 5);
    let log = client(&f).fetch_node_log(f.node, 0).unwrap();
    assert_eq!((&log["running_from"], &log["next_seq"]), (&chat["running_from"], &chat["log_next_seq"]));
}

/// Criterion 1: the same request the app would send again, and the backend takes it.
#[test]
fn retry_request_is_the_one_the_app_offers() {
    let f = fixture();
    let retry = || brief(&f, &format!("node={}", f.node))["node"]["retry_request"].clone();
    let end = |id: u64, status: RequestStatus| {
        let mut s = f.rt.lock();
        let r = s.requests.get_mut(&id).unwrap();
        (r.open, r.status) = (false, status);
        s.nodes.get_mut(&f.node).unwrap().inbox.clear();
        let app = crate::runtime::retryable_request(f.node, s.requests.values());
        app.map(|(id, _)| id)
    };
    let send = |text: &str| waits(&f, f.node, text);
    let first = send("one");
    assert_eq!(retry(), Value::Null, "still open");
    for status in [RequestStatus::Error, RequestStatus::Interrupted] {
        assert_eq!(end(first, status), Some(first));
        assert_eq!(retry(), json!(first));
    }
    let second = send("two");
    assert_eq!(retry(), Value::Null, "something newer followed");
    assert_eq!((end(second, RequestStatus::Answered), retry()), (None, Value::Null));
    let third = send("three");
    assert_eq!((end(third, RequestStatus::Error), retry()), (Some(third), json!(third)));
    let again = client(&f).call("POST", &format!("/api/request/{third}/retry"), Some(&json!({}))).unwrap();
    assert!(again["request_id"].as_u64().unwrap() > third);
}

/// Criterion 1: 20 agents in 8 KB, all at work, with long names and doings.
#[test]
fn twenty_agents_fit_in_eight_kilobytes() {
    let (f, others) = fixture_with_nodes(19);
    {
        let mut s = f.rt.lock();
        for (i, id) in others.into_iter().chain([f.node]).enumerate() {
            // As long as names and doings get: 20 characters, 80 of Korean.
            s.graph.node_mut(id).unwrap().name = format!("웹 화면과 서버를 함께 보는 담당 {i:02}");
            let st = s.nodes.get_mut(&id).unwrap();
            (st.status, st.turns) = (Status::Running, 120);
            let note = Some("바뀐 모듈의 시험을 다시 돌려요 ".repeat(8));
            st.log.push(LogEntry { note, ..line(LogKind::Tool, "$ cargo test") });
        }
    }
    let size = brief(&f, "").to_string().len();
    let chat = brief(&f, &format!("node={}", f.node)).to_string().len();
    eprintln!("brief of 20 running agents: {size} bytes, with a chat {chat}");
    assert!(chat <= 8 * 1024, "{size} {chat}");
}
