//! Main window: toolbar, agent graph canvas, and the resizable side panel
//! (activity log + chat, settings, overview, timeline).

mod activity;
mod askpass_ui;
mod attention;
mod budget_ui;
mod canvas;
mod claude_ui;
mod cli_ui;
mod clip;
mod components;
mod defaults_ui;
mod drop_ui;
mod figure;
mod graph_edit_ui;
mod health_ui;
mod image_view;
mod inbox_ui;
mod limits_ui;
mod links;
mod links_ui;
mod machine_dialog;
mod machines_ui;
mod markdown;
mod message_menu;
mod model_lists;
mod model_lists_ui;
mod nav;
mod palette;
mod perf;
mod phone_card;
mod picker_cards;
mod pinch;
mod remote_backend_card;
mod remote_fs_modal;
mod remote_images;
mod remote_panel;
mod sandbox_ui;
mod setup_ui;
mod sharp_image;
mod shortcuts;
mod sidebar;
mod standin_ui;
mod steer_ui;
mod templates;
mod term_view;
mod terminal_panel;
pub mod theme;
pub(crate) use components::tip as link_tooltip;
mod timeline;
pub mod title_bar;
mod toast;
mod undo;
mod update_check;
mod viewport;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, MouseButton, MouseMoveEvent, MouseUpEvent,
    PathPromptOptions, Pixels, Point, Subscription, Window, actions, div, point, prelude::*, px, rgb,
};

use crate::client::{Backend, StoreClient};
use crate::machines::MachineId;
use crate::model::{Graph, GroupKind, NODE_H, NODE_W, Project, Runtime};
use crate::runtime::AgentRuntime;
use crate::store::StoreIndex;
use crate::text_input::{Changed, PasteImage, Submit, SubmitOther, TextInput};
use term_view::TerminalView;

use activity::ActivityFilter;
use steer_ui::ChatSend;
use terminal_panel::{TERMINAL_DEFAULT_H, clamp_terminal_height};
use theme::{
    BG, GROUP_HEAD, GROUP_PAD, NAV_W, SIDEBAR_DEFAULT_W, SIDEBAR_MAX_W, SIDEBAR_MIN_W, TEXT, load_app_defaults,
    save_app_defaults,
};
use timeline::TimelineFilter;

actions!(
    graph_editor,
    [
        DeleteSelected,
        DuplicateSelected,
        SelectAllNodes,
        CopySelected,
        PasteClip,
        NudgeLeft,
        NudgeRight,
        NudgeUp,
        NudgeDown,
        ClearSelection,
        FitView,
        ZoomIn,
        ZoomOut,
        SaveProject,
        SaveProjectAs,
        OpenProject,
        NewProject,
        StopAll,
        ToggleNav,
        CancelRename,
        ToggleTerminal,
        FindInLog,
        Undo,
        Redo,
        OpenPalette,
        ShowShortcuts,
        ClosePalette,
        PaletteUp,
        PaletteDown,
        RenameSelected,
        ToggleInbox,
    ]
);

// The app menu, which only macOS has.
#[cfg(target_os = "macos")]
actions!(graph_editor, [Quit, HideApp]);

pub fn bind_keys(cx: &mut App) {
    shortcuts::bind_keys(cx);
}

#[derive(Clone, Copy)]
pub(super) enum Drag {
    None,
    Pan {
        start: Point<Pixels>,
        pan0: Point<Pixels>,
    },
    /// Rubber-band selection from `start` (window coords) to the mouse.
    Marquee {
        start: Point<Pixels>,
    },
    /// Moving everything in `multi` by the mouse delta since `last` (graph coords).
    Multi {
        last: Point<Pixels>,
    },
    Node {
        id: u64,
        grab: Point<Pixels>,
    },
    /// Moving a whole group: members shift by the mouse delta since `last` (graph coords).
    Group {
        id: u64,
        last: Point<Pixels>,
    },
    Connect {
        from: u64,
    },
    /// Dragging the left edge of the sidebar to adjust its width.
    ResizeSidebar {
        start_x: Pixels,
        start_width: f32,
    },
    /// Dragging the top edge of the bottom terminal drawer to adjust its height.
    ResizeTerminal {
        start_y: Pixels,
        start_h: f32,
    },
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tab {
    Activity,
    Settings,
    /// A group's merged team feed.
    Team,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum OverviewTab {
    Overview,
    Timeline,
    Usage,
    Settings,
}

/// A dropdown opened from the toolbar.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ToolbarMenu {
    /// The remote-machine badge.
    Remote,
    Add,
    More,
    /// The ⋯ menu in the selected node's header.
    NodeMore,
    /// The navigator header's "+" (add folder / add machine).
    NavAdd,
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
    kind: Field,
    /// The field's cap is "no limit": the text field is hidden (`limits_ui::cap_field_state`).
    pub(super) unlimited: bool,
    pub(super) label: &'static str,
    pub(super) hint: &'static str,
    pub(super) input: Entity<TextInput>,
    /// Why the last edit was not applied (shown under the field).
    pub(super) error: Option<String>,
    /// The graph's value of a text field as this field last took it in, and what came since
    /// while it was being typed in (graph-edit spec 5.4, `graph_edit_ui`).
    seen: graph_edit_ui::FieldSeen,
    /// Part of the agent's system text (name, role, instructions): Codex and Agy read it on a new session.
    pub(super) in_prompt: bool,
}

pub struct GraphEditor {
    pub(super) graph: Graph,
    /// The backend graph revision this editor has taken in.
    pub(super) graph_rev: u64,
    /// Mirror of the active graph as the backend runs it.
    pub(super) runtime: AgentRuntime,
    /// What part of the canvas is shown, and how large.
    viewport: viewport::Viewport,
    /// This PC first, then the saved SSH machines.
    machines: Vec<machines_ui::MachineConn>,
    /// The machine whose graph is on screen (`backend()`, `store` and `store_index` are its).
    pub(super) active_machine: MachineId,
    /// Where `machines.json` lives.
    store_root: PathBuf,
    /// A graph to show as soon as its machine finishes connecting.
    pending_open: Option<machines_ui::PendingOpen>,
    /// Bumped on every navigation; a slow answer to an older one is dropped.
    pub(super) nav_gen: u64,
    /// What the canvas area shows (a graph, loading, empty, unavailable).
    view: machines_ui::ViewState,
    /// The last view that was not `Loading`.
    settled_view: Option<machines_ui::ViewState>,
    /// The graph of the machine on screen that didn't open, while the view says so.
    failed_graph: Option<String>,
    /// Graphs left with something unsent.
    left: crate::runtime::left::LeftGraphs,
    /// When closing the window was held back as something isn't saved: closing again closes it.
    close_warned: Option<std::time::Instant>,
    machine_dialog: Option<machine_dialog::MachineDialog>,
    remote_folder_picker: Option<remote_fs_modal::RemoteFolderPicker>,
    /// A remote folder picker to open at the next render (opening needs the window).
    folder_picker_request: Option<(MachineId, remote_fs_modal::FolderPurpose)>,
    /// The folder chosen on the first-run setup screen (on that machine) for its first graph.
    setup_dir: Option<(MachineId, String)>,
    /// When "can't edit now" was last said, so typing doesn't repeat it every keystroke.
    edit_block_noticed: Option<std::time::Instant>,
    /// A chat message is on its way to the backend.
    pub(super) sending_chat: bool,
    /// The window title last set (it names the machine on screen).
    window_title: String,
    /// Answers SSH questions (passwords, passphrases, codes, host keys) for every `ssh` we start.
    pub(super) askpass: Option<std::sync::Arc<crate::machines::AskpassServer>>,
    /// An SSH question to show at the next render, and the one on screen.
    askpass_next: Option<std::sync::Arc<crate::machines::AskpassRequest>>,
    askpass_dialog: Option<askpass_ui::AskpassDialog>,
    /// The remote backend card's daemon log.
    remote_log: Option<remote_backend_card::RemoteLogView>,
    phone: phone_card::PhoneUi,
    /// A remote machine whose daemon update waits for a second click (agents are running).
    pub(super) confirm_remote_update: Option<MachineId>,
    /// Wall clock at the last tick: a big jump means the PC slept.
    last_wall: std::time::SystemTime,
    last_mono: std::time::Instant,
    /// `remote_images::version` at the last redraw.
    seen_images: u64,
    /// A one-off SSH session in the drawer (key setup), shown instead of the machine's shell.
    /// Its badge, title and screen.
    pub(super) setup_terminal: Option<(&'static str, String, Entity<TerminalView>)>,
    /// The machine to connect once the key setup in `setup_terminal` is done.
    pub(super) setup_connect: Option<crate::machines::MachineCfg>,
    /// A saved machine waiting for its second delete click.
    pub(super) machine_confirm_delete: Option<MachineId>,
    pub(super) store: StoreClient,
    pub(super) store_index: StoreIndex,
    pub(super) active_graph_id: String,
    pub(super) active_seen_version: u64,
    /// Per-graph activity from the backend (`/api/graphs`), refreshed every ~2 s.
    pub(super) graph_status: HashMap<String, serde_json::Value>,
    /// Pan position per graph, so switching back keeps the view.
    viewports: HashMap<(MachineId, String), viewport::Viewport>,
    /// Fit the view on the next poll (first time a graph is shown).
    fit_pending: bool,
    pub(super) nav_open: bool,
    pub(super) renaming_graph: Option<(String, Entity<TextInput>, Subscription)>,
    /// The machine whose graph `renaming_graph` names.
    pub(super) renaming_machine: MachineId,
    pub(super) pending_delete: Option<canvas::PendingDelete>,
    pub(super) edge_ui: canvas::EdgeUi,
    pub(super) unread: nav::UnreadTracker,
    pub(super) shutting_down: bool,
    pub(super) selected: Option<u64>,
    /// Endpoints (ungrouped agents, groups) picked with a rubber band or shift-click; moved and deleted together.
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
    /// Open toolbar dropdown, if any.
    pub(super) toolbar_menu: Option<ToolbarMenu>,
    /// The navigator's right-click menu: the row it is for and where it opened.
    pub(super) nav_menu: Option<(nav::NavMenu, Point<Pixels>)>,
    /// The picture that is open large.
    image_view: Option<image_view::ImageView>,
    /// The touchpad pinch being followed, where it can land in this frame, and what the
    /// current event zooms (set in the capture phase, taken in the bubble phase).
    pinch: pinch::Pinch,
    pinch_targets: pinch::SharedTargets,
    pinch_now: Option<(pinch::PinchOwner, f32)>,
    /// The right-click menu of a message the user sent.
    message_menu: Option<message_menu::MessageMenu>,
    /// Overview help card unfolded.
    pub(super) help_open: bool,
    /// The dropdown list that is open, by key.
    pub(super) open_select: Option<String>,
    /// The popup a mouse-down outside just closed, so the same press on its button does not reopen it.
    pub(super) popup_dismissed: Option<(String, std::time::Instant)>,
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
    _chat_other_sub: Subscription,
    _chat_image_sub: Subscription,
    _chat_files_sub: Subscription,
    pub(super) pending_images: Vec<PathBuf>,
    /// Files (not pictures) to send with the composer's message (attachments spec).
    pub(super) pending_files: Vec<activity::PendingFile>,
    /// The chip whose file could not be copied or uploaded (drawn with a red border).
    pub(super) attach_failed: Option<PathBuf>,
    /// While a message's attachments go to a remote backend: which one of how many.
    pub(super) upload_progress: Option<(usize, usize)>,
    /// When this PC's attachments folder was last measured, and its bytes then.
    pub(super) attach_usage: std::cell::Cell<Option<(std::time::Instant, u64)>>,
    /// The message in the composer was sent before: where it goes, and the draft it replaced.
    rewrite: Option<Box<message_menu::Rewrite>>,
    /// Unsent text + images of the nodes/groups that aren't open right now, per (machine, graph id, id).
    pub(super) chat_drafts: HashMap<(MachineId, String, u64), activity::ChatDraft>,
    pub(super) last_log_len: usize,
    /// Follow-the-bottom / unseen-entry state of the activity log.
    pub(super) log_follow: activity::LogFollow,
    /// Log search, filters, team feed and timeline search/focus state.
    pub(super) act: activity::ActivityUi,
    pub(super) toasts: toast::ToastStack,
    /// Failures and answers out of sight, not looked at yet.
    attention: attention::Attention,
    /// What the screen sent to run agents on another CLI, and what came back.
    standin_ui: standin_ui::StandinUi,
    notify_settings: attention::NotifySettings,
    /// The daily look for a newer version (`update.json`).
    update_check: update_check::UpdateCheck,
    /// The 앱 업데이트 card: what it shows, and what it is doing.
    update: update_check::UpdateUi,
    /// The window has the keyboard focus (as of the last redraw).
    window_active: bool,
    /// Deferred node selection/retry waiting for an async graph/machine switch from a toast action.
    pub(super) pending_toast_nav: Option<(toast::NodeRef, bool)>,
    /// A graph-scoped budget action awaiting its exact backend/graph after navigation.
    pending_budget_action: Option<(toast::GraphRef, budget_ui::BudgetAction)>,
    /// Token/cost budget inputs of the overview.
    pub(super) budget: budget_ui::BudgetUi,
    /// Threshold observations, scoped by backend and graph, with quiet load/reset baselines.
    budget_alerts: budget_ui::BudgetAlerts,
    /// Installed-CLI check from the backend (fetched in the background).
    pub(super) health: Option<crate::runtime::health::HealthReport>,
    pub(super) health_loading: bool,
    /// "진단 복사" is reading the backend's log.
    diagnostics_loading: bool,
    /// Why the last check failed (shown in the health card), and when auto-retry may resume.
    pub(super) health_error: Option<String>,
    pub(super) health_retry_at: Option<std::time::Instant>,
    pub(super) health_focus: Option<Runtime>,
    /// Counts health requests: only the answer to the newest one is shown.
    health_asked: u64,
    /// The graph and its agents' runtimes when the shown health was asked: an agent whose runtime
    /// changed since doesn't take the defaults of the old one.
    health_runtimes: defaults_ui::AskedRuntimes,
    /// When an event last asked for health again, and of which backend (`backend_key`).
    defaults_asked: Option<(String, std::time::Instant)>,
    /// The settings on screen at the last redraw: opening them asks again.
    defaults_view: Option<defaults_ui::SettingsView>,
    /// An edit added an agent or changed a working folder: ask again at the next redraw.
    defaults_edit_pending: bool,
    /// An event that couldn't ask yet (3.7): the backend (`backend_key`) to ask once it may.
    defaults_ask_kept: Option<String>,
    /// Per dropdown: its keyboard focus and whether its text was cut short at the last paint.
    dropdowns: std::cell::RefCell<HashMap<String, sidebar::DropHandles>>,
    /// Where the focus goes back to when a dropdown closes.
    dropdown_focus: sidebar::FocusReturn<gpui::WeakFocusHandle>,
    dropdown_focus_lost: Option<Subscription>,
    /// The CLI whose install waits for a yes in the health card.
    cli_confirm: Option<Runtime>,
    cli_login: Option<cli_ui::CliLogin>,
    /// Machines where a login ended while another one was shown: checked again once they are.
    login_ended: HashSet<MachineId>,
    /// Model lookups awaiting a redraw, scoped to this window and runtime.
    model_waiting: std::cell::RefCell<sidebar::ModelListWaits>,
    /// Model catalogs and CLI health observations, isolated by machine and connection.
    model_lists: model_lists::ModelLists,
    pub(super) auth_noticed: HashSet<(String, u64, u32)>,
    /// Saved agent presets (`%APPDATA%i-graphpresets.json`).
    pub(super) presets: Vec<templates::Preset>,
    /// False when the preset file is unreadable and could not be backed up (saving is blocked).
    pub(super) presets_writable: bool,
    /// Shortcut sheet and command palette.
    pub(super) overlay: palette::Overlay,
    /// Undo/redo of canvas edits, per machine and graph.
    pub(super) histories: undo::Histories,
    /// The mirror's refused-push count last looked at (see `watch_graph_rejections`).
    graph_rejections_seen: u64,
    /// Agents' graph edits as this window knows them: toasts, undo buttons (`graph_edit_ui`).
    ge: graph_edit_ui::GeState,
    /// The graph when the current node/group drag started: the drag becomes one undo entry.
    drag_before: Option<Graph>,
    /// The open picker that adds an agent on the canvas (double-click, dropped connection).
    node_picker: Option<picker_cards::NewNodeSpot>,
    /// The last arrow-key move: the next one soon after joins its undo entry.
    nudge_run: Option<clip::NudgeRun>,
    /// A destructive sidebar action waiting for its second click.
    pub(super) confirm: Option<sidebar::Confirm>,
    pub(super) path: Option<PathBuf>,
    /// Last fetched account limits, of the machine they were read for.
    pub(super) account_quota: Option<QuotaView>,
    /// The machines whose account limits are being read now.
    pub(super) quota_loading: HashSet<MachineId>,
    /// Bottom-drawer shell per machine (an SSH session for remote ones), made on first use.
    pub(super) terminals: HashMap<MachineId, Entity<TerminalView>>,
    pub(super) terminal_open: bool,
    pub(super) terminal_height: f32,
    /// Whether the shell had exited at the last poll (to refresh the drawer header).
    terminal_exited_seen: bool,
    /// The settings tab shows this PC's access token in full.
    pub(super) show_local_token: bool,
    /// Backend settings (auto-resume, 동시 실행), fetched at startup and on a machine switch.
    pub(super) backend_settings: crate::daemon::Settings,
    /// Whether `backend_settings` are the shown backend's: until they are, nothing is saved, or the
    /// defaults would overwrite its settings.
    pub(super) backend_settings_read: bool,
    /// The inbox: questions, limits, errors and replies of every machine (docs/ask-user-spec.md 4).
    pub(super) inbox: inbox_ui::InboxUi,
}

/// The inbox's width and whether it covers the activity panel too. Before the canvas was first
/// painted its width is guessed from the window.
fn inbox_ui_width(canvas_w: f32, sidebar_w: f32, window_w: f32) -> (f32, bool) {
    let canvas_w = if canvas_w > 0. { canvas_w } else { (window_w - sidebar_w).max(0.) };
    crate::inbox::cards::panel_width(canvas_w, sidebar_w)
}

/// A machine the window opens on, already connected (`ai-graph --remote`).
pub struct RemoteStart {
    pub cfg: crate::machines::MachineCfg,
    pub backend: Backend,
    pub tunnel: std::sync::Arc<crate::remote::SshTunnel>,
    pub info: crate::machines::ConnectInfo,
}

/// What to show of a failed backend call: the backend's own words when it refused, without the
/// request and status code around them.
fn api_message(e: &anyhow::Error) -> String {
    crate::remote::plain_error(e)
}

/// What became of what the composer sent.
enum Sent {
    /// A waiting message's text changed.
    Edited,
    Message(crate::runtime::ChatReceipt),
    Steered(crate::runtime::SteerOutcome),
}

impl GraphEditor {
    /// `local` is this PC's backend; `remote`, if given, is the machine to show first.
    pub fn new(
        local: Backend,
        remote: Option<RemoteStart>,
        open_workspace: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_root = crate::store::Store::open_default().root().to_path_buf();
        let mut machines = vec![machines_ui::MachineConn::local(local.clone())];
        machines.extend(crate::machines::load_machines(&store_root).into_iter().map(machines_ui::MachineConn::remote));
        let mut active_machine = MachineId::Local;
        let mut save_machines = false;
        let backend = match remote {
            None => local,
            Some(r) => {
                let id =
                    match machines.iter().position(|m| !m.is_local() && m.cfg.id == r.cfg.id && !r.cfg.id.is_empty()) {
                        Some(i) => i,
                        None => {
                            // `--remote` to a machine not saved yet: remember it.
                            let existing: Vec<_> =
                                machines.iter().filter(|m| !m.is_local()).map(|m| m.cfg.clone()).collect();
                            let cfg = crate::machines::MachineCfg {
                                id: crate::machines::slug_for(&r.cfg.label, &existing),
                                ..r.cfg
                            };
                            machines.push(machines_ui::MachineConn::remote(cfg));
                            save_machines = true;
                            machines.len() - 1
                        }
                    };
                let m = &mut machines[id];
                m.accept(r.backend.clone(), r.tunnel, &r.info);
                active_machine = m.id.clone();
                r.backend
            }
        };
        let chat = cx.new(|cx| TextInput::new(cx, "", "메시지 보내기… (Shift+Enter 줄바꿈)").chat().takes_files());
        let chat_sub =
            cx.subscribe(&chat, |this: &mut Self, _, _: &Submit, cx| this.chat_key(steer_ui::ChatKey::Enter, cx));
        let chat_other_sub = cx.subscribe(&chat, |this: &mut Self, _, _: &SubmitOther, cx| {
            this.chat_key(steer_ui::ChatKey::Secondary, cx);
        });
        // Files copied in a file manager and pasted into the chat (attachments spec 5).
        let chat_files_sub = cx.subscribe(&chat, |this: &mut Self, _, files: &crate::text_input::PasteFiles, cx| {
            this.add_attachments(files.0.clone());
            cx.notify();
        });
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
            this.tell_attachments_fallback();
            cx.notify();
        });

        // Poll the mirrored runtime for updates and refresh open-request clocks.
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

        let store = backend.store();
        let mut notices: Vec<String> = Vec::new();
        // Nothing waits on the backend here (a remote one may be slow): the graph list, an
        // opened folder, a first graph and the settings all come in the background, then the
        // graph opens like any other. Until then nothing runs in this window.
        let store_index = StoreIndex::default();
        let runtime = AgentRuntime::inert();
        {
            let machine = active_machine.clone();
            cx.spawn(async move |this, cx| {
                this.update(cx, |this, cx| this.start_up(machine, open_workspace, cx)).ok();
            })
            .detach();
        }
        let active_graph_id = String::new();
        let (graph, graph_rev, unread) = (Graph::default(), 0, nav::UnreadTracker::default());
        let active_seen_version = runtime.version();
        let backend_settings = crate::daemon::Settings::default();

        let askpass = match crate::machines::AskpassServer::start() {
            Ok(s) => Some(std::sync::Arc::new(s)),
            Err(e) => {
                notices.push(format!("SSH 비밀번호 입력 창을 준비하지 못했어요 (키 인증만 쓸 수 있어요): {e:#}"));
                None
            }
        };
        let budget = budget_ui::BudgetUi::new(graph.limits, cx);
        let loaded_presets = templates::load_presets();
        notices.extend(loaded_presets.warning.clone());

        let notify_settings = attention::NotifySettings::load(&store_root);
        let update_check = update_check::UpdateCheck::load(&store_root);
        let inbox = inbox_ui::InboxUi::new(&store_root, cx);
        let mut editor = Self {
            graph,
            graph_rev,
            runtime,
            viewport: viewport::Viewport::default(),
            machines,
            active_machine,
            store_root,
            pending_open: None,
            nav_gen: 0,
            view: machines_ui::ViewState::Loading("그래프 여는 중…".into()),
            settled_view: None,
            failed_graph: None,
            left: Default::default(),
            close_warned: None,
            machine_dialog: None,
            remote_folder_picker: None,
            folder_picker_request: None,
            setup_dir: None,
            edit_block_noticed: None,
            sending_chat: false,
            window_title: String::new(),
            askpass,
            askpass_next: None,
            askpass_dialog: None,
            remote_log: None,
            phone: phone_card::PhoneUi::default(),
            confirm_remote_update: None,
            last_wall: std::time::SystemTime::now(),
            last_mono: std::time::Instant::now(),
            seen_images: 0,
            setup_terminal: None,
            setup_connect: None,
            machine_confirm_delete: None,
            store,
            store_index,
            active_graph_id,
            active_seen_version,
            graph_status: HashMap::new(),
            viewports: HashMap::new(),
            fit_pending: true,
            nav_open: true,
            renaming_graph: None,
            renaming_machine: MachineId::Local,
            pending_delete: None,
            edge_ui: canvas::EdgeUi::default(),
            unread,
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
            toolbar_menu: None,
            nav_menu: None,
            image_view: None,
            pinch: pinch::Pinch::default(),
            pinch_targets: Rc::default(),
            pinch_now: None,
            message_menu: None,
            rewrite: None,
            help_open: false,
            open_select: None,
            popup_dismissed: None,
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
            _chat_other_sub: chat_other_sub,
            _chat_image_sub: chat_image_sub,
            _chat_files_sub: chat_files_sub,
            pending_images: Vec::new(),
            pending_files: Vec::new(),
            attach_failed: None,
            upload_progress: None,
            attach_usage: std::cell::Cell::new(None),
            chat_drafts: HashMap::new(),
            last_log_len: 0,
            log_follow: activity::LogFollow::default(),
            act: activity::ActivityUi::new(cx),
            confirm: None,
            budget,
            budget_alerts: budget_ui::BudgetAlerts::default(),
            health: None,
            health_loading: false,
            diagnostics_loading: false,
            health_error: None,
            health_retry_at: None,
            health_focus: None,
            health_asked: 0,
            health_runtimes: Default::default(),
            defaults_asked: None,
            defaults_view: None,
            defaults_edit_pending: false,
            defaults_ask_kept: None,
            dropdowns: Default::default(),
            dropdown_focus: Default::default(),
            dropdown_focus_lost: None,
            cli_confirm: None,
            cli_login: None,
            login_ended: HashSet::new(),
            model_waiting: Default::default(),
            model_lists: Default::default(),
            auth_noticed: HashSet::new(),
            presets: loaded_presets.presets,
            presets_writable: loaded_presets.writable,
            overlay: palette::Overlay::new(cx),
            histories: undo::Histories::default(),
            graph_rejections_seen: 0,
            ge: graph_edit_ui::GeState::default(),
            drag_before: None,
            node_picker: None,
            nudge_run: None,
            toasts: {
                let mut t = toast::ToastStack::default();
                for n in &notices {
                    t.push(n.clone(), toast::fallback_severity(n), std::time::Instant::now());
                }
                t
            },
            attention: attention::Attention::default(),
            standin_ui: standin_ui::StandinUi::default(),
            notify_settings,
            update_check,
            update: update_check::UpdateUi::new(),
            window_active: true,
            pending_toast_nav: None,
            pending_budget_action: None,
            path: None,
            account_quota: None,
            quota_loading: HashSet::new(),
            terminals: HashMap::new(),
            terminal_open: false,
            terminal_height: TERMINAL_DEFAULT_H,
            terminal_exited_seen: false,
            show_local_token: false,
            backend_settings,
            backend_settings_read: false,
            inbox,
        };
        if save_machines {
            editor.save_machine_cfgs();
        }
        // A preview: the card as it is in a narrow side panel.
        if phone_card::preview().is_some() {
            editor.overview_tab = OverviewTab::Settings;
            editor.sidebar_width = 380.;
            editor.nav_open = false;
        }
        editor
    }

    fn poll_runtimes(&mut self, ticks: u32, cx: &mut Context<Self>) {
        self.poll_phone(cx);
        // A graph shown for the first time is fitted once the canvas has been laid out.
        if self.fit_pending && ticks > 2 {
            self.fit_pending = false;
            self.fit_view(cx);
        }
        let mut changed = self.toasts.expire(std::time::Instant::now());
        // A message's second of grace is over: it shows as waiting now, with nothing else changed
        // (pending-messages spec 3, 8.5).
        changed |= self.act.waiting_grace.borrow_mut().ripen(std::time::Instant::now());
        changed |= self.clear_watched_attention();

        let active_v = self.runtime.version();
        if active_v != self.active_seen_version {
            self.active_seen_version = active_v;
            self.pull_runtime_graph(cx);
            self.watch_graph_rejections();
            self.watch_graph_edits();
            self.watch_budget();
            self.watch_auth_failures();
            {
                let s = self.runtime.lock();
                self.unread.observe_active(&self.active_graph_id, self.selected, &self.graph, &s);
            }
            changed = true;
        }

        let terminal_exited = self.terminals.get(&self.active_machine).is_some_and(|t| t.read(cx).exited());
        if terminal_exited != self.terminal_exited_seen {
            self.terminal_exited_seen = terminal_exited;
            changed = true;
        }

        if !changed && ticks.is_multiple_of(12) {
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

        self.watch_cli_login(cx);
        self.poll_models(cx);
        if ticks == 1 || (ticks.is_multiple_of(25) && self.health_due(std::time::Instant::now())) {
            self.refresh_health(cx);
        }
        if ticks.is_multiple_of(12) {
            self.ask_kept_defaults(cx);
        }

        changed |= self.tick_update(ticks, cx);
        if ticks == 1 {
            self.connect_saved_machines(cx);
        }
        if self.sync_connect_steps() || self.poll_askpass() {
            changed = true;
        }
        // A remote chat image finished downloading.
        let images = remote_images::version();
        if images != self.seen_images {
            self.seen_images = images;
            changed = true;
        }
        // Ticks come every 80 ms; a gap of 10 s means the PC slept (or the window was frozen).
        // The wall clock catches sleep where the monotonic clock pauses (Linux, macOS), the
        // monotonic one where it keeps counting (Windows). Either way: reconnect right away.
        let (wall, mono) = (std::time::SystemTime::now(), std::time::Instant::now());
        let gap = Duration::from_secs(10);
        let slept =
            wall.duration_since(self.last_wall).is_ok_and(|d| d > gap) || mono.duration_since(self.last_mono) > gap;
        self.last_wall = wall;
        self.last_mono = mono;
        if slept {
            self.on_wake(cx);
            changed = true;
        }
        // The disconnect banner counts down to the next retry.
        if ticks.is_multiple_of(12)
            && self.machine(&self.active_machine).is_some_and(|m| m.reconnect.retry_at.is_some())
        {
            changed = true;
        }
        if ticks.is_multiple_of(25) {
            self.poll_machines(cx);
        }

        if changed {
            cx.notify();
        }
    }

    /// The backend saves continuously; this only reports whether it is reachable.
    pub(super) fn save_active_to_store(&mut self) -> bool {
        match self.runtime.binding() {
            Some(b) if !b.is_connected() => {
                self.notice("백엔드에 연결되어 있지 않아 저장 상태를 확인할 수 없어요.");
                false
            }
            _ => true,
        }
    }

    /// The window is closing: stop following the backend. Agents keep running there.
    pub fn save_and_stop_all(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.runtime.shutdown();
        // Waiting SSH questions are cancelled so their `ssh` processes end.
        if let Some(a) = &self.askpass {
            a.stop();
        }
        for m in &mut self.machines {
            m.cancel_connect();
        }
        // The SSH tunnels go with the window; the remote backends keep running.
        for m in &mut self.machines {
            if let Some(t) = m.tunnel.take() {
                t.stop();
            }
        }
    }

    fn reset_view_state(&mut self) {
        self.act.clear_older();
        self.confirm = None;
        self.drag = Drag::None;
        self.image_view = None;
        self.message_menu = None;
        self.node_picker = None;
        self.pending_delete = None;
        self.edge_ui = canvas::EdgeUi::default();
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
        self.store_index.graph(&self.active_graph_id).map(|m| m.name.clone()).unwrap_or_else(|| "그래프".to_string())
    }

    pub(super) fn toggle_nav(&mut self, _: &ToggleNav, _: &mut Window, cx: &mut Context<Self>) {
        self.nav_open = !self.nav_open;
        self.nav_menu = None;
        cx.notify();
    }

    /// Shows `target_id` of the machine on screen. The previous graph keeps running in the backend.
    pub(super) fn switch_graph(&mut self, target_id: String, cx: &mut Context<Self>) {
        self.open_graph(self.active_machine.clone(), Some(target_id), cx);
    }

    /// The drawer's next shell starts in the graph's workspace (this PC's directly, an SSH one
    /// with a `cd` there).
    fn follow_workspace_in_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.terminals.get(&self.active_machine) else { return };
        if self.active_machine == MachineId::Local {
            let ws = workspace_dir(&self.graph);
            t.update(cx, |t, _| t.set_cwd(ws));
        } else {
            let ws = Some(self.graph.workspace.trim().to_string()).filter(|w| !w.is_empty());
            t.update(cx, |t, _| t.set_ssh_initial_dir(ws));
        }
    }

    /// Restored work after a backend restart: run it.
    pub(super) fn continue_paused(&mut self, cx: &mut Context<Self>) {
        self.runtime.continue_paused();
        self.notice("멈췄던 작업을 이어서 진행해요.");
        cx.notify();
    }

    /// Restored work after a backend restart: drop it.
    pub(super) fn discard_paused(&mut self, cx: &mut Context<Self>) {
        self.runtime.discard_paused();
        self.notice("멈췄던 작업을 버렸어요.");
        cx.notify();
    }

    pub(super) fn set_auto_resume(&mut self, on: bool, cx: &mut Context<Self>) {
        let mut s = self.backend_settings.clone();
        s.auto_resume = on;
        self.save_backend_settings(s, cx);
    }

    /// The backend card's 동시 실행 for `runtime` (`max_running`, every graph of the backend).
    pub(super) fn set_max_running(&mut self, runtime: Runtime, limit: Option<u32>, cx: &mut Context<Self>) {
        let mut s = self.backend_settings.clone();
        s.max_running.set(runtime, limit);
        self.save_backend_settings(s, cx);
    }

    /// Sends the shown backend's settings. The card shows them at once, so a second press builds
    /// on the first; a failure reads the backend's again. Not before they were read.
    fn save_backend_settings(&mut self, s: crate::daemon::Settings, cx: &mut Context<Self>) {
        let Some(backend) = self.backend().cloned() else { return };
        if !self.backend_settings_read {
            self.notice("백엔드 설정을 아직 읽지 못했어요. 잠시 뒤 다시 해 주세요.");
            self.refresh_backend_settings(cx);
            return;
        }
        self.backend_settings = s.clone();
        let machine = self.active_machine.clone();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.set_settings(&s) }).await;
            this.update(cx, |this, cx| {
                if let Err(e) = got {
                    this.notice(format!("설정 저장 실패: {}", crate::remote::plain_error(&e)));
                    if this.active_machine == machine {
                        this.refresh_backend_settings(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Stops the backend itself (saving first). Unfinished work is kept for a later resume.
    /// This PC's: the window closes too, since it has nothing left to show. A remote one's: the
    /// window goes back to this PC.
    pub(super) fn shutdown_backend(&mut self, cx: &mut Context<Self>) {
        let Some(backend) = self.backend().cloned() else { return };
        let machine = self.active_machine.clone();
        // This PC's closes the window: not while the app is being swapped.
        if machine == MachineId::Local && !self.may_close_now(cx) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.shutdown() }).await;
            this.update(cx, |this, cx| match got {
                Ok(()) if machine != MachineId::Local => {
                    this.disconnect_machine(machine, cx);
                    this.notice("원격 백엔드를 종료했어요.");
                }
                Ok(()) => {
                    this.save_and_stop_all();
                    cx.quit();
                }
                Err(e) => {
                    this.notice_error(format!("백엔드를 종료하지 못했어요: {}", api_message(&e)));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn create_empty_graph_in_workspace(&mut self, workspace: String, cx: &mut Context<Self>) {
        self.create_graph_in_workspace(workspace, None, cx);
    }

    /// Makes a new graph in `workspace` on the machine on screen, filled from `template` (an
    /// index into `TEMPLATES`) if given.
    pub(super) fn create_graph_in_workspace(
        &mut self,
        workspace: String,
        template: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let starter = template.map_or(picker_cards::Starter::Empty, |i| picker_cards::Starter::Template(i, Vec::new()));
        self.create_graph_with(self.active_machine.clone(), workspace, starter, cx);
    }

    /// A new empty graph in `workspace` on `machine` (shown once it exists).
    pub(super) fn create_graph_on(&mut self, machine: MachineId, workspace: String, cx: &mut Context<Self>) {
        self.create_graph_with(machine, workspace, picker_cards::Starter::Empty, cx);
    }

    fn create_graph_with(
        &mut self,
        machine: MachineId,
        workspace: String,
        starter: picker_cards::Starter,
        cx: &mut Context<Self>,
    ) {
        let mut graph = Graph { default_models: load_app_defaults(), ..Default::default() };
        let mut name = "";
        match &starter {
            picker_cards::Starter::Empty => {}
            picker_cards::Starter::Template(i, swaps) => {
                if let Some(t) = templates::TEMPLATES.get(*i) {
                    templates::apply_with_swaps(t, &mut graph, swaps);
                    name = t.name;
                }
            }
            picker_cards::Starter::Agent(rt) => {
                graph.add_agent(*rt, 0.0, 0.0);
            }
        }
        let name = name.to_string();
        let from_template = !name.is_empty();
        let target = machine.clone();
        self.store_op(
            machine,
            move |s, i| {
                let ws = s.ensure_workspace(i, &workspace);
                if i.workspace(&ws).is_some_and(|w| w.collapsed) {
                    s.toggle_workspace_collapsed(i, &ws)?;
                }
                graph.workspace = ws.clone();
                let project = Project { graph, ..Default::default() };
                s.create_graph(i, &ws, &name, &project)
            },
            move |this, got, cx| match got {
                Ok(meta) => {
                    this.notice(if from_template {
                        format!("템플릿으로 새 그래프 '{}'을(를) 만들었어요.", meta.name)
                    } else {
                        format!("새 그래프 '{}'을(를) 만들었어요. 위에서 에이전트를 추가하세요.", meta.name)
                    });
                    this.open_graph(target, Some(meta.id), cx);
                }
                Err(e) => this.notice(format!("새 그래프 생성 실패: {}", crate::remote::plain_error(&e))),
            },
            cx,
        );
    }

    /// Adds a folder as a workspace: graphs saved in its `.ai-graph/` come back automatically,
    /// and the most recent one is shown (a new empty graph if it has none). A remote machine's
    /// folder is picked on that machine.
    pub(super) fn add_workspace_folder(&mut self, machine: MachineId, cx: &mut Context<Self>) {
        if machine != MachineId::Local {
            self.folder_picker_request = Some((machine, remote_fs_modal::FolderPurpose::AddWorkspace));
            cx.notify();
            return;
        }
        let rx =
            cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let path = path.display().to_string();
            this.update(cx, |this, cx| this.open_workspace(MachineId::Local, path, cx)).ok();
        })
        .detach();
    }

    /// A folder of `machine` chosen in the folder picker.
    fn apply_picked_folder(
        &mut self,
        machine: MachineId,
        purpose: remote_fs_modal::FolderPurpose,
        path: String,
        cx: &mut Context<Self>,
    ) {
        match purpose {
            remote_fs_modal::FolderPurpose::AddWorkspace => self.open_workspace(machine, path, cx),
            remote_fs_modal::FolderPurpose::SetupFolder => {
                self.setup_dir = Some((machine, path));
                cx.notify();
            }
            remote_fs_modal::FolderPurpose::GraphWorkspace => self.set_graph_workspace(path, cx),
            remote_fs_modal::FolderPurpose::NodeWorkdir(id) => {
                if self.guard_edit(cx) {
                    if let Some(n) = self.graph.node_mut(id) {
                        n.workdir = path;
                    }
                    self.sync();
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn open_workspace(&mut self, machine: MachineId, path: String, cx: &mut Context<Self>) {
        let target = machine.clone();
        self.store_op(
            machine,
            {
                let path = path.clone();
                move |s, i| {
                    let before: HashSet<String> = i.graphs.iter().map(|g| g.id.clone()).collect();
                    let id = s.open_workspace(i, &path)?;
                    let imported = i.graphs.iter().filter(|g| !before.contains(&g.id)).count();
                    Ok((id, imported))
                }
            },
            move |this, got, cx| match got {
                Ok((id, imported)) => {
                    this.notice(if imported > 0 {
                        format!("워크스페이스를 열고 그래프 {imported}개를 불러왔어요: {path}")
                    } else {
                        format!("워크스페이스를 열었어요: {path}")
                    });
                    this.open_graph(target, Some(id), cx);
                }
                Err(e) => this.notice(format!("워크스페이스를 열지 못했어요: {}", crate::remote::plain_error(&e))),
            },
            cx,
        );
    }

    pub(super) fn toggle_workspace_collapsed(&mut self, machine: MachineId, workspace: String, cx: &mut Context<Self>) {
        // Fold right away; the backend's answer confirms it.
        let index = if machine == self.active_machine {
            Some(&mut self.store_index)
        } else {
            self.machine_mut(&machine).map(|m| &mut m.index)
        };
        if let Some(w) = index.and_then(|i| i.workspaces.iter_mut().find(|w| w.path == workspace)) {
            w.collapsed = !w.collapsed;
        }
        cx.notify();
        self.store_op(
            machine,
            move |s, i| s.toggle_workspace_collapsed(i, &workspace),
            |this, got, _| {
                if let Err(e) = got {
                    this.notice(format!("워크스페이스 토글 실패: {}", crate::remote::plain_error(&e)));
                }
            },
            cx,
        );
    }

    pub(super) fn remove_workspace(&mut self, machine: MachineId, workspace: String, cx: &mut Context<Self>) {
        self.store_op(
            machine,
            move |s, i| s.remove_workspace(i, &workspace),
            |this, got, _| match got {
                Ok(()) => this.notice("빈 워크스페이스를 제거했어요."),
                Err(e) => this.notice_error(crate::remote::plain_error(&e)),
            },
            cx,
        );
    }

    /// Deletes a graph of any machine (the backend stops its agents and removes its file). If it
    /// was on screen, another graph of that machine is shown, or the empty view.
    pub(super) fn delete_graph_on(&mut self, machine: MachineId, id: String, cx: &mut Context<Self>) {
        if self.renaming_graph.as_ref().is_some_and(|(rid, _, _)| rid == &id) && self.renaming_machine == machine {
            self.renaming_graph = None;
        }
        let target = machine.clone();
        let deleted = id.clone();
        self.store_op(
            machine,
            move |s, i| s.delete_graph(i, &id),
            move |this, got, cx| {
                if let Err(e) = got {
                    this.notice(format!("그래프 삭제 실패: {}", crate::remote::plain_error(&e)));
                    return;
                }
                this.left.forget_graph(&target, &deleted);
                if target == this.active_machine {
                    this.graph_status.remove(&deleted);
                    this.unread.remove_graph(&deleted);
                } else if let Some(m) = this.machine_mut(&target) {
                    m.status.remove(&deleted);
                    m.unread.remove_graph(&deleted);
                    if m.last_graph.as_deref() == Some(deleted.as_str()) {
                        m.last_graph = None;
                    }
                }
                this.notice("그래프를 삭제했어요.");
                if target == this.active_machine && deleted == this.active_graph_id {
                    this.active_graph_id.clear();
                    this.open_graph(target, None, cx);
                }
            },
            cx,
        );
    }

    pub(super) fn start_rename(&mut self, machine: MachineId, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let index = if machine == self.active_machine {
            &self.store_index
        } else {
            match self.machine(&machine) {
                Some(m) => &m.index,
                None => return,
            }
        };
        let Some(meta) = index.graph(&id) else { return };
        let current = meta.name.clone();
        self.renaming_machine = machine;
        let input = cx.new(|cx| {
            let mut t = TextInput::new(cx, "", "그래프 이름").bare();
            t.set_text(current, cx);
            t
        });
        let sub = cx.subscribe_in(&input, window, |this: &mut Self, _, _: &Submit, window, cx| {
            this.commit_rename(window, cx);
        });
        window.focus(&input.focus_handle(cx), cx);
        self.renaming_graph = Some((id, input, sub));
        cx.notify();
    }

    /// Sends the new name; the field stays open (with the text) until the backend agrees.
    pub(super) fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, input, _)) = self.renaming_graph.as_ref() else { return };
        let id = id.clone();
        let new_name = input.read(cx).text().trim().to_string();
        if new_name.is_empty() {
            self.notice("그래프 이름이 비어 있어요.");
            cx.notify();
            return;
        }
        window.focus(&self.focus, cx);
        let machine = self.renaming_machine.clone();
        let renamed = id.clone();
        self.store_op(
            machine,
            move |s, i| s.rename_graph(i, &id, &new_name),
            move |this, got, _| match got {
                Ok(()) => {
                    if this.renaming_graph.as_ref().is_some_and(|(rid, _, _)| *rid == renamed) {
                        this.renaming_graph = None;
                    }
                }
                Err(e) => this.notice(format!("이름 변경 실패: {}", crate::remote::plain_error(&e))),
            },
            cx,
        );
    }

    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming_graph.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Re-reads the account limits of the machine on screen, on a background thread. A remote
    /// machine's backend reads its own accounts (`GET /api/quota`); for this PC, or a remote
    /// backend too old for that, Codex limits come from its session files here and `agy usage`
    /// is asked here. Neither calls a model, so checking costs no quota.
    pub(super) fn refresh_quota(&mut self, cx: &mut Context<Self>) {
        let machine = self.active_machine.clone();
        if !self.quota_loading.insert(machine.clone()) {
            return;
        }
        cx.notify();
        let backend = self.backend().cloned();
        let remote = machine != MachineId::Local;
        cx.spawn(async move |this, cx| {
            let (view, claude) = cx
                .background_executor()
                .spawn(async move {
                    // It asks the CLIs now: slower than other calls.
                    let asked = remote.then(|| match backend.as_ref() {
                        Some(b) => {
                            b.client.clone().with_timeout(Duration::from_secs(40)).call("GET", "/api/quota", None)
                        }
                        None => Err(anyhow::anyhow!("연결되어 있지 않아요")),
                    });
                    // This PC's own Claude reading, or an older remote backend's.
                    let claude = backend
                        .filter(|_| !remote || quota_endpoint_missing(&asked))
                        .and_then(|b| b.client.call("GET", "/api/quota/claude", None).ok())
                        .and_then(|v| serde_json::from_value::<Option<crate::quota::AccountQuota>>(v).ok())
                        .flatten();
                    let view = quota_view(machine, remote, asked, crate::quota::read_snapshot);
                    (view, claude)
                })
                .await;
            this.update(cx, |this, cx| {
                if claude.is_some() {
                    crate::quota::set_claude_quota_cache(claude);
                }
                this.quota_loading.remove(&view.machine);
                // Another machine's answer doesn't replace what the machine on screen shows.
                let shown_here = this.shown_quota().is_some();
                if view.machine == this.active_machine || !shown_here {
                    this.account_quota = Some(view);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The account limits of the machine on screen are being read now.
    pub(super) fn quota_loading_here(&self) -> bool {
        self.quota_loading.contains(&self.active_machine)
    }

    /// The account limits read for the machine on screen, if any.
    pub(super) fn shown_quota(&self) -> Option<&QuotaView> {
        self.account_quota.as_ref().filter(|q| q.machine == self.active_machine)
    }

    /// Claude's account on the machine on screen: as its backend's last poll told, else (an older
    /// backend, or none known yet) as the account check read it.
    pub(super) fn shown_claude_quota(&self) -> Option<crate::quota::QuotaInfo> {
        let polled = self.machine(&self.active_machine).and_then(|m| m.claude_quota.clone());
        claude_shown(polled, self.shown_quota())
    }

    /// Shows a message: severity falls back to keyword classification (`looks_like_error`).
    pub(super) fn notice(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        let severity = toast::fallback_severity(&msg);
        self.toasts.push(msg, severity, std::time::Instant::now());
    }

    /// Shows a toast with an explicit severity.
    #[allow(dead_code)] // Used by O4/V2/R3 callers.
    pub(super) fn notice_with(&mut self, severity: toast::Severity, msg: impl Into<String>) {
        self.toasts.push(msg, severity, std::time::Instant::now());
    }

    /// Shows a warning toast (amber style, auto-expires).
    #[allow(dead_code)] // Used by O4/V2/R3 callers.
    pub(super) fn notice_warn(&mut self, msg: impl Into<String>) {
        self.toasts.push(msg, toast::Severity::Warn, std::time::Instant::now());
    }

    /// A message that stays until dismissed.
    pub(super) fn notice_error(&mut self, msg: impl Into<String>) {
        self.toasts.push(msg, toast::Severity::Error, std::time::Instant::now());
    }

    /// An error toast with collapsible raw error details ("자세히").
    #[allow(dead_code)] // Used by O4/V2/O2 callers.
    pub(super) fn notice_error_details(&mut self, msg: impl Into<String>, details: impl Into<String>) {
        self.toasts.push_spec(
            toast::ToastSpec::new(toast::Severity::Error, msg).with_details(details),
            std::time::Instant::now(),
        );
    }

    /// Shows a keyed toast: updates in place if a toast with the same `key` is already visible.
    #[allow(dead_code)] // Used by O4/V2/R3 callers.
    pub(super) fn notice_keyed(&mut self, key: impl Into<String>, severity: toast::Severity, msg: impl Into<String>) {
        self.toasts.push_spec(toast::ToastSpec::new(severity, msg).with_key(key), std::time::Instant::now());
    }

    /// Pushes a fully specified toast (severity, optional key, details, and action).
    #[allow(dead_code)] // Used by O4/V2/R3 callers.
    pub(super) fn notice_spec(&mut self, spec: toast::ToastSpec) {
        self.toasts.push_spec(spec, std::time::Instant::now());
    }

    /// Like `notice`, with a button (for example "되돌리기").
    pub(super) fn notice_action(&mut self, msg: impl Into<String>, label: &str, action: toast::ToastAction) {
        self.toasts.push_with(msg, toast::Severity::Info, Some((label.to_string(), action)), std::time::Instant::now());
    }

    /// A toast button was clicked.
    pub(super) fn run_toast_action(&mut self, id: u64, action: &toast::ToastAction, cx: &mut Context<Self>) {
        self.toasts.dismiss(id);
        match action {
            toast::ToastAction::DisconnectPhone(card, id) => {
                self.phone_command(*card, phone_card::Command::Disconnect(id.clone()), cx)
            }
            toast::ToastAction::Undo(entry) => self.undo_entry(*entry, cx),
            toast::ToastAction::Copy(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                self.notice_with(toast::Severity::Info, "클립보드에 복사했어요.");
            }
            toast::ToastAction::OpenUrl(url) => {
                self.open_web_link(url, false, cx);
            }
            toast::ToastAction::OpenUrlConfirmed(url) => self.open_web_link(url, true, cx),
            toast::ToastAction::OpenHealth(rt, backend) if *backend == self.backend_key() => {
                self.open_health(*rt, cx);
                // The last check may be from before the login ran out.
                self.recheck_health_now(cx);
            }
            toast::ToastAction::OpenHealth(..) => self.notice_with(
                toast::Severity::Warn,
                "다른 컴퓨터의 CLI예요. 그 컴퓨터를 연 다음 실행 환경 점검에서 로그인해 주세요.",
            ),
            toast::ToastAction::Open(node_ref) => self.open_or_retry_node_ref(node_ref.clone(), false, cx),
            toast::ToastAction::OpenQuestion(node_ref) => self.open_question(node_ref, cx),
            toast::ToastAction::Retry(node_ref) => self.open_or_retry_node_ref(node_ref.clone(), true, cx),
            toast::ToastAction::OpenBudget(graph) => {
                self.run_budget_action(graph.clone(), budget_ui::BudgetAction::Open, cx)
            }
            toast::ToastAction::ResetUsage(graph) => {
                self.run_budget_action(graph.clone(), budget_ui::BudgetAction::Reset, cx)
            }
            toast::ToastAction::UndoGraphEdit(graph, edit) => self.undo_graph_edit_from_toast(graph, *edit, cx),
            toast::ToastAction::ShowGraphEdit(node, edit) => self.show_graph_edit(node, *edit, cx),
            // The progress shows on the card only (2.4): it is opened.
            toast::ToastAction::StartUpdate => {
                self.open_update_card(cx);
                self.start_update(cx);
            }
            toast::ToastAction::RestartToUpdate => self.restart_to_update(cx),
            toast::ToastAction::OpenUpdateCard => self.open_update_card(cx),
        }
        cx.notify();
    }

    fn machine_for_backend_key(&self, backend_key: &str) -> Option<MachineId> {
        if backend_key.is_empty() || backend_key == self.backend_key() {
            return Some(self.active_machine.clone());
        }
        self.machines.iter().find_map(|m| (backend_key_of(m.backend.as_ref()?) == backend_key).then(|| m.id.clone()))
    }

    fn open_or_retry_node_ref(&mut self, target: toast::NodeRef, retry: bool, cx: &mut Context<Self>) {
        let Some(machine) = self.machine_for_backend_key(&target.backend_key) else {
            self.notice_with(toast::Severity::Warn, "대상 백엔드가 연결되어 있지 않아요.");
            return;
        };
        let same_graph = target.graph_id.is_empty() || target.graph_id == self.active_graph_id;
        if machine == self.active_machine && same_graph && self.view == machines_ui::ViewState::Ready {
            self.apply_node_ref_action(target.node_id, retry, cx);
            return;
        }
        let graph = (!target.graph_id.is_empty()).then(|| target.graph_id.clone());
        self.pending_toast_nav = Some((target, retry));
        self.open_graph(machine, graph, cx);
    }

    /// Finishes a toast `Open`/`Retry` action once `open_graph` commits the target graph.
    pub(super) fn complete_pending_toast_nav(&mut self, cx: &mut Context<Self>) {
        let Some((target, retry)) = self.pending_toast_nav.take() else { return };
        let graph_matches = target.graph_id.is_empty() || target.graph_id == self.active_graph_id;
        let backend_matches = target.backend_key.is_empty() || target.backend_key == self.backend_key();
        if graph_matches && backend_matches {
            self.apply_node_ref_action(target.node_id, retry, cx);
            // `이어서 요청하기` from the inbox: the chat box of the agent it opened.
            if self.inbox.chat_after_open.take().is_some() {
                self.tab = Tab::Activity;
                self.overlay.pending_focus = Some(palette::FocusTarget::Chat);
            }
        }
    }

    fn apply_node_ref_action(&mut self, node_id: u64, retry: bool, cx: &mut Context<Self>) {
        if self.graph.node(node_id).is_none() {
            self.notice_with(toast::Severity::Warn, "해당 노드를 찾을 수 없어요 (삭제되었을 수 있어요).");
            return;
        }
        self.select(Some(node_id), cx);
        if retry {
            let rid = {
                let s = self.runtime.lock();
                crate::runtime::retryable_request(node_id, s.requests.values()).map(|(id, _)| id)
            };
            match rid {
                Some(rid) => self.retry_request(rid, cx),
                None => self.notice_with(toast::Severity::Info, "다시 시도할 실패 요청이 없어요."),
            }
        }
    }

    pub(super) fn copy_text(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_key = Some(key);
        cx.notify();
    }

    /// Sends the editor's graph to the backend. While nothing editable is on screen (loading,
    /// or the machine is unreachable) the edit is undone instead of being kept only here and
    /// lost on reconnect. Returns whether the edit went out.
    pub(super) fn sync(&mut self) -> bool {
        if !self.can_edit() {
            self.graph = self.runtime.editor_graph().0;
            let now = std::time::Instant::now();
            if self.edit_block_noticed.is_none_or(|t| now.duration_since(t) > Duration::from_secs(4)) {
                self.edit_block_noticed = Some(now);
                self.notice("지금은 편집할 수 없어요. 연결이 돌아오거나 그래프가 열리면 다시 시도하세요.");
            }
            return false;
        }
        let asks = defaults_ui::edit_asks_defaults(&self.runtime.lock().graph, &self.graph);
        self.runtime.sync_editor(&mut self.graph, &mut self.graph_rev);
        self.runtime.fill_id_pool(&mut self.graph);
        // Asked once this edit is out (3.7).
        self.defaults_edit_pending |= asks;
        true
    }

    /// Takes in agents the runtime created or archived on its own.
    pub(super) fn pull_runtime_graph(&mut self, cx: &mut Context<Self>) {
        // While dragging, local positions are newer than the backend's: take changes after.
        if !matches!(self.drag, Drag::None) {
            return;
        }
        let from = self.graph_rev;
        if let Some(g) = self.runtime.take_graph_update(&mut self.graph_rev) {
            // The backend's graph is the truth (it already merged our last edit).
            let before = std::mem::replace(&mut self.graph, g);
            self.runtime.fill_id_pool(&mut self.graph);
            // Agents added by `edit_graph` get that edit's own toast (`watch_graph_edits`), also
            // when it showed while this graph waited (a drag) or before this graph had them.
            if self.new_agents_not_edits(&before, from) > 0 {
                self.notice("에이전트가 새 에이전트를 만들었어요");
            }
            if self.selected.is_some_and(|id| self.graph.node(id).is_none() && self.graph.group(id).is_none()) {
                self.select(None, cx);
            }
        }
    }

    pub(super) fn select(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        if let Some(sel) = id {
            self.multi.clear();
            self.edge_ui.selected = None;
            self.unread.clear_opened(&self.active_graph_id, sel, &self.graph);
            // Its replies in the inbox are read: the chat that shows them is open (4.5).
            self.inbox_agent_opened(sel, cx);
        }
        if self.selected == id {
            return;
        }
        if self.pending_delete.as_ref().is_some_and(canvas::PendingDelete::on_canvas) {
            self.pending_delete = None;
        }
        self.stash_chat_draft(cx);
        self.act.clear_older();
        self.selected = id;
        self.confirm = None;
        // The team tab belongs to groups only.
        if self.tab == Tab::Team && id.is_some_and(|i| self.graph.group(i).is_none()) {
            self.tab = Tab::Activity;
        }
        self.restore_chat_draft(cx);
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
                (
                    Field::GroupName,
                    "그룹 이름",
                    "밖에서 이 이름으로 보내면 리더가 받아요",
                    g.name.clone(),
                    false,
                    "team",
                ),
                (
                    Field::GroupDescription,
                    "역할",
                    "연결된 에이전트에게 보여지는 설명",
                    g.description.clone(),
                    true,
                    "이 그룹이 하는 일",
                ),
                (
                    Field::GroupMaxTurns,
                    "그룹 턴 상한",
                    "멤버 전체가 사용자 메시지 하나당 쓸 수 있는 턴",
                    limits_ui::turn_field_value(g.max_turns, g.turns_restore_value()).to_string(),
                    false,
                    "60",
                ),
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
            self.add_field_editors(g.id, specs, cx);
            return;
        }
        let Some(node) = self.selected.and_then(|id| self.graph.node(id)).cloned() else { return };
        let specs: Vec<(Field, &'static str, &'static str, String, bool, &'static str)> = vec![
            (Field::Name, "이름", "다른 에이전트가 이 이름으로 불러요", node.name.clone(), false, "agent"),
            (
                Field::Description,
                "역할",
                "연결된 에이전트에게 보여지는 설명",
                node.description.clone(),
                true,
                "이 에이전트가 하는 일",
            ),
            (Field::System, "지시사항", "시스템 프롬프트에 덧붙여요", node.system_prompt.clone(), true, "(선택)"),
            (
                Field::MaxTurns,
                "턴 상한",
                "사용자 메시지 하나당 최대 턴",
                limits_ui::turn_field_value(node.max_turns, node.turns_restore_value()).to_string(),
                false,
                "30",
            ),
            (
                Field::Timeout,
                "무응답 시간 초과 (분)",
                "출력이 없으면 중지해요",
                limits_ui::turn_field_value(node.timeout_min, node.timeout_restore_value()).to_string(),
                false,
                "30",
            ),
        ];
        self.add_field_editors(node.id, specs, cx);
    }

    /// One text input per settings field of `owner` (a node or a group); every edit goes through
    /// `apply_field`, which validates before anything reaches the graph.
    fn add_field_editors(
        &mut self,
        owner: u64,
        specs: Vec<(Field, &'static str, &'static str, String, bool, &'static str)>,
        cx: &mut Context<Self>,
    ) {
        for (field, label, hint, value, multiline, placeholder) in specs {
            let input = cx.new(|cx| {
                let t = TextInput::new(cx, value, placeholder);
                if multiline { t.multiline() } else { t }
            });
            let idx = self.fields.len();
            let s = cx.subscribe(&input, move |this: &mut Self, input, _: &Changed, cx| {
                let v = input.read(cx).text().to_string();
                this.apply_field(owner, field, idx, v);
                cx.notify();
            });
            let in_prompt = matches!(field, Field::Name | Field::Description | Field::System);
            let unlimited = self.cap_field_state(owner, field).is_some_and(|(on, _)| on);
            let seen =
                graph_edit_ui::FieldSeen::new(graph_edit_ui::field_text(&self.graph, owner, field), self.graph_rev);
            self.fields.push(FieldEditor { kind: field, unlimited, label, hint, input, error: None, in_prompt, seen });
            self._field_subs.push(s);
        }
    }

    /// Applies an edited settings field if it is valid; otherwise keeps the old value and records
    /// an inline error (with the value that is actually in effect) on field `idx`.
    fn apply_field(&mut self, owner: u64, field: Field, idx: usize, v: String) {
        let mut error: Option<String> = None;
        match field {
            Field::Name | Field::GroupName => {
                let current = if field == Field::Name {
                    self.graph.node(owner).map(|n| n.name.clone())
                } else {
                    self.graph.group(owner).map(|g| g.name.clone())
                }
                .unwrap_or_default();
                match self.graph.validate_name(&v, Some(owner)) {
                    Ok(()) => {
                        let name = v.trim().to_string();
                        if let Some(n) = self.graph.node_mut(owner).filter(|_| field == Field::Name) {
                            n.name = name;
                        } else if let Some(g) = self.graph.group_mut(owner).filter(|_| field == Field::GroupName) {
                            g.name = name;
                        }
                    }
                    Err(e) => error = Some(format!("{e} · 지금 적용된 이름: {current}")),
                }
            }
            Field::Description | Field::GroupDescription => {
                if let Some(n) = self.graph.node_mut(owner) {
                    n.description = v;
                } else if let Some(g) = self.graph.group_mut(owner) {
                    g.description = v;
                }
            }
            Field::System => {
                if let Some(n) = self.graph.node_mut(owner) {
                    n.system_prompt = v;
                }
            }
            Field::MaxTurns | Field::Timeout | Field::GroupMaxTurns | Field::GroupMaxMembers => {
                let (min, max) = match field {
                    Field::Timeout => (1, 1440),
                    Field::GroupMaxMembers => {
                        (self.graph.group(owner).map_or(1, |g| g.members.len() as u32).max(1), 64)
                    }
                    _ => (1, 1000),
                };
                match parse_limit(&v, min, max) {
                    Ok(x) => match field {
                        Field::MaxTurns => {
                            if let Some(n) = self.graph.node_mut(owner) {
                                n.set_turns_unlimited(false);
                                n.max_turns = x;
                            }
                        }
                        Field::Timeout => {
                            if let Some(n) = self.graph.node_mut(owner) {
                                n.set_timeout_unlimited(false);
                                n.timeout_min = x;
                            }
                        }
                        Field::GroupMaxTurns => {
                            if let Some(g) = self.graph.group_mut(owner) {
                                g.set_turns_unlimited(false);
                                g.max_turns = x;
                            }
                        }
                        _ => {
                            if let Some(g) = self.graph.group_mut(owner) {
                                g.max_members = x;
                            }
                        }
                    },
                    Err(e) => {
                        let applied = match field {
                            Field::MaxTurns => self
                                .graph
                                .node(owner)
                                .map(|n| limits_ui::turn_field_value(n.max_turns, n.turns_restore_value())),
                            Field::Timeout => self
                                .graph
                                .node(owner)
                                .map(|n| limits_ui::turn_field_value(n.timeout_min, n.timeout_restore_value())),
                            Field::GroupMaxTurns => self
                                .graph
                                .group(owner)
                                .map(|g| limits_ui::turn_field_value(g.max_turns, g.turns_restore_value())),
                            _ => self.graph.group(owner).map(|g| g.max_members),
                        };
                        error = Some(match applied {
                            Some(a) => format!("{e} · 지금 적용된 값: {a}"),
                            None => e,
                        });
                    }
                }
            }
        }
        if let Some(f) = self.fields.get_mut(idx) {
            f.error = error;
        }
        self.sync();
        // What the user typed is the field's own: not a change from elsewhere. Taken after
        // `sync`, which puts the old graph back while nothing can be edited: the field then
        // knows the old value, so it neither says the graph changed nor loses the text on blur.
        let now = graph_edit_ui::field_text(&self.graph, owner, field);
        if let Some(f) = self.fields.get_mut(idx) {
            f.seen.typed(now, self.graph_rev);
        }
    }

    pub(super) fn add_agent(&mut self, runtime: Runtime, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
        self.pull_runtime_graph(cx);
        let (x, y) = self.free_spot(NODE_W, NODE_H);
        let id = self.graph.add_agent(runtime, x, y);
        self.sync();
        self.select(Some(id), cx);
        self.tab = Tab::Settings;
    }

    pub(super) fn add_group(&mut self, kind: GroupKind, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
        self.pull_runtime_graph(cx);
        let size = if kind == GroupKind::Array { 3 } else { 2 };
        let h =
            GROUP_HEAD + size as f32 * crate::model::MEMBER_H + (size - 1) as f32 * crate::model::GROUP_GAP + GROUP_PAD;
        let (fx, fy) = self.free_spot(NODE_W + GROUP_PAD * 2., h);
        let (x, y) = (fx + GROUP_PAD, fy + GROUP_HEAD);
        let gid = self.graph.add_group(kind, size, Runtime::ClaudeCli, x, y);
        self.sync();
        self.select(Some(gid), cx);
        self.tab = Tab::Settings;
    }

    pub(super) fn add_group_member(&mut self, gid: u64, rt: Runtime, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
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

    pub(super) fn clear_selection(&mut self, _: &ClearSelection, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_view.take().is_some()
            || self.message_menu.take().is_some()
            || self.nav_menu.take().is_some()
            || self.toolbar_menu.take().is_some()
            || self.node_picker.take().is_some()
        {
            cx.notify();
            return;
        }
        if self.close_dropdown(window, cx) {
            return;
        }
        if self.pending_delete.take().is_some() {
            cx.notify();
            return;
        }
        if !matches!(self.drag, Drag::None) {
            self.drag = Drag::None;
        }
        self.edge_ui.selected = None;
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

    pub(super) fn delete_selected(&mut self, _: &DeleteSelected, _: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
        self.request_delete_selected(cx);
    }

    /// Sends the composer's text as an ordinary message.
    pub(super) fn send_chat(&mut self, cx: &mut Context<Self>) {
        self.send_chat_as(ChatSend::Message, None, cx);
    }

    /// Sends the composer's text: as a message, or into the request the agent works on
    /// (`working_on`: which one the screen showed).
    fn send_chat_as(&mut self, how: ChatSend, working_on: Option<u64>, cx: &mut Context<Self>) {
        let Some(sel) = self.selected else { return };
        let id = self.graph.recipient(sel).unwrap_or(sel);
        let raw = self.chat.read(cx).text().to_string();
        let text = raw.trim().to_string();
        if text.is_empty() && self.pending_images.is_empty() && self.pending_files.is_empty() {
            return;
        }
        if self.sending_chat || !self.guard_edit(cx) {
            return;
        }
        let upload_to = self.backend().filter(|_| self.active_machine != MachineId::Local).cloned();
        // An older remote backend takes pictures only (attachments spec 4).
        if !self.pending_files.is_empty() && upload_to.as_ref().is_some_and(|b| !b.can_attach_files()) {
            self.notice("원격 PC의 Wovi가 오래돼서 사진만 보낼 수 있어요");
            cx.notify();
            return;
        }
        let key = (self.active_graph_id.clone(), sel);
        let draft_key = (self.active_machine.clone(), self.active_graph_id.clone(), sel);
        // The text and attachments stay put unless the backend accepted the message; sending
        // happens off the UI thread (a remote backend may be slow to answer). A remote machine
        // can't read this PC's files, so its images are uploaded there first.
        self.sending_chat = true;
        let runtime = self.runtime.clone();
        let sent_images = self.pending_images.clone();
        let sent_files = self.pending_files.clone();
        self.attach_failed = None;
        let edits = self.rewrite.as_ref().filter(|r| r.in_place).and_then(|r| r.request);
        // The app always says whether this answers the agent's questions (the strip above the
        // box shows which) or is a new request (ask-user spec 4.6).
        let intent = self.chat_intent_for(id);
        let sent_intent = intent.clone();
        let strip_key = (self.active_machine.clone(), self.active_graph_id.clone(), id);
        cx.spawn(async move |this, cx| {
            let files: Vec<PathBuf> = sent_files.iter().map(|f| f.path.clone()).collect();
            // Copies (this PC) or uploads (a remote one) first; nothing is sent if one fails.
            let attached = match upload_to {
                Some(b) => upload_attachments(b, sent_images.clone(), files, this.clone(), cx).await,
                None => {
                    let copied = cx
                        .background_executor()
                        .spawn(async move {
                            crate::attachments::copy_for_send(&files).map_err(|e| {
                                let path = files[e.index.min(files.len().saturating_sub(1))].clone();
                                let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
                                AttachError {
                                    path: Some(path),
                                    message: format!("{name}을(를) 읽지 못해 보내지 않았어요: {}", e.reason),
                                }
                            })
                        })
                        .await;
                    copied.map(|files| (sent_images.clone(), files))
                }
            };
            let (images, files) = match attached {
                Ok(both) => both,
                Err(e) => {
                    this.update(cx, |this, cx| {
                        this.sending_chat = false;
                        this.upload_progress = None;
                        this.attach_failed = e.path;
                        this.notice(e.message);
                        this.tell_attachments_fallback();
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let got = cx
                .background_executor()
                .spawn(async move {
                    let message = crate::attachments::compose_message(&text, &images, &files);
                    match (edits, how) {
                        (Some(rid), _) => runtime.edit_queued(rid, message).map(|()| Sent::Edited),
                        (None, ChatSend::Message) => runtime.chat_message(id, message, intent).map(Sent::Message),
                        (None, ChatSend::Steer) => runtime.steer(id, message, None, working_on).map(Sent::Steered),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.sending_chat = false;
                this.upload_progress = None;
                this.tell_attachments_fallback();
                // The user moved to another graph meanwhile: the message went (or not) there.
                let here = this.active_graph_id == key.0;
                let conflict =
                    got.as_ref().err().is_some_and(|e| e.downcast_ref::<crate::runtime::QuestionClosed>().is_some());
                let answered = if edits.is_some() {
                    false
                } else {
                    this.chat_sent(strip_key, &sent_intent, got.as_ref().map(|_| ()).map_err(|_| conflict))
                };
                match got {
                    // The questions closed first: nothing went, the text stays, the strip asks
                    // whether to send it as a new request.
                    Err(_) if answered => {}
                    Ok(sent) => {
                        if here && this.selected == Some(key.1) {
                            // What went leaves the composer; text written meanwhile stays.
                            if activity::remove_sent_attachments(
                                this.rewrite.as_ref().is_some_and(|r| r.in_place),
                                this.chat.read(cx).text(),
                                &raw,
                            ) {
                                this.pending_images.retain(|p| !sent_images.contains(p));
                                this.pending_files.retain(|f| !sent_files.contains(f));
                            }
                            if this.chat.read(cx).text() == raw {
                                this.chat.update(cx, |c, cx| c.set_text("", cx));
                                this.end_rewrite(cx);
                            }
                        } else if let Some(d) = this.chat_drafts.get_mut(&draft_key)
                            && d.sent(&raw, &sent_images, &sent_files)
                        {
                            this.chat_drafts.remove(&draft_key);
                        }
                        if let Some(rid) = edits {
                            this.notice(format!("대기 중인 요청 #{rid}을(를) 고쳤어요."));
                        }
                        let (note, until) = match sent {
                            Sent::Edited => (None, None),
                            Sent::Message(r) => (activity::queued_note(r.request_id, r.queued, &r.answered), None),
                            Sent::Steered(outcome) => {
                                let until = std::time::Instant::now() + steer_ui::SENT_LINE_FOR;
                                this.clear_sent_line_later(until, cx);
                                (Some(steer_ui::sent_line(outcome)), Some(until))
                            }
                        };
                        this.act.send_feedback = note.map(|message| activity::SendFeedback {
                            key,
                            error: false,
                            message,
                            text: String::new(),
                            until,
                        });
                        if here {
                            this.tab = Tab::Activity;
                        }
                    }
                    Err(e) => {
                        this.act.send_feedback = Some(activity::SendFeedback {
                            key,
                            error: true,
                            message: match (edits, how) {
                                (Some(_), _) => format!("고치지 못했어요: {e}"),
                                (None, ChatSend::Message) => format!("보내지 못했어요: {e}"),
                                (None, ChatSend::Steer) => format!("전하지 못했어요: {}", api_message(&e)),
                            },
                            text: raw,
                            until: None,
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Once per app run: attachments went to the temp folder, which a restart may empty.
    pub(super) fn tell_attachments_fallback(&mut self) {
        if let Some(notice) = crate::attachments::take_fallback_notice() {
            self.notice(notice);
        }
    }

    /// `📎 첨부`: any files, several at once (attachments spec 5). Pictures become picture chips.
    pub(super) fn pick_chat_attachments(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("파일 첨부".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(Some(paths))) => this.add_attachments(paths),
                    Ok(Err(error)) => this.notice(format!("파일을 고르지 못했어요: {error:#}")),
                    _ => return,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Adds picked paths under the attachment rules (attachments spec 2); one notice for the
    /// refused.
    pub(super) fn add_attachments(&mut self, paths: Vec<PathBuf>) {
        let have: Vec<(PathBuf, u64)> = self
            .pending_images
            .iter()
            .map(|p| (p.clone(), std::fs::metadata(p).map(|m| m.len()).unwrap_or_default()))
            .chain(self.pending_files.iter().map(|f| (f.path.clone(), f.size)))
            .collect();
        let got = crate::attachments::admit(&have, paths, crate::attachments::probe);
        if let Some(notice) = got.notice() {
            self.notice(notice);
        }
        self.pending_images.extend(got.images);
        self.pending_files.extend(got.files.into_iter().map(|(path, size)| activity::PendingFile { path, size }));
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

    pub(super) fn set_runtime(&mut self, id: u64, rt: Runtime, cx: &mut Context<Self>) {
        if let Some(n) = self.graph.node_mut(id)
            && n.runtime != rt
        {
            n.switch_runtime(rt);
            self.sync();
            self.runtime.reset_session(id);
            self.rebuild_fields(cx);
        }
        cx.notify();
    }

    /// Picks a folder: `node: None` sets the graph's workspace, `Some(id)` an agent's working
    /// folder. On a remote machine the folder is picked on that machine.
    pub(super) fn pick_folder(&mut self, node: Option<u64>, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
        if self.active_machine != MachineId::Local {
            let purpose = match node {
                None => remote_fs_modal::FolderPurpose::GraphWorkspace,
                Some(id) => remote_fs_modal::FolderPurpose::NodeWorkdir(id),
            };
            self.folder_picker_request = Some((self.active_machine.clone(), purpose));
            cx.notify();
            return;
        }
        let expected_graph_id = self.active_graph_id.clone();
        let rx =
            cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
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
                let purpose = match node {
                    None => remote_fs_modal::FolderPurpose::GraphWorkspace,
                    Some(id) => remote_fs_modal::FolderPurpose::NodeWorkdir(id),
                };
                this.apply_picked_folder(MachineId::Local, purpose, path, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Moves the graph on screen to the workspace folder `path` (of its own machine).
    fn set_graph_workspace(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
        let graph_id = self.active_graph_id.clone();
        let machine = self.active_machine.clone();
        self.store_op(
            machine.clone(),
            {
                let graph_id = graph_id.clone();
                move |s, i| {
                    let ws = s.ensure_workspace(i, &path);
                    if i.workspace(&ws).is_some_and(|w| w.collapsed) {
                        s.toggle_workspace_collapsed(i, &ws)?;
                    }
                    if !graph_id.is_empty() {
                        s.move_graph_workspace(i, &graph_id, &ws)?;
                    }
                    Ok(ws)
                }
            },
            move |this, got, cx| match got {
                Ok(ws) if this.active_machine == machine && this.active_graph_id == graph_id => {
                    this.graph.workspace = ws.clone();
                    this.follow_workspace_in_terminal(cx);
                    this.sync();
                    this.notice(format!("워크스페이스: {ws}"));
                }
                Ok(_) => this.notice("다른 그래프로 전환되어 폴더 변경을 취소했어요."),
                Err(e) => this.notice(format!("워크스페이스 이동 실패: {}", crate::remote::plain_error(&e))),
            },
            cx,
        );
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
        let rx =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let loaded = std::fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|s| Ok(serde_json::from_str::<Project>(&s)?));
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(mut p) => {
                        if p.graph.default_models.is_empty() {
                            p.graph.default_models = load_app_defaults();
                        }
                        let raw_ws = if !p.graph.workspace.trim().is_empty() {
                            p.graph.workspace.clone()
                        } else {
                            this.graph.workspace.clone()
                        };
                        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
                        let machine = this.active_machine.clone();
                        let shown = path.display().to_string();
                        this.store_op(
                            machine.clone(),
                            move |s, i| {
                                let ws = s.ensure_workspace(i, &raw_ws);
                                if i.workspace(&ws).is_some_and(|w| w.collapsed) {
                                    s.toggle_workspace_collapsed(i, &ws)?;
                                }
                                p.graph.workspace = ws.clone();
                                s.create_graph(i, &ws, &stem, &p)
                            },
                            move |this, got, cx| match got {
                                Ok(meta) => {
                                    this.notice(format!("열었어요: {shown}"));
                                    this.open_graph(machine, Some(meta.id), cx);
                                }
                                Err(e) => this.notice(format!("열기 실패: {}", crate::remote::plain_error(&e))),
                            },
                            cx,
                        );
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
        self.notice("이 그래프의 에이전트를 모두 멈췄어요.");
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

/// Names one backend connection: this PC's daemon, or a remote one by label and port.
/// The account limits the usage tab shows, as read for one machine.
#[derive(Clone, Debug)]
pub(super) struct QuotaView {
    pub machine: MachineId,
    pub codex: crate::quota::QuotaInfo,
    pub agy: crate::quota::QuotaInfo,
    /// From the machine's own backend; `None`: what the last `/api/quota/claude` left here.
    pub claude: Option<crate::quota::QuotaInfo>,
    /// Unix seconds.
    pub checked_at: i64,
    /// When this PC got it (unix seconds, this PC's clock): how old it is, whatever the
    /// machine's clock says.
    pub received_at: i64,
    /// A remote machine whose backend can't tell (no `/api/quota`): Codex and Antigravity are
    /// this PC's.
    pub this_pc: bool,
}

fn claude_shown(
    polled: Option<crate::quota::AccountQuota>,
    checked: Option<&QuotaView>,
) -> Option<crate::quota::QuotaInfo> {
    polled.map(crate::quota::QuotaInfo::Available).or_else(|| checked?.claude.clone())
}

/// Whether a remote backend's answer to `/api/quota` says it is too old to have it (404).
fn quota_endpoint_missing(asked: &Option<anyhow::Result<serde_json::Value>>) -> bool {
    matches!(asked, Some(Err(e)) if e.downcast_ref::<crate::remote::RemoteApiError>().is_some_and(|a| a.status == 404))
}

/// What the account card shows for `machine`: a remote backend's own answer to `/api/quota` (its
/// accounts); for this PC, or a remote backend too old to have `/api/quota`, what `read_here`
/// reads on this PC, marked as such for a remote machine. A remote backend that has it but failed
/// (a timeout, an error) shows that failure: this PC's values are not its.
fn quota_view(
    machine: MachineId,
    remote: bool,
    asked: Option<anyhow::Result<serde_json::Value>>,
    read_here: impl FnOnce() -> crate::quota::Snapshot,
) -> QuotaView {
    if remote && !quota_endpoint_missing(&asked) {
        let theirs = match asked {
            Some(Ok(v)) => serde_json::from_value::<crate::quota::Quotas>(v).map_err(|e| format!("{e}")),
            Some(Err(e)) => Err(crate::remote::plain_error(&e)),
            None => Err("연결되어 있지 않아요".into()),
        };
        return match theirs {
            Ok(q) => QuotaView {
                machine,
                codex: q.codex,
                agy: q.agy,
                claude: Some(q.claude),
                checked_at: q.checked_at,
                received_at: chrono::Utc::now().timestamp(),
                this_pc: false,
            },
            Err(e) => {
                let failed = crate::quota::QuotaInfo::Missing(format!("원격 PC에서 읽지 못했어요: {e}"));
                QuotaView {
                    machine,
                    codex: failed.clone(),
                    agy: failed.clone(),
                    claude: Some(failed),
                    checked_at: chrono::Utc::now().timestamp(),
                    received_at: chrono::Utc::now().timestamp(),
                    this_pc: false,
                }
            }
        };
    }
    let here = read_here();
    QuotaView {
        machine,
        codex: here.codex,
        agy: here.agy,
        claude: None,
        checked_at: here.checked_at,
        received_at: chrono::Utc::now().timestamp(),
        this_pc: remote,
    }
}

fn backend_key_of(b: &Backend) -> String {
    format!("{}:{}", b.remote_label.as_deref().unwrap_or("local"), b.client.port())
}

/// Why a message's attachments did not go: the chip to mark (if one) and the notice.
struct AttachError {
    path: Option<PathBuf>,
    message: String,
}

/// Uploads this PC's pictures, then files, one at a time to a remote backend (attachments spec 4),
/// showing `올리는 중 n/N`. Returns where they are there.
async fn upload_attachments(
    backend: Backend,
    images: Vec<PathBuf>,
    files: Vec<PathBuf>,
    this: gpui::WeakEntity<GraphEditor>,
    cx: &mut gpui::AsyncApp,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), AttachError> {
    let all = images.len() + files.len();
    let mut done: (Vec<PathBuf>, Vec<PathBuf>) = (Vec::new(), Vec::new());
    for (index, (image, path)) in images.iter().map(|p| (true, p)).chain(files.iter().map(|p| (false, p))).enumerate() {
        this.update(cx, |this, cx| {
            this.upload_progress = Some((index + 1, all));
            cx.notify();
        })
        .ok();
        let (b, p) = (backend.clone(), path.clone());
        let uploaded = cx.background_executor().spawn(async move { upload_one(&b, &p, image) }).await;
        match uploaded {
            Ok(remote) if image => done.0.push(remote),
            Ok(remote) => done.1.push(remote),
            Err(e) => {
                return Err(AttachError {
                    path: Some(path.clone()),
                    message: format!("원격 PC로 파일을 올리지 못했어요: {}", crate::remote::plain_error(&e)),
                });
            }
        }
    }
    Ok(done)
}

/// One file to a remote backend: any file through `POST /api/attachments/file`; a picture to an
/// older backend through the old picture route.
fn upload_one(backend: &Backend, path: &Path, image: bool) -> anyhow::Result<PathBuf> {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    let meta = std::fs::metadata(path).map_err(|e| anyhow::anyhow!("{name}을(를) 읽지 못했어요: {e}"))?;
    if meta.len() > crate::attachments::MAX_FILE_BYTES {
        anyhow::bail!("{name}이(가) 20MB를 넘어요");
    }
    let bytes = std::fs::read(path).map_err(|e| anyhow::anyhow!("{name}을(를) 읽지 못했어요: {e}"))?;
    if image && !backend.can_attach_files() {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
        return backend.upload_attachment(ext, &bytes);
    }
    backend.upload_file(&name, &bytes)
}

/// A whole number within `min..=max`, or the reason it is not.
fn parse_limit(text: &str, min: u32, max: u32) -> Result<u32, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("값을 입력해 주세요".into());
    }
    match t.parse::<u32>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        Ok(_) => Err(format!("{min}~{max} 사이의 값이어야 해요")),
        Err(_) => Err("숫자(정수)로 입력해 주세요".into()),
    }
}

const MIN_CANVAS_W: f32 = 260.0;

/// The graph's workspace folder, or the app's working directory when none is set.
fn workspace_dir(graph: &Graph) -> PathBuf {
    let ws = graph.workspace.trim();
    if ws.is_empty() { std::env::current_dir().unwrap_or_default() } else { PathBuf::from(ws) }
}

fn clamp_sidebar_width(desired: f32, viewport_w: f32, nav_open: bool) -> f32 {
    let nav_w = if nav_open { NAV_W } else { 0.0 };
    let max_w = if viewport_w > 0.0 {
        (viewport_w - nav_w - MIN_CANVAS_W).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W)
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
        perf::begin_frame();
        self.sync_cap_fields(cx);
        self.sync_edited_fields(window, cx);
        // Focus changes always redraw.
        let active = window.is_window_active();
        let came_back = active && !self.window_active;
        self.window_active = active;
        self.watch_defaults_events(came_back, cx);
        self.watch_dropdown_focus(window, cx);
        sharp_image::set_scale(window.scale_factor());
        self.apply_overlay_requests(window, cx);
        if let Some((machine, purpose)) = self.folder_picker_request.take() {
            self.open_remote_folder_picker(machine, purpose, window, cx);
        }
        self.drop_expired_askpass(window, cx);
        if self.askpass_next.is_some() {
            self.open_askpass_dialog(window, cx);
        }
        // The title names the machine, so a remote window is never mistaken for this PC's.
        let title = match self.machine(&self.active_machine).filter(|m| !m.is_local()) {
            Some(m) => format!("[SSH: {}] {} — Wovi", m.label(), self.active_graph_name()),
            None => format!("{} — Wovi", self.active_graph_name()),
        };
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
        let viewport_w = f32::from(window.viewport_size().width);
        if viewport_w >= SIDEBAR_MIN_W {
            self.sidebar_width = clamp_sidebar_width(self.sidebar_width, viewport_w, self.nav_open);
        }
        let viewport_h = f32::from(window.viewport_size().height);
        if viewport_h > 0.0 {
            self.terminal_height = clamp_terminal_height(self.terminal_height, viewport_h);
        }
        // The inputs the inbox's cards and the chat's questions draw (kept per question).
        self.inbox_prepare(cx);
        let toolbar = perf::time("toolbar", || self.render_toolbar(window, cx));
        let overlay = self.render_overlay(cx);
        let message_menu = self.render_message_menu(cx);
        let older_menu = self.render_older_menu(cx);
        let image_view = self.render_image_view(window, cx);
        let nav = perf::time("nav", || self.nav_open.then(|| self.render_nav(window, cx)));
        let canvas = perf::time("canvas", || self.render_canvas(cx));
        let terminal = self.terminal_open.then(|| self.render_terminal_panel(cx));
        let sidebar = perf::time("sidebar", || self.render_sidebar(cx));
        let banner = self.render_connection_banner(cx);
        let view_overlay = self.render_view_overlay(cx);
        let dialog = self.render_machine_dialog(cx);
        let folder_picker = self.render_remote_folder_picker(cx);
        let askpass = self.render_askpass_dialog(cx);
        // The inbox: beside the activity panel, over the canvas; over both when the canvas is
        // too narrow (4.9).
        let (inbox_over_canvas, inbox_over_all) = if self.inbox.open {
            let (w, over_sidebar) =
                inbox_ui_width(f32::from(self.canvas_size.get().width), self.sidebar_width, viewport_w);
            let panel = self.render_inbox_panel(w, cx);
            if over_sidebar { (None, Some(panel)) } else { (Some(panel), None) }
        } else {
            (None, None)
        };
        let remote_color = self.machine(&self.active_machine).filter(|m| !m.is_local()).map(|_| theme::BLUE);
        let center = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            // A thin colored line over a remote machine's canvas.
            .children(remote_color.map(|c| div().flex_none().w_full().h(px(2.)).bg(rgb(c))))
            .children(banner)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .relative()
                    .child(canvas)
                    .children(view_overlay)
                    .children(inbox_over_canvas),
            )
            .children(terminal);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family(theme::UI_FONT)
            .capture_key_down(cx.listener(Self::close_popup_on_escape))
            .on_mouse_move(cx.listener(Self::root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::root_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::root_mouse_up))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::new_project))
            .on_action(cx.listener(Self::stop_all))
            .on_action(cx.listener(Self::fit_view_action))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::toggle_nav))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::find_in_log))
            .on_action(cx.listener(Self::undo_action))
            .on_action(cx.listener(Self::redo_action))
            .on_action(cx.listener(Self::open_palette))
            .on_action(cx.listener(Self::show_shortcuts))
            .on_action(cx.listener(Self::close_palette))
            .on_action(cx.listener(Self::palette_up))
            .on_action(cx.listener(Self::palette_down))
            .on_action(cx.listener(Self::rename_selected))
            .on_action(cx.listener(Self::toggle_inbox))
            // First, so it sees every pinch before anything can stop it.
            .child(pinch::pinch_root(cx.entity().downgrade(), self.pinch_targets.clone()))
            .child(toolbar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .children(nav)
                    .child(center)
                    .child(sidebar)
                    .children(inbox_over_all),
            )
            .children(message_menu)
            .children(older_menu)
            .children(image_view)
            .children(overlay)
            .children(dialog)
            .children(folder_picker)
            .children(askpass)
            .children(title_bar::window_buttons(window))
            .children(perf::enabled().then(|| {
                perf::end_build();
                // Painted after everything above: the moment the frame is drawn.
                gpui::canvas(|_, _, _| {}, |_, _, _, _| perf::end_frame()).absolute().size_0()
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_machines_account_card_reads_its_own_backend_or_says_it_shows_this_pc() {
        use crate::quota::{QuotaInfo, Snapshot};
        let here = || Snapshot {
            codex: QuotaInfo::Missing("here".into()),
            agy: QuotaInfo::Missing("here".into()),
            checked_at: 1,
        };
        let theirs = serde_json::json!({
            "claude": { "Missing": "no turn yet" },
            "codex": { "Available": { "windows": [{ "label": "주간", "used_percent": 100.0, "resets_at": 9 }],
                                      "plan": "pro", "note": null, "observed_at": 5 } },
            "agy": { "Missing": "not installed" },
            "checked_at": 7,
        });
        let remote = MachineId::Remote("box".into());
        // A new backend on the remote machine: its accounts, not this PC's.
        let v = quota_view(remote.clone(), true, Some(Ok(theirs.clone())), || panic!("this PC is not read"));
        assert!(!v.this_pc && v.machine == remote && v.checked_at == 7);
        // Its clock may be far behind: how old the check is goes by when it came here.
        assert!(chrono::Utc::now().timestamp() - v.received_at < 60);
        assert!(matches!(&v.codex, QuotaInfo::Available(q) if q.plan.as_deref() == Some("pro")));
        assert_eq!(v.claude, Some(QuotaInfo::Missing("no turn yet".into())));
        // An older one (no `/api/quota`): as before, and the card says whose values they are.
        let old = || Some(Err(crate::remote::RemoteApiError::refused(404, "not found").into()));
        let v = quota_view(remote.clone(), true, old(), here);
        assert!(v.this_pc && v.claude.is_none() && v.codex == QuotaInfo::Missing("here".into()));
        // A new one that didn't answer in time: its error, never this PC's values as if they were its.
        let v = quota_view(remote.clone(), true, Some(Err(anyhow::anyhow!("timed out"))), || panic!("not read"));
        assert!(!v.this_pc && v.machine == remote);
        let failed = QuotaInfo::Missing("원격 PC에서 읽지 못했어요: timed out".into());
        assert_eq!((&v.codex, &v.agy, v.claude.as_ref()), (&failed, &failed, Some(&failed)));
        let v = quota_view(remote, true, Some(Err(crate::remote::RemoteApiError::refused(500, "boom").into())), || {
            panic!("not read")
        });
        assert!(!v.this_pc && matches!(&v.codex, QuotaInfo::Missing(why) if why.contains("boom")));
        // This PC reads its own, as before.
        let v = quota_view(MachineId::Local, false, Some(Ok(theirs)), here);
        assert!(!v.this_pc && v.checked_at == 1);
    }

    #[test]
    fn claudes_account_shows_the_backends_latest_over_an_earlier_check() {
        use crate::quota::{AccountQuota, QuotaInfo};
        let missing = || QuotaInfo::Missing("x".into());
        let checked = QuotaView {
            machine: MachineId::Remote("box".into()),
            codex: missing(),
            agy: missing(),
            claude: Some(missing()),
            checked_at: 1,
            received_at: 1,
            this_pc: false,
        };
        let polled = AccountQuota { observed_at: Some(5), ..Default::default() };
        assert_eq!(claude_shown(Some(polled.clone()), Some(&checked)), Some(QuotaInfo::Available(polled.clone())));
        // Before the first account check too.
        assert_eq!(claude_shown(Some(polled.clone()), None), Some(QuotaInfo::Available(polled)));
        // An older backend: as before.
        assert_eq!(claude_shown(None, Some(&checked)), Some(missing()));
        assert_eq!(claude_shown(None, None), None);
    }

    #[test]
    fn parse_limit_checks_digits_and_range() {
        assert_eq!(parse_limit(" 30 ", 1, 100), Ok(30));
        assert!(parse_limit("abc", 1, 100).unwrap_err().contains("숫자"));
        assert!(parse_limit("0", 1, 100).unwrap_err().contains("1~100"));
        assert!(parse_limit("101", 1, 100).is_err());
        assert!(parse_limit("-3", 1, 100).is_err());
        assert!(parse_limit("", 1, 100).is_err());
    }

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
