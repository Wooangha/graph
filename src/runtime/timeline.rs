//! Request timeline tree ordering and duration formatting helpers.

use std::collections::{HashMap, HashSet};

use super::{ReqId, Request, Usage};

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
