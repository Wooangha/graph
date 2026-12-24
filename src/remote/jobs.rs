//! What was asked for and how it goes (docs/phone-screens-spec.md 2.3, 2.4): the `jobs` and the
//! `talk` of `brief`, and `GET /api/g/{graph}/request/{id}/flow`, a request with all that came of
//! it. An error's words are never here, only that it failed.

use super::*;
use crate::inbox::shorten;
use crate::runtime::{Family, Request, RequestStatus, State, Status, title_of};

/// Open requests in `brief`, and how many of the user's come before everything else.
const OPEN_JOBS: usize = 12;
const USERS_FIRST: usize = 5;
/// Those that were done last, so that a screen sees them end.
const DONE_JOBS: usize = 2;
/// A title in `brief`, which has to stay small; elsewhere it is whole.
const SHORT_TITLE: usize = 32;
const FLOW_JOBS: usize = 200;

/// Puts `talk`, `jobs` and `more_jobs` into a brief, as far as there are any.
pub(super) fn add_jobs(out: &mut Value, s: &State) {
    if let Some(talk) = talk(s) {
        out["talk"] = talk.into();
    }
    let family = Family::of(&s.graph, s.requests.values());
    let by_user = |r: &Request| family.up(r).is_some_and(|up| up.from == Party::User);
    let mut open: Vec<&Request> = family.work().filter(|r| r.open).collect();
    open.sort_unstable_by_key(|r| std::cmp::Reverse(r.id));
    let users: Vec<u64> = open.iter().filter(|r| r.from == Party::User).map(|r| r.id).take(USERS_FIRST).collect();
    let rank = |r: &Request| match () {
        () if users.contains(&r.id) => 0,
        () if state(s, r) == "running" => 1,
        () if by_user(r) => 2,
        () => 3,
    };
    // Stable: the newer ones stay first among equals.
    open.sort_by_cached_key(|r| rank(r));
    let more = open.len().saturating_sub(OPEN_JOBS);
    open.truncate(OPEN_JOBS);

    let of_open = |r: &&Request| family.up(r).is_some_and(|up| up.open && up.from == Party::User);
    let mut done: Vec<&Request> =
        family.work().filter(|r| !r.open && r.status == RequestStatus::Answered).filter(of_open).collect();
    done.sort_unstable_by_key(|r| std::cmp::Reverse((r.finished_ms.unwrap_or(r.created_ms), r.id)));
    done.truncate(DONE_JOBS);

    let mut shown = open;
    shown.append(&mut done);
    shown.sort_unstable_by_key(|r| r.id);
    let jobs: Vec<Value> = shown
        .into_iter()
        .map(|r| {
            let mut v = job(s, &family, r, SHORT_TITLE);
            if r.from == Party::User {
                let done = family.below(r.id).iter().filter(|r| !r.open).count();
                if done > 0 {
                    v["done"] = done.into();
                }
            }
            v
        })
        .collect();
    if !jobs.is_empty() {
        out["jobs"] = jobs.into();
    }
    if more > 0 {
        out["more_jobs"] = more.into();
    }
}

/// The agent the user spoke to last, of those that are there.
fn talk(s: &State) -> Option<u64> {
    let there = |r: &&Request| s.graph.node(r.to).is_some_and(|n| !n.archived);
    s.requests.values().filter(|r| r.from == Party::User).filter(there).max_by_key(|r| r.id).map(|r| r.to)
}

/// `None`: there is no such request, or it is no work of an agent.
pub(super) fn flow(s: &State, id: u64) -> Option<Value> {
    let family = Family::of(&s.graph, s.requests.values());
    let first = family.get(id).filter(|r| family.is_work(r))?;
    let mut all = family.below(id);
    all.push(first);
    all.sort_unstable_by_key(|r| r.id);
    let more = all.len().saturating_sub(FLOW_JOBS);
    all.truncate(FLOW_JOBS);
    let jobs: Vec<Value> = all.into_iter().map(|r| job(s, &family, r, crate::runtime::TITLE_CHARS)).collect();
    let mut out = json!({ "id": id, "jobs": jobs });
    if more > 0 {
        out["more"] = more.into();
    }
    Some(out)
}

fn job(s: &State, family: &Family, r: &Request, title_chars: usize) -> Value {
    let mut v = json!({
        "id": r.id,
        "root": family.root(r),
        "to": r.to,
        "ms": r.created_ms,
        "state": state(s, r),
    });
    if let Some(up) = family.up(r) {
        v["up"] = up.id.into();
    }
    if let Party::Node(from) = r.from {
        v["from"] = from.into();
    }
    if let Some(title) = title_of(&s.graph, r) {
        v["title"] = shorten(title, title_chars).into();
    }
    if !r.open
        && let Some(end) = r.finished_ms
    {
        v["end"] = end.into();
    }
    v
}

fn state(s: &State, r: &Request) -> &'static str {
    if !r.open {
        return match r.status {
            RequestStatus::Answered => "done",
            RequestStatus::Error => "failed",
            _ => "stopped",
        };
    }
    let Some(st) = s.nodes.get(&r.to) else { return "waiting" };
    if st.status == Status::Running && st.active == Some(r.id) {
        "running"
    } else if r.started_ms.is_none() && st.inbox.contains(&InboxItem::Request(r.id)) {
        "queued"
    } else {
        "waiting"
    }
}
