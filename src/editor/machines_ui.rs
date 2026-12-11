//! This PC and saved SSH machines in one window: each keeps its own connection, graph list and
//! unread state, and the navigator switches between them in one click.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FontWeight, PathPromptOptions, SharedString, Subscription, div,
    point, prelude::*, px, rgb,
};

use crate::client::{Backend, StoreClient};
use crate::machines::{self, ConnState, ConnectInfo, MachineCfg, MachineId, ManualEndpoint};
use crate::remote::SshTunnel;
use crate::runtime::AgentRuntime;
use crate::store::StoreIndex;
use crate::text_input::{Submit, TextInput};

use super::nav::UnreadTracker;
use super::term_view::{SshShell, TerminalView};
use super::theme::{ACCENT, AMBER, BG, BORDER, BORDER_STRONG, FAINT, GREEN, MUTED, RAISED, RED, TEXT, alpha};
use super::{GraphEditor, workspace_dir};

const RETRY_MIN_S: u64 = 2;
const RETRY_MAX_S: u64 = 60;

/// A replacement machine must never accept callbacks from a removed machine with the same id.
fn next_machine_epoch() -> u64 {
    static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
    NEXT_EPOCH.fetch_add(1, Ordering::Relaxed)
}

/// A machine the window can show: its connection and, while it is not the one on screen, its
/// graph list and unread state. For the machine on screen the editor's own `store_index`,
/// `graph_status` and `unread` are the live copies.
pub(super) struct MachineConn {
    pub(super) id: MachineId,
    /// For this PC only `label` is meaningful.
    pub(super) cfg: MachineCfg,
    pub(super) state: ConnState,
    /// Kept after a drop so the screen still has something to talk to until it reconnects.
    pub(super) backend: Option<Backend>,
    pub(super) tunnel: Option<Arc<SshTunnel>>,
    pub(super) index: StoreIndex,
    pub(super) status: HashMap<String, serde_json::Value>,
    pub(super) unread: UnreadTracker,
    /// The graph last shown from this machine, to come back to it.
    pub(super) last_graph: Option<String>,
    pub(super) retry_at: Option<Instant>,
    backoff_s: u64,
    /// Globally unique for each instance and operation, including machines reusing a saved id.
    epoch: u64,
    pub(super) status_loading: bool,
    fails: u32,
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
            backend: None,
            tunnel: None,
            index: StoreIndex::default(),
            status: HashMap::new(),
            unread: UnreadTracker::default(),
            last_graph: None,
            retry_at: None,
            backoff_s: RETRY_MIN_S,
            epoch: next_machine_epoch(),
            status_loading: false,
            fails: 0,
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

    fn begin_install(&mut self) -> Option<(u64, MachineCfg)> {
        if self.is_local() || !matches!(self.state, ConnState::NotInstalled(_)) {
            return None;
        }
        self.epoch = next_machine_epoch();
        self.state = ConnState::Installing;
        self.retry_at = None;
        self.status_loading = false;
        Some((self.epoch, self.cfg.clone()))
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
        self.retry_at = None;
        self.backoff_s = RETRY_MIN_S;
        self.fails = 0;
    }

    fn schedule_retry(&mut self) {
        self.retry_at = Some(Instant::now() + Duration::from_secs(self.backoff_s));
        self.backoff_s = (self.backoff_s * 2).min(RETRY_MAX_S);
    }

    fn stop_tunnel(&mut self) {
        if let Some(t) = self.tunnel.take() {
            t.stop();
        }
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

/// One line on what went wrong and what to do about it.
pub(super) fn state_hint(state: &ConnState) -> Option<String> {
    let first = |s: &str| s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(140).collect::<String>();
    match state {
        ConnState::AuthErr(e) => Some(format!("SSH 인증에 실패했어요. 키 파일이나 ssh-agent를 확인하세요. ({})", first(e))),
        ConnState::NotInstalled(e) => {
            Some(format!("원격 PC에서 ai-graph를 찾지 못했어요. 자동 설치하거나 편집 → 고급에서 원격 명령 경로를 지정하세요. ({})", first(e)))
        }
        ConnState::Error(e) => Some(first(e)),
        _ => None,
    }
}

/// The add/edit machine form in the navigator.
pub(super) struct MachineForm {
    /// The machine being edited, or `None` when adding one.
    pub(super) editing: Option<String>,
    target: Entity<TextInput>,
    label: Entity<TextInput>,
    ssh_port: Entity<TextInput>,
    identity: Entity<TextInput>,
    remote_cmd: Entity<TextInput>,
    manual_port: Entity<TextInput>,
    manual_token: Entity<TextInput>,
    advanced: bool,
    error: Option<String>,
    /// Hosts from `~/.ssh/config`, offered as one-click chips.
    hosts: Vec<String>,
    _subs: Vec<Subscription>,
}

impl MachineForm {
    fn new(cfg: Option<&MachineCfg>, cx: &mut Context<GraphEditor>) -> Self {
        let text = |v: Option<String>, placeholder: &str, cx: &mut Context<GraphEditor>| {
            let v = v.unwrap_or_default();
            cx.new(|cx| TextInput::new(cx, v, placeholder))
        };
        let manual = cfg.and_then(|c| c.manual.clone());
        let target = text(
            cfg.map(|c| match c.ssh_port {
                Some(p) if !c.target.contains(':') => format!("{}:{p}", c.target),
                _ => c.target.clone(),
            }),
            "workbox 또는 user@host[:port]",
            cx,
        );
        let label = text(cfg.map(|c| c.label.clone()).filter(|l| Some(l) != cfg.map(|c| &c.target)), "이름 (비우면 대상)", cx);
        let ssh_port = text(None, "22", cx);
        let identity = text(cfg.and_then(|c| c.identity_file.clone()), "~/.ssh/id_ed25519", cx);
        let remote_cmd = text(cfg.and_then(|c| c.remote_cmd.clone()), "ai-graph (PATH에 없으면 전체 경로)", cx);
        let manual_port = text(manual.as_ref().map(|m| m.port.to_string()), "원격 데몬 포트", cx);
        let manual_token = text(manual.map(|m| m.token), "접속 토큰", cx);
        let subs = [&target, &label]
            .into_iter()
            .map(|input| cx.subscribe(input, |this: &mut GraphEditor, _, _: &Submit, cx| this.submit_machine_form(cx)))
            .collect();
        let advanced = cfg.is_some_and(|c| c.identity_file.is_some() || c.remote_cmd.is_some() || c.manual.is_some());
        Self {
            editing: cfg.map(|c| c.id.clone()),
            target,
            label,
            ssh_port,
            identity,
            remote_cmd,
            manual_port,
            manual_token,
            advanced,
            error: None,
            hosts: machines::ssh_config_hosts(),
            _subs: subs,
        }
    }

    /// The form as a machine config, or why it can't be one.
    fn to_cfg(&self, base: MachineCfg, cx: &gpui::App) -> Result<MachineCfg, String> {
        let get = |e: &Entity<TextInput>| e.read(cx).text().trim().to_string();
        let opt = |s: String| (!s.is_empty()).then_some(s);
        let raw = get(&self.target);
        if raw.is_empty() {
            return Err("SSH 대상을 입력하세요 (예: workbox, user@host).".into());
        }
        let (target, parsed_port) = machines::parse_ssh_target(&raw);
        let port_text = get(&self.ssh_port);
        let ssh_port = if port_text.is_empty() {
            parsed_port
        } else {
            Some(port_text.parse::<u16>().ok().filter(|p| *p > 0).ok_or("SSH 포트는 1~65535 사이 숫자예요.")?)
        };
        let (mport, mtoken) = (get(&self.manual_port), get(&self.manual_token));
        let manual = match (mport.is_empty(), mtoken.is_empty()) {
            (true, true) => None,
            (false, false) => Some(ManualEndpoint {
                port: mport.parse::<u16>().ok().filter(|p| *p > 0).ok_or("수동 포트는 1~65535 사이 숫자예요.")?,
                token: mtoken,
            }),
            _ => return Err("수동 연결은 포트와 토큰을 모두 입력해야 해요.".into()),
        };
        Ok(MachineCfg {
            label: opt(get(&self.label)).unwrap_or_else(|| raw.clone()),
            target,
            ssh_port,
            identity_file: opt(get(&self.identity)),
            remote_cmd: opt(get(&self.remote_cmd)),
            manual,
            ..base
        })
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

    /// The backend of the machine on screen.
    pub(super) fn backend(&self) -> &Backend {
        self.machine(&self.active_machine).and_then(|m| m.backend.as_ref()).unwrap_or_else(|| self.local_backend())
    }


    /// Runs `f` on a machine's store client and graph list (the live copy for the machine on
    /// screen). `None` when that machine is not connected.
    pub(super) fn with_store<R>(
        &mut self,
        machine: &MachineId,
        f: impl FnOnce(&StoreClient, &mut StoreIndex) -> R,
    ) -> Option<R> {
        if *machine == self.active_machine {
            return Some(f(&self.store, &mut self.store_index));
        }
        let m = self.machine_mut(machine)?;
        let store = m.backend.as_ref().filter(|_| matches!(m.state, ConnState::Connected { .. }))?.store();
        Some(f(&store, &mut m.index))
    }

    /// The drawer's terminal for the machine on screen, created on first use. An SSH machine
    /// gets an interactive `ssh` session there.
    pub(super) fn terminal(&mut self, cx: &mut Context<Self>) -> Entity<TerminalView> {
        if let Some(t) = self.terminals.get(&self.active_machine) {
            return t.clone();
        }
        let view = match self.machine(&self.active_machine).filter(|m| !m.is_local()) {
            Some(m) => {
                let (target, parsed) = machines::parse_ssh_target(&m.cfg.target);
                let shell = SshShell {
                    label: m.label().to_string(),
                    target,
                    port: m.cfg.ssh_port.or(parsed),
                    identity_file: m.cfg.identity_file.clone(),
                };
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
    pub(super) fn connect_machine(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let Some(m) = self.machine_mut(&id).filter(|m| !m.is_local() && m.state != ConnState::Installing) else { return };
        m.epoch = next_machine_epoch();
        m.state = ConnState::Connecting;
        m.retry_at = None;
        let (epoch, cfg) = (m.epoch, m.cfg.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move {
                    let (backend, tunnel, info) = machines::bootstrap(&cfg)?;
                    let index = backend.store().load_index().map_err(|e| ConnState::Error(format!("그래프 목록을 읽지 못했어요: {e:#}")))?;
                    Ok::<_, ConnState>((backend, tunnel, info, index))
                })
                .await;
            this.update(cx, |this, cx| this.finish_machine_connect(id, epoch, got, cx)).ok();
        })
        .detach();
    }

    /// Installs the missing backend over SSH, then reconnects with its absolute command path.
    pub(super) fn install_remote_machine(&mut self, id: &MachineId, cx: &mut Context<Self>) {
        let Some((epoch, cfg)) = self.machine_mut(id).and_then(MachineConn::begin_install) else { return };
        let id = id.clone();
        let root = self.store_root.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { machines::install_remote(&cfg, &root, None) }).await;
            this.update(cx, |this, cx| {
                let Some(m) = this.machine_mut(&id).filter(|m| m.epoch == epoch && m.state == ConnState::Installing) else { return };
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
                        if this.pending_open.as_ref().is_some_and(|(machine, _)| *machine == id) {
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

    fn finish_machine_connect(
        &mut self,
        id: MachineId,
        epoch: u64,
        got: Result<(Backend, Arc<SshTunnel>, ConnectInfo, StoreIndex), ConnState>,
        cx: &mut Context<Self>,
    ) {
        let active = id == self.active_machine;
        let Some(m) = self.machine_mut(&id).filter(|m| m.epoch == epoch) else {
            // A newer attempt or a disconnect won; this tunnel is not wanted.
            if let Ok((_, tunnel, _, _)) = got {
                tunnel.stop();
            }
            return;
        };
        match got {
            Ok((backend, tunnel, info, index)) => {
                m.accept(backend, tunnel, &info);
                if !active {
                    m.index = index;
                }
                let label = m.label().to_string();
                if info.proto_mismatch() {
                    self.notice(format!("{label}: 원격 ai-graph 버전이 달라요. 일부 기능이 맞지 않을 수 있어요."));
                }
                if active {
                    self.reattach_active(cx);
                }
                if let Some((pid, graph)) = self.pending_open.take() {
                    if pid == id {
                        self.open_graph(pid, graph, cx);
                    } else {
                        self.pending_open = Some((pid, graph));
                    }
                }
            }
            Err(state) => {
                let retry = matches!(state, ConnState::Error(_)) && m.cfg.auto_connect;
                m.state = state;
                if retry {
                    m.schedule_retry();
                }
                if self.pending_open.as_ref().is_some_and(|(p, _)| *p == id) {
                    self.pending_open = None;
                }
            }
        }
        cx.notify();
    }

    /// The machine on screen came back on a new tunnel: follow the same graph there.
    fn reattach_active(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend().clone();
        self.store = backend.store();
        if self.active_graph_id.is_empty() {
            return;
        }
        match AgentRuntime::attach(backend.client.clone(), &self.active_graph_id) {
            Ok(rt) => {
                std::mem::replace(&mut self.runtime, rt).shutdown();
                {
                    let s = self.runtime.lock();
                    self.graph = s.graph.clone();
                    self.graph_rev = s.graph_rev;
                }
                self.active_seen_version = self.runtime.version();
                self.reset_health(cx);
                self.notice("원격 PC에 다시 연결했어요.");
            }
            Err(e) => self.notice(format!("다시 연결했지만 그래프를 불러오지 못했어요: {e:#}")),
        }
    }

    /// Lost connection: keep showing what we had and try again later.
    fn mark_dropped(&mut self, id: &MachineId, why: &str) {
        let Some(m) = self.machine_mut(id).filter(|m| m.state != ConnState::Installing) else { return };
        m.epoch = next_machine_epoch();
        m.stop_tunnel();
        m.status_loading = false;
        m.state = ConnState::Error(why.to_string());
        m.schedule_retry();
    }

    /// Every ~2 s: notice dropped tunnels, retry when due, refresh every connected machine.
    pub(super) fn poll_machines(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut dropped = Vec::new();
        let mut retry = Vec::new();
        let mut refresh = Vec::new();
        for m in &self.machines {
            if m.connected() && m.tunnel.as_ref().is_some_and(|t| !t.is_alive()) {
                dropped.push(m.id.clone());
            } else if m.connected() {
                refresh.push(m.id.clone());
            } else if !matches!(m.state, ConnState::Connecting | ConnState::Installing) && m.retry_at.is_some_and(|t| now >= t) {
                retry.push(m.id.clone());
            }
        }
        for id in dropped {
            self.mark_dropped(&id, "SSH 연결이 끊겼어요. 다시 연결하는 중…");
            cx.notify();
        }
        for id in retry {
            self.connect_machine(id, cx);
        }
        for id in refresh {
            self.refresh_machine_status(id, cx);
        }
    }

    /// Fetches one machine's per-graph activity and graph list, off the UI thread.
    fn refresh_machine_status(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let Some(m) = self.machine_mut(&id) else { return };
        let Some(backend) = m.backend.clone().filter(|_| !m.status_loading) else { return };
        m.status_loading = true;
        let epoch = m.epoch;
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.graphs_status() }).await;
            this.update(cx, |this, cx| {
                let active = id == this.active_machine;
                let Some(m) = this.machine_mut(&id).filter(|m| m.epoch == epoch) else { return };
                m.status_loading = false;
                let v = match got {
                    Ok(v) => {
                        m.fails = 0;
                        v
                    }
                    Err(_) => {
                        m.fails += 1;
                        if !m.is_local() && m.fails >= 2 {
                            this.mark_dropped(&id, "원격 백엔드가 응답하지 않아요. 다시 연결하는 중…");
                            cx.notify();
                        }
                        return;
                    }
                };
                if active {
                    this.apply_active_status(v);
                } else {
                    if let Some(map) = v["status"].as_object() {
                        m.status = map.clone().into_iter().collect();
                        m.unread.observe_background("", &m.status);
                    }
                    if let Ok(index) = serde_json::from_value::<StoreIndex>(v["index"].clone()) {
                        m.index = index;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Takes in `/api/graphs` for the machine on screen.
    fn apply_active_status(&mut self, v: serde_json::Value) {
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
        if let Ok(index) = serde_json::from_value::<StoreIndex>(v["index"].clone())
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
            self.open_graph(MachineId::Local, None, cx);
        }
        if let Some(m) = self.machine_mut(&id) {
            m.epoch = next_machine_epoch();
            m.stop_tunnel();
            m.backend = None;
            m.status_loading = false;
            m.retry_at = None;
            m.state = ConnState::Off;
        }
        self.terminals.remove(&id);
        if self.pending_open.as_ref().is_some_and(|(p, _)| *p == id) {
            self.pending_open = None;
        }
        cx.notify();
    }

    pub(super) fn remove_machine(&mut self, id: MachineId, cx: &mut Context<Self>) {
        self.disconnect_machine(id.clone(), cx);
        self.machines.retain(|m| m.id != id || m.is_local());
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

    // ---- switching ----

    /// Shows `graph` (or the machine's last / active / first graph) from `machine`. Connects the
    /// machine first when needed and opens the graph once it is up. Returns whether it is shown now.
    pub(super) fn open_graph(&mut self, machine: MachineId, graph: Option<String>, cx: &mut Context<Self>) -> bool {
        if let Some(m) = self.machine(&machine).filter(|m| m.state == ConnState::Installing) {
            let label = m.label().to_string();
            self.pending_open = Some((machine, graph));
            self.notice(format!("{label}에 ai-graph를 설치하는 중이에요. 설치와 연결이 끝나면 열어요."));
            cx.notify();
            return false;
        }
        if matches!(self.pending_delete, Some(super::canvas::PendingDelete::Graph(..))) {
            self.pending_delete = None;
        }
        if machine == self.active_machine {
            return match graph {
                Some(g) => self.switch_graph(g, cx),
                None => true,
            };
        }
        let Some(m) = self.machine(&machine) else { return false };
        let Some(backend) = m.backend.clone().filter(|_| m.connected()) else {
            if m.state != ConnState::Connecting {
                self.connect_machine(machine.clone(), cx);
            }
            let label = self.machine(&machine).map(|m| m.label().to_string()).unwrap_or_default();
            self.pending_open = Some((machine, graph));
            self.notice(format!("{label}에 연결하는 중이에요. 연결되면 바로 열어요."));
            cx.notify();
            return false;
        };
        let target = graph
            .or_else(|| m.last_graph.clone().filter(|g| m.index.graph(g).is_some()))
            .or_else(|| m.index.active_graph.clone())
            .or_else(|| m.index.graphs.first().map(|g| g.id.clone()));
        let Some(target) = target else {
            let label = m.label().to_string();
            self.notice(format!("{label}에는 아직 그래프가 없어요."));
            cx.notify();
            return false;
        };
        let runtime = match AgentRuntime::attach(backend.client.clone(), &target) {
            Ok(rt) => rt,
            Err(e) => {
                self.notice(format!("그래프를 불러오지 못했어요: {e:#}"));
                cx.notify();
                return false;
            }
        };
        self.renaming_graph = None;
        self.stash_chat_draft(cx);
        let prev_machine = std::mem::replace(&mut self.active_machine, machine.clone());
        let prev_graph = std::mem::replace(&mut self.active_graph_id, target.clone());
        self.pans.insert((prev_machine.clone(), prev_graph.clone()), self.pan);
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
        let i = self.machines.iter().position(|m| m.id == machine).expect("machine checked above");
        let m = &mut self.machines[i];
        self.store_index = std::mem::take(&mut m.index);
        self.graph_status = std::mem::take(&mut m.status);
        self.unread = std::mem::take(&mut m.unread);
        let label = m.label().to_string();
        let local = m.is_local();
        std::mem::replace(&mut self.runtime, runtime).shutdown();
        self.store = backend.store();
        if let Err(e) = self.store.set_active(&mut self.store_index, Some(target.clone())) {
            self.notice(format!("활성 그래프 저장 실패: {e:#}"));
        }
        self.backend_settings = backend.settings().unwrap_or_default();
        self.reset_health(cx);
        let key = (machine, target);
        self.fit_pending = !self.pans.contains_key(&key);
        self.pan = self.pans.get(&key).copied().unwrap_or(point(px(60.), px(60.)));
        {
            let s = self.runtime.lock();
            self.graph = s.graph.clone();
            self.graph_rev = s.graph_rev;
            self.unread.on_switch_graph(&self.active_graph_id, &s);
        }
        self.active_seen_version = self.runtime.version();
        self.path = None;
        self.follow_workspace_in_terminal(cx);
        self.reset_view_state();
        self.reload_budget_inputs(cx);
        self.restore_chat_draft(cx);
        self.notice(if local { "이 PC로 돌아왔어요.".to_string() } else { format!("{label}의 그래프를 보고 있어요.") });
        cx.notify();
        true
    }

    // ---- add / edit form ----

    pub(super) fn open_machine_form(&mut self, editing: Option<MachineId>, cx: &mut Context<Self>) {
        let cfg = editing.as_ref().and_then(|id| self.machine(id)).filter(|m| !m.is_local()).map(|m| m.cfg.clone());
        self.machine_form = Some(MachineForm::new(cfg.as_ref(), cx));
        cx.notify();
    }

    pub(super) fn close_machine_form(&mut self, cx: &mut Context<Self>) {
        self.machine_form = None;
        cx.notify();
    }

    pub(super) fn submit_machine_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.machine_form.as_ref() else { return };
        let editing = form.editing.clone();
        let base = editing
            .as_ref()
            .and_then(|id| self.machine(&MachineId::Remote(id.clone())))
            .map(|m| m.cfg.clone())
            .unwrap_or_default();
        let cfg = match form.to_cfg(base, cx) {
            Ok(c) => c,
            Err(e) => {
                if let Some(f) = self.machine_form.as_mut() {
                    f.error = Some(e);
                }
                cx.notify();
                return;
            }
        };
        let id = match editing {
            Some(id) => {
                let mid = MachineId::Remote(id);
                self.disconnect_machine(mid.clone(), cx);
                if let Some(m) = self.machine_mut(&mid) {
                    m.cfg = cfg;
                }
                mid
            }
            None => {
                let existing: Vec<MachineCfg> = self.machines.iter().filter(|m| !m.is_local()).map(|m| m.cfg.clone()).collect();
                let cfg = MachineCfg { id: machines::slug_for(&cfg.label, &existing), ..cfg };
                let m = MachineConn::remote(cfg);
                let id = m.id.clone();
                self.machines.push(m);
                id
            }
        };
        self.machine_form = None;
        self.save_machine_cfgs();
        self.connect_machine(id, cx);
    }

    fn pick_identity_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                if let Some(f) = &this.machine_form {
                    let input = f.identity.clone();
                    input.update(cx, |t, cx| t.set_text(path.display().to_string(), cx));
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_machine_form(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = self.machine_form.as_ref()?;
        let field = |label: &'static str, input: &Entity<TextInput>| {
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().text_size(px(10.5)).text_color(rgb(FAINT)).child(label))
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(BG))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_xs()
                        .text_color(rgb(TEXT))
                        .child(input.clone()),
                )
        };
        let small_btn = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_color(rgb(BORDER))
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                .child(label)
        };
        let chips = (!f.hosts.is_empty()).then(|| {
            div().flex().flex_wrap().gap_1().children(f.hosts.iter().take(12).enumerate().map(|(i, host)| {
                let h = host.clone();
                div()
                    .id(("ssh-host-chip", i))
                    .px_1p5()
                    .py(px(1.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_size(px(10.5))
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|s| s.border_color(rgb(ACCENT)).text_color(rgb(TEXT)))
                    .child(host.clone())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(f) = &this.machine_form {
                            let input = f.target.clone();
                            let h = h.clone();
                            input.update(cx, |t, cx| t.set_text(h, cx));
                        }
                    }))
            }))
        });
        let advanced = f.advanced.then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(field("SSH 포트", &f.ssh_port))
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap_1()
                        .child(div().flex_1().min_w_0().child(field("키 파일", &f.identity)))
                        .child(small_btn("machine-key-browse", "찾아보기").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.pick_identity_file(cx)),
                        )),
                )
                .child(field("원격 명령", &f.remote_cmd))
                .child(div().text_size(px(10.5)).text_color(rgb(FAINT)).child("수동 연결 (자동 부트스트랩 대신)"))
                .child(field("포트", &f.manual_port))
                .child(field("토큰", &f.manual_token))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER_STRONG))
                .bg(rgb(RAISED))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .child(if f.editing.is_some() { "머신 편집" } else { "머신 추가" }),
                )
                .child(field("SSH 대상", &f.target))
                .children(chips)
                .child(field("이름", &f.label))
                .child(
                    div()
                        .id("machine-adv-toggle")
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(TEXT)))
                        .child(if f.advanced { "▾ 고급" } else { "▸ 고급" })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(f) = this.machine_form.as_mut() {
                                f.advanced = !f.advanced;
                            }
                            cx.notify();
                        })),
                )
                .children(advanced)
                .children(f.error.clone().map(|e| div().text_size(px(11.)).text_color(rgb(RED)).child(e)))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_1p5()
                        .child(small_btn("machine-form-cancel", "취소").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.close_machine_form(cx)),
                        ))
                        .child(
                            small_btn("machine-form-ok", "연결")
                                .border_color(alpha(ACCENT, 0x88))
                                .text_color(rgb(ACCENT))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit_machine_form(cx))),
                        ),
                )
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
            .hover(move |s| if danger { s.bg(alpha(RED, 0x22)).text_color(rgb(RED)) } else { s.bg(rgb(BG)).text_color(rgb(TEXT)) })
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_doubles_up_to_a_minute() {
        let mut m = MachineConn::remote(MachineCfg { id: "w".into(), target: "w".into(), ..Default::default() });
        let mut waits = Vec::new();
        for _ in 0..7 {
            m.schedule_retry();
            waits.push(m.backoff_s);
        }
        assert_eq!(waits, vec![4, 8, 16, 32, 60, 60, 60]);
        assert!(m.retry_at.is_some());
    }

    #[test]
    fn badges_cover_every_state() {
        assert_eq!(state_badge(&ConnState::Off).2, "꺼짐");
        assert_eq!(state_badge(&ConnState::Installing), ("◐", ACCENT, "설치 중…"));
        assert_eq!(state_badge(&ConnState::AuthErr("x".into())).2, "인증");
        assert_eq!(state_badge(&ConnState::NotInstalled("x".into())).2, "미설치");
        assert!(state_hint(&ConnState::Connecting).is_none());
        assert!(state_hint(&ConnState::Error("boom\nmore".into())).unwrap() == "boom");
    }

    #[test]
    fn installation_invalidates_connection_work_and_cannot_start_twice() {
        let mut m = MachineConn::remote(MachineCfg { id: "w".into(), target: "w".into(), ..Default::default() });
        m.state = ConnState::NotInstalled("command not found".into());
        let prior_epoch = m.epoch;
        m.schedule_retry();
        m.status_loading = true;

        let (epoch, cfg) = m.begin_install().expect("missing backend can be installed");
        assert_ne!(epoch, prior_epoch);
        assert_eq!(m.epoch, epoch);
        assert_eq!(cfg, m.cfg);
        assert_eq!(m.state, ConnState::Installing);
        assert!(m.retry_at.is_none());
        assert!(!m.status_loading);
        assert!(!m.connected());
        assert!(m.begin_install().is_none(), "an installation must not start twice");
        assert_eq!(m.epoch, epoch);
    }

    #[test]
    fn recreated_machine_with_same_id_rejects_removed_installation_epoch() {
        let cfg = MachineCfg { id: "workbox".into(), label: "Workbox".into(), target: "old-host".into(), ..Default::default() };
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

        let epochs = [removed_instance_epoch, removed_install_epoch, replacement_instance_epoch, replacement_install_epoch];
        assert_eq!(epochs.into_iter().collect::<std::collections::HashSet<_>>().len(), 4);
        assert_eq!(replacement.state, ConnState::Installing);
        assert_ne!(replacement.epoch, removed_install_epoch, "the old callback must not match the replacement's active installation");
    }
}
