//! Folding an editor's saves into the backend's graph without undoing what agents did meanwhile
//! (docs/graph-edit-mcp-spec.md §5.3): saves that are lists of diffs, and the old shape of the
//! whole graph plus the revision it was based on.

use std::collections::HashSet;

use super::graph_change::{GraphChange, Renumbering, SaveResult};
use super::{AgentRuntime, ChangeSource, State};
use crate::graph_diff::{ApplyReport, GraphDiff};
use crate::model::{Edge, Graph};
use serde_json::Value;

/// The file in a graph's log folder that keeps what the user's saves deleted, across restarts.
pub const SAVE_DELETIONS_FILE: &str = "graph-saves.log";

/// The size past which that file starts over (the one before stays as `graph-saves.log.1`).
const SAVE_DELETIONS_MAX_BYTES: u64 = 1 << 20;

/// One diff an editor saved.
#[derive(Clone, Debug)]
pub struct EditorChange {
    pub save_id: String,
    pub diff: GraphDiff,
    /// The revision of the graph the editor changed (editors before 0.3.3 don't say).
    pub base_rev: Option<u64>,
}

/// Who a save came from, as far as it says, for the record of what it deleted.
#[derive(Clone, Copy, Debug, Default)]
pub struct SaveFrom<'a> {
    pub save_id: Option<&'a str>,
    /// The app and its version, from newer editors.
    pub client: Option<&'a str>,
    /// The whole graph of an editor before 0.3.1, which has no save id; else a diff.
    pub whole: bool,
}

/// The editor session a save id belongs to: "{session}-{n}".
fn session_of(save_id: &str) -> &str {
    save_id.rsplit_once('-').map_or(save_id, |(session, _)| session)
}

/// One line for each agent, group and edge `diff` deleted; `after` is the graph it left.
fn deletion_lines(diff: &GraphDiff, after: &Graph) -> Vec<String> {
    let deleted_name = |id: u64| {
        diff.node_changes().iter().find(|(i, ..)| *i == id).and_then(|(_, b, _)| b.as_ref()).map(|n| n.name.clone())
    };
    let name = |id: u64| {
        one_line(&deleted_name(id).or_else(|| after.node(id).map(|n| n.name.clone())).unwrap_or_default(), NAME_CHARS)
    };
    let mut lines = Vec::new();
    for (id, b, a) in diff.node_changes() {
        if let (Some(b), None) = (b, a) {
            lines.push(format!("에이전트 '{}' ({id})", one_line(&b.name, NAME_CHARS)));
        }
    }
    for (id, b, a) in diff.group_changes() {
        if let (Some(b), None) = (b, a) {
            lines.push(format!("그룹 '{}' ({id})", one_line(&b.name, NAME_CHARS)));
        }
    }
    for (e, b, a) in diff.edge_changes() {
        if *b && !*a {
            lines.push(format!("선 {} → {} ({} → {})", name(e.from), name(e.to), e.from, e.to));
        }
    }
    lines
}

/// How much of a name, save id and client a line of the record keeps.
const NAME_CHARS: usize = 64;
const SAVE_ID_CHARS: usize = 64;
const CLIENT_CHARS: usize = 80;

/// `text` on one line of at most `max` characters: what a client sends can't add lines of its
/// own to the logs.
fn one_line(text: &str, max: usize) -> String {
    let mut out: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Writes `lines` (from [`State::deletion_record`]) to the backend's log and to the record in the
/// graph's log folder `dir`. Not under the state's lock: it waits for the disk.
fn write_deletion_record(dir: Option<&std::path::Path>, lines: &[String]) {
    for line in lines {
        crate::daemon_log::line(line);
    }
    let Some(dir) = dir.filter(|_| !lines.is_empty()) else { return };
    // Two saves at once must not both start the file over: the second would put the first's
    // fresh file over the older record.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let text: String = lines.iter().map(|l| format!("{now} {l}\n")).collect();
    let file = dir.join(SAVE_DELETIONS_FILE);
    // One older file is kept, so the record never grows past twice this.
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > SAVE_DELETIONS_MAX_BYTES) {
        std::fs::rename(&file, dir.join(format!("{SAVE_DELETIONS_FILE}.1"))).ok();
    }
    let written = std::fs::create_dir_all(dir).and_then(|_| {
        use std::io::Write as _;
        std::fs::OpenOptions::new().create(true).append(true).open(&file).and_then(|mut f| f.write_all(text.as_bytes()))
    });
    if let Err(e) = written {
        crate::daemon_log::line(&format!("저장 기록을 남기지 못했어요 ({}): {e}", dir.display()));
    }
}

/// Agent 0 would take the user's questions (`to` 0, docs/ask-user-spec.md 2.1).
const NODE_ZERO: &str = "번호 0인 에이전트는 만들 수 없어요";

/// Ids and watermarks past this are refused: nobody makes that many, and `next_id` adds one.
const MAX_ID: u64 = 1 << 48;

/// How many ids `reserve_ids` hands out at a time.
pub const RESERVED_IDS: u64 = 100;

/// A graph an old editor sent.
pub enum Received<'a> {
    /// Complete: every field is the editor's own value.
    Typed(&'a Graph),
    /// As it came over the wire. A field the editor's version doesn't know is missing from it,
    /// which means: not changed.
    Json(&'a Value),
}

/// What a save answers: the merged graph and its revision, and what became of each diff.
pub struct EditorSave {
    pub graph: Graph,
    pub rev: u64,
    pub results: Vec<SaveResult>,
}

fn has(g: &Graph, id: u64) -> bool {
    g.node(id).is_some() || g.group(id).is_some()
}

fn ids(g: &Graph) -> Vec<u64> {
    g.nodes.iter().map(|n| n.id).chain(g.groups.iter().map(|x| x.id)).collect()
}

/// Gives the agent or group `old` the number `new` everywhere: members, edges, spawn links.
fn renumber(g: &mut Graph, old: u64, new: u64) {
    for n in &mut g.nodes {
        if n.id == old {
            n.id = new;
        }
        if n.spawned_by == Some(old) {
            n.spawned_by = Some(new);
        }
        if n.group == Some(old) {
            n.group = Some(new);
        }
    }
    for group in &mut g.groups {
        if group.id == old {
            group.id = new;
        }
        for m in &mut group.members {
            if *m == old {
                *m = new;
            }
        }
    }
    for e in &mut g.edges {
        if e.from == old {
            e.from = new;
        }
        if e.to == old {
            e.to = new;
        }
    }
    g.next_id_hint = g.next_id_hint.max(new + 1);
}

/// `given` as an old editor sent it, with every field it left out taken from `reference`: the
/// keys of an agent or group, and of the limits. A whole section that is missing is `reference`'s
/// too. Only the keys of the default models and efforts are the editor's: one it left out is one
/// it removed.
fn complete(reference: &Graph, given: &Value) -> Result<Graph, String> {
    let invalid = |e: &dyn std::fmt::Display| format!("invalid graph: {e}");
    let Value::Object(given) = given else { return Err(invalid(&"expected an object")) };
    let mut out = serde_json::to_value(reference).map_err(|e| invalid(&e))?;
    let Value::Object(map) = &mut out else { return Err(invalid(&"expected an object")) };
    for (key, value) in given {
        match (key.as_str(), value) {
            ("nodes" | "groups", Value::Array(items)) => {
                let known = map.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
                let items = items.iter().map(|item| fill_item(&known, item)).collect();
                map.insert(key.clone(), Value::Array(items));
            }
            ("limits", Value::Object(limits)) => match map.get_mut("limits") {
                Some(Value::Object(current)) => current.extend(limits.clone()),
                _ => {
                    map.insert(key.clone(), value.clone());
                }
            },
            _ => {
                map.insert(key.clone(), value.clone());
            }
        }
    }
    serde_json::from_value(out).map_err(|e| invalid(&e))
}

/// An agent or group object with the keys it lacks taken from the one with its id in `known`.
fn fill_item(known: &[Value], item: &Value) -> Value {
    let Value::Object(map) = item else { return item.clone() };
    let mut map = map.clone();
    let old = map.get("id").and_then(|id| known.iter().find(|k| k.get("id") == Some(id)));
    if let Some(Value::Object(old)) = old {
        for (key, value) in old {
            map.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    Value::Object(map)
}

impl State {
    /// The graph as an editor that has seen revision `seen` holds it: the graph at `seen` with
    /// every later save of an editor applied again (its own and other editors'), but no change an
    /// agent or the app made. Built by undoing the history back to `seen`. `None` when the
    /// history doesn't reach back that far (a restart, more than 200 changes) or `seen` is not a
    /// revision this graph has had.
    fn base_at(&self, seen: u64) -> Option<Graph> {
        if seen > self.graph_rev || self.graph_history.is_too_old(seen) {
            return None;
        }
        let entries = self.graph_history.entries();
        let mut g = self.graph.clone();
        for entry in entries.iter().rev().take_while(|e| e.rev > seen) {
            entry.diff.inverse().apply(&mut g);
        }
        for entry in entries.iter().filter(|e| e.rev > seen && e.source.editor_save) {
            entry.diff.apply(&mut g);
        }
        Some(g)
    }

    /// The agents and groups made after revision `seen` by a newer editor (its saves carry a
    /// `save_id`), an agent or the app: not by an old editor, whose numbers can clash.
    fn made_by_others_since(&self, seen: u64) -> Vec<u64> {
        self.graph_history
            .entries()
            .iter()
            .filter(|e| e.rev > seen && (e.source.save_id.is_some() || !e.source.editor_save))
            .flat_map(|e| e.diff.added_ids())
            .collect()
    }

    /// The revision at which something made the agent or group `id`.
    fn created_at(&self, id: u64) -> u64 {
        self.graph_history.entries().iter().find(|e| e.diff.adds(id)).map_or(self.graph_rev, |e| e.rev)
    }

    /// Leaves out of `diff`, made by an editor on the graph at revision `base`, the deletions of
    /// what someone else made after that: agents, an app, another editor session. When the history
    /// doesn't reach back to `base` (a restart, many changes) nothing tells those apart, and no
    /// deletion stays. Returns how many were left out.
    fn keep_what_others_made(&self, diff: &mut GraphDiff, base: u64, save_id: &str) -> usize {
        let before = diff.removals();
        if base > self.graph_rev || self.graph_history.is_too_old(base) {
            diff.drop_deletes();
            return before.saturating_sub(diff.removals());
        }
        let own = |c: &GraphChange| {
            c.source.editor_save && c.source.save_id.as_deref().is_some_and(|id| session_of(id) == session_of(save_id))
        };
        let others: Vec<&GraphChange> =
            self.graph_history.entries().iter().filter(|c| c.rev > base && !own(c)).collect();
        let made: HashSet<u64> = others.iter().flat_map(|c| c.diff.added_ids()).collect();
        let edges: HashSet<Edge> = others
            .iter()
            .flat_map(|c| c.diff.edge_changes().iter().filter(|(_, b, a)| !*b && *a).map(|(e, ..)| *e))
            .collect();
        diff.forget_unknown(|id| made.contains(&id));
        diff.forget_edges(|e| edges.contains(e));
        before.saturating_sub(diff.removals())
    }

    /// The lines of the record for each agent, group and edge the user's save that made the
    /// newest change deleted; [`write_deletion_record`] writes them.
    fn deletion_record(&self, rev_before: u64, from: SaveFrom<'_>) -> Vec<String> {
        if self.graph_rev == rev_before {
            return Vec::new();
        }
        let Some(change) = self.graph_history.entries().back().filter(|c| c.source.editor_save) else {
            return Vec::new();
        };
        let who = format!(
            "rev {} · save_id {} · {}",
            self.graph_rev,
            match (from.save_id, from.whole) {
                (Some(id), _) => one_line(id, SAVE_ID_CHARS),
                (None, true) => "없음(통째 저장)".into(),
                (None, false) => "없음".into(),
            },
            from.client.map_or("0.3.2 이전 앱".into(), |c| one_line(c, CLIENT_CHARS)),
        );
        deletion_lines(&change.diff, &self.graph)
            .iter()
            .map(|item| format!("사용자 저장이 지웠어요: {item} · {who}"))
            .collect()
    }

    fn result_of(&self, save_id: &str, applied: Result<ApplyReport, String>) -> SaveResult {
        let mut result = SaveResult { save_id: save_id.to_string(), rev: self.graph_rev, ..Default::default() };
        match applied {
            Ok(report) => {
                result.ok = true;
                result.renamed = report.renamed;
                result.skipped = report.skipped_edges;
                result.missing = report.missing;
                result.left_out = report.clashed;
            }
            Err(e) => result.error = Some(e),
        }
        result
    }

    /// Applies one diff an editor saved. A save that was already applied is answered again, not
    /// applied again. With the revision it was made on, it deletes nothing that someone else
    /// made after that.
    /// What it deleted goes to `record`.
    pub(super) fn save_diff(
        &mut self,
        change: &EditorChange,
        client: Option<&str>,
        record: &mut Vec<String>,
    ) -> SaveResult {
        let save_id = change.save_id.as_str();
        if !save_id.is_empty()
            && let Some(done) = self.graph_history.save(save_id)
        {
            return done.clone();
        }
        let mut diff = change.diff.clone();
        let kept = change.base_rev.map_or(0, |base| self.keep_what_others_made(&mut diff, base, save_id));
        let rev_before = self.graph_rev;
        let applied = if diff.max_id() >= MAX_ID {
            Err("번호가 너무 커요".to_string())
        } else if diff.node_changes().iter().any(|(id, b, a)| *id == 0 && b.is_none() && a.is_some())
            && self.graph.node(0).is_none()
        {
            Err(NODE_ZERO.to_string())
        } else {
            let source = ChangeSource {
                save_id: (!save_id.is_empty()).then(|| save_id.to_string()),
                ..ChangeSource::user_save()
            };
            self.change_graph(source, |g| diff.apply_checked(g))
        };
        if applied.is_ok() {
            let from = SaveFrom { save_id: Some(save_id).filter(|id| !id.is_empty()), client, whole: false };
            record.extend(self.deletion_record(rev_before, from));
        }
        let mut result = self.result_of(save_id, applied);
        if result.ok {
            result.kept = kept;
        }
        if !save_id.is_empty() {
            self.graph_history.remember_save(result.clone());
        }
        result
    }

    /// Applies a whole graph an old editor sent, that was based on revision `seen`: only what the
    /// editor changed since, not what agents did meanwhile.
    /// What it deleted goes to `record`.
    pub(super) fn save_graph_from(
        &mut self,
        received: Received<'_>,
        seen: u64,
        record: &mut Vec<String>,
    ) -> Result<SaveResult, String> {
        let base = self.base_at(seen);
        let mut graph = match received {
            Received::Typed(g) => g.clone(),
            Received::Json(raw) => complete(base.as_ref().unwrap_or(&self.graph), raw)?,
        };
        if graph.next_id_hint >= MAX_ID || ids(&graph).iter().any(|id| *id >= MAX_ID) {
            return Err("번호가 너무 커요".into());
        }
        // A graph that has agent 0 already stays editable; one isn't made.
        if graph.node(0).is_some() && self.graph.node(0).is_none() {
            return Err(NODE_ZERO.into());
        }
        // What the editor can't have known of, so can't have deleted: numbers from its own next
        // number on, and what a newer editor, an agent or the app made after `seen` (a newer
        // editor takes its numbers from a reserved range, which can lie below that next number).
        let known_below = graph.next_id();
        let made_since = self.made_by_others_since(seen);
        // A new agent it made under a number an agent had since made too: the editor sent this
        // before, so it already has another number.
        for r in self.graph_history.renumbered() {
            if seen < r.since_rev && has(&graph, r.old) {
                renumber(&mut graph, r.old, r.new);
            }
        }
        let mut renumbered = Vec::new();
        let diff = match &base {
            Some(base) => {
                for old in ids(&graph) {
                    if !has(base, old) && has(&self.graph, old) {
                        let new = self.graph.next_id().max(graph.next_id()).max(base.next_id());
                        let since_rev = self.created_at(old);
                        renumber(&mut graph, old, new);
                        renumbered.push(Renumbering { old, new, since_rev });
                    }
                }
                GraphDiff::between(base, &graph).map(|mut diff| {
                    diff.forget_unknown(|id| id >= known_below || made_since.contains(&id));
                    diff
                })
            }
            // Nothing to tell what the editor changed: its values stand where it has the field,
            // and nothing is deleted. An agent or the app made things the editor can't have seen
            // (the history only holds what came after `seen`), so a number it made up that one of
            // them has is another thing.
            None => {
                if self.graph_history.is_too_old(seen) {
                    let made = self.made_by_others_since(0);
                    for old in ids(&graph) {
                        if made.contains(&old) && has(&self.graph, old) {
                            let new = self.graph.next_id().max(graph.next_id());
                            let since_rev = self.created_at(old);
                            renumber(&mut graph, old, new);
                            renumbered.push(Renumbering { old, new, since_rev });
                        }
                    }
                }
                GraphDiff::between(&self.graph, &graph).map(|mut diff| {
                    diff.drop_deletes();
                    diff
                })
            }
        };
        let Some(diff) = diff.filter(|d| !d.is_empty()) else {
            return Ok(self.result_of("", Ok(ApplyReport::default())));
        };
        let rev_before = self.graph_rev;
        let applied = self.change_graph(ChangeSource::user_save(), |g| diff.apply_checked(g))?;
        record.extend(self.deletion_record(rev_before, SaveFrom { whole: true, ..SaveFrom::default() }));
        for r in renumbered {
            self.graph_history.remember_renumbering(r);
        }
        Ok(self.result_of("", Ok(applied)))
    }
}

impl AgentRuntime {
    /// Applies the diffs an editor saved, in order. Each is applied or refused on its own.
    pub(crate) fn apply_editor_changes(
        &self,
        changes: &[EditorChange],
        client: Option<&str>,
    ) -> anyhow::Result<EditorSave> {
        anyhow::ensure!(self.remote.is_none(), "editor graph updates must be handled by the backend");
        let mut s = self.lock();
        let before = s.graph_rev;
        let mut record = Vec::new();
        let results: Vec<SaveResult> = changes.iter().map(|c| s.save_diff(c, client, &mut record)).collect();
        let out = EditorSave { graph: s.graph.clone(), rev: s.graph_rev, results };
        let dir = s.saving.log_dir.clone();
        drop(s);
        write_deletion_record(dir.as_deref(), &record);
        if out.rev != before {
            self.bump();
        }
        Ok(out)
    }

    /// [`Self::apply_editor_changes`] for diffs that don't say what they were made on, as editors
    /// before 0.3.3 sent them.
    #[cfg(test)]
    pub(crate) fn apply_editor_diffs(&self, changes: &[(String, GraphDiff)]) -> anyhow::Result<EditorSave> {
        let changes: Vec<EditorChange> = changes
            .iter()
            .map(|(save_id, diff)| EditorChange { save_id: save_id.clone(), diff: diff.clone(), base_rev: None })
            .collect();
        self.apply_editor_changes(&changes, None)
    }

    /// Applies a graph an old editor sent that was based on revision `seen`.
    pub(crate) fn apply_editor_received(&self, received: Received<'_>, seen: u64) -> anyhow::Result<(Graph, u64)> {
        anyhow::ensure!(self.remote.is_none(), "editor graph updates must be handled by the backend");
        let mut s = self.lock();
        let before = s.graph_rev;
        let mut record = Vec::new();
        s.save_graph_from(received, seen, &mut record).map_err(anyhow::Error::msg)?;
        let out = (s.graph.clone(), s.graph_rev);
        let dir = s.saving.log_dir.clone();
        drop(s);
        write_deletion_record(dir.as_deref(), &record);
        if out.1 != before {
            self.bump();
        }
        Ok(out)
    }

    /// Gives out [`RESERVED_IDS`] ids no one will use: the first of them. The id watermark moves
    /// past them in memory; the caller must have it on disk before telling anyone.
    pub(crate) fn reserve_ids(&self) -> anyhow::Result<u64> {
        anyhow::ensure!(self.remote.is_none(), "ids are reserved by the backend");
        let mut s = self.lock();
        let start = s.graph.next_id();
        anyhow::ensure!(start < MAX_ID, "no ids left");
        s.change_graph(ChangeSource::app(), |g| {
            g.next_id_hint = start + RESERVED_IDS;
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap();
        Ok(start)
    }
}

#[cfg(test)]
#[path = "save_record_tests.rs"]
mod save_record_tests;
