//! Request timeline tree ordering and duration formatting helpers.

use std::collections::{HashMap, HashSet};

use super::{ReqId, Request, RequestStatus, Usage};

/// The user's waiting messages that joined a request being worked on (steer spec 4): a timeline
/// shows each inside that request, by its words, and gives it no card of its own.
#[derive(Debug, Default, PartialEq)]
pub struct JoinedMessages {
    /// By message: the request that shows it.
    shown_in: HashMap<ReqId, ReqId>,
    /// By that request: the message each of its `added` words came from.
    added_from: HashMap<ReqId, Vec<Option<ReqId>>>,
}

impl JoinedMessages {
    /// Pairs them by text. A message whose words aren't in a request of `requests` (that one is
    /// gone, or the words became a request of their own) is not in here: it keeps its card.
    pub fn of<'a>(requests: impl Iterator<Item = &'a Request> + Clone) -> Self {
        let mut out = Self::default();
        let mut messages: Vec<(&Request, ReqId)> = requests
            .clone()
            .filter(|m| !m.open && m.status == RequestStatus::Cancelled)
            .filter_map(|m| Some((m, m.joined_into?)))
            .collect();
        // Called every frame, and most graphs have none.
        if messages.is_empty() {
            return out;
        }
        messages.sort_unstable_by_key(|(m, _)| (m.finished_ms, m.id));
        // One that joined another itself has no card to show them in.
        let targets: HashMap<ReqId, &Request> =
            requests.filter(|r| r.joined_into.is_none() && !r.added.is_empty()).map(|r| (r.id, r)).collect();
        for (m, into) in messages {
            let Some(request) = targets.get(&into) else { continue };
            let from = out.added_from.entry(into).or_insert_with(|| vec![None; request.added.len()]);
            // The same words twice are two messages: each is used once, in the order they joined.
            let free = request.added.iter().zip(from).find(|(words, from)| from.is_none() && **words == m.content);
            if let Some((_, from)) = free {
                *from = Some(m.id);
                out.shown_in.insert(m.id, into);
            }
        }
        out
    }

    /// How many requests have no card of their own.
    pub fn len(&self) -> usize {
        self.shown_in.len()
    }

    /// The request that shows message `id`; `None` for one with a card.
    pub fn shown_in(&self, id: ReqId) -> Option<ReqId> {
        self.shown_in.get(&id).copied()
    }

    /// For each of `request.added`, the message it came from; `None` for words typed right in.
    pub fn added_from(&self, request: &Request) -> Vec<Option<ReqId>> {
        self.added_from.get(&request.id).cloned().unwrap_or_else(|| vec![None; request.added.len()])
    }
}

/// The newest failed or interrupted request sent to `node` that nothing newer has followed, i.e.
/// the one a "다시 보내기" button should retry.
pub fn retryable_request<'a>(node: u64, requests: impl Iterator<Item = &'a Request>) -> Option<(u64, RequestStatus)> {
    let mine: Vec<&Request> = requests.filter(|r| r.to == node).collect();
    let last = mine.iter().map(|r| r.id).max()?;
    mine.iter()
        .find(|r| r.id == last && matches!(r.status, RequestStatus::Error | RequestStatus::Interrupted))
        .map(|r| (r.id, r.status))
}

/// Orders requests as a parent→child tree for the timeline view: newest root requests first,
/// and children chronologically under their parent. Returns `(request_id, depth)`.
pub fn build_request_tree(requests: &[Request]) -> Vec<(ReqId, usize)> {
    let known: HashSet<ReqId> = requests.iter().map(|r| r.id).collect();
    let mut children: HashMap<ReqId, Vec<ReqId>> = HashMap::new();
    let mut roots: Vec<ReqId> = Vec::new();
    for r in requests {
        match r.parent {
            Some(p) if p != r.id && known.contains(&p) => {
                children.entry(p).or_default().push(r.id);
            }
            _ => roots.push(r.id),
        }
    }
    roots.sort_unstable_by(|a, b| b.cmp(a));
    for kids in children.values_mut() {
        kids.sort_unstable();
    }

    let mut out = Vec::with_capacity(requests.len());
    let mut visited = HashSet::with_capacity(requests.len());
    for root in roots {
        walk_tree(root, 0, &children, &mut visited, &mut out);
    }

    // Include any isolated nodes (e.g., corrupted cyclic parent links in a loaded file).
    let mut remaining: Vec<ReqId> = requests.iter().map(|r| r.id).filter(|id| !visited.contains(id)).collect();
    remaining.sort_unstable_by(|a, b| b.cmp(a));
    for id in remaining {
        walk_tree(id, 0, &children, &mut visited, &mut out);
    }
    out
}

fn walk_tree(
    id: ReqId,
    depth: usize,
    children: &HashMap<ReqId, Vec<ReqId>>,
    visited: &mut HashSet<ReqId>,
    out: &mut Vec<(ReqId, usize)>,
) {
    if !visited.insert(id) {
        return;
    }
    out.push((id, depth));
    if let Some(kids) = children.get(&id) {
        for &kid in kids {
            walk_tree(kid, depth + 1, children, visited, out);
        }
    }
}

/// Each request's usage together with that of every request it led to.
pub fn subtree_usage(requests: &[Request]) -> HashMap<ReqId, Usage> {
    let parents: HashMap<ReqId, Option<ReqId>> = requests.iter().map(|r| (r.id, r.parent)).collect();
    let mut total: HashMap<ReqId, Usage> = HashMap::with_capacity(requests.len());
    for r in requests {
        let mut at = Some(r.id);
        // A loaded file could have a cycle of parents: count a request once per ancestor.
        let mut seen = HashSet::new();
        while let Some(id) = at.filter(|id| parents.contains_key(id) && seen.insert(*id)) {
            total.entry(id).or_default().merge(&r.usage);
            at = parents[&id];
        }
    }
    total
}

/// Requests whose own work or descendants include usage without a known cost.
pub fn subtree_cost_gaps(requests: &[Request]) -> HashSet<ReqId> {
    let parents: HashMap<ReqId, Option<ReqId>> = requests.iter().map(|r| (r.id, r.parent)).collect();
    let mut gaps = HashSet::new();
    for request in requests.iter().filter(|r| r.usage.has_usage && !r.usage.has_cost) {
        let mut at = Some(request.id);
        let mut seen = HashSet::new();
        while let Some(id) = at.filter(|id| parents.contains_key(id) && seen.insert(*id)) {
            gaps.insert(id);
            at = parents[&id];
        }
    }
    gaps
}

/// Formats an elapsed duration in milliseconds for timeline badges (e.g. `420ms`, `3.2s`, `2m 15s`).
pub fn format_duration_ms(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        let m = secs / 60;
        let s = secs % 60;
        format!("{m}m {s:02}s")
    }
}
