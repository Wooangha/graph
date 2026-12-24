//! This PC and saved SSH machines in one window: each keeps its own connection, graph list and
//! unread state, and the navigator switches between them in one click.
//!
//! Nothing here waits on the network on the UI thread: connecting, opening a graph and every
//! store change run in the background, and their answers are taken in only if they still match
//! what the user asked for last (`nav_gen`) and the connection they were sent on (`epoch`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AnyElement, ClickEvent, Context, Entity, FontWeight, SharedString, div, prelude::*, px, rgb};

use crate::capabilities::SeenModel;
use crate::client::{Backend, StoreClient};
use crate::machines::conn::{PollAction, Reconnect};
use crate::machines::{self, ConnState, ConnectInfo, ConnectStep, MachineCfg, MachineId};
use crate::remote::{RemoteApiError, SshTunnel, plain_error};
use crate::runtime::AgentRuntime;
use crate::runtime::left::{LeftNote, Shown};
use crate::store::StoreIndex;
use crate::terminal::SshShell;

use super::canvas::PendingDelete;
use super::components::OneLine;
use super::nav::UnreadTracker;
use super::term_view::TerminalView;
use super::theme::{ACCENT, AMBER, BG, BORDER, FAINT, GREEN, MUTED, PANEL, RAISED, RED, TEXT, alpha};
use super::{GraphEditor, workspace_dir};

/// A replacement machine must never accept callbacks from a removed machine with the same id.
fn next_machine_epoch() -> u64 {
    static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
    NEXT_EPOCH.fetch_add(1, Ordering::Relaxed)
}

/// What the canvas area shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ViewState {
    /// A graph is attached and can be edited (while its machine is connected).
    Ready,
    /// A graph is being opened; what is on screen is the previous view, read-only.
    Loading(String),
    /// The machine is connected but has no graph yet.
    Empty,
    /// The graph could not be opened.
    Unavailable(String),
}

/// A graph to open as soon as its machine is connected, if the user has not gone elsewhere.
pub(super) struct PendingOpen {
    pub(super) nav_gen: u64,
    pub(super) machine: MachineId,
    pub(super) graph: Option<String>,
}

/// A machine the window can show: its connection and, while it is not the one on screen, its
/// graph list and unread state. For the machine on screen the editor's own `store_index`,
/// `graph_status` and `unread` are the live copies.
pub(super) struct MachineConn {
    pub(super) id: MachineId,
    /// For this PC only `label` is meaningful.
    pub(super) cfg: MachineCfg,
    pub(super) state: ConnState,
    /// The connection step in progress while `Connecting`.
    pub(super) step: Option<ConnectStep>,
    step_cell: Arc<Mutex<Option<ConnectStep>>>,
    /// Kept after a drop so the screen still has something to talk to until it reconnects.
    pub(super) backend: Option<Backend>,
    pub(super) tunnel: Option<Arc<SshTunnel>>,
    /// What the remote backend reported when it connected (pid, version, OS).
    pub(super) info: Option<ConnectInfo>,
    /// Set to stop the running connection attempt (its `ssh` is killed).
    cancel: Option<Arc<AtomicBool>>,
    /// Round trip of the last `/api/graphs` poll.
    pub(super) rtt_ms: Option<u32>,
    pub(super) index: StoreIndex,
    pub(super) status: HashMap<String, serde_json::Value>,
    /// Usage limits that hold back its CLIs, from the last `/api/graphs` poll (none from an older backend).
    pub(super) blocks: Vec<super::attention::LimitBlock>,
    /// Whether the last `/api/graphs` answer had `blocks` (a backend that tells `replaceable`);
    /// `None` before the first answer. For the 앱 업데이트 card's `앱 다시 시작` (2.3).
    pub(super) sends_blocks: Option<bool>,
    /// What each Claude setting last ran as there (`docs/model-version-spec.md` 6), from the last
    /// `/api/graphs` answer. `None`: an older backend, which doesn't tell, or no answer yet.
    pub(super) claude_models: Option<Vec<SeenModel>>,
    /// Its Claude account's limits, from the last poll; `None` from an older backend.
    pub(super) claude_quota: Option<crate::quota::QuotaInfo>,
    pub(super) unread: UnreadTracker,
    /// The graph last shown from this machine, to come back to it.
    pub(super) last_graph: Option<String>,
    /// When and whether it is retried (see `machines::conn`).
    pub(super) reconnect: Reconnect,
    /// Globally unique for each instance and operation, including machines reusing a saved id.
    pub(super) epoch: u64,
    /// The connection epoch a `/api/graphs` poll is running for.
    status_in_flight: Option<u64>,
    /// Bumped by every store change, so an older poll can't bring back a stale graph list.
    store_seq: u64,
    /// This PC's collapse state (remote machines keep theirs in `cfg`).
    local_collapsed: bool,
}

impl MachineConn {
    pub(super) fn local(backend: Backend) -> Self {
        let os = std::env::consts::OS.to_string();
        let mut m = Self::remote(MachineCfg { label: "이 PC".into(), ..Default::default() });
        m.id = MachineId::Local;
        m.state = ConnState::Connected { proto_mismatch: false, remote_os: os };
        m.backend = Some(backend);
        m
    }

    pub(super) fn remote(cfg: MachineCfg) -> Self {
        Self {
            id: MachineId::Remote(cfg.id.clone()),
            cfg,
            state: ConnState::Off,
            step: None,
            step_cell: Arc::new(Mutex::new(None)),
            backend: None,
            tunnel: None,
            info: None,
            cancel: None,
            rtt_ms: None,
            index: StoreIndex::default(),
            status: HashMap::new(),
            blocks: Vec::new(),
            sends_blocks: None,
            claude_models: None,
            claude_quota: None,
            unread: UnreadTracker::default(),
            last_graph: None,
            reconnect: Reconnect::default(),
            epoch: next_machine_epoch(),
            status_in_flight: None,
            store_seq: 0,
            local_collapsed: false,
        }
    }

    pub(super) fn is_local(&self) -> bool {
        self.id == MachineId::Local
    }

    pub(super) fn label(&self) -> &str {
        if self.cfg.label.trim().is_empty() { &self.cfg.target } else { &self.cfg.label }
    }

    pub(super) fn connected(&self) -> bool {
        matches!(self.state, ConnState::Connected { .. })
    }

    pub(super) fn remote_os(&self) -> &str {
        match &self.state {
            ConnState::Connected { remote_os, .. } => remote_os,
            _ => "",
        }
    }

    fn begin_install(&mut self) -> Option<(u64, MachineCfg)> {
        if self.is_local() || !matches!(self.state, ConnState::NotInstalled(_)) {
            return None;
        }
        self.epoch = next_machine_epoch();
        self.state = ConnState::Installing;
        self.reconnect.cancel();
        self.status_in_flight = None;
        Some((self.epoch, self.cfg.clone()))
    }

    /// Starts a connection attempt; `None` while one is already running.
    #[allow(clippy::type_complexity)]
    fn begin_connect(&mut self) -> Option<(u64, MachineCfg, Arc<Mutex<Option<ConnectStep>>>, Arc<AtomicBool>)> {
        if self.is_local() || matches!(self.state, ConnState::Connecting | ConnState::Installing) {
            return None;
        }
        self.cancel_connect();
        self.epoch = next_machine_epoch();
        self.state = ConnState::Connecting;
        self.reconnect.cancel();
        self.status_in_flight = None;
        self.step = None;
        self.step_cell = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        Some((self.epoch, self.cfg.clone(), self.step_cell.clone(), cancel))
    }

    /// Kills the running connection attempt's `ssh`, if any.
    pub(super) fn cancel_connect(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn collapsed(&self) -> bool {
        if self.is_local() { self.local_collapsed } else { self.cfg.collapsed }
    }

    pub(super) fn accept(&mut self, backend: Backend, tunnel: Arc<SshTunnel>, info: &ConnectInfo) {
        if let Some(old) = self.tunnel.replace(tunnel) {
            old.stop();
        }
        self.backend = Some(backend);
        self.state = ConnState::Connected { proto_mismatch: info.proto_mismatch(), remote_os: info.os.clone() };
        self.info = Some(info.clone());
        self.cancel = None;
        self.step = None;
        self.reconnect.connected();
        self.status_in_flight = None;
        // Another backend may answer now: the old one's versions and account aren't its.
        self.claude_models = None;
        self.claude_quota = None;
    }

    /// The user disconnected it: nothing of the connection stays.
    fn disconnect(&mut self) {
        self.cancel_connect();
        self.epoch = next_machine_epoch();
        self.stop_tunnel();
        self.backend = None;
        self.status_in_flight = None;
        self.claude_models = None;
        self.claude_quota = None;
        self.reconnect.cancel();
        self.step = None;
        self.state = ConnState::Off;
    }

    fn stop_tunnel(&mut self) {
        if let Some(t) = self.tunnel.take() {
            t.stop();
        }
    }

    /// How to open an SSH shell on this machine, starting in `initial_dir`.
    pub(super) fn ssh_shell(&self, initial_dir: Option<String>) -> SshShell {
        let (target, parsed) = machines::parse_ssh_target(&self.cfg.target);
        SshShell {
            label: self.label().to_string(),
            target,
            port: self.cfg.ssh_port.or(parsed),
            identity_file: self.cfg.identity_file.clone(),
            initial_dir,
            remote_os: self.remote_os().to_string(),
            proxy_jump: self.cfg.proxy_jump.clone(),
        }
    }

    /// Seconds until the next automatic retry.
    pub(super) fn retry_in(&self) -> Option<u64> {
        self.reconnect.retry_in(Instant::now())
    }
}

/// What the navigator shows for a machine's state: a symbol, its color and a short word.
pub(super) fn state_badge(state: &ConnState) -> (&'static str, u32, &'static str) {
    match state {
        ConnState::Connected { .. } => ("●", GREEN, "연결됨"),
        ConnState::Connecting => ("◐", AMBER, "연결 중…"),
        ConnState::Installing => ("◐", ACCENT, "설치 중…"),
        ConnState::AuthErr(_) => ("!", RED, "인증"),
        ConnState::NotInstalled(_) => ("!", RED, "미설치"),
        ConnState::Error(_) => ("!", RED, "오류"),
        ConnState::Off => ("○", FAINT, "꺼짐"),
    }
}

/// The `claude_models` of a `/api/graphs` answer; `None` from an older backend. A row this version
/// can't read is left out.
fn parse_claude_models(graphs: &serde_json::Value) -> Option<Vec<SeenModel>> {
    let rows = graphs["claude_models"].as_array()?;
    Some(rows.iter().filter_map(|row| serde_json::from_value(row.clone()).ok()).collect())
}

/// The `claude_quota` of a `/api/graphs` answer; `None` from an older backend. One that knows none
/// says so (`null`): what was read earlier doesn't hold any more.
fn parse_claude_quota(graphs: &serde_json::Value) -> Option<crate::quota::QuotaInfo> {
    use crate::quota::{QuotaInfo, claude_unknown};
    let told = serde_json::from_value::<Option<_>>(graphs.get("claude_quota")?.clone()).ok()?;
    Some(told.map_or_else(claude_unknown, QuotaInfo::Available))
}

/// The table of machine `id`, and only its own.
fn claude_models_of<'a>(machines: &'a [MachineConn], id: &MachineId) -> Option<&'a [SeenModel]> {
    machines.iter().find(|m| m.id == *id)?.claude_models.as_deref()
}

/// Whether two configs reach the machine the same way (only the name or fold state differ).
fn same_connection(a: &MachineCfg, b: &MachineCfg) -> bool {
    a.target == b.target
        && a.ssh_port == b.ssh_port
        && a.identity_file == b.identity_file
        && a.proxy_jump == b.proxy_jump
        && a.remote_cmd == b.remote_cmd
        && a.manual == b.manual
}

/// Round trip as a color: fine, sluggish, painful.
pub(super) fn rtt_color(ms: u32) -> u32 {
    match ms {
        0..300 => FAINT,
        300..1000 => AMBER,
        _ => RED,
    }
}

/// One line on what went wrong and what to do about it.
pub(super) fn state_hint(state: &ConnState) -> Option<String> {
    if let Some(d) = machines::diagnose_ssh_error(state) {
        return Some(d.title);
    }
    let first =
        |s: &str| s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(140).collect::<String>();
    match state {
        ConnState::Error(e) => Some(first(e)),
        _ => None,
    }
}

impl GraphEditor {
    // ---- lookup ----

    pub(super) fn machine(&self, id: &MachineId) -> Option<&MachineConn> {
        self.machines.iter().find(|m| &m.id == id)
    }

    pub(super) fn machine_mut(&mut self, id: &MachineId) -> Option<&mut MachineConn> {
        self.machines.iter_mut().find(|m| &m.id == id)
    }

    /// This PC's own backend (always connected).
    pub(super) fn local_backend(&self) -> &Backend {
        self.machines[0].backend.as_ref().expect("this PC's backend")
    }

    /// The backend of the machine on screen. Never another machine's: `None` until it has one.
    pub(super) fn backend(&self) -> Option<&Backend> {
        self.machine(&self.active_machine).and_then(|m| m.backend.as_ref())
    }

    /// What each Claude setting last ran as on the machine on screen, never another's. `None`: its
    /// backend is older and doesn't tell (or hasn't answered yet); empty: nothing ran there yet.
    pub(super) fn claude_models(&self) -> Option<&[SeenModel]> {
        claude_models_of(&self.machines, &self.active_machine)
    }

    /// The machine on screen is reachable and a graph is attached: edits may go out.
    pub(super) fn can_edit(&self) -> bool {
        self.view == ViewState::Ready && self.machine(&self.active_machine).is_some_and(|m| m.connected())
    }

    /// Says why editing is blocked right now, if it is. For handlers of edit actions.
    pub(super) fn guard_edit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.can_edit() {
            // What this edit creates takes its ids from the range reserved with the backend.
            self.runtime.fill_id_pool(&mut self.graph);
            return true;
        }
        self.notice("지금은 편집할 수 없어요. 연결이 돌아오거나 그래프가 열리면 다시 시도하세요.");
        cx.notify();
        false
    }

    /// The drawer's terminal for the machine on screen, created on first use. An SSH machine
    /// gets an interactive `ssh` session there, started in the graph's workspace.
    pub(super) fn terminal(&mut self, cx: &mut Context<Self>) -> Entity<TerminalView> {
        if let Some(t) = self.terminals.get(&self.active_machine) {
            return t.clone();
        }
        let ws = self.graph.workspace.trim().to_string();
        let view = match self.machine(&self.active_machine).filter(|m| !m.is_local()) {
            Some(m) => {
                let shell = m.ssh_shell((!ws.is_empty()).then_some(ws));
                cx.new(|cx| TerminalView::new_ssh(shell, cx))
            }
            None => {
                let dir = workspace_dir(&self.graph);
                cx.new(|cx| TerminalView::new(dir, cx))
            }
        };
        self.terminals.insert(self.active_machine.clone(), view.clone());
        view
    }

    /// A console window in `dir` of the machine on screen: a local one here, an SSH session
    /// that starts in `dir` for a remote machine (never a local shell for a remote path).
    pub(super) fn open_terminal_at(&mut self, dir: String, cx: &mut Context<Self>) {
        self.open_terminal_on(self.active_machine.clone(), dir, cx);
    }

    /// Like [`Self::open_terminal_at`], for any machine.
    pub(super) fn open_terminal_on(&mut self, machine: MachineId, dir: String, cx: &mut Context<Self>) {
        match self.machine(&machine).filter(|m| !m.is_local()) {
            Some(m) => {
                let shell = m.ssh_shell(Some(dir).filter(|d| !d.trim().is_empty()));
                self.open_external_ssh_terminal_for(&shell, cx);
            }
            None => self.open_external_terminal_at(std::path::Path::new(&dir), cx),
        }
    }

    // ---- store changes ----

    /// A machine's store client and a copy of its graph list, if it is connected.
    fn store_for(&self, machine: &MachineId) -> Option<(StoreClient, StoreIndex)> {
        let m = self.machine(machine).filter(|m| m.connected())?;
        let store = m.backend.as_ref()?.store();
        let index = if *machine == self.active_machine { self.store_index.clone() } else { m.index.clone() };
        Some((store, index))
    }

    /// Takes in a graph list the backend just sent for `machine`.
    fn apply_index(&mut self, machine: &MachineId, index: StoreIndex) {
        if *machine == self.active_machine {
            self.store_index = index;
        } else if let Some(m) = self.machine_mut(machine) {
            m.index = index;
        }
    }

    /// Runs a store change for `machine` in the background. The backend's graph list in the
    /// answer replaces ours unless a newer change was sent meanwhile; `done` runs either way.
    pub(super) fn store_op<R: Send + 'static>(
        &mut self,
        machine: MachineId,
        op: impl FnOnce(&StoreClient, &mut StoreIndex) -> anyhow::Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, anyhow::Result<R>, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some((store, mut index)) = self.store_for(&machine) else {
            done(self, Err(anyhow::anyhow!("그 머신에 연결되어 있지 않아요")), cx);
            cx.notify();
            return;
        };
        let Some(m) = self.machine_mut(&machine) else { return };
        m.store_seq += 1;
        let (seq, epoch) = (m.store_seq, m.epoch);
        cx.spawn(async move |this, cx| {
            let (got, index) = cx
                .background_executor()
                .spawn(async move {
                    let got = op(&store, &mut index);
                    (got, index)
                })
                .await;
            this.update(cx, |this, cx| {
                let current = this.machine(&machine).is_some_and(|m| m.store_seq == seq && m.epoch == epoch);
                if got.is_ok() && current {
                    this.apply_index(&machine, index);
                }
                done(this, got, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- connections ----

    /// Connects every saved machine that should come up on its own.
    pub(super) fn connect_saved_machines(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<MachineId> = self
            .machines
            .iter()
            .filter(|m| !m.is_local() && m.cfg.auto_connect && m.state == ConnState::Off)
            .map(|m| m.id.clone())
            .collect();
        for id in ids {
            self.connect_machine(id, cx);
        }
    }

    /// Bootstraps the machine over SSH (starting its backend if needed) off the UI thread.
    /// Does nothing while an attempt is already running.
    pub(super) fn connect_machine(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let Some((epoch, cfg, step, cancel)) = self.machine_mut(&id).and_then(MachineConn::begin_connect) else {
            return;
        };
        // Questions from this attempt name the machine, so the dialog can say who is asking.
        let label = if cfg.label.trim().is_empty() { cfg.target.clone() } else { cfg.label.clone() };
        let askpass = self.askpass.as_ref().map(|a| a.env().with_machine(label));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let got =
                cx.background_executor()
                    .spawn(async move {
                        let on_step = |s| *step.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
                        let (backend, tunnel, info, found_cmd) =
                            machines::bootstrap_with_options(&cfg, on_step, askpass.as_ref(), Some(&cancel))?;
                        let index = backend.store().load_index().map_err(|e| {
                            ConnState::Error(format!("그래프 목록을 읽지 못했어요: {}", plain_error(&e)))
                        })?;
                        Ok::<_, ConnState>((backend, tunnel, info, found_cmd, index))
                    })
                    .await;
            this.update(cx, |this, cx| this.finish_machine_connect(id, epoch, got, cx)).ok();
        })
        .detach();
    }

    /// Copies connection progress from the background attempts (called every UI tick).
    pub(super) fn sync_connect_steps(&mut self) -> bool {
        let mut changed = false;
        for m in &mut self.machines {
            if m.state != ConnState::Connecting {
                continue;
            }
            let now = m.step_cell.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if now != m.step {
                m.step = now;
                changed = true;
            }
        }
        changed
    }

    /// Installs the missing backend over SSH, then reconnects with its absolute command path.
    pub(super) fn install_remote_machine(&mut self, id: &MachineId, cx: &mut Context<Self>) {
        let Some((epoch, cfg)) = self.machine_mut(id).and_then(MachineConn::begin_install) else { return };
        let id = id.clone();
        let root = self.store_root.clone();
        let (askpass, cancel) = self.install_auth(&id, &cfg);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move {
                    machines::install_remote_with_options(&cfg, &root, None, askpass.as_ref(), Some(&cancel))
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(m) = this.machine_mut(&id).filter(|m| m.epoch == epoch && m.state == ConnState::Installing)
                else {
                    return;
                };
                let label = m.label().to_string();
                match got {
                    Ok(path) => {
                        m.cfg.remote_cmd = Some(path);
                        m.state = ConnState::Off;
                        this.save_machine_cfgs();
                        this.notice(format!("{label}에 ai-graph를 설치했어요. 연결하는 중…"));
                        this.connect_machine(id, cx);
                    }
                    Err(error) => {
                        let error = format!("{error:#}");
                        m.state = ConnState::NotInstalled(error.clone());
                        if this.pending_open.as_ref().is_some_and(|p| p.machine == id) {
                            this.pending_open = None;
                        }
                        this.notice_error(format!("{label}: 원격 설치 실패: {error}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[allow(clippy::type_complexity)]
    fn finish_machine_connect(
        &mut self,
        id: MachineId,
        epoch: u64,
        got: Result<(Backend, Arc<SshTunnel>, ConnectInfo, Option<String>, StoreIndex), ConnState>,
        cx: &mut Context<Self>,
    ) {
        let active = id == self.active_machine;
        let Some(m) = self.machine_mut(&id).filter(|m| m.epoch == epoch) else {
            // A newer attempt or a disconnect won; this tunnel is not wanted.
            if let Ok((_, tunnel, ..)) = got {
                tunnel.stop();
            }
            return;
        };
        match got {
            Ok((backend, tunnel, info, found_cmd, index)) => {
                m.accept(backend, tunnel, &info);
                let found = found_cmd.filter(|c| m.cfg.remote_cmd.as_deref() != Some(c.as_str()));
                if let Some(cmd) = &found {
                    m.cfg.remote_cmd = Some(cmd.clone());
                }
                if !active {
                    m.index = index;
                }
                let label = m.label().to_string();
                if active {
                    self.reset_health(cx);
                }
                if found.is_some() {
                    self.save_machine_cfgs();
                }
                if info.proto_mismatch() {
                    self.notice(format!("{label}: 원격 ai-graph 버전이 달라요. 일부 기능이 맞지 않을 수 있어요."));
                }
                // Its SSH shell died with the old connection: the drawer gets a fresh one.
                if let Some(t) = self.terminals.get(&id).cloned()
                    && t.read(cx).exited()
                {
                    t.update(cx, |t, cx| t.restart(cx));
                }
                let pending = self.pending_open.take();
                match pending {
                    Some(p) if p.machine == id && p.nav_gen == self.nav_gen => self.open_graph(p.machine, p.graph, cx),
                    Some(p) if p.machine != id => self.pending_open = Some(p),
                    _ => {
                        // The machine on screen is back on a new tunnel: follow the same graph there.
                        if active && !matches!(self.view, ViewState::Loading(_)) {
                            let graph = self.graph_to_open_again();
                            self.open_graph(id, graph, cx);
                        }
                    }
                }
            }
            Err(state) => {
                m.reconnect.attempt_failed(&state, m.cfg.auto_connect, Instant::now(), crate::backoff::roll());
                m.state = state;
                m.step = None;
                if self.pending_open.as_ref().is_some_and(|p| p.machine == id) {
                    self.pending_open = None;
                }
            }
        }
        cx.notify();
    }

    /// Lost connection: keep showing what we had (read-only) and try again later.
    fn mark_dropped(&mut self, id: &MachineId, why: &str) {
        for note in self.left.disconnected(id) {
            self.notice_warn(note);
        }
        let Some(m) = self.machine_mut(id).filter(|m| m.state != ConnState::Installing) else { return };
        m.epoch = next_machine_epoch();
        m.stop_tunnel();
        m.status_in_flight = None;
        m.rtt_ms = None;
        m.state = m.reconnect.dropped(why, Instant::now(), crate::backoff::roll());
        // The graph on screen is mirrored over that tunnel: stop sending into it right away.
        if *id == self.active_machine
            && let Some(b) = self.runtime.binding()
        {
            b.mark_disconnected(why);
        }
    }

    /// What an install over SSH needs to log in like a connection does (password questions
    /// naming the machine) and to be stopped by "취소" or a disconnect.
    fn install_auth(&mut self, id: &MachineId, cfg: &MachineCfg) -> (Option<machines::AskpassEnv>, Arc<AtomicBool>) {
        let label = if cfg.label.trim().is_empty() { cfg.target.clone() } else { cfg.label.clone() };
        let askpass = self.askpass.as_ref().map(|a| a.env().with_machine(label));
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(m) = self.machine_mut(id) {
            m.cancel_connect();
            m.cancel = Some(cancel.clone());
        }
        (askpass, cancel)
    }

    /// "취소" while connecting or installing: kills its `ssh` and leaves the machine off.
    pub(super) fn stop_connecting(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let Some(m) =
            self.machine_mut(&id).filter(|m| matches!(m.state, ConnState::Connecting | ConnState::Installing))
        else {
            return;
        };
        m.cancel_connect();
        m.epoch = next_machine_epoch();
        m.state = ConnState::Off;
        m.step = None;
        m.reconnect.cancel();
        if self.pending_open.as_ref().is_some_and(|p| p.machine == id) {
            self.pending_open = None;
        }
        cx.notify();
    }

    /// The PC woke from sleep: tunnels are likely dead and retry timers far off. Check every
    /// connected machine now and retry the dropped ones without waiting for their backoff.
    pub(super) fn on_wake(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        for m in self.machines.iter_mut().filter(|m| !m.is_local()) {
            m.reconnect.woke(&m.state, m.cfg.auto_connect, now);
        }
        self.poll_machines(cx);
    }

    /// Replaces the remote machine's backend with this app's version: install over SSH, stop the
    /// old daemon (its agents' work is saved for a resume), then reconnect, which starts the new one.
    pub(super) fn update_remote_daemon(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let Some(m) = self.machine_mut(&id).filter(|m| !m.is_local() && m.connected()) else { return };
        // The card offers it only then, but never put a newer remote back to this app's version
        // (docs/app-update-spec.md 7).
        let action = super::remote_backend_card::remote_action_of(m);
        if !action.updates_remote() {
            let why = action.note(crate::release::APP_VERSION);
            self.notice_warn(why.unwrap_or_else(|| "원격 백엔드가 이미 이 앱과 같은 버전이에요.".to_string()));
            cx.notify();
            return;
        }
        let Some(m) = self.machine_mut(&id) else { return };
        let backend = m.backend.clone();
        m.epoch = next_machine_epoch();
        m.state = ConnState::Installing;
        m.reconnect.cancel();
        m.status_in_flight = None;
        let (epoch, cfg, label) = (m.epoch, m.cfg.clone(), m.label().to_string());
        let root = self.store_root.clone();
        let (askpass, cancel) = self.install_auth(&id, &cfg);
        self.notice(format!("{label}의 ai-graph를 업데이트하는 중이에요…"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move {
                    // Stopping it now would cut off the install or update of a CLI there.
                    if let Some(h) = backend.as_ref().and_then(|b| b.health().ok())
                        && let Some((cli, what)) = h.running_job()
                    {
                        anyhow::bail!("{cli} CLI {what}가 진행 중이에요. 끝난 뒤 다시 시도해 주세요");
                    }
                    let path =
                        machines::install_remote_with_options(&cfg, &root, None, askpass.as_ref(), Some(&cancel))?;
                    // One that is already gone is fine, one that refuses still runs the old version.
                    if let Some(Err(e)) = backend.map(|b| b.shutdown())
                        && e.is::<crate::remote::RemoteApiError>()
                    {
                        anyhow::bail!(
                            "새 버전은 설치했지만 실행 중인 백엔드를 바꾸지 못했어요: {}",
                            super::api_message(&e)
                        );
                    }
                    // Give the old daemon a moment to save and release its port.
                    std::thread::sleep(Duration::from_millis(1500));
                    Ok::<_, anyhow::Error>(path)
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(m) = this.machine_mut(&id).filter(|m| m.epoch == epoch) else { return };
                m.stop_tunnel();
                match got {
                    Ok(path) => {
                        m.cfg.remote_cmd = Some(path);
                        m.state = ConnState::Off;
                        this.save_machine_cfgs();
                        this.notice(format!("{label}를 업데이트했어요. 다시 연결하는 중…"));
                    }
                    Err(e) => {
                        m.state = ConnState::Off;
                        this.notice_error(format!("{label} 업데이트 실패: {}", plain_error(&e)));
                    }
                }
                this.connect_machine(id, cx);
            })
            .ok();
        })
        .detach();
    }

    /// "지금 다시 연결": skip the wait.
    pub(super) fn reconnect_now(&mut self, id: MachineId, cx: &mut Context<Self>) {
        if let Some(m) = self.machine_mut(&id) {
            m.reconnect.retry_now();
        }
        self.connect_machine(id, cx);
    }

    /// Every ~2 s: notice dropped tunnels, retry when due, refresh every connected machine.
    pub(super) fn poll_machines(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut dropped = Vec::new();
        let mut retry = Vec::new();
        let mut refresh = Vec::new();
        for m in &self.machines {
            let tunnel_alive = m.tunnel.as_ref().map(|t| t.is_alive());
            match m.reconnect.poll_action(&m.state, tunnel_alive, now) {
                PollAction::Drop => dropped.push(m.id.clone()),
                PollAction::Refresh => refresh.push(m.id.clone()),
                PollAction::Retry => retry.push(m.id.clone()),
                PollAction::Nothing => {}
            }
        }
        for id in dropped {
            self.mark_dropped(&id, "SSH 연결이 끊겼어요.");
            cx.notify();
        }
        for id in retry {
            self.connect_machine(id, cx);
        }
        for id in refresh {
            self.refresh_machine_status(id, cx);
        }
        self.follow_shown_graph(cx);
        self.send_left(cx);
    }

    /// Whether the graph on screen comes over a connection its machine has no more.
    fn shown_over_old_connection(&self) -> bool {
        let machine = self.machine(&self.active_machine);
        let now = machine.filter(|m| m.connected()).and_then(|m| m.backend.as_ref()).map(|b| b.client.port());
        self.runtime.binding().is_some_and(|b| Some(b.client.port()) != now)
    }

    /// Its machine came back while another graph was being opened, and that one didn't come: the
    /// graph on screen looks alive but hangs on the old connection. Opens it over the new one. A
    /// graph that waits for its machine goes on waiting.
    fn follow_shown_graph(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() || !self.shown_over_old_connection() {
            return;
        }
        let waiting = self.pending_open.take();
        self.open_graph(self.active_machine.clone(), Some(self.active_graph_id.clone()), cx);
        self.pending_open = waiting.map(|p| PendingOpen { nav_gen: self.nav_gen, ..p });
    }

    /// Has what the graph on screen didn't send go out over the next connection, whatever is
    /// opened there and however long that takes.
    fn keep_shown_unsent(&mut self) {
        if self.shown_over_old_connection() {
            let shown = self.shown_graph();
            if let Some(note) = self.left.keep(shown) {
                self.notice_warn(note);
            }
        }
    }

    /// Sends what graphs no longer on screen still had to send, over their machine's present
    /// connection, and tells what became of it.
    fn send_left(&mut self, cx: &mut Context<Self>) {
        for note in self.left.settle() {
            self.tell_left(note);
            cx.notify();
        }
        // A graph the user waits for comes first.
        if matches!(self.view, ViewState::Loading(_)) {
            return;
        }
        let machines = &self.machines;
        let client = |id: &MachineId| {
            let m = machines.iter().find(|m| m.id == *id && m.connected())?;
            m.backend.as_ref().map(|b| b.client.clone())
        };
        for due in self.left.due(Instant::now(), |id| client(id).map(|c| c.port())) {
            let Some(client) = client(&due.machine) else { continue };
            cx.spawn(async move |this, cx| {
                let graph = due.graph;
                let got =
                    cx.background_executor().spawn(async move { AgentRuntime::attach_to_send(client, &graph) }).await;
                this.update(cx, |this, cx| {
                    if let Some(note) = this.left.opened(due.key, got, Instant::now()) {
                        this.tell_left(note);
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn tell_left(&mut self, note: LeftNote) {
        match note {
            LeftNote::Saved(said) => self.notice(said),
            LeftNote::Problem(said) => self.notice_error(said),
        }
    }

    /// The graph on screen, as [`crate::runtime::left`] keeps it.
    fn shown_graph(&self) -> Shown {
        Shown {
            machine: self.active_machine.clone(),
            label: self.machine(&self.active_machine).map_or_else(String::new, |m| m.label().to_string()),
            graph: self.active_graph_id.clone(),
            name: self.active_graph_name(),
            rt: self.runtime.clone(),
        }
    }

    /// Whether the app may end: not the first time when something can't be saved now. `again` says
    /// how the user goes on anyway.
    pub(super) fn may_lose_unsent(&mut self, again: &str, cx: &mut Context<Self>) -> bool {
        let mut unsaved = self.left.unsaved();
        if let Some(what) = self.runtime.binding().filter(|b| !b.is_connected()).and_then(|b| b.unsent_summary()) {
            // The one on screen may be kept there already.
            let shown = format!("'{}' ({what})", self.active_graph_name());
            if !unsaved.contains(&shown) {
                unsaved.push(shown);
            }
        }
        if unsaved.is_empty() || self.close_warned.is_some_and(|t| t.elapsed() < CLOSE_AGAIN) {
            return true;
        }
        self.close_warned = Some(Instant::now());
        self.notice_warn(format!(
            "아직 저장하지 못한 변경이 있어요: {}. 지금 끝내면 사라져요. {again}",
            unsaved.join(", ")
        ));
        cx.notify();
        false
    }

    /// Fetches one machine's per-graph activity and graph list, off the UI thread.
    fn refresh_machine_status(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let Some(m) = self.machine_mut(&id) else { return };
        if m.status_in_flight == Some(m.epoch) {
            return;
        }
        let Some(backend) = m.backend.clone() else { return };
        let (epoch, seq) = (m.epoch, m.store_seq);
        m.status_in_flight = Some(epoch);
        cx.spawn(async move |this, cx| {
            let sent = Instant::now();
            let got = cx.background_executor().spawn(async move { backend.graphs_status() }).await;
            let took = sent.elapsed();
            this.update(cx, |this, cx| {
                let active = id == this.active_machine;
                let Some(m) = this.machine_mut(&id).filter(|m| m.epoch == epoch) else { return };
                m.status_in_flight = None;
                let v = match got {
                    Ok(v) => {
                        m.reconnect.poll_ok();
                        m.rtt_ms = Some(took.as_millis().min(u32::MAX as u128) as u32);
                        v
                    }
                    // Something else of it is coming in (a large graph): slow, not gone.
                    Err(e) if m.backend.as_ref().is_some_and(|b| b.client.held_up(&e, sent)) => return,
                    Err(_) => {
                        let remote = !m.is_local();
                        if m.reconnect.poll_failed(remote) {
                            this.mark_dropped(&id, "원격 백엔드가 응답하지 않아요.");
                            cx.notify();
                        }
                        return;
                    }
                };
                // A store change sent after this poll started has the newer list.
                let fresh_index = m.store_seq == seq;
                let status = v["status"].as_object().cloned();
                let blocks = super::attention::parse_blocks(&v);
                m.blocks = blocks.clone();
                m.sends_blocks = Some(v.get("blocks").is_some());
                m.claude_models = parse_claude_models(&v);
                m.claude_quota = parse_claude_quota(&v);
                // The inbox reads `/api/inbox` when this says it changed (ask-user spec 4).
                let for_inbox = v.clone();
                if active {
                    this.apply_active_status(v, fresh_index);
                } else {
                    if let Some(map) = v["status"].as_object() {
                        m.status = map.clone().into_iter().collect();
                        m.unread.observe_background("", &m.status);
                    }
                    if fresh_index && let Ok(index) = serde_json::from_value::<StoreIndex>(v["index"].clone()) {
                        m.index = index;
                    }
                }
                if let Some(status) = status {
                    this.watch_attention(&id, epoch, &status, &blocks);
                }
                this.inbox_take_graphs(&id, &for_inbox, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Takes in `/api/graphs` for the machine on screen.
    fn apply_active_status(&mut self, v: serde_json::Value, fresh_index: bool) {
        if let Some(map) = v["status"].as_object() {
            // A graph that just started failing to save is worth a toast, once.
            for (id, err) in super::health_ui::save_errors(map) {
                if self.graph_save_error(&id).is_none() {
                    let name = self.store_index.graph(&id).map_or_else(|| id.clone(), |m| m.name.clone());
                    self.notice_error(format!("'{name}' 저장 실패: {err}"));
                }
            }
            self.graph_status = map.clone().into_iter().collect();
            self.unread.observe_background(&self.active_graph_id, &self.graph_status);
        }
        if fresh_index
            && let Ok(index) = serde_json::from_value::<StoreIndex>(v["index"].clone())
            && index != self.store_index
            && self.renaming_graph.is_none()
        {
            self.store_index = index;
        }
    }

    pub(super) fn disconnect_machine(&mut self, id: MachineId, cx: &mut Context<Self>) {
        if id == MachineId::Local {
            return;
        }
        if id == self.active_machine {
            // Leave right away so nothing on screen still points at this machine.
            self.commit_view(MachineId::Local, None, cx);
            self.open_graph(MachineId::Local, None, cx);
        }
        self.forget_phone(&id, cx);
        if let Some(m) = self.machine_mut(&id) {
            m.disconnect();
        }
        for note in self.left.disconnected(&id) {
            self.notice_warn(note);
        }
        self.terminals.remove(&id);
        if self.pending_open.as_ref().is_some_and(|p| p.machine == id) {
            self.pending_open = None;
        }
        cx.notify();
    }

    pub(super) fn remove_machine(&mut self, id: MachineId, cx: &mut Context<Self>) {
        self.disconnect_machine(id.clone(), cx);
        for note in self.left.forget_machine(&id) {
            self.notice_error(note);
        }
        self.machines.retain(|m| m.id != id || m.is_local());
        self.attention.forget_machine(&id);
        self.inbox_forget_machine(&id, cx);
        self.model_lists.forget(&id);
        // A machine added later under the same name starts clean.
        self.viewports.retain(|(m, _), _| *m != id);
        self.chat_drafts.retain(|(m, _, _), _| *m != id);
        self.machine_confirm_delete = None;
        self.save_machine_cfgs();
        cx.notify();
    }

    pub(super) fn toggle_machine_collapsed(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let Some(m) = self.machine_mut(&id) else { return };
        if m.is_local() {
            m.local_collapsed = !m.local_collapsed;
        } else {
            m.cfg.collapsed = !m.cfg.collapsed;
            self.save_machine_cfgs();
        }
        cx.notify();
    }

    pub(super) fn save_machine_cfgs(&mut self) {
        let list: Vec<MachineCfg> = self.machines.iter().filter(|m| !m.is_local()).map(|m| m.cfg.clone()).collect();
        if let Err(e) = machines::save_machines(&self.store_root, &list) {
            self.notice_error(format!("머신 목록을 저장하지 못했어요: {e:#}"));
        }
    }

    /// Adds a machine (empty `id`) or replaces a saved one, saves the list and connects.
    pub(super) fn save_machine_cfg(&mut self, cfg: MachineCfg, cx: &mut Context<Self>) -> MachineId {
        let existing = self.machines.iter().position(|m| !m.is_local() && !cfg.id.is_empty() && m.cfg.id == cfg.id);
        let id = match existing {
            Some(i) => {
                let id = self.machines[i].id.clone();
                // A new name or fold state needs no new connection (nor another password).
                if !same_connection(&self.machines[i].cfg, &cfg) {
                    self.disconnect_machine(id.clone(), cx);
                    self.model_lists.forget(&id);
                } else if self.machines[i].connected() {
                    self.machines[i].cfg = cfg;
                    self.save_machine_cfgs();
                    return id;
                }
                if let Some(m) = self.machine_mut(&id) {
                    m.cfg = cfg;
                }
                id
            }
            None => {
                let saved: Vec<MachineCfg> =
                    self.machines.iter().filter(|m| !m.is_local()).map(|m| m.cfg.clone()).collect();
                let slug =
                    machines::slug_for(if cfg.label.trim().is_empty() { &cfg.target } else { &cfg.label }, &saved);
                let m = MachineConn::remote(MachineCfg { id: slug, ..cfg });
                let id = m.id.clone();
                self.machines.push(m);
                id
            }
        };
        self.save_machine_cfgs();
        self.connect_machine(id.clone(), cx);
        id
    }

    // ---- switching ----

    /// Shows `graph` (or the machine's last / active / first graph) from `machine`, in the
    /// background. Connects the machine first when needed and opens the graph once it is up,
    /// unless the user has gone elsewhere by then.
    pub(super) fn open_graph(&mut self, machine: MachineId, graph: Option<String>, cx: &mut Context<Self>) {
        self.pending_budget_action = None;
        self.nav_gen += 1;
        let nav_gen = self.nav_gen;
        self.pending_open = None;
        if matches!(self.pending_delete, Some(PendingDelete::Graph(..))) {
            self.pending_delete = None;
        }
        let Some(m) = self.machine(&machine) else { return };
        let label = m.label().to_string();
        let Some(backend) = m.backend.clone().filter(|_| m.connected()) else {
            let busy = matches!(m.state, ConnState::Connecting | ConnState::Installing);
            self.pending_open = Some(PendingOpen { nav_gen, machine: machine.clone(), graph });
            if !busy {
                self.connect_machine(machine, cx);
            }
            self.notice(format!("{label}에 연결하는 중이에요. 연결되면 바로 열어요."));
            // The graph that was being opened isn't any more.
            if matches!(self.view, ViewState::Loading(_)) {
                self.view = self.view_to_return_to();
            }
            cx.notify();
            return;
        };
        let on_screen = machine == self.active_machine;
        let index = if on_screen { &self.store_index } else { &m.index };
        let last = if on_screen { Some(self.active_graph_id.clone()) } else { m.last_graph.clone() };
        let target = graph
            .or_else(|| last.filter(|g| index.graph(g).is_some()))
            .or_else(|| index.active_graph.clone().filter(|g| index.graph(g).is_some()))
            .or_else(|| index.graphs.first().map(|g| g.id.clone()));
        let epoch = m.epoch;
        let Some(target) = target else {
            self.commit_view(machine, None, cx);
            return;
        };
        // Already showing it, attached through this very connection: nothing to do.
        let bound_here = self.runtime.binding().is_some_and(|b| b.client.port() == backend.client.port());
        if on_screen && target == self.active_graph_id && self.view == ViewState::Ready && bound_here {
            return;
        }
        let name = index.graph(&target).map_or_else(|| "그래프".to_string(), |g| g.name.clone());
        let loading = ViewState::Loading(if on_screen {
            format!("'{name}' 여는 중…")
        } else {
            format!("{label} · '{name}' 여는 중…")
        });
        let client = backend.client.clone();
        // What to go back to if it doesn't open: never another graph's "여는 중…", which this ends.
        let left = std::mem::replace(&mut self.view, loading);
        if !matches!(left, ViewState::Loading(_)) {
            self.settled_view = Some(left);
        }
        cx.notify();
        let wanted = target.clone();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { AgentRuntime::attach(client, &wanted) }).await;
            this.update(cx, |this, cx| {
                let wanted = this.nav_gen == nav_gen;
                let same_connection = this.machine(&machine).is_some_and(|m| m.epoch == epoch);
                if !wanted || !same_connection {
                    if let Ok(rt) = got {
                        rt.shutdown();
                    }
                    if wanted {
                        this.reopen_on_new_connection(machine, target, cx);
                    }
                    return;
                }
                match got {
                    Ok(rt) => this.commit_view(machine, Some((target, rt)), cx),
                    Err(e) => this.open_failed(machine, target, e, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// The view to show when the graph being opened doesn't come.
    fn view_to_return_to(&self) -> ViewState {
        self.settled_view
            .clone()
            .unwrap_or_else(|| ViewState::Unavailable("여는 도중에 멈췄어요. 다시 시도해 주세요".into()))
    }

    /// The connection was lost or replaced while `graph` was being opened over it: opens it over the
    /// next one, unless none is coming (the user disconnected the machine).
    fn reopen_on_new_connection(&mut self, machine: MachineId, graph: String, cx: &mut Context<Self>) {
        self.view = self.view_to_return_to();
        self.keep_shown_unsent();
        cx.notify();
        let Some(m) = self.machine(&machine) else { return };
        if m.connected() {
            self.open_graph(machine, Some(graph), cx);
        } else if m.reconnect.retry_in(Instant::now()).is_some()
            || matches!(m.state, ConnState::Connecting | ConnState::Installing)
        {
            let label = m.label().to_string();
            self.pending_open = Some(PendingOpen { nav_gen: self.nav_gen, machine, graph: Some(graph) });
            self.notice(format!("{label}에 다시 연결하는 중이에요. 연결되면 바로 열어요."));
        } else if m.state != ConnState::Off {
            self.notice_error("그래프를 불러오지 못했어요: 연결이 끊겼어요. 다시 연결한 뒤 열어 주세요");
        }
    }

    /// Opening a graph failed: a deleted graph falls back to another one (or the empty view);
    /// anything else leaves an "unavailable" view on that machine with a retry.
    fn open_failed(&mut self, machine: MachineId, target: String, e: anyhow::Error, cx: &mut Context<Self>) {
        let gone = e.downcast_ref::<RemoteApiError>().is_some_and(|e| e.status == 404);
        if gone {
            let on_screen = machine == self.active_machine;
            let other = {
                let index = if on_screen { Some(&self.store_index) } else { self.machine(&machine).map(|m| &m.index) };
                index.and_then(|i| i.graphs.iter().find(|g| g.id != target).map(|g| g.id.clone()))
            };
            if let Some(m) = self.machine_mut(&machine) {
                m.last_graph = None;
            }
            match other {
                Some(g) => self.open_graph(machine, Some(g), cx),
                None => self.commit_view(machine, None, cx),
            }
            return;
        }
        let msg = format!("그래프를 불러오지 못했어요: {}", plain_error(&e));
        if machine == self.active_machine {
            self.view = ViewState::Unavailable(msg);
            self.failed_graph = Some(target);
            self.keep_shown_unsent();
        } else {
            // Stay where we were; the other machine's graph just didn't open.
            self.view = self.view_to_return_to();
            self.notice_error(msg);
        }
        cx.notify();
    }

    /// The window's first moments, off the UI thread: read the graph list, open the folder given
    /// on the command line, then show a graph (or the first-run setup when there is none).
    pub(super) fn start_up(&mut self, machine: MachineId, open_workspace: Option<String>, cx: &mut Context<Self>) {
        self.refresh_backend_settings(cx);
        let target = machine.clone();
        self.store_op(
            machine,
            move |s, i| {
                *i = s.load_index()?;
                let mut notes = Vec::new();
                let mut graph = None;
                if let Some(ws) = open_workspace.as_deref() {
                    match s.open_workspace(i, ws) {
                        Ok(id) => {
                            graph = Some(id);
                            notes.push(format!("워크스페이스를 열었어요: {ws}"));
                        }
                        Err(e) => notes.push(format!("워크스페이스를 열지 못했어요: {}", plain_error(&e))),
                    }
                }
                Ok((graph, notes))
            },
            move |this, got, cx| {
                let graph = match got {
                    Ok((graph, notes)) => {
                        for n in notes {
                            this.notice(n);
                        }
                        graph
                    }
                    Err(e) => {
                        this.notice_error(format!("그래프 목록을 읽지 못했어요: {}", plain_error(&e)));
                        None
                    }
                };
                this.open_graph(target, graph, cx);
            },
            cx,
        );
    }

    /// "다시 시도" on an unavailable view.
    pub(super) fn retry_view(&mut self, cx: &mut Context<Self>) {
        let graph = self.graph_to_open_again();
        self.open_graph(self.active_machine.clone(), graph, cx);
    }

    /// The graph `다시 시도` or a new connection of the machine on screen opens.
    fn graph_to_open_again(&self) -> Option<String> {
        graph_to_open_again(&self.view, self.failed_graph.as_deref(), &self.active_graph_id)
    }

    /// Puts `machine` on screen in one step: its backend, store, graph list, runtime and view
    /// change together. `None` shows the machine with no graph (the empty view).
    fn commit_view(&mut self, machine: MachineId, shown: Option<(String, AgentRuntime)>, cx: &mut Context<Self>) {
        let (target, runtime, view) = match shown {
            Some((t, rt)) => (t, rt, ViewState::Ready),
            None => (String::new(), AgentRuntime::inert(), ViewState::Empty),
        };
        let Some(i) = self.machines.iter().position(|m| m.id == machine) else { return };
        let before = self.shown_graph();
        self.renaming_graph = None;
        self.stash_chat_draft(cx);
        let same_machine = machine == self.active_machine;
        let prev_machine = std::mem::replace(&mut self.active_machine, machine.clone());
        let prev_graph = std::mem::replace(&mut self.active_graph_id, target.clone());
        if !prev_graph.is_empty() {
            self.viewports.insert((prev_machine.clone(), prev_graph.clone()), self.viewport);
        }
        if !same_machine {
            // The machine we leave keeps its live state; the one we enter hands its copy over.
            let index = std::mem::take(&mut self.store_index);
            let status = std::mem::take(&mut self.graph_status);
            let unread = std::mem::take(&mut self.unread);
            if let Some(p) = self.machine_mut(&prev_machine) {
                p.index = index;
                p.status = status;
                p.unread = unread;
                p.last_graph = Some(prev_graph).filter(|g| !g.is_empty());
            }
            let m = &mut self.machines[i];
            self.store_index = std::mem::take(&mut m.index);
            self.graph_status = std::mem::take(&mut m.status);
            self.unread = std::mem::take(&mut m.unread);
        }
        let m = &self.machines[i];
        let label = m.label().to_string();
        let local = m.is_local();
        let backend = m.backend.clone();
        self.runtime = runtime;
        // A new connection counts its own refused pushes from zero.
        self.graph_rejections_seen = self.runtime.binding().map_or(0, |b| b.graph_rejections());
        // What didn't get out of the graph before goes now if this is the same one on a new
        // connection; otherwise as soon as its machine can be reached (`send_left`).
        let unsaved = self.left.switch(before, &machine, &target, &self.runtime);
        self.view = view;
        self.failed_graph = None;
        if let Some(b) = &backend {
            self.store = b.store();
        }
        if !target.is_empty() {
            let id = target.clone();
            self.store_op(machine.clone(), move |s, i| s.set_active(i, Some(id)), |_, _, _| {}, cx);
        }
        // Images in this machine's chat come through its backend (a new tunnel after a reconnect too).
        let remote = match (&self.active_machine, &backend) {
            (MachineId::Remote(id), Some(b)) => Some((id.clone(), b.clone())),
            _ => None,
        };
        super::remote_images::set_machine(remote, &self.store_root);
        if !same_machine {
            if let Some(m) = self.machine(&self.active_machine) {
                let (id, epoch) = (m.id.clone(), m.epoch);
                self.model_lists.machine(id, epoch).invalidate();
            }
            self.confirm_remote_update = None;
            self.remote_log = None;
            self.refresh_backend_settings(cx);
            self.reset_health(cx);
        }
        self.poll_models(cx);
        let key = (machine, target);
        self.fit_pending = !self.viewports.contains_key(&key);
        self.viewport = self.viewports.get(&key).copied().unwrap_or_default();
        {
            (self.graph, self.graph_rev) = self.runtime.editor_graph();
            let s = self.runtime.lock();
            self.unread.on_switch_graph(&self.active_graph_id, &s);
        }
        self.note_graph_loaded();
        self.active_seen_version = self.runtime.version();
        // Another graph's budget is taken in as it is; only later crossings are announced.
        self.baseline_budget();
        self.path = None;
        self.follow_workspace_in_terminal(cx);
        self.reset_view_state();
        self.reload_budget_inputs(cx);
        self.restore_chat_draft(cx);
        if !same_machine {
            self.notice(if local {
                "이 PC로 돌아왔어요.".to_string()
            } else {
                format!("{label}의 그래프를 보고 있어요.")
            });
        }
        if let Some(note) = unsaved {
            self.notice_warn(note);
        }
        self.complete_pending_toast_nav(cx);
        self.complete_pending_budget_action(cx);
        // The graph just opened may not be in the last health answer (runtime-defaults 3.7).
        self.recheck_defaults(cx);
        cx.notify();
    }

    /// Fetches the backend's settings for the machine on screen, off the UI thread.
    pub(super) fn refresh_backend_settings(&mut self, cx: &mut Context<Self>) {
        let Some(backend) = self.backend().cloned() else { return };
        let machine = self.active_machine.clone();
        // Another machine's, or not yet read: nothing is saved until they come.
        self.backend_settings_read = false;
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.settings() }).await;
            this.update(cx, |this, cx| {
                if this.active_machine == machine {
                    this.backend_settings_read = got.is_ok();
                    this.backend_settings = got.unwrap_or_default();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    // ---- what the canvas area shows besides a graph ----

    /// A bar over the canvas when the machine on screen is not reachable.
    pub(super) fn render_connection_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.machine(&self.active_machine).filter(|m| !m.is_local() && !m.connected())?;
        let label = m.label().to_string();
        let (icon, color, text) = match &m.state {
            ConnState::Connecting => {
                ("◐", AMBER, format!("{label}에 다시 연결하는 중… {}", m.step.as_ref().map_or("", |s| s.label())))
            }
            ConnState::Installing => ("◐", ACCENT, format!("{label}에 ai-graph를 설치하는 중…")),
            ConnState::AuthErr(_) => ("🔒", RED, format!("{label} · SSH 인증이 필요해요")),
            ConnState::NotInstalled(_) => ("!", RED, format!("{label}에 ai-graph가 없어요")),
            ConnState::Off => ("○", MUTED, format!("{label} 연결이 꺼져 있어요")),
            ConnState::Error(e) => {
                let when = match m.retry_in() {
                    Some(s) => format!(" · {s}초 후 다시 시도"),
                    None if m.reconnect.interactive_auth => {
                        " · [지금 다시 연결]을 누르면 비밀번호를 물어요".to_string()
                    }
                    None => String::new(),
                };
                ("⚠", RED, format!("{label} 연결 끊김{when} — {}", e.lines().next().unwrap_or("")))
            }
            ConnState::Connected { .. } => return None,
        };
        let id = m.id.clone();
        let (id_retry, id_fix, id_stop) = (id.clone(), id.clone(), id.clone());
        let connecting = m.state == ConnState::Connecting;
        let fixable = matches!(m.state, ConnState::AuthErr(_) | ConnState::NotInstalled(_));
        let can_retry = !matches!(m.state, ConnState::Connecting | ConnState::Installing);
        let btn = |key: &'static str, text: &'static str| {
            div()
                .id(key)
                .flex_none()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_color(rgb(BORDER))
                .text_size(px(11.))
                .text_color(rgb(TEXT))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISED)))
                .child(text)
        };
        Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(alpha(color, 0x1c))
                .border_b_1()
                .border_color(alpha(color, 0x55))
                .child(div().flex_none().text_color(rgb(color)).child(icon))
                .child(div().flex_1().min_w_0().one_line().text_xs().text_color(rgb(TEXT)).child(text))
                .child(div().flex_none().text_size(px(10.5)).text_color(rgb(FAINT)).child(
                    if self.runtime.binding().is_some_and(|b| b.unsent()) {
                        "보내지 못한 변경은 다시 연결되면 보내요 · 편집은 잠시 막혀 있어요"
                    } else {
                        "편집은 잠시 막혀 있어요"
                    },
                ))
                .when(can_retry, |d| {
                    d.child(btn("banner-retry", "지금 다시 연결").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.reconnect_now(id_retry.clone(), cx);
                        },
                    )))
                })
                .when(connecting, |d| {
                    d.child(btn("banner-stop", "취소").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.stop_connecting(id_stop.clone(), cx);
                    })))
                })
                .when(fixable, |d| {
                    d.child(btn("banner-fix", "인증/설치 설정").on_click(cx.listener(
                        move |this, _: &ClickEvent, w, cx| {
                            this.open_machine_dialog(Some(id_fix.clone()), w, cx);
                        },
                    )))
                })
                .child(btn("banner-home", "이 PC로").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.open_graph(MachineId::Local, None, cx);
                })))
                .into_any_element(),
        )
    }

    /// Covers the canvas when it shows no editable graph: loading, empty, unavailable, or the
    /// machine dropped (then the graph stays visible behind a light veil and can't be changed).
    pub(super) fn render_view_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let label = self.machine(&self.active_machine).map(|m| m.label().to_string()).unwrap_or_default();
        let card = |title: String, body: String| {
            div()
                .max_w(px(420.))
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .px_6()
                .py_5()
                .rounded_lg()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(title))
                .child(div().text_xs().text_color(rgb(MUTED)).text_center().child(body))
        };
        let button = |key: &'static str, text: &'static str| {
            div()
                .id(key)
                .mt_1()
                .px_3()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(alpha(ACCENT, 0x88))
                .text_xs()
                .text_color(rgb(ACCENT))
                .cursor_pointer()
                .hover(|s| s.bg(alpha(ACCENT, 0x18)))
                .child(text)
        };
        let (content, solid): (AnyElement, bool) = match &self.view {
            ViewState::Loading(what) => {
                (card(what.clone(), "잠시만요. 그동안 이전 화면은 바꿀 수 없어요.".into()).into_any_element(), false)
            }
            ViewState::Empty if self.needs_setup() => (self.render_first_run(&label, cx), true),
            ViewState::Empty => {
                let ws = self.store_index.workspaces.first().map(|w| w.path.clone()).unwrap_or_default();
                (
                    card(
                        format!("{label}에는 아직 그래프가 없어요"),
                        "새 그래프를 만들거나 폴더를 워크스페이스로 추가하세요.".into(),
                    )
                    .child(button("empty-new-graph", "새 그래프 만들기").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.create_graph_on(this.active_machine.clone(), ws.clone(), cx);
                        },
                    )))
                    .into_any_element(),
                    true,
                )
            }
            ViewState::Unavailable(msg) => (
                card("그래프를 열 수 없어요".into(), msg.clone())
                    .child(
                        button("view-retry", "다시 시도")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.retry_view(cx))),
                    )
                    .into_any_element(),
                true,
            ),
            ViewState::Ready if !self.can_edit() => (div().into_any_element(), false),
            ViewState::Ready => return None,
        };
        Some(
            div()
                .id("view-overlay")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(if solid { rgb(BG) } else { alpha(BG, 0x88) })
                // Swallow clicks and drags so nothing behind it changes.
                .occlude()
                .child(content)
                .into_any_element(),
        )
    }

    /// A machine row's small action button.
    pub(super) fn machine_action(
        &self,
        id: SharedString,
        label: &'static str,
        danger: bool,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex_none()
            .min_w(px(18.))
            .h(px(18.))
            .px_0p5()
            .rounded_sm()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.))
            .text_color(rgb(FAINT))
            .cursor_pointer()
            .hover(move |s| {
                if danger { s.bg(alpha(RED, 0x22)).text_color(rgb(RED)) } else { s.bg(rgb(BG)).text_color(rgb(TEXT)) }
            })
            .child(label)
    }
}

/// How long after the warning closing the window again closes it.
const CLOSE_AGAIN: Duration = Duration::from_secs(30);

/// See `GraphEditor::graph_to_open_again`: the graph that failed while the view says so, not the one
/// shown before it.
fn graph_to_open_again(view: &ViewState, failed: Option<&str>, shown: &str) -> Option<String> {
    let failed = failed.filter(|_| matches!(view, ViewState::Unavailable(_)));
    Some(failed.unwrap_or(shown)).filter(|g| !g.is_empty()).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Request 597: `다시 시도` is about the graph that didn't open.
    #[test]
    fn trying_again_opens_the_graph_that_failed_not_the_one_before() {
        let gone = ViewState::Unavailable("x".into());
        assert_eq!(graph_to_open_again(&gone, Some("b"), "a").as_deref(), Some("b"));
        assert_eq!(graph_to_open_again(&gone, None, "a").as_deref(), Some("a"));
        assert_eq!(graph_to_open_again(&ViewState::Ready, Some("b"), "a").as_deref(), Some("a"));
        assert_eq!(graph_to_open_again(&gone, None, ""), None, "the machine's own choice");
    }

    #[test]
    fn renaming_or_folding_a_machine_keeps_its_connection() {
        let a = MachineCfg {
            id: "w".into(),
            label: "Work".into(),
            target: "me@box".into(),
            ssh_port: Some(22),
            ..Default::default()
        };
        assert!(same_connection(&a, &MachineCfg { label: "Renamed".into(), collapsed: true, ..a.clone() }));
        assert!(!same_connection(&a, &MachineCfg { target: "me@other-host".into(), ..a.clone() }));
        assert!(!same_connection(&a, &MachineCfg { ssh_port: Some(2222), ..a.clone() }));
        assert!(!same_connection(&a, &MachineCfg { proxy_jump: Some("bastion".into()), ..a.clone() }));
        assert!(!same_connection(&a, &MachineCfg { identity_file: Some("k".into()), ..a.clone() }));
    }

    #[test]
    fn round_trips_get_a_color_by_how_much_they_hurt() {
        assert_eq!(rtt_color(40), FAINT);
        assert_eq!(rtt_color(450), AMBER);
        assert_eq!(rtt_color(1500), RED);
    }

    #[test]
    fn badges_cover_every_state() {
        assert_eq!(state_badge(&ConnState::Off).2, "꺼짐");
        assert_eq!(state_badge(&ConnState::Installing), ("◐", ACCENT, "설치 중…"));
        assert_eq!(state_badge(&ConnState::AuthErr("x".into())).2, "인증");
        assert_eq!(state_badge(&ConnState::NotInstalled("x".into())).2, "미설치");
        assert!(state_hint(&ConnState::Connecting).is_none());
    }

    #[test]
    fn a_connect_attempt_clears_a_stuck_poll_and_cannot_start_twice() {
        let mut m = MachineConn::remote(MachineCfg { id: "w".into(), target: "w".into(), ..Default::default() });
        m.status_in_flight = Some(m.epoch);
        let (epoch, _, _, cancel) = m.begin_connect().expect("an idle machine can connect");
        assert_eq!(m.state, ConnState::Connecting);
        assert_eq!(m.status_in_flight, None, "a poll from the old connection must not block new ones");
        assert!(m.begin_connect().is_none(), "a second attempt must not start while one runs");
        assert_eq!(m.epoch, epoch);
        assert!(!cancel.load(Ordering::Relaxed));
        m.cancel_connect();
        assert!(cancel.load(Ordering::Relaxed), "cancelling must reach the running attempt's ssh");
    }

    #[test]
    fn installation_invalidates_connection_work_and_cannot_start_twice() {
        let mut m = MachineConn::remote(MachineCfg { id: "w".into(), target: "w".into(), ..Default::default() });
        m.state = ConnState::NotInstalled("command not found".into());
        let prior_epoch = m.epoch;
        m.reconnect.schedule(Instant::now(), 0.0);
        m.status_in_flight = Some(prior_epoch);

        let (epoch, cfg) = m.begin_install().expect("missing backend can be installed");
        assert_ne!(epoch, prior_epoch);
        assert_eq!(m.epoch, epoch);
        assert_eq!(cfg, m.cfg);
        assert_eq!(m.state, ConnState::Installing);
        assert!(m.reconnect.retry_at.is_none());
        assert_eq!(m.status_in_flight, None);
        assert!(!m.connected());
        assert!(m.begin_install().is_none(), "an installation must not start twice");
        assert!(m.begin_connect().is_none(), "no connection attempt during an installation");
        assert_eq!(m.epoch, epoch);
    }

    #[test]
    fn recreated_machine_with_same_id_rejects_removed_installation_epoch() {
        let cfg = MachineCfg {
            id: "workbox".into(),
            label: "Workbox".into(),
            target: "old-host".into(),
            ..Default::default()
        };
        let mut removed = MachineConn::remote(cfg.clone());
        let removed_instance_epoch = removed.epoch;
        removed.state = ConnState::NotInstalled("command not found".into());
        let (removed_install_epoch, _) = removed.begin_install().unwrap();
        let id = removed.id.clone();
        drop(removed);

        let mut replacement = MachineConn::remote(MachineCfg { target: "new-host".into(), ..cfg });
        assert_eq!(replacement.id, id);
        let replacement_instance_epoch = replacement.epoch;
        replacement.state = ConnState::NotInstalled("command not found".into());
        let (replacement_install_epoch, _) = replacement.begin_install().unwrap();

        let epochs =
            [removed_instance_epoch, removed_install_epoch, replacement_instance_epoch, replacement_install_epoch];
        assert_eq!(epochs.into_iter().collect::<std::collections::HashSet<_>>().len(), 4);
        assert_eq!(replacement.state, ConnState::Installing);
        assert_ne!(
            replacement.epoch, removed_install_epoch,
            "the old callback must not match the replacement's active installation"
        );
    }

    /// A `/api/graphs` answer of a backend that has seen `opus` run as `id`.
    fn graphs_with(id: &str) -> serde_json::Value {
        serde_json::json!({ "claude_models": [{ "asked": "opus", "id": id, "ms": 1 }] })
    }

    /// `docs/model-version-spec.md` V9: an older backend's answer isn't an empty table.
    #[test]
    fn v9_an_older_backend_is_told_from_an_empty_table() {
        use serde_json::json;
        assert_eq!(parse_claude_models(&json!({ "index": {}, "status": {}, "blocks": [] })), None);
        assert_eq!(parse_claude_models(&json!({ "claude_models": [] })), Some(vec![]));
        let newer = json!({ "claude_models": [
            { "asked": "opus", "id": "claude-opus-5-6", "ms": 7, "later": true },
            { "asked": 1 },
        ] });
        let row = SeenModel { asked: "opus".into(), id: "claude-opus-5-6".into(), ms: 7 };
        assert_eq!(parse_claude_models(&newer), Some(vec![row]));
    }

    #[test]
    fn a_backend_that_knows_no_claude_limits_is_told_from_an_older_one() {
        use crate::quota::{AccountQuota, QuotaInfo, claude_unknown};
        use serde_json::json;
        assert_eq!(parse_claude_quota(&json!({ "index": {} })), None);
        assert_eq!(parse_claude_quota(&json!({ "claude_quota": null })), Some(claude_unknown()));
        let q = AccountQuota { observed_at: Some(5), ..Default::default() };
        assert_eq!(parse_claude_quota(&json!({ "claude_quota": q })), Some(QuotaInfo::Available(q)));
    }

    /// V9: the screens read the machine they show, never another's table in its place.
    #[test]
    fn v9_another_machine_shows_its_own_versions_or_none() {
        let remote = |id: &str, graphs: Option<serde_json::Value>| {
            let mut m = MachineConn::remote(MachineCfg { id: id.into(), target: id.into(), ..Default::default() });
            m.claude_models = graphs.as_ref().and_then(parse_claude_models);
            m
        };
        let machines = [
            remote("a", Some(graphs_with("claude-opus-5-6"))),
            remote("b", Some(graphs_with("claude-opus-5-5"))),
            remote("older", Some(serde_json::json!({ "index": {} }))),
            remote("off", None),
        ];
        let on = |id: &str| {
            let rows = claude_models_of(&machines, &MachineId::Remote(id.into()));
            rows.map(|r| crate::capabilities::ran_as(r, "opus").unwrap().id.clone())
        };
        assert_eq!((on("a").as_deref(), on("b").as_deref()), (Some("claude-opus-5-6"), Some("claude-opus-5-5")));
        assert_eq!((on("older"), on("off"), on("gone")), (None, None, None));
    }

    /// V9: a new connection starts with nothing of the last one, and so does a disconnected machine.
    #[test]
    fn v9_reconnecting_or_disconnecting_forgets_the_versions() {
        let mut m = MachineConn::remote(MachineCfg { id: "w".into(), target: "w".into(), ..Default::default() });
        assert_eq!(m.claude_models, None);
        m.claude_models = parse_claude_models(&graphs_with("claude-opus-5-5"));
        assert!(m.claude_models.is_some());
        m.claude_quota = Some(crate::quota::claude_unknown());
        let backend = Backend {
            client: crate::remote::RemoteClient::new(1, "t".into()),
            remote_label: Some("w".into()),
            info: Default::default(),
            features: Default::default(),
        };
        let info: ConnectInfo = serde_json::from_value(serde_json::json!({ "ok": true })).unwrap();
        m.accept(backend, Arc::new(SshTunnel::idle()), &info);
        assert!(m.connected());
        assert_eq!((&m.claude_models, &m.claude_quota), (&None, &None));

        m.claude_quota = Some(crate::quota::claude_unknown());
        m.claude_models = parse_claude_models(&graphs_with("claude-opus-5-5"));
        let epoch = m.epoch;
        m.disconnect();
        assert_eq!((m.claude_models.as_ref(), &m.claude_quota, &m.state), (None, &None, &ConnState::Off));
        assert!(m.backend.is_none() && m.tunnel.is_none());
        assert_ne!(m.epoch, epoch, "an answer still on its way is not taken in");
    }
}
