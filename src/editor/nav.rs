//! Left navigator: this PC and saved SSH machines, each with its workspaces and graphs.

use std::collections::{HashMap, HashSet};

use gpui::{
    AnyElement, ClickEvent, Context, Corner, FontWeight, MouseButton, MouseDownEvent, SharedString, Window, anchored,
    deferred, div, point, prelude::*, px, relative, rgb,
};

use crate::machines::{ConnState, MachineId};
use crate::model::Graph;
use crate::runtime::{AgentRuntime, LogKind, Party, ReqId, RequestStatus, State as RuntimeState, Status};
use crate::store::{Store, StoreIndex};

use crate::terminal::EXTERNAL_TERMINAL;

use super::canvas::PendingDelete;
use super::components::{dot, row_actions, tip};
use super::machines_ui::{MachineConn, rtt_color, state_badge, state_hint};
use super::sidebar::{menu_item, toolbar_menu_panel};
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, FAINT, FS_BODY_SM, FS_META, MONO, MUTED, NAV_W, PANEL, RAISED, RED,
    TEXT, alpha, folder_name,
};
use super::{CancelRename, GraphEditor, ToolbarMenu};

/// Round trips at or above this are shown on a machine row (below it, the link counts as healthy).
const SLOW_RTT_MS: u32 = 300;

/// The navigator row a right-click menu is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavMenu {
    /// A graph, by machine and graph id.
    Graph(MachineId, String),
    /// A workspace folder, by machine and path (empty for graphs without a folder).
    Folder(MachineId, String),
    Machine(MachineId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavAction {
    Rename,
    Duplicate,
    Delete,
    Terminal,
    NewGraph,
    RemoveFolder,
    AddFolder,
    Reconnect,
    StopConnecting,
    Disconnect,
    MachineSettings,
    RemoveMachine,
}

impl NavAction {
    fn label(self) -> &'static str {
        match self {
            Self::Rename => "이름 바꾸기",
            Self::Duplicate => "복제",
            Self::Delete => "삭제",
            Self::Terminal => "터미널 열기",
            Self::NewGraph => "새 그래프",
            Self::RemoveFolder | Self::RemoveMachine => "목록에서 빼기",
            Self::AddFolder => "폴더 추가",
            Self::Reconnect => "다시 연결",
            Self::StopConnecting => "연결 중지",
            Self::Disconnect => "연결 끊기",
            Self::MachineSettings => "머신 설정",
        }
    }

    fn danger(self) -> bool {
        matches!(self, Self::Delete | Self::RemoveFolder | Self::RemoveMachine)
    }
}

const GRAPH_ACTIONS: [NavAction; 3] = [NavAction::Rename, NavAction::Duplicate, NavAction::Delete];

fn folder_actions(path: &str, empty: bool) -> Vec<NavAction> {
    let mut out = Vec::new();
    if EXTERNAL_TERMINAL && !path.is_empty() {
        out.push(NavAction::Terminal);
    }
    out.push(NavAction::NewGraph);
    if empty {
        out.push(NavAction::RemoveFolder);
    }
    out
}

/// The same actions as the row's hover buttons.
fn machine_actions(state: &ConnState) -> Vec<NavAction> {
    let mut out = match state {
        ConnState::Connecting | ConnState::Installing => vec![NavAction::StopConnecting],
        ConnState::Connected { .. } => vec![NavAction::AddFolder, NavAction::Reconnect, NavAction::Disconnect],
        _ => vec![NavAction::Reconnect],
    };
    out.extend([NavAction::MachineSettings, NavAction::RemoveMachine]);
    out
}

impl GraphEditor {
    /// A right-click handler that opens `menu` at the pointer. The canvas takes the focus so that
    /// Esc closes the menu even when a text field had it.
    fn open_nav_menu(
        menu: NavMenu,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, e: &MouseDownEvent, window, cx| {
            this.toolbar_menu = None;
            this.nav_menu = Some((menu.clone(), e.position));
            window.focus(&this.focus);
            cx.stop_propagation();
            cx.notify();
        })
    }

    /// What the open menu offers now; nothing once its row is gone.
    fn nav_menu_actions(&self, menu: &NavMenu) -> Vec<NavAction> {
        let index = |id: &MachineId| {
            if *id == self.active_machine { Some(&self.store_index) } else { self.machine(id).map(|m| &m.index) }
        };
        match menu {
            NavMenu::Graph(m, id) if index(m).is_some_and(|i| i.graph(id).is_some()) => GRAPH_ACTIONS.to_vec(),
            NavMenu::Graph(..) => Vec::new(),
            NavMenu::Folder(m, path) => index(m)
                .and_then(|i| Store::grouped(i).into_iter().find(|(ws, _)| ws.path == *path))
                .map_or_else(Vec::new, |(_, graphs)| folder_actions(path, graphs.is_empty())),
            NavMenu::Machine(id) => self.machine(id).map_or_else(Vec::new, |m| machine_actions(&m.state)),
        }
    }

    fn render_nav_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (menu, at) = self.nav_menu.clone()?;
        let actions = self.nav_menu_actions(&menu);
        if actions.is_empty() {
            return None;
        }
        let items = actions.into_iter().enumerate().map(|(i, action)| {
            let menu = menu.clone();
            menu_item(("nav-menu-item", i))
                .when(action.danger(), |d| d.text_color(rgb(RED)))
                .child(action.label())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.nav_menu = None;
                    this.run_nav_action(menu.clone(), action, window, cx);
                    cx.notify();
                }))
        });
        let items: Vec<_> = items.collect();
        let panel = toolbar_menu_panel("nav-context-menu", cx)
            .min_w(px(160.))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.nav_menu = None;
                cx.notify();
            }))
            .children(items);
        Some(deferred(anchored().anchor(Corner::TopLeft).position(at).snap_to_window().child(panel)).into_any_element())
    }

    /// Deleting a graph or a machine only opens the row's usual confirmation.
    fn run_nav_action(&mut self, menu: NavMenu, action: NavAction, window: &mut Window, cx: &mut Context<Self>) {
        match (menu, action) {
            (NavMenu::Graph(m, id), NavAction::Rename) => {
                self.pending_delete = None;
                self.start_rename(m, id, window, cx);
            }
            (NavMenu::Graph(m, id), NavAction::Duplicate) => self.duplicate_graph_on(m, id, cx),
            (NavMenu::Graph(m, id), NavAction::Delete) => self.pending_delete = Some(PendingDelete::Graph(m, id)),
            (NavMenu::Folder(m, path), NavAction::Terminal) => self.open_terminal_on(m, path, cx),
            (NavMenu::Folder(m, path), NavAction::NewGraph) => self.create_graph_on(m, path, cx),
            (NavMenu::Folder(m, path), NavAction::RemoveFolder) => self.remove_workspace(m, path, cx),
            (NavMenu::Machine(id), NavAction::AddFolder) => self.add_workspace_folder(id, cx),
            (NavMenu::Machine(id), NavAction::Reconnect) => self.connect_machine(id, cx),
            (NavMenu::Machine(id), NavAction::StopConnecting) => self.stop_connecting(id, cx),
            (NavMenu::Machine(id), NavAction::Disconnect) => self.disconnect_machine(id, cx),
            (NavMenu::Machine(id), NavAction::MachineSettings) => self.open_machine_dialog(Some(id), window, cx),
            (NavMenu::Machine(id), NavAction::RemoveMachine) => self.machine_confirm_delete = Some(id),
            _ => {}
        }
    }

    /// Copies a graph's agents and settings (no sessions or logs) into a new graph and shows it.
    fn duplicate_graph_on(&mut self, machine: MachineId, id: String, cx: &mut Context<Self>) {
        let target = machine.clone();
        self.store_op(
            machine,
            move |s, i| s.duplicate_graph(i, &id),
            move |this, got, cx| match got {
                Ok(meta) => {
                    this.notice(format!("'{}' 그래프를 만들었어요. 세션과 로그는 복사되지 않아요.", meta.name));
                    this.open_graph(target, Some(meta.id), cx);
                }
                Err(e) => this.notice_error(format!("그래프 복제 실패: {e:#}")),
            },
            cx,
        );
    }
}

/// Live execution summary for one graph in the left navigator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GraphStatusSummary {
    pub running: usize,
    pub waiting: usize,
    pub error: usize,
    /// Failed, but trying again on its own: not an error (yet).
    pub retrying: usize,
    /// Waiting for a long usage limit ("오래 막힘"): not counted in `retrying`.
    pub limited: usize,
    pub node_count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BgStatusSnapshot {
    errors: usize,
    open_requests: usize,
}

/// Tracks unread user replies and errors on unselected nodes and background graphs.
#[derive(Default)]
pub(crate) struct UnreadTracker {
    unread_nodes: HashSet<(String, u64)>,
    unread_graphs: HashSet<String>,
    /// Watermarks for the currently active graph so pre-existing items aren't flagged unread.
    seen_graph_id: String,
    seen_user_replies: HashSet<ReqId>,
    seen_error_seq: HashMap<u64, u64>,
    /// Last seen status counts for background graphs from `/api/graphs`.
    bg_snapshots: HashMap<String, BgStatusSnapshot>,
}

impl UnreadTracker {
    pub(crate) fn seed_active(&mut self, graph_id: &str, state: &RuntimeState) {
        let completed = completed_user_requests(state);
        let errors = latest_error_seqs(state);
        self.seed_active_parts(graph_id, completed.into_iter().map(|(rid, _)| rid), errors);
    }

    fn seed_active_parts(
        &mut self,
        graph_id: &str,
        completed_ids: impl IntoIterator<Item = ReqId>,
        error_seqs: impl IntoIterator<Item = (u64, u64)>,
    ) {
        self.seen_graph_id = graph_id.to_string();
        self.seen_user_replies = completed_ids.into_iter().collect();
        self.seen_error_seq = error_seqs.into_iter().collect();
    }

    pub(crate) fn observe_active(
        &mut self,
        graph_id: &str,
        selected: Option<u64>,
        graph: &Graph,
        state: &RuntimeState,
    ) {
        let completed = completed_user_requests(state);
        let errors = latest_error_seqs(state);
        self.observe_active_parts(graph_id, selected, graph, &completed, &errors);
    }

    fn observe_active_parts(
        &mut self,
        graph_id: &str,
        selected: Option<u64>,
        graph: &Graph,
        completed_user_reqs: &[(ReqId, u64)],
        error_seqs: &[(u64, u64)],
    ) {
        if self.seen_graph_id != graph_id {
            self.seed_active_parts(
                graph_id,
                completed_user_reqs.iter().map(|(rid, _)| *rid),
                error_seqs.iter().copied(),
            );
            return;
        }
        let is_open = |node_id: u64| -> bool {
            selected == Some(node_id)
                || selected.and_then(|sel| graph.group(sel)).is_some_and(|g| g.leader() == Some(node_id))
        };
        for &(rid, node_id) in completed_user_reqs {
            if self.seen_user_replies.insert(rid) && !is_open(node_id) {
                self.unread_nodes.insert((graph_id.to_string(), node_id));
            }
        }
        for &(node_id, seq) in error_seqs {
            let prev = self.seen_error_seq.get(&node_id).copied();
            if prev.is_none_or(|p| seq > p) {
                self.seen_error_seq.insert(node_id, seq);
                if !is_open(node_id) {
                    self.unread_nodes.insert((graph_id.to_string(), node_id));
                }
            }
        }
        self.unread_nodes.retain(|(g, nid)| g != graph_id || graph.node(*nid).is_some());
    }

    pub(crate) fn observe_background(&mut self, active_graph_id: &str, statuses: &HashMap<String, serde_json::Value>) {
        for (gid, val) in statuses {
            let cur = BgStatusSnapshot {
                errors: val["errors"].as_u64().unwrap_or(0) as usize,
                open_requests: val["open_requests"].as_u64().unwrap_or(0) as usize,
            };
            let prev = self.bg_snapshots.insert(gid.clone(), cur);
            if gid == active_graph_id {
                continue;
            }
            if let Some(prev) = prev
                && (cur.errors > prev.errors || cur.open_requests < prev.open_requests)
            {
                self.unread_graphs.insert(gid.clone());
            }
        }
    }

    pub(crate) fn clear_opened(&mut self, graph_id: &str, selected_id: u64, graph: &Graph) {
        self.unread_nodes.remove(&(graph_id.to_string(), selected_id));
        if let Some(leader) = graph.group(selected_id).and_then(|g| g.leader()) {
            self.unread_nodes.remove(&(graph_id.to_string(), leader));
        }
    }

    pub(crate) fn on_switch_graph(&mut self, new_active_id: &str, state: &RuntimeState) {
        self.unread_graphs.remove(new_active_id);
        self.seed_active(new_active_id, state);
    }

    pub(crate) fn remove_graph(&mut self, graph_id: &str) {
        self.unread_graphs.remove(graph_id);
        self.bg_snapshots.remove(graph_id);
        self.unread_nodes.retain(|(g, _)| g != graph_id);
    }

    pub(crate) fn is_node_unread(&self, graph_id: &str, node_id: u64) -> bool {
        self.unread_nodes.contains(&(graph_id.to_string(), node_id))
    }

    pub(crate) fn is_graph_unread(&self, active_graph_id: &str, graph_id: &str) -> bool {
        if graph_id == active_graph_id {
            return false;
        }
        self.unread_graphs.contains(graph_id) || self.unread_nodes.iter().any(|(g, _)| g == graph_id)
    }
}

fn completed_user_requests(state: &RuntimeState) -> Vec<(ReqId, u64)> {
    state
        .requests
        .values()
        .filter(|r| {
            r.from == Party::User && !r.open && matches!(r.status, RequestStatus::Answered | RequestStatus::Error)
        })
        .map(|r| (r.id, r.to))
        .collect()
}

fn latest_error_seqs(state: &RuntimeState) -> Vec<(u64, u64)> {
    state
        .nodes
        .iter()
        .filter_map(|(&id, st)| st.log.iter().rev().find(|e| e.kind == LogKind::Error).map(|e| (id, e.seq)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StatusPill {
    label: String,
    color: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GraphBadges {
    dot_color: u32,
    /// Running/waiting/error counts; empty when the graph is idle (idle shows nothing).
    pills: Vec<StatusPill>,
}

fn badges_for(summary: GraphStatusSummary, is_active: bool) -> GraphBadges {
    let dot_color = if summary.running > 0 {
        ACCENT
    } else if summary.waiting > 0 {
        BLUE
    } else if summary.error > 0 {
        RED
    } else if summary.retrying > 0 || summary.limited > 0 {
        AMBER
    } else if is_active {
        MUTED
    } else {
        BORDER_STRONG
    };
    let mut pills = Vec::new();
    if summary.running > 0 {
        pills.push(StatusPill { label: format!("{} 실행", summary.running), color: ACCENT });
    }
    if summary.waiting > 0 {
        pills.push(StatusPill { label: format!("{} 대기", summary.waiting), color: BLUE });
    }
    if summary.retrying > 0 {
        pills.push(StatusPill { label: format!("{} 재시도", summary.retrying), color: AMBER });
    }
    if summary.limited > 0 {
        pills.push(StatusPill { label: format!("{} 한도", summary.limited), color: AMBER });
    }
    if summary.error > 0 {
        pills.push(StatusPill { label: format!("{} 오류", summary.error), color: RED });
    }
    GraphBadges { dot_color, pills }
}

fn summarize_runtime(rt: &AgentRuntime, node_count: usize, now_ms: i64) -> GraphStatusSummary {
    let s = rt.lock();
    let mut running = 0;
    let mut waiting = 0;
    let mut error = 0;
    let mut retrying = 0;
    let mut limited = 0;
    for n in s.nodes.values() {
        match n.status {
            _ if crate::runtime::waits_long(n, now_ms) => limited += 1,
            _ if n.retry.is_some() => retrying += 1,
            Status::Running => running += 1,
            Status::Waiting => waiting += 1,
            Status::Error => error += 1,
            Status::Idle | Status::Archived => {}
        }
    }
    GraphStatusSummary { running, waiting, error, retrying, limited, node_count }
}

/// A background graph's summary from its `/api/graphs` entry.
fn summary_from_status(st: Option<&serde_json::Value>, node_count: usize) -> GraphStatusSummary {
    let n = |k: &str| st.and_then(|v| v[k].as_u64()).unwrap_or(0) as usize;
    // `retrying` counts long limits too; an older backend tells no `limited`.
    let limited = n("limited");
    GraphStatusSummary {
        running: n("running"),
        waiting: n("waiting"),
        error: n("errors"),
        retrying: n("retrying").saturating_sub(limited),
        limited,
        node_count,
    }
}

/// Shortens a workspace path for the muted subtitle under a workspace folder name:
/// replaces the user's home directory with `~` and strips redundant trailing separators.
fn short_path_with_home(path: &str, home: Option<&str>) -> String {
    let p = path.trim();
    if p.is_empty() {
        return String::new();
    }
    if let Some(h) = home.map(str::trim).filter(|h| !h.is_empty()) {
        let h_trimmed = h.trim_end_matches(['/', '\\']);
        let matches = if cfg!(windows) {
            p.len() >= h_trimmed.len()
                && p.is_char_boundary(h_trimmed.len())
                && p[..h_trimmed.len()].eq_ignore_ascii_case(h_trimmed)
        } else {
            p.starts_with(h_trimmed)
        };
        if matches {
            let rest = &p[h_trimmed.len()..];
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('\\') || rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    p.to_string()
}

/// Confirmation text for deleting a graph from the navigator, listing running agents if any.
fn graph_delete_confirm_text(name: &str, running_names: &[String], running_count: usize) -> String {
    if !running_names.is_empty() {
        format!(
            "'{name}' 그래프를 정말 삭제할까요? 실행 중({})인 에이전트가 중지되고 세션·로그가 모두 삭제돼요.",
            running_names.join(", ")
        )
    } else if running_count > 0 {
        format!(
            "'{name}' 그래프를 정말 삭제할까요? 실행 중인 에이전트 {running_count}명이 중지되고 세션·로그가 모두 삭제돼요."
        )
    } else {
        format!("'{name}' 그래프를 정말 삭제할까요? 에이전트·세션·로그가 모두 삭제돼요.")
    }
}

pub(super) fn short_path(path: &str) -> String {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok();
    short_path_with_home(path, home.as_deref())
}

impl GraphEditor {
    /// `path` on `machine` with that machine's home shown as `~` (a remote one's own home, not
    /// this PC's).
    pub(super) fn short_path_on(&self, machine: &crate::machines::MachineId, path: &str) -> String {
        match self.machine(machine).filter(|m| !m.is_local()) {
            Some(m) => {
                let home = m.info.as_ref().map(|i| i.home.as_str()).filter(|h| !h.trim().is_empty());
                short_remote_path(path, home)
            }
            None => short_path(path),
        }
    }
}

/// A remote path with its home as `~`. Remote paths are compared exactly (POSIX is
/// case-sensitive), unlike this PC's Windows paths.
fn short_remote_path(path: &str, home: Option<&str>) -> String {
    let p = path.trim();
    let Some(h) = home.map(|h| h.trim().trim_end_matches(['/', '\\'])).filter(|h| !h.is_empty()) else {
        return p.to_string();
    };
    match p.strip_prefix(h) {
        Some("") => "~".to_string(),
        Some(rest) if rest.starts_with('/') || rest.starts_with('\\') => format!("~{rest}"),
        _ => p.to_string(),
    }
}

impl GraphEditor {
    pub(super) fn graph_live_status(&self, id: &str, fallback_nodes: usize) -> GraphStatusSummary {
        if id == self.active_graph_id {
            summarize_runtime(&self.runtime, self.graph.nodes.len(), chrono::Utc::now().timestamp_millis())
        } else {
            summary_from_status(self.graph_status.get(id), fallback_nodes)
        }
    }

    /// One machine's workspaces and graphs. `active_m`: this is the machine on screen.
    #[allow(clippy::too_many_arguments)]
    fn render_workspaces(
        &self,
        mi: usize,
        machine: &MachineId,
        index: &StoreIndex,
        status: &HashMap<String, serde_json::Value>,
        unread: &UnreadTracker,
        active_m: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let grouped = Store::grouped(index);
        let mut sections: Vec<AnyElement> = Vec::with_capacity(grouped.len());

        for (ws_idx, (ws, graphs)) in grouped.into_iter().enumerate() {
            let ws_path = ws.path.clone();
            let collapsed = ws.collapsed;
            let is_empty_ws = graphs.is_empty();
            let ws_title =
                if ws_path.is_empty() { "워크스페이스 없음".to_string() } else { folder_name(&ws_path) };
            let ws_hint = self.short_path_on(machine, &ws_path);

            let ws_path_toggle = ws_path.clone();
            let ws_path_add = ws_path.clone();
            let ws_path_rm = ws_path.clone();
            let ws_path_term = ws_path.clone();
            let m_toggle = machine.clone();
            let m_add = machine.clone();
            let m_rm = machine.clone();
            let m_term = machine.clone();

            let ws_group = SharedString::from(format!("nav{mi}-ws-row-{ws_idx}"));
            let menu = NavMenu::Folder(machine.clone(), ws_path.clone());
            let header = div()
                .group(ws_group.clone())
                .on_mouse_down(MouseButton::Right, Self::open_nav_menu(menu, cx))
                .flex()
                .items_center()
                .gap_1()
                .px_1p5()
                .py_1()
                .rounded_md()
                .hover(|s| s.bg(alpha(RAISED, 0x80)))
                .child(
                    div()
                        .id(SharedString::from(format!("nav{mi}-ws-hdr-{ws_idx}")))
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .cursor_pointer()
                        // The full path is in the tooltip, not on a second line. It would cover an open
                        // right-click menu.
                        .when(!ws_hint.is_empty() && self.nav_menu.is_none(), |d| d.tooltip(tip(ws_hint.clone())))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_workspace_collapsed(m_toggle.clone(), ws_path_toggle.clone(), cx);
                        }))
                        .child(div().flex_none().text_xs().text_color(rgb(FAINT)).child(if collapsed {
                            "▸"
                        } else {
                            "▾"
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(FS_BODY_SM))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT))
                                .child(ws_title),
                        ),
                );
            // Terminal, new graph and (for an empty folder) remove: on hover, or the right-click menu.
            let ws_actions = row_actions(ws_group, false)
                .when(EXTERNAL_TERMINAL && !ws_path.is_empty(), |d| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("nav{mi}-ws-term-{ws_idx}")))
                            .flex_none()
                            .w(px(20.))
                            .h(px(20.))
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(FS_META))
                            .font_family(MONO)
                            .text_color(rgb(FAINT))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .child(">_")
                            .tooltip(tip("이 폴더에서 터미널 열기"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_terminal_on(m_term.clone(), ws_path_term.clone(), cx);
                            })),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("nav{mi}-ws-add-{ws_idx}")))
                        .flex_none()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded_md()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                        .child("+")
                        .tooltip(tip("이 폴더에 새 그래프"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.create_graph_on(m_add.clone(), ws_path_add.clone(), cx);
                        })),
                )
                .when(is_empty_ws, |d| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("nav{mi}-ws-rm-{ws_idx}")))
                            .flex_none()
                            .w(px(20.))
                            .h(px(20.))
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(RED, 0x22)).text_color(rgb(RED)))
                            .child("×")
                            .tooltip(tip("목록에서 폴더 빼기"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remove_workspace(m_rm.clone(), ws_path_rm.clone(), cx);
                            })),
                    )
                });

            let mut group_el = div().flex().flex_col().gap_0p5().child(header.child(ws_actions));

            if !collapsed {
                if graphs.is_empty() {
                    group_el = group_el
                        .child(div().pl_5().py_1().text_size(px(FS_META)).text_color(rgb(FAINT)).child("그래프 없음"));
                } else {
                    let mut rows = div().flex().flex_col().gap_0p5().pl_1p5();
                    for meta in graphs {
                        let gid = meta.id.clone();
                        let is_active = active_m && gid == self.active_graph_id;
                        let is_renaming = self.renaming_graph.as_ref().is_some_and(|(rid, _, _)| rid == &gid)
                            && self.renaming_machine == *machine;

                        if is_renaming {
                            let input = self.renaming_graph.as_ref().unwrap().1.clone();
                            let rename_row = div()
                                .key_context("GraphRename")
                                .on_action(cx.listener(|this, _: &CancelRename, window, cx| {
                                    this.cancel_rename(window, cx);
                                }))
                                .flex()
                                .items_center()
                                .gap_1()
                                .pl_2()
                                .pr_1()
                                .py_1()
                                .rounded_md()
                                .border_l_2()
                                .border_color(if is_active { rgb(ACCENT) } else { rgb(BORDER_STRONG) })
                                .bg(rgb(RAISED))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(BG))
                                        .border_1()
                                        .border_color(rgb(ACCENT))
                                        .text_xs()
                                        .text_color(rgb(TEXT))
                                        .child(input),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("nav{mi}-ren-ok-{gid}")))
                                        .flex_none()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded_sm()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(rgb(ACCENT))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(alpha(ACCENT, 0x22)))
                                        .child("✓")
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.commit_rename(window, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("nav{mi}-ren-no-{gid}")))
                                        .flex_none()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded_sm()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(rgb(FAINT))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(BG)).text_color(rgb(TEXT)))
                                        .child("×")
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.cancel_rename(window, cx);
                                        })),
                                );
                            rows = rows.child(rename_row);
                            continue;
                        }

                        let summary = if active_m {
                            self.graph_live_status(&gid, meta.node_count)
                        } else {
                            summary_from_status(status.get(&gid), meta.node_count)
                        };
                        let is_confirming_delete = matches!(
                            &self.pending_delete,
                            Some(PendingDelete::Graph(m, id)) if m == machine && id == &gid
                        );

                        if is_confirming_delete {
                            let running_names: Vec<String> = if is_active {
                                let s = self.runtime.lock();
                                self.graph
                                    .nodes
                                    .iter()
                                    .filter(|n| s.nodes.get(&n.id).is_some_and(|st| st.status == Status::Running))
                                    .map(|n| n.name.clone())
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            let msg = graph_delete_confirm_text(&meta.name, &running_names, summary.running);
                            let gid_confirm = gid.clone();
                            let m_confirm = machine.clone();
                            let confirm_row = div()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .px_2()
                                .py_1p5()
                                .rounded_md()
                                .border_l_2()
                                .border_color(rgb(RED))
                                .bg(rgb(RAISED))
                                .child(div().min_w_0().text_size(px(FS_META)).text_color(rgb(TEXT)).child(msg))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("nav{mi}-del-ok-{gid}")))
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(alpha(RED, 0x2a))
                                                .border_1()
                                                .border_color(alpha(RED, 0x88))
                                                .text_size(px(FS_META))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(RED))
                                                .cursor_pointer()
                                                .hover(|s| s.bg(alpha(RED, 0x44)))
                                                .child("삭제")
                                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                    this.pending_delete = None;
                                                    this.delete_graph_on(m_confirm.clone(), gid_confirm.clone(), cx);
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("nav{mi}-del-no-{gid}")))
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(rgb(BORDER))
                                                .text_size(px(FS_META))
                                                .text_color(rgb(MUTED))
                                                .cursor_pointer()
                                                .hover(|s| s.bg(rgb(BG)).text_color(rgb(TEXT)))
                                                .child("취소")
                                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                    this.pending_delete = None;
                                                    cx.notify();
                                                })),
                                        ),
                                );
                            rows = rows.child(confirm_row);
                            continue;
                        }

                        let badges = badges_for(summary, is_active);

                        let badge_el = div().flex_none().flex().items_center().gap_1().children(
                            badges.pills.into_iter().map(|pill| {
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(alpha(pill.color, 0x22))
                                    .text_size(px(FS_META))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pill.color))
                                    .child(pill.label)
                            }),
                        );
                        let row_group = SharedString::from(format!("nav{mi}-row-{gid}"));

                        let gid_switch = gid.clone();
                        let m_switch = machine.clone();
                        let m_rename = machine.clone();
                        let m_delete = machine.clone();
                        let gid_rename = gid.clone();
                        let gid_delete = gid.clone();
                        let has_unread =
                            unread.is_graph_unread(if active_m { &self.active_graph_id } else { "" }, &gid);

                        let menu = NavMenu::Graph(machine.clone(), gid.clone());
                        let row = div()
                            .group(row_group.clone())
                            .on_mouse_down(MouseButton::Right, Self::open_nav_menu(menu, cx))
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl_2()
                            .pr_1()
                            .py_1()
                            .rounded_md()
                            .border_l_2()
                            .when(is_active, |d| d.border_color(rgb(ACCENT)).bg(rgb(RAISED)))
                            .when(!is_active, |d| {
                                d.border_color(gpui::transparent_black()).hover(|s| s.bg(alpha(RAISED, 0x80)))
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("nav{mi}-g-{gid}")))
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .py_0p5()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        if matches!(this.pending_delete, Some(PendingDelete::Graph(..))) {
                                            this.pending_delete = None;
                                        }
                                        this.open_graph(m_switch.clone(), Some(gid_switch.clone()), cx);
                                    }))
                                    .child(dot(badges.dot_color, 6.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(px(FS_BODY_SM))
                                            .font_weight(if is_active || has_unread {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_active || has_unread { rgb(TEXT) } else { rgb(MUTED) })
                                            .child(meta.name.clone()),
                                    )
                                    .when(has_unread, |d| d.child(dot(ACCENT, 6.)))
                                    .when(active_m && self.graph_save_error(&gid).is_some(), |d| {
                                        d.child(
                                            div()
                                                .flex_none()
                                                .text_size(px(FS_META))
                                                .text_color(rgb(RED))
                                                .child("⚠ 저장 실패"),
                                        )
                                    })
                                    .child(badge_el),
                            )
                            // Rename and delete only on hover or for the open graph (F2 renames too).
                            .child(
                                row_actions(row_group, is_active)
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("nav{mi}-ren-{gid}")))
                                            .flex_none()
                                            .w(px(18.))
                                            .h(px(18.))
                                            .rounded_sm()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(FS_META))
                                            .text_color(rgb(FAINT))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(rgb(BG)).text_color(rgb(TEXT)))
                                            .child("✎")
                                            .tooltip(tip("이름 바꾸기 (F2)"))
                                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                this.pending_delete = None;
                                                this.start_rename(m_rename.clone(), gid_rename.clone(), window, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("nav{mi}-del-{gid}")))
                                            .flex_none()
                                            .w(px(18.))
                                            .h(px(18.))
                                            .rounded_sm()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(FS_META))
                                            .text_color(rgb(FAINT))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(alpha(RED, 0x22)).text_color(rgb(RED)))
                                            .child("×")
                                            .tooltip(tip("그래프 삭제"))
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                this.pending_delete =
                                                    Some(PendingDelete::Graph(m_delete.clone(), gid_delete.clone()));
                                                cx.notify();
                                            })),
                                    ),
                            );

                        rows = rows.child(row);
                    }
                    group_el = group_el.child(rows);
                }
            }

            sections.push(group_el.into_any_element());
        }
        sections
    }

    /// A machine's header row: fold arrow, state, name and its actions.
    fn render_machine_row(&self, mi: usize, m: &MachineConn, cx: &mut Context<Self>) -> AnyElement {
        let id = m.id.clone();
        let (sym, color, word) = state_badge(&m.state);
        let on_screen = m.id == self.active_machine;
        let collapsed = m.collapsed();
        let mismatch = matches!(m.state, ConnState::Connected { proto_mismatch: true, .. });
        let connecting = m.state == ConnState::Connecting;
        let installing = m.state == ConnState::Installing;
        let confirming = self.machine_confirm_delete.as_ref() == Some(&m.id);
        let (id_toggle, id_open, id_retry, id_off, id_edit, id_del, id_del_ok) =
            (id.clone(), id.clone(), id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
        let m_group = SharedString::from(format!("nav-m-row-{mi}"));
        let mut row = div()
            .group(m_group.clone())
            .flex()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_1()
            .rounded_md()
            .when(on_screen, |d| d.bg(alpha(RAISED, 0x80)))
            .hover(|s| s.bg(alpha(RAISED, 0x80)))
            .child(
                div()
                    .id(SharedString::from(format!("nav-m-fold-{mi}")))
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(FAINT))
                    .cursor_pointer()
                    .child(if collapsed { "▸" } else { "▾" })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_machine_collapsed(id_toggle.clone(), cx);
                    })),
            )
            .child(
                div()
                    .id(SharedString::from(format!("nav-m-{mi}")))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when(!installing, |d| {
                        d.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.open_graph(id_open.clone(), None, cx);
                        }))
                    })
                    .child(div().flex_none().text_size(px(FS_META)).text_color(rgb(color)).child(sym))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(m.label().to_string()),
                    )
                    .when(mismatch, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded_sm()
                                .bg(alpha(AMBER, 0x22))
                                .text_size(px(FS_META))
                                .text_color(rgb(AMBER))
                                .child("버전 다름"),
                        )
                    })
                    .when(!m.is_local() && !m.connected(), |d| {
                        d.child(div().flex_none().text_size(px(FS_META)).text_color(rgb(color)).child(word))
                    })
                    // A healthy link shows no latency; only a slow one (≥300ms) earns a number.
                    .children(m.rtt_ms.filter(|&ms| !m.is_local() && m.connected() && ms >= SLOW_RTT_MS).map(|ms| {
                        div().flex_none().text_size(px(FS_META)).text_color(rgb(rtt_color(ms))).child(format!("{ms}ms"))
                    })),
            );
        let id_add = id.clone();
        let add_folder = m.connected().then(|| {
            self.machine_action(SharedString::from(format!("nav-m-add-{mi}")), "+", false)
                .tooltip(tip("이 머신에 폴더 추가"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.add_workspace_folder(id_add.clone(), cx)))
        });
        if m.is_local() {
            row = row.child(row_actions(m_group, false).children(add_folder));
        } else {
            // Healthy: actions on hover. Not connected: always, so retry/stop are one click away.
            let actions = row_actions(m_group, !m.connected())
                .children(add_folder)
                .when(!installing && !connecting, |d| {
                    d.child(
                        self.machine_action(SharedString::from(format!("nav-m-retry-{mi}")), "↻", false)
                            .tooltip(tip("다시 연결"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.connect_machine(id_retry.clone(), cx);
                            })),
                    )
                })
                .when(connecting || installing, |d| {
                    let id_stop = id_off.clone();
                    d.child(
                        self.machine_action(SharedString::from(format!("nav-m-stop-{mi}")), "✕", false)
                            .tooltip(tip("연결 중지"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.stop_connecting(id_stop.clone(), cx)
                            })),
                    )
                })
                .when(m.connected(), |d| {
                    let id_off = id_off.clone();
                    d.child(
                        self.machine_action(SharedString::from(format!("nav-m-off-{mi}")), "⏻", false)
                            .tooltip(tip("연결 끊기"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.disconnect_machine(id_off.clone(), cx)
                            })),
                    )
                })
                .child(
                    self.machine_action(SharedString::from(format!("nav-m-edit-{mi}")), "✎", false)
                        .tooltip(tip("머신 설정"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            this.open_machine_dialog(Some(id_edit.clone()), w, cx)
                        })),
                )
                .child(
                    self.machine_action(SharedString::from(format!("nav-m-del-{mi}")), "×", true)
                        .tooltip(tip("목록에서 빼기"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.machine_confirm_delete = Some(id_del.clone());
                            cx.notify();
                        })),
                );
            let menu = NavMenu::Machine(m.id.clone());
            row = row.child(actions).on_mouse_down(MouseButton::Right, Self::open_nav_menu(menu, cx));
        }
        let mut el = div().flex().flex_col().gap_0p5().child(row);
        if confirming {
            el = el.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_l_2()
                    .border_color(rgb(RED))
                    .bg(rgb(RAISED))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(FS_META))
                            .text_color(rgb(TEXT))
                            .child("이 머신을 목록에서 뺄까요? 원격 PC의 그래프는 그대로예요."),
                    )
                    .child(
                        self.machine_action(SharedString::from(format!("nav-m-del-ok-{mi}")), "삭제", true)
                            .text_color(rgb(RED))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remove_machine(id_del_ok.clone(), cx)
                            })),
                    )
                    .child(
                        self.machine_action(SharedString::from(format!("nav-m-del-no-{mi}")), "취소", false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.machine_confirm_delete = None;
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        if let Some(hint) = state_hint(&m.state) {
            let id_install = id.clone();
            el = el.child(
                div()
                    .pl_5()
                    .pr_1()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .child(div().text_size(px(FS_META)).line_height(relative(1.35)).text_color(rgb(RED)).child(hint))
                    .when(!m.is_local() && matches!(m.state, ConnState::NotInstalled(_)), |d| {
                        d.child(
                            div()
                                .id(SharedString::from(format!("nav-m-install-{mi}")))
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(alpha(ACCENT, 0x70))
                                .text_size(px(FS_META))
                                .text_color(rgb(ACCENT))
                                .cursor_pointer()
                                .hover(|s| s.bg(alpha(ACCENT, 0x18)))
                                .child("원격에 자동 설치")
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.install_remote_machine(&id_install, cx);
                                })),
                        )
                    }),
            );
        }
        el.into_any_element()
    }

    pub(super) fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut sections: Vec<AnyElement> = self.render_attention(cx).into_iter().collect();
        // With only this PC there is nothing to tell apart: skip the machine level entirely.
        let only_local = self.machines.iter().all(|m| m.is_local());
        for (mi, m) in self.machines.iter().enumerate() {
            let on_screen = m.id == self.active_machine;
            let flat = only_local && state_hint(&m.state).is_none();
            let mut block = div().flex().flex_col().gap_1();
            if !flat {
                block = block.child(self.render_machine_row(mi, m, cx));
            }
            if flat || !m.collapsed() {
                let (index, status, unread) = if on_screen {
                    (&self.store_index, &self.graph_status, &self.unread)
                } else {
                    (&m.index, &m.status, &m.unread)
                };
                if on_screen || m.connected() {
                    let ws = self.render_workspaces(mi, &m.id, index, status, unread, on_screen, cx);
                    if ws.is_empty() {
                        block = block.child(
                            div().pl_5().py_1().text_size(px(FS_META)).text_color(rgb(FAINT)).child("그래프 없음"),
                        );
                    }
                    block = block.child(div().when(!flat, |d| d.pl_2()).flex().flex_col().gap_2().children(ws));
                }
            }
            sections.push(block.into_any_element());
        }

        let add_open = self.toolbar_menu == Some(ToolbarMenu::NavAdd);
        let add_menu = add_open.then(|| {
            let items = toolbar_menu_panel("nav-add-menu", cx)
                .child(menu_item("nav-add-folder").child(div().flex_1().child("폴더 추가")).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.toolbar_menu = None;
                        // On a remote machine this browses that machine's folders.
                        this.add_workspace_folder(this.active_machine.clone(), cx);
                    },
                )))
                .child(menu_item("nav-add-machine").child(div().flex_1().child("SSH 머신 추가")).on_click(
                    cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.toolbar_menu = None;
                        this.open_machine_dialog(None, w, cx);
                    }),
                ));
            deferred(anchored().anchor(Corner::TopRight).offset(point(px(0.), px(26.))).snap_to_window().child(items))
        });

        let nav_header = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_size(px(FS_META))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child(if only_local { "워크스페이스" } else { "머신" }),
            )
            .child(
                div()
                    .flex_none()
                    .relative()
                    .child(
                        div()
                            .id("nav-add")
                            .w(px(22.))
                            .h(px(22.))
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(FS_BODY_SM))
                            .text_color(rgb(MUTED))
                            .cursor_pointer()
                            .when(add_open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .tooltip(tip("폴더 또는 머신 추가"))
                            .child("+")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_toolbar_menu(ToolbarMenu::NavAdd, cx)
                            })),
                    )
                    .child(div().absolute().top_0().right_0().children(add_menu)),
            );

        div()
            .w(px(NAV_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(nav_header)
            .children(self.render_nav_menu(cx))
            .child(
                div()
                    .id("nav-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .children(sections),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_menu_offers_what_the_row_can_do() {
        use NavAction::*;
        let terminal: &[NavAction] = if EXTERNAL_TERMINAL { &[Terminal] } else { &[] };
        assert_eq!(folder_actions("/p", false), [terminal, &[NewGraph]].concat());
        assert_eq!(folder_actions("/p", true), [terminal, &[NewGraph, RemoveFolder]].concat());
        assert_eq!(folder_actions("", false), [NewGraph], "no folder, no terminal");

        assert_eq!(machine_actions(&ConnState::Connecting), [StopConnecting, MachineSettings, RemoveMachine]);
        assert_eq!(machine_actions(&ConnState::Installing), [StopConnecting, MachineSettings, RemoveMachine]);
        assert_eq!(machine_actions(&ConnState::Off), [Reconnect, MachineSettings, RemoveMachine]);
        let connected = ConnState::Connected { remote_os: "linux".into(), proto_mismatch: false };
        assert_eq!(machine_actions(&connected), [AddFolder, Reconnect, Disconnect, MachineSettings, RemoveMachine]);
    }

    #[test]
    fn shortens_a_remote_path_with_the_remote_home() {
        assert_eq!(short_remote_path("/home/me/proj", Some("/home/me")), "~/proj");
        assert_eq!(short_remote_path("/home/me", Some("/home/me/")), "~");
        // A sibling or a different case is a different folder on Linux.
        assert_eq!(short_remote_path("/home/me2/proj", Some("/home/me")), "/home/me2/proj");
        assert_eq!(short_remote_path("/Home/me/proj", Some("/home/me")), "/Home/me/proj");
        // Unknown home (an older backend): the path as it is.
        assert_eq!(short_remote_path("/home/me/proj", None), "/home/me/proj");
    }

    #[test]
    fn shortens_home_prefix_cleanly() {
        assert_eq!(short_path_with_home("", Some(r"C:\Users\hyeon")), "");
        assert_eq!(
            short_path_with_home(r"C:\Users\hyeon\projects\ai-graph", Some(r"C:\Users\hyeon")),
            r"~\projects\ai-graph"
        );
        assert_eq!(short_path_with_home(r"C:\Users\hyeon", Some(r"C:\Users\hyeon\")), "~");
        // Does not match partial sibling directory names.
        assert_eq!(short_path_with_home(r"C:\Users\hyeon2\work", Some(r"C:\Users\hyeon")), r"C:\Users\hyeon2\work");
        assert_eq!(short_path_with_home(r"D:\work\repo", Some(r"C:\Users\hyeon")), r"D:\work\repo");
    }

    #[test]
    fn long_usage_limits_get_their_own_pill_and_leave_the_retries() {
        let both = GraphStatusSummary { retrying: 1, limited: 2, node_count: 4, ..Default::default() };
        let b = badges_for(both, false);
        assert_eq!(b.dot_color, AMBER);
        assert_eq!(
            b.pills,
            vec![
                StatusPill { label: "1 재시도".into(), color: AMBER },
                StatusPill { label: "2 한도".into(), color: AMBER },
            ]
        );
        let only = badges_for(GraphStatusSummary { limited: 1, node_count: 1, ..Default::default() }, false);
        assert_eq!((only.dot_color, only.pills), (AMBER, vec![StatusPill { label: "1 한도".into(), color: AMBER }]));

        // A background graph: the backend counts long limits in `retrying` too.
        let new = serde_json::json!({ "running": 0, "waiting": 0, "errors": 0, "retrying": 3, "limited": 2 });
        let s = summary_from_status(Some(&new), 4);
        assert_eq!((s.retrying, s.limited), (1, 2));
        // An older backend tells no `limited`: retries as before.
        let old = serde_json::json!({ "running": 0, "waiting": 0, "errors": 0, "retrying": 3 });
        let s = summary_from_status(Some(&old), 4);
        assert_eq!((s.retrying, s.limited), (3, 0));
    }

    #[test]
    fn the_graph_on_screen_counts_long_limits_from_its_agents() {
        use crate::model::Runtime;
        use crate::runtime::{RetryState, health::FailureKind};
        let mut g = Graph::default();
        let ids: Vec<u64> = (0..4).map(|_| g.add_agent(Runtime::CodexCli, 0., 0.)).collect();
        let rt = AgentRuntime::inert();
        rt.sync_graph(&g);
        let now = 1_000_000_000_000;
        {
            let mut s = rt.lock();
            let mut wait = |id: u64, at: i64, known: bool, since: i64| {
                let n = s.nodes.get_mut(&id).unwrap();
                n.status = Status::Error;
                n.quota_retry_at_ms = Some(at);
                n.quota_known = known;
                n.quota_since_ms = Some(since);
                n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms: at });
            };
            wait(ids[0], now + 2 * 86_400_000, true, now);
            wait(ids[1], now + 10 * 60_000, true, now);
            // Unknown reset: long once it has waited half an hour.
            wait(ids[2], now + 60_000, false, now - 31 * 60_000);
            wait(ids[3], now + 60_000, false, now - 5 * 60_000);
        }
        let s = summarize_runtime(&rt, 4, now);
        assert_eq!((s.limited, s.retrying, s.error), (2, 2, 0));
    }

    #[test]
    fn badges_show_running_waiting_and_error_counts_together() {
        let b = badges_for(
            GraphStatusSummary { running: 2, waiting: 1, error: 1, node_count: 4, retrying: 0, limited: 0 },
            false,
        );
        assert_eq!(b.dot_color, ACCENT);
        assert_eq!(
            b.pills,
            vec![
                StatusPill { label: "2 실행".into(), color: ACCENT },
                StatusPill { label: "1 대기".into(), color: BLUE },
                StatusPill { label: "1 오류".into(), color: RED },
            ]
        );

        // Background graph with one running and one failed agent shows both states.
        let b = badges_for(
            GraphStatusSummary { running: 1, waiting: 0, error: 1, node_count: 2, retrying: 0, limited: 0 },
            false,
        );
        assert_eq!(b.dot_color, ACCENT);
        assert_eq!(
            b.pills,
            vec![
                StatusPill { label: "1 실행".into(), color: ACCENT },
                StatusPill { label: "1 오류".into(), color: RED },
            ]
        );

        let b = badges_for(
            GraphStatusSummary { running: 0, waiting: 1, error: 2, node_count: 3, retrying: 0, limited: 0 },
            false,
        );
        assert_eq!(b.dot_color, BLUE);
        assert_eq!(
            b.pills,
            vec![StatusPill { label: "1 대기".into(), color: BLUE }, StatusPill { label: "2 오류".into(), color: RED },]
        );

        let b = badges_for(
            GraphStatusSummary { running: 0, waiting: 0, error: 1, node_count: 3, retrying: 0, limited: 0 },
            false,
        );
        assert_eq!(b.dot_color, RED);
        assert_eq!(b.pills, vec![StatusPill { label: "1 오류".into(), color: RED }]);

        let b = badges_for(
            GraphStatusSummary { running: 0, waiting: 0, error: 0, node_count: 5, retrying: 0, limited: 0 },
            false,
        );
        assert_eq!(b.dot_color, BORDER_STRONG);
        assert!(b.pills.is_empty(), "an idle graph shows no count");

        let b_active = badges_for(
            GraphStatusSummary { running: 0, waiting: 0, error: 0, node_count: 5, retrying: 0, limited: 0 },
            true,
        );
        assert_eq!(b_active.dot_color, MUTED);
    }

    #[test]
    fn graph_delete_confirm_lists_running_agents_or_count() {
        let msg = graph_delete_confirm_text("리뷰", &[], 0);
        assert!(msg.contains("'리뷰' 그래프를 정말 삭제할까요?"));
        assert!(msg.contains("세션·로그"));

        let msg_active = graph_delete_confirm_text("리뷰", &["codex".into(), "claude".into()], 2);
        assert!(msg_active.contains("실행 중(codex, claude)"));

        let msg_bg = graph_delete_confirm_text("백그라운드", &[], 2);
        assert!(msg_bg.contains("실행 중인 에이전트 2명"));
    }

    #[test]
    fn unread_tracker_marks_unselected_replies_and_errors_and_clears_on_open() {
        let mut g = Graph::default();
        let a = g.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        let b = g.add_agent(crate::model::Runtime::CodexCli, 100., 0.);

        let mut tracker = UnreadTracker::default();
        // Seed with an already-answered request (req 1) and error (seq 2): neither should be unread.
        tracker.seed_active_parts("g1", [1], [(a, 2)]);
        assert!(!tracker.is_node_unread("g1", a));
        assert!(!tracker.is_node_unread("g1", b));

        // Reply (req 2) arrives on selected node a -> stays read.
        // Reply (req 3) arrives on unselected node b -> becomes unread.
        tracker.observe_active_parts("g1", Some(a), &g, &[(1, a), (2, a), (3, b)], &[(a, 2)]);
        assert!(!tracker.is_node_unread("g1", a));
        assert!(tracker.is_node_unread("g1", b));

        // Opening node b clears its unread dot.
        tracker.clear_opened("g1", b, &g);
        assert!(!tracker.is_node_unread("g1", b));

        // New error (seq 5) arrives on unselected node a -> becomes unread.
        tracker.observe_active_parts("g1", Some(b), &g, &[(1, a), (2, a), (3, b)], &[(a, 5)]);
        assert!(tracker.is_node_unread("g1", a));

        // Switching to another graph makes g1 show as unread in nav due to its unread node.
        assert!(!tracker.is_graph_unread("g1", "g1"));
        assert!(tracker.is_graph_unread("g2", "g1"));
    }

    #[test]
    fn unread_tracker_detects_background_graph_completions_and_errors() {
        let mut tracker = UnreadTracker::default();
        let mut s1 = HashMap::new();
        s1.insert("g1".into(), serde_json::json!({ "errors": 0, "open_requests": 1 }));
        s1.insert("g2".into(), serde_json::json!({ "errors": 0, "open_requests": 2 }));
        s1.insert("g3".into(), serde_json::json!({ "errors": 0, "open_requests": 0 }));
        // Initial observation seeds baselines only.
        tracker.observe_background("g1", &s1);
        assert!(!tracker.is_graph_unread("g1", "g2"));
        assert!(!tracker.is_graph_unread("g1", "g3"));

        // g2 finishes an open request, g3 gains an error.
        let mut s2 = HashMap::new();
        s2.insert("g1".into(), serde_json::json!({ "errors": 1, "open_requests": 0 }));
        s2.insert("g2".into(), serde_json::json!({ "errors": 0, "open_requests": 1 }));
        s2.insert("g3".into(), serde_json::json!({ "errors": 1, "open_requests": 0 }));
        tracker.observe_background("g1", &s2);
        assert!(!tracker.is_graph_unread("g1", "g1"));
        assert!(tracker.is_graph_unread("g1", "g2"));
        assert!(tracker.is_graph_unread("g1", "g3"));

        // Removing g3 clears its state.
        tracker.remove_graph("g3");
        assert!(!tracker.is_graph_unread("g1", "g3"));
    }
}
