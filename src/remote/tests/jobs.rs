//! What was asked for, on both ports (docs/phone-screens-spec.md 2.3 to 2.7): `jobs`, `talk`,
//! `does` and `says` of `brief`, the flow of a request, and the newest answers.

use super::brief::{boss, brief, call, gid, line, running, set, waits, with_an_unopened_graph};
use super::phone::{Phones, phones};
use super::*;
use crate::runtime::{Ask, AskOutcome, LogEntry, Request, RequestStatus, Status};

fn put(f: &Fixture, requests: impl IntoIterator<Item = Request>) {
    let mut s = f.rt.lock();
    s.requests.extend(requests.into_iter().map(|r| (r.id, r)));
    drop(s);
    f.rt.bump();
}

/// An open request of the user's.
fn mine(id: u64, to: u64) -> Request {
    let content = format!("부탁 {id}");
    Request { id, to, content, open: true, created_ms: id as i64, ..Default::default() }
}

/// An open request `from` made for `parent`.
fn part(id: u64, from: u64, to: u64, parent: u64) -> Request {
    let content = format!("시험 {id}번을 돌려 주세요.");
    Request { from: Party::Node(from), parent: Some(parent), content, ..mine(id, to) }
}

fn ended(r: Request, status: RequestStatus) -> Request {
    let reply = Some(format!("답 {}", r.id));
    Request { open: false, status, reply, finished_ms: Some(r.id as i64 + 1000), ..r }
}

fn asked(r: Request, to_user: bool) -> Request {
    Request { ask: Some(Ask { to_user, question: "**어느** 쪽?\n둘째 줄".into(), ..Default::default() }), ..r }
}

fn flow(f: &Fixture, id: u64) -> super::brief::Answer {
    call(f, "GET", &format!("/api/g/{}/request/{id}/flow", gid(f)))
}

/// The field `key` of each job, with its number.
fn each(v: &Value, key: &str) -> Vec<(u64, Value)> {
    let jobs = v["jobs"].as_array().map(Vec::as_slice).unwrap_or_default();
    jobs.iter().map(|j| (j["id"].as_u64().unwrap(), j.get(key).cloned().unwrap_or_default())).collect()
}

fn states(v: &Value) -> Vec<(u64, String)> {
    each(v, "state").into_iter().map(|(id, state)| (id, state.as_str().unwrap().into())).collect()
}

fn is(list: &[(u64, &str)]) -> Vec<(u64, String)> {
    list.iter().map(|(id, state)| (*id, state.to_string())).collect()
}

/// 2.7, 3: what each request is to the others, and how it goes.
#[test]
fn jobs_tell_who_asked_whom_for_what_and_how_it_goes() {
    let (f, others) = fixture_with_nodes(3);
    let (user, a, b, c, d) = (1, f.node, others[0], others[1], others[2]);
    assert!(brief(&f, "").get("jobs").is_none() && brief(&f, "").get("talk").is_none(), "nothing was asked for");
    put(&f, [mine(user, a), part(2, a, b, 1), part(3, b, c, 2), part(4, a, d, 1)]);
    {
        let mut s = f.rt.lock();
        let st = s.nodes.get_mut(&c).unwrap();
        (st.status, st.active) = (Status::Running, Some(3));
        // At something else: an idle one would take it and refuse it, as it has no turns.
        let st = s.nodes.get_mut(&d).unwrap();
        st.status = Status::Running;
        st.inbox.push_back(InboxItem::Request(4));
        s.requests.get_mut(&3).unwrap().title = Some("나".repeat(40));
    }
    let v = brief(&f, "");
    assert_eq!(states(&v), is(&[(1, "waiting"), (2, "waiting"), (3, "running"), (4, "queued")]));
    let job = |id: u64| v["jobs"].as_array().unwrap().iter().find(|j| j["id"] == id).unwrap().clone();
    let first = json!({ "id": 1, "root": 1, "to": a, "title": "부탁 1", "ms": 1, "state": "waiting" });
    assert_eq!(job(1), first, "what isn't so is left out");
    let title = format!("{}…", "나".repeat(31));
    let third = json!({ "id": 3, "root": 1, "up": 2, "from": b, "to": c, "title": title, "ms": 3, "state": "running" });
    assert_eq!(job(3), third);
    // It began once: a limit, a retry or a restart put it back.
    f.rt.lock().requests.get_mut(&4).unwrap().started_ms = Some(9);
    assert_eq!(states(&brief(&f, ""))[3], (4, "waiting".into()));

    // Its parent let go of it, or is long gone.
    f.rt.lock().requests.get_mut(&4).unwrap().parent = Some(0);
    let gone = Request { parent: Some(777), ..part(5, a, d, 0) };
    put(&f, [gone]);
    let v = brief(&f, "");
    assert_eq!(each(&v, "root")[3..], [(4, json!(4)), (5, json!(5))]);
    assert!(each(&v, "up")[3..].iter().all(|(_, up)| up.is_null()));

    // Questions to the user, and what an old backend sent to agent 0, are no work of an agent's;
    // a question to another agent is. Words that joined a request are in that one.
    let joined = Request { joined_into: Some(1), ..ended(mine(8, a), RequestStatus::Answered) };
    put(&f, [asked(part(6, a, 0, 1), true), part(7, a, 0, 1), joined, asked(part(9, a, b, 1), false)]);
    let v = brief(&f, "");
    assert_eq!(states(&v).iter().map(|(id, _)| *id).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 9]);
    assert_eq!(each(&v, "title")[5], (9, json!("어느 쪽?")));

    // Closed ones: in the flow all of them, in the brief two that were done.
    let mut s = f.rt.lock();
    s.requests.retain(|id, _| *id <= 3);
    drop(s);
    put(
        &f,
        [
            ended(part(10, a, b, 1), RequestStatus::Answered),
            ended(part(11, a, b, 1), RequestStatus::Error),
            ended(part(12, a, b, 1), RequestStatus::Interrupted),
            ended(part(13, a, b, 1), RequestStatus::Cancelled),
            ended(part(14, a, b, 1), RequestStatus::Answered),
            ended(part(15, a, b, 1), RequestStatus::Answered),
            // Not asked for by the user's own request.
            ended(part(16, b, c, 2), RequestStatus::Answered),
            ended(asked(part(17, a, 0, 1), true), RequestStatus::Answered),
        ],
    );
    let v = brief(&f, "");
    let short = [(1, "waiting"), (2, "waiting"), (3, "running"), (14, "done"), (15, "done")];
    assert_eq!(states(&v), is(&short));
    assert_eq!(each(&v, "end")[3], (14, json!(1014)));
    assert_eq!(each(&v, "done")[..2], [(1, json!(7)), (2, Value::Null)], "of the user's own only, failed ones too");
    let v = flow(&f, 1).unwrap();
    let all = [
        (1, "waiting"),
        (2, "waiting"),
        (3, "running"),
        (10, "done"),
        (11, "failed"),
        (12, "stopped"),
        (13, "stopped"),
        (14, "done"),
        (15, "done"),
        (16, "done"),
    ];
    assert_eq!(states(&v), is(&all));
    assert!(each(&v, "done").iter().all(|(_, done)| done.is_null()) && v.get("more").is_none(), "{v}");
}

/// 2.7, 3 and 7: a broken file whose parents go round ends, and each has the same root.
#[test]
fn parents_that_go_round_come_to_an_end() {
    let (f, others) = fixture_with_nodes(1);
    let (a, b) = (f.node, others[0]);
    // 5 → 7 → 6 → 5, with 8 below 7 and 9 its own parent.
    put(&f, [part(5, a, b, 7), part(7, a, b, 6), part(6, a, b, 5), part(8, a, b, 7), part(9, a, b, 9)]);
    let roots = [(5, json!(5)), (6, json!(5)), (7, json!(5)), (8, json!(5)), (9, json!(9))];
    assert_eq!(each(&brief(&f, ""), "root"), roots);
    let numbers = |id| each(&flow(&f, id).unwrap(), "id").iter().map(|(id, _)| *id).collect::<Vec<_>>();
    assert_eq!((numbers(5), numbers(8), numbers(9)), (vec![5, 6, 7, 8], vec![8], vec![9]));
    assert_eq!(each(&flow(&f, 7).unwrap(), "root"), roots[..4]);
    // A user's request in it, and one that was answered.
    f.rt.lock().requests.get_mut(&5).unwrap().from = Party::User;
    put(&f, [ended(part(10, a, b, 6), RequestStatus::Answered)]);
    assert_eq!(each(&brief(&f, ""), "done")[0], (5, json!(1)));
    put(&f, [ended(Request { parent: Some(7), ..mine(5, a) }, RequestStatus::Answered)]);
    let reply = &f.hub.inbox().replies[0];
    assert_eq!((reply.id, reply.jobs, reply.agents), (5, 4, 1));
}

/// 2.7, 4.
#[test]
fn a_brief_keeps_the_jobs_that_matter_and_counts_the_rest() {
    let (f, others) = fixture_with_nodes(3);
    let a = f.node;
    // Seven of the user's, thirty-three of the agents': some below the user's, some below those.
    put(&f, (1..=7).map(|id| mine(id, a)));
    put(&f, (8..=20).map(|id| part(id, a, others[0], 1)));
    put(&f, (21..=40).map(|id| part(id, others[0], others[1], 8)));
    put(&f, (41..=45).map(|id| ended(part(id, a, others[0], 1), RequestStatus::Answered)));
    let work = |id: u64, on: u64| {
        let mut s = f.rt.lock();
        let st = s.nodes.get_mut(&id).unwrap();
        (st.status, st.active) = (Status::Running, Some(on));
    };
    work(others[1], 22);
    work(others[0], 9);
    let v = brief(&f, "");
    let shown: Vec<u64> = states(&v).into_iter().map(|(id, _)| id).collect();
    // The user's newest five, the two at work, the newest of those right below the user's; then
    // the two that were done last.
    assert_eq!(shown, [3, 4, 5, 6, 7, 9, 16, 17, 18, 19, 20, 22, 44, 45]);
    assert_eq!(v["more_jobs"], 28);
    // Time that passes changes nothing.
    let tag = v["tag"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(30));
    for _ in 0..5 {
        assert_eq!(brief(&f, &format!("tag={tag}")), json!({ "same": true }));
    }
    // One more is another answer.
    put(&f, [part(50, others[0], others[1], 8)]);
    assert_eq!(brief(&f, &format!("tag={tag}"))["more_jobs"], 29);
}

/// 2.7, 7.
#[test]
fn a_flow_has_two_hundred_of_one_request_and_nobody_elses() {
    let (f, others) = fixture_with_nodes(1);
    let (a, b) = (f.node, others[0]);
    put(&f, [mine(1, a), mine(2, a), part(3, a, b, 2)]);
    put(&f, (10..209).map(|id| ended(part(id, a, b, 1), RequestStatus::Answered)));
    let v = flow(&f, 1).unwrap();
    assert_eq!((v["id"].as_u64(), v["jobs"].as_array().unwrap().len(), v.get("more")), (Some(1), 200, None));
    assert!(each(&v, "root").iter().all(|(_, root)| *root == 1));
    put(&f, [part(300, a, b, 1), part(301, a, b, 300)]);
    let v = flow(&f, 1).unwrap();
    assert_eq!((v["jobs"].as_array().unwrap().len(), &v["more"]), (200, &json!(2)));
    assert_eq!(flow(&f, 2).unwrap()["jobs"].as_array().unwrap().len(), 2);
    let whole = "제".repeat(40);
    f.rt.lock().requests.get_mut(&300).unwrap().title = Some(whole.clone());
    assert_eq!(each(&flow(&f, 300).unwrap(), "title")[0], (300, json!(whole)));

    let joined = Request { joined_into: Some(1), ..ended(mine(400, a), RequestStatus::Answered) };
    put(&f, [asked(part(401, a, 0, 1), true), part(402, a, 0, 1), joined]);
    for id in [0, 5, 400, 401, 402] {
        assert_eq!(flow(&f, id).unwrap_err().0, 404, "{id}");
    }
    assert_eq!(call(&f, "GET", &format!("/api/g/{}/request/x/flow", gid(&f))).unwrap_err().0, 400);
    let (f, later) = with_an_unopened_graph();
    assert_eq!(call(&f, "GET", &format!("/api/g/{later}/request/1/flow")).unwrap_err().0, 409);
    assert_eq!(call(&f, "GET", "/api/g/nope/request/1/flow").unwrap_err().0, 404);
    assert!(f.hub.loaded(&later).is_none(), "looking doesn't open it");
}

/// 2.7, 9.
#[test]
fn talk_is_whom_the_user_spoke_to_last() {
    let (f, others) = fixture_with_nodes(2);
    let talk = || brief(&f, "").get("talk").cloned();
    put(&f, [part(1, others[0], others[1], 0)]);
    assert_eq!(talk(), None);
    put(&f, [mine(2, f.node), ended(mine(3, others[0]), RequestStatus::Cancelled), mine(4, 999)]);
    put(&f, [part(5, f.node, others[1], 2)]);
    assert_eq!(talk(), Some(json!(others[0])), "the last one went to an agent that is gone");
    f.rt.set_archived(others[0], true);
    assert_eq!(talk(), Some(json!(f.node)));
}

/// 2.7, 6: each row of the table, whatever the CLI calls it.
#[test]
fn does_says_what_a_tool_is_for() {
    let f = fixture();
    let table = [
        ("Bash PowerShell shell run_command command exec_command", "명령 실행 중"),
        ("Read read_file view_file NotebookRead", "파일 읽는 중"),
        ("Grep Glob LS grep_search find_by_name list_dir", "파일 찾는 중"),
        (
            "Edit Write write_file edit_file MultiEdit NotebookEdit replace_file_content apply_patch write_to_file",
            "파일 고치는 중",
        ),
        (
            "WebSearch WebFetch web_search search_web read_url_content http_get open_browser_url browser_subagent \
             browser_click read_browser_page",
            "웹에서 찾는 중",
        ),
        ("send_message mcp__graph__send_message post_group", "일 맡기는 중"),
        ("notify", "소식 전하는 중"),
        ("reply_message", "답 보내는 중"),
        ("ask", "물어보는 중"),
        (
            "spawn_node spawn_group add_member archive_node archive_group create_graph mcp__graph__edit_graph",
            "그래프 고치는 중",
        ),
        ("TodoWrite mcp__other__read list_peers", "도구 쓰는 중"),
    ];
    let does = || boss(&f)["does"].as_str().unwrap().to_string();
    for (tool, words) in table.iter().flat_map(|(tools, words)| tools.split_whitespace().map(move |tool| (tool, words)))
    {
        // Antigravity puts an address after the name.
        for name in [tool.to_string(), format!("{tool} https://example.com")] {
            running(&f, vec![LogEntry { tool_name: Some(name.clone()), ..line(LogKind::Tool, "$ x") }]);
            assert_eq!(does(), *words, "{name}");
        }
    }
    let tool = || LogEntry { tool_name: Some("Bash".into()), ..line(LogKind::Tool, "$ x") };
    for (lines, words) in [
        (vec![], "생각하는 중"),
        (vec![line(LogKind::Tool, "$ x")], "도구 쓰는 중"),
        (vec![tool(), line(LogKind::ToolResult, "x")], "명령 실행 중"),
        (vec![tool(), line(LogKind::Thinking, "x")], "생각하는 중"),
        (vec![tool(), line(LogKind::Assistant, "x")], "답 쓰는 중"),
        (vec![LogEntry { turn_id: Some(9), ..tool() }], "생각하는 중"),
    ] {
        running(&f, lines);
        assert_eq!(does(), words);
    }
    running(&f, vec![tool()]);
    set(&f, |st| st.draft = Some(line(LogKind::Assistant, "쓰던 글")));
    let b = boss(&f);
    assert_eq!((&b["does"], b.get("says")), (&json!("답 쓰는 중"), None), "a draft is not said yet");
    set(&f, |st| st.status = Status::Idle);
    assert!(boss(&f).get("does").is_none(), "no turn runs");
}

/// 2.7, 5: the last thing said in the turn, of the eight who spoke last.
#[test]
fn says_is_the_last_thing_said_in_the_turn_of_eight_agents() {
    let f = fixture();
    let says = || boss(&f).get("says").cloned();
    let tool = || LogEntry { tool_name: Some("Bash".into()), ..line(LogKind::Tool, "$ x") };
    running(&f, vec![LogEntry { turn_id: Some(9), ..line(LogKind::Assistant, "앞 턴") }, tool()]);
    assert_eq!(says(), None);
    running(&f, vec![line(LogKind::Assistant, "하나"), line(LogKind::Assistant, "\n**둘**\n셋"), tool()]);
    assert_eq!(says(), Some(json!("둘")));
    running(&f, vec![line(LogKind::Assistant, &"가".repeat(61))]);
    assert_eq!(says(), Some(json!(format!("{}…", "가".repeat(59)))));
    running(&f, vec![line(LogKind::Assistant, "```\nx\n```\n")]);
    assert_eq!(says(), Some(json!("코드")));

    let (f, others) = fixture_with_nodes(9);
    let speak = |id: u64, ms: u64| {
        let mut s = f.rt.lock();
        let st = s.nodes.get_mut(&id).unwrap();
        st.status = Status::Running;
        st.log.push(LogEntry { ms, ..line(LogKind::Assistant, "말") });
    };
    let who = || -> Vec<u64> {
        let b = brief(&f, "");
        let nodes = b["nodes"].as_array().unwrap().iter();
        nodes.filter(|n| n.get("says").is_some()).map(|n| n["id"].as_u64().unwrap()).collect()
    };
    for id in &others {
        speak(*id, 5);
    }
    assert_eq!(who(), others[1..], "nine at once: the larger numbers");
    let tag = brief(&f, "")["tag"].as_str().unwrap().to_string();
    for _ in 0..20 {
        assert_eq!(brief(&f, &format!("tag={tag}")), json!({ "same": true }));
    }
    speak(others[0], 6);
    assert_eq!(who(), [&others[..1], &others[2..]].concat());
}

fn keys(v: &Value) -> Vec<String> {
    let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// 2.7, 5: twenty agents, with every text as long as it gets, on both ports.
#[test]
fn a_brief_of_twenty_agents_stays_small() {
    let p = phones();
    let f = &p.f;
    let mut ids = vec![f.node, p.others[0]];
    {
        let mut s = f.rt.lock();
        ids.extend((0..18).map(|_| s.graph.add_agent(Runtime::ClaudeCli, 0., 0.)));
        let graph = s.graph.clone();
        drop(s);
        f.rt.sync_graph(&graph);
    }
    let now = chrono::Utc::now().timestamp_millis();
    let long = |from: u32, n: u32| (from..from + n).filter_map(char::from_u32).collect::<String>();
    {
        let mut s = f.rt.lock();
        for id in &ids {
            s.graph.node_mut(*id).unwrap().name = format!("{}{id:03}", long(0xAC00, 17));
        }
        let job = |i: u64, from: u64, to: u64, up: Option<u64>| Request {
            id: 1000 + i,
            from: if from == 0 { Party::User } else { Party::Node(from) },
            to,
            parent: up.map(|up| 1000 + up),
            title: Some(long(0xB000, 40)),
            content: long(0xB000, 40),
            open: true,
            created_ms: now,
            ..Default::default()
        };
        // One of the user's, nineteen below it, two that were done.
        let mut all = vec![job(1, 0, ids[0], None)];
        all.extend((1..20).map(|i| job(1 + i, ids[i as usize - 1], ids[i as usize], Some(1))));
        all.extend([job(30, ids[0], ids[1], Some(1)), job(31, ids[0], ids[2], Some(1))].map(|r| Request {
            open: false,
            status: RequestStatus::Answered,
            finished_ms: Some(now),
            ..r
        }));
        s.requests = all.into_iter().map(|r| (r.id, r)).collect();
    }
    // The first `working` are at work, the others have answered.
    let sizes = |working: usize, status: Status| {
        let mut s = f.rt.lock();
        for (at, id) in ids.iter().enumerate() {
            let st = s.nodes.get_mut(id).unwrap();
            (st.status, st.turns) = (if at < working { Status::Running } else { status }, 120);
            let turn = st.running_turn();
            let said = LogEntry { ms: now as u64, turn_id: turn, ..line(LogKind::Assistant, &long(0xC000, 70)) };
            let note = Some(long(0xC100, 90));
            let tool = LogEntry { note, tool_name: Some("Edit".into()), turn_id: turn, ..line(LogKind::Tool, "$ x") };
            st.log = (0..)
                .zip([said, tool])
                .map(|(seq, e)| LogEntry { seq, ..e })
                .take(if at < working { 2 } else { 1 })
                .collect();
        }
        drop(s);
        let phone = p.ask("GET", &p.graph("brief"), Value::Null);
        let v = phone.json();
        let nodes = v["nodes"].as_array().unwrap();
        let count = |key: &str| nodes.iter().filter(|n| n.get(key).is_some()).count();
        assert_eq!((nodes.len(), v["jobs"].as_array().unwrap().len()), (20, 14));
        assert_eq!((count("does"), count("says"), count("last")), (working, working.min(8), 20 - working), "{v}");
        let console = p.app("GET", &p.graph("brief"), None).to_string().len();
        let chat = p.ask("GET", &p.graph(&format!("brief?node={}", f.node)), Value::Null).body.len();
        (phone.body.len(), chat, console)
    };
    for (what, working, status) in
        [("all at work", 20, Status::Idle), ("all waiting", 0, Status::Waiting), ("8 at work", 8, Status::Idle)]
    {
        let (phone, chat, console) = sizes(working, status);
        eprintln!("brief of 20 agents, {what}: phone {phone} B, with a chat {chat} B, console {console} B");
        assert!(phone <= 11 * 1024 && chat <= 11 * 1024, "{what}: {phone} {chat}");
        assert!(console <= 16 * 1024, "{what}: {console}");
    }
    let began = Instant::now();
    for _ in 0..20 {
        brief(f, "");
    }
    eprintln!("a brief takes {:?}", began.elapsed() / 20);
}

/// 2.7, 2: texts made to be slow, in every place they are cut and cleaned. The best of three: the
/// computer may be busy, but what is slow by itself is so each time.
#[test]
fn long_texts_hold_nobody_up() {
    let f = fixture();
    let mb = |piece: &str| piece.repeat((1 << 20) / piece.len());
    for text in [mb("*"), mb("["), mb("**a _b "), mb(">"), mb("[a]("), format!("```\n{}", mb("x\n"))] {
        let shown = text[..8].to_string();
        let took = || {
            put(&f, [ended(mine(1, f.node), RequestStatus::Answered), part(2, f.node, 0, 1), mine(3, f.node)]);
            {
                let mut s = f.rt.lock();
                let r = s.requests.get_mut(&1).unwrap();
                (r.content, r.reply) = (text.clone(), Some(text.clone()));
                let ask = Ask { to_user: true, question: text.clone(), ..Default::default() };
                s.requests.get_mut(&2).unwrap().ask = Some(ask);
                s.requests.get_mut(&3).unwrap().content = text.clone();
            }
            running(&f, vec![line(LogKind::Assistant, &text)]);
            // Several texts at once here: the title, what is said, the question.
            let began = Instant::now();
            brief(&f, "");
            let looked = began.elapsed();
            set(&f, |st| st.status = Status::Idle);
            let began = Instant::now();
            brief(&f, "");
            flow(&f, 1).unwrap();
            looked.max(began.elapsed())
        };
        let best = [took(), took(), took()].into_iter().min().unwrap();
        eprintln!("{shown:?}: {best:?}");
        assert!(best < Duration::from_millis(1500), "{shown:?}: {best:?}");
    }
    // Two hundred requests of the worst kind: chosen once, then remembered.
    let slow = format!("{}\n", "[".repeat(3999)).repeat(5);
    let lines = format!("{}\n", "[](".repeat(133)).repeat(20);
    let many = |id: u64| Request {
        content: if id.is_multiple_of(2) { slow.clone() } else { lines.clone() },
        ..part(id, 1, 1, 10)
    };
    f.rt.lock().requests.clear();
    put(&f, [mine(10, f.node)]);
    put(&f, (11..210).map(many));
    let both = || {
        let began = Instant::now();
        call(&f, "GET", &format!("/api/g/{}/requests?limit=200", gid(&f))).unwrap();
        assert_eq!(flow(&f, 10).unwrap()["jobs"].as_array().unwrap().len(), 200);
        began.elapsed()
    };
    let (first, second) = (both(), both());
    eprintln!("200 slow requests: {first:?}, then {second:?}");
    assert!(first < Duration::from_secs(10) && second < Duration::from_secs(1), "{first:?} {second:?}");
}

/// 2.7, 2: the title is of the words the request has now.
#[test]
fn an_edited_message_gets_a_new_title() {
    let f = fixture();
    let id = waits(&f, f.node, "처음 글");
    let title = || each(&brief(&f, ""), "title")[0].1.clone();
    assert_eq!(title(), "처음 글");
    let edit = json!({ "content": "고친 글" });
    client(&f).call("POST", &format!("/api/request/{id}/edit"), Some(&edit)).unwrap();
    assert_eq!(title(), "고친 글");
    let cards = call(&f, "GET", &format!("/api/g/{}/requests", gid(&f))).unwrap();
    assert_eq!(cards["requests"][0]["title"], "고친 글");
}

/// 2.7, 1: a title is there after a restart, and only where there is one.
#[test]
fn a_title_is_saved_and_an_old_file_has_none() {
    let mut f = fixture();
    let titled = Request { title: Some("시험 고치기".into()), ..ended(part(2, 9, 9, 1), RequestStatus::Answered) };
    put(&f, [ended(mine(1, f.node), RequestStatus::Answered), titled]);
    // Chosen and remembered, that isn't saved.
    flow(&f, 1).unwrap();
    f.server.stop();
    f.hub.shutdown();
    let file = std::fs::read_to_string(f.hub.store.graph_path(&gid(&f))).unwrap();
    assert_eq!((file.matches("\"title\"").count(), file.matches("\"kept\"").count()), (1, 0), "{file}");
    f.hub = Hub::open(crate::store::Store::in_dir(f.dir.clone())).unwrap();
    f.rt = f.hub.active().unwrap().rt.clone();
    f.server = RemoteServer::start("127.0.0.1:0", None, f.hub.clone()).unwrap();
    assert_eq!(each(&flow(&f, 1).unwrap(), "title"), [(1, json!("부탁 1")), (2, json!("시험 고치기"))]);
    // An older backend's request has no such field.
    let old: Request = serde_json::from_value(json!({ "id": 1, "to": 1, "content": "x" })).unwrap();
    assert_eq!(old.title, None);
}

/// 2.7, 1: over HTTP nobody gives the user's words another name.
#[test]
fn a_title_in_the_body_of_a_message_is_passed_over() {
    let f = fixture();
    set(&f, |st| st.status = Status::Running);
    let body = json!({ "content": "진짜 글", "title": "가짜 제목" });
    let sent = client(&f).call("POST", &format!("/api/node/{}/message", f.node), Some(&body)).unwrap();
    let id = sent["request_id"].as_u64().unwrap();
    assert_eq!(f.rt.lock().requests[&id].title, None);
    // Not even one that a changed file has.
    f.rt.lock().requests.get_mut(&id).unwrap().title = Some("가짜 제목".into());
    assert_eq!(each(&brief(&f, ""), "title")[0].1, "진짜 글");
}

/// Makes the phones' other graph one with a private agent, `requests` that are over, and work left.
fn fill_the_closed_graph(p: &Phones, requests: impl Fn(u64, u64) -> Vec<Request>) {
    let mut graph = Graph::default();
    let (a, b) = (graph.add_agent(Runtime::ClaudeCli, 0., 0.), graph.add_agent(Runtime::ClaudeCli, 0., 0.));
    for id in [a, b] {
        let n = graph.node_mut(id).unwrap();
        (n.system_prompt, n.workdir) = (format!("{SECRET} instructions"), format!("/{SECRET}/folder"));
        (n.description, n.session_id) = (format!("{SECRET} role"), Some(format!("{SECRET}-session")));
    }
    let requests = requests(a, b);
    let next_req = requests.iter().map(|r| r.id).max().unwrap_or(0);
    let project = crate::model::Project { graph, requests, next_req, ..Default::default() };
    p.f.hub.store.write_state(&p.closed, &serde_json::to_vec(&project).unwrap()).unwrap();
    p.f.hub.store_op("rename_graph", &json!({ "id": p.closed, "name": "closed one" })).unwrap();
}

const SECRET: &str = "M4RKER";

/// A question of `node`'s that closed with its default.
fn defaulted(id: u64, node: u64) -> Request {
    let ask = Ask {
        to_user: true,
        question: "파일 이름은?\n더".into(),
        default: Some("**guide.md**\n더".into()),
        outcome: Some(AskOutcome::Default),
        ..Default::default()
    };
    Request { ask: Some(ask), from: Party::Node(node), to: 0, ..ended(mine(id, 0), RequestStatus::Answered) }
}

/// 2.7, 8 and 10: the fields a phone gets, each of them named, and nothing that is private.
#[test]
fn a_phone_gets_these_fields_of_jobs_and_answers_and_no_others() {
    let p = phones();
    let f = &p.f;
    let (a, b) = (f.node, p.others[0]);
    let error = |r| Request { reply: Some(format!("no folder /{SECRET}/x")), ..ended(r, RequestStatus::Error) };
    // Twelve answers here, with a third agent for one of them; twelve in the closed one.
    let third = {
        let mut s = f.rt.lock();
        for id in [a, b] {
            let n = s.graph.node_mut(id).unwrap();
            (n.system_prompt, n.workdir) = (format!("{SECRET} instructions"), format!("/{SECRET}/folder"));
        }
        let third = s.graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        let graph = s.graph.clone();
        drop(s);
        f.rt.sync_graph(&graph);
        third
    };
    put(f, (1..=12).map(|id| ended(mine(id, a), RequestStatus::Answered)));
    put(f, [ended(part(20, a, b, 12), RequestStatus::Answered), error(part(21, b, third, 20)), part(22, b, a, 12)]);
    put(
        f,
        [defaulted(30, a), mine(31, a), ended(part(32, a, b, 31), RequestStatus::Answered), error(part(33, a, b, 31))],
    );
    let answers = |to: u64| (1..=12).map(move |id| ended(mine(id, to), RequestStatus::Answered));
    fill_the_closed_graph(&p, |a, b| {
        let below = [ended(part(13, a, b, 12), RequestStatus::Answered), error(part(14, a, b, 12)), error(mine(15, a))];
        answers(a).chain(below).collect()
    });
    // At work, with a tool that was given something private.
    let tool = LogEntry {
        tool_name: Some("Bash".into()),
        note: Some(format!("{SECRET} note")),
        ..line(LogKind::Tool, &format!("$ cat {SECRET}"))
    };
    running(f, vec![line(LogKind::Assistant, "시험부터 봅니다"), tool]);
    set(f, |st| {
        st.active = Some(31);
        st.session_id = Some(format!("{SECRET}-session"));
    });
    f.rt.bump();

    let get = |path: &str| {
        let r = p.ask("GET", path, Value::Null);
        assert_eq!(r.status, 200, "{path}: {}", r.body);
        assert!(!r.body.contains(SECRET), "{path}: {}", r.body);
        r.json()
    };
    let inbox = get("/api/inbox");
    let replies = inbox["replies"].as_array().unwrap();
    let of = |graph: &str| replies.iter().filter(|r| r["graph"] == graph).cloned().collect::<Vec<_>>();
    let (open, closed) = (of(&gid(f)), of(&p.closed));
    assert_eq!((open.len(), closed.len()), (10, 10), "the newest of each graph");
    let find = |list: &[Value], id: u64| list.iter().find(|r| r["id"] == id).unwrap().clone();
    let plain = ["created_ms", "finished_ms", "first", "graph", "graph_name", "id", "kind", "name", "node", "title"];
    let with = |more: &[&str]| {
        let mut all: Vec<String> = plain.iter().chain(more).map(|k| k.to_string()).collect();
        all.sort();
        all
    };
    let whole = find(&open, 12);
    assert_eq!(keys(&whole), with(&["agents", "jobs", "who"]));
    assert_eq!((&whole["jobs"], &whole["agents"], &whole["who"]), (&json!(3), &json!(2), &json!([b, third])));
    assert_eq!(
        (&whole["title"], &whole["first"], &whole["created_ms"]),
        (&json!("부탁 12"), &json!("답 12"), &json!(12))
    );
    assert_eq!(keys(&find(&open, 11)), with(&[]), "nobody else worked on it");
    let own = find(&open, 30);
    assert_eq!(keys(&own), with(&[]));
    assert_eq!(
        (&own["kind"], &own["title"], &own["first"]),
        (&json!("default"), &json!("파일 이름은?"), &json!("guide.md"))
    );
    let far = find(&closed, 12);
    assert_eq!(keys(&far), with(&["agents", "jobs"]), "no names are known of a graph that isn't open");
    assert_eq!((&far["jobs"], &far["agents"], &far["graph_name"]), (&json!(2), &json!(1), &json!("closed one")));
    assert!(!closed.iter().any(|r| r["id"] == 15), "an error is no answer");

    let brief = get(&p.graph("brief"));
    let jobs = brief["jobs"].as_array().unwrap();
    assert_eq!(keys(&find(jobs, 31)), ["done", "id", "ms", "root", "state", "title", "to"]);
    assert_eq!(keys(&find(jobs, 32)), ["end", "from", "id", "ms", "root", "state", "title", "to", "up"]);
    assert_eq!(brief["nodes"][0]["does"], "명령 실행 중");
    assert_eq!(brief["nodes"][0]["says"], "시험부터 봅니다");
    assert!(brief["nodes"].as_array().unwrap().iter().all(|n| n.get("now").is_none()));
    assert!(p.app("GET", &p.graph("brief"), None).to_string().contains(SECRET), "the mark is there to be found");
    let flow = get(&p.graph("request/31/flow"));
    assert_eq!(keys(&flow), ["id", "jobs"]);
    let jobs = flow["jobs"].as_array().unwrap();
    assert_eq!(keys(&find(jobs, 31)), ["id", "ms", "root", "state", "title", "to"]);
    assert_eq!(keys(&find(jobs, 33)), ["end", "from", "id", "ms", "root", "state", "title", "to", "up"]);
    assert_eq!(find(jobs, 33)["state"], "failed");
    let cards = p.ask("GET", &p.graph("requests"), Value::Null).json();
    let card = find(cards["requests"].as_array().unwrap(), 32);
    assert_eq!((&card["title"], &card["parent"]), (&json!("시험 32번을 돌려 주세요"), &json!(31)));
    assert_eq!(p.ask("GET", &p.graph("request/32"), Value::Null).json()["title"], "시험 32번을 돌려 주세요");
    for id in [30, 99] {
        assert_eq!(p.ask("GET", &p.graph(&format!("request/{id}/flow")), Value::Null).no(), (404, "missing".into()));
    }
    assert!(f.hub.loaded(&p.closed).is_none(), "reading its answers doesn't open it");
}
