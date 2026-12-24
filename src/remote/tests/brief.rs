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
    // The question's first line is there for the list, and nothing else of it.
    assert_eq!(b["nodes"][0]["asks"], "질문 901?");
    f.rt.lock().requests.get_mut(&901).unwrap().open = false;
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
    f.rt.lock().requests.get_mut(&901).unwrap().created_ms = 12;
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
        "asks": "질문 901?", "line_ms": 12,
    });
    assert_eq!(b["nodes"][0], boss);
    // What it shares with `/api/state` says the same there.
    for (short, whole) in b["nodes"].as_array().unwrap().iter().zip(state["nodes"].as_array().unwrap()) {
        for (key, value) in
            short.as_object().unwrap().iter().filter(|(key, _)| !["asks", "line_ms"].contains(&key.as_str()))
        {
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

/// 2nd round, 가.3: a question, else what it does, else what it said last; never two of them.
#[test]
fn an_agent_has_one_line_the_first_there_is() {
    let f = fixture();
    let which = || {
        let boss = boss(&f);
        let lines = ["asks", "now", "last"].into_iter().filter(|key| boss.get(key).is_some()).collect::<Vec<_>>();
        assert!(lines.len() <= 1, "{boss}");
        let line = lines.first().map(|key| (*key, boss[*key].as_str().unwrap().to_string()));
        (line, boss.get("line_ms").and_then(Value::as_i64))
    };
    assert_eq!(which(), (None, None));
    let answer = |ms: u64, text: &str| LogEntry { ms, turn_id: Some(9), ..line(LogKind::Assistant, text) };
    set(&f, |st| st.log.push(answer(70, "다 했어요")));
    assert_eq!(which(), (Some(("last", "다 했어요".into())), Some(70)));
    // A turn that did nothing yet has nothing newer to tell.
    set(&f, |st| st.status = Status::Running);
    assert_eq!(which().0.unwrap().0, "last");
    running(&f, vec![line(LogKind::Thinking, "x")]);
    assert_eq!(which(), (Some(("now", "생각 중".into())), None));
    boss_asks(&f, 900, 905, &[]);
    boss_asks(&f, 900, 902, &[]);
    boss_asks(&f, 900, 901, &[]);
    {
        let mut s = f.rt.lock();
        for (id, question, default) in
            [(905, "나중 질문", None), (902, "\n  **먼저** 물은 것\n둘째 줄", None), (901, "안 막는 질문", Some("a"))]
        {
            let q = s.requests.get_mut(&id).unwrap();
            q.created_ms = id as i64;
            let ask = q.ask.as_mut().unwrap();
            (ask.question, ask.default) = (question.into(), default.map(String::from));
        }
    }
    assert_eq!(which(), (Some(("asks", "먼저 물은 것".into())), Some(902)));
}

/// 2nd round, 가.3: the newest answer's first line, without the head of a sent one.
#[test]
fn last_is_the_first_line_of_the_newest_answer() {
    let f = fixture();
    let said = |lines: Vec<LogEntry>| {
        set(&f, |st| {
            st.status = Status::Idle;
            st.log = (10..).zip(lines).map(|(seq, e)| LogEntry { seq, ..e }).collect();
        });
        let boss = boss(&f);
        boss.get("last").map(|last| (last.as_str().unwrap().to_string(), boss.get("line_ms").cloned()))
    };
    let text = |s: &str| said(vec![line(LogKind::Assistant, s)]).map(|(last, _)| last);
    let long = "가".repeat(70);
    let cut = format!("{}…", "가".repeat(59));
    for (written, last) in [
        ("  \n\n끝났어요\n둘째 줄", Some("끝났어요")),
        ("## 결론: **통과**\n까닭", Some("결론: 통과")),
        ("---\n- `a.rs`를 고쳤어요", Some("a.rs를 고쳤어요")),
        ("숨은\u{202e} 글자\u{200b}", Some("숨은 글자")),
        (&long, Some(cut.as_str())),
        ("```rust\nfn main() {}\n```\n설명", Some("코드")),
        ("~~~\nx", Some("코드")),
        ("```chart\n{}\n```", Some("그림")),
        ("```mermaid\nflowchart TD\n```", Some("그림")),
        (" \n", None),
    ] {
        assert_eq!(text(written).as_deref(), last, "{written:?}");
    }
    let sent = |body: &str, ms: u64| LogEntry {
        ms,
        req_id: Some(5),
        turn_req: Some(5),
        peer: Some("a: b".into()),
        ..line(LogKind::ReplyOut, &format!("→ a: b (req 5): {body}"))
    };
    let at = |last: &str, ms: u64| Some((last.to_string(), (ms > 0).then(|| json!(ms))));
    assert_eq!(said(vec![sent("보냈어요\n더", 7)]), at("보냈어요", 7));
    assert_eq!(said(vec![sent("옛날 줄", 0)]), at("옛날 줄", 0), "when isn't known");
    // What it wrote after it answered folds under that answer.
    let after = LogEntry { ms: 9, ..line(LogKind::Assistant, "head에게 답했어요") };
    assert_eq!(said(vec![sent("보냈어요", 7), after.clone()]), at("보냈어요", 7));
    // One that has nothing on it, and what is no answer, are passed over.
    let error = LogEntry { ms: 9, ..line(LogKind::Error, "no folder /home/me") };
    let blank = LogEntry { ms: 9, turn_id: Some(8), ..line(LogKind::Assistant, "\n") };
    let asked = LogEntry { ms: 9, ..line(LogKind::SendOut, "→ qa (req 6): 봐 주세요") };
    assert_eq!(said(vec![line(LogKind::Assistant, "앞의 답"), error, blank, asked]), at("앞의 답", 0));
}

/// 2nd round, 가.3: the edges the app draws lit (`canvas_live`): of open requests between agents.
#[test]
fn live_has_the_edges_of_open_requests() {
    let (f, others) = fixture_with_nodes(4);
    assert!(brief(&f, "").get("live").is_none(), "left out when there is none");
    let (a, b, c, d) = (others[0], others[1], others[2], others[3]);
    {
        let mut s = f.rt.lock();
        group(&mut s.graph, 50, &[a, b]);
        let mut open = |id: u64, from: Party, to: u64, open: bool| {
            s.requests.insert(id, Request { id, from, to, open, content: "x".into(), ..Default::default() });
        };
        open(1, Party::User, c, true);
        open(2, Party::Node(f.node), a, true);
        open(3, Party::Node(f.node), b, true);
        open(4, Party::Node(a), b, true);
        open(5, Party::Node(c), d, false);
        open(6, Party::Node(b), f.node, true);
    }
    boss_asks(&f, 900, 901, &[]);
    assert_eq!(brief(&f, "")["live"], json!([[f.node, 50], [50, f.node]]));
}

/// Makes the agents one group.
fn group(g: &mut Graph, id: u64, members: &[u64]) {
    g.groups.push(crate::model::Group { id, name: "dev".into(), members: members.into(), ..Default::default() });
    for member in members {
        g.node_mut(*member).unwrap().group = Some(id);
    }
}

/// 2nd round, 가.2.
#[test]
fn a_map_has_the_places_the_app_draws_and_a_new_rev_when_they_change() {
    let (f, others) = fixture_with_nodes(3);
    let map = || call(&f, "GET", &format!("/api/g/{}/map", gid(&f))).unwrap();
    let (a, b, c) = (others[0], others[1], others[2]);
    let change = |change: &dyn Fn(&mut Graph)| change(&mut f.rt.lock().graph);
    change(&|g| {
        group(g, 50, &[b, a]);
        for (id, x, y) in [(f.node, 392.4, 40.6), (a, 10., 500.), (b, 30.5, -7.), (c, 0., 0.)] {
            let n = g.node_mut(id).unwrap();
            (n.x, n.y) = (x, y);
        }
        for (from, to) in [(50, c), (f.node, 50)] {
            g.edges.push(crate::model::Edge { from, to });
        }
    });
    let first = map();
    let rev = first["rev"].as_str().unwrap().to_string();
    assert_eq!(rev.len(), 8);
    let expected = json!({
        "rev": rev,
        "groups": [{ "id": 50, "name": "dev", "members": [b, a] }],
        "edges": [[f.node, 50], [50, c]],
        "places": [[f.node, 392, 41], [c, 0, 0], [50, 10, -7]],
    });
    assert_eq!(first, expected);
    // What an agent does, its name and its role are no part of it.
    set(&f, |st| st.status = Status::Running);
    change(&|g| {
        let n = g.node_mut(c).unwrap();
        (n.name, n.description) = ("other".into(), "role".into());
    });
    assert_eq!(map(), first);
    let mut last = rev;
    type Step<'a> = (&'a str, &'a dyn Fn(&mut Graph));
    let steps: [Step; 5] = [
        ("an edge", &|g| g.edges.truncate(1)),
        ("a place", &|g| g.node_mut(c).unwrap().x = 5.),
        ("an archived member's place", &|g| g.node_mut(a).unwrap().archived = true),
        ("a group's members", &|g| g.groups[0].members.reverse()),
        ("a group's name", &|g| g.groups[0].name = "qa".into()),
    ];
    for (what, step) in steps {
        change(step);
        let now = map()["rev"].as_str().unwrap().to_string();
        assert_ne!(now, last, "{what}");
        assert_eq!(brief(&f, "")["map"], now.as_str(), "{what}");
        last = now;
    }
    assert_eq!(map()["places"][2], json!([50, 31, -7]), "of those that show");
    change(&|g| g.node_mut(b).unwrap().archived = true);
    assert_eq!(map()["places"].as_array().unwrap().len(), 2, "nobody left in the group");

    let (f, later) = with_an_unopened_graph();
    assert_eq!(call(&f, "GET", &format!("/api/g/{later}/map")).unwrap_err().0, 409);
    assert_eq!(call(&f, "GET", "/api/g/nope/map").unwrap_err().0, 404);
    assert!(f.hub.loaded(&later).is_none(), "looking doesn't open it");
}

/// Criterion 1, and 가.3 of the 2nd round: 20 agents in 8 KB, all at work or all done, with long
/// names, doings and answers, and every edge lit.
#[test]
fn twenty_agents_fit_in_eight_kilobytes() {
    let (f, others) = fixture_with_nodes(19);
    let ids: Vec<u64> = others.into_iter().chain([f.node]).collect();
    {
        let mut s = f.rt.lock();
        for (i, id) in ids.iter().enumerate() {
            // As long as names and doings get: 20 characters, 80 of Korean.
            s.graph.node_mut(*id).unwrap().name = format!("웹 화면과 서버를 함께 보는 담당 {i:02}");
            let st = s.nodes.get_mut(id).unwrap();
            (st.status, st.turns) = (Status::Running, 120);
            let note = Some("바뀐 모듈의 시험을 다시 돌려요 ".repeat(8));
            st.log.push(LogEntry { note, ..line(LogKind::Tool, "$ cargo test") });
        }
        for (i, pair) in ids.windows(2).enumerate() {
            let (from, to, id) = (Party::Node(pair[0]), pair[1], 1000 + i as u64);
            s.requests.insert(id, Request { id, from, to, open: true, ..Default::default() });
        }
    }
    let sizes = || (brief(&f, "").to_string().len(), brief(&f, &format!("node={}", f.node)).to_string().len());
    let working = sizes();
    for id in ids {
        let text = "바뀐모듈의시험을다시돌려요".repeat(8);
        let ms = now_ms() as u64;
        let mut s = f.rt.lock();
        let st = s.nodes.get_mut(&id).unwrap();
        st.status = Status::Idle;
        st.log.push(LogEntry { ms, seq: 9, ..line(LogKind::Assistant, &text) });
    }
    assert_eq!(boss(&f)["last"].as_str().unwrap().chars().count(), 60);
    let done = sizes();
    eprintln!("brief of 20 agents, without and with a chat: at work {working:?}, done {done:?}");
    assert!([working.0, working.1, done.0, done.1].iter().all(|size| *size <= 8 * 1024), "{working:?} {done:?}");
}
