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
use crate::runtime::{LogEntry, LogKind};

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
    pub by: u64,
    pub by_name: String,
    /// What it changed, in the words of the log (`qa-docs 추가`, `head → qa-docs 연결`).
    pub items: Vec<String>,
    pub undone: bool,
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

/// The record line `e` is, if it is one: a system line with an edit number or details.
pub(super) fn ge_line(e: &LogEntry) -> Option<GeLine> {
    if e.kind != LogKind::System || (e.graph_edit.is_none() && e.details.is_none()) {
        return None;
    }
    Some(if e.text.starts_with("그래프 편집을 되돌렸어요") {
        GeLine::Undo
    } else if e.text.starts_with("그래프 편집 · ") {
        GeLine::Caller
    } else {
        GeLine::Changed
    })
}

/// Whether card `item` is the caller's record line of edit `edit` (where `보기` goes).
pub(super) fn records_edit(item: &ActivityItem, edit: u64) -> bool {
    matches!(item, ActivityItem::Message(e) if e.graph_edit == Some(edit) && ge_line(e) == Some(GeLine::Caller))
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
        (format!("{by}가 그래프를 바꿨어요{}", ge_counts(items)), true)
    } else {
        (format!("{by}가 그래프를 {count}번 바꿨어요"), false)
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
/// `waiting` the edits whose undo is on its way, `done` those this window undid.
pub(super) fn ge_undo_state(
    edits: Option<&[EditView]>,
    id: u64,
    waiting: &HashSet<u64>,
    done: &HashSet<u64>,
    can_edit: bool,
) -> UndoState {
    if waiting.contains(&id) {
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
        Some(by) => format!("{by}가 이 칸을 바꿨어요"),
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
    pub notice: Option<FieldNotice>,
}

impl FieldSeen {
    pub fn new(value: Option<String>) -> Self {
        Self { known: value, notice: None }
    }

    /// The user's own edit went in: `now` is the graph's value after it.
    pub fn typed(&mut self, now: Option<String>) {
        if self.known.is_some()
            && let Some(now) = now
        {
            self.known = Some(now);
        }
        if let Some(n) = &mut self.notice {
            n.typed = true;
        }
    }

    /// The graph's value is `now` while the field shows `input`: the text the field should show
    /// instead, if any. `by` names who changed it, asked only for a notice.
    pub fn follow(
        &mut self,
        now: &str,
        input: &str,
        focused: bool,
        by: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let known = self.known.as_deref()?;
        if known != now {
            let action = ge_field_sync(known, now, input, focused);
            self.known = Some(now.to_string());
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
                    self.notice = Some(FieldNotice { by: by(), value: now.to_string(), typed: false });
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

/// The agents' graph edits as this window knows them.
#[derive(Default)]
pub(super) struct GeState {
    key: Option<ListKey>,
    /// The edits already seen under `key`.
    seen: HashSet<u64>,
    /// The backend's list as last read; `None`: an older backend.
    pub edits: Option<Vec<EditView>>,
    /// Edits whose undo is on its way.
    pub waiting: HashSet<u64>,
    /// Edits this window undid, until the backend's list says so too.
    pub done: HashSet<u64>,
    /// How many edits each agent's toast counts, while it is up.
    toast_counts: HashMap<u64, usize>,
}

impl GeState {
    /// Takes in the backend's list; returns the edits that are new since the last look. A new
    /// `key` starts over without any.
    pub fn observe(&mut self, key: ListKey, list: Option<Vec<EditView>>) -> Vec<EditView> {
        let new = if self.key.as_ref() == Some(&key) {
            list.iter().flatten().filter(|e| !self.seen.contains(&e.id)).cloned().collect()
        } else {
            self.key = Some(key);
            self.waiting.clear();
            self.done.clear();
            self.toast_counts.clear();
            Vec::new()
        };
        self.seen = list.iter().flatten().map(|e| e.id).collect();
        self.edits = list;
        new
    }

    /// The `추가` of edits in `list` not seen yet: agents that toast as an edit, not as a spawn.
    pub fn unseen_adds(&self, list: &[EditView]) -> usize {
        list.iter()
            .filter(|e| !self.seen.contains(&e.id))
            .flat_map(|e| &e.items)
            .filter(|i| i.ends_with(" 추가"))
            .count()
    }
}

/// The backend's error without the request and status code around it.
fn undo_error_text(e: &str) -> &str {
    match e.find(": HTTP ") {
        Some(i) => e[i + 7..].split_once(": ").map_or(e, |(_, m)| m),
        None => e,
    }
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
                    by: e.by,
                    by_name: e.by_name.clone(),
                    items: e.items.clone(),
                    undone: e.undone,
                })
                .collect()
        })
    }

    /// Agents that the edits not seen yet added (see `pull_runtime_graph`).
    pub(super) fn unseen_graph_edit_adds(&self) -> usize {
        self.ge_read_list().map_or(0, |l| self.ge.unseen_adds(&l))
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
        ge_undo_state(self.ge.edits.as_deref(), id, &self.ge.waiting, &self.ge.done, self.can_edit())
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
        self.ge.waiting.insert(id);
        let shown = (self.backend_key(), self.active_graph_id.clone());
        let rt = self.runtime.clone();
        let task = cx.background_executor().spawn(async move { rt.undo_graph_edit(id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.ge.waiting.remove(&id);
                match result {
                    Ok(message) => {
                        if this.ge_is_shown(&shown.0, &shown.1) {
                            this.ge.done.insert(id);
                        }
                        this.notice_with(Severity::Info, message);
                    }
                    Err(e) => this.notice_error(undo_error_text(&e).to_string()),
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
            let shown = seen.follow(&now, &text, focused, || self.field_changed_by(owner, kind));
            self.fields[i].seen = seen;
            if let Some(shown) = shown {
                self.fields[i].error = None;
                input.update(cx, |t, cx| t.set_text(shown, cx));
            }
        }
    }

    /// The agent whose edit last changed `field` of `owner`, by the record's words.
    fn field_changed_by(&self, owner: u64, field: Field) -> Option<String> {
        let label = field_label(field)?;
        let name = self.graph.node(owner)?.name.clone();
        let item = format!("{name} {label} 변경");
        let edit = self.ge_read_list()?.into_iter().rev().find(|e| e.items.contains(&item))?;
        Some(self.graph.node(edit.by).map_or(edit.by_name, |n| n.name.clone()))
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
        EditView { id, by, by_name: "head".into(), items: items(&["qa-docs 추가"]), undone }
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
        s.waiting.insert(6);
        assert!(s.observe(key(2), Some(vec![edit(6, 1, false), edit(7, 1, false)])).is_empty(), "reconnect");
        assert!(s.waiting.is_empty(), "a new connection starts over");
        assert_eq!(s.unseen_adds(&[edit(7, 1, false), edit(8, 1, false)]), 1, "8 is not seen: one agent added");
        assert!(s.observe(key(2), None).is_empty(), "an older backend");
        assert_eq!(s.edits, None);
    }

    #[test]
    fn ge_the_undo_button_follows_the_table() {
        let list = vec![edit(5, 1, false), edit(6, 1, true)];
        let (none, mut waiting, mut done) = (HashSet::new(), HashSet::new(), HashSet::new());
        let state = |w: &HashSet<u64>, d: &HashSet<u64>, id, can_edit| ge_undo_state(Some(&list), id, w, d, can_edit);
        assert_eq!(state(&none, &none, 5, true), UndoState::Available);
        assert_eq!(state(&none, &none, 6, true), UndoState::Undone, "undone, here or on another screen");
        assert_eq!(state(&none, &none, 4, true), UndoState::Gone, "older than the last 20, or a restart");
        assert_eq!(ge_undo_state(None, 5, &none, &none, true), UndoState::Gone, "an older backend");
        assert_eq!(state(&none, &none, 5, false), UndoState::Blocked, "disconnected");
        waiting.insert(5);
        assert_eq!(state(&waiting, &none, 5, true), UndoState::Waiting, "pressed: not again");
        done.insert(5);
        assert_eq!(state(&none, &done, 5, true), UndoState::Undone, "before the list says so");
        assert_eq!(undo_error_text("POST /api/g/x/graph_undo: HTTP 409: 이 변경은 오래돼서"), "이 변경은 오래돼서");
        assert_eq!(undo_error_text("이 변경은 오래돼서 되돌릴 수 없어요"), "이 변경은 오래돼서 되돌릴 수 없어요");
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
        let mut seen = FieldSeen::new(Some("old".into()));
        seen.notice = Some(FieldNotice { by: Some("head".into()), value: "new".into(), typed: false });
        seen.typed(Some("my text".into()));
        assert_eq!(seen.known.as_deref(), Some("my text"), "the user's text is what the field knows");
        assert!(seen.notice.as_ref().is_some_and(|n| n.typed && n.value == "new"));
        let mut limit = FieldSeen::new(None);
        limit.typed(Some("30".into()));
        assert_eq!(limit.known, None, "limits are not followed");
        // The same steps through `follow`, as drawing runs them.
        let mut seen = FieldSeen::new(Some("old".into()));
        let by = || Some("head".to_string());
        assert_eq!(seen.follow("new", "my text", true, by), None, "typing: the text stays");
        assert!(seen.notice.as_ref().is_some_and(|n| n.by.as_deref() == Some("head") && !n.typed));
        assert_eq!(seen.follow("new", "my text", false, by), Some("new".into()), "left untouched: the new value");
        assert!(seen.notice.is_none());
        assert_eq!(seen.follow("newer", "new", false, by), Some("newer".into()), "not typed in: replaced");
    }

    #[test]
    fn ge_typing_while_disconnected_keeps_the_text() {
        // `sync` put the old graph back (nothing can be edited): the user's "abc" is not in it,
        // and `apply_field` records the graph's value after that.
        let mut seen = FieldSeen::new(Some("old".into()));
        let by = || panic!("no notice: nobody changed the field");
        for typed in ["a", "ab", "abc"] {
            seen.typed(Some("old".into()));
            assert_eq!(ge_field_sync(seen.known.as_deref().unwrap(), "old", typed, true), FieldSync::Same);
            assert_eq!(seen.follow("old", typed, true, by), None, "each keystroke");
            assert!(seen.notice.is_none(), "no `다른 곳에서 이 칸을 바꿨어요`");
        }
        assert_eq!(seen.follow("old", "abc", false, by), None, "blur keeps the text");
        // Back online, the graph unchanged: the text stays, and the next input saves it.
        assert_eq!(seen.follow("old", "abc", false, by), None);
        seen.typed(Some("abcd".into()));
        assert_eq!(seen.follow("abcd", "abcd", false, by), None);
        assert_eq!(seen.known.as_deref(), Some("abcd"));
    }
}
