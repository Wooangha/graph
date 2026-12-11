//! Main window: toolbar, agent graph canvas, and the resizable side panel
//! (activity log + chat, settings, overview, timeline).

mod activity;
mod canvas;
mod components;
mod markdown;
mod nav;
mod remote_panel;
mod sidebar;
mod terminal_panel;
mod theme;
mod timeline;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, KeyBinding, MouseButton,
    MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Point, ScrollHandle, Subscription,
    Window, actions, div, point, prelude::*, px, rgb,
};

use crate::model::{Graph, GroupKind, NODE_H, NODE_W, Project, Runtime};
use crate::runtime::AgentRuntime;
use crate::store::{Store, StoreIndex, normalize_workspace};
use crate::terminal::TerminalRunner;
use crate::text_input::{Changed, PasteImage, Submit, TextInput};

use activity::ActivityFilter;
use terminal_panel::{TERMINAL_DEFAULT_H, clamp_terminal_height};
use theme::{
    BG, GROUP_HEAD, GROUP_PAD, NAV_W, SIDEBAR_DEFAULT_W, SIDEBAR_MAX_W, SIDEBAR_MIN_W, TEXT,
    load_app_defaults, save_app_defaults,
};
use timeline::TimelineFilter;

actions!(
    graph_editor,
    [
        DeleteSelected,
        ClearSelection,
        FitView,
        SaveProject,
        SaveProjectAs,
        OpenProject,
        NewProject,
        StopAll,
        ToggleNav,
        CancelRename,
        ToggleTerminal,
        TermHistoryPrev,
        TermHistoryNext,
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("delete", DeleteSelected, Some("GraphCanvas")),
        KeyBinding::new("backspace", DeleteSelected, Some("GraphCanvas")),
        KeyBinding::new("escape", ClearSelection, Some("GraphCanvas")),
        KeyBinding::new("escape", CancelRename, Some("GraphRename")),
        KeyBinding::new("ctrl-0", FitView, None),
        KeyBinding::new("ctrl-b", ToggleNav, None),
        KeyBinding::new("ctrl-s", SaveProject, None),
        KeyBinding::new("ctrl-shift-s", SaveProjectAs, None),
        KeyBinding::new("ctrl-o", OpenProject, None),
        KeyBinding::new("ctrl-n", NewProject, None),
        KeyBinding::new("ctrl-.", StopAll, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        // Registered after `text_input::bind_keys`, so these win over plain cursor movement.
        KeyBinding::new("up", TermHistoryPrev, Some("TerminalInput > TextInput")),
        KeyBinding::new("down", TermHistoryNext, Some("TerminalInput > TextInput")),
    ]);
}

#[derive(Clone, Copy)]
pub(super) enum Drag {
    None,
    Pan { start: Point<Pixels>, pan0: Point<Pixels> },
    /// Rubber-band selection from `start` (window coords) to the mouse.
    Marquee { start: Point<Pixels> },
    /// Moving everything in `multi` by the mouse delta since `last` (graph coords).
    Multi { last: Point<Pixels> },
    Node { id: u64, grab: Point<Pixels> },
    /// Moving a whole group: members shift by the mouse delta since `last` (graph coords).
    Group { id: u64, last: Point<Pixels> },
    Connect { from: u64 },
    /// Dragging the left edge of the sidebar to adjust its width.
    ResizeSidebar { start_x: Pixels, start_width: f32 },
    /// Dragging the top edge of the bottom terminal drawer to adjust its height.
    ResizeTerminal { start_y: Pixels, start_h: f32 },
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tab {
    Activity,
    Settings,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum OverviewTab {
    Overview,
    Timeline,
    Remote,
}

#[derive(Clone, Copy)]
enum Field {
    Name,
    Description,
    System,
    MaxTurns,
    Timeout,
    GroupName,
    GroupDescription,
    GroupMaxTurns,
    GroupMaxMembers,
}

pub(super) struct FieldEditor {
    pub(super) label: &'static str,
    pub(super) hint: &'static str,
    pub(super) input: Entity<TextInput>,
}

/// A non-active graph kept alive in memory so its agents keep running while the user works
/// on another graph.
pub(super) struct BgGraph {
    pub(super) graph: Graph,
    pub(super) graph_rev: u64,
    pub(super) runtime: AgentRuntime,
    pub(super) pan: Point<Pixels>,
    pub(super) last_seen_version: u64,
    pub(super) dirty: bool,
    pub(super) path: Option<PathBuf>,
}

pub struct GraphEditor {
    pub(super) graph: Graph,
    /// The runtime graph revision this editor has absorbed (agent-made changes).
    pub(super) graph_rev: u64,
    pub(super) runtime: AgentRuntime,
    pub(super) pan: Point<Pixels>,
    pub(super) store: Store,
    pub(super) store_index: StoreIndex,
    /// True when `load_index()` failed on startup so we never overwrite an unreadable `index.json`.
    pub(super) store_readonly: bool,
    pub(super) active_graph_id: String,
    pub(super) active_dirty: bool,
    pub(super) active_seen_version: u64,
    pub(super) bg_graphs: HashMap<String, BgGraph>,
    pub(super) nav_open: bool,
    pub(super) renaming_graph: Option<(String, Entity<TextInput>, Subscription)>,
    pub(super) shutting_down: bool,
    pub(super) selected: Option<u64>,
    /// Endpoints (ungrouped agents, groups) picked with a rubber band; moved and deleted together.
    pub(super) multi: HashSet<u64>,
    /// When true, archived nodes (and their edges) are hidden from the canvas and `fit_view()`.
    pub(super) hide_archived: bool,
    pub(super) drag: Drag,
    pub(super) canvas_origin: Rc<Cell<Point<Pixels>>>,
    pub(super) canvas_size: Rc<Cell<gpui::Size<Pixels>>>,
    pub(super) mouse: Point<Pixels>,
    pub(super) focus: FocusHandle,
    pub(super) fields: Vec<FieldEditor>,
    _field_subs: Vec<Subscription>,
    pub(super) tab: Tab,
    pub(super) overview_tab: OverviewTab,
    pub(super) timeline_filter: TimelineFilter,
    pub(super) expanded_requests: HashSet<u64>,
    pub(super) activity_filter: ActivityFilter,
    pub(super) expand_all_tools: bool,
    pub(super) expanded_log_items: HashSet<u64>,
    pub(super) expanded_tool_groups: HashSet<u64>,
    pub(super) copied_key: Option<String>,
    pub(super) log_views: markdown::MarkdownTextCache,
    pub(super) sidebar_width: f32,
    pub(super) chat: Entity<TextInput>,
    _chat_sub: Subscription,
    _chat_image_sub: Subscription,
    pub(super) pending_images: Vec<PathBuf>,
    pub(super) log_scroll: ScrollHandle,
    pub(super) last_log_len: usize,
    pub(super) notice: Option<String>,
    pub(super) path: Option<PathBuf>,
    /// Last fetched Codex / Antigravity account limits.
    pub(super) account_quota: Option<crate::quota::Snapshot>,
    pub(super) quota_loading: bool,
    /// Shared shell session shown in the bottom drawer.
    pub(super) terminal: TerminalRunner,
    pub(super) terminal_open: bool,
    pub(super) terminal_height: f32,
    pub(super) terminal_input: Entity<TextInput>,
    _terminal_sub: Subscription,
    /// Selectable output buffer, rebuilt only when `terminal_view_version` falls behind.
    pub(super) terminal_output: Entity<TextInput>,
    pub(super) terminal_output_empty: bool,
    pub(super) terminal_view_version: u64,
    /// Runner version last seen by the poll loop (repaints while the drawer is closed, too).
    terminal_poll_version: u64,
    pub(super) terminal_scroll: ScrollHandle,
    pub(super) terminal_history_cursor: Option<usize>,
    /// Remote control (host server + SSH client) panel state.
    remote: remote_panel::RemotePanelState,
}

impl GraphEditor {
    pub fn new(runtime: AgentRuntime, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| TextInput::new(cx, "", "메시지 보내기… (Shift+Enter 줄바꿈)").chat());
        let chat_sub = cx.subscribe(&chat, |this: &mut Self, _, _: &Submit, cx| this.send_chat(cx));
        let chat_image_sub = cx.subscribe(&chat, |this: &mut Self, _, image: &PasteImage, cx| {
            let ext = match image.0.format() {
                gpui::ImageFormat::Png => "png",
                gpui::ImageFormat::Jpeg => "jpg",
                gpui::ImageFormat::Webp => "webp",
                gpui::ImageFormat::Gif => "gif",
                gpui::ImageFormat::Bmp => "bmp",
                _ => {
                    this.notice("PNG, JPG, WebP, GIF, BMP 이미지를 붙여넣어 주세요.");
                    cx.notify();
                    return;
                }
            };
            match crate::attachments::save_clipboard_image(ext, image.0.bytes()) {
                Ok(path) => this.pending_images.push(path),
                Err(error) => this.notice(format!("붙여넣은 이미지를 저장하지 못했어요: {error:#}")),
            }
            cx.notify();
        });

        // Poll active & background runtimes for updates, refresh open-request clocks,
        // and debounced auto-save dirty graphs every ~2 seconds.
        cx.spawn(async move |this, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_millis(80)).await;
                ticks = ticks.wrapping_add(1);
                let alive = this.update(cx, |this, cx| {
                    this.poll_runtimes(ticks, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let store = Store::open_default();
        let mut startup_notice: Option<String> = None;
        let (mut store_index, index_failed) = match store.load_index() {
            Ok(idx) => (idx, false),
            Err(e) => {
                startup_notice = Some(format!(
                    "저장된 인덱스를 읽지 못했어요 (자동 저장 일시 중지): {e:#}"
                ));
                (StoreIndex::default(), true)
            }
        };

        let (active_graph_id, graph, graph_rev) = if index_failed {
            let mut graph = Graph::example();
            let ws = std::env::current_dir()
                .map(|p| normalize_workspace(&p.display().to_string()))
                .unwrap_or_default();
            graph.workspace = ws;
            graph.default_models = load_app_defaults();
            let project = Project { graph: graph.clone(), ..Default::default() };
            let rev = runtime.load_project(&project);
            (String::new(), graph, rev)
        } else {
            let mut restored: Option<(String, Project)> = None;
            if let Some(id) = store_index.active_graph.clone()
                && let Ok(project) = store.load_graph(&id)
            {
                restored = Some((id, project));
            }
            if restored.is_none() {
                for meta in &store_index.graphs {
                    if let Ok(project) = store.load_graph(&meta.id) {
                        restored = Some((meta.id.clone(), project));
                        break;
                    }
                }
            }

            if let Some((id, mut project)) = restored {
                if project.graph.default_models.is_empty() {
                    project.graph.default_models = load_app_defaults();
                }
                if project.graph.workspace.trim().is_empty()
                    && let Some(meta) = store_index.graph(&id)
                    && !meta.workspace.is_empty()
                {
                    project.graph.workspace = meta.workspace.clone();
                }
                if store_index.active_graph.as_deref() != Some(id.as_str()) {
                    let _ = store.set_active(&mut store_index, Some(id.clone()));
                }
                let rev = runtime.load_project(&project);
                (id, project.graph, rev)
            } else {
                let mut graph = Graph::example();
                let ws = std::env::current_dir()
                    .map(|p| normalize_workspace(&p.display().to_string()))
                    .unwrap_or_default();
                graph.workspace = ws.clone();
                graph.default_models = load_app_defaults();
                let project = Project { graph: graph.clone(), ..Default::default() };
                let id = match store.create_graph(&mut store_index, &ws, "기본 그래프", &project) {
                    Ok(meta) => {
                        let _ = store.set_active(&mut store_index, Some(meta.id.clone()));
                        meta.id
                    }
                    Err(e) => {
                        startup_notice = Some(format!(
                            "기본 그래프 저장 실패 (자동 저장 일시 중지): {e:#}"
                        ));
                        String::new()
                    }
                };
                let rev = runtime.load_project(&project);
                (id, graph, rev)
            }
        };
        let active_seen_version = runtime.version();

        let terminal = TerminalRunner::new(workspace_dir(&graph));
        let terminal_input = cx.new(|cx| TextInput::new(cx, "", "명령 입력… (↑/↓ 기록)").bare());
        let terminal_sub =
            cx.subscribe(&terminal_input, |this: &mut Self, _, _: &Submit, cx| this.run_terminal_command(cx));
        let terminal_output = cx.new(|cx| TextInput::read_only_styled(cx, "", Vec::new()));
        let remote = remote_panel::RemotePanelState::new(cx);

        Self {
            graph,
            graph_rev,
            runtime,
            pan: point(px(60.), px(60.)),
            store,
            store_index,
            store_readonly: index_failed,
            active_graph_id,
            active_dirty: false,
            active_seen_version,
            bg_graphs: HashMap::new(),
            nav_open: true,
            renaming_graph: None,
            shutting_down: false,
            selected: None,
            multi: HashSet::new(),
            hide_archived: false,
            drag: Drag::None,
            canvas_origin: Rc::new(Cell::new(point(px(0.), px(0.)))),
            canvas_size: Rc::new(Cell::new(gpui::size(px(1100.), px(820.)))),
            mouse: point(px(0.), px(0.)),
            focus: cx.focus_handle(),
            fields: Vec::new(),
            _field_subs: Vec::new(),
            tab: Tab::Activity,
            overview_tab: OverviewTab::Overview,
            timeline_filter: TimelineFilter::All,
            expanded_requests: HashSet::new(),
            activity_filter: ActivityFilter::All,
            expand_all_tools: false,
            expanded_log_items: HashSet::new(),
            expanded_tool_groups: HashSet::new(),
            copied_key: None,
            log_views: markdown::MarkdownTextCache::default(),
            sidebar_width: SIDEBAR_DEFAULT_W,
            chat,
            _chat_sub: chat_sub,
            _chat_image_sub: chat_image_sub,
            pending_images: Vec::new(),
            log_scroll: ScrollHandle::new(),
            last_log_len: 0,
            notice: startup_notice,
            path: None,
            account_quota: None,
            quota_loading: false,
            terminal,
            terminal_open: false,
            terminal_height: TERMINAL_DEFAULT_H,
            terminal_input,
            _terminal_sub: terminal_sub,
            terminal_output,
            terminal_output_empty: true,
            terminal_view_version: 0,
            terminal_poll_version: 0,
            terminal_scroll: ScrollHandle::new(),
            terminal_history_cursor: None,
            remote,
        }
    }

    fn poll_runtimes(&mut self, ticks: u32, cx: &mut Context<Self>) {
        let mut changed = false;

        let active_v = self.runtime.version();
        if active_v != self.active_seen_version {
            self.active_seen_version = active_v;
            self.pull_runtime_graph(cx);
            self.active_dirty = true;
            changed = true;
        }

        for bg in self.bg_graphs.values_mut() {
            let bv = bg.runtime.version();
            if bv != bg.last_seen_version {
                bg.last_seen_version = bv;
                if let Some(g) = bg.runtime.take_graph_update(&mut bg.graph_rev) {
                    bg.graph.absorb(&g);
                }
                bg.dirty = true;
                changed = true;
            }
        }

        let terminal_v = self.terminal.version();
        if terminal_v != self.terminal_poll_version {
            self.terminal_poll_version = terminal_v;
            changed = true;
        }

        if !changed && ticks % 12 == 0 {
            let s = self.runtime.lock();
            let timeline_tick = self.selected.is_none()
                && self.multi.is_empty()
                && self.overview_tab == OverviewTab::Timeline
                && s.requests.values().any(|r| r.open);
            let running_tick = s.nodes.values().any(|n| n.status == crate::runtime::Status::Running);
            if timeline_tick || running_tick {
                changed = true;
            }
        }

        if ticks % 25 == 0 {
            if self.flush_dirty_to_store() {
                changed = true;
            }
            self.poll_remote_client(cx);
        }

        if changed {
            cx.notify();
        }
    }

    /// Ensures the store index is readable before any mutating write. When startup failed to read
    /// `index.json` (e.g. a transient lock/permission error), retries `load_index()` to auto-recover
    /// once the lock clears; refuses writes otherwise so the existing `index.json` is never clobbered.
    fn ensure_store_writable(&mut self) -> bool {
        if !self.store_readonly {
            return true;
        }
        match self.store.load_index() {
            Ok(idx) => {
                self.store_index = idx;
                self.store_readonly = false;
                true
            }
            Err(e) => {
                self.notice(format!("인덱스를 읽을 수 없어 저장소 변경을 중단했어요: {e:#}"));
                false
            }
        }
    }

    pub(super) fn save_active_to_store(&mut self) -> bool {
        if !self.ensure_store_writable() {
            return false;
        }
        if self.active_graph_id.is_empty() || self.store_index.graph(&self.active_graph_id).is_none() {
            return false;
        }
        if let Some(g) = self.runtime.take_graph_update(&mut self.graph_rev) {
            self.graph.absorb(&g);
        }
        let project = self.runtime.snapshot(&self.graph);
        match self.store.save_graph(&mut self.store_index, &self.active_graph_id, &project) {
            Ok(()) => {
                self.active_dirty = false;
                true
            }
            Err(e) => {
                self.notice(format!("자동 저장 실패: {e:#}"));
                false
            }
        }
    }

    fn flush_dirty_to_store(&mut self) -> bool {
        if self.store_readonly {
            return false;
        }
        let mut saved = false;
        if self.active_dirty && self.save_active_to_store() {
            saved = true;
        }
        let dirty_ids: Vec<String> = self
            .bg_graphs
            .iter()
            .filter(|(_, bg)| bg.dirty)
            .map(|(id, _)| id.clone())
            .collect();
        for id in dirty_ids {
            let Some(bg) = self.bg_graphs.get_mut(&id) else { continue };
            if self.store_index.graph(&id).is_none() {
                bg.dirty = false;
                continue;
            }
            if let Some(g) = bg.runtime.take_graph_update(&mut bg.graph_rev) {
                bg.graph.absorb(&g);
            }
            let project = bg.runtime.snapshot(&bg.graph);
            if self.store.save_graph(&mut self.store_index, &id, &project).is_ok() {
                bg.dirty = false;
                saved = true;
            }
        }
        saved
    }

    /// Stops all agents so interrupted statuses and stop logs are captured, saves every active
    /// and background graph to disk, then shuts down every runtime's scheduler and MCP server.
    /// Safe to invoke multiple times during window shutdown.
    pub fn save_and_stop_all(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;

        self.stop_remote_all_sync();
        self.terminal.stop();
        self.runtime.stop_all();
        for bg in self.bg_graphs.values() {
            bg.runtime.stop_all();
        }

        if !self.store_readonly {
            self.save_active_to_store();
            let bg_ids: Vec<String> = self.bg_graphs.keys().cloned().collect();
            for id in bg_ids {
                if let Some(bg) = self.bg_graphs.get_mut(&id)
                    && self.store_index.graph(&id).is_some()
                {
                    if let Some(g) = bg.runtime.take_graph_update(&mut bg.graph_rev) {
                        bg.graph.absorb(&g);
                    }
                    let project = bg.runtime.snapshot(&bg.graph);
                    let _ = self.store.save_graph(&mut self.store_index, &id, &project);
                    bg.dirty = false;
                }
            }
        }

        self.runtime.shutdown();
        for bg in self.bg_graphs.values() {
            bg.runtime.shutdown();
        }
    }

    fn reset_view_state(&mut self) {
        self.drag = Drag::None;
        self.multi.clear();
        self.selected = None;
        self.fields.clear();
        self._field_subs.clear();
        self.last_log_len = 0;
        self.expanded_log_items.clear();
        self.expanded_tool_groups.clear();
        self.expanded_requests.clear();
        self.copied_key = None;
    }

    pub(super) fn active_graph_name(&self) -> String {
        self.store_index
            .graph(&self.active_graph_id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| "그래프".to_string())
    }

    pub(super) fn toggle_nav(&mut self, _: &ToggleNav, _: &mut Window, cx: &mut Context<Self>) {
        self.nav_open = !self.nav_open;
        cx.notify();
    }

    /// Switches to `target_id` while keeping the current graph's runtime alive in `bg_graphs`.
    /// Returns `true` when `target_id` is now active, or `false` if loading/starting failed.
    pub(super) fn switch_graph(&mut self, target_id: String, cx: &mut Context<Self>) -> bool {
        if target_id == self.active_graph_id {
            return true;
        }
        if !self.ensure_store_writable() {
            cx.notify();
            return false;
        }
        self.renaming_graph = None;

        // 1) Persist the currently active graph before switching away.
        self.save_active_to_store();

        // 2) Prepare the target graph before replacing active, so a load error leaves state intact.
        let next = if let Some(bg) = self.bg_graphs.remove(&target_id) {
            bg
        } else {
            let mut project = match self.store.load_graph(&target_id) {
                Ok(p) => p,
                Err(e) => {
                    self.notice(format!("그래프를 불러오지 못했어요: {e:#}"));
                    cx.notify();
                    return false;
                }
            };
            if project.graph.default_models.is_empty() {
                project.graph.default_models = load_app_defaults();
            }
            if project.graph.workspace.trim().is_empty()
                && let Some(meta) = self.store_index.graph(&target_id)
                && !meta.workspace.is_empty()
            {
                project.graph.workspace = meta.workspace.clone();
            }
            let runtime = match AgentRuntime::start() {
                Ok(rt) => rt,
                Err(e) => {
                    self.notice(format!("런타임을 시작하지 못했어요: {e:#}"));
                    cx.notify();
                    return false;
                }
            };
            let graph_rev = runtime.load_project(&project);
            let last_seen_version = runtime.version();
            BgGraph {
                graph: project.graph,
                graph_rev,
                runtime,
                pan: point(px(60.), px(60.)),
                last_seen_version,
                dirty: false,
                path: None,
            }
        };

        // 3) Keep the previous graph running in the background (never stop_all here).
        //    If the previous graph was deleted or unindexed, shut its runtime down cleanly.
        let prev_id = std::mem::replace(&mut self.active_graph_id, target_id.clone());
        let prev = BgGraph {
            graph: std::mem::replace(&mut self.graph, next.graph),
            graph_rev: std::mem::replace(&mut self.graph_rev, next.graph_rev),
            runtime: std::mem::replace(&mut self.runtime, next.runtime),
            pan: std::mem::replace(&mut self.pan, next.pan),
            last_seen_version: std::mem::replace(&mut self.active_seen_version, next.last_seen_version),
            dirty: std::mem::replace(&mut self.active_dirty, next.dirty),
            path: std::mem::replace(&mut self.path, next.path),
        };
        if !prev_id.is_empty() && self.store_index.graph(&prev_id).is_some() {
            self.bg_graphs.insert(prev_id, prev);
        } else {
            prev.runtime.shutdown();
        }

        // 4) Record active graph in store index and reset per-view selection/scroll state.
        if let Err(e) = self.store.set_active(&mut self.store_index, Some(target_id)) {
            self.notice(format!("활성 그래프 저장 실패: {e:#}"));
        }
        self.terminal.set_cwd(workspace_dir(&self.graph));
        self.reset_view_state();
        self.rebind_remote_server_if_running(cx);
        cx.notify();
        true
    }

    pub(super) fn create_empty_graph_in_workspace(&mut self, workspace: String, cx: &mut Context<Self>) -> bool {
        if !self.ensure_store_writable() {
            cx.notify();
            return false;
        }
        let ws = self.store.ensure_workspace(&mut self.store_index, &workspace);
        if self.store_index.workspace(&ws).is_some_and(|w| w.collapsed) {
            let _ = self.store.toggle_workspace_collapsed(&mut self.store_index, &ws);
        }
        let graph = Graph {
            workspace: ws.clone(),
            default_models: load_app_defaults(),
            ..Default::default()
        };
        let project = Project { graph, ..Default::default() };
        match self.store.create_graph(&mut self.store_index, &ws, "", &project) {
            Ok(meta) => {
                let id = meta.id.clone();
                let name = meta.name.clone();
                if self.switch_graph(id.clone(), cx) {
                    self.notice(format!("새 그래프 '{name}'을(를) 만들었어요. 위에서 에이전트를 추가하세요."));
                    cx.notify();
                    true
                } else {
                    let _ = self.store.delete_graph(&mut self.store_index, &id);
                    cx.notify();
                    false
                }
            }
            Err(e) => {
                self.notice(format!("새 그래프 생성 실패: {e:#}"));
                cx.notify();
                false
            }
        }
    }

    pub(super) fn add_workspace_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let path = path.display().to_string();
            this.update(cx, |this, cx| {
                if !this.ensure_store_writable() {
                    cx.notify();
                    return;
                }
                let ws = this.store.ensure_workspace(&mut this.store_index, &path);
                this.create_empty_graph_in_workspace(ws, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn toggle_workspace_collapsed(&mut self, workspace: String, cx: &mut Context<Self>) {
        if !self.ensure_store_writable() {
            cx.notify();
            return;
        }
        if let Err(e) = self.store.toggle_workspace_collapsed(&mut self.store_index, &workspace) {
            self.notice(format!("워크스페이스 토글 실패: {e:#}"));
        }
        cx.notify();
    }

    pub(super) fn remove_workspace(&mut self, workspace: String, cx: &mut Context<Self>) {
        if !self.ensure_store_writable() {
            cx.notify();
            return;
        }
        match self.store.remove_workspace(&mut self.store_index, &workspace) {
            Ok(()) => self.notice("빈 워크스페이스를 제거했어요."),
            Err(e) => self.notice(format!("{e:#}")),
        }
        cx.notify();
    }

    pub(super) fn start_rename(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(meta) = self.store_index.graph(&id) else { return };
        let current = meta.name.clone();
        let input = cx.new(|cx| {
            let mut t = TextInput::new(cx, "", "그래프 이름").bare();
            t.set_text(current, cx);
            t
        });
        let sub = cx.subscribe_in(&input, window, |this: &mut Self, _, _: &Submit, window, cx| {
            this.commit_rename(window, cx);
        });
        window.focus(&input.focus_handle(cx));
        self.renaming_graph = Some((id, input, sub));
        cx.notify();
    }

    pub(super) fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, input, _)) = self.renaming_graph.as_ref() else { return };
        let id = id.clone();
        let new_name = input.read(cx).text().trim().to_string();
        if new_name.is_empty() {
            self.notice("그래프 이름이 비어 있어요.");
            cx.notify();
            return;
        }
        if !self.ensure_store_writable() {
            self.renaming_graph = None;
            window.focus(&self.focus);
            cx.notify();
            return;
        }
        self.renaming_graph = None;
        if let Err(e) = self.store.rename_graph(&mut self.store_index, &id, &new_name) {
            self.notice(format!("이름 변경 실패: {e:#}"));
        }
        window.focus(&self.focus);
        cx.notify();
    }

    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming_graph.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    pub(super) fn delete_graph_by_id(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.ensure_store_writable() {
            cx.notify();
            return;
        }
        if self.renaming_graph.as_ref().is_some_and(|(rid, _, _)| rid == &id) {
            self.renaming_graph = None;
        }
        let fallback_ws = self
            .store_index
            .graph(&id)
            .map(|m| m.workspace.clone())
            .unwrap_or_else(|| self.graph.workspace.clone());

        if id != self.active_graph_id {
            match self.store.delete_graph(&mut self.store_index, &id) {
                Ok(()) => {
                    if let Some(bg) = self.bg_graphs.remove(&id) {
                        bg.runtime.shutdown();
                    }
                    self.notice("그래프를 삭제했어요.");
                }
                Err(e) => self.notice(format!("그래프 삭제 실패: {e:#}")),
            }
            cx.notify();
            return;
        }

        // Deleting the active graph: delete from store first, then stop its runtime and switch.
        if let Err(e) = self.store.delete_graph(&mut self.store_index, &id) {
            self.notice(format!("그래프 삭제 실패: {e:#}"));
            cx.notify();
            return;
        }
        self.runtime.stop_all();
        if let Some(bg) = self.bg_graphs.remove(&id) {
            bg.runtime.shutdown();
        }
        // Clear active_graph_id so switch_graph shuts down the deleted runtime instead of stashing it.
        self.active_graph_id.clear();
        self.active_dirty = false;

        let mut candidates = Vec::new();
        if let Some(next_id) = self.store_index.active_graph.clone() {
            candidates.push(next_id);
        }
        for meta in &self.store_index.graphs {
            if !candidates.contains(&meta.id) {
                candidates.push(meta.id.clone());
            }
        }
        for candidate in candidates {
            if self.switch_graph(candidate, cx) {
                self.notice("그래프를 삭제했어요.");
                cx.notify();
                return;
            }
        }

        // No remaining loadable graph: create a fresh empty one in the current workspace.
        if !self.create_empty_graph_in_workspace(fallback_ws, cx) && self.active_graph_id.is_empty() {
            self.notice("그래프를 삭제했지만 새 그래프를 만들지 못했어요 (자동 저장 일시 중지).");
            cx.notify();
        }
    }

    /// Re-reads Codex limits from its session files and asks `agy usage`, on a background
    /// thread. Neither calls a model, so checking costs no quota.
    pub(super) fn refresh_quota(&mut self, cx: &mut Context<Self>) {
        if self.quota_loading {
            return;
        }
        self.quota_loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let snap = cx.background_executor().spawn(async { crate::quota::read_snapshot() }).await;
            this.update(cx, |this, cx| {
                this.account_quota = Some(snap);
                this.quota_loading = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn notice(&mut self, msg: impl Into<String>) {
        self.notice = Some(msg.into());
    }

    pub(super) fn copy_text(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_key = Some(key);
        cx.notify();
    }

    pub(super) fn sync(&mut self) {
        self.runtime.sync_editor(&mut self.graph, &mut self.graph_rev);
        self.active_dirty = true;
    }

    /// Takes in agents the runtime created or archived on its own.
    pub(super) fn pull_runtime_graph(&mut self, cx: &mut Context<Self>) {
        if let Some(g) = self.runtime.take_graph_update(&mut self.graph_rev) {
            let before = self.graph.nodes.len();
            self.graph.absorb(&g);
            if self.graph.nodes.len() > before {
                self.notice("에이전트가 새 에이전트를 만들었어요");
            }
            if self
                .selected
                .is_some_and(|id| self.graph.node(id).is_none() && self.graph.group(id).is_none())
            {
                self.select(None, cx);
            }
        }
    }

    pub(super) fn select(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        if id.is_some() {
            self.multi.clear();
        }
        if self.selected == id {
            return;
        }
        self.selected = id;
        self.last_log_len = 0;
        self.expanded_log_items.clear();
        self.expanded_tool_groups.clear();
        self.copied_key = None;
        self.rebuild_fields(cx);
        cx.notify();
    }

    fn rebuild_fields(&mut self, cx: &mut Context<Self>) {
        self.fields.clear();
        self._field_subs.clear();
        if let Some(g) = self.selected.and_then(|id| self.graph.group(id)).cloned() {
            let mut specs: Vec<(Field, &'static str, &'static str, String, bool, &'static str)> = vec![
                (Field::GroupName, "그룹 이름", "밖에서 이 이름으로 보내면 리더가 받아요", g.name.clone(), false, "team"),
                (Field::GroupDescription, "역할", "연결된 에이전트에게 보여지는 설명", g.description.clone(), true, "이 그룹이 하는 일"),
                (Field::GroupMaxTurns, "그룹 턴 상한", "멤버 전체가 사용자 메시지 하나당 쓸 수 있는 턴", g.max_turns.to_string(), false, "60"),
            ];
            if g.kind == GroupKind::Vector {
                specs.push((
                    Field::GroupMaxMembers,
                    "최대 멤버 수",
                    "멤버가 add_member로 늘릴 수 있는 한도",
                    g.max_members.to_string(),
                    false,
                    "6",
                ));
            }
            for (field, label, hint, value, multiline, placeholder) in specs {
                let input = cx.new(|cx| {
                    let t = TextInput::new(cx, value, placeholder);
                    if multiline { t.multiline() } else { t }
                });
                let gid = g.id;
                let s = cx.subscribe(&input, move |this: &mut Self, input, _: &Changed, cx| {
                    let v = input.read(cx).text().to_string();
                    if let Some(g) = this.graph.group_mut(gid) {
                        match field {
                            Field::GroupName => g.name = v,
                            Field::GroupDescription => g.description = v,
                            Field::GroupMaxTurns => {
                                if let Ok(x) = v.trim().parse() {
                                    g.max_turns = x;
                                }
                            }
                            Field::GroupMaxMembers => {
                                if let Ok(x) = v.trim().parse() {
                                    g.max_members = x;
                                }
                            }
                            _ => {}
                        }
                    }
                    this.sync();
                    cx.notify();
                });
                self.fields.push(FieldEditor { label, hint, input });
                self._field_subs.push(s);
            }
            return;
        }
        let Some(node) = self.selected.and_then(|id| self.graph.node(id)).cloned() else { return };
        let specs: Vec<(Field, &'static str, &'static str, String, bool, &'static str)> = vec![
            (Field::Name, "이름", "다른 에이전트가 이 이름으로 불러요", node.name.clone(), false, "agent"),
            (Field::Description, "역할", "연결된 에이전트에게 보여지는 설명", node.description.clone(), true, "이 에이전트가 하는 일"),
            (Field::System, "지시사항", "시스템 프롬프트에 덧붙여요", node.system_prompt.clone(), true, "(선택)"),
            (Field::MaxTurns, "턴 상한", "사용자 메시지 하나당 최대 턴", node.max_turns.to_string(), false, "30"),
            (Field::Timeout, "무응답 시간 초과 (분)", "출력이 없으면 중지해요", node.timeout_min.to_string(), false, "30"),
        ];
        for (field, label, hint, value, multiline, placeholder) in specs {
            let input = cx.new(|cx| {
                let t = TextInput::new(cx, value, placeholder);
                if multiline { t.multiline() } else { t }
            });
            let node_id = node.id;
            let s = cx.subscribe(&input, move |this: &mut Self, input, _: &Changed, cx| {
                let v = input.read(cx).text().to_string();
                if let Some(n) = this.graph.node_mut(node_id) {
                    match field {
                        Field::Name => n.name = v,
                        Field::Description => n.description = v,
                        Field::System => n.system_prompt = v,
                        Field::MaxTurns => {
                            if let Ok(x) = v.trim().parse() {
                                n.max_turns = x;
                            }
                        }
                        Field::Timeout => {
                            if let Ok(x) = v.trim().parse() {
                                n.timeout_min = x;
                            }
                        }
                        _ => {}
                    }
                }
                this.sync();
                cx.notify();
            });
            self.fields.push(FieldEditor { label, hint, input });
            self._field_subs.push(s);
        }
    }

    pub(super) fn add_agent(&mut self, runtime: Runtime, cx: &mut Context<Self>) {
        self.pull_runtime_graph(cx);
        let (x, y) = self.free_spot(NODE_W, NODE_H);
        let id = self.graph.add_agent(runtime, x, y);
        self.sync();
        self.select(Some(id), cx);
        self.tab = Tab::Settings;
    }

    pub(super) fn add_group(&mut self, kind: GroupKind, cx: &mut Context<Self>) {
        self.pull_runtime_graph(cx);
        let size = if kind == GroupKind::Array { 3 } else { 2 };
        let h = GROUP_HEAD + size as f32 * NODE_H + (size - 1) as f32 * crate::model::GROUP_GAP + GROUP_PAD;
        let (fx, fy) = self.free_spot(NODE_W + GROUP_PAD * 2., h);
        let (x, y) = (fx + GROUP_PAD, fy + GROUP_HEAD);
        let gid = self.graph.add_group(kind, size, Runtime::ClaudeCli, x, y);
        self.sync();
        self.select(Some(gid), cx);
        self.tab = Tab::Settings;
    }

    pub(super) fn add_group_member(&mut self, gid: u64, rt: Runtime, cx: &mut Context<Self>) {
        self.pull_runtime_graph(cx);
        let (x, y) = self.graph.next_member_pos(gid);
        self.graph.add_member(gid, rt, x, y);
        self.sync();
        cx.notify();
    }

    pub(super) fn make_leader(&mut self, gid: u64, member: u64, cx: &mut Context<Self>) {
        if let Some(g) = self.graph.group_mut(gid) {
            g.members.retain(|m| *m != member);
            g.members.insert(0, member);
        }
        self.sync();
        cx.notify();
    }

    pub(super) fn set_archived(&mut self, id: u64, archived: bool, cx: &mut Context<Self>) {
        self.runtime.set_archived(id, archived);
        if let Some(n) = self.graph.node_mut(id) {
            n.archived = archived;
        }
        self.sync();
        cx.notify();
    }

    pub(super) fn clear_selection(&mut self, _: &ClearSelection, _: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.drag, Drag::None) {
            self.drag = Drag::None;
        }
        self.multi.clear();
        self.select(None, cx);
        cx.notify();
    }

    pub(super) fn toggle_timeline(&mut self, cx: &mut Context<Self>) {
        let already_open =
            self.selected.is_none() && self.multi.is_empty() && self.overview_tab == OverviewTab::Timeline;
        self.multi.clear();
        self.select(None, cx);
        self.overview_tab = if already_open { OverviewTab::Overview } else { OverviewTab::Timeline };
        cx.notify();
    }

    pub(super) fn toggle_remote(&mut self, cx: &mut Context<Self>) {
        let already_open =
            self.selected.is_none() && self.multi.is_empty() && self.overview_tab == OverviewTab::Remote;
        self.multi.clear();
        self.select(None, cx);
        self.overview_tab = if already_open { OverviewTab::Overview } else { OverviewTab::Remote };
        cx.notify();
    }

    pub(super) fn delete_selected(&mut self, _: &DeleteSelected, _: &mut Window, cx: &mut Context<Self>) {
        if !self.multi.is_empty() {
            self.select(None, cx);
            for id in std::mem::take(&mut self.multi) {
                self.graph.remove_node(id);
            }
            self.sync();
            cx.notify();
            return;
        }
        if let Some(id) = self.selected {
            self.select(None, cx);
            self.graph.remove_node(id);
            self.sync();
            cx.notify();
        }
    }

    pub(super) fn send_chat(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.selected else { return };
        let id = self.graph.recipient(sel).unwrap_or(sel);
        let text = self.chat.read(cx).text().trim().to_string();
        if text.is_empty() && self.pending_images.is_empty() {
            return;
        }
        let message = crate::attachments::compose_message_with_images(&text, &self.pending_images);
        self.chat.update(cx, |c, cx| c.set_text("", cx));
        self.runtime.user_message(id, message);
        self.pending_images.clear();
        self.tab = Tab::Activity;
        cx.notify();
    }

    pub(super) fn pick_chat_images(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("이미지 첨부".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(Some(paths))) => {
                        let mut rejected = 0;
                        for path in paths {
                            if crate::attachments::is_image_path(&path) && path.is_file() {
                                if !this.pending_images.contains(&path) {
                                    this.pending_images.push(path);
                                }
                            } else {
                                rejected += 1;
                            }
                        }
                        if rejected > 0 {
                            this.notice(format!("선택한 파일 {rejected}개를 첨부하지 못했어요. PNG, JPG, WebP, GIF, BMP 이미지 파일을 선택해 주세요."));
                        }
                    }
                    Ok(Err(error)) => this.notice(format!("이미지 파일을 선택하지 못했어요: {error:#}")),
                    _ => return,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn set_default_model(&mut self, rt: Runtime, model: String, cx: &mut Context<Self>) {
        if model.is_empty() {
            self.graph.default_models.remove(&rt);
        } else {
            self.graph.default_models.insert(rt, model);
        }
        save_app_defaults(&self.graph.default_models);
        self.sync();
        cx.notify();
    }

    /// Project-wide effort for agents of `rt` that leave their own effort empty.
    pub(super) fn set_default_effort(&mut self, rt: Runtime, effort: String, cx: &mut Context<Self>) {
        if effort.is_empty() {
            self.graph.default_efforts.remove(&rt);
        } else {
            self.graph.default_efforts.insert(rt, effort);
        }
        self.sync();
        cx.notify();
    }

    /// Label of the model a runtime falls back to, for "기본값" chips.
    pub(super) fn default_label(&self, rt: Runtime) -> Option<String> {
        let m = self.graph.default_models.get(&rt).filter(|m| !m.is_empty())?;
        Some(
            rt.model_options()
                .into_iter()
                .find(|(v, _)| v == m)
                .map(|(_, l)| l)
                .unwrap_or_else(|| m.clone()),
        )
    }

    pub(super) fn set_runtime(&mut self, id: u64, rt: Runtime, cx: &mut Context<Self>) {
        if let Some(n) = self.graph.node_mut(id)
            && n.runtime != rt
        {
            n.runtime = rt;
            n.model.clear();
            self.sync();
            self.runtime.reset_session(id);
            self.rebuild_fields(cx);
        }
        cx.notify();
    }

    /// Opens a folder dialog; `node: None` sets the project workspace.
    pub(super) fn pick_folder(&mut self, node: Option<u64>, cx: &mut Context<Self>) {
        let expected_graph_id = self.active_graph_id.clone();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let path = path.display().to_string();
            this.update(cx, |this, cx| {
                if this.active_graph_id != expected_graph_id {
                    this.notice("다른 그래프로 전환되어 폴더 변경을 취소했어요.");
                    cx.notify();
                    return;
                }
                match node {
                    None => {
                        if !this.ensure_store_writable() {
                            cx.notify();
                            return;
                        }
                        let ws = this.store.ensure_workspace(&mut this.store_index, &path);
                        if this.store_index.workspace(&ws).is_some_and(|w| w.collapsed) {
                            let _ = this.store.toggle_workspace_collapsed(&mut this.store_index, &ws);
                        }
                        this.graph.workspace = ws.clone();
                        this.terminal.set_cwd(workspace_dir(&this.graph));
                        this.sync();
                        if !this.active_graph_id.is_empty() {
                            if let Err(e) = this.store.move_graph_workspace(
                                &mut this.store_index,
                                &this.active_graph_id,
                                &ws,
                            ) {
                                this.notice(format!("워크스페이스 이동 실패: {e:#}"));
                            } else {
                                this.save_active_to_store();
                                this.notice(format!("워크스페이스: {ws}"));
                            }
                        } else {
                            this.notice(format!("워크스페이스: {ws}"));
                        }
                    }
                    Some(id) => {
                        if let Some(n) = this.graph.node_mut(id) {
                            n.workdir = path;
                        }
                        this.sync();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- files ----

    pub(super) fn new_project(&mut self, _: &NewProject, _: &mut Window, cx: &mut Context<Self>) {
        let ws = self.graph.workspace.clone();
        self.create_empty_graph_in_workspace(ws, cx);
    }

    fn write_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let project = self.runtime.snapshot(&self.graph);
        let result = serde_json::to_string_pretty(&project)
            .map_err(anyhow::Error::from)
            .and_then(|j| Ok(std::fs::write(&path, j)?));
        match result {
            Ok(()) => {
                self.notice(format!("저장했어요: {}", path.display()));
                self.path = Some(path);
            }
            Err(e) => self.notice(format!("저장 실패: {e:#}")),
        }
        cx.notify();
    }

    pub(super) fn save(&mut self, _: &SaveProject, _: &mut Window, cx: &mut Context<Self>) {
        let saved_store = self.save_active_to_store();
        if let Some(p) = self.path.clone() {
            self.write_to(p, cx);
        } else if saved_store {
            let name = self.active_graph_name();
            self.notice(format!("저장했어요: {name}"));
            cx.notify();
        } else {
            cx.notify();
        }
    }

    fn save_as(&mut self, _: &SaveProjectAs, _: &mut Window, cx: &mut Context<Self>) {
        let dir = self
            .path
            .as_ref()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .or_else(|| (!self.graph.workspace.is_empty()).then(|| PathBuf::from(&self.graph.workspace)))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some("agents.json"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                this.update(cx, |this, cx| this.write_to(path, cx)).ok();
            }
        })
        .detach();
    }

    pub(super) fn open(&mut self, _: &OpenProject, _: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let loaded = std::fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|s| Ok(serde_json::from_str::<Project>(&s)?));
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(mut p) => {
                        if !this.ensure_store_writable() {
                            cx.notify();
                            return;
                        }
                        if p.graph.default_models.is_empty() {
                            p.graph.default_models = load_app_defaults();
                        }
                        let raw_ws = if !p.graph.workspace.trim().is_empty() {
                            p.graph.workspace.clone()
                        } else {
                            this.graph.workspace.clone()
                        };
                        let ws = this.store.ensure_workspace(&mut this.store_index, &raw_ws);
                        if this.store_index.workspace(&ws).is_some_and(|w| w.collapsed) {
                            let _ = this.store.toggle_workspace_collapsed(&mut this.store_index, &ws);
                        }
                        p.graph.workspace = ws.clone();
                        let stem = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_string();
                        match this.store.create_graph(&mut this.store_index, &ws, &stem, &p) {
                            Ok(meta) => {
                                let id = meta.id.clone();
                                if this.switch_graph(id.clone(), cx) {
                                    this.path = Some(path.clone());
                                    this.notice(format!("열었어요: {}", path.display()));
                                } else {
                                    let _ = this.store.delete_graph(&mut this.store_index, &id);
                                }
                            }
                            Err(e) => this.notice(format!("열기 실패: {e:#}")),
                        }
                    }
                    Err(e) => this.notice(format!("열기 실패: {e:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn stop_all(&mut self, _: &StopAll, _: &mut Window, cx: &mut Context<Self>) {
        self.runtime.stop_all();
        self.active_dirty = true;
        for bg in self.bg_graphs.values_mut() {
            bg.runtime.stop_all();
            bg.dirty = true;
        }
        self.notice("모든 그래프의 에이전트를 멈췄어요.");
        cx.notify();
    }

    fn root_mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.drag, Drag::ResizeSidebar { .. } | Drag::ResizeTerminal { .. }) {
            return;
        }
        // A release outside the window never reaches us; drop the drag instead of sticking.
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = Drag::None;
            cx.notify();
            return;
        }
        match self.drag {
            Drag::ResizeSidebar { start_x, start_width } => {
                let delta = f32::from(start_x - e.position.x);
                let viewport_w = f32::from(window.viewport_size().width);
                self.sidebar_width = clamp_sidebar_width(start_width + delta, viewport_w, self.nav_open);
            }
            Drag::ResizeTerminal { start_y, start_h } => {
                let delta = f32::from(start_y - e.position.y);
                let viewport_h = f32::from(window.viewport_size().height);
                self.terminal_height = clamp_terminal_height(start_h + delta, viewport_h);
            }
            _ => {}
        }
        cx.notify();
    }

    fn root_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.drag, Drag::ResizeSidebar { .. } | Drag::ResizeTerminal { .. }) {
            self.drag = Drag::None;
            cx.notify();
        }
    }
}

const MIN_CANVAS_W: f32 = 260.0;

/// The graph's workspace folder, or the app's working directory when none is set.
fn workspace_dir(graph: &Graph) -> PathBuf {
    let ws = graph.workspace.trim();
    if ws.is_empty() {
        std::env::current_dir().unwrap_or_default()
    } else {
        PathBuf::from(ws)
    }
}

fn clamp_sidebar_width(desired: f32, viewport_w: f32, nav_open: bool) -> f32 {
    let nav_w = if nav_open { NAV_W } else { 0.0 };
    let max_w = if viewport_w > 0.0 {
        (viewport_w - nav_w - MIN_CANVAS_W).min(SIDEBAR_MAX_W).max(SIDEBAR_MIN_W)
    } else {
        SIDEBAR_MAX_W
    };
    desired.clamp(SIDEBAR_MIN_W, max_w).round()
}

impl Focusable for GraphEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for GraphEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport_w = f32::from(window.viewport_size().width);
        if viewport_w >= SIDEBAR_MIN_W {
            self.sidebar_width = clamp_sidebar_width(self.sidebar_width, viewport_w, self.nav_open);
        }
        let viewport_h = f32::from(window.viewport_size().height);
        if viewport_h > 0.0 {
            self.terminal_height = clamp_terminal_height(self.terminal_height, viewport_h);
        }
        let toolbar = self.render_toolbar(cx);
        let nav = self.nav_open.then(|| self.render_nav(cx));
        let canvas = self.render_canvas(cx);
        let terminal = self.terminal_open.then(|| self.render_terminal_panel(cx));
        let sidebar = self.render_sidebar(cx);
        let center = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().flex().child(canvas))
            .children(terminal);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Malgun Gothic")
            .on_mouse_move(cx.listener(Self::root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::root_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::root_mouse_up))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::new_project))
            .on_action(cx.listener(Self::stop_all))
            .on_action(cx.listener(Self::fit_view_action))
            .on_action(cx.listener(Self::toggle_nav))
            .on_action(cx.listener(Self::toggle_terminal))
            .child(toolbar)
            .child(div().flex().flex_1().min_h_0().children(nav).child(center).child(sidebar))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_sidebar_width_while_preserving_min_canvas_space() {
        assert_eq!(clamp_sidebar_width(520.0, 1600.0, false), 520.0);
        assert_eq!(clamp_sidebar_width(950.0, 1600.0, false), SIDEBAR_MAX_W);
        assert_eq!(clamp_sidebar_width(750.0, 900.0, false), 640.0);
        assert_eq!(clamp_sidebar_width(600.0, 500.0, false), SIDEBAR_MIN_W);
        assert_eq!(clamp_sidebar_width(200.0, 1600.0, false), SIDEBAR_MIN_W);
        // With the left navigator open (NAV_W = 248), canvas still keeps MIN_CANVAS_W = 260.
        assert_eq!(clamp_sidebar_width(750.0, 1000.0, true), 492.0);
        assert_eq!(clamp_sidebar_width(750.0, 800.0, true), SIDEBAR_MIN_W);
    }
}
