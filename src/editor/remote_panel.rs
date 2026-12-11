//! Remote control (SSH) panel: host server ON/OFF sharing this PC, and SSH tunnel client
//! for inspecting and driving another machine's `ai-graph`.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::bail;
use gpui::{
    ClickEvent, Context, Entity, FontWeight, PathPromptOptions, ScrollHandle, SharedString,
    Subscription, div, prelude::*, px, relative, rgb,
};
use serde_json::Value;

use crate::model::Runtime;
use crate::remote::{DEFAULT_BIND, RemoteClient, RemoteServer, SshTunnel};
use crate::runtime::Status;
use crate::text_input::{Submit, TextInput};

use super::GraphEditor;
use super::components::{card, copy_button, dot, ghost, section_label, status_pill};
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, CODE_BG, FAINT, GREEN, MUTED, RAISED, RED,
    SURFACE, TEXT, alpha, folder_name, preview,
};

const REMOTE_LOG_KEEP: usize = 500;
const REMOTE_LOG_RENDER_MAX: usize = 80;
const SSH_READY_TIMEOUT: Duration = Duration::from_secs(12);

/// Cached snapshot of a running host server so rendering never locks `host_slot`.
#[derive(Clone, Debug)]
pub(super) struct HostServerInfo {
    pub(super) addr: String,
    pub(super) port: u16,
    pub(super) token: String,
    pub(super) ssh_cmd: String,
    pub(super) web_url: String,
}

impl HostServerInfo {
    fn from_server(server: &RemoteServer) -> Self {
        Self {
            addr: server.addr(),
            port: server.port(),
            token: server.token().to_string(),
            ssh_cmd: server.ssh_command("user@이-PC"),
            web_url: server.web_url(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RemoteStateSnapshot {
    pub(super) nodes: Vec<RemoteNodeSummary>,
    pub(super) workspace: String,
    pub(super) total_turns: u64,
    pub(super) max_total_turns: u64,
    pub(super) version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RemoteNodeSummary {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) runtime_label: String,
    pub(super) status: String,
    pub(super) turns: u64,
    pub(super) queued: u64,
    pub(super) archived: bool,
    pub(super) log_next_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RemoteLogEntry {
    pub(super) seq: u64,
    pub(super) time: String,
    pub(super) kind: String,
    pub(super) text: String,
}

pub(super) struct RemoteConnection {
    pub(super) tunnel: Arc<SshTunnel>,
    pub(super) client: RemoteClient,
    pub(super) state: RemoteStateSnapshot,
    pub(super) selected_node: Option<u64>,
    pub(super) log_node: Option<u64>,
    pub(super) log_entries: Vec<RemoteLogEntry>,
    pub(super) log_next_seq: u64,
    pub(super) poll_error: Option<String>,
}

pub(super) struct RemotePanelState {
    // ---- Section A: Host server ----
    pub(super) bind_input: Entity<TextInput>,
    _bind_sub: Subscription,
    pub(super) host_slot: Arc<Mutex<Option<RemoteServer>>>,
    pub(super) shutdown_flag: Arc<AtomicBool>,
    pub(super) host_info: Option<HostServerInfo>,
    pub(super) host_gen: u64,
    pub(super) host_busy: bool,
    pub(super) host_error: Option<String>,
    pub(super) token_visible: bool,

    // ---- Section B: SSH client ----
    pub(super) ssh_host_input: Entity<TextInput>,
    pub(super) remote_port_input: Entity<TextInput>,
    pub(super) token_input: Entity<TextInput>,
    pub(super) key_file_input: Entity<TextInput>,
    pub(super) remote_chat_input: Entity<TextInput>,
    _remote_chat_sub: Subscription,

    pub(super) conn: Option<RemoteConnection>,
    pub(super) client_gen: u64,
    pub(super) connecting: bool,
    pub(super) refreshing: bool,
    pub(super) sending: bool,
    pub(super) client_error: Option<String>,
    pub(super) log_scroll: ScrollHandle,
}

impl RemotePanelState {
    pub(super) fn new(cx: &mut Context<GraphEditor>) -> Self {
        let bind_input = cx.new(|cx| TextInput::new(cx, DEFAULT_BIND, DEFAULT_BIND));
        let bind_sub = cx.subscribe(&bind_input, |this: &mut GraphEditor, _, _: &Submit, cx| {
            if this.remote.host_info.is_none() && !this.remote.host_busy {
                this.start_remote_server(cx);
            }
        });
        let ssh_host_input = cx.new(|cx| TextInput::new(cx, "", "user@192.168.0.10"));
        let remote_port_input = cx.new(|cx| TextInput::new(cx, "7878", "7878"));
        let token_input = cx.new(|cx| TextInput::new(cx, "", "원격 서버 접속 토큰").masked());
        let key_file_input = cx.new(|cx| TextInput::new(cx, "", "비워두면 기본 ~/.ssh 키 사용"));
        let remote_chat_input =
            cx.new(|cx| TextInput::new(cx, "", "원격 에이전트에게 메시지 보내기… (Shift+Enter 줄바꿈)").chat());
        let remote_chat_sub = cx.subscribe(&remote_chat_input, |this: &mut GraphEditor, _, _: &Submit, cx| {
            this.send_remote_chat(cx);
        });

        Self {
            bind_input,
            _bind_sub: bind_sub,
            host_slot: Arc::new(Mutex::new(None)),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            host_info: None,
            host_gen: 0,
            host_busy: false,
            host_error: None,
            token_visible: false,

            ssh_host_input,
            remote_port_input,
            token_input,
            key_file_input,
            remote_chat_input,
            _remote_chat_sub: remote_chat_sub,

            conn: None,
            client_gen: 0,
            connecting: false,
            refreshing: false,
            sending: false,
            client_error: None,
            log_scroll: ScrollHandle::new(),
        }
    }
}

enum PollFailure {
    TunnelDead(String),
    Request(String),
}

struct PollSuccess {
    state: RemoteStateSnapshot,
    log: Option<(u64, bool, Vec<RemoteLogEntry>, u64)>,
}

// ───────────────────────────── helpers ─────────────────────────────

fn mask_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() <= 12 {
        return "••••••••".to_string();
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••••••{tail}")
}

fn normalize_bind_addr(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_BIND.to_string();
    }
    if !trimmed.contains(':') {
        return format!("{trimmed}:7878");
    }
    trimmed.to_string()
}

fn is_loopback_addr(addr: &str) -> bool {
    addr.starts_with("127.") || addr.starts_with("[::1]") || addr.starts_with("localhost:")
}

/// Splits an optional `:ssh_port` suffix from `user@host:2222` (leaves IPv6 or bare hosts intact).
fn parse_ssh_host(raw: &str) -> (String, Option<u16>) {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') || trimmed.matches(':').count() != 1 {
        return (trimmed.to_string(), None);
    }
    if let Some((host, port_str)) = trimmed.split_once(':')
        && !host.is_empty()
        && let Ok(port) = port_str.parse::<u16>()
        && port > 0
    {
        return (host.to_string(), Some(port));
    }
    (trimmed.to_string(), None)
}

fn validate_browser_url(url: &str) -> anyhow::Result<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("지원하지 않는 URL 형식이에요");
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("URL에 허용되지 않는 문자가 포함되어 있어요");
    }
    Ok(())
}

fn open_url_in_browser(url: &str) -> anyhow::Result<()> {
    validate_browser_url(url)?;
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
}

fn parse_remote_state(v: &Value) -> RemoteStateSnapshot {
    let nodes = v["nodes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|n| {
                    let id = n["id"].as_u64()?;
                    let name = n["name"].as_str().unwrap_or("agent").to_string();
                    let runtime_label = n["runtime_label"]
                        .as_str()
                        .or_else(|| n["runtime"].as_str())
                        .unwrap_or("CLI")
                        .to_string();
                    let status = n["status"].as_str().unwrap_or("idle").to_string();
                    let turns = n["turns"].as_u64().unwrap_or(0);
                    let queued = n["queued"].as_u64().unwrap_or(0);
                    let archived = n["archived"].as_bool().unwrap_or(false);
                    let log_next_seq = n["log_next_seq"].as_u64().unwrap_or(0);
                    Some(RemoteNodeSummary {
                        id,
                        name,
                        runtime_label,
                        status,
                        turns,
                        queued,
                        archived,
                        log_next_seq,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    RemoteStateSnapshot {
        nodes,
        workspace: v["workspace"].as_str().unwrap_or_default().to_string(),
        total_turns: v["total_turns"].as_u64().unwrap_or(0),
        max_total_turns: v["max_total_turns"].as_u64().unwrap_or(0),
        version: v["version"].as_u64().unwrap_or(0),
    }
}

fn parse_remote_log(v: &Value) -> (Vec<RemoteLogEntry>, u64) {
    let entries = v["entries"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|e| RemoteLogEntry {
                    seq: e["seq"].as_u64().unwrap_or(0),
                    time: e["time"].as_str().unwrap_or_default().to_string(),
                    kind: e["kind"].as_str().unwrap_or("System").to_string(),
                    text: e["text"].as_str().unwrap_or_default().to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let next_seq = v["next_seq"].as_u64().unwrap_or(0);
    (entries, next_seq)
}

fn parse_status(s: &str) -> Status {
    match s {
        "running" => Status::Running,
        "waiting" => Status::Waiting,
        "error" => Status::Error,
        "archived" => Status::Archived,
        _ => Status::Idle,
    }
}

fn runtime_color(label: &str) -> u32 {
    let lower = label.to_ascii_lowercase();
    if lower.contains("claude") {
        Runtime::ClaudeCli.color()
    } else if lower.contains("codex") {
        Runtime::CodexCli.color()
    } else if lower.contains("antigravity") || lower.contains("agy") {
        Runtime::Agy.color()
    } else {
        MUTED
    }
}

fn log_kind_style(kind: &str) -> (&'static str, u32, usize) {
    match kind {
        "UserIn" => ("사용자", ACCENT, 600),
        "RequestIn" => ("요청 수신", BLUE, 400),
        "ReplyIn" => ("답장 수신", BLUE, 400),
        "Assistant" => ("응답", GREEN, 800),
        "ReplyOut" => ("답장", GREEN, 600),
        "SendOut" => ("요청 전송", BLUE, 400),
        "Thinking" => ("생각", AMBER, 240),
        "Tool" => ("도구", AMBER, 240),
        "ToolResult" => ("도구 결과", FAINT, 240),
        "Error" => ("오류", RED, 600),
        _ => ("시스템", BORDER_STRONG, 320),
    }
}

fn summarize_log_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        format!("{}…", trimmed.chars().take(max_chars).collect::<String>())
    }
}

// ───────────────────────────── editor actions ─────────────────────────────

impl GraphEditor {
    /// True when the local host server is running or an SSH client connection is active.
    pub(super) fn is_remote_active(&self) -> bool {
        self.remote.host_info.is_some() || self.remote.conn.is_some()
    }

    /// Synchronously stops both the host server and any active SSH tunnel during app shutdown.
    pub(super) fn stop_remote_all_sync(&mut self) {
        self.remote.shutdown_flag.store(true, Ordering::Relaxed);
        self.remote.host_gen = self.remote.host_gen.wrapping_add(1);
        self.remote.client_gen = self.remote.client_gen.wrapping_add(1);
        self.remote.host_info = None;
        self.remote.host_busy = false;
        self.remote.connecting = false;
        if let Some(srv) = self.remote.host_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            srv.stop();
        }
        if let Some(conn) = self.remote.conn.take() {
            conn.tunnel.stop();
        }
    }

    /// Rebinds the running host server to the newly active graph's `AgentRuntime`
    /// while preserving the exact same bind address/port and access token.
    pub(super) fn rebind_remote_server_if_running(&mut self, cx: &mut Context<Self>) {
        let Some(info) = self.remote.host_info.clone() else { return };
        self.remote.host_gen = self.remote.host_gen.wrapping_add(1);
        let op_gen = self.remote.host_gen;
        self.remote.host_busy = true;
        self.remote.host_error = None;

        let slot = self.remote.host_slot.clone();
        let shutdown_flag = self.remote.shutdown_flag.clone();
        let rt = self.runtime.clone();
        let terminal = self.terminal.clone();
        let addr = info.addr.clone();
        let token = info.token.clone();
        let graph_name = self.active_graph_name();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(old) = guard.take() {
                        old.stop();
                    }
                    if shutdown_flag.load(Ordering::Relaxed) {
                        bail!("종료 중");
                    }
                    let srv = RemoteServer::start(&addr, Some(token), rt, terminal)?;
                    let info = HostServerInfo::from_server(&srv);
                    if srv.is_running() {
                        *guard = Some(srv);
                    }
                    Ok::<HostServerInfo, anyhow::Error>(info)
                })
                .await;

            this.update(cx, |this, cx| {
                if this.shutting_down || this.remote.host_gen != op_gen {
                    return;
                }
                this.remote.host_busy = false;
                match res {
                    Ok(info) => {
                        let bound = info.addr.clone();
                        this.remote.host_info = Some(info);
                        this.remote.host_error = None;
                        this.notice(format!("원격 서버를 '{graph_name}' 그래프로 재연결했어요 ({bound})"));
                    }
                    Err(e) => {
                        this.remote.host_info = None;
                        this.remote.host_error = Some(format!("그래프 전환 후 재시작 실패: {e:#}"));
                        this.notice(format!("그래프 전환 후 원격 서버를 다시 켜지 못했어요: {e:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Starts the local remote-control HTTP/JSON server on a background thread.
    pub(super) fn start_remote_server(&mut self, cx: &mut Context<Self>) {
        if self.remote.host_busy {
            return;
        }
        let bind_addr = normalize_bind_addr(self.remote.bind_input.read(cx).text());
        self.remote.host_gen = self.remote.host_gen.wrapping_add(1);
        let op_gen = self.remote.host_gen;
        self.remote.host_busy = true;
        self.remote.host_error = None;
        cx.notify();

        let slot = self.remote.host_slot.clone();
        let shutdown_flag = self.remote.shutdown_flag.clone();
        let rt = self.runtime.clone();
        let terminal = self.terminal.clone();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(old) = guard.take() {
                        old.stop();
                    }
                    if shutdown_flag.load(Ordering::Relaxed) {
                        bail!("종료 중");
                    }
                    let srv = RemoteServer::start(&bind_addr, None, rt, terminal)?;
                    let info = HostServerInfo::from_server(&srv);
                    if srv.is_running() {
                        *guard = Some(srv);
                    }
                    Ok::<HostServerInfo, anyhow::Error>(info)
                })
                .await;

            this.update(cx, |this, cx| {
                if this.shutting_down || this.remote.host_gen != op_gen {
                    return;
                }
                this.remote.host_busy = false;
                match res {
                    Ok(info) => {
                        let bound = info.addr.clone();
                        this.remote.host_info = Some(info);
                        this.remote.host_error = None;
                        this.notice(format!("원격 호스트 서버를 켰어요 ({bound})"));
                    }
                    Err(e) => {
                        this.remote.host_info = None;
                        this.remote.host_error = Some(format!("{e:#}"));
                        this.notice(format!("원격 서버를 켜지 못했어요: {e:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Stops the local remote-control server on a background thread.
    pub(super) fn stop_remote_server(&mut self, cx: &mut Context<Self>) {
        self.remote.host_gen = self.remote.host_gen.wrapping_add(1);
        let op_gen = self.remote.host_gen;
        self.remote.host_info = None;
        self.remote.host_busy = true;
        self.remote.host_error = None;
        cx.notify();

        let slot = self.remote.host_slot.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(srv) = guard.take() {
                        srv.stop();
                    }
                })
                .await;

            this.update(cx, |this, cx| {
                if this.remote.host_gen == op_gen {
                    this.remote.host_busy = false;
                    this.notice("원격 호스트 서버를 껐어요.");
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn open_remote_url(&mut self, url: String, cx: &mut Context<Self>) {
        if let Err(e) = open_url_in_browser(&url) {
            self.notice(format!("브라우저를 열지 못했어요: {e:#}"));
            cx.notify();
        }
    }

    pub(super) fn pick_ssh_key_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("SSH 개인 키 파일 선택".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let text = path.display().to_string();
            this.update(cx, |this, cx| {
                this.remote.key_file_input.update(cx, |i, cx| i.set_text(text, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Starts an SSH port-forwarding tunnel and verifies the remote API on a background thread.
    pub(super) fn connect_remote_ssh(&mut self, cx: &mut Context<Self>) {
        if self.remote.connecting {
            return;
        }
        let raw_host = self.remote.ssh_host_input.read(cx).text().trim().to_string();
        let raw_port = self.remote.remote_port_input.read(cx).text().trim().to_string();
        let token = self.remote.token_input.read(cx).text().trim().to_string();
        let key_file = self.remote.key_file_input.read(cx).text().trim().to_string();

        if raw_host.is_empty() {
            self.remote.client_error = Some("SSH 호스트를 입력해 주세요 (예: user@192.168.0.10).".into());
            cx.notify();
            return;
        }
        let remote_port: u16 = if raw_port.is_empty() {
            7878
        } else {
            match raw_port.parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => {
                    self.remote.client_error = Some("원격 포트는 1~65535 숫자여야 해요.".into());
                    cx.notify();
                    return;
                }
            }
        };
        if token.is_empty() {
            self.remote.client_error = Some("원격 서버의 접속 토큰을 입력해 주세요.".into());
            cx.notify();
            return;
        }

        let (ssh_target, ssh_port) = parse_ssh_host(&raw_host);
        let identity = (!key_file.is_empty()).then_some(key_file);

        // Clean up any previous connection first.
        if let Some(prev) = self.remote.conn.take() {
            prev.tunnel.stop();
        }
        self.remote.client_gen = self.remote.client_gen.wrapping_add(1);
        let op_gen = self.remote.client_gen;
        self.remote.connecting = true;
        self.remote.refreshing = false;
        self.remote.client_error = None;
        cx.notify();

        let shutdown_flag = self.remote.shutdown_flag.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let tunnel = SshTunnel::start(&ssh_target, remote_port, None, ssh_port, identity.as_deref())?;
                    tunnel.wait_ready(SSH_READY_TIMEOUT)?;
                    if shutdown_flag.load(Ordering::Relaxed) {
                        tunnel.stop();
                        bail!("종료 중");
                    }
                    let client = RemoteClient::new(tunnel.local_port(), token);
                    let state_val = client.fetch_state()?;
                    let state = parse_remote_state(&state_val);
                    Ok::<(Arc<SshTunnel>, RemoteClient, RemoteStateSnapshot), anyhow::Error>((
                        Arc::new(tunnel),
                        client,
                        state,
                    ))
                })
                .await;

            this.update(cx, |this, cx| {
                if this.shutting_down || this.remote.client_gen != op_gen {
                    if let Ok((tunnel, _, _)) = res {
                        tunnel.stop();
                    }
                    return;
                }
                this.remote.connecting = false;
                match res {
                    Ok((tunnel, client, state)) => {
                        let target = tunnel.target().to_string();
                        let lp = tunnel.local_port();
                        this.remote.conn = Some(RemoteConnection {
                            tunnel,
                            client,
                            state,
                            selected_node: None,
                            log_node: None,
                            log_entries: Vec::new(),
                            log_next_seq: 0,
                            poll_error: None,
                        });
                        this.remote.client_error = None;
                        this.notice(format!("SSH 원격 연결됨: {target} (로컬 :{lp})"));
                    }
                    Err(e) => {
                        this.remote.client_error = Some(format!("{e:#}"));
                        this.notice(format!("SSH 원격 연결 실패: {e:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn cancel_remote_connect(&mut self, cx: &mut Context<Self>) {
        self.remote.client_gen = self.remote.client_gen.wrapping_add(1);
        self.remote.connecting = false;
        self.remote.client_error = Some("연결을 취소했어요.".into());
        cx.notify();
    }

    pub(super) fn disconnect_remote_ssh(&mut self, cx: &mut Context<Self>) {
        self.remote.client_gen = self.remote.client_gen.wrapping_add(1);
        self.remote.connecting = false;
        self.remote.refreshing = false;
        self.remote.sending = false;
        if let Some(conn) = self.remote.conn.take() {
            conn.tunnel.stop();
            self.notice("SSH 원격 연결을 끊었어요.");
        }
        cx.notify();
    }

    /// Periodic 2s background refresh called from `poll_runtimes` (never blocks UI).
    pub(super) fn poll_remote_client(&mut self, cx: &mut Context<Self>) {
        if self.remote.conn.is_some() && !self.remote.refreshing {
            self.refresh_remote_client(false, cx);
        }
    }

    pub(super) fn refresh_remote_client(&mut self, force_log: bool, cx: &mut Context<Self>) {
        let Some(conn) = self.remote.conn.as_ref() else { return };
        if self.remote.refreshing && !force_log {
            return;
        }
        self.remote.refreshing = true;
        let op_gen = self.remote.client_gen;
        let tunnel = conn.tunnel.clone();
        let client = conn.client.clone();
        let selected_node = conn.selected_node;
        let log_node = conn.log_node;
        let log_since = conn.log_next_seq;
        if force_log {
            cx.notify();
        }

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if !tunnel.is_alive() {
                        let err = tunnel
                            .last_error()
                            .unwrap_or_else(|| "SSH 터널 프로세스가 종료되었어요".into());
                        return Err(PollFailure::TunnelDead(err));
                    }
                    let state_val = client
                        .fetch_state()
                        .map_err(|e| PollFailure::Request(format!("{e:#}")))?;
                    let state = parse_remote_state(&state_val);

                    let log = if let Some(nid) = selected_node {
                        let node_next = state.nodes.iter().find(|n| n.id == nid).map(|n| n.log_next_seq);
                        if let Some(remote_next) = node_next {
                            let changed_node = log_node != Some(nid);
                            let reset_log = !changed_node && remote_next < log_since;
                            if changed_node || reset_log || remote_next != log_since || force_log {
                                let since = if changed_node || reset_log { 0 } else { log_since };
                                match client.fetch_node_log(nid, since) {
                                    Ok(v) => {
                                        let (entries, next_seq) = parse_remote_log(&v);
                                        Some((nid, since == 0, entries, next_seq))
                                    }
                                    Err(_) => None,
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    Ok(PollSuccess { state, log })
                })
                .await;

            this.update(cx, |this, cx| {
                if this.shutting_down || this.remote.client_gen != op_gen {
                    return;
                }
                this.remote.refreshing = false;
                match res {
                    Ok(ok) => {
                        let Some(conn) = this.remote.conn.as_mut() else { return };
                        conn.state = ok.state;
                        conn.poll_error = None;
                        if let Some(sel) = conn.selected_node
                            && !conn.state.nodes.iter().any(|n| n.id == sel)
                        {
                            conn.selected_node = None;
                            conn.log_node = None;
                            conn.log_entries.clear();
                            conn.log_next_seq = 0;
                        }
                        if let Some((nid, replace, entries, next_seq)) = ok.log
                            && conn.selected_node == Some(nid)
                        {
                            let added = !entries.is_empty();
                            if replace || conn.log_node != Some(nid) {
                                conn.log_entries = entries;
                                conn.log_node = Some(nid);
                            } else {
                                conn.log_entries.extend(entries);
                            }
                            if conn.log_entries.len() > REMOTE_LOG_KEEP {
                                let drop_n = conn.log_entries.len() - REMOTE_LOG_KEEP;
                                conn.log_entries.drain(..drop_n);
                            }
                            conn.log_next_seq = next_seq;
                            if added {
                                this.remote.log_scroll.scroll_to_bottom();
                            }
                        }
                    }
                    Err(PollFailure::TunnelDead(err)) => {
                        if let Some(conn) = this.remote.conn.take() {
                            conn.tunnel.stop();
                        }
                        this.remote.client_error = Some(format!("SSH 터널이 끊어졌어요: {err}"));
                        this.notice(format!("SSH 원격 연결이 끊어졌어요: {err}"));
                    }
                    Err(PollFailure::Request(err)) => {
                        if let Some(conn) = this.remote.conn.as_mut() {
                            conn.poll_error = Some(err);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn select_remote_node(&mut self, node_id: u64, cx: &mut Context<Self>) {
        let Some(conn) = self.remote.conn.as_mut() else { return };
        if conn.selected_node == Some(node_id) {
            return;
        }
        conn.selected_node = Some(node_id);
        conn.log_node = None;
        conn.log_entries.clear();
        conn.log_next_seq = 0;
        cx.notify();
        self.refresh_remote_client(true, cx);
    }

    pub(super) fn send_remote_chat(&mut self, cx: &mut Context<Self>) {
        if self.remote.sending {
            return;
        }
        let Some(conn) = self.remote.conn.as_ref() else { return };
        let Some(node_id) = conn.selected_node else {
            self.notice("먼저 원격 에이전트를 선택하세요.");
            cx.notify();
            return;
        };
        let text = self.remote.remote_chat_input.read(cx).text().trim().to_string();
        if text.is_empty() {
            return;
        }
        let client = conn.client.clone();
        let op_gen = self.remote.client_gen;
        self.remote.sending = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { client.send_message(node_id, &text) })
                .await;

            this.update(cx, |this, cx| {
                this.remote.sending = false;
                if this.shutting_down || this.remote.client_gen != op_gen {
                    return;
                }
                match res {
                    Ok(()) => {
                        this.remote.remote_chat_input.update(cx, |i, cx| i.set_text("", cx));
                        this.refresh_remote_client(true, cx);
                    }
                    Err(e) => {
                        this.notice(format!("원격 메시지 전송 실패: {e:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn remote_stop_node(&mut self, node_id: u64, cx: &mut Context<Self>) {
        let Some(conn) = self.remote.conn.as_ref() else { return };
        let client = conn.client.clone();
        let op_gen = self.remote.client_gen;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { client.stop_node(node_id) })
                .await;
            this.update(cx, |this, cx| {
                if this.shutting_down || this.remote.client_gen != op_gen {
                    return;
                }
                match res {
                    Ok(()) => {
                        this.notice("원격 에이전트를 중지했어요.");
                        this.refresh_remote_client(true, cx);
                    }
                    Err(e) => this.notice(format!("원격 에이전트 중지 실패: {e:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn remote_stop_all(&mut self, cx: &mut Context<Self>) {
        let Some(conn) = self.remote.conn.as_ref() else { return };
        let client = conn.client.clone();
        let op_gen = self.remote.client_gen;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { client.stop_all() })
                .await;
            this.update(cx, |this, cx| {
                if this.shutting_down || this.remote.client_gen != op_gen {
                    return;
                }
                match res {
                    Ok(()) => {
                        this.notice("원격 PC의 모든 에이전트와 터미널을 정지했어요.");
                        this.refresh_remote_client(true, cx);
                    }
                    Err(e) => this.notice(format!("원격 모두 정지 실패: {e:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ───────────────────────────── rendering ─────────────────────────────

    pub(super) fn render_remote_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .id("remote-panel")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.render_host_section(cx))
            .child(self.render_client_section(cx))
    }

    fn render_host_section(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let busy = self.remote.host_busy;
        let token_visible = self.remote.token_visible;
        let active_graph_name = self.active_graph_name();
        let copied_token = self.copied_key.as_deref() == Some("remote-token");
        let copied_ssh = self.copied_key.as_deref() == Some("remote-ssh");
        let copied_url = self.copied_key.as_deref() == Some("remote-url");

        let body = if let Some(info) = &self.remote.host_info {
            let token_shown = if token_visible {
                info.token.clone()
            } else {
                mask_token(&info.token)
            };
            let url_shown = if token_visible {
                info.web_url.clone()
            } else {
                format!("http://127.0.0.1:{}/?token={}", info.port, mask_token(&info.token))
            };
            let token_copy = info.token.clone();
            let ssh_copy = info.ssh_cmd.clone();
            let url_copy = info.web_url.clone();
            let url_open = info.web_url.clone();
            let non_loopback = !is_loopback_addr(&info.addr);

            card()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(status_badge(GREEN, format!("실행 중 · {}", info.addr)))
                        .child(div().flex_1())
                        .child(
                            ghost("remote-host-stop")
                                .flex_none()
                                .whitespace_nowrap()
                                .border_1()
                                .border_color(alpha(RED, 0x66))
                                .text_color(rgb(RED))
                                .text_xs()
                                .child(if busy { "끄는 중…" } else { "■ 서버 끄기" })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if !this.remote.host_busy {
                                        this.stop_remote_server(cx);
                                    }
                                })),
                        ),
                )
                .when(non_loopback, |d| {
                    d.child(
                        div()
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
                            .bg(alpha(AMBER, 0x18))
                            .border_1()
                            .border_color(alpha(AMBER, 0x55))
                            .text_xs()
                            .text_color(rgb(AMBER))
                            .child("루프백 외 주소에 바인딩됨 · 평문 HTTP이므로 SSH 터널 사용을 권장해요."),
                    )
                })
                // Token block
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child("접속 토큰"))
                                .child(div().flex_1())
                                .child(
                                    ghost("remote-token-toggle")
                                        .flex_none()
                                        .px_2()
                                        .py_0p5()
                                        .text_size(px(11.))
                                        .child(if token_visible { "숨기기" } else { "보기" })
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.remote.token_visible = !this.remote.token_visible;
                                            cx.notify();
                                        })),
                                )
                                .child(copy_button("remote-copy-token", copied_token).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.copy_text("remote-token".into(), token_copy.clone(), cx);
                                    }),
                                )),
                        )
                        .child(mono_box(token_shown)),
                )
                // SSH tunnel command block
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(MUTED))
                                        .child("SSH 터널 명령 (접속할 PC에서 실행)"),
                                )
                                .child(div().flex_1())
                                .child(copy_button("remote-copy-ssh", copied_ssh).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.copy_text("remote-ssh".into(), ssh_copy.clone(), cx);
                                    }),
                                )),
                        )
                        .child(mono_box(info.ssh_cmd.clone())),
                )
                // Web console URL block
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child("웹 콘솔 URL"))
                                .child(div().flex_1())
                                .child(copy_button("remote-copy-url", copied_url).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.copy_text("remote-url".into(), url_copy.clone(), cx);
                                    }),
                                ))
                                .child(
                                    ghost("remote-open-host-url")
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .px_2()
                                        .py_0p5()
                                        .border_1()
                                        .border_color(alpha(ACCENT, 0x66))
                                        .text_size(px(11.))
                                        .text_color(rgb(ACCENT))
                                        .child("↗ 브라우저")
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.open_remote_url(url_open.clone(), cx);
                                        })),
                                ),
                        )
                        .child(mono_box(url_shown)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child(format!("공유 중 그래프: {active_graph_name} · 그래프 전환 시 같은 포트로 자동 재연결돼요.")),
                )
        } else {
            card()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(status_badge(FAINT, if busy { "준비 중…".into() } else { "꺼짐".into() })),
                )
                .child(
                    div()
                        .text_xs()
                        .line_height(relative(1.45))
                        .text_color(rgb(MUTED))
                        .child("이 PC에서 원격 API와 웹 콘솔을 열어요. 기본 바인드는 127.0.0.1이며 SSH 포트 포워딩으로 안전하게 접속할 수 있어요."),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child("바인드 주소"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().min_w_0().child(self.remote.bind_input.clone()))
                                .child(
                                    primary_button("remote-host-start", if busy { "켜는 중…" } else { "서버 켜기" }).on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.start_remote_server(cx);
                                        }),
                                    ),
                                ),
                        ),
                )
                .when_some(self.remote.host_error.clone(), |d, err| d.child(error_banner(err)))
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("이 PC 공유 (호스트 서버)"))
            .child(body)
    }

    fn render_client_section(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let body = if let Some(conn) = &self.remote.conn {
            self.render_connected_client(conn, cx).into_any_element()
        } else {
            self.render_client_connect_form(cx).into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("다른 PC 원격 접속 (SSH 클라이언트)"))
            .child(body)
    }

    fn render_client_connect_form(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connecting = self.remote.connecting;
        card()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .line_height(relative(1.45))
                    .text_color(rgb(MUTED))
                    .child("원격 PC에서 호스트 서버(또는 ai-graph --serve)를 켠 뒤 SSH 터널로 연결하세요. 비밀번호 입력 없는 키 인증이 필요해요."),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child("SSH 호스트"))
                            .child(self.remote.ssh_host_input.clone()),
                    )
                    .child(
                        div()
                            .w(px(96.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child("원격 포트"))
                            .child(self.remote.remote_port_input.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child("토큰"))
                    .child(self.remote.token_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child("SSH 키 파일 (선택)"))
                            .child(div().flex_1())
                            .child(
                                ghost("remote-pick-key")
                                    .flex_none()
                                    .px_2()
                                    .py_0p5()
                                    .text_size(px(11.))
                                    .child("찾아보기…")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.pick_ssh_key_file(cx);
                                    })),
                            ),
                    )
                    .child(self.remote.key_file_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!connecting, |d| {
                        d.child(primary_button("remote-ssh-connect", "SSH 연결").on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.connect_remote_ssh(cx);
                            },
                        )))
                    })
                    .when(connecting, |d| {
                        d.child(status_badge(ACCENT, "SSH 터널 연결 중…".into()))
                            .child(div().flex_1())
                            .child(
                                ghost("remote-ssh-cancel")
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_xs()
                                    .child("취소")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.cancel_remote_connect(cx);
                                    })),
                            )
                    }),
            )
            .when_some(self.remote.client_error.clone(), |d, err| d.child(error_banner(err)))
    }

    fn render_connected_client(
        &self,
        conn: &RemoteConnection,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let target = conn.tunnel.target().to_string();
        let local_port = conn.tunnel.local_port();
        let remote_port = conn.tunnel.remote_port();
        let web_url = conn.client.web_url();
        let running = conn.state.nodes.iter().filter(|n| n.status == "running").count();
        let ws_short = (!conn.state.workspace.trim().is_empty()).then(|| folder_name(&conn.state.workspace));
        let refreshing = self.remote.refreshing;

        let stats = {
            let mut s = format!(
                "에이전트 {} · 실행 중 {} · 턴 {}/{}",
                conn.state.nodes.len(),
                running,
                conn.state.total_turns,
                conn.state.max_total_turns
            );
            if let Some(ws) = ws_short {
                s.push_str(&format!(" · {ws}"));
            }
            s
        };

        let node_rows: Vec<_> = conn
            .state
            .nodes
            .iter()
            .map(|n| {
                let id = n.id;
                let selected = conn.selected_node == Some(id);
                let st = parse_status(&n.status);
                let rt_color = runtime_color(&n.runtime_label);
                let meta = if n.queued > 0 {
                    format!("{} · {}턴 · 대기 {}", n.runtime_label, n.turns, n.queued)
                } else {
                    format!("{} · {}턴", n.runtime_label, n.turns)
                };
                div()
                    .id(("remote-agent-row", id))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(rgb(RAISED)).border_color(rgb(ACCENT)))
                    .when(!selected, |d| {
                        d.bg(rgb(BG))
                            .border_color(rgb(BORDER))
                            .hover(|s| s.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)))
                    })
                    .child(dot(rt_color, 7.5))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if n.archived { rgb(FAINT) } else { rgb(TEXT) })
                                    .child(n.name.clone()),
                            )
                            .child(div().text_xs().text_color(rgb(FAINT)).child(meta)),
                    )
                    .child(status_pill(st))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select_remote_node(id, cx);
                    }))
            })
            .collect();

        let selected_detail = conn
            .selected_node
            .and_then(|nid| conn.state.nodes.iter().find(|n| n.id == nid))
            .map(|node| self.render_remote_node_detail(conn, node, cx));

        card()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(status_badge(
                        GREEN,
                        format!("연결됨 · {target} (로컬 :{local_port} → :{remote_port})"),
                    ))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(stats)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(
                        ghost("remote-client-web")
                            .flex_none()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(alpha(ACCENT, 0x66))
                            .text_color(rgb(ACCENT))
                            .text_xs()
                            .child("↗ 웹 콘솔")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.open_remote_url(web_url.clone(), cx);
                            })),
                    )
                    .child(
                        ghost("remote-client-refresh")
                            .flex_none()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .text_xs()
                            .child(if refreshing { "새로고침 중…" } else { "새로고침" })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.refresh_remote_client(true, cx);
                            })),
                    )
                    .child(
                        ghost("remote-client-stop-all")
                            .flex_none()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(alpha(RED, 0x66))
                            .text_color(rgb(RED))
                            .text_xs()
                            .child("■ 원격 모두 정지")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.remote_stop_all(cx);
                            })),
                    )
                    .child(
                        ghost("remote-client-disconnect")
                            .flex_none()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .text_xs()
                            .child("연결 끊기")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.disconnect_remote_ssh(cx);
                            })),
                    ),
            )
            .when_some(conn.poll_error.clone(), |d, err| {
                d.child(error_banner(format!("동기화 오류: {err}")))
            })
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child(format!("원격 에이전트 ({})", conn.state.nodes.len())),
                    )
                    .when(node_rows.is_empty(), |d| {
                        d.child(div().text_xs().text_color(rgb(FAINT)).child("원격 그래프에 에이전트가 없어요."))
                    })
                    .children(node_rows),
            )
            .when_some(selected_detail, |d, detail| d.child(detail))
    }

    fn render_remote_node_detail(
        &self,
        conn: &RemoteConnection,
        node: &RemoteNodeSummary,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let node_id = node.id;
        let st = parse_status(&node.status);
        let sending = self.remote.sending;
        let skip = conn.log_entries.len().saturating_sub(REMOTE_LOG_RENDER_MAX);
        let log_rows: Vec<_> = conn.log_entries[skip..]
            .iter()
            .map(|entry| {
                let (kind_lbl, bar_color, max_chars) = log_kind_style(&entry.kind);
                let body = summarize_log_text(&entry.text, max_chars);
                let text_color = match entry.kind.as_str() {
                    "Error" => RED,
                    "Thinking" | "System" => MUTED,
                    "Tool" | "ToolResult" => MUTED,
                    _ => TEXT,
                };
                div()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .bg(rgb(SURFACE))
                    .border_l_2()
                    .border_color(rgb(bar_color))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(FAINT))
                            .child(format!("{} · {kind_lbl}", entry.time)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(relative(1.4))
                            .text_color(rgb(text_color))
                            .child(body),
                    )
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap_2p5()
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dot(runtime_color(&node.runtime_label), 7.5))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(preview(&node.name, 28)),
                    )
                    .child(status_pill(st))
                    .child(div().flex_1())
                    .child(
                        ghost("remote-node-stop")
                            .flex_none()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(alpha(RED, 0x66))
                            .text_color(rgb(RED))
                            .text_xs()
                            .child("■ 개별 중지")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remote_stop_node(node_id, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("remote-node-log")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .track_scroll(&self.remote.log_scroll)
                    .rounded_lg()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .when(log_rows.is_empty(), |d| {
                        d.child(
                            div()
                                .py_4()
                                .flex()
                                .justify_center()
                                .text_xs()
                                .text_color(rgb(FAINT))
                                .child("로그가 아직 없어요. 아래에서 메시지를 보내 보세요."),
                        )
                    })
                    .children(log_rows),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER_STRONG))
                    .child(
                        div()
                            .id("remote-chat-scroll")
                            .w_full()
                            .min_w_0()
                            .max_h(px(100.))
                            .overflow_x_hidden()
                            .overflow_y_scroll()
                            .child(self.remote.remote_chat_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child("Enter 전송 · Shift+Enter 줄바꿈"))
                            .child(div().flex_1())
                            .child(
                                primary_button("remote-chat-send", if sending { "전송 중…" } else { "전송" }).on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.send_remote_chat(cx);
                                    }),
                                ),
                            ),
                    ),
            )
    }
}

// ───────────────────────────── small UI helpers ─────────────────────────────

fn status_badge(color: u32, text: String) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1()
        .rounded_full()
        .bg(alpha(color, 0x20))
        .border_1()
        .border_color(alpha(color, 0x55))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(if color == FAINT { rgb(MUTED) } else { rgb(color) })
        .child(dot(color, 6.))
        .child(text)
}

fn primary_button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .whitespace_nowrap()
        .px_3()
        .py_1p5()
        .rounded_lg()
        .bg(rgb(ACCENT))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(BG))
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .child(label)
}

fn mono_box(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .w_full()
        .min_w_0()
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .bg(rgb(CODE_BG))
        .border_1()
        .border_color(rgb(BORDER))
        .font_family("Consolas")
        .text_xs()
        .text_color(rgb(TEXT))
        .overflow_hidden()
        .child(text.into())
}

fn error_banner(msg: impl Into<SharedString>) -> impl IntoElement {
    div()
        .px_2p5()
        .py_2()
        .rounded_md()
        .bg(alpha(RED, 0x18))
        .border_1()
        .border_color(alpha(RED, 0x55))
        .text_xs()
        .line_height(relative(1.4))
        .text_color(rgb(RED))
        .child(msg.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks_tokens_safely() {
        assert_eq!(mask_token("short"), "••••••••");
        assert_eq!(mask_token("0123456789abcdef0123456789abcdef"), "012345••••••••cdef");
    }

    #[test]
    fn normalizes_bind_address_and_detects_loopback() {
        assert_eq!(normalize_bind_addr(""), DEFAULT_BIND);
        assert_eq!(normalize_bind_addr("  "), DEFAULT_BIND);
        assert_eq!(normalize_bind_addr("127.0.0.1"), "127.0.0.1:7878");
        assert_eq!(normalize_bind_addr("0.0.0.0:9000"), "0.0.0.0:9000");
        assert!(is_loopback_addr("127.0.0.1:7878"));
        assert!(is_loopback_addr("[::1]:7878"));
        assert!(!is_loopback_addr("0.0.0.0:7878"));
    }

    #[test]
    fn parses_optional_ssh_port_from_host() {
        assert_eq!(parse_ssh_host("user@192.168.0.10"), ("user@192.168.0.10".into(), None));
        assert_eq!(parse_ssh_host("user@192.168.0.10:2222"), ("user@192.168.0.10".into(), Some(2222)));
        assert_eq!(parse_ssh_host("[::1]"), ("[::1]".into(), None));
        assert_eq!(parse_ssh_host("user@host:0"), ("user@host:0".into(), None));
    }

    #[test]
    fn validates_browser_urls() {
        assert!(validate_browser_url("http://127.0.0.1:7878/?token=abcd").is_ok());
        assert!(validate_browser_url("https://example.com").is_ok());
        assert!(validate_browser_url("file:///C:/Windows/calc.exe").is_err());
        assert!(validate_browser_url("http://127.0.0.1:7878/ & calc").is_err());
    }

    #[test]
    fn parses_remote_state_and_logs() {
        let state_v = json!({
            "nodes": [
                {
                    "id": 3,
                    "name": "boss",
                    "runtime_label": "Claude",
                    "status": "running",
                    "turns": 4,
                    "queued": 1,
                    "archived": false,
                    "log_next_seq": 12
                }
            ],
            "workspace": "C:\\proj\\demo",
            "total_turns": 7,
            "max_total_turns": 200,
            "version": 99
        });
        let st = parse_remote_state(&state_v);
        assert_eq!(st.nodes.len(), 1);
        assert_eq!(st.nodes[0].name, "boss");
        assert_eq!(st.nodes[0].turns, 4);
        assert_eq!(st.nodes[0].queued, 1);
        assert_eq!(st.nodes[0].log_next_seq, 12);
        assert_eq!(st.total_turns, 7);
        assert_eq!(st.max_total_turns, 200);
        assert_eq!(parse_status(&st.nodes[0].status), Status::Running);

        let log_v = json!({
            "entries": [
                { "seq": 10, "time": "12:00:01", "kind": "UserIn", "text": "hi" },
                { "seq": 11, "time": "12:00:02", "kind": "Assistant", "text": "hello" }
            ],
            "next_seq": 12
        });
        let (entries, next) = parse_remote_log(&log_v);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].kind, "UserIn");
        assert_eq!(entries[1].text, "hello");
        assert_eq!(next, 12);
    }
}
