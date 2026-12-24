//! The record of agents' graph edits: log lines, what editors see (`/mirror`), and undo
//! (`docs/graph-edit-mcp-spec.md` 6.2, 6.3, 7). Kept in memory with the change history: a restart
//! forgets them, and the log lines stay.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::graph_change::ChangeAuthor;
use super::types::{GraphEditLine, LogMeta, Notice};
use super::{AgentRuntime, ChangeSource, LogKind, State, Status};
use crate::graph_diff::GraphDiff;
use crate::model::{AgentNode, Graph, LimitKind};

/// How many of the latest edits can be undone.
pub const MAX_GRAPH_EDITS: usize = 20;
/// How many items the caller's log line names before "외 N개".
const LINE_ITEMS: usize = 4;

/// One `edit_graph` call that changed the graph. Its number is the graph's revision after it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphEdit {
    pub id: u64,
    pub rev: u64,
    pub by: u64,
    pub by_name: String,
    pub ms: i64,
    /// The lines of the tool's answer (English, for the agent).
    pub summary: Vec<String>,
    /// What it changed, in the words of the log.
    pub items: Vec<String>,
    pub undone: bool,
    /// The agents it added, by id (a name may have been changed on a clash). `None` from an older
    /// backend, whose list doesn't say: the editor then goes by the names in `items`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<Vec<u64>>,
    /// Only on the backend that made it: a mirror gets none.
    #[serde(skip)]
    pub diff: GraphDiff,
}

/// The edits a mirror got: as [`edit_json`] wrote them, the log's words in `summary`.
pub fn decode_edits(v: &Value) -> Vec<GraphEdit> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(GraphEdit {
                id: e["id"].as_u64()?,
                rev: e["rev"].as_u64().unwrap_or_default(),
                by: e["by"].as_u64().unwrap_or_default(),
                by_name: e["by_name"].as_str().unwrap_or_default().to_string(),
                ms: e["ms"].as_i64().unwrap_or_default(),
                summary: Vec::new(),
                items: serde_json::from_value(e["summary"].clone()).unwrap_or_default(),
                undone: e["undone"].as_bool().unwrap_or_default(),
                added: e.get("added").and_then(|a| serde_json::from_value(a.clone()).ok()),
                diff: GraphDiff::default(),
            })
        })
        .collect()
}

impl super::GraphHistory {
    /// A mirror takes the backend's list as it is; `None`: the backend has no graph edits.
    pub(super) fn mirror_edits(&mut self, edits: Option<Vec<GraphEdit>>) {
        self.edits_unknown = edits.is_none();
        self.edits = edits.unwrap_or_default().into();
    }
}

/// What an editor shows of an edit: no instructions, no diff.
pub fn edit_json(e: &GraphEdit) -> Value {
    let mut v = serde_json::json!({
        "id": e.id, "rev": e.rev, "by": e.by, "by_name": e.by_name, "ms": e.ms,
        "summary": e.items, "undone": e.undone,
    });
    if let Some(added) = &e.added {
        v["added"] = serde_json::json!(added);
    }
    v
}

/// The agents a diff adds.
fn added_ids(diff: &GraphDiff) -> Vec<u64> {
    diff.node_changes()
        .iter()
        .filter(|(_, before, after)| before.is_none() && after.is_some())
        .map(|(id, ..)| *id)
        .collect()
}

/// The settings fields an edit may change, with their names in the log.
const FIELDS: [(&str, &str); 5] = [
    ("name", "이름"),
    ("description", "역할"),
    ("system_prompt", "지시사항"),
    ("model", "모델"),
    ("effort", "생각 강도"),
];

fn field(n: &AgentNode, key: &str) -> String {
    match key {
        "name" => n.name.clone(),
        "description" => n.description.clone(),
        "system_prompt" => n.system_prompt.clone(),
        "model" => n.model.clone(),
        _ => n.effort.clone(),
    }
}

fn set_field(n: &mut AgentNode, key: &str, value: String) {
    match key {
        "name" => n.name = value,
        "description" => n.description = value,
        "system_prompt" => n.system_prompt = value,
        "model" => n.model = value,
        _ => n.effort = value,
    }
}

/// An endpoint's name: an agent's or a group's.
fn endpoint_name(g: &Graph, id: u64) -> String {
    g.node(id).map(|n| n.name.clone()).or_else(|| g.group(id).map(|x| x.name.clone())).unwrap_or(format!("#{id}"))
}

/// The diff's changes in the words of the log, in the order of the graph.
fn diff_items(diff: &GraphDiff, g: &Graph) -> Vec<String> {
    let mut items = Vec::new();
    for (id, before, after) in diff.node_changes() {
        // A diff holds only the fields that changed: the name is the graph's.
        let name = endpoint_name(g, *id);
        match (before, after) {
            (None, Some(_)) => items.push(format!("{name} 추가")),
            (Some(b), Some(a)) => {
                for (key, label) in FIELDS {
                    if field(b, key) != field(a, key) {
                        items.push(format!("{name} {label} 변경"));
                    }
                }
                if b.archived != a.archived {
                    items.push(format!("{name} {}", if a.archived { "보관" } else { "복원" }));
                }
            }
            _ => {}
        }
    }
    for (e, before, after) in diff.edge_changes() {
        let (from, to) = (endpoint_name(g, e.from), endpoint_name(g, e.to));
        match (before, after) {
            (false, true) => items.push(format!("{from} → {to} 연결")),
            (true, false) => items.push(format!("{from} → {to} 연결 끊음")),
            _ => {}
        }
    }
    items
}

/// The line on an agent an edit changed, and what opening it shows.
fn changed_agent_line(by: &str, before: &AgentNode, after: &AgentNode) -> Option<(String, String)> {
    let changed: Vec<(&str, &str)> = FIELDS.into_iter().filter(|(k, _)| field(before, k) != field(after, k)).collect();
    let mut parts = Vec::new();
    if !changed.is_empty() {
        let labels: Vec<&str> = changed.iter().map(|(_, l)| *l).collect();
        let labels = labels.join("·");
        parts.push(format!("{by}{} {labels}{} 바꿨어요", subject_particle(by), object_particle(&labels)));
    }
    if before.archived != after.archived {
        let done = if after.archived { "보관했어요" } else { "복원했어요" };
        parts.push(format!("{by}{} {done}", subject_particle(by)));
    }
    if parts.is_empty() {
        return None;
    }
    let details = changed
        .iter()
        .map(|(k, label)| format!("[{label} · 전]\n{}\n\n[{label} · 후]\n{}", field(before, k), field(after, k)))
        .collect::<Vec<_>>()
        .join("\n\n");
    Some((parts.join(" · "), details))
}

/// Whether `word` ends in a Hangul syllable with a final consonant (받침).
fn ends_in_consonant(word: &str) -> bool {
    let last = word.chars().last().map_or(0, u32::from);
    (0xAC00..=0xD7A3).contains(&last) && !(last - 0xAC00).is_multiple_of(28)
}

/// 을 after a final consonant, 를 otherwise.
pub(crate) fn object_particle(word: &str) -> &'static str {
    if ends_in_consonant(word) { "을" } else { "를" }
}

/// The subject particle after `word`: 이 after a Hangul final consonant (`리뷰어팀이`), 가
/// otherwise (`head가`, `검토자가`).
pub(crate) fn subject_particle(word: &str) -> &'static str {
    if ends_in_consonant(word) { "이" } else { "가" }
}

impl State {
    /// Called by `edit_graph` right after its change was committed with `change_graph`: `rev` is
    /// the graph's revision after it, `summary` the lines of its answer. Writes the caller's line
    /// and one on every agent whose settings it changed, and keeps the edit for undo.
    pub(super) fn remember_graph_edit(&mut self, caller: u64, rev: u64, summary: &[String], _touched: &[u64]) {
        let Some(change) = self.graph_history.entries().iter().rev().find(|c| c.rev == rev) else { return };
        let (diff, ms) = (change.diff.clone(), change.ms);
        let by_name = self.name(caller);
        let items = diff_items(&diff, &self.graph);
        let shown = items.iter().take(LINE_ITEMS).cloned().collect::<Vec<_>>().join(" · ");
        let more = items.len().saturating_sub(LINE_ITEMS);
        let line = if more > 0 {
            format!("그래프 편집 · {shown} 외 {more}개")
        } else {
            format!("그래프 편집 · {shown}")
        };
        let meta = LogMeta {
            details: Some(items.join("\n")),
            graph_edit: Some(rev),
            graph_edit_kind: Some(GraphEditLine::Caller),
            ..LogMeta::default()
        };
        self.log_with(caller, LogKind::System, line, meta);
        for (id, before, after) in diff.node_changes() {
            if let (Some(b), Some(a)) = (before, after)
                && let Some((line, details)) = changed_agent_line(&by_name, b, a)
            {
                let details = (!details.is_empty()).then_some(details);
                self.log_with(
                    *id,
                    LogKind::System,
                    line,
                    LogMeta {
                        details,
                        graph_edit: Some(rev),
                        graph_edit_kind: Some(GraphEditLine::Changed),
                        ..LogMeta::default()
                    },
                );
            }
        }
        let added = Some(added_ids(&diff));
        let edit = GraphEdit {
            id: rev,
            rev,
            by: caller,
            by_name,
            ms,
            summary: summary.to_vec(),
            items,
            undone: false,
            added,
            diff,
        };
        let edits = &mut self.graph_history.edits;
        edits.push_back(edit);
        while edits.len() > MAX_GRAPH_EDITS {
            edits.pop_front();
        }
    }

    /// The last agents' graph edits, for `/mirror`.
    pub fn graph_edits_json(&self) -> Vec<Value> {
        self.graph_history.edits.iter().map(edit_json).collect()
    }

    /// The last agents' graph edits, newest last; `None` when the backend has none (an older
    /// one): the editor then dims the switch (`docs/graph-edit-mcp-spec.md` 6.1, 7).
    /// Read by the editor: the switch, the toasts and the undo buttons (`editor/graph_edit_ui.rs`).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn graph_edits(&self) -> Option<&std::collections::VecDeque<GraphEdit>> {
        (!self.graph_history.edits_unknown).then_some(&self.graph_history.edits)
    }

    /// Whether `id` is doing something or has something to do: a turn, an open request to it, or
    /// an item in its inbox.
    fn busy(&self, id: u64) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.status == Status::Running || n.current.is_some() || !n.inbox.is_empty())
            || self.requests.values().any(|r| r.open && r.to == id)
    }

    /// Whether `id` has worked: a session, a turn, or any request to or from it.
    fn has_worked(&self, id: u64) -> bool {
        self.graph.node(id).is_some_and(|n| n.session_id.is_some())
            || self.nodes.get(&id).is_some_and(|n| n.turns > 0 || n.session_id.is_some())
            || self.requests.values().any(|r| r.to == id || r.from == super::Party::Node(id))
    }

    /// Whether anything after revision `rev` changed `id` or an edge of it.
    fn changed_after(&self, rev: u64, id: u64) -> bool {
        self.graph_history.entries().iter().any(|c| c.base_rev >= rev && c.diff.touches(id))
    }
}

/// Why an undo did not happen ([`AgentRuntime::undo_graph_edit`]): the editor shows `message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoError {
    /// The backend refused it, in its words for the user; `status` is the HTTP status it
    /// answers with (409 from this backend).
    Refused { status: u16, message: String },
    /// The backend a mirror follows could not be reached, or its answer read.
    Unreachable(String),
}

impl UndoError {
    fn refused(message: impl Into<String>) -> Self {
        Self::Refused { status: 409, message: message.into() }
    }

    /// From a mirror's call to its backend: a refusal keeps the backend's message as it sent it.
    pub(super) fn from_remote(error: &anyhow::Error) -> Self {
        let message = super::mirror::action_error(error);
        match error.chain().find_map(|c| c.downcast_ref::<crate::remote::RemoteApiError>()) {
            Some(api) => Self::Refused { status: api.status, message },
            None => Self::Unreachable(message),
        }
    }

    /// The HTTP status `POST /graph_undo` answers with.
    pub fn status(&self) -> u16 {
        match self {
            Self::Refused { status, .. } => *status,
            Self::Unreachable(_) => 502,
        }
    }

    /// What the editor shows.
    pub fn message(&self) -> &str {
        match self {
            Self::Refused { message, .. } | Self::Unreachable(message) => message,
        }
    }
}

impl std::fmt::Display for UndoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for UndoError {}

/// What undoing an edit did, as the editor says it.
#[derive(Default)]
struct Undo {
    applied: usize,
    /// Fields and edges someone changed since: left as they are.
    kept: usize,
    notes: Vec<String>,
}

impl AgentRuntime {
    /// Undoes the agent's graph edit `id` (`POST /graph_undo`), as far as nothing changed it since
    /// (`docs/graph-edit-mcp-spec.md` 6.3). Answers what the editor says.
    pub fn undo_graph_edit(&self, id: u64) -> Result<String, UndoError> {
        if let Some(b) = &self.remote {
            let v = b
                .post_result("/graph_undo", serde_json::json!({ "id": id }))
                .map_err(|e| UndoError::from_remote(&e))?;
            return Ok(v["message"].as_str().unwrap_or_default().to_string());
        }
        let mut s = self.lock();
        let Some(edit) = s.graph_history.edits.iter().find(|e| e.id == id).cloned() else {
            return Err(UndoError::refused("이 변경은 오래돼서 되돌릴 수 없어요"));
        };
        if edit.undone {
            return Ok("되돌렸어요".into());
        }
        let plan = plan_undo(&s, &edit);
        let undo = s
            .change_graph(ChangeSource { by: ChangeAuthor::User, editor_save: false, save_id: None }, |g| {
                Ok::<_, String>(apply_undo(g, &plan))
            })
            .map_err(UndoError::refused)?;
        if let Some(e) = s.graph_history.edits.iter_mut().find(|e| e.id == id) {
            e.undone = true;
        }
        let message = undo_message(&edit.by_name, &undo);
        let line = format!("그래프 편집을 되돌렸어요 (rev {}) · {message}", edit.rev);
        let meta =
            LogMeta { graph_edit: Some(edit.id), graph_edit_kind: Some(GraphEditLine::Undone), ..LogMeta::default() };
        s.log_with(edit.by, LogKind::System, line, meta);
        if let Some(n) = s.nodes.get_mut(&edit.by) {
            n.notices.push(Notice {
                from: "user".into(),
                content: format!(
                    "The user undid your graph edit (rev {}): {}. Don't make it again unless asked.",
                    edit.rev,
                    edit.summary.join("; ")
                ),
                expires_ms: None,
            });
        }
        drop(s);
        self.bump();
        Ok(message)
    }
}

/// One step of an undo, decided against the graph as it is now.
enum Step {
    /// Remove an agent the edit added.
    Remove(u64),
    /// Archive it instead: it worked, or was changed since.
    Archive(u64, String),
    /// Set a field back.
    Field(u64, &'static str, String),
    /// Archive or restore back.
    Archived(u64, bool),
    RemoveEdge(u64, u64),
    AddEdge(u64, u64),
    /// Nothing done, with why (shown) or not (counted as changed since).
    Keep(Option<String>),
}

fn plan_undo(s: &State, edit: &GraphEdit) -> Vec<Step> {
    let g = &s.graph;
    let mut steps = Vec::new();
    // Archived agents to restore, decided once the rest of the undo is known (the agent limit).
    let mut restores = Vec::new();
    let since = edit.rev;
    for (id, before, after) in edit.diff.node_changes() {
        let id = *id;
        let Some(now) = g.node(id) else {
            steps.push(Step::Keep(None));
            continue;
        };
        match (before, after) {
            (None, Some(_)) => {
                if s.busy(id) {
                    steps.push(Step::Keep(Some(format!("{}는 일하는 중이라 남겨 뒀어요", now.name))));
                } else if s.has_worked(id) {
                    steps.push(Step::Archive(id, format!("{}는 대화가 있어서 보관했어요", now.name)));
                } else if s.graph_history.is_too_old(since) || s.changed_after(since, id) {
                    steps.push(Step::Archive(id, format!("{}는 그 뒤에 바뀌어서 보관했어요", now.name)));
                } else {
                    steps.push(Step::Remove(id));
                }
            }
            (Some(b), Some(a)) => {
                for (key, _) in FIELDS {
                    let (old, new) = (field(b, key), field(a, key));
                    if old == new {
                        continue;
                    }
                    if field(now, key) != new {
                        steps.push(Step::Keep(None));
                    } else if key == "name"
                        && let Err(why) = g.validate_name(&old, Some(id))
                    {
                        // Taken, or a name from before names were checked (ask-user spec 5.2).
                        let taken = g.nodes.iter().any(|n| n.id != id && n.name.trim() == old.trim())
                            || g.groups.iter().any(|x| x.name.trim() == old.trim());
                        let note = if taken {
                            format!("이름 {old}는 다른 에이전트가 쓰고 있어서 그대로 뒀어요")
                        } else {
                            format!("이름 {old}로 되돌리지 않았어요: {why}")
                        };
                        steps.push(Step::Keep(Some(note)));
                    } else {
                        steps.push(Step::Field(id, key, old));
                    }
                }
                if b.archived != a.archived {
                    if now.archived != a.archived {
                        steps.push(Step::Keep(None));
                    } else if a.archived {
                        restores.push((id, now.name.clone()));
                    } else if s.busy(id) {
                        steps.push(Step::Keep(Some(format!("{}는 일하는 중이라 남겨 뒀어요", now.name))));
                    } else {
                        steps.push(Step::Archived(id, true));
                    }
                }
            }
            _ => {}
        }
    }
    // Undo an archive: restore, within the agent limit, counting what this undo removes,
    // archives and restores before it.
    let leaving = |id: u64| g.node(id).is_some_and(|n| !n.archived);
    let mut live = g.nodes.iter().filter(|n| !n.archived).count();
    for step in &steps {
        match step {
            Step::Remove(id) | Step::Archive(id, _) | Step::Archived(id, true) if leaving(*id) => live -= 1,
            _ => {}
        }
    }
    let limits = g.limits;
    for (id, name) in restores {
        if !limits.is_unlimited(LimitKind::Nodes) && live >= limits.max_nodes as usize {
            steps.push(Step::Keep(Some(format!(
                "에이전트 수 한도({}) 때문에 {name}는 되살리지 못했어요",
                limits.max_nodes
            ))));
        } else {
            live += 1;
            steps.push(Step::Archived(id, false));
        }
    }
    let removed: Vec<u64> =
        steps.iter().filter_map(|s| if let Step::Remove(id) = s { Some(*id) } else { None }).collect();
    // An added agent left in place because it is working keeps the edges the edit gave it.
    let left: Vec<u64> = edit
        .diff
        .node_changes()
        .iter()
        .filter(|(id, before, after)| before.is_none() && after.is_some() && s.busy(*id) && g.node(*id).is_some())
        .map(|(id, _, _)| *id)
        .collect();
    for (e, before, after) in edit.diff.edge_changes() {
        // An agent that is removed takes its edges with it.
        if removed.contains(&e.from) || removed.contains(&e.to) {
            continue;
        }
        if !before && (left.contains(&e.from) || left.contains(&e.to)) {
            continue;
        }
        let there = g.edges.contains(e);
        match (before, after) {
            (false, true) if there => steps.push(Step::RemoveEdge(e.from, e.to)),
            (true, false) if !there => steps.push(Step::AddEdge(e.from, e.to)),
            (false, true) | (true, false) => steps.push(Step::Keep(None)),
            _ => {}
        }
    }
    steps
}

fn apply_undo(g: &mut Graph, plan: &[Step]) -> Undo {
    let mut undo = Undo::default();
    for step in plan {
        match step {
            Step::Remove(id) => {
                g.remove_node(*id);
                undo.applied += 1;
            }
            Step::Archive(id, note) => {
                if let Some(n) = g.node_mut(*id) {
                    n.archived = true;
                }
                undo.applied += 1;
                undo.notes.push(note.clone());
            }
            Step::Field(id, key, value) => {
                if let Some(n) = g.node_mut(*id) {
                    set_field(n, key, value.clone());
                }
                undo.applied += 1;
            }
            Step::Archived(id, archived) => {
                if let Some(n) = g.node_mut(*id) {
                    n.archived = *archived;
                }
                undo.applied += 1;
            }
            Step::RemoveEdge(from, to) => {
                g.edges.retain(|e| !(e.from == *from && e.to == *to));
                undo.applied += 1;
            }
            // Checked here, against the graph as the steps before left it.
            Step::AddEdge(from, to) => match g.add_edge(*from, *to) {
                Ok(()) => undo.applied += 1,
                Err(_) => undo.notes.push("연결 1개는 되살리지 못했어요".into()),
            },
            Step::Keep(Some(note)) => undo.notes.push(note.clone()),
            Step::Keep(None) => undo.kept += 1,
        }
    }
    undo
}

fn undo_message(by_name: &str, undo: &Undo) -> String {
    let head = match (undo.applied, undo.notes.is_empty(), undo.kept) {
        (0, true, _) => Some("그 뒤에 모두 바뀌어서 되돌릴 것이 없어요".to_string()),
        // Nothing done, and each note says why.
        (0, false, _) => None,
        (_, _, 0) => Some(format!("{by_name}의 변경을 되돌렸어요")),
        (_, _, kept) => Some(format!("되돌렸어요. 그 뒤에 바뀐 {kept}곳은 그대로 뒀어요")),
    };
    head.into_iter().chain(undo.notes.iter().cloned()).collect::<Vec<_>>().join(" · ")
}
