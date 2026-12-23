//! A change sent twice is made once (mobile spec 3.4): a client names the change with its own
//! `client_id`, and the same one again gets the first answer. Only what succeeded is remembered,
//! so a change that failed is made when it is sent again.

use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::routes::{ApiResult, api_err};

/// How many answers a graph remembers, and for how long.
const KEPT: usize = 200;
const KEPT_FOR: Duration = Duration::from_secs(600);
/// The longest `client_id`, in characters. Screens make UUIDs.
const MAX_ID_CHARS: usize = 200;

struct Answer {
    id: String,
    /// What was asked for ([`Once::run`]).
    call: u64,
    answer: Value,
    at: Instant,
}

#[derive(Default)]
struct Calls {
    /// Being made now, by id: what was asked for.
    running: HashMap<String, u64>,
    /// Made, oldest first.
    done: VecDeque<Answer>,
}

/// One graph's changes by their `client_id`. A backend that starts again has forgotten them.
#[derive(Default)]
pub struct Once {
    calls: Mutex<Calls>,
    ended: Condvar,
}

/// A change being made. Dropped when it is over, also by a panic, so that nobody waits for good.
struct Running<'a> {
    once: &'a Once,
    id: &'a str,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.once.lock().running.remove(self.id);
        self.once.ended.notify_all();
    }
}

impl Once {
    fn lock(&self) -> MutexGuard<'_, Calls> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes the change `body` asks for at `path` with `act`, which gets the body without its
    /// `client_id`; a body without one is just made. The same id again waits for the first to end
    /// and gets its answer; with another path or body it is refused.
    pub(super) fn run(&self, path: &str, body: &Value, act: impl FnOnce(&Value) -> ApiResult) -> ApiResult {
        self.run_at(path, body, Instant::now, act)
    }

    fn run_at(
        &self,
        path: &str,
        body: &Value,
        now: impl Fn() -> Instant,
        act: impl FnOnce(&Value) -> ApiResult,
    ) -> ApiResult {
        let id = match &body["client_id"] {
            Value::Null => return act(body),
            Value::String(id) if !id.is_empty() && id.chars().count() <= MAX_ID_CHARS => id.as_str(),
            _ => return Err(api_err(400, format!("`client_id` is a text of 1 to {MAX_ID_CHARS} characters"))),
        };
        let mut rest = body.clone();
        if let Some(fields) = rest.as_object_mut() {
            fields.remove("client_id");
        }
        // Not the body itself: 200 long messages would stay in memory.
        let call = crate::daemon::hash(format!("{path}\n{rest}").as_bytes());
        let same = |other: u64| match other == call {
            true => Ok(()),
            false => Err(api_err(400, "this `client_id` was used for another request")),
        };
        let mut calls = self.lock();
        loop {
            let time = now();
            while calls.done.front().is_some_and(|a| time.saturating_duration_since(a.at) >= KEPT_FOR) {
                calls.done.pop_front();
            }
            if let Some(known) = calls.done.iter().find(|a| a.id == id) {
                return same(known.call).map(|()| known.answer.clone());
            }
            let Some(&running) = calls.running.get(id) else { break };
            same(running)?;
            calls = self.ended.wait(calls).unwrap_or_else(|e| e.into_inner());
        }
        calls.running.insert(id.to_string(), call);
        drop(calls);
        // Dropped after the answer is kept: whoever waits finds it.
        let _running = Running { once: self, id };
        let answer = act(&rest)?;
        let mut calls = self.lock();
        if calls.done.len() >= KEPT {
            calls.done.pop_front();
        }
        calls.done.push_back(Answer { id: id.to_string(), call, answer: answer.clone(), at: now() });
        drop(calls);
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn body(id: &str) -> Value {
        json!({ "client_id": id, "content": "hi" })
    }

    /// Runs `body` as a change that answers how many were made before it.
    fn make(once: &Once, made: &AtomicUsize, path: &str, body: &Value) -> ApiResult {
        once.run(path, body, |_| Ok(json!(made.fetch_add(1, Ordering::SeqCst))))
    }

    #[test]
    fn the_same_id_gets_the_first_answer_and_another_request_with_it_is_refused() {
        let (once, made) = (Once::default(), AtomicUsize::new(0));
        assert_eq!(make(&once, &made, "a", &body("x")), Ok(json!(0)));
        assert_eq!(make(&once, &made, "a", &body("x")), Ok(json!(0)));
        assert_eq!(make(&once, &made, "a", &body("y")), Ok(json!(1)));
        assert_eq!(make(&once, &made, "b", &body("x")).unwrap_err().0, 400, "another path");
        let other = json!({ "client_id": "x", "content": "bye" });
        assert_eq!(make(&once, &made, "a", &other).unwrap_err().0, 400, "another body");
        // Without an id every call is made, as before.
        for n in 2..4 {
            assert_eq!(make(&once, &made, "a", &json!({ "content": "hi" })), Ok(json!(n)));
            assert_eq!(make(&once, &Default::default(), "a", &json!({ "client_id": null })), Ok(json!(0)));
        }
        assert_eq!(once.run("a", &Value::Null, |b| Ok(b.clone())), Ok(Value::Null));
        // The change never sees the id.
        assert_eq!(once.run("a", &body("z"), |b| Ok(b.clone())), Ok(json!({ "content": "hi" })));
    }

    #[test]
    fn an_id_that_is_no_short_text_is_refused_and_nothing_is_made() {
        let (once, made) = (Once::default(), AtomicUsize::new(0));
        for id in [json!(7), json!(""), json!(["a"]), json!(false), json!("가".repeat(201))] {
            assert_eq!(make(&once, &made, "a", &json!({ "client_id": id })).unwrap_err().0, 400, "{id}");
        }
        assert_eq!(made.load(Ordering::SeqCst), 0);
        assert_eq!(make(&once, &made, "a", &body(&"가".repeat(200))), Ok(json!(0)));
    }

    #[test]
    fn a_failure_is_not_remembered() {
        let once = Once::default();
        for status in [409, 500, 503] {
            assert_eq!(once.run("a", &body("x"), |_| Err(api_err(status, "no"))).unwrap_err().0, status);
        }
        assert_eq!(once.run("b", &body("x"), |_| Ok(json!("made"))), Ok(json!("made")), "even at another path");
        assert_eq!(once.run("b", &body("x"), |_| Err(api_err(500, "again"))), Ok(json!("made")));
    }

    #[test]
    fn two_hundred_answers_are_kept_for_ten_minutes() {
        let (once, made, start) = (Once::default(), AtomicUsize::new(0), Instant::now());
        let at = |secs: u64, id: &str| {
            let act = |_: &Value| Ok(json!(made.fetch_add(1, Ordering::SeqCst)));
            once.run_at("a", &body(id), || start + Duration::from_secs(secs), act).unwrap()
        };
        assert_eq!(at(0, "0"), 0);
        assert_eq!(at(599, "0"), 0);
        assert_eq!(at(600, "0"), 1, "ten minutes later it is a new one");
        for i in 1..200 {
            at(600, &i.to_string());
        }
        assert_eq!(at(601, "0"), 1, "the oldest of 200");
        at(601, "one more");
        assert_eq!(at(601, "1"), 2);
        assert_eq!(at(601, "0"), 202);
        assert_eq!(once.lock().done.len(), KEPT);
    }

    /// Holds the first call until the others wait for it, then lets it end with `end`.
    fn at_once(end: impl FnOnce() -> ApiResult + Send) -> (std::thread::Result<ApiResult>, Vec<ApiResult>, usize) {
        let (once, made) = (Once::default(), AtomicUsize::new(0));
        let (started, go) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                once.run("a", &body("x"), |_| {
                    started.wait();
                    go.wait();
                    end()
                })
            });
            started.wait();
            let others: Vec<_> = (0..3).map(|_| scope.spawn(|| make(&once, &made, "a", &body("x")))).collect();
            // What differs is refused at once; another id isn't held up.
            assert_eq!(make(&once, &made, "b", &body("x")).unwrap_err().0, 400);
            assert!(once.run("a", &body("y"), |_| Ok(json!("y"))).is_ok());
            std::thread::sleep(Duration::from_millis(50));
            assert!(others.iter().all(|o| !o.is_finished()) && made.load(Ordering::SeqCst) == 0);
            go.wait();
            let first = first.join();
            let others = others.into_iter().map(|o| o.join().unwrap()).collect();
            assert!(once.lock().running.is_empty());
            (first, others, made.load(Ordering::SeqCst))
        })
    }

    #[test]
    fn the_same_id_meanwhile_waits_for_the_first_answer() {
        let (first, others, made) = at_once(|| Ok(json!("first")));
        assert_eq!(first.unwrap(), Ok(json!("first")));
        assert_eq!((others, made), (vec![Ok(json!("first")); 3], 0));
    }

    /// One of those that waited makes the change then, and the others get its answer.
    #[test]
    fn a_first_that_fails_or_panics_lets_one_of_the_others_make_it() {
        let (first, others, made) = at_once(|| Err(api_err(409, "no")));
        assert_eq!(first.unwrap().unwrap_err().0, 409);
        assert_eq!((others, made), (vec![Ok(json!(0)); 3], 1));
        let (first, others, made) = at_once(|| panic!("a bug in the change (this test makes it)"));
        assert!(first.is_err());
        assert_eq!((others, made), (vec![Ok(json!(0)); 3], 1));
    }
}
