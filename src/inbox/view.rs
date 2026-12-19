//! The inbox as the app shows it (docs/ask-user-spec.md 4.1–4.5): every machine's questions,
//! errors and replies in one list, the badge, and what the user read (`inbox.json`). Pure: the
//! screen calls these with what it last read from each machine.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{InboxQuestion, InboxReply, InboxResponse, PREVIEW_CHARS, ReplyKind, display_name, plain_text, shorten};

/// What the app last read from one machine.
#[derive(Clone, Copy, Debug)]
pub struct MachineInput<'a> {
    /// The machine's key (what `inbox.json` and the drafts go by).
    pub machine: &'a str,
    /// Its name as the user knows it: `집 서버`.
    pub label: &'a str,
    /// `GET /api/inbox`; `None` for an older backend, which has none (404).
    pub inbox: Option<&'a InboxResponse>,
    /// `GET /api/graphs`: the graphs, their errors, and for an older backend its replies.
    pub graphs: Option<&'a Value>,
    /// Whether the machine answers now. A card of one that doesn't stays, unanswerable.
    pub connected: bool,
}

/// Where an item is: the graph's name, after the machine's when there are several (`집 서버 › 쇼핑몰`).
fn place(label: &str, graph_name: &str, several: bool) -> String {
    let graph = display_name(graph_name);
    if several { format!("{} › {graph}", display_name(label)) } else { graph }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewQuestion {
    pub machine: String,
    pub place: String,
    pub connected: bool,
    pub question: InboxQuestion,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewError {
    pub machine: String,
    pub place: String,
    pub graph: String,
    pub node: u64,
    pub name: String,
    pub text: String,
    /// Tells one failure of the agent from its next: a dismissed one stays away until it fails again.
    pub seq: u64,
    pub failure: Option<crate::runtime::health::FailureKind>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewReply {
    pub machine: String,
    pub place: String,
    pub read: bool,
    pub reply: InboxReply,
}

/// The inbox's sections in their order (spec 4.2): questions oldest first, the rest newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InboxView {
    /// Blocking questions: the agent waits.
    pub questions: Vec<ViewQuestion>,
    /// Default questions: the agent goes on with the default (`기본값으로 진행 중`).
    pub defaults: Vec<ViewQuestion>,
    pub errors: Vec<ViewError>,
    pub replies: Vec<ViewReply>,
}

/// The badge on the inbox button (spec 4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    None,
    /// Only unread replies: a dot, no number.
    Dot,
    /// Blocking questions + errors + long usage-limit blocks; red when there is an error, else
    /// amber.
    Count {
        n: usize,
        red: bool,
    },
}

impl InboxView {
    /// `long_blocks`: the usage-limit items the user hasn't chosen to wait out (limit spec 2.4).
    pub fn badge(&self, long_blocks: usize) -> Badge {
        let n = self.questions.len() + self.errors.len() + long_blocks;
        if n > 0 {
            Badge::Count { n, red: !self.errors.is_empty() }
        } else if self.replies.iter().any(|r| !r.read) {
            Badge::Dot
        } else {
            Badge::None
        }
    }

    /// The tooltip of a narrow top bar's button (spec 4.9): `수신함 · 질문 2 · 오류 1`.
    pub fn tooltip(&self) -> String {
        let mut parts = vec!["수신함".to_string()];
        if !self.questions.is_empty() {
            parts.push(format!("질문 {}", self.questions.len()));
        }
        if !self.errors.is_empty() {
            parts.push(format!("오류 {}", self.errors.len()));
        }
        parts.join(" · ")
    }

    /// Leaves out the errors the user dismissed (`지우기`), by machine, graph, agent and failure:
    /// the agent's next failure shows again. They count for nothing then (4.1).
    pub fn without_dismissed(mut self, dismissed: &HashSet<(String, String, u64, u64)>) -> Self {
        self.errors.retain(|e| !dismissed.contains(&(e.machine.clone(), e.graph.clone(), e.node, e.seq)));
        self
    }

    /// Whether graph `graph` of `machine` gets the unread dot in the list on the left (spec 4.5):
    /// an unread reply or an error. Not a question that was answered.
    pub fn graph_dot(&self, machine: &str, graph: &str) -> bool {
        self.replies.iter().any(|r| !r.read && r.machine == machine && r.reply.graph == graph)
            || self.errors.iter().any(|e| e.machine == machine && e.graph == graph)
    }
}

/// The graph ids and names of a `/api/graphs` answer, in the index's order.
pub fn graphs_of(graphs: &Value) -> Vec<(String, String)> {
    graphs["index"]["graphs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| Some((g["id"].as_str()?.to_string(), g["name"].as_str().unwrap_or_default().to_string())))
        .collect()
}

/// The agents in error of a `/api/graphs` answer, with their graph's name (no place yet).
fn errors_of(graphs: &Value) -> Vec<(String, ViewError)> {
    let names: BTreeMap<String, String> = graphs_of(graphs).into_iter().collect();
    let mut out = Vec::new();
    for (id, status) in graphs["status"].as_object().into_iter().flatten() {
        for e in status["error_nodes"].as_array().into_iter().flatten() {
            let error = ViewError {
                machine: String::new(),
                place: String::new(),
                graph: id.clone(),
                node: e["id"].as_u64().unwrap_or(0),
                name: display_name(e["name"].as_str().unwrap_or_default()),
                text: plain_text(e["text"].as_str().unwrap_or_default()),
                seq: e["seq"].as_u64().unwrap_or(0),
                failure: serde_json::from_value(e["kind"].clone()).ok(),
            };
            out.push((names.get(id).cloned().unwrap_or_default(), error));
        }
    }
    out
}

/// What an older backend (no `/api/inbox`) tells: each graph's newest answer to the user, from
/// `/api/graphs`, with no question. Its id is when it came, which is all it has (spec 3.3, 6).
pub fn older_backend_inbox(graphs: &Value) -> InboxResponse {
    let names: BTreeMap<String, String> = graphs_of(graphs).into_iter().collect();
    let mut replies: Vec<InboxReply> = graphs["status"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, status)| {
            let a = status.get("answered").filter(|a| a.is_object())?;
            let ms = a["ms"].as_i64().unwrap_or(0);
            Some(InboxReply {
                graph: id.clone(),
                graph_name: display_name(names.get(id).map_or("", String::as_str)),
                id: ms.max(0) as u64,
                node: a["node"].as_u64().unwrap_or(0),
                name: display_name(a["name"].as_str().unwrap_or_default()),
                finished_ms: ms,
                kind: ReplyKind::Reply,
                ..Default::default()
            })
        })
        .collect();
    replies.sort_by(|a, b| (b.finished_ms, &b.graph).cmp(&(a.finished_ms, &a.graph)));
    InboxResponse { replies, ..Default::default() }
}

/// Every machine's inbox in one (spec 4.2). `read`: what the user read, after `ReadMarks::observe`.
pub fn build(machines: &[MachineInput<'_>], read: &ReadMarks) -> InboxView {
    let several = machines.len() > 1;
    let mut view = InboxView::default();
    for m in machines {
        let older;
        let inbox = match (m.inbox, m.graphs) {
            (Some(inbox), _) => inbox,
            (None, Some(graphs)) => {
                older = older_backend_inbox(graphs);
                &older
            }
            (None, None) => continue,
        };
        for q in &inbox.questions {
            let item = ViewQuestion {
                machine: m.machine.to_string(),
                place: place(m.label, &q.graph_name, several),
                connected: m.connected,
                question: q.clone(),
            };
            if q.blocking { view.questions.push(item) } else { view.defaults.push(item) }
        }
        for r in &inbox.replies {
            view.replies.push(ViewReply {
                machine: m.machine.to_string(),
                place: place(m.label, &r.graph_name, several),
                read: read.is_read(m.machine, &r.graph, r.id),
                reply: r.clone(),
            });
        }
        for (graph_name, e) in m.graphs.map(errors_of).unwrap_or_default() {
            let place = place(m.label, &graph_name, several);
            view.errors.push(ViewError { machine: m.machine.to_string(), place, ..e });
        }
    }
    // Questions: the one waited for longest first. The rest: newest first.
    view.questions.sort_by(|a, b| {
        (a.question.created_ms, &a.machine, &a.question.graph, a.question.id).cmp(&(
            b.question.created_ms,
            &b.machine,
            &b.question.graph,
            b.question.id,
        ))
    });
    view.defaults.sort_by(|a, b| {
        (b.question.created_ms, &b.machine, &b.question.graph, b.question.id).cmp(&(
            a.question.created_ms,
            &a.machine,
            &a.question.graph,
            a.question.id,
        ))
    });
    view.replies.sort_by(|a, b| {
        (b.reply.finished_ms, &b.machine, &b.reply.graph, b.reply.id).cmp(&(
            a.reply.finished_ms,
            &a.machine,
            &a.reply.graph,
            a.reply.id,
        ))
    });
    view
}

/// The order cards are shown in while the user writes or chooses (spec 4.2): the ones shown keep
/// their places, a gone one leaves, a new one goes below.
pub fn keep_order<K: Clone + Eq + std::hash::Hash>(shown: &[K], now: &[K]) -> Vec<K> {
    let present: HashSet<&K> = now.iter().collect();
    let mut out: Vec<K> = shown.iter().filter(|k| present.contains(k)).cloned().collect();
    let kept: HashSet<K> = out.iter().cloned().collect();
    out.extend(now.iter().filter(|k| !kept.contains(k)).cloned());
    out
}

/// A reply's first lines for its row (spec 4.5: "앞 세 줄").
pub fn reply_lines(preview: &str, lines: usize) -> String {
    let text: Vec<&str> = preview.lines().filter(|l| !l.trim().is_empty()).take(lines).collect();
    shorten(&text.join("\n"), PREVIEW_CHARS)
}

/// The graph ids `ReadMarks::observe` may take in now. `inbox_current`: the inbox in hand was
/// read for the `inbox_rev` the graph list has. A graph list newer than its inbox can name a graph
/// whose replies that inbox doesn't have yet: such a graph would be taken as first seen with no
/// replies, and the replies it had would then come as unread. It waits for the inbox; the graphs
/// seen already go on (one that is gone still leaves).
pub fn graphs_to_observe(read: &ReadMarks, machine: &str, graphs: &[String], inbox_current: bool) -> Vec<String> {
    graphs.iter().filter(|g| inbox_current || read.has_graph(machine, g)).cloned().collect()
}

/// What the user read, on this PC only: `inbox.json` next to `notify.json` (spec 4.5). Per machine
/// and graph, the reply ids read. A graph that is here was seen: a reply that comes to it later,
/// even while the app is off, is unread. A graph seen for the first time has its replies read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadMarks {
    pub machines: BTreeMap<String, BTreeMap<String, BTreeSet<u64>>>,
    /// The machines whose marks are an older backend's (its reply ids are when they came, not
    /// request numbers): when that changes, the machine's marks start over as first seen.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub older: BTreeSet<String>,
}

impl ReadMarks {
    pub fn path(root: &Path) -> PathBuf {
        root.join("inbox.json")
    }

    /// The marks saved in `root`; none when the file is missing or unreadable.
    pub fn load(root: &Path) -> Self {
        std::fs::read(Self::path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(root)?;
        std::fs::write(Self::path(root), serde_json::to_vec_pretty(self).unwrap_or_default())
    }

    pub fn is_read(&self, machine: &str, graph: &str, id: u64) -> bool {
        self.machines.get(machine).and_then(|g| g.get(graph)).is_some_and(|ids| ids.contains(&id))
    }

    /// Takes in what `machine` has now: `graphs`, every graph id it has (its index), and its
    /// replies; `older`: they come from an older backend (no `/api/inbox`). A graph seen for the
    /// first time has all its replies read; ids no longer listed leave; a graph that is gone
    /// leaves. A machine whose backend went from older to newer (or back) starts over: the ids
    /// it had are of another kind, so everything it lists now counts as first seen. Returns
    /// whether anything changed (to save).
    pub fn observe(&mut self, machine: &str, graphs: &[String], replies: &[InboxReply], older: bool) -> bool {
        let before = (self.machines.get(machine).cloned(), self.older.contains(machine));
        if before.1 != older {
            self.machines.remove(machine);
        }
        if older {
            self.older.insert(machine.to_string());
        } else {
            self.older.remove(machine);
        }
        let marks = self.machines.entry(machine.to_string()).or_default();
        let mut listed: BTreeMap<&str, BTreeSet<u64>> = graphs.iter().map(|g| (g.as_str(), BTreeSet::new())).collect();
        for r in replies {
            listed.entry(r.graph.as_str()).or_default().insert(r.id);
        }
        marks.retain(|g, _| listed.contains_key(g.as_str()));
        for (graph, ids) in listed {
            match marks.get_mut(graph) {
                Some(read) => read.retain(|id| ids.contains(id)),
                None => {
                    marks.insert(graph.to_string(), ids);
                }
            }
        }
        before != (self.machines.get(machine).cloned(), self.older.contains(machine))
    }

    /// Whether graph `graph` of `machine` was seen already.
    pub fn has_graph(&self, machine: &str, graph: &str) -> bool {
        self.machines.get(machine).is_some_and(|g| g.contains_key(graph))
    }

    /// Opened, or its agent's activity opened (spec 4.5).
    pub fn mark_read(&mut self, machine: &str, graph: &str, id: u64) -> bool {
        self.machines.entry(machine.to_string()).or_default().entry(graph.to_string()).or_default().insert(id)
    }

    /// `모두 읽음`: every reply in `view`.
    pub fn mark_all_read(&mut self, view: &InboxView) -> bool {
        let mut changed = false;
        for r in view.replies.iter().filter(|r| !r.read) {
            changed |= self.mark_read(&r.machine, &r.reply.graph, r.reply.id);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Ask;
    use serde_json::json;

    fn question(graph: &str, id: u64, ms: i64, blocking: bool) -> InboxQuestion {
        InboxQuestion {
            graph: graph.into(),
            graph_name: format!("{graph}-name"),
            id,
            node: 1,
            name: "dev".into(),
            created_ms: ms,
            ask: Ask { to_user: true, question: format!("q{id}?"), ..Default::default() },
            blocking,
            ..Default::default()
        }
    }

    fn reply(graph: &str, id: u64, ms: i64) -> InboxReply {
        InboxReply {
            graph: graph.into(),
            graph_name: format!("{graph}-name"),
            id,
            node: 2,
            name: "head".into(),
            finished_ms: ms,
            preview: format!("reply {id}"),
            ..Default::default()
        }
    }

    fn graphs_json(ids: &[&str], errors: &[(&str, u64, &str)]) -> Value {
        let mut status = serde_json::Map::new();
        for id in ids {
            let errs: Vec<Value> = errors
                .iter()
                .filter(|(g, ..)| g == id)
                .map(|(_, node, text)| json!({ "id": node, "name": "qa", "seq": 3, "kind": null, "text": text }))
                .collect();
            status.insert(id.to_string(), json!({ "error_nodes": errs, "answered": null }));
        }
        let index: Vec<Value> = ids.iter().map(|id| json!({ "id": id, "name": format!("{id}-name") })).collect();
        json!({ "index": { "graphs": index }, "status": status, "inbox_rev": 1, "started_ms": 1 })
    }

    fn machine<'a>(name: &'a str, inbox: Option<&'a InboxResponse>, graphs: Option<&'a Value>) -> MachineInput<'a> {
        MachineInput { machine: name, label: name, inbox, graphs, connected: true }
    }

    fn ids(graphs: &Value) -> Vec<String> {
        graphs_of(graphs).into_iter().map(|(id, _)| id).collect()
    }

    /// Stage 2 test 2: the badge counts what the user must act on, in its color; replies alone
    /// are a dot.
    #[test]
    fn the_badge_counts_questions_errors_and_long_blocks_and_a_reply_is_a_dot() {
        let graphs = graphs_json(&["g1"], &[]);
        let mut inbox = InboxResponse { replies: vec![reply("g1", 10, 100)], ..Default::default() };
        let mut read = ReadMarks::default();
        // First seen: its reply is read. Nothing to show.
        assert!(read.observe("local", &ids(&graphs), &inbox.replies, false));
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!(view.badge(0), Badge::None);
        assert_eq!(view.tooltip(), "수신함");
        // A new reply: a dot.
        inbox.replies.insert(0, reply("g1", 11, 200));
        read.observe("local", &ids(&graphs), &inbox.replies, false);
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!(view.badge(0), Badge::Dot);
        // A default question isn't counted; a blocking one and a long block are, in amber.
        inbox.questions = vec![question("g1", 20, 300, true), question("g1", 21, 310, false)];
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!((view.questions.len(), view.defaults.len()), (1, 1));
        assert_eq!(view.badge(1), Badge::Count { n: 2, red: false });
        // An error makes it red.
        let graphs = graphs_json(&["g1"], &[("g1", 3, "로그인이 필요해요")]);
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!(view.badge(1), Badge::Count { n: 3, red: true });
        assert_eq!(view.tooltip(), "수신함 · 질문 1 · 오류 1");
        assert_eq!(view.errors[0].text, "로그인이 필요해요");
        assert_eq!(view.errors[0].seq, 3);
        // Dismissed: out of the list and the count, until the agent fails again.
        let gone = HashSet::from([("local".to_string(), "g1".to_string(), 3, 3)]);
        assert_eq!(view.clone().without_dismissed(&gone).badge(1), Badge::Count { n: 2, red: false });
        let again = HashSet::from([("local".to_string(), "g1".to_string(), 3, 2)]);
        assert_eq!(view.clone().without_dismissed(&again).badge(1), Badge::Count { n: 3, red: true });
        // Read: back to the count without the dot's reason.
        assert!(read.mark_all_read(&view));
        let fine = graphs_json(&["g1"], &[]);
        let view = build(&[machine("local", Some(&inbox), Some(&fine))], &read);
        assert_eq!(view.badge(0), Badge::Count { n: 1, red: false });
        inbox.questions.clear();
        let view = build(&[machine("local", Some(&inbox), Some(&fine))], &read);
        assert_eq!(view.badge(0), Badge::None);
    }

    /// Stage 2 test 2: questions oldest first, the rest newest first, across machines, whose
    /// names go before the graph's when there are several; while the user writes nothing moves
    /// and a new card goes below.
    #[test]
    fn several_machines_come_together_in_order() {
        let home = InboxResponse {
            questions: vec![question("a", 5, 500, true), question("a", 6, 50, false)],
            replies: vec![reply("a", 7, 700)],
            ..Default::default()
        };
        let work = InboxResponse {
            questions: vec![question("b", 1, 100, true), question("b", 2, 900, false)],
            replies: vec![reply("b", 3, 300), reply("b", 4, 800)],
            ..Default::default()
        };
        let (gh, gw) = (graphs_json(&["a"], &[]), graphs_json(&["b"], &[("b", 9, "멈춤")]));
        let machines = [
            MachineInput {
                machine: "home", label: "집 서버", inbox: Some(&home), graphs: Some(&gh), connected: true
            },
            MachineInput { machine: "work", label: "회사", inbox: Some(&work), graphs: Some(&gw), connected: false },
        ];
        let view = build(&machines, &ReadMarks::default());
        let q: Vec<(&str, u64)> = view.questions.iter().map(|q| (q.machine.as_str(), q.question.id)).collect();
        assert_eq!(q, vec![("work", 1), ("home", 5)]);
        assert_eq!(view.questions[0].place, "회사 › b-name");
        assert!(!view.questions[0].connected && view.questions[1].connected);
        let d: Vec<u64> = view.defaults.iter().map(|q| q.question.id).collect();
        assert_eq!(d, vec![2, 6]);
        let r: Vec<u64> = view.replies.iter().map(|r| r.reply.id).collect();
        assert_eq!(r, vec![4, 7, 3]);
        assert_eq!(view.errors[0].place, "회사 › b-name");
        // One machine: the graph's name alone.
        let view = build(&machines[..1], &ReadMarks::default());
        assert_eq!(view.questions[0].place, "a-name");

        // While writing: what is shown stays put, a gone one leaves, a new one goes below.
        assert_eq!(keep_order(&[3, 1, 2], &[1, 2, 3]), vec![3, 1, 2]);
        assert_eq!(keep_order(&[3, 1, 2], &[0, 1, 3, 4]), vec![3, 1, 0, 4]);
        assert_eq!(keep_order::<u64>(&[], &[2, 1]), vec![2, 1]);
    }

    /// Stage 2 test 2: read marks are saved on this PC; a graph seen for the first time has its
    /// replies read; a reply that came while the app was off is unread; ids and graphs that are
    /// gone leave the file; the dot of a graph is an unread reply or an error, not an answer.
    #[test]
    fn read_marks_survive_a_restart_and_a_new_graph_starts_read() {
        let dir = std::env::temp_dir().join(format!("wovi-inbox-read-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let graphs = graphs_json(&["g1", "g2"], &[]);
        let mut replies = vec![reply("g1", 1, 10), reply("g1", 2, 20)];
        let mut read = ReadMarks::load(&dir);
        assert_eq!(read, ReadMarks::default());
        // First look: everything there is read; g2 has nothing yet but is seen.
        assert!(read.observe("m", &ids(&graphs), &replies, false));
        assert!(read.is_read("m", "g1", 1) && read.is_read("m", "g1", 2));
        assert!(read.machines["m"].contains_key("g2"));
        assert!(!read.observe("m", &ids(&graphs), &replies, false), "nothing new: nothing to save");
        read.save(&dir).unwrap();

        // The app is off; replies come to both graphs; the oldest leaves the list.
        replies = vec![reply("g1", 2, 20), reply("g1", 3, 30), reply("g2", 4, 40)];
        let mut read = ReadMarks::load(&dir);
        assert!(read.observe("m", &ids(&graphs), &replies, false));
        assert!(!read.is_read("m", "g1", 3) && !read.is_read("m", "g2", 4), "came while the app was off");
        assert!(read.is_read("m", "g1", 2));
        assert!(!read.machines["m"]["g1"].contains(&1), "gone from the list, gone from the file");
        let inbox = InboxResponse { replies: replies.clone(), ..Default::default() };
        let input =
            MachineInput { machine: "m", label: "m", inbox: Some(&inbox), graphs: Some(&graphs), connected: true };
        let view = build(&[input], &read);
        assert!(view.graph_dot("m", "g1") && view.graph_dot("m", "g2"));
        assert!(read.mark_read("m", "g2", 4));
        let view = build(&[input], &read);
        assert!(!view.graph_dot("m", "g2"));

        // A graph created meanwhile, already with a reply: read. A deleted graph leaves.
        let graphs = graphs_json(&["g1", "g3"], &[]);
        replies.push(reply("g3", 1, 50));
        read.observe(
            "m",
            &ids(&graphs),
            &replies.iter().filter(|r| r.graph != "g2").cloned().collect::<Vec<_>>(),
            false,
        );
        assert!(read.is_read("m", "g3", 1));
        assert!(!read.machines["m"].contains_key("g2"));
        // A graph with an error has the dot; one whose question was answered doesn't.
        let graphs = graphs_json(&["g1", "g3"], &[("g3", 2, "오류")]);
        let inbox = InboxResponse { replies: vec![reply("g3", 1, 50)], ..Default::default() };
        let input =
            MachineInput { machine: "m", label: "m", inbox: Some(&inbox), graphs: Some(&graphs), connected: true };
        let view = build(&[input], &read);
        assert!(view.graph_dot("m", "g3"));
        assert!(!view.graph_dot("m", "g1"));

        // Another machine has marks of its own.
        assert!(!read.is_read("other", "g1", 2));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Stage 2 test 2: an older backend has no `/api/inbox`; the inbox shows its errors and each
    /// graph's newest reply from `/api/graphs`, and no question.
    #[test]
    fn an_older_backend_shows_its_errors_and_newest_replies() {
        let mut graphs = graphs_json(&["g1", "g2"], &[("g2", 4, "실행 실패")]);
        graphs["status"]["g1"]["answered"] = json!({ "node": 2, "name": "head\u{202E}", "ms": 1_000 });
        let mut read = ReadMarks::default();
        let older = older_backend_inbox(&graphs);
        assert_eq!(older.replies.len(), 1);
        assert_eq!((older.replies[0].id, older.replies[0].name.as_str()), (1_000, "head"));
        read.observe("old", &ids(&graphs), &older.replies, true);
        let view = build(&[machine("old", None, Some(&graphs))], &read);
        assert!(view.questions.is_empty() && view.defaults.is_empty());
        assert_eq!(view.errors.len(), 1);
        assert_eq!(view.replies.len(), 1);
        assert!(view.replies[0].read, "first seen");
        // A newer answer is unread.
        graphs["status"]["g1"]["answered"]["ms"] = json!(2_000);
        let older = older_backend_inbox(&graphs);
        read.observe("old", &ids(&graphs), &older.replies, true);
        let view = build(&[machine("old", None, Some(&graphs))], &read);
        assert!(!view.replies[0].read);
        assert_eq!(view.badge(0), Badge::Count { n: 1, red: true });
    }

    /// Review item 7: a machine whose backend was updated (reply ids were when they came, now
    /// request numbers) starts over: its past replies are read, not all new at once.
    #[test]
    fn a_backend_that_gets_the_inbox_starts_its_marks_over() {
        let mut graphs = graphs_json(&["g1"], &[]);
        graphs["status"]["g1"]["answered"] = json!({ "node": 2, "name": "head", "ms": 1_700_000_000_000_i64 });
        let mut read = ReadMarks::default();
        let older = older_backend_inbox(&graphs);
        assert!(read.observe("m", &ids(&graphs), &older.replies, true));
        assert!(read.older.contains("m"));
        let back: ReadMarks = serde_json::from_slice(&serde_json::to_vec(&read).unwrap()).unwrap();
        assert_eq!(back, read, "the flag survives a restart");
        // Updated: the inbox lists request numbers, among them replies the old one never told.
        let replies = vec![reply("g1", 7, 10), reply("g1", 8, 20), reply("g1", 9, 30)];
        assert!(read.observe("m", &ids(&graphs), &replies, false));
        assert!(!read.older.contains("m"));
        assert!(replies.iter().all(|r| read.is_read("m", "g1", r.id)), "first seen again: read");
        assert!(!read.is_read("m", "g1", 1_700_000_000_000), "the old ids went");
        // From then on, as usual: a new reply is unread.
        let more = [replies.clone(), vec![reply("g1", 10, 40)]].concat();
        assert!(!read.observe("m", &ids(&graphs), &more, false), "the marks stay as they were");
        assert!(!read.is_read("m", "g1", 10));
        // Another machine isn't touched.
        read.mark_read("other", "g1", 3);
        assert!(read.observe("m", &ids(&graphs), &older.replies, true), "back to an older one: over again");
        assert!(read.is_read("m", "g1", older.replies[0].id) && read.is_read("other", "g1", 3));
    }

    /// Review: a graph list that came before its inbox doesn't make a new graph first seen
    /// without its replies.
    #[test]
    fn a_new_graph_waits_for_the_inbox_that_has_it() {
        let mut read = ReadMarks::default();
        let one = vec!["g1".to_string()];
        read.observe("m", &one, &[reply("g1", 1, 10)], false);
        // The list names g2 already; the inbox in hand is older and has none of g2's replies.
        let two = vec!["g1".to_string(), "g2".to_string()];
        let now = graphs_to_observe(&read, "m", &two, false);
        assert_eq!(now, one, "g2 waits");
        read.observe("m", &now, &[reply("g1", 1, 10)], false);
        assert!(!read.has_graph("m", "g2"));
        // The inbox caught up: g2 is first seen with its replies, which are read.
        let now = graphs_to_observe(&read, "m", &two, true);
        read.observe("m", &now, &[reply("g1", 1, 10), reply("g2", 5, 20)], false);
        assert!(read.is_read("m", "g2", 5));
        // A graph that is gone still leaves while the inbox lags.
        let now = graphs_to_observe(&read, "m", &["g2".to_string()], false);
        read.observe("m", &now, &[], false);
        assert!(!read.has_graph("m", "g1"));
    }

    #[test]
    fn a_replys_row_has_its_first_three_lines() {
        assert_eq!(reply_lines("하나\n\n둘\n셋\n넷", 3), "하나\n둘\n셋");
    }
}
