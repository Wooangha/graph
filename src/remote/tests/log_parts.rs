//! The parts of a log and of the requests a screen gets (mobile spec 3.2).

use super::*;
use crate::runtime::{JoinedMessages, LogEntry, Request, RequestStatus, USER_NAME, fold_marks};

fn get(f: &Fixture, path: &str) -> Result<Value, u16> {
    client(f)
        .call("GET", &format!("/api/g/{}/{path}", f.hub.active().unwrap().id), None)
        .map_err(|e| e.downcast::<RemoteApiError>().expect("an answer").status)
}

fn log(f: &Fixture, query: &str) -> Value {
    get(f, &format!("node/{}/log?{query}", f.node)).unwrap()
}

fn seqs(page: &Value) -> Vec<u64> {
    page["entries"].as_array().unwrap().iter().map(|e| e["seq"].as_u64().unwrap()).collect()
}

/// Puts `lines` in the log from line 10 on; what came before is no longer in memory.
fn write(f: &Fixture, lines: Vec<LogEntry>) {
    let mut s = f.rt.lock();
    let st = s.nodes.get_mut(&f.node).unwrap();
    st.log = (10..).zip(lines).map(|(seq, e)| LogEntry { seq, ..e }).collect();
    st.dropped_entries = 10;
}

fn line(kind: LogKind, text: &str) -> LogEntry {
    LogEntry { kind, text: text.into(), ..Default::default() }
}

/// Three turns, each folding in its own way: lines 10 to 18.
fn folded(f: &Fixture) {
    let of = |turn: u64, kind: LogKind, text: &str| LogEntry { turn_id: Some(turn), ..line(kind, text) };
    let turn = |turn: u64, answer: &str, after: &str| {
        let head = LogEntry { req_id: Some(turn), turn_req: Some(turn), ..of(turn, LogKind::RequestIn, "do it") };
        let peer = Some("lead".to_string());
        let text = format!("→ lead (req {turn}): {answer}");
        let reply = LogEntry { req_id: Some(turn), peer, ..of(turn, LogKind::ReplyOut, &text) };
        [head, reply, of(turn, LogKind::Assistant, after)]
    };
    write(f, [turn(1, "the answer", "closing words"), turn(2, "same", "same"), turn(3, "third", "more")].concat());
}

#[test]
fn the_last_lines_those_before_and_one_alone() {
    let f = fixture();
    write(&f, (0..10).map(|i| line(LogKind::System, &i.to_string())).collect());
    let table: &[(&str, std::ops::Range<u64>, bool)] = &[
        ("last=3", 17..20, true),
        ("last=10", 10..20, false),
        ("last=500", 10..20, false),
        ("before=17&limit=3", 14..17, true),
        ("before=13&limit=3", 10..13, false),
        ("before=13", 10..13, false),
        ("before=99&limit=1", 19..20, true),
        ("before=10&limit=3", 0..0, false),
        ("before=0", 0..0, false),
        ("only=12", 12..13, true),
        ("only=10", 10..11, false),
        ("only=99", 0..0, true),
        ("only=3", 0..0, false),
        ("since=18&max_text=5", 18..20, true),
        ("since=20&max_text=5", 0..0, true),
        ("since=0&max_text=5", 10..20, false),
        ("max_text=5", 10..20, false),
    ];
    for (query, lines, older) in table {
        let page = log(&f, query);
        assert_eq!((seqs(&page), &page["older"]), (lines.clone().collect(), &json!(older)), "{query}");
        // What tells where the log is, is there with every part.
        let place = (&page["first_seq"], &page["next_seq"], &page["log_len"], &page["dropped_entries"]);
        assert_eq!(place, (&json!(10), &json!(20), &json!(10), &json!(10)), "{query}");
        assert_eq!(page["reset"], *query == "since=0&max_text=5" || *query == "max_text=5", "{query}");
    }
    // From the last page to the first, each line comes once.
    let mut all = seqs(&log(&f, "last=4"));
    loop {
        let page = log(&f, &format!("before={}&limit=4", all[0]));
        all.splice(0..0, seqs(&page));
        if page["older"] == false {
            break;
        }
    }
    assert_eq!(all, (10..20).collect::<Vec<u64>>());

    for wrong in [
        "last=x",
        "last=",
        "last=0",
        "last=-1",
        "before=x",
        "before=5&limit=0",
        "before=5&limit=x",
        "only=x",
        "max_text=x",
        "since=x&max_text=5",
        "last=5&since=3",
        "last=5&before=9",
        "only=5&last=1",
        "limit=5",
    ] {
        assert_eq!(get(&f, &format!("node/{}/log?{wrong}", f.node)), Err(400), "{wrong}");
    }
    assert_eq!(get(&f, "node/999/log?last=5"), Err(404));
    write(&f, vec![]);
    for query in ["last=5", "before=50", "only=5", "since=0&max_text=5"] {
        let page = log(&f, query);
        assert_eq!((seqs(&page), &page["older"]), (vec![], &json!(false)), "{query}");
    }
}

/// Criterion 2: a call as consoles made it before gets what it got, field by field.
#[test]
fn without_the_new_parameters_the_answer_is_as_before() {
    let f = fixture();
    folded(&f);
    {
        let mut s = f.rt.lock();
        let log = &mut s.nodes.get_mut(&f.node).unwrap().log;
        log[2].details = Some("SECRET".into());
        log[4].text = "long ".repeat(1000);
    }
    for query in ["", "since=0", "since=12", "since=x", "since=19", "since=99", "other=1"] {
        let since: u64 = query.strip_prefix("since=").and_then(|s| s.parse().ok()).unwrap_or(0);
        let s = f.rt.lock();
        let st = &s.nodes[&f.node];
        let marks = fold_marks(&st.log, None);
        assert!(!marks.is_empty());
        let entries: Vec<Value> = st
            .log
            .iter()
            .filter(|e| e.seq >= since)
            .map(|e| {
                let mut v = serde_json::to_value(e).unwrap();
                if let Some(m) = marks.iter().find(|m| m.seq == e.seq) {
                    v["folded_into"] = json!(m.into);
                    v["fold_kind"] = json!(m.kind);
                }
                v
            })
            .collect();
        let before = json!({
            "node": f.node, "entries": entries, "first_seq": 10, "next_seq": 19,
            "reset": !(10..=19).contains(&since), "log_len": 9, "dropped_entries": 10,
        });
        drop(s);
        assert_eq!(log(&f, query).to_string(), before.to_string(), "{query}");
    }
}

#[test]
fn a_line_folds_the_same_in_every_part() {
    let f = fixture();
    folded(&f);
    let marks = |page: &Value| -> Vec<(u64, Value, Value)> {
        let mark = |e: &Value| (e["seq"].as_u64().unwrap(), e["folded_into"].clone(), e["fold_kind"].clone());
        page["entries"].as_array().unwrap().iter().map(mark).collect()
    };
    let whole = marks(&log(&f, ""));
    assert!(whole.iter().filter(|m| !m.1.is_null()).count() >= 3, "{whole:?}");
    for i in 0..whole.len() {
        let seq = whole[i].0;
        // Cutting the texts doesn't change what is the same as what either.
        for cut in ["", "&max_text=1"] {
            assert_eq!(marks(&log(&f, &format!("only={seq}{cut}"))), whole[i..=i], "{seq}");
            assert_eq!(marks(&log(&f, &format!("last={}{cut}", whole.len() - i))), whole[i..], "{seq}");
            assert_eq!(marks(&log(&f, &format!("before={seq}{cut}"))), whole[..i], "{seq}");
        }
        assert_eq!(marks(&log(&f, &format!("since={seq}&max_text=1"))), whole[i..], "{seq}");
    }
}

#[test]
fn max_text_cuts_what_is_neither_the_users_nor_an_answer() {
    let f = fixture();
    let long = "가나다라마바사";
    let peer = |name: &str, kind| LogEntry { peer: Some(name.into()), ..line(kind, long) };
    // Each line, and whether `max_text` cuts it.
    let table = [
        (line(LogKind::ToolResult, long), true),
        (line(LogKind::Thinking, long), true),
        (peer("qa", LogKind::RequestIn), true),
        (peer("qa", LogKind::SendOut), true),
        (peer("qa", LogKind::ReplyIn), true),
        (peer("qa", LogKind::Error), true),
        (line(LogKind::UserIn, long), false),
        (peer(USER_NAME, LogKind::ReplyIn), false),
        (line(LogKind::Assistant, long), false),
        (peer("qa", LogKind::ReplyOut), false),
        (line(LogKind::System, long), false),
        (line(LogKind::Error, long), false),
        (line(LogKind::Tool, long), false),
        (line(LogKind::Thinking, "가나다"), false),
    ];
    write(&f, table.iter().map(|(e, _)| e.clone()).collect());
    for query in ["last=100&max_text=3", "since=10&max_text=3", "before=99&max_text=3"] {
        let page = log(&f, query);
        for (shown, (e, cut)) in page["entries"].as_array().unwrap().iter().zip(&table) {
            let text = if *cut { "가나다" } else { e.text.as_str() };
            assert_eq!(shown["text"], text, "{query} {e:?}");
            assert_eq!(shown.get("cut"), cut.then_some(&json!(true)), "{query} {e:?}");
        }
    }
    let whole = log(&f, "only=10");
    assert_eq!((&whole["entries"][0]["text"], whole["entries"][0].get("cut")), (&json!(long), None));
    assert_eq!(log(&f, "only=10&max_text=3")["entries"][0]["text"], "가나다");

    // `details` holds an agent's whole instructions: `only` has it, `max_text` never.
    write(&f, vec![LogEntry { details: Some("instructions".into()), ..line(LogKind::System, "edited") }]);
    let cut = &log(&f, "last=1&max_text=2000")["entries"][0];
    assert_eq!((&cut["text"], cut.get("details"), &cut["cut"]), (&json!("edited"), None, &json!(true)));
    assert_eq!(log(&f, "only=10")["entries"][0]["details"], "instructions");
}

/// Requests `ids` of the user, answered.
fn requests(f: &Fixture, ids: impl IntoIterator<Item = u64>) {
    let mut s = f.rt.lock();
    s.requests.clear();
    for id in ids {
        let (content, reply) = (format!("요청 {id}"), Some(format!("답 {id}")));
        let status = RequestStatus::Answered;
        s.requests.insert(id, Request { id, to: f.node, content, reply, status, ..Default::default() });
    }
}

/// Message `id` joins request `into`.
fn join(f: &Fixture, id: u64, into: u64, words: &str) {
    let mut s = f.rt.lock();
    s.requests.get_mut(&into).unwrap().added.push(words.into());
    let m = s.requests.get_mut(&id).unwrap();
    (m.content, m.status, m.joined_into) = (words.into(), RequestStatus::Cancelled, Some(into));
}

fn ids(page: &Value) -> Vec<u64> {
    page["requests"].as_array().unwrap().iter().map(|r| r["id"].as_u64().unwrap()).collect()
}

/// Criterion 13.
#[test]
fn words_that_joined_a_request_of_another_page_show_once_and_where_the_app_shows_them() {
    let f = fixture();
    requests(&f, 1..=70);
    // The first page is 70 to 41 without those two that joined.
    join(&f, 60, 5, &"긴 말 ".repeat(300));
    join(&f, 45, 5, "둘째 말");
    join(&f, 39, 38, "이웃");
    f.rt.lock().requests.get_mut(&5).unwrap().added.push("바로 덧붙인 말".into());
    // One whose request no longer has the words keeps its card.
    join(&f, 20, 10, "사라진 말");
    f.rt.lock().requests.get_mut(&10).unwrap().added.clear();

    let mut pages = vec![get(&f, "requests").unwrap()];
    while pages.last().unwrap()["older"] == true {
        let before = *ids(pages.last().unwrap()).last().unwrap();
        pages.push(get(&f, &format!("requests?before={before}")).unwrap());
    }
    assert_eq!(pages.iter().map(|p| ids(p).len()).collect::<Vec<_>>(), [30, 30, 7], "hidden ones don't count");
    let shown: Vec<u64> = pages.iter().flat_map(ids).collect();
    let cards: Vec<&Value> = pages.iter().flat_map(|p| p["requests"].as_array().unwrap()).collect();
    let s = f.rt.lock();
    let app = JoinedMessages::of(s.requests.values());
    assert_eq!(shown, (1..=70).rev().filter(|id| app.shown_in(*id).is_none()).collect::<Vec<u64>>());
    for card in &cards {
        let r = &s.requests[&card["id"].as_u64().unwrap()];
        let from = (!r.added.is_empty()).then(|| json!(app.added_from(r)));
        assert_eq!(card.get("added_from").cloned(), from, "#{}", r.id);
        assert_eq!(card.get("shown_in"), None);
    }
    let card = |id: u64| cards.iter().find(|c| c["id"] == id).unwrap();
    assert_eq!(card(5)["added_from"], json!([60, 45, null]));
    assert_eq!(card(5)["added"][0].as_str().unwrap().chars().count(), 600);
    assert_eq!((&card(5)["added"][1], &card(5)["added_cut"]), (&json!("둘째 말"), &json!(true)));
    assert_eq!((&card(38)["added"], card(38).get("added_cut")), (&json!(["이웃"]), None));
    assert_eq!((&card(20)["joined_into"], &card(20)["content"]), (&json!(10), &json!("사라진 말")));
    drop(s);
    // The whole words, for `전체 보기`.
    let whole = get(&f, "request/5").unwrap();
    assert_eq!(whole["added"][0], "긴 말 ".repeat(300));
    assert!(get(&f, "request/6").unwrap().get("added").is_none());

    // Only hidden ones are left: there is nothing more to ask for.
    requests(&f, 1..=3);
    join(&f, 1, 3, "말");
    let page = get(&f, "requests?limit=2").unwrap();
    assert_eq!((ids(&page), &page["older"]), (vec![3, 2], &json!(false)));
    assert_eq!(get(&f, "requests?limit=1").unwrap()["older"], true);
    assert_eq!(get(&f, "requests?before=1").unwrap(), json!({ "requests": [], "older": false }));
    for wrong in ["limit=0", "limit=x", "before=x"] {
        assert_eq!(get(&f, &format!("requests?{wrong}")), Err(400), "{wrong}");
    }
}

#[test]
fn a_card_has_names_as_in_the_state_and_its_texts_cut() {
    let (f, others) = fixture_with_nodes(1);
    requests(&f, 1..=2);
    boss_asks(&f, 2, 3, &[]);
    {
        let mut s = f.rt.lock();
        let r = s.requests.get_mut(&1).unwrap();
        (r.from, r.content, r.reply) = (Party::Node(others[0]), "가".repeat(601), Some("나".repeat(801)));
        (r.created_ms, r.finished_ms, r.created_at) = (5, Some(9), "12:00:00".into());
        // An agent that is gone goes by its number.
        s.requests.insert(4, Request { id: 4, from: Party::Node(77), to: 78, open: true, ..Default::default() });
    }
    let page = get(&f, "requests").unwrap();
    assert_eq!(ids(&page), [4, 3, 2, 1]);
    let state = client(&f).fetch_state().unwrap();
    for card in page["requests"].as_array().unwrap() {
        let whole = state["requests"].as_array().unwrap().iter().find(|r| r["id"] == card["id"]).unwrap();
        for key in ["from_name", "to_name", "to", "status", "created_at", "created_ms"] {
            assert_eq!(card[key], whole[key], "{key} of {card}");
        }
        assert_eq!(card.get("from_id").unwrap_or(&Value::Null), &whole["from_id"]);
    }
    let card = |i: usize| &page["requests"][i];
    assert_eq!(
        *card(3),
        json!({
            "id": 1, "from_id": others[0], "from_name": "agent-0", "to": f.node, "to_name": "boss",
            "status": "Answered", "created_at": "12:00:00", "created_ms": 5, "finished_ms": 9,
            "title": format!("{}…", "가".repeat(39)),
            "content": "가".repeat(600), "content_cut": true, "reply": "나".repeat(800), "reply_cut": true,
        })
    );
    assert_eq!((&card(1)["ask_user"], &card(1)["to_name"]), (&json!(true), &json!(USER_NAME)));
    assert_eq!((card(2).get("ask_user"), card(2).get("content_cut"), card(2).get("reply_cut")), (None, None, None));
    assert_eq!((&card(0)["from_name"], &card(0)["to_name"]), (&json!("#77"), &json!("#78")));
}

/// Apps from before `added` read the answer, and this one reads an older backend's.
#[test]
fn a_requests_whole_text_is_read_with_and_without_what_joined_it() {
    /// `RequestText` as those apps have it.
    #[derive(serde::Deserialize)]
    #[serde(default)]
    #[derive(Default)]
    struct Before {
        id: u64,
        content: String,
        reply: Option<String>,
        ask: Option<crate::runtime::Ask>,
    }
    let f = fixture();
    requests(&f, 1..=2);
    join(&f, 2, 1, "말");
    let answer = get(&f, "request/1").unwrap();
    let old: Before = serde_json::from_value(answer.clone()).unwrap();
    assert_eq!((old.id, old.content.as_str(), old.reply.as_deref()), (1, "요청 1", Some("답 1")));
    assert!(old.ask.is_none());
    let gid = f.hub.active().unwrap().id.clone();
    let mut text = connect(&f, "pc").request_text(&gid, 1).unwrap().unwrap();
    assert_eq!(text.added, ["말"]);
    text.added.clear();
    let mut older = answer;
    older.as_object_mut().unwrap().remove("added");
    assert_eq!(serde_json::from_value::<crate::inbox::RequestText>(older).unwrap(), text);
}
