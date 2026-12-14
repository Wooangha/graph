//! Things that happened out of sight and want the user: an agent that stopped with an error, or
//! an answer to the user's own request. Found by comparing each backend's `/api/graphs` polls;
//! shown as one toast per graph, as a list in the navigator, and (opt-in) as an OS notification
//! while the window is in the background.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{AnyElement, ClickEvent, Context, FontWeight, SharedString, div, prelude::*, px, rgb};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::machines::MachineId;
use crate::runtime::health::FailureKind;

use super::GraphEditor;
use super::components::{card, dot, row_actions, section_label, tip, toggle_row};
use super::theme::{ACCENT, AMBER, FAINT, FS_BODY_SM, FS_META, MUTED, RAISED, RED, TEXT, alpha};
use super::toast::{NodeRef, Severity, ToastAction, ToastSpec};

/// Rows in the navigator's list; the rest is counted.
const MAX_ROWS: usize = 5;

/// What to announce, `<store root>/notify.json` on this PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct NotifySettings {
    pub error: bool,
    pub answer: bool,
    /// Also through the OS while the window is in the background.
    pub os: bool,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self { error: true, answer: false, os: false }
    }
}

impl NotifySettings {
    fn path(root: &Path) -> PathBuf {
        root.join("notify.json")
    }

    pub fn load(root: &Path) -> Self {
        std::fs::read(Self::path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(self, root: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(root)?;
        Ok(std::fs::write(Self::path(root), serde_json::to_vec_pretty(&self)?)?)
    }

    fn wants(self, kind: Kind) -> bool {
        match kind {
            Kind::Error => self.error,
            Kind::Answer => self.answer,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Error,
    Answer,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Error => "오류",
            Self::Answer => "답장",
        }
    }

    fn color(self) -> u32 {
        match self {
            Self::Error => RED,
            Self::Answer => ACCENT,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Entry {
    machine: MachineId,
    graph: String,
    node: u64,
    name: String,
    kind: Kind,
    failure: Option<FailureKind>,
    /// The raw error.
    details: String,
}

/// An agent that is stopped with an error now, from `/api/graphs`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct ErrorNode {
    id: u64,
    name: String,
    /// Tells one failure of a node from the next.
    seq: u64,
    kind: Option<FailureKind>,
    text: String,
}

/// The newest answer to a request of the user.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Answered {
    node: u64,
    name: String,
    ms: i64,
}

struct Seen {
    errors: HashMap<u64, u64>,
    answered_ms: i64,
}

struct MachineSeen {
    /// The connection these were seen on: a new one starts from a new baseline.
    epoch: u64,
    graphs: HashMap<String, Seen>,
}

#[derive(Default)]
pub(super) struct Attention {
    seen: HashMap<MachineId, MachineSeen>,
    /// Not looked at yet, oldest first.
    entries: Vec<Entry>,
}

impl Attention {
    /// Compares one machine's poll with the last one and returns what is new. The first look at a
    /// connection or a graph is only remembered, so connecting announces nothing. Agents that will
    /// retry on their own are not in `error_nodes`, so a retry is never reported as an error.
    fn observe(&mut self, machine: &MachineId, epoch: u64, status: &Map<String, Value>) -> Vec<Entry> {
        let before = self.seen.remove(machine).filter(|m| m.epoch == epoch).map(|m| m.graphs).unwrap_or_default();
        let mut now = MachineSeen { epoch, graphs: HashMap::new() };
        let mut new = Vec::new();
        for (graph, v) in status {
            let errors: Vec<ErrorNode> = serde_json::from_value(v["error_nodes"].clone()).unwrap_or_default();
            let answered: Answered = serde_json::from_value(v["answered"].clone()).unwrap_or_default();
            let entry = |node, name: &str, kind, failure, details: &str| Entry {
                machine: machine.clone(),
                graph: graph.clone(),
                node,
                name: name.to_string(),
                kind,
                failure,
                details: details.to_string(),
            };
            let seen = before.get(graph);
            if let Some(seen) = seen {
                for e in errors.iter().filter(|e| seen.errors.get(&e.id) != Some(&e.seq)) {
                    new.push(entry(e.id, &e.name, Kind::Error, e.kind, &e.text));
                }
                if answered.ms > seen.answered_ms {
                    new.push(entry(answered.node, &answered.name, Kind::Answer, None, ""));
                }
            }
            let answered_ms = seen.map_or(0, |s| s.answered_ms).max(answered.ms);
            let errors = errors.into_iter().map(|e| (e.id, e.seq)).collect();
            now.graphs.insert(graph.clone(), Seen { errors, answered_ms });
        }
        // What was fixed or deleted meanwhile needs no attention any more.
        self.entries.retain(|e| {
            e.machine != *machine
                || now.graphs.get(&e.graph).is_some_and(|g| e.kind != Kind::Error || g.errors.contains_key(&e.node))
        });
        self.seen.insert(machine.clone(), now);
        new
    }

    /// Adds an entry, replacing an older one of the same agent and kind.
    fn add(&mut self, entry: Entry) {
        self.entries.retain(|e| {
            (&e.machine, &e.graph, e.node, e.kind) != (&entry.machine, &entry.graph, entry.node, entry.kind)
        });
        self.entries.push(entry);
    }

    fn of_graph(&self, machine: &MachineId, graph: &str) -> Vec<&Entry> {
        self.entries.iter().filter(|e| e.machine == *machine && e.graph == graph).collect()
    }

    pub fn forget_machine(&mut self, machine: &MachineId) {
        self.seen.remove(machine);
        self.entries.retain(|e| e.machine != *machine);
    }
}

/// One line for everything waiting in a graph: what happened, and for a single failure what to do.
fn headline(graph: &str, entries: &[&Entry]) -> String {
    match entries {
        [e] if e.kind == Kind::Answer => format!("'{graph}' · {}: 답장이 왔어요.", e.name),
        [e] => {
            let hint = e.failure.unwrap_or(FailureKind::Other).hint();
            format!("'{graph}' · {}: 오류로 멈췄어요. {hint}.", e.name)
        }
        _ => {
            let mut what: Vec<String> =
                entries.iter().rev().take(3).map(|e| format!("{} {}", e.name, e.kind.word())).collect();
            if entries.len() > 3 {
                what.push(format!("외 {}건", entries.len() - 3));
            }
            format!("'{graph}'에 확인할 일이 {}건 있어요: {}", entries.len(), what.join(", "))
        }
    }
}

fn toast_key(machine: &MachineId, graph: &str) -> String {
    format!("attention:{machine:?}:{graph}")
}

/// The graph's one toast. `None` without entries.
fn toast_for(graph: &str, backend_key: &str, entries: &[&Entry]) -> Option<ToastSpec> {
    // A failure is the more urgent thing to open.
    let first = entries.iter().rev().find(|e| e.kind == Kind::Error).or(entries.last())?;
    let target = NodeRef { backend_key: backend_key.to_string(), graph_id: first.graph.clone(), node_id: first.node };
    let failed = first.kind == Kind::Error;
    let severity = if failed { Severity::Error } else { Severity::Info };
    let mut spec = ToastSpec::new(severity, headline(graph, entries))
        .with_key(toast_key(&first.machine, &first.graph))
        .with_action("열기", ToastAction::Open(target.clone()));
    if let ([e], true) = (entries, failed) {
        spec = spec.with_action("다시 시도", ToastAction::Retry(target)).with_details(e.details.clone());
    }
    Some(spec)
}

/// Shows an OS notification without holding up the UI. Best effort: the OS may have them off.
fn notify_os(body: String) {
    std::thread::spawn(move || {
        // The sender's name and icon there; the same id as in packaging/macos/Info.plist. Only the first call counts.
        #[cfg(target_os = "macos")]
        notify_rust::set_application("io.github.wooangha.ai-graph").ok();
        notify_rust::Notification::new().appname("AI Graph").summary("AI Graph").body(&body).show().ok();
    });
}

impl GraphEditor {
    /// Takes in one machine's status poll.
    pub(super) fn watch_attention(&mut self, machine: &MachineId, epoch: u64, status: &Map<String, Value>) {
        let active = *machine == self.active_machine;
        let before: HashSet<String> =
            self.attention.entries.iter().filter(|e| e.machine == *machine).map(|e| e.graph.clone()).collect();
        let mut changed: Vec<String> = Vec::new();
        for e in self.attention.observe(machine, epoch, status) {
            if !self.notify_settings.wants(e.kind) || self.is_watching(&e) {
                continue;
            }
            // The graph on screen already says how to log in (see `watch_auth_failures`).
            let said = active && e.graph == self.active_graph_id && e.failure == Some(FailureKind::Auth);
            if !said && !changed.contains(&e.graph) {
                changed.push(e.graph.clone());
            }
            self.attention.add(e);
        }
        for graph in changed {
            let name = self.attention_graph_name(machine, &graph);
            let Some(key) = self.machine(machine).and_then(|m| m.backend.as_ref()).map(super::backend_key_of) else {
                continue;
            };
            let Some(spec) = toast_for(&name, &key, &self.attention.of_graph(machine, &graph)) else { continue };
            if self.notify_settings.os && !self.window_active {
                notify_os(spec.message.clone());
            }
            self.notice_spec(spec);
        }
        self.clear_handled_toasts(machine, before);
    }

    fn attention_graph_name(&self, machine: &MachineId, graph: &str) -> String {
        let index = if *machine == self.active_machine {
            Some(&self.store_index)
        } else {
            self.machine(machine).map(|m| &m.index)
        };
        index.and_then(|i| i.graph(graph)).map_or_else(|| graph.to_string(), |g| g.name.clone())
    }

    /// Whether the user has this agent's chat open in front of them.
    fn is_watching(&self, e: &Entry) -> bool {
        let leads = |sel: u64| self.graph.group(sel).and_then(|g| g.leader()) == Some(e.node);
        self.window_active
            && e.machine == self.active_machine
            && e.graph == self.active_graph_id
            && self.selected.is_some_and(|sel| sel == e.node || leads(sel))
    }

    /// Drops the entries of the agent that is open now. Returns whether there were any.
    pub(super) fn clear_watched_attention(&mut self) -> bool {
        let seen: Vec<Entry> = self.attention.entries.iter().filter(|e| self.is_watching(e)).cloned().collect();
        self.drop_entries(&seen);
        !seen.is_empty()
    }

    fn drop_entries(&mut self, gone: &[Entry]) {
        self.attention.entries.retain(|e| !gone.contains(e));
        for e in gone {
            self.clear_handled_toasts(&e.machine, HashSet::from([e.graph.clone()]));
        }
    }

    /// Takes away the toasts of `graphs` that have nothing left to look at.
    fn clear_handled_toasts(&mut self, machine: &MachineId, graphs: HashSet<String>) {
        for graph in graphs {
            if self.attention.of_graph(machine, &graph).is_empty() {
                self.toasts.clear_key(&toast_key(machine, &graph));
            }
        }
    }

    fn set_notify(&mut self, change: impl FnOnce(&mut NotifySettings), cx: &mut Context<Self>) {
        change(&mut self.notify_settings);
        let settings = self.notify_settings;
        let unwanted: Vec<Entry> = self.attention.entries.iter().filter(|e| !settings.wants(e.kind)).cloned().collect();
        self.drop_entries(&unwanted);
        if let Err(e) = settings.save(&self.store_root) {
            self.notice_error(format!("알림 설정을 저장하지 못했어요: {e:#}"));
        }
        cx.notify();
    }

    /// The settings tab's card: which events to announce.
    pub(super) fn render_notify_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let NotifySettings { error, answer, os } = self.notify_settings;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("알림"))
            .child(
                card()
                    .gap_2()
                    .child(
                        toggle_row(
                            "notify-error",
                            "에이전트가 오류로 멈췄을 때",
                            "자동으로 다시 시도하는 중이면 알리지 않아요.".to_string(),
                            error,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.error = !error, cx);
                        })),
                    )
                    .child(
                        toggle_row(
                            "notify-answer",
                            "내 요청에 답장이 왔을 때",
                            "지금 열어 둔 에이전트는 빼고 알려요.".to_string(),
                            answer,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.answer = !answer, cx);
                        })),
                    )
                    .child(
                        toggle_row(
                            "notify-os",
                            "창이 뒤에 있으면 OS 알림도",
                            "위에서 켠 일만, 다른 앱을 쓰고 있을 때 알려요.".to_string(),
                            os,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.os = !os, cx);
                        })),
                    )
                    .child(self.render_update_toggle(cx)),
            )
            .into_any_element()
    }

    /// "주의 필요" at the top of the navigator; nothing at all when there is nothing to look at.
    pub(super) fn render_attention(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let total = self.attention.entries.len();
        if total == 0 {
            return None;
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, e) in self.attention.entries.iter().rev().take(MAX_ROWS).enumerate() {
            rows.push(self.render_attention_row(i, e, cx));
        }
        let header = div()
            .flex()
            .items_center()
            .px_1p5()
            .py_1()
            .child(
                div()
                    .flex_1()
                    .text_size(px(FS_META))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(AMBER))
                    .child(format!("주의 필요 {total}")),
            )
            .child(
                div()
                    .id("nav-attention-clear")
                    .flex_none()
                    .text_size(px(FS_META))
                    .text_color(rgb(FAINT))
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(TEXT)))
                    .child("모두 지우기")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let all = this.attention.entries.clone();
                        this.drop_entries(&all);
                        cx.notify();
                    })),
            );
        let more = (total > MAX_ROWS).then(|| {
            div().pl_2().text_size(px(FS_META)).text_color(rgb(MUTED)).child(format!("외 {}건", total - MAX_ROWS))
        });
        Some(div().flex().flex_col().gap_0p5().child(header).children(rows).children(more).into_any_element())
    }

    fn render_attention_row(&self, i: usize, e: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let group = SharedString::from(format!("nav-attention-{i}"));
        let (open, dismiss) = (e.clone(), e.clone());
        let text = |s: String| div().overflow_hidden().whitespace_nowrap().child(s);
        div()
            .group(group.clone())
            .flex()
            .items_center()
            .gap_1()
            .pl_2()
            .pr_1()
            .py_1()
            .rounded_md()
            .hover(|s| s.bg(alpha(RAISED, 0x80)))
            .child(
                div()
                    .id(("nav-attention-open", i))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .cursor_pointer()
                    .child(dot(e.kind.color(), 6.5))
                    .child(text(e.name.clone()).flex_1().min_w_0().text_size(px(FS_BODY_SM)).text_color(rgb(TEXT)))
                    .child(
                        text(self.attention_graph_name(&e.machine, &e.graph))
                            .flex_none()
                            .max_w(px(90.))
                            .text_size(px(FS_META))
                            .text_color(rgb(FAINT)),
                    )
                    .child(
                        text(e.kind.word().to_string())
                            .flex_none()
                            .text_size(px(FS_META))
                            .text_color(rgb(e.kind.color())),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let backend = this.machine(&open.machine).and_then(|m| m.backend.as_ref());
                        let Some(backend_key) = backend.map(super::backend_key_of) else {
                            this.notice_warn("대상 백엔드가 연결되어 있지 않아요.");
                            cx.notify();
                            return;
                        };
                        let target = NodeRef { backend_key, graph_id: open.graph.clone(), node_id: open.node };
                        this.open_or_retry_node_ref(target, false, cx);
                        cx.notify();
                    })),
            )
            .child(
                row_actions(group, false).child(
                    div()
                        .id(("nav-attention-x", i))
                        .flex_none()
                        .w(px(18.))
                        .text_size(px(FS_META))
                        .text_color(rgb(FAINT))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(TEXT)))
                        .child("×")
                        .tooltip(tip("목록에서 지우기"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.drop_entries(std::slice::from_ref(&dismiss));
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(errors: &[(u64, u64)], answered_ms: i64, retrying: u64) -> Map<String, Value> {
        let errors: Vec<Value> =
            errors.iter().map(|(id, seq)| json!({ "id": id, "name": format!("a{id}"), "seq": seq })).collect();
        let v = json!({ "g": {
            "errors": errors.len(), "retrying": retrying, "error_nodes": errors,
            "answered": { "node": 9, "name": "boss", "ms": answered_ms },
        }});
        v.as_object().unwrap().clone()
    }

    fn kinds(entries: &[Entry]) -> Vec<(u64, Kind)> {
        entries.iter().map(|e| (e.node, e.kind)).collect()
    }

    #[test]
    fn only_what_happens_after_the_first_look_is_news() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        assert!(a.observe(&pc, 1, &status(&[(1, 5)], 100, 0)).is_empty(), "already so when we connected");
        assert!(a.observe(&pc, 1, &status(&[(1, 5)], 100, 0)).is_empty(), "nothing changed");
        assert_eq!(kinds(&a.observe(&pc, 1, &status(&[(1, 5), (2, 3)], 100, 0))), [(2, Kind::Error)]);
        let again = a.observe(&pc, 1, &status(&[(1, 8), (2, 3)], 200, 0));
        assert_eq!(kinds(&again), [(1, Kind::Error), (9, Kind::Answer)], "it failed once more");
        // A new connection (another backend process, a tunnel that came back) starts over.
        assert!(a.observe(&pc, 2, &status(&[(1, 1), (3, 1)], 900, 0)).is_empty());
        // So does a graph that is seen for the first time, and another machine.
        let mut two = status(&[(1, 1), (3, 1)], 900, 0);
        two.insert("g2".into(), status(&[(7, 1)], 900, 0)["g"].clone());
        assert!(a.observe(&pc, 2, &two).is_empty());
        assert!(a.observe(&MachineId::Remote("x".into()), 2, &status(&[(1, 1)], 1, 0)).is_empty());
    }

    #[test]
    fn a_retry_is_not_an_error_but_giving_up_is() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        a.observe(&pc, 1, &status(&[], 0, 0));
        assert!(a.observe(&pc, 1, &status(&[], 0, 1)).is_empty());
        assert_eq!(kinds(&a.observe(&pc, 1, &status(&[(1, 4)], 0, 0))), [(1, Kind::Error)]);
    }

    #[test]
    fn cleared_answers_or_an_older_backend_say_nothing() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        a.observe(&pc, 1, &status(&[], 500, 0));
        assert!(a.observe(&pc, 1, &status(&[], 0, 0)).is_empty(), "finished requests were cleared");
        assert!(a.observe(&pc, 1, &status(&[], 400, 0)).is_empty(), "an older answer surfaced");
        let old = json!({ "g": { "errors": 1 } });
        assert!(a.observe(&pc, 1, old.as_object().unwrap()).is_empty());
    }

    #[test]
    fn entries_go_away_once_the_agent_works_again_or_is_gone() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        a.observe(&pc, 1, &status(&[], 0, 0));
        for e in a.observe(&pc, 1, &status(&[(1, 4)], 50, 0)) {
            a.add(e.clone());
            a.add(e);
        }
        assert_eq!(kinds(&a.entries), [(1, Kind::Error), (9, Kind::Answer)], "one each");
        a.observe(&pc, 1, &status(&[], 50, 0));
        assert_eq!(kinds(&a.entries), [(9, Kind::Answer)]);
        a.observe(&pc, 1, &Map::new());
        assert!(a.entries.is_empty(), "the graph was deleted");
    }

    #[test]
    fn a_graph_gets_one_toast_that_opens_the_failed_agent() {
        let e = |node: u64, kind| Entry {
            machine: MachineId::Local,
            graph: "g".into(),
            node,
            name: format!("a{node}"),
            kind,
            failure: Some(FailureKind::Network),
            details: "raw".into(),
        };
        let (bad, good) = (e(1, Kind::Error), e(2, Kind::Answer));
        let target = NodeRef { backend_key: "local:1".into(), graph_id: "g".into(), node_id: 1 };
        let one = toast_for("팀", "local:1", &[&bad]).unwrap();
        assert_eq!(one.severity, Severity::Error);
        assert!(one.message.contains("'팀' · a1") && one.message.contains("네트워크"));
        assert_eq!(one.details.as_deref(), Some("raw"));
        let actions: Vec<_> = one.actions.iter().map(|(_, a)| a.clone()).collect();
        assert_eq!(actions, [ToastAction::Open(target.clone()), ToastAction::Retry(target.clone())]);
        let both = toast_for("팀", "local:1", &[&bad, &good]).unwrap();
        assert_eq!(both.key, one.key, "it updates the toast that is there");
        assert!(both.message.contains("2건") && both.message.contains("a1 오류"));
        assert_eq!(both.actions, [("열기".to_string(), ToastAction::Open(target))]);
        assert_eq!(toast_for("팀", "local:1", &[&good]).unwrap().severity, Severity::Info);
        assert!(toast_for("팀", "local:1", &[]).is_none());
    }

    #[test]
    fn settings_default_to_errors_only_and_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("aig-notify-{}", std::process::id()));
        let d = NotifySettings::load(&dir);
        assert!(d.wants(Kind::Error) && !d.wants(Kind::Answer) && !d.os);
        let set = NotifySettings { error: false, answer: true, os: true };
        set.save(&dir).unwrap();
        assert_eq!(NotifySettings::load(&dir), set);
        std::fs::remove_dir_all(&dir).ok();
    }
}
