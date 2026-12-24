//! `GET /api/inbox`, `inbox_rev` and `GET /api/g/{graph}/request/{id}` (docs/ask-user-spec.md 3):
//! the questions and recent replies of every graph of this backend, loaded or not.
//!
//! A graph's part is made from its runtime when it is loaded, and from its state file when it is
//! not (read once, when the backend starts or a store operation changes the graph). The parts are
//! kept, and `inbox_rev` goes up only when one of them comes out different.

use std::collections::HashMap;

use crate::inbox::{
    InboxQuestion, InboxReply, InboxResponse, PREVIEW_CHARS, QuestionPath, REPLIES_PER_GRAPH, ReplyKind, RequestText,
    display_name, plain_text,
};
use crate::model::Graph;
use crate::runtime::{
    Ask, AskOutcome, Family, Party, REPLY_CHARS, Request, RequestStatus, first_line, first_of_reply, title_of,
};

use super::Hub;

/// The parts of every graph, and the number that goes up when one of them changes.
#[derive(Default)]
pub(super) struct InboxCache {
    rev: u64,
    graphs: HashMap<String, GraphInbox>,
}

/// One graph's questions and replies.
#[derive(Clone, Default)]
struct GraphInbox {
    /// The runtime version this was made at; `None`: made from the state file.
    version: Option<u64>,
    /// The name it was made with.
    name: String,
    questions: Vec<InboxQuestion>,
    replies: Vec<InboxReply>,
}

impl GraphInbox {
    fn same_items(&self, other: &Self) -> bool {
        self.questions == other.questions && self.replies == other.replies
    }
}

/// How many agents a reply names (`who`).
const WHO: usize = 3;

/// What a graph's part is made from.
struct Source<'a> {
    id: &'a str,
    name: &'a str,
    graph: &'a Graph,
    requests: HashMap<u64, &'a Request>,
    paused: bool,
    limit: &'a dyn Fn(u64) -> Option<i64>,
}

/// An agent's name as screens show it; one that is gone by its number.
fn agent_name(graph: &Graph, node: u64) -> String {
    match graph.node(node) {
        Some(n) => display_name(&n.name),
        None => format!("#{node}"),
    }
}

/// A question as screens show it: the agent's words with nothing hidden in them (spec 5.2).
fn plain_ask(ask: &Ask) -> Ask {
    let mut ask = ask.clone();
    ask.question = plain_text(&ask.question);
    ask.context = plain_text(&ask.context);
    for option in &mut ask.options {
        option.label = plain_text(&option.label);
        option.detail = plain_text(&option.detail);
    }
    ask.recommend = ask.recommend.as_deref().map(plain_text);
    ask.default = ask.default.as_deref().map(plain_text);
    ask
}

impl Source<'_> {
    /// The requests above `r`, nearest first, as far as they are kept.
    fn ancestors(&self, r: &Request) -> Vec<&Request> {
        let mut out: Vec<&Request> = Vec::new();
        let mut next = r.parent;
        while let Some(id) = next {
            // A broken file could loop; a chain is never longer than the requests.
            if out.len() > self.requests.len() {
                break;
            }
            let Some(parent) = self.requests.get(&id) else { break };
            out.push(parent);
            next = parent.parent;
        }
        out
    }

    fn question(&self, q: &Request) -> Option<InboxQuestion> {
        let Party::Node(node) = q.from else { return None };
        let ask = q.ask.as_ref()?;
        let above = self.ancestors(q);
        let path = match above.last() {
            None => QuestionPath { first_line: None, agents: vec![agent_name(self.graph, node)] },
            Some(root) => QuestionPath {
                first_line: (root.from == Party::User)
                    .then(|| plain_text(root.content.lines().next().unwrap_or_default())),
                agents: above.iter().rev().map(|r| agent_name(self.graph, r.to)).collect(),
            },
        };
        Some(InboxQuestion {
            graph: self.id.to_string(),
            graph_name: display_name(self.name),
            id: q.id,
            node,
            name: agent_name(self.graph, node),
            created_ms: q.created_ms,
            ask: plain_ask(ask),
            blocking: q.is_blocking_question(),
            parent: q.parent,
            path,
            upstream_closed: above.iter().any(|r| !r.open),
            limit_until_ms: (self.limit)(node),
            paused: self.paused,
        })
    }

    /// `family`: that of a graph's requests, made once for all its replies.
    fn reply(&self, r: &Request, family: &Family, is_open: bool) -> Option<InboxReply> {
        let defaulted = r.ask.as_ref().filter(|a| matches!(a.outcome, Some(AskOutcome::Default)));
        let (kind, node) = match (defaulted, r.from) {
            (Some(_), Party::Node(node)) => (ReplyKind::Default, node),
            (None, Party::User) if r.status == RequestStatus::Answered => (ReplyKind::Reply, r.to),
            _ => return None,
        };
        let text = plain_text(r.reply.as_deref().unwrap_or_default());
        let (first, below) = match defaulted {
            Some(ask) => (ask.default.as_deref().and_then(|text| first_line(text, REPLY_CHARS)), Vec::new()),
            None => (first_of_reply(r).map(String::from), family.below(r.id)),
        };
        let mut others: Vec<u64> = Vec::new();
        for to in below.iter().map(|r| r.to).filter(|to| *to != node) {
            if !others.contains(&to) {
                others.push(to);
            }
        }
        Some(InboxReply {
            graph: self.id.to_string(),
            graph_name: display_name(self.name),
            id: r.id,
            node,
            name: agent_name(self.graph, node),
            finished_ms: r.finished_ms.unwrap_or(r.created_ms),
            kind,
            preview: text.chars().take(PREVIEW_CHARS).collect(),
            truncated: text.chars().count() > PREVIEW_CHARS,
            ask: defaulted.map(plain_ask),
            title: title_of(self.graph, r).map(String::from),
            first,
            created_ms: r.created_ms,
            jobs: below.len(),
            agents: others.len(),
            who: if is_open { others.into_iter().take(WHO).collect() } else { Vec::new() },
        })
    }

    fn build(&self, version: Option<u64>) -> GraphInbox {
        let mut questions: Vec<InboxQuestion> = self
            .requests
            .values()
            .filter(|r| r.open && r.is_user_question())
            .filter_map(|r| self.question(r))
            .collect();
        questions.sort_by_key(|q| (q.created_ms, q.id));
        // The newest first, and only those are made: this runs under the runtime's lock.
        let mut newest: Vec<&Request> = self.requests.values().copied().filter(|r| r.is_inbox_reply()).collect();
        newest.sort_by_key(|r| std::cmp::Reverse((r.finished_ms.unwrap_or(r.created_ms), r.id)));
        newest.truncate(REPLIES_PER_GRAPH);
        let replies: Vec<InboxReply> = {
            let family = Family::of(self.graph, self.requests.values().copied());
            // Made from its runtime, it is open.
            newest.into_iter().filter_map(|r| self.reply(r, &family, version.is_some())).collect()
        };
        GraphInbox { version, name: self.name.to_string(), questions, replies }
    }
}

/// A graph's part from its state file. One that can't be read has none.
fn from_file(hub: &Hub, id: &str, name: &str) -> GraphInbox {
    let Ok(project) = hub.store.load_state(id) else { return GraphInbox { name: name.into(), ..Default::default() } };
    from_project(id, name, &project, !hub.settings().auto_resume)
}

/// A graph's part from what its state file holds. `paused`: how the graph opens when it is loaded.
fn from_project(id: &str, name: &str, project: &crate::model::Project, paused: bool) -> GraphInbox {
    let limit = |node: u64| project.queues.get(&node).and_then(|q| q.quota_retry_at_ms);
    Source {
        id,
        name,
        graph: &project.graph,
        requests: project.requests.iter().map(|r| (r.id, r)).collect(),
        paused,
        limit: &limit,
    }
    .build(None)
}

impl Hub {
    /// Keeps the part of graph `id` made from `project` (when the backend starts, it reads every
    /// state file anyway).
    pub(super) fn keep_inbox_from_file(&self, id: &str, name: &str, project: &crate::model::Project) {
        let part = from_project(id, name, project, !self.settings().auto_resume);
        self.inbox_cache().graphs.insert(id.to_string(), part);
    }

    /// A store operation changed graph `id` (made, renamed, moved, deleted): its part is made
    /// again, and screens ask for the inbox again (spec 3).
    pub(super) fn inbox_changed(&self, id: &str) {
        let mut cache = self.inbox_cache();
        cache.graphs.remove(id);
        cache.rev += 1;
    }

    fn inbox_cache(&self) -> std::sync::MutexGuard<'_, InboxCache> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes again the parts that may have changed, and answers `inbox_rev`. Holds the cache's
    /// lock only to read and to write it: no other lock is taken under it.
    fn refresh_inbox(&self) -> u64 {
        let index = self.index();
        let loaded: HashMap<String, std::sync::Arc<super::Loaded>> =
            self.graphs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let kept: HashMap<String, (Option<u64>, String)> =
            self.inbox_cache().graphs.iter().map(|(id, g)| (id.clone(), (g.version, g.name.clone()))).collect();
        let mut made: Vec<(String, GraphInbox)> = Vec::new();
        for meta in &index.graphs {
            let known = kept.get(&meta.id).filter(|(_, name)| *name == meta.name);
            match loaded.get(&meta.id) {
                Some(g) => {
                    let version = g.rt.version();
                    if known.is_some_and(|(v, _)| *v == Some(version)) {
                        continue;
                    }
                    let s = g.rt.lock();
                    let limit = |node: u64| s.nodes.get(&node).and_then(|n| n.quota_retry_at_ms);
                    let part = Source {
                        id: &meta.id,
                        name: &meta.name,
                        graph: &s.graph,
                        requests: s.requests.iter().map(|(id, r)| (*id, r)).collect(),
                        paused: s.paused,
                        limit: &limit,
                    }
                    .build(Some(version));
                    made.push((meta.id.clone(), part));
                }
                None if known.is_some() => {}
                None => made.push((meta.id.clone(), from_file(self, &meta.id, &meta.name))),
            }
        }
        let mut cache = self.inbox_cache();
        let mut changed = false;
        for (id, part) in made {
            let before = cache.graphs.get(&id).cloned().unwrap_or_default();
            changed |= !before.same_items(&part);
            cache.graphs.insert(id, part);
        }
        // A graph that is gone takes its items along.
        changed |= cache
            .graphs
            .iter()
            .any(|(id, g)| index.graph(id).is_none() && !(g.questions.is_empty() && g.replies.is_empty()));
        cache.graphs.retain(|id, _| index.graph(id).is_some());
        if changed {
            cache.rev += 1;
        }
        cache.rev
    }

    /// Goes up whenever a question or a reply of any graph changes, and only then.
    pub fn inbox_rev(&self) -> u64 {
        self.refresh_inbox()
    }

    /// How many questions of every graph their agents wait for, and the `inbox_rev` they are of.
    pub fn blocking_questions(&self) -> (usize, u64) {
        self.refresh_inbox();
        let cache = self.inbox_cache();
        (cache.graphs.values().flat_map(|g| &g.questions).filter(|q| q.blocking).count(), cache.rev)
    }

    /// `GET /api/inbox`: questions oldest first, replies newest first.
    pub fn inbox(&self) -> InboxResponse {
        self.refresh_inbox();
        // Before the cache's lock: it locks every loaded graph.
        let blocks = self.blocks_status().as_array().cloned().unwrap_or_default();
        let cache = self.inbox_cache();
        let mut questions: Vec<InboxQuestion> = cache.graphs.values().flat_map(|g| g.questions.clone()).collect();
        questions.sort_by(|a, b| (a.created_ms, &a.graph, a.id).cmp(&(b.created_ms, &b.graph, b.id)));
        let mut replies: Vec<InboxReply> = cache.graphs.values().flat_map(|g| g.replies.clone()).collect();
        replies.sort_by(|a, b| (b.finished_ms, &b.graph, b.id).cmp(&(a.finished_ms, &a.graph, a.id)));
        InboxResponse { inbox_rev: cache.rev, started_ms: self.started_ms, questions, replies, blocks }
    }

    /// `GET /api/g/{graph}/request/{id}`: a request with its whole reply. `None` when the graph or
    /// the request is unknown, or the request was pruned. A graph that is not loaded is not
    /// loaded for this: its state file is read.
    pub fn request_text(&self, graph: &str, id: u64) -> Option<RequestText> {
        let text = |graph: &Graph, r: &Request| RequestText {
            id: r.id,
            content: r.content.clone(),
            reply: r.reply.clone(),
            ask: r.ask.as_ref().map(plain_ask),
            added: r.added.clone(),
            title: title_of(graph, r).map(String::from),
        };
        self.index().graph(graph)?;
        match self.loaded(graph) {
            Some(g) => {
                let s = g.rt.lock();
                s.requests.get(&id).map(|r| text(&s.graph, r))
            }
            None => {
                let project = self.store.load_state(graph).ok()?;
                project.requests.iter().find(|r| r.id == id).map(|r| text(&project.graph, r))
            }
        }
    }
}
