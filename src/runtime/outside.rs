//! Graphs whose work only waits for something outside the backend (quota-routing spec 7): usage
//! limits whose reset time is known. Such a graph doesn't pause on a restart, and doesn't keep an
//! outdated backend from being replaced: what is left starts by itself at that time.

use std::collections::HashSet;

use super::health::FailureKind;
use super::{NodeState, ReqId, State, Status};

/// Waits, without a turn running, for a usage limit that resets at a known time after `now_ms`.
fn known_limit_wait(n: &NodeState, now_ms: i64) -> bool {
    n.status != Status::Running
        && n.quota_known
        && n.quota_retry_at_ms.is_some_and(|at| at > now_ms)
        && n.retry.is_none_or(|r| r.kind == FailureKind::Quota)
}

/// "밖을 기다리기만 하는 그래프": at least one agent waits for a usage limit with a known reset
/// still to come, and nothing else is left: no turn runs, no other agent waits to retry (an
/// unknown reset, a time that has passed, a network error), no other agent has an item it could
/// take, and every open request goes to such a waiting agent or waits for one below it. A
/// waiting agent's own inbox doesn't count: it starts when the limit is over.
pub fn waits_only_outside(s: &State, now_ms: i64) -> bool {
    let mut outside = HashSet::new();
    for (&id, n) in &s.nodes {
        if n.status == Status::Running {
            return false;
        }
        if n.quota_retry_at_ms.is_some() || n.retry.is_some() {
            if !known_limit_wait(n, now_ms) {
                return false;
            }
            outside.insert(id);
        } else if super::scheduler::has_ready_inbox_item(s, id, true) {
            return false;
        }
    }
    if outside.is_empty() {
        return false;
    }
    let mut covered: HashSet<ReqId> = HashSet::new();
    for r in s.requests.values().filter(|r| r.open && outside.contains(&r.to)) {
        let mut at = Some(r.id);
        while let Some(id) = at {
            if !covered.insert(id) {
                break;
            }
            at = s.requests.get(&id).and_then(|r| r.parent).filter(|p| s.requests.get(p).is_some_and(|p| p.open));
        }
    }
    s.requests.values().filter(|r| r.open).all(|r| covered.contains(&r.id))
}

/// How many agents wait for a long usage limit ("오래 막힘"), for `N 한도`.
pub fn limited_agents(s: &State, now_ms: i64) -> usize {
    s.nodes.keys().filter(|id| super::limit_notice::long_blocked(s, **id, now_ms)).count()
}

/// Each agent that waits for a usage limit (no turn running) with the block of its CLI and model
/// family that covers it at `now_ms`, by agent id: who a block holds back, for the app's limit item.
/// A block whose time has passed holds nobody back any more, as far as screens tell.
pub fn held_agents(s: &State, now_ms: i64) -> Vec<(super::BlockKey, u64)> {
    let mut held: Vec<(super::BlockKey, u64)> = s
        .nodes
        .iter()
        .filter(|(_, n)| n.status != Status::Running && n.quota_retry_at_ms.is_some())
        .filter_map(|(&id, _)| {
            let cfg = s.graph.node(id)?;
            let family = super::model_family(&s.graph, cfg);
            Some((s.blocks.blocks.covering_at(cfg.runtime, family, now_ms)?.key(), id))
        })
        .collect();
    held.sort_by_key(|(_, id)| *id);
    held
}
