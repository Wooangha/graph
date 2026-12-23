//! A message, an answer and a retry sent twice with one `client_id` (mobile spec 3.4).

use super::*;
use crate::runtime::RequestStatus;

type Answer = Result<Value, (u16, String)>;

fn post(f: &Fixture, path: &str, body: Value) -> Answer {
    client(f).call("POST", path, Some(&body)).map_err(|e| {
        let e = e.downcast::<RemoteApiError>().expect("an answer");
        (e.status, e.message)
    })
}

fn count(f: &Fixture) -> usize {
    f.rt.lock().requests.len()
}

/// A request of the user that failed.
fn failed(f: &Fixture) -> u64 {
    let id = f.rt.user_message(f.node, "the task".into()).unwrap().request_id;
    let mut s = f.rt.lock();
    let r = s.requests.get_mut(&id).unwrap();
    (r.open, r.status) = (false, RequestStatus::Error);
    s.nodes.get_mut(&f.node).unwrap().inbox.clear();
    id
}

/// The three calls that take a `client_id`, with a body each.
fn calls(f: &Fixture) -> [(String, Value); 3] {
    let failed = failed(f);
    boss_asks(f, 900, 901, &[]);
    [
        (format!("node/{}/message", f.node), json!({ "content": "hi", "new_request": true })),
        ("question/901/answer".into(), json!({ "text": "yes" })),
        (format!("request/{failed}/retry"), json!({})),
    ]
}

fn with_id(body: &Value, id: &str) -> Value {
    let mut body = body.clone();
    body["client_id"] = id.into();
    body
}

#[test]
fn sent_again_with_its_id_it_is_made_once_and_gets_the_first_answer() {
    let f = fixture();
    let gid = f.hub.active().unwrap().id.clone();
    for (path, body) in calls(&f) {
        let body = with_id(&body, &path);
        let first = post(&f, &format!("/api/g/{gid}/{path}"), body.clone()).expect(&path);
        assert_eq!(first["ok"], true);
        let made = count(&f);
        // Another route to the same graph is the same call.
        for route in [format!("/api/g/{gid}/{path}"), format!("/api/{path}")] {
            assert_eq!(post(&f, &route, body.clone()), Ok(first.clone()), "{route}");
        }
        assert_eq!(count(&f), made, "{path}");
        let mut other = body.clone();
        other["content"] = "something else".into();
        assert_eq!(post(&f, &format!("/api/{path}"), other).unwrap_err().0, 400, "{path}");
        assert_eq!(count(&f), made);
    }
    // One id for two different things.
    let path = format!("/api/node/{}/message", f.node);
    let one = json!({ "client_id": "question/901/answer", "text": "yes" });
    assert_eq!(post(&f, &path, one).unwrap_err().0, 400);
    for id in [json!(5), json!("x".repeat(201))] {
        assert_eq!(post(&f, &path, json!({ "client_id": id, "content": "hi" })).unwrap_err().0, 400);
    }
    // Without an id every message is one of its own, as before.
    let made = count(&f);
    let sent = |_| post(&f, &path, json!({ "content": "hi", "new_request": true })).unwrap()["request_id"].clone();
    let [a, b] = [0, 1].map(sent);
    assert!(a != b && count(&f) == made + 2);
}

/// Two of the same on their way at once: held here, neither has changed anything yet.
#[test]
fn sent_twice_at_once_it_is_made_once() {
    let f = fixture();
    for (path, body) in calls(&f) {
        let before = count(&f);
        let answers: Vec<Answer> = std::thread::scope(|scope| {
            let held = f.rt.lock();
            let send = || post(&f, &format!("/api/{path}"), with_id(&body, &path));
            let sent = [scope.spawn(send), scope.spawn(send)];
            let deadline = Instant::now() + TEST_TIMEOUT;
            while f.hub.gate.running() < 2 {
                assert!(Instant::now() < deadline, "both were let in");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(50));
            drop(held);
            sent.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(answers[0].is_ok() && answers[0] == answers[1], "{path}: {answers:?}");
        let made = usize::from(!path.contains("question"));
        assert_eq!(count(&f), before + made, "{path}");
        // Without a `client_id` both make one: the test does send two.
        if made == 1 {
            for _ in 0..2 {
                post(&f, &format!("/api/{path}"), body.clone()).expect(&path);
            }
            assert_eq!(count(&f), before + 3, "{path}");
        }
    }
}

#[test]
fn a_refused_call_is_made_when_it_is_sent_again() {
    let f = fixture();
    // At work: an idle agent without turns would refuse the message.
    f.rt.lock().nodes.get_mut(&f.node).unwrap().status = crate::runtime::Status::Running;
    let id = f.rt.user_message(f.node, "the task".into()).unwrap().request_id;
    let retry = || post(&f, &format!("/api/request/{id}/retry"), json!({ "client_id": "r" }));
    assert_eq!(retry().unwrap_err().0, 409, "still open");
    {
        let mut s = f.rt.lock();
        let r = s.requests.get_mut(&id).unwrap();
        (r.open, r.status) = (false, RequestStatus::Error);
    }
    let made = retry().expect("made now");
    assert_eq!(retry(), Ok(made));

    // While the backend stops: nothing was made, and nothing is remembered.
    let message = || post(&f, &format!("/api/node/{}/message", f.node), json!({ "client_id": "m", "content": "hi" }));
    f.hub.gate.close(Duration::ZERO);
    let before = count(&f);
    assert_eq!(message().unwrap_err().0, 503);
    assert_eq!(count(&f), before);
    f.hub.gate.reopen();
    assert!(message().is_ok() && message().is_ok());
    assert_eq!(count(&f), before + 1);
}

/// The first answer is kept while the backend stops, but nobody is told that a change was taken
/// that the last save may not have.
#[test]
fn an_answer_the_last_save_may_miss_is_not_given_out_either() {
    let f = fixture();
    let path = format!("/api/node/{}/message", f.node);
    let answers: Vec<Answer> = std::thread::scope(|scope| {
        let held = f.rt.lock();
        let send = || post(&f, &path, json!({ "client_id": "m", "content": "slow" }));
        let sent = [scope.spawn(send), scope.spawn(send)];
        let deadline = Instant::now() + TEST_TIMEOUT;
        while f.hub.gate.running() < 2 {
            assert!(Instant::now() < deadline, "both were let in");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!f.hub.gate.close(Duration::ZERO));
        drop(held);
        sent.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let unsure = Err((503, super::super::routes::STOPPED_MEANWHILE.to_string()));
    assert_eq!(answers, [unsure.clone(), unsure]);
    f.hub.gate.reopen();
}
