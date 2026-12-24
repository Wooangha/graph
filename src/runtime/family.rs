//! The requests of a graph as the tree of what was asked for (docs/phone-screens-spec.md 2.3,
//! 2.4). Looks at every request once, and ends also with a broken file whose parents go round.

use std::collections::{HashMap, HashSet};

use crate::model::Graph;

use super::{ReqId, Request};

pub struct Family<'a> {
    graph: &'a Graph,
    all: HashMap<ReqId, &'a Request>,
    children: HashMap<ReqId, Vec<ReqId>>,
}

impl<'a> Family<'a> {
    pub fn of(graph: &'a Graph, requests: impl Iterator<Item = &'a Request>) -> Self {
        let all: HashMap<ReqId, &Request> = requests.map(|r| (r.id, r)).collect();
        let mut children: HashMap<ReqId, Vec<ReqId>> = HashMap::new();
        for r in all.values() {
            if let Some(parent) = r.parent {
                children.entry(parent).or_default().push(r.id);
            }
        }
        Self { graph, all, children }
    }

    pub fn get(&self, id: ReqId) -> Option<&'a Request> {
        self.all.get(&id).copied()
    }

    /// The work of agents: neither what went to the user, nor words that joined another request.
    pub fn is_work(&self, r: &Request) -> bool {
        r.joined_into.is_none() && !r.went_to_user(self.graph)
    }

    pub fn work(&self) -> impl Iterator<Item = &'a Request> {
        self.all.values().copied().filter(|r| self.is_work(r))
    }

    /// The request this one was made for, as far as it is there.
    pub fn up(&self, r: &Request) -> Option<&'a Request> {
        r.parent.filter(|p| *p != super::state::GONE).and_then(|p| self.get(p))
    }

    /// The first request above this one, or itself. Of parents that go round it is the smallest
    /// number among them, whichever one starts at.
    pub fn root(&self, r: &Request) -> ReqId {
        let (mut at, mut seen) = (r.id, HashSet::from([r.id]));
        let above = |id: ReqId| self.get(id).and_then(|r| self.up(r)).map(|r| r.id);
        while let Some(up) = above(at) {
            at = up;
            if !seen.insert(up) {
                // Round once more, from a place that is on it.
                let mut least = up;
                while let Some(next) = above(at).filter(|next| *next != up) {
                    at = next;
                    least = least.min(next);
                }
                return least;
            }
        }
        at
    }

    /// The work under `id`, without itself, in the order it was asked for.
    pub fn below(&self, id: ReqId) -> Vec<&'a Request> {
        let (mut next, mut seen) = (vec![id], HashSet::from([id]));
        let mut out = Vec::new();
        while let Some(id) = next.pop() {
            for child in self.children.get(&id).into_iter().flatten().filter(|_| id != super::state::GONE) {
                if seen.insert(*child) {
                    next.push(*child);
                    out.extend(self.get(*child).filter(|r| self.is_work(r)));
                }
            }
        }
        out.sort_unstable_by_key(|r| r.id);
        out
    }
}
