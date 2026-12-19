//! The screen side of agents' graph edits (`docs/graph-edit-mcp-spec.md` 5.4, 6.1–6.3): the
//! `그래프 편집` switch, the record lines in the activity with their `되돌리기`, the toast when an
//! agent changes the open graph, and settings fields that an edit changes while they are open.
//! The backend keeps the record and undoes (`runtime/graph_edits.rs`); this only shows it.

use std::collections::{HashMap, HashSet};

use gpui::{AnyElement, ClickEvent, Context, Focusable, Stateful, Window, div, prelude::*, px, relative, rgb};

use super::activity::{ActivityItem, KindFilter};
use super::components::{chip, ghost, toggle_line_dimmed};
use super::theme::{ACCENT, AMBER, BORDER, CODE_BG, FAINT, FS_BODY_SM, MUTED, SURFACE, alpha};
use super::toast::{GraphRef, NodeRef, Severity, ToastAction, ToastSpec};
use super::{Field, GraphEditor, Tab};
use crate::model::{AgentNode, Graph};
use crate::runtime::{GraphEditLine, LogEntry, LogKind, subject_particle};

/// How many changes the caller's record line names before `외 N개` (the backend's rule).
const LINE_ITEMS: usize = 4;
const SWITCH_EXPLAIN: &str =
    "켜면 이 그래프에 에이전트를 추가하고, 에이전트와 연결을 바꿀 수 있어요. 한도와 권한은 못 바꿔요.";
const SWITCH_WARN: &str = "다른 에이전트의 지시사항도 바꿀 수 있어요";
const SWITCH_OLD_BACKEND: &str = "백엔드를 업데이트하면 쓸 수 있어요";

/// One of the backend's last graph edits, as `/mirror` lists it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct EditView {
    pub id: u64,
    /// The graph's revision after it.
    pub rev: u64,
    /// When it was made (epoch milliseconds).
    pub ms: u64,
    pub by: u64,
    pub by_name: String,
    /// What it changed, in the words of the log (`qa-docs 추가`, `head → qa-docs 연결`).
    pub items: Vec<String>,
    pub undone: bool,
    /// The agents it added, by id; `None` from an older backend (then the names in `items`).
    pub added: Option<Vec<u64>>,
}

/// Which record line of a graph edit a log line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GeLine {
    /// On the agent that made the edit: `그래프 편집 · …`, with `되돌리기`.
    Caller,
    /// On an agent it changed: `head가 지시사항을 바꿨어요`, opening to the text before and after.
    Changed,
    /// On the caller, when the user undid it.
    Undo,
}

/// The record line `e` is, if it is one: a system line with an edit number or details. The
/// backend says which (`graph_edit_kind`); lines of an older backend are told by their words.
pub(super) fn ge_line(e: &LogEntry) -> Option<GeLine> {
    if e.kind != LogKind::System || (e.graph_edit.is_none() && e.details.is_none()) {
        return None;
    }
    match e.graph_edit_kind {
        Some(GraphEditLine::Caller) => return Some(GeLine::Caller),
        Some(GraphEditLine::Changed) => return Some(GeLine::Changed),
        Some(GraphEditLine::Undone) => return Some(GeLine::Undo),
        Some(GraphEditLine::Other) | None => {}
    }
    Some(if e.text.starts_with("그래프 편집을 되돌렸어요") {
        GeLine::Undo
    } else if e.text.starts_with("그래프 편집 · ") {
        GeLine::Caller
    } else {
        GeLine::Changed
    })
}

/// Whether `e` is the caller's record line of edit `edit` (where `보기` goes).
pub(super) fn records_edit_line(e: &LogEntry, edit: u64) -> bool {
    e.graph_edit == Some(edit) && ge_line(e) == Some(GeLine::Caller)
}

/// Whether card `item` is the caller's record line of edit `edit`.
pub(super) fn records_edit(item: &ActivityItem, edit: u64) -> bool {
    matches!(item, ActivityItem::Message(e) if records_edit_line(e, edit))
}

/// The caller's line: the first four changes and `외 N개`, or all of them when opened.
pub(super) fn ge_caller_text(items: &[String], all: bool) -> String {
    let shown = if all { items.len() } else { items.len().min(LINE_ITEMS) };
    let mut line = format!("그래프 편집 · {}", items[..shown].join(" · "));
    if shown < items.len() {
        line.push_str(&format!(" 외 {}개", items.len() - shown));
    }
    line
}

/// Whether a record line opens: the caller's when it names fewer changes than it has, a changed
/// agent's when it has the text before and after.
pub(super) fn ge_expandable(line: GeLine, details: Option<&str>) -> bool {
    let Some(details) = details.filter(|d| !d.trim().is_empty()) else { return false };
    match line {
        GeLine::Caller => details.lines().count() > LINE_ITEMS,
        GeLine::Changed => true,
        GeLine::Undo => false,
    }
}

/// `· 추가 1 · 연결 1 · 변경 1`: the changes of an edit by kind, the kinds it has.
pub(super) fn ge_counts(items: &[String]) -> String {
    // The longer ending first: `연결 끊음` also ends a word after `연결`.
    const KINDS: [(&str, &str); 6] = [
        (" 추가", "추가"),
        (" 연결 끊음", "연결 끊음"),
        (" 연결", "연결"),
        (" 변경", "변경"),
        (" 보관", "보관"),
        (" 복원", "복원"),
    ];
    let mut counts = [0usize; KINDS.len()];
    for item in items {
        if let Some(k) = KINDS.iter().position(|(end, _)| item.ends_with(end)) {
            counts[k] += 1;
        }
    }
    // Shown in the spec's order: added, connected, changed, then the rest.
    [0, 2, 3, 1, 4, 5]
        .into_iter()
        .filter(|&k| counts[k] > 0)
        .map(|k| format!(" · {} {}", KINDS[k].1, counts[k]))
        .collect()
}

/// The toast for `count` edits by `by` while its toast is up, and whether it has `되돌리기`: one
/// edit says what it did; more say how many, and are undone from the record.
pub(super) fn ge_toast_text(by: &str, items: &[String], count: usize) -> (String, bool) {
    if count <= 1 {
        (format!("{by}{} 그래프를 바꿨어요{}", subject_particle(by), ge_counts(items)), true)
    } else {
        (format!("{by}{} 그래프를 {count}번 바꿨어요", subject_particle(by)), false)
    }
}

/// How many edits an agent's toast counts after `new` more: added to the toast that is still up,
/// or from zero.
pub(super) fn ge_toast_count(up: Option<usize>, new: usize) -> usize {
    up.unwrap_or(0) + new
}

/// What a record line's `되돌리기` is now (spec 6.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UndoState {
    Available,
    /// Pressed, the answer not back: dimmed, not pressed again.
    Waiting,
    /// `되돌렸어요` instead of the button.
    Undone,
    /// Older than the last 20, or the backend restarted: no button.
    Gone,
    /// Disconnected: pressing it says why nothing happens.
    Blocked,
}

impl UndoState {
    /// For the row's measure (`row_key`).
    fn code(self) -> u8 {
        match self {
            Self::Available => 1,
            Self::Waiting => 2,
            Self::Undone => 3,
            Self::Gone => 4,
            Self::Blocked => 5,
        }
    }
}

/// The state of edit `id`'s button: `edits` is the backend's list (`None`: an older backend),
/// `waiting` whether its undo is on its way, `done` the edits this window undid.
pub(super) fn ge_undo_state(
    edits: Option<&[EditView]>,
    id: u64,
    waiting: bool,
    done: &HashSet<u64>,
    can_edit: bool,
) -> UndoState {
    if waiting {
        return UndoState::Waiting;
    }
    match edits.and_then(|l| l.iter().find(|e| e.id == id)) {
        None => UndoState::Gone,
        Some(e) if e.undone || done.contains(&id) => UndoState::Undone,
        Some(_) if !can_edit => UndoState::Blocked,
        Some(_) => UndoState::Available,
    }
}

/// How the switch looks: `dimmed` (with why) on a backend without graph edits, the yellow line
/// while it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SwitchLook {
    pub dimmed: Option<&'static str>,
    pub warn: Option<&'static str>,
}

pub(super) fn ge_switch(backend_has_edits: bool, on: bool) -> SwitchLook {
    if !backend_has_edits {
        return SwitchLook { dimmed: Some(SWITCH_OLD_BACKEND), warn: None };
    }
    SwitchLook { dimmed: None, warn: on.then_some(SWITCH_WARN) }
}

/// What a settings field does when the graph's value of it changed from elsewhere (5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldSync {
    /// Nothing changed.
    Same,
    /// The field already shows the new value.
    Adopt,
    /// Not being typed in: it shows the new value.
    Replace,
    /// Being typed in: the text stays, with `…가 이 칸을 바꿨어요 [새 내용 보기]` under it.
    Notice,
}

/// `known`: the value the field last took in; `now`: the graph's; `input`: the field's text.
pub(super) fn ge_field_sync(known: &str, now: &str, input: &str, focused: bool) -> FieldSync {
    if known == now {
        FieldSync::Same
    } else if input == now {
        FieldSync::Adopt
    } else if focused {
        FieldSync::Notice
    } else {
        FieldSync::Replace
    }
}

/// The field left with its notice up: it shows the new value unless the user typed since, whose
/// text then is the value.
pub(super) fn ge_blur_replaces(typed: bool, input: &str, now: &str) -> bool {
    !typed && input != now
}

pub(super) fn ge_field_notice_text(by: Option<&str>) -> String {
    match by {
        Some(by) => format!("{by}{} 이 칸을 바꿨어요", subject_particle(by)),
        None => "다른 곳에서 이 칸을 바꿨어요".to_string(),
    }
}

/// A field's text in the graph, for the text fields an edit elsewhere can change.
pub(super) fn field_text(g: &Graph, owner: u64, field: Field) -> Option<String> {
    match field {
        Field::Name => g.node(owner).map(|n| n.name.clone()),
        Field::Description => g.node(owner).map(|n| n.description.clone()),
        Field::System => g.node(owner).map(|n| n.system_prompt.clone()),
        Field::GroupName => g.group(owner).map(|x| x.name.clone()),
        Field::GroupDescription => g.group(owner).map(|x| x.description.clone()),
        _ => None,
    }
}

/// The word an edit's log uses for a field (`dev-ui 지시사항 변경`).
fn field_label(field: Field) -> Option<&'static str> {
    match field {
        Field::Name => Some("이름"),
        Field::Description => Some("역할"),
        Field::System => Some("지시사항"),
        _ => None,
    }
}

/// The fields a changed agent's line holds before and after, in the backend's order
/// (`runtime/graph_edits.rs` `FIELDS`).
const DETAIL_LABELS: [&str; 5] = ["이름", "역할", "지시사항", "모델", "생각 강도"];

/// The value field `label` got, from a changed agent's line's details
/// (`[지시사항 · 전]\n…\n\n[지시사항 · 후]\n…`, one block per field, joined by an empty line).
pub(super) fn ge_details_after<'a>(details: &'a str, label: &str) -> Option<&'a str> {
    let marker = format!("[{label} · 후]\n");
    let start = details.find(&format!("[{label} · 전]\n"))?;
    let start = start + details[start..].find(&marker)? + marker.len();
    let rest = &details[start..];
    let next = DETAIL_LABELS.iter().skip_while(|l| **l != label).skip(1);
    let end = next.filter_map(|l| rest.find(&format!("\n\n[{l} · 전]\n"))).min().unwrap_or(rest.len());
    Some(&rest[..end])
}

/// The agent edit that gave a field the value `now` it has, if it is that edit's: the latest edit
/// that changed it (`item`, as `dev 지시사항 변경`), made after `since` (the revision of the
/// graph the field last took its value from), not undone, and whose value after it (`after`,
/// from the changed agent's line) is `now`. A later change from elsewhere (the user on another
/// screen, an undo) gives another value, or has no line saying so: nobody is named then.
pub(super) fn ge_field_author<'a>(
    edits: &'a [EditView],
    item: &str,
    since: u64,
    now: &str,
    after: impl FnOnce(&EditView) -> Option<String>,
) -> Option<&'a EditView> {
    let edit = edits.iter().rev().find(|e| e.items.iter().any(|i| i == item))?;
    (edit.rev > since && !edit.undone && after(edit).as_deref() == Some(now)).then_some(edit)
}

/// A new value of a field that came while the user typed in it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FieldNotice {
    pub by: Option<String>,
    pub value: String,
    /// The user typed after it came: their text is the field's value now.
    typed: bool,
}

/// What a settings field knows of the graph's value of it (5.4).
#[derive(Clone, Debug, Default)]
pub(super) struct FieldSeen {
    /// `None`: a field this doesn't follow (the limits).
    known: Option<String>,
    /// The revision of the editor's graph `known` was taken from.
    known_rev: u64,
    pub notice: Option<FieldNotice>,
}

impl FieldSeen {
    /// `rev`: the revision of the graph `value` is from.
    pub fn new(value: Option<String>, rev: u64) -> Self {
        Self { known: value, known_rev: rev, notice: None }
    }

    /// The user's own edit went in: `now` is the graph's value after it, at revision `rev`.
    pub fn typed(&mut self, now: Option<String>, rev: u64) {
        if self.known.is_some()
            && let Some(now) = now
        {
            self.known = Some(now);
            self.known_rev = rev;
        }
        if let Some(n) = &mut self.notice {
            n.typed = true;
        }
    }

    /// The graph's value is `now` (at revision `rev`) while the field shows `input`: the text the
    /// field should show instead, if any. `by` names who changed it since the revision the field
    /// knew, asked only for a notice.
    pub fn follow(
        &mut self,
        now: &str,
        rev: u64,
        input: &str,
        focused: bool,
        by: impl FnOnce(u64) -> Option<String>,
    ) -> Option<String> {
        let known = self.known.as_deref()?;
        if known != now {
            let action = ge_field_sync(known, now, input, focused);
            let since = self.known_rev;
            self.known = Some(now.to_string());
            self.known_rev = rev;
            match action {
                FieldSync::Same => None,
                FieldSync::Adopt => {
                    self.notice = None;
                    None
                }
                FieldSync::Replace => {
                    self.notice = None;
                    Some(now.to_string())
                }
                FieldSync::Notice => {
                    self.notice = Some(FieldNotice { by: by(since), value: now.to_string(), typed: false });
                    None
                }
            }
        } else if !focused
            && let Some(notice) = self.notice.take()
            && ge_blur_replaces(notice.typed, input, now)
        {
            Some(now.to_string())
        } else {
            None
        }
    }
}

/// Which backend, graph and connection the list was taken from: a new one is a baseline, whose
/// edits are past and get no toast (first open, reconnect).
type ListKey = (String, String, u64);

/// An undo on its way: the backend and graph of the edit, and its number.
type WaitKey = (String, String, u64);

/// The agents' graph edits as this window knows them.
#[derive(Default)]
pub(super) struct GeState {
    key: Option<ListKey>,
    /// The edits already seen under `key`.
    seen: HashSet<u64>,
    /// The backend's list as last read; `None`: an older backend.
    pub edits: Option<Vec<EditView>>,
    /// Undos on their way. Kept over a reconnect (a new `key`): the call is still out, and the
    /// button stays dimmed until it answers or the list shows the edit undone.
    waiting: HashSet<WaitKey>,
    /// Edits this window undid, until the backend's list says so too.
    pub done: HashSet<u64>,
    /// How many edits each agent's toast counts, while it is up.
    toast_counts: HashMap<u64, usize>,
    /// `보기` on a record line not loaded yet: (agent, edit) while older history is loaded for it.
    pub seek: Option<(u64, u64)>,
}

impl GeState {
    /// Takes in the backend's list; returns the edits that are new since the last look. A new
    /// `key` starts over without any.
    pub fn observe(&mut self, key: ListKey, list: Option<Vec<EditView>>) -> Vec<EditView> {
        let new = if self.key.as_ref() == Some(&key) {
            list.iter().flatten().filter(|e| !self.seen.contains(&e.id)).cloned().collect()
        } else {
            self.key = Some(key.clone());
            self.done.clear();
            self.toast_counts.clear();
            Vec::new()
        };
        let undone = |id: u64| list.iter().flatten().any(|e| e.id == id && e.undone);
        self.waiting.retain(|(b, g, id)| !(*b == key.0 && *g == key.1 && undone(*id)));
        self.seen = list.iter().flatten().map(|e| e.id).collect();
        self.edits = list;
        new
    }

    /// Whether the undo of edit `id` of the graph the list is from is on its way.
    pub fn is_waiting(&self, id: u64) -> bool {
        self.key.as_ref().is_some_and(|(b, g, _)| self.waiting.contains(&(b.clone(), g.clone(), id)))
    }

    /// The undo of edit `id` of graph `graph` on backend `backend` went out.
    pub fn start_waiting(&mut self, backend: String, graph: String, id: u64) {
        self.waiting.insert((backend, graph, id));
    }

    /// Its answer came.
    pub fn stop_waiting(&mut self, backend: String, graph: String, id: u64) {
        self.waiting.remove(&(backend, graph, id));
    }
}

/// How many agents that `after` has and `before` hadn't no agent's graph edit added: those get
/// `에이전트가 새 에이전트를 만들었어요`, the rest their edit's own toast. Counted against the
/// revisions: `before` is the editor's graph at revision `from`, `after` the backend's at `to`,
/// so the edits whose additions it holds are those after `from` up to `to`, whether or not their
/// toast already showed (while a node was dragged, the graph waits; the edits' toasts don't).
/// An edit is matched by the ids it added (the backend may have renamed one on a clash, `qa` →
/// `qa-2`); one from an older backend, which doesn't list them, by the names in its items.
pub(super) fn ge_new_agents_not_edits(before: &Graph, after: &Graph, from: u64, to: u64, edits: &[EditView]) -> usize {
    let held = || edits.iter().filter(|e| e.rev > from && e.rev <= to);
    let ids: HashSet<u64> = held().filter_map(|e| e.added.as_ref()).flatten().copied().collect();
    let names: HashSet<&str> =
        held().filter(|e| e.added.is_none()).flat_map(|e| &e.items).filter_map(|i| i.strip_suffix(" 추가")).collect();
    after
        .nodes
        .iter()
        .filter(|n| before.node(n.id).is_none() && !ids.contains(&n.id) && !names.contains(n.name.as_str()))
        .count()
}

impl GraphEditor {
    fn ge_list_key(&self) -> ListKey {
        (self.backend_key(), self.active_graph_id.clone(), self.runtime.snapshot_generation())
    }

    fn ge_read_list(&self) -> Option<Vec<EditView>> {
        let s = self.runtime.lock();
        s.graph_edits().map(|l| {
            l.iter()
                .map(|e| EditView {
                    id: e.id,
                    rev: e.rev,
                    ms: e.ms.max(0) as u64,
                    by: e.by,
                    by_name: e.by_name.clone(),
                    items: e.items.clone(),
                    undone: e.undone,
                    added: e.added.clone(),
                })
                .collect()
        })
    }

    /// How many agents the graph adopted now (`before` at revision `from` before it) has that no
    /// agent's graph edit added (see `pull_runtime_graph`).
    pub(super) fn new_agents_not_edits(&self, before: &Graph, from: u64) -> usize {
        let edits = self.ge_read_list().unwrap_or_default();
        ge_new_agents_not_edits(before, &self.graph, from, self.graph_rev, &edits)
    }

    /// After the runtime changed: a toast for each agent that changed the open graph (6.3). The
    /// same agent again while its toast is up replaces it with how many times.
    pub(super) fn watch_graph_edits(&mut self) {
        if self.active_graph_id.is_empty() {
            return;
        }
        let key = self.ge_list_key();
        let list = self.ge_read_list();
        let new = self.ge.observe(key, list);
        let mut by_agent: Vec<(u64, Vec<EditView>)> = Vec::new();
        for e in new.into_iter().filter(|e| !e.undone) {
            match by_agent.iter_mut().find(|(by, _)| *by == e.by) {
                Some((_, edits)) => edits.push(e),
                None => by_agent.push((e.by, vec![e])),
            }
        }
        let backend_key = self.backend_key();
        for (by, edits) in by_agent {
            let toast_key = format!("graph-edit:{backend_key}:{}:{by}", self.active_graph_id);
            let up = self.toasts.items.iter().any(|t| t.key.as_deref() == Some(toast_key.as_str()));
            let count = ge_toast_count(up.then(|| self.ge.toast_counts.get(&by).copied()).flatten(), edits.len());
            self.ge.toast_counts.insert(by, count);
            let newest = edits.last().expect("one edit at least");
            let name = self.graph.node(by).map_or_else(|| newest.by_name.clone(), |n| n.name.clone());
            let (message, undo) = ge_toast_text(&name, &newest.items, count);
            let graph = GraphRef { backend_key: backend_key.clone(), graph_id: self.active_graph_id.clone() };
            let node =
                NodeRef { backend_key: backend_key.clone(), graph_id: self.active_graph_id.clone(), node_id: by };
            let mut spec = ToastSpec::new(Severity::Info, message).with_key(toast_key);
            if undo {
                spec = spec.with_action("되돌리기", ToastAction::UndoGraphEdit(graph, newest.id));
            }
            self.notice_spec(spec.with_action("보기", ToastAction::ShowGraphEdit(node, newest.id)));
        }
    }

    fn ge_is_shown(&self, backend_key: &str, graph_id: &str) -> bool {
        backend_key == self.backend_key() && graph_id == self.active_graph_id
    }

    /// The state of edit `id`'s `되돌리기`.
    pub(super) fn ge_undo_state(&self, id: u64) -> UndoState {
        ge_undo_state(self.ge.edits.as_deref(), id, self.ge.is_waiting(id), &self.ge.done, self.can_edit())
    }

    /// What a card's look depends on beyond its lines: the undo state of a caller's record line.
    pub(super) fn graph_edit_sig(&self, item: &ActivityItem) -> u8 {
        match item {
            ActivityItem::Message(e) if ge_line(e) == Some(GeLine::Caller) => {
                e.graph_edit.map_or(0, |id| self.ge_undo_state(id).code())
            }
            _ => 0,
        }
    }

    /// `되돌리기` from the toast: only for the graph on screen.
    pub(super) fn undo_graph_edit_from_toast(&mut self, graph: &GraphRef, id: u64, cx: &mut Context<Self>) {
        if !self.ge_is_shown(&graph.backend_key, &graph.graph_id) {
            self.notice_warn("그 그래프를 연 다음 활동의 기록 줄에서 되돌려 주세요.");
            return;
        }
        self.undo_agent_edit(id, cx);
    }

    /// Undoes an agent's graph edit through the backend and shows what it says.
    pub(super) fn undo_agent_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        if matches!(self.ge_undo_state(id), UndoState::Waiting | UndoState::Undone | UndoState::Gone) {
            return;
        }
        // Disconnected (`Blocked`): blocked as every other edit, in the same words.
        if !self.guard_edit(cx) {
            return;
        }
        let shown = (self.backend_key(), self.active_graph_id.clone());
        self.ge.start_waiting(shown.0.clone(), shown.1.clone(), id);
        let rt = self.runtime.clone();
        let task = cx.background_executor().spawn(async move { rt.undo_graph_edit(id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.ge.stop_waiting(shown.0.clone(), shown.1.clone(), id);
                match result {
                    Ok(message) => {
                        if this.ge_is_shown(&shown.0, &shown.1) {
                            this.ge.done.insert(id);
                        }
                        this.notice_with(Severity::Info, message);
                    }
                    // The backend's own words (`UndoError`), as it said them.
                    Err(e) => this.notice_error(e.message().to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// `보기`: the activity of the agent that made edit `edit`, at its record line.
    pub(super) fn show_graph_edit(&mut self, node: &NodeRef, edit: u64, cx: &mut Context<Self>) {
        if !self.ge_is_shown(&node.backend_key, &node.graph_id) {
            self.notice_warn("그 그래프를 연 다음 에이전트의 활동에서 찾아 주세요.");
            return;
        }
        if self.graph.node(node.node_id).is_none() {
            self.notice_with(Severity::Warn, "해당 노드를 찾을 수 없어요 (삭제되었을 수 있어요).");
            return;
        }
        self.select(Some(node.node_id), cx);
        self.tab = Tab::Activity;
        self.act.focus_req = None;
        self.act.focus_edit = Some((node.node_id, edit));
        self.act.focus_jump = true;
        self.act.kind = KindFilter::Any;
        // Not in the log on screen: older history is loaded until it is (`seek_graph_edit_line`).
        self.ge.seek = Some((node.node_id, edit));
        self.seek_graph_edit_line(true, cx);
        cx.notify();
    }

    /// The `그래프 편집` switch under `에이전트 만들기` (6.1). Mouse only, as every settings switch.
    pub(super) fn edit_graph_switch(&self, node: &AgentNode, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let known = self.runtime.lock().graph_edits().is_some();
        let on = node.allow_edit_graph;
        let look = ge_switch(known, on);
        let line = toggle_line_dimmed("perm-edit-graph", "그래프 편집", SWITCH_EXPLAIN, look.warn, on, look.dimmed);
        if look.dimmed.is_some() {
            return line;
        }
        let id = node.id;
        line.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if let Some(n) = this.graph.node_mut(id) {
                n.allow_edit_graph = !n.allow_edit_graph;
            }
            this.sync();
            cx.notify();
        }))
    }

    /// A graph edit's record line (6.2): the short line, `펼치기` when there is more, and on the
    /// caller's line its `되돌리기`. Wraps in a narrow panel instead of cutting the buttons off.
    pub(super) fn render_graph_edit_line(&self, entry: &LogEntry, cx: &mut Context<Self>) -> AnyElement {
        let Some(line) = ge_line(entry) else { return div().into_any_element() };
        let seq = entry.seq;
        let details = entry.details.as_deref();
        let expandable = ge_expandable(line, details);
        let expanded = expandable && self.expanded_log_items.contains(&seq);
        let head = match (line, details) {
            (GeLine::Caller, Some(d)) if expanded => {
                ge_caller_text(&d.lines().map(str::to_string).collect::<Vec<_>>(), true)
            }
            _ => entry.text.clone(),
        };
        let full = format!("{head} · {}", entry.time);
        let text = self.log_views.plain(&format!("msg-{seq}"), &full, cx);
        let toggle = expandable.then(|| {
            ghost(("ge-open", seq))
                .flex_none()
                .px_1p5()
                .text_size(px(FS_BODY_SM))
                .text_color(rgb(MUTED))
                .child(if expanded { "접기 ▾" } else { "펼치기 ▸" })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !this.expanded_log_items.remove(&seq) {
                        this.expanded_log_items.insert(seq);
                    }
                    cx.notify();
                }))
                .into_any_element()
        });
        let undo = match (line, entry.graph_edit) {
            (GeLine::Caller, Some(id)) => match self.ge_undo_state(id) {
                UndoState::Available | UndoState::Blocked => Some(
                    ghost(("ge-undo", seq))
                        .flex_none()
                        .px_2()
                        .text_size(px(FS_BODY_SM))
                        .text_color(rgb(ACCENT))
                        .child("되돌리기")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.undo_agent_edit(id, cx)))
                        .into_any_element(),
                ),
                UndoState::Waiting => Some(
                    div()
                        .flex_none()
                        .px_2()
                        .opacity(0.45)
                        .text_size(px(FS_BODY_SM))
                        .text_color(rgb(ACCENT))
                        .child("되돌리기")
                        .into_any_element(),
                ),
                UndoState::Undone => Some(
                    div()
                        .flex_none()
                        .px_2()
                        .text_size(px(FS_BODY_SM))
                        .text_color(rgb(FAINT))
                        .child("되돌렸어요")
                        .into_any_element(),
                ),
                UndoState::Gone => None,
            },
            _ => None,
        };
        let body = (expanded && line == GeLine::Changed).then(|| details.unwrap_or_default()).map(|d| {
            let plain = self.log_views.plain(&format!("ge-details-{seq}"), d, cx);
            let boxed = div()
                .w_full()
                .min_w_0()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(rgb(CODE_BG))
                .border_1()
                .border_color(rgb(BORDER))
                .text_size(px(FS_BODY_SM))
                .line_height(relative(1.45))
                .text_color(rgb(MUTED))
                .child(plain)
                .into_any_element();
            self.step_scroll_box(seq, boxed, cx)
        });
        let card = div()
            .max_w_full()
            .min_w_0()
            .when(expanded, |d| d.w_full())
            .px_3()
            .py_1()
            .rounded_lg()
            .bg(alpha(SURFACE, 0xcc))
            .border_1()
            .border_color(alpha(BORDER, 0x88))
            .text_size(px(FS_BODY_SM))
            .line_height(relative(1.45))
            .text_color(rgb(FAINT))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .gap_y_0p5()
                    .child(div().flex_1().min_w(px(140.)).child(text))
                    .children(toggle)
                    .children(undo),
            )
            .children(body);
        div().w_full().min_w_0().py_0p5().flex().justify_center().child(card).into_any_element()
    }

    /// Settings fields an edit from elsewhere changed while they are open (5.4): a field not being
    /// typed in shows the new value; one being typed in keeps its text, with a notice under it.
    /// Focus is known only with the window, so this runs while drawing.
    pub(super) fn sync_edited_fields(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(owner) = self.selected else { return };
        for i in 0..self.fields.len() {
            let (kind, input) = (self.fields[i].kind, self.fields[i].input.clone());
            let Some(now) = field_text(&self.graph, owner, kind) else { continue };
            let seen = &self.fields[i].seen;
            let Some(known) = seen.known.as_deref() else { continue };
            if known == now && seen.notice.is_none() {
                continue;
            }
            let focused = input.read(cx).focus_handle(cx).is_focused(window);
            let text = input.read(cx).text().to_string();
            let mut seen = std::mem::take(&mut self.fields[i].seen);
            let rev = self.graph_rev;
            let shown = seen.follow(&now, rev, &text, focused, |since| self.field_changed_by(owner, kind, since, &now));
            self.fields[i].seen = seen;
            if let Some(shown) = shown {
                self.fields[i].error = None;
                input.update(cx, |t, cx| t.set_text(shown, cx));
            }
        }
    }

    /// The agent whose edit gave `field` of `owner` its value `now`, changed since revision
    /// `since` (`ge_field_author`): the value after it is read from the line it left on `owner`.
    fn field_changed_by(&self, owner: u64, field: Field, since: u64, now: &str) -> Option<String> {
        let label = field_label(field)?;
        let name = self.graph.node(owner)?.name.clone();
        let item = format!("{name} {label} 변경");
        let edits = self.ge_read_list()?;
        let after = |e: &EditView| {
            let s = self.runtime.lock();
            let line = s
                .nodes
                .get(&owner)?
                .log
                .iter()
                .rev()
                .find(|l| l.graph_edit == Some(e.id) && ge_line(l) == Some(GeLine::Changed))?;
            ge_details_after(line.details.as_deref()?, label).map(str::to_string)
        };
        let edit = ge_field_author(&edits, &item, since, now, after)?;
        Some(self.graph.node(edit.by).map_or_else(|| edit.by_name.clone(), |n| n.name.clone()))
    }

    /// `head가 이 칸을 바꿨어요 [새 내용 보기]` under field `fi`, while it has one.
    pub(super) fn field_notice(&self, fi: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.fields.get(fi)?.seen.notice.as_ref()?;
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .text_xs()
                .line_height(relative(1.4))
                .text_color(rgb(AMBER))
                .child(ge_field_notice_text(notice.by.as_deref()))
                .child(
                    chip(("field-new-value", fi), "새 내용 보기", false)
                        .flex_none()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.take_field_notice(fi, cx))),
                )
                .into_any_element(),
        )
    }

    /// `새 내용 보기`: the field gets the value that came, and the graph has it.
    fn take_field_notice(&mut self, fi: usize, cx: &mut Context<Self>) {
        let Some(owner) = self.selected else { return };
        let Some(f) = self.fields.get_mut(fi) else { return };
        let Some(notice) = f.seen.notice.take() else { return };
        let (kind, input) = (f.kind, f.input.clone());
        f.error = None;
        input.update(cx, |t, cx| t.set_text(notice.value.clone(), cx));
        // Typed over since: the user's text went into the graph, so the value goes back in.
        if field_text(&self.graph, owner, kind).as_deref() != Some(notice.value.as_str()) {
            self.apply_field(owner, kind, fi, notice.value);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn edit(id: u64, by: u64, undone: bool) -> EditView {
        EditView {
            id,
            rev: id,
            ms: 0,
            by,
            by_name: "head".into(),
            items: items(&["qa-docs 추가"]),
            undone,
            added: None,
        }
    }

    fn line(text: &str, graph_edit: Option<u64>, details: Option<&str>) -> LogEntry {
        LogEntry {
            kind: LogKind::System,
            text: text.into(),
            graph_edit,
            details: details.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn ge_the_callers_line_names_four_changes_and_opens_to_all() {
        let four = items(&["qa-docs 추가", "head → qa-docs 연결", "dev-ui 지시사항 변경", "qa 보관"]);
        assert_eq!(
            ge_caller_text(&four[..3], false),
            "그래프 편집 · qa-docs 추가 · head → qa-docs 연결 · dev-ui 지시사항 변경"
        );
        assert_eq!(ge_caller_text(&four, false), ge_caller_text(&four, true), "four fit");
        let seven = [four.clone(), items(&["a 추가", "b 추가", "c 추가"])].concat();
        assert_eq!(
            ge_caller_text(&seven, false),
            "그래프 편집 · qa-docs 추가 · head → qa-docs 연결 · dev-ui 지시사항 변경 · qa 보관 외 3개"
        );
        assert!(ge_caller_text(&seven, true).ends_with("qa 보관 · a 추가 · b 추가 · c 추가"));
        // Only a line with more than it shows opens; a changed agent's opens to before and after.
        assert!(!ge_expandable(GeLine::Caller, Some(&four.join("\n"))));
        assert!(ge_expandable(GeLine::Caller, Some(&seven.join("\n"))));
        assert!(ge_expandable(GeLine::Changed, Some("[지시사항 · 전]\na\n\n[지시사항 · 후]\nb")));
        assert!(!ge_expandable(GeLine::Changed, None), "a line from an older backend");
        assert!(!ge_expandable(GeLine::Undo, Some("x")));
    }

    #[test]
    fn ge_record_lines_are_told_apart_by_the_backends_words() {
        let caller = line("그래프 편집 · qa-docs 추가", Some(9), Some("qa-docs 추가"));
        assert_eq!(ge_line(&caller), Some(GeLine::Caller));
        assert_eq!(ge_line(&line("head가 지시사항을 바꿨어요", Some(9), Some("…"))), Some(GeLine::Changed));
        assert_eq!(ge_line(&line("그래프 편집을 되돌렸어요 (rev 9) · …", Some(9), None)), Some(GeLine::Undo));
        assert_eq!(ge_line(&line("턴 종료 · 3s", None, None)), None, "other system lines stay as they are");
        let tool_error = LogEntry { kind: LogKind::ToolResult, ..line("edit_graph failed", Some(9), None) };
        assert_eq!(ge_line(&tool_error), None, "a failed call stays a tool error");
        // `보기` goes to the caller's line of that edit, not to the undo line or another edit.
        assert!(records_edit(&ActivityItem::Message(caller.clone()), 9));
        assert!(!records_edit(&ActivityItem::Message(caller), 8));
        assert!(!records_edit(&ActivityItem::Message(line("그래프 편집을 되돌렸어요", Some(9), None)), 9));
    }

    #[test]
    fn ge_the_toast_counts_by_kind_and_a_second_edit_replaces_it_with_how_many() {
        let made = items(&["qa-docs 추가", "head → qa-docs 연결", "dev-ui 지시사항 변경"]);
        assert_eq!(
            ge_toast_text("head", &made, 1),
            ("head가 그래프를 바꿨어요 · 추가 1 · 연결 1 · 변경 1".to_string(), true)
        );
        let other = items(&["a → b 연결 끊음", "c 복원", "d 이름 변경", "d 역할 변경"]);
        assert_eq!(ge_counts(&other), " · 변경 2 · 연결 끊음 1 · 복원 1");
        assert_eq!(ge_toast_text("head", &[], 1).0, "head가 그래프를 바꿨어요");
        // While the toast is up the same agent's next edits add up; without `되돌리기`.
        assert_eq!(ge_toast_count(None, 1), 1);
        assert_eq!(ge_toast_count(Some(1), 1), 2);
        assert_eq!(ge_toast_count(Some(2), 1), 3);
        assert_eq!(ge_toast_count(None, 2), 2, "two in one look count as two");
        assert_eq!(ge_toast_text("head", &made, 3), ("head가 그래프를 3번 바꿨어요".to_string(), false));
    }

    #[test]
    fn ge_past_edits_get_no_toast_on_first_open_or_reconnect() {
        let mut s = GeState::default();
        let key = |generation| ("b".to_string(), "g".to_string(), generation);
        assert!(s.observe(key(1), Some(vec![edit(5, 1, false)])).is_empty(), "first open");
        let new = s.observe(key(1), Some(vec![edit(5, 1, false), edit(6, 1, false)]));
        assert_eq!(new.iter().map(|e| e.id).collect::<Vec<_>>(), vec![6]);
        assert!(s.observe(key(1), Some(vec![edit(5, 1, false), edit(6, 1, false)])).is_empty(), "once");
        assert!(s.observe(key(2), Some(vec![edit(6, 1, false), edit(7, 1, false)])).is_empty(), "reconnect");
        assert!(s.observe(key(2), None).is_empty(), "an older backend");
        assert_eq!(s.edits, None);
    }

    #[test]
    fn ge_the_undo_button_follows_the_table() {
        let list = vec![edit(5, 1, false), edit(6, 1, true)];
        let (none, mut done) = (HashSet::new(), HashSet::new());
        let state = |w: bool, d: &HashSet<u64>, id, can_edit| ge_undo_state(Some(&list), id, w, d, can_edit);
        assert_eq!(state(false, &none, 5, true), UndoState::Available);
        assert_eq!(state(false, &none, 6, true), UndoState::Undone, "undone, here or on another screen");
        assert_eq!(state(false, &none, 4, true), UndoState::Gone, "older than the last 20, or a restart");
        assert_eq!(ge_undo_state(None, 5, false, &none, true), UndoState::Gone, "an older backend");
        assert_eq!(state(false, &none, 5, false), UndoState::Blocked, "disconnected");
        assert_eq!(state(true, &none, 5, true), UndoState::Waiting, "pressed: not again");
        assert_eq!(state(true, &none, 5, false), UndoState::Waiting, "pressed, then disconnected");
        done.insert(5);
        assert_eq!(state(false, &done, 5, true), UndoState::Undone, "before the list says so");
    }

    /// An undo on its way when the connection comes back (a new list key): the button stays
    /// dimmed until the call answers or the list shows the edit undone, and only for its graph.
    #[test]
    fn ge_an_undo_on_its_way_stays_waiting_over_a_reconnect() {
        let mut s = GeState::default();
        let key = |graph: &str, generation| ("b".to_string(), graph.to_string(), generation);
        s.observe(key("g", 1), Some(vec![edit(5, 1, false), edit(6, 1, false)]));
        s.start_waiting("b".into(), "g".into(), 6);
        assert!(s.is_waiting(6) && !s.is_waiting(5));
        s.observe(key("g", 2), Some(vec![edit(5, 1, false), edit(6, 1, false)]));
        assert!(s.is_waiting(6), "a reconnect keeps it");
        let list = s.edits.clone();
        let pressed = ge_undo_state(list.as_deref(), 6, s.is_waiting(6), &s.done, true);
        assert_eq!(pressed, UndoState::Waiting, "not clickable again");
        s.observe(key("other", 2), Some(vec![edit(6, 1, false)]));
        assert!(!s.is_waiting(6), "edit 6 of another graph is another edit");
        s.observe(key("g", 3), Some(vec![edit(5, 1, false), edit(6, 1, false)]));
        assert!(s.is_waiting(6), "back on its graph: still on its way");
        s.stop_waiting("b".into(), "g".into(), 6);
        assert!(!s.is_waiting(6), "the call answered");
        // Or the list says it was undone first (the answer lost with the old connection).
        s.start_waiting("b".into(), "g".into(), 5);
        s.observe(key("g", 4), Some(vec![edit(5, 1, true), edit(6, 1, false)]));
        assert!(!s.is_waiting(5));
        assert_eq!(ge_undo_state(s.edits.as_deref(), 5, false, &s.done, true), UndoState::Undone);
    }

    /// While a node is dragged the graph waits, but the edit's toast doesn't: when the graph is
    /// then taken in, the agent that edit added is not also `에이전트가 새 에이전트를 만들었어요`.
    #[test]
    fn ge_an_agent_an_edit_added_while_dragging_gets_only_the_edits_toast() {
        let mut before = Graph::default();
        let head = before.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        before.node_mut(head).unwrap().name = "head".into();
        let with = |names: &[&str]| {
            let mut g = before.clone();
            for name in names {
                let id = g.add_agent(crate::model::Runtime::ClaudeCli, 0., 100.);
                g.node_mut(id).unwrap().name = name.to_string();
            }
            g
        };
        // The editor's graph is at rev 6; edit 7 adds qa-docs and is toasted (seen) mid-drag.
        let mut s = GeState::default();
        let key = ("b".to_string(), "g".to_string(), 1);
        s.observe(key.clone(), Some(vec![]));
        let made = EditView { rev: 7, ..edit(7, head, false) };
        assert_eq!(s.observe(key.clone(), Some(vec![made.clone()])).len(), 1, "the edit's toast");
        // The drag ends: the graph at rev 7 comes in, with qa-docs.
        let after = with(&["qa-docs"]);
        let list = s.edits.clone().unwrap();
        assert_eq!(ge_new_agents_not_edits(&before, &after, 6, 7, &list), 0, "no second toast");
        // An agent spawned meanwhile still says so.
        let after = with(&["qa-docs", "helper"]);
        assert_eq!(ge_new_agents_not_edits(&before, &after, 6, 8, &list), 1);
        // An edit the graph taken in doesn't hold yet (it landed after the graph was read)
        // explains nothing; one already in the graph before is not new.
        let later = EditView { rev: 9, ..edit(9, head, false) };
        assert_eq!(ge_new_agents_not_edits(&before, &with(&["qa-docs"]), 6, 8, &[later]), 1);
        assert_eq!(ge_new_agents_not_edits(&with(&["qa-docs"]), &with(&["qa-docs"]), 7, 9, &list), 0);
    }

    /// The backend renamed the agent an edit added (`qa` was taken: `qa-2`): matched by the id
    /// the edit lists, not by the name in its items, so there is no second toast. An older
    /// backend's list has no ids: the names, as before.
    #[test]
    fn ge_an_agent_renamed_on_a_clash_is_still_the_edits() {
        let mut before = Graph::default();
        let head = before.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        before.node_mut(head).unwrap().name = "head".into();
        let mut after = before.clone();
        let qa = after.add_agent(crate::model::Runtime::ClaudeCli, 0., 100.);
        after.node_mut(qa).unwrap().name = "qa-2".into();
        let made = EditView { rev: 7, items: items(&["qa 추가"]), added: Some(vec![qa]), ..edit(7, head, false) };
        assert_eq!(ge_new_agents_not_edits(&before, &after, 6, 7, std::slice::from_ref(&made)), 0, "by id");
        // Without the ids the name doesn't match: the old rule counts it.
        let old_backend = EditView { added: None, ..made.clone() };
        assert_eq!(ge_new_agents_not_edits(&before, &after, 6, 7, &[old_backend]), 1);
        // The old rule still works when the name is the item's.
        let named = EditView { added: None, items: items(&["qa-2 추가"]), ..made.clone() };
        assert_eq!(ge_new_agents_not_edits(&before, &after, 6, 7, &[named]), 0, "by name");
        // An edit with ids explains only those: another new agent named like its item still counts.
        let mut more = after.clone();
        let other = more.add_agent(crate::model::Runtime::ClaudeCli, 0., 200.);
        more.node_mut(other).unwrap().name = "qa".into();
        assert_eq!(ge_new_agents_not_edits(&before, &more, 6, 7, std::slice::from_ref(&made)), 1);
        // An edit outside the revisions taken in explains nothing.
        assert_eq!(ge_new_agents_not_edits(&before, &after, 7, 8, &[made]), 1);
    }

    /// `이` after a final consonant, `가` otherwise, in every sentence naming who changed it.
    #[test]
    fn ge_the_subject_particle_follows_the_name() {
        assert_eq!(ge_field_notice_text(Some("리뷰어팀")), "리뷰어팀이 이 칸을 바꿨어요");
        assert_eq!(ge_field_notice_text(Some("검토자")), "검토자가 이 칸을 바꿨어요");
        assert_eq!(ge_toast_text("리뷰어팀", &[], 1).0, "리뷰어팀이 그래프를 바꿨어요");
        assert_eq!(ge_toast_text("리뷰어팀", &[], 2).0, "리뷰어팀이 그래프를 2번 바꿨어요");
        assert_eq!(ge_toast_text("head", &[], 2).0, "head가 그래프를 2번 바꿨어요");
        // A line of either particle, without the backend's kind, is still a changed agent's.
        for text in ["리뷰어팀이 지시사항을 바꿨어요", "검토자가 보관했어요", "qa-lead가 이름·역할을 바꿨어요"]
        {
            assert_eq!(ge_line(&line(text, Some(9), Some("…"))), Some(GeLine::Changed), "{text}");
        }
    }

    /// A field changed on another screen after an agent's edit is not that agent's: the agent is
    /// named only when the field's value now is the one its edit, made after the field last took a
    /// value, left on the agent's line.
    #[test]
    fn ge_a_field_names_the_agent_only_for_the_value_its_edit_gave() {
        let details =
            "[역할 · 전]\nold role\n\n[역할 · 후]\nnew role\n\n[지시사항 · 전]\nold\n\n[지시사항 · 후]\nnew\nprompt";
        assert_eq!(ge_details_after(details, "역할"), Some("new role"));
        assert_eq!(ge_details_after(details, "지시사항"), Some("new\nprompt"));
        assert_eq!(ge_details_after(details, "이름"), None);
        let made = EditView { rev: 7, items: items(&["dev 지시사항 변경"]), ..edit(7, 1, false) };
        let list = vec![made.clone()];
        let after = |e: &EditView| (e.rev == 7).then(|| "new\nprompt".to_string());
        let item = "dev 지시사항 변경";
        assert_eq!(ge_field_author(&list, item, 6, "new\nprompt", after).map(|e| e.id), Some(7), "the agent's value");
        assert_eq!(ge_field_author(&list, item, 6, "the user's", after), None, "changed again elsewhere");
        assert_eq!(ge_field_author(&list, item, 7, "new\nprompt", after), None, "known since: not this change");
        assert_eq!(ge_field_author(&list, "dev 역할 변경", 6, "new\nprompt", after), None, "another field");
        assert_eq!(ge_field_author(&list, item, 6, "new\nprompt", |_| None), None, "no line to say so");
        let undone = vec![EditView { undone: true, ..made }];
        assert_eq!(ge_field_author(&undone, item, 6, "new\nprompt", after), None, "the user undid it");
        // Through `follow`: the revision the field knew is what `by` is asked about.
        let mut seen = FieldSeen::new(Some("old".into()), 6);
        let mut asked = None;
        seen.follow("new", 8, "typing", true, |since| {
            asked = Some(since);
            None
        });
        assert_eq!(asked, Some(6));
        assert_eq!(ge_field_notice_text(seen.notice.as_ref().unwrap().by.as_deref()), "다른 곳에서 이 칸을 바꿨어요");
        seen.typed(Some("mine".into()), 9);
        assert_eq!(seen.known_rev, 9);
    }

    /// The backend's kind tells the record lines apart before their words do.
    #[test]
    fn ge_the_backends_kind_wins_over_the_words() {
        let kind = |text: &str, kind| LogEntry { graph_edit_kind: Some(kind), ..line(text, Some(9), Some("x")) };
        // Words that would read as another line: the kind decides.
        assert_eq!(ge_line(&kind("그래프 편집 · head가 바꿨어요", GraphEditLine::Changed)), Some(GeLine::Changed));
        assert_eq!(ge_line(&kind("qa-docs 추가", GraphEditLine::Caller)), Some(GeLine::Caller));
        assert_eq!(ge_line(&kind("되돌림", GraphEditLine::Undone)), Some(GeLine::Undo));
        assert!(records_edit_line(&kind("qa-docs 추가", GraphEditLine::Caller), 9));
        // A kind this editor doesn't know, or none (an older backend): the words.
        assert_eq!(ge_line(&kind("그래프 편집 · qa 추가", GraphEditLine::Other)), Some(GeLine::Caller));
        assert_eq!(ge_line(&line("그래프 편집 · qa 추가", Some(9), None)), Some(GeLine::Caller));
        // Still only on system lines.
        let tool = LogEntry { kind: LogKind::ToolResult, ..kind("x", GraphEditLine::Caller) };
        assert_eq!(ge_line(&tool), None);
    }

    #[test]
    fn ge_the_switch_is_dimmed_on_an_older_backend_and_warns_when_on() {
        assert_eq!(ge_switch(true, false), SwitchLook { dimmed: None, warn: None });
        assert_eq!(ge_switch(true, true), SwitchLook { dimmed: None, warn: Some(SWITCH_WARN) });
        assert_eq!(ge_switch(false, false).dimmed, Some("백엔드를 업데이트하면 쓸 수 있어요"));
        assert_eq!(ge_switch(false, true).warn, None);
        assert_eq!(SWITCH_WARN, "다른 에이전트의 지시사항도 바꿀 수 있어요");
    }

    #[test]
    fn ge_a_field_being_typed_in_keeps_its_text_and_says_who_changed_it() {
        assert_eq!(ge_field_sync("old", "old", "typing", true), FieldSync::Same);
        assert_eq!(ge_field_sync("old", "new", "old", false), FieldSync::Replace, "not focused");
        assert_eq!(ge_field_sync("old", "new", "my text", true), FieldSync::Notice, "focused");
        assert_eq!(ge_field_sync("old", "new", "new", true), FieldSync::Adopt, "already shows it");
        assert_eq!(ge_field_notice_text(Some("head")), "head가 이 칸을 바꿨어요");
        // Left without pressing `새 내용 보기`: the new value, unless the user typed since.
        assert!(ge_blur_replaces(false, "my text", "new"));
        assert!(!ge_blur_replaces(true, "my text v2", "my text v2"));
        let mut seen = FieldSeen::new(Some("old".into()), 1);
        seen.notice = Some(FieldNotice { by: Some("head".into()), value: "new".into(), typed: false });
        seen.typed(Some("my text".into()), 2);
        assert_eq!(seen.known.as_deref(), Some("my text"), "the user's text is what the field knows");
        assert!(seen.notice.as_ref().is_some_and(|n| n.typed && n.value == "new"));
        let mut limit = FieldSeen::new(None, 1);
        limit.typed(Some("30".into()), 2);
        assert_eq!(limit.known, None, "limits are not followed");
        // The same steps through `follow`, as drawing runs them.
        let mut seen = FieldSeen::new(Some("old".into()), 1);
        let by = |_| Some("head".to_string());
        assert_eq!(seen.follow("new", 2, "my text", true, by), None, "typing: the text stays");
        assert!(seen.notice.as_ref().is_some_and(|n| n.by.as_deref() == Some("head") && !n.typed));
        assert_eq!(seen.follow("new", 2, "my text", false, by), Some("new".into()), "left untouched: the new value");
        assert!(seen.notice.is_none());
        assert_eq!(seen.follow("newer", 3, "new", false, by), Some("newer".into()), "not typed in: replaced");
    }

    #[test]
    fn ge_typing_while_disconnected_keeps_the_text() {
        // `sync` put the old graph back (nothing can be edited): the user's "abc" is not in it,
        // and `apply_field` records the graph's value after that.
        let mut seen = FieldSeen::new(Some("old".into()), 1);
        let by = |_| panic!("no notice: nobody changed the field");
        for typed in ["a", "ab", "abc"] {
            seen.typed(Some("old".into()), 1);
            assert_eq!(ge_field_sync(seen.known.as_deref().unwrap(), "old", typed, true), FieldSync::Same);
            assert_eq!(seen.follow("old", 1, typed, true, by), None, "each keystroke");
            assert!(seen.notice.is_none(), "no `다른 곳에서 이 칸을 바꿨어요`");
        }
        assert_eq!(seen.follow("old", 1, "abc", false, by), None, "blur keeps the text");
        // Back online, the graph unchanged: the text stays, and the next input saves it.
        assert_eq!(seen.follow("old", 1, "abc", false, by), None);
        seen.typed(Some("abcd".into()), 2);
        assert_eq!(seen.follow("abcd", 2, "abcd", false, by), None);
        assert_eq!(seen.known.as_deref(), Some("abcd"));
    }
}
