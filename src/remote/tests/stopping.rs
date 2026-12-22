//! A backend that stops while calls arrive: what it said it took is there after a restart, and
//! what comes too late is refused in words, with nothing done.

use super::super::routes::{STOPPED_MEANWHILE, STOPPING};
use super::*;
use crate::runtime::change_gate::CLOSE_WAIT;
use crate::runtime::{InboxItem, MessageIntent, RequestStatus, Status};

type Answer = Result<Value, (u16, String)>;

fn post(f: &Fixture, path: &str, body: Value) -> Answer {
    client(f).call("POST", path, Some(&body)).map_err(refusal)
}

fn refusal(e: anyhow::Error) -> (u16, String) {
    let e = e.downcast::<RemoteApiError>().expect("an answer");
    (e.status, e.message)
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + TEST_TIMEOUT;
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The active graph as the next backend reads it from the disk.
fn restarted(f: &Fixture) -> Arc<Hub> {
    Hub::open(crate::store::Store::in_dir(f.dir.clone())).unwrap()
}

/// A turn that runs on `working` while `waiting` waits. No CLI is started.
fn at_work(f: &Fixture) -> (u64, u64) {
    f.rt.lock().nodes.get_mut(&f.node).unwrap().status = Status::Running;
    let working = f.rt.user_message(f.node, "the task".into()).unwrap().request_id;
    let waiting = f.rt.user_message(f.node, "use tabs".into()).unwrap().request_id;
    let mut s = f.rt.lock();
    s.requests.get_mut(&working).unwrap().started_ms = Some(1);
    let n = s.nodes.get_mut(&f.node).unwrap();
    n.active = Some(working);
    n.current = Some(InboxItem::Request(working));
    n.inbox.retain(|item| *item != InboxItem::Request(working));
    (working, waiting)
}

/// The order that lost words: the last save is done, the server still answers.
#[test]
fn after_the_last_save_changes_are_refused_and_leave_nothing() {
    let f = fixture();
    let (working, waiting) = at_work(&f);
    boss_asks(&f, 900, 901, &[]);
    let gid = f.hub.active().unwrap().id.clone();
    let graphs = f.hub.index().graphs.len();
    f.hub.shutdown();
    let before = serde_json::to_value(&f.rt.lock().requests).unwrap();
    let rev = f.rt.lock().graph_rev;
    let node = f.node;
    for (path, body) in [
        (format!("node/{node}/message"), json!({ "content": "late", "new_request": true })),
        (format!("node/{node}/steer"), json!({ "text": "late", "working_on": working })),
        (format!("node/{node}/steer"), json!({ "request": waiting, "working_on": working })),
        (format!("node/{node}/stop"), json!({})),
        ("question/901/answer".into(), json!({ "text": "late" })),
        (format!("request/{waiting}/edit"), json!({ "content": "late" })),
        (format!("request/{waiting}/cancel"), json!({})),
        ("stop_all".into(), json!({})),
        ("discard".into(), json!({})),
        ("reserve_ids".into(), json!({})),
        ("agent".into(), json!({ "name": "late" })),
    ] {
        let late = Err((503, STOPPING.to_string()));
        assert_eq!(post(&f, &format!("/api/{path}"), body.clone()), late, "{path}");
        assert_eq!(post(&f, &format!("/api/g/{gid}/{path}"), body), late, "{path} of a graph");
    }
    for (method, path) in [("PUT", "/api/graph"), ("PUT", "/api/settings"), ("DELETE", "/api/edge")] {
        let refused = client(&f).call(method, path, Some(&json!({}))).map_err(refusal);
        assert_eq!(refused, Err((503, STOPPING.to_string())), "{method} {path}");
    }
    for op in ["create_graph", "rename_graph", "delete_graph", "set_active"] {
        assert_eq!(post(&f, &format!("/api/store/{op}"), json!({ "id": gid })).unwrap_err().0, 503, "{op}");
    }
    assert_eq!(serde_json::to_value(&f.rt.lock().requests).unwrap(), before);
    assert_eq!(f.rt.lock().graph_rev, rev);
    // Looking is still answered, and so is a second stop.
    assert!(client(&f).call("GET", "/api/graphs", None).is_ok());
    assert_eq!(post(&f, "/api/shutdown", json!({})), Ok(json!({ "ok": true })));

    let next = restarted(&f);
    assert_eq!(next.index().graphs.len(), graphs);
    let rt = next.active().unwrap().rt.clone();
    let s = rt.lock();
    assert!(s.requests[&waiting].content == "use tabs" && s.requests[&waiting].open && s.requests[&901].open);
    assert!(s.requests.values().all(|r| r.content != "late"));
    drop(s);
    next.shutdown();
}

/// Calls the backend was working on when the stop began: it saves after them.
#[test]
fn a_message_and_a_steer_on_their_way_when_the_stop_begins_are_saved() {
    let f = fixture();
    let (working, waiting) = at_work(&f);
    let (message, steered, words) = std::thread::scope(|scope| {
        // Held here, the calls have been let in and have changed nothing yet.
        let held = f.rt.lock();
        let node = f.node;
        let f = &f;
        let message = scope.spawn(move || {
            post(f, &format!("/api/node/{node}/message"), json!({ "content": "in time", "new_request": true }))
        });
        let steer = |body: Value| scope.spawn(move || post(f, &format!("/api/node/{node}/steer"), body));
        let steered = steer(json!({ "request": waiting, "working_on": working }));
        let words = steer(json!({ "text": "and spaces", "working_on": working }));
        wait_until("the calls were let in", || f.hub.gate.running() == 3);
        let stop = scope.spawn(|| f.hub.shutdown());
        wait_until("the stop began", || f.hub.gate.is_closed());
        let late = post(f, &format!("/api/node/{node}/message"), json!({ "content": "late" }));
        assert_eq!(late, Err((503, STOPPING.to_string())), "answered while the others still run");
        assert!(!stop.is_finished());
        drop(held);
        stop.join().unwrap();
        (message.join().unwrap(), steered.join().unwrap(), words.join().unwrap())
    });
    let id = message.expect("taken")["request_id"].as_u64().unwrap();
    assert_eq!((steered, words), (Ok(json!({ "joined": working })), Ok(json!({ "joined": working }))));

    let next = restarted(&f);
    let g = next.active().unwrap();
    {
        let s = g.rt.lock();
        assert_eq!((s.requests[&id].content.as_str(), s.requests[&id].open), ("in time", true));
        assert_eq!(s.requests[&waiting].joined_into, Some(working));
        assert_eq!(s.requests[&waiting].status, RequestStatus::Cancelled);
        assert!(s.requests.values().all(|r| r.content != "late"));
    }
    let (log, _, _) = g.full_log(f.node, 0, usize::MAX).unwrap();
    for text in ["use tabs", "and spaces"] {
        assert!(log.iter().any(|e| e.joined && e.text == text), "{text}");
    }
    next.shutdown();
}

/// Many clients send while the backend stops, in whatever order it turns out.
#[test]
fn every_message_said_to_be_taken_is_there_after_the_restart() {
    let f = fixture();
    let path = format!("/api/node/{}/message", f.node);
    let count = AtomicU64::new(0);
    let stopped = AtomicBool::new(false);
    let sent: Vec<(String, Answer)> = std::thread::scope(|scope| {
        let clients: Vec<_> = (0..6)
            .map(|who| {
                let (f, path, count, stopped) = (&f, &path, &count, &stopped);
                scope.spawn(move || {
                    let mut sent = Vec::new();
                    loop {
                        // Sent after the stop, it is the last one, whatever the answer.
                        let last = stopped.load(Ordering::Relaxed);
                        let text = format!("{who}-{}", sent.len());
                        let answer = post(f, path, json!({ "content": text, "new_request": true }));
                        count.fetch_add(1, Ordering::Relaxed);
                        let refused = answer.is_err();
                        sent.push((text, answer));
                        if refused || last {
                            return sent;
                        }
                    }
                })
            })
            .collect();
        wait_until("messages arrive", || count.load(Ordering::Relaxed) >= 12);
        f.hub.shutdown();
        stopped.store(true, Ordering::Relaxed);
        clients.into_iter().flat_map(|c| c.join().unwrap()).collect()
    });
    let next = restarted(&f);
    let rt = next.active().unwrap().rt.clone();
    let kept: std::collections::HashSet<String> = rt.lock().requests.values().map(|r| r.content.clone()).collect();
    for (text, answer) in &sent {
        match answer {
            Ok(_) => assert!(kept.contains(text), "{text} was taken and is gone"),
            Err(e) => assert!(*e == (503, STOPPING.into()) && !kept.contains(text), "{text}: {e:?}"),
        }
    }
    assert_eq!(sent.iter().filter(|(_, a)| a.is_err()).count(), 6);
    next.shutdown();
}

#[test]
fn a_call_the_stop_did_not_wait_for_is_not_said_to_be_taken() {
    assert!(CLOSE_WAIT < Duration::from_secs(10), "an app that replaces the backend waits this long");
    let f = fixture();
    let answer = std::thread::scope(|scope| {
        let held = f.rt.lock();
        let slow = scope.spawn(|| post(&f, &format!("/api/node/{}/message", f.node), json!({ "content": "slow" })));
        wait_until("the call was let in", || f.hub.gate.running() == 1);
        assert!(!f.hub.gate.close(Duration::ZERO));
        drop(held);
        slow.join().unwrap()
    });
    assert_eq!(answer, Err((503, STOPPED_MEANWHILE.to_string())));
}

/// The app: what the user wrote comes back as an error in the backend's own words (the composer
/// keeps its text then), and what it sends by itself goes to the backend that comes next.
#[test]
fn the_app_hears_the_refusal_and_sends_its_own_actions_again_later() {
    let f = fixture();
    let gid = f.hub.active().unwrap().id.clone();
    let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
    let b = mirror.binding().unwrap().clone();
    wait_until("the ids asked for at the start are there", || {
        let mut g = Graph::default();
        mirror.fill_id_pool(&mut g);
        !g.id_pool.is_empty()
    });
    let waiting = f.rt.user_message(f.node, "waits".into()).unwrap().request_id;
    boss_asks(&f, 900, 901, &[]);
    assert!(f.hub.gate.close(Duration::ZERO));

    let chat = mirror.chat_message(f.node, "words".into(), MessageIntent::NewRequest).unwrap_err();
    assert_eq!(chat.to_string(), STOPPING);
    assert_eq!(mirror.steer(f.node, "words".into(), None, None).unwrap_err().to_string(), STOPPING);
    assert_eq!(mirror.edit_queued(waiting, "words".into()).unwrap_err().to_string(), STOPPING);
    let answer = serde_json::from_value(json!({ "text": "words" })).unwrap();
    match mirror.answer_question(901, answer) {
        Err(crate::runtime::AnswerError::Invalid(why)) => assert_eq!(why, STOPPING),
        other => panic!("{other:?}"),
    }

    // An edit of the graph and an action, sent in the background.
    let mut g = mirror.lock().graph.clone();
    g.node_mut(f.node).unwrap().name = "renamed".into();
    mirror.sync_graph(&g);
    mirror.reset_usage();
    let tries = || f.hub.gate.refused();
    let before = tries();
    wait_until("tried again and again", || tries() >= before + 3);
    assert_eq!(f.rt.lock().graph.node(f.node).unwrap().name, "boss");
    assert_eq!(b.graph_rejections(), 0, "the edit is not taken back");
    f.rt.lock().total_usage.output_tokens = 7;
    f.hub.gate.reopen();
    wait_until("both arrive", || {
        let s = f.rt.lock();
        s.graph.node(f.node).unwrap().name == "renamed" && s.total_usage.output_tokens == 0
    });
    mirror.shutdown();
}
