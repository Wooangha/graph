//! Remote control: an authenticated HTTP/JSON API with an embedded web console, an SSH tunnel
//! manager, and a tiny HTTP client for driving another machine's `ai-graph`.
//!
//! The server listens on 127.0.0.1 by default; reach it from elsewhere through
//! `ssh -N -L <port>:127.0.0.1:<port> user@host`. Every `/api/*` call needs the bearer token
//! (`Authorization: Bearer <token>` or `?token=<token>`).

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use serde_json::{Value, json};

use crate::model::{NODE_H, Runtime};
use crate::client::{DirEntry, DirListing};
use crate::daemon::Hub;
use crate::runtime::{AgentRuntime, Party};
use crate::terminal::{TermLineKind, TerminalRunner};

/// Default bind address: loopback only, so the API is reached through an SSH tunnel.
pub const DEFAULT_BIND: &str = "127.0.0.1:7878";
/// Maximum request body size (5 MiB so a 3 MiB base64 image + JSON wrapper fits cleanly).
const MAX_BODY_BYTES: u64 = 5 * 1024 * 1024;
/// Maximum HTTP response size accepted by `RemoteClient` (16 MiB).
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum file size served by `GET /api/attachments/raw` (8 MiB).
const MAX_RAW_ATTACHMENT_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum bytes read from the tail of `daemon.log`.
const MAX_DAEMON_LOG_TAIL_BYTES: u64 = 128 * 1024;
/// Requests returned by `/api/state` (most recent).
const MAX_STATE_REQUESTS: usize = 200;
/// Terminal lines returned by `/api/terminal`.
const MAX_TERM_LINES: usize = 1000;
/// Child directories returned by the backend filesystem browser.
const MAX_FS_DIRS: usize = 200;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ───────────────────────────── server ─────────────────────────────

struct Ctx {
    token: String,
    hub: Arc<Hub>,
}

pub struct RemoteServer {
    server: Mutex<Option<Arc<tiny_http::Server>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    shutdown: Arc<AtomicBool>,
    addr: SocketAddr,
    token: String,
}

impl RemoteServer {
    /// Binds `bind_addr` (e.g. `127.0.0.1:7878`, `0.0.0.0:7878`, or port 0 for any free port) and
    /// serves the API on a background thread. `token` defaults to 32 random bytes (64 hex chars).
    pub fn start(bind_addr: &str, token: Option<String>, hub: Arc<Hub>) -> anyhow::Result<Self> {
        let token = match token.map(|t| t.trim().to_string()) {
            Some(t) if t.is_empty() => bail!("the remote token must not be empty"),
            Some(t) => t,
            None => random_token(),
        };
        let server = Arc::new(tiny_http::Server::http(bind_addr).map_err(|e| anyhow::anyhow!("binding {bind_addr}: {e}"))?);
        let addr = server.server_addr().to_ip().context("the remote server has no IP address")?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let ctx = Arc::new(Ctx { token: token.clone(), hub });
        let thread = {
            let (server, shutdown) = (server.clone(), shutdown.clone());
            std::thread::spawn(move || serve(server, ctx, shutdown))
        };
        Ok(Self { server: Mutex::new(Some(server)), thread: Mutex::new(Some(thread)), shutdown, addr, token })
    }

    /// The bound address, e.g. `127.0.0.1:7878`.
    pub fn addr(&self) -> String {
        self.addr.to_string()
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    #[allow(dead_code)]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Whether the listener is still up (false after `stop`).
    #[allow(dead_code)]
    pub fn is_running(&self) -> bool {
        !self.shutdown.load(Ordering::Relaxed)
    }

    /// The port-forwarding command to run on the controlling machine.
    pub fn ssh_command(&self, user_host: &str) -> String {
        let p = self.port();
        format!("ssh -N -L {p}:127.0.0.1:{p} {user_host}")
    }

    /// The console URL as seen through the tunnel (or locally).
    #[allow(dead_code)]
    pub fn web_url(&self) -> String {
        format!("http://127.0.0.1:{}/?token={}", self.port(), self.token)
    }

    /// Stops accepting requests, joins the server thread and releases the port. Idempotent.
    pub fn stop(&self) {
        if self.shutdown.swap(true, Ordering::Relaxed) {
            return;
        }
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(server) = &server {
            server.unblock();
        }
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.join().ok();
        }
        // Last reference: tiny_http closes its listener on drop.
        drop(server);
        // tiny_http wakes its accept thread by connecting to the bound address; on Windows a
        // 0.0.0.0 bind can't be connected to, so nudge it through loopback as well.
        let nudge = SocketAddr::from(([127, 0, 0, 1], self.addr.port()));
        TcpStream::connect_timeout(&nudge, Duration::from_millis(200)).ok();
    }
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve(server: Arc<tiny_http::Server>, ctx: Arc<Ctx>, shutdown: Arc<AtomicBool>) {
    // `recv` fails once `unblock` is called.
    while let Ok(req) = server.recv() {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        let ctx = ctx.clone();
        std::thread::spawn(move || handle_http(req, &ctx));
    }
}

type ApiResult = Result<Value, (u16, String)>;

fn api_err(code: u16, msg: impl Into<String>) -> (u16, String) {
    (code, msg.into())
}

fn handle_http(mut req: tiny_http::Request, ctx: &Ctx) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let query = parse_query(query);
    let method = req.method().clone();

    if path != "/api" && !path.starts_with("/api/") {
        match (&method, path) {
            (tiny_http::Method::Get, "/" | "/index.html") => respond_html(req),
            (tiny_http::Method::Get, "/favicon.ico") => respond_bytes(req, 204, Vec::new(), None),
            _ => respond_json(req, 404, &json!({ "error": "not found" })),
        }
        return;
    }
    if !authorized(&req, &query, &ctx.token) {
        respond_json(req, 401, &json!({ "error": "unauthorized" }));
        return;
    }
    if method == tiny_http::Method::Get && path == "/api/attachments/raw" {
        match read_allowed_attachment_bytes(&ctx.hub, &query) {
            Ok((bytes, content_type)) => respond_bytes(req, 200, bytes, Some(content_type)),
            Err((code, msg)) => respond_json(req, code, &json!({ "error": msg })),
        }
        return;
    }
    let body = match method {
        tiny_http::Method::Post | tiny_http::Method::Delete | tiny_http::Method::Put => read_body(&mut req),
        _ => Ok(Value::Null),
    };
    let result = body.and_then(|body| {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        route(ctx, &method, &segs, &query, &body)
    });
    match result {
        Ok(v) => respond_json(req, 200, &v),
        Err((code, msg)) => respond_json(req, code, &json!({ "error": msg })),
    }
}

fn route(ctx: &Ctx, method: &tiny_http::Method, segs: &[&str], query: &[(String, String)], body: &Value) -> ApiResult {
    use tiny_http::Method::{Get, Post, Put};
    let hub = &ctx.hub;
    let internal = |e: anyhow::Error| api_err(400, format!("{e:#}"));
    // Backend-wide routes.
    match (method, segs) {
        (Get, ["api", "ping"]) => {
            return Ok(json!({
                "ok": true,
                "pid": std::process::id(),
                "started_ms": hub.started_ms,
                "proto": crate::daemon::PROTOCOL_VERSION,
                "build_id": crate::client::build_id(),
                "app_version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
            }));
        }
        (Get, ["api", "health"]) => {
            return Ok(serde_json::to_value(hub.health()).unwrap_or_default());
        }
        (Get, ["api", "fs", "list"]) => return list_directory(query),
        (Get, ["api", "daemon", "log"]) => return read_daemon_log(hub, query),
        (Get, ["api", "quota", "claude"]) => {
            return Ok(serde_json::to_value(crate::quota::claude_quota_latest()).unwrap_or(Value::Null));
        }
        (Post, ["api", "attachments"]) => return upload_attachment(body),
        (Get, ["api", "graphs"]) => {
            return Ok(json!({ "index": hub.index(), "status": hub.graphs_status() }));
        }
        (Post, ["api", "store", op]) => return hub.store_op(op, body).map_err(internal),
        (Get, ["api", "settings"]) => return Ok(serde_json::to_value(hub.settings()).unwrap_or_default()),
        (Put, ["api", "settings"]) => {
            let s: crate::daemon::Settings = serde_json::from_value(body.clone()).map_err(|e| api_err(400, e.to_string()))?;
            hub.set_settings(s).map_err(internal)?;
            return Ok(serde_json::to_value(hub.settings()).unwrap_or_default());
        }
        (Post, ["api", "shutdown"]) => {
            hub.request_quit();
            return Ok(json!({ "ok": true }));
        }
        (Get, ["api", "terminal"]) => {
            let since = query_get(query, "since").and_then(|s| s.parse().ok()).unwrap_or(0);
            return Ok(terminal_json(&hub.terminal, since));
        }
        (Post, ["api", "terminal", "run"]) => {
            let command = body["command"].as_str().map(str::trim).unwrap_or_default();
            if command.is_empty() {
                return Err(api_err(400, "`command` is required"));
            }
            hub.terminal.run_command(command).map_err(|e| api_err(409, e))?;
            return Ok(json!({ "ok": true }));
        }
        (Post, ["api", "terminal", "stop"]) => {
            hub.terminal.stop();
            return Ok(json!({ "ok": true }));
        }
        _ => {}
    }
    // Graph routes: `/api/g/<id>/...` for a given graph, plain `/api/...` for the active one.
    let (loaded, rest): (_, Vec<&str>) = match segs {
        ["api", "g", gid, rest @ ..] => {
            (hub.graph(gid).map_err(|e| api_err(404, format!("{e:#}")))?, std::iter::once("api").chain(rest.iter().copied()).collect())
        }
        _ => (hub.active().map_err(|e| api_err(404, format!("{e:#}")))?, segs.to_vec()),
    };
    let rt = &loaded.rt;
    match (method, rest.as_slice()) {
        (Get, ["api", "state"]) => Ok(state_json(rt, &hub.terminal, &loaded.id)),
        (Post, ["api", "mirror"]) => Ok(mirror_json(rt, body)),
        (Put, ["api", "graph"]) => put_graph(rt, body),
        (Get, ["api", "node", id, "log"]) => {
            let since = query_get(query, "since").and_then(|s| s.parse().ok()).unwrap_or(0);
            node_log(rt, parse_id(id)?, since)
        }
        (Post, ["api", "node", id, action]) => node_action(rt, parse_id(id)?, action, body),
        (Post, ["api", "request", id, "retry"]) => {
            let receipt = rt.retry_request(parse_id(id)?).map_err(|e| api_err(409, e.to_string()))?;
            Ok(json!({ "ok": true, "request_id": receipt.request_id, "queued": receipt.queued }))
        }
        (Post, ["api", "request", id, "cancel"]) => {
            rt.cancel_queued(parse_id(id)?).map_err(|e| api_err(409, e.to_string()))?;
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "stop_all"]) => {
            rt.stop_all();
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "continue"]) => {
            rt.continue_paused();
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "discard"]) => {
            rt.discard_paused();
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "reset_all_sessions"]) => {
            rt.reset_all_sessions();
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "clear_completed_requests"]) => {
            rt.clear_completed_requests();
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "agent"]) => add_agent(rt, body),
        (Post, ["api", "edge"]) => edit_edge(rt, body, true),
        (tiny_http::Method::Delete, ["api", "edge"]) => edit_edge(rt, body, false),
        _ => Err(api_err(404, "not found")),
    }
}

fn directory_error(error: std::io::Error, path: &Path) -> (u16, String) {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => 404,
        std::io::ErrorKind::PermissionDenied => 403,
        std::io::ErrorKind::NotADirectory | std::io::ErrorKind::InvalidInput => 400,
        _ => 500,
    };
    api_err(code, format!("cannot list directory {}: {error}", path.display()))
}

fn strip_windows_verbatim(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    s.into_owned()
}

fn list_directory(query: &[(String, String)]) -> ApiResult {
    let requested = match query_get(query, "path").filter(|path| !path.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            #[cfg(windows)]
            const HOME_VAR: &str = "USERPROFILE";
            #[cfg(not(windows))]
            const HOME_VAR: &str = "HOME";
            let home = std::env::var_os(HOME_VAR).filter(|home| !home.is_empty())
                .ok_or_else(|| api_err(500, format!("the backend's {HOME_VAR} is not set")))?;
            PathBuf::from(home)
        }
    };
    let path = requested.canonicalize().map_err(|error| directory_error(error, &requested))?;
    let entries = std::fs::read_dir(&path).map_err(|error| directory_error(error, &path))?;
    let include_hidden = query_get(query, "hidden") == Some("1");
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| directory_error(error, &path))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        let child = entry.path();
        // Follow directory symlinks so they can be browsed like other directories.
        if child.is_dir() {
            dirs.push(DirEntry {
                name,
                has_ai_graph: child.join(".ai-graph").is_dir(),
                path: strip_windows_verbatim(&child),
            });
        }
    }
    dirs.sort_by(|left, right| left.name.cmp(&right.name));
    dirs.truncate(MAX_FS_DIRS);
    let listing = DirListing {
        parent: path.parent().map(strip_windows_verbatim),
        path: strip_windows_verbatim(&path),
        dirs,
    };
    serde_json::to_value(listing).map_err(|error| api_err(500, format!("serializing directory listing: {error}")))
}

/// Long-poll for a client mirroring a graph: waits (up to `wait_ms`, at most 25 s) until the
/// runtime version differs from `version`, then returns everything a UI shows. Logs are sent
/// incrementally from each node's `logs[id]` (next seq the client lacks); `reset` means the client
/// must replace that node's log.
fn mirror_json(rt: &AgentRuntime, body: &Value) -> Value {
    let known = body["version"].as_u64();
    let wait = Duration::from_millis(body["wait_ms"].as_u64().unwrap_or(0).min(25_000));
    let deadline = Instant::now() + wait;
    while known == Some(rt.version()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(40));
    }
    let version = rt.version();
    let s = rt.lock();
    let nodes: Vec<Value> = s
        .nodes
        .iter()
        .map(|(id, st)| {
            let next = st.log_next_seq();
            let first = st.log.first().map_or(next, |l| l.seq);
            let have = body["logs"][id.to_string()].as_u64();
            let (reset, entries): (bool, Vec<&crate::runtime::LogEntry>) = match have {
                Some(h) if h >= first && h <= next => (false, st.log.iter().filter(|e| e.seq >= h).collect()),
                _ => (true, st.log.iter().collect()),
            };
            json!({
                "id": id,
                "status": st.status.label(),
                "turns": st.turns,
                "usage": {
                    "input_tokens": st.usage.input_tokens,
                    "output_tokens": st.usage.output_tokens,
                    "cost_usd": st.usage.cost_usd,
                    "has_usage": st.usage.has_usage,
                    "has_cost": st.usage.has_cost,
                },
                "active": st.active,
                "session_id": st.session_id,
                "queued": st.queued(),
                "inbox": st.inbox,
                "current": st.current,
                "dropped_entries": st.dropped_entries,
                "resumed": st.resumed,
                "failure_kind": st.failure_kind,
                "first_seq": first,
                "next_seq": next,
                "idle_ms": st.idle_ms(),
                "reset": reset,
                "log": entries,
                "draft": st.draft,
            })
        })
        .collect();
    let mut requests: Vec<&crate::runtime::Request> = s.requests.values().collect();
    requests.sort_by_key(|r| r.id);
    json!({
        "version": version,
        "graph_rev": s.graph_rev,
        "graph": s.graph,
        "paused": s.paused,
        "total_turns": s.total_turns,
        "total_usage": s.total_usage,
        "budget_fraction": s.budget_fraction(),
        "budget_warning": s.budget_fraction().is_some_and(|fraction| fraction >= 0.8),
        "max_total_turns": s.max_total_turns,
        "group_turns": s.group_turns,
        "nodes": nodes,
        "requests": requests,
    })
}

/// A client's edited graph: folds in what agents changed since `seen_rev` (like the desktop
/// editor always did), applies it, and bumps the revision so other clients pick it up.
fn put_graph(rt: &AgentRuntime, body: &Value) -> ApiResult {
    let mut graph: crate::model::Graph =
        serde_json::from_value(body["graph"].clone()).map_err(|e| api_err(400, format!("invalid graph: {e}")))?;
    let seen = body["seen_rev"].as_u64().unwrap_or(0);
    let rev = rt.apply_editor_graph(&mut graph, seen).map_err(|e| api_err(400, e.to_string()))?;
    Ok(json!({ "graph": graph, "graph_rev": rev }))
}

fn parse_id(s: &str) -> Result<u64, (u16, String)> {
    s.parse().map_err(|_| api_err(400, format!("invalid id {s:?}")))
}

/// Bumps the runtime's UI version after a direct graph edit (`bump` is private to the runtime;
/// clearing the log of a node that can't exist changes nothing else).
fn nudge(rt: &AgentRuntime) {
    rt.clear_log(u64::MAX);
}

fn state_json(rt: &AgentRuntime, terminal: &TerminalRunner, graph_id: &str) -> Value {
    let version = rt.version();
    let s = rt.lock();
    let name_of = |p: Party| match p {
        Party::User => "user".to_string(),
        Party::Node(id) => s.graph.node(id).map(|n| n.name.clone()).unwrap_or_else(|| format!("#{id}")),
    };
    let nodes: Vec<Value> = s
        .graph
        .nodes
        .iter()
        .map(|n| {
            let mut v = serde_json::to_value(n).unwrap_or_else(|_| json!({ "id": n.id, "name": n.name }));
            v["runtime_label"] = json!(n.runtime.label());
            match s.nodes.get(&n.id) {
                Some(st) => {
                    v["status"] = json!(st.status.label());
                    v["queued"] = json!(st.queued());
                    v["inbox"] = json!(st.inbox);
                    v["current"] = json!(st.current);
                    v["dropped_entries"] = json!(st.dropped_entries);
                    v["failure_kind"] = json!(st.failure_kind);
                    v["turns"] = json!(st.turns);
                    v["usage"] = json!({
                        "input_tokens": st.usage.input_tokens,
                        "output_tokens": st.usage.output_tokens,
                        "cost_usd": st.usage.cost_usd,
                        "has_usage": st.usage.has_usage,
                        "has_cost": st.usage.has_cost,
                    });
                    v["session_id"] = json!(st.session_id);
                    v["log_len"] = json!(st.log.len());
                    v["log_next_seq"] = json!(st.log_next_seq());
                }
                None => {
                    v["status"] = json!(if n.archived { "archived" } else { "idle" });
                    v["queued"] = json!(0);
                    v["turns"] = json!(0);
                    v["usage"] = json!(null);
                    v["log_len"] = json!(0);
                    v["log_next_seq"] = json!(0);
                }
            }
            v
        })
        .collect();
    let mut reqs: Vec<_> = s.requests.values().collect();
    reqs.sort_by_key(|r| r.id);
    let skip = reqs.len().saturating_sub(MAX_STATE_REQUESTS);
    let requests: Vec<Value> = reqs[skip..]
        .iter()
        .map(|r| {
            let mut v = serde_json::to_value(r).unwrap_or_else(|_| json!({ "id": r.id }));
            v["from_name"] = json!(name_of(r.from));
            v["from_id"] = json!(match r.from {
                Party::User => None,
                Party::Node(id) => Some(id),
            });
            v["to_name"] = json!(name_of(Party::Node(r.to)));
            v
        })
        .collect();
    let out = json!({
        "nodes": nodes,
        "edges": s.graph.edges,
        "groups": s.graph.groups,
        "workspace": s.graph.workspace,
        "limits": s.graph.limits,
        "requests": requests,
        "total_turns": s.total_turns,
        "total_usage": s.total_usage,
        "budget_fraction": s.budget_fraction(),
        "budget_warning": s.budget_fraction().is_some_and(|fraction| fraction >= 0.8),
        "max_total_turns": s.max_total_turns,
        "graph_rev": s.graph_rev,
        "version": version,
        "graph_id": graph_id,
        "paused": s.paused,
    });
    drop(s);
    let mut out = out;
    out["terminal"] = json!({
        "cwd": terminal.cwd().display().to_string(),
        "running": terminal.is_running(),
        "version": terminal.version(),
    });
    out
}

fn node_log(rt: &AgentRuntime, id: u64, since: u64) -> ApiResult {
    let s = rt.lock();
    let st = s.nodes.get(&id).ok_or_else(|| api_err(404, format!("unknown node {id}")))?;
    let entries: Vec<&crate::runtime::LogEntry> = st.log.iter().filter(|e| e.seq >= since).collect();
    Ok(json!({
        "node": id,
        "entries": entries,
        "first_seq": st.log.first().map_or(st.log_next_seq(), |l| l.seq),
        "next_seq": st.log_next_seq(),
        "reset": since < st.log.first().map_or(st.log_next_seq(), |l| l.seq) || since > st.log_next_seq(),
        "log_len": st.log.len(),
        "dropped_entries": st.dropped_entries,
    }))
}

fn node_action(rt: &AgentRuntime, id: u64, action: &str, body: &Value) -> ApiResult {
    if rt.lock().graph.node(id).is_none() {
        return Err(api_err(404, format!("대상 에이전트가 없어요 (#{id})")));
    }
    match action {
        "message" => {
            let content = body["content"].as_str().unwrap_or_default();
            if content.trim().is_empty() {
                return Err(api_err(400, "메시지를 입력해 주세요"));
            }
            let receipt = rt.user_message(id, content.to_string()).map_err(|e| api_err(409, e.to_string()))?;
            Ok(json!({ "ok": true, "request_id": receipt.request_id, "queued": receipt.queued }))
        }
        "stop" => {
            rt.stop_node(id);
            Ok(json!({ "ok": true }))
        }
        "reset" => {
            rt.reset_session(id);
            Ok(json!({ "ok": true }))
        }
        "clear_log" => {
            rt.clear_log(id);
            Ok(json!({ "ok": true }))
        }
        "archive" => {
            let archived = body["archived"].as_bool().unwrap_or(true);
            rt.set_archived(id, archived);
            Ok(json!({ "ok": true, "archived": archived }))
        }
        other => Err(api_err(404, format!("unknown action {other:?}"))),
    }
}

fn add_agent(rt: &AgentRuntime, body: &Value) -> ApiResult {
    let runtime_name = body["runtime"].as_str().unwrap_or("claude");
    let runtime = Runtime::parse(runtime_name).ok_or_else(|| api_err(400, format!("unknown runtime {runtime_name:?}")))?;
    let text = |k: &str| body[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let (name, description, system_prompt, model) = (text("name"), text("description"), text("system_prompt"), text("model"));
    let effort = text("effort");

    let mut s = rt.lock();
    if let Some(raw) = body["name"].as_str() {
        s.graph.validate_name(raw, None).map_err(|e| api_err(409, e))?;
    }
    let x = s.graph.nodes.iter().map(|n| n.x).fold(f32::MAX, f32::min);
    let y = s.graph.nodes.iter().map(|n| n.y).fold(f32::MIN, f32::max);
    let (x, y) = if s.graph.nodes.is_empty() { (40.0, 40.0) } else { (x, y + NODE_H + 40.0) };
    let id = s.graph.add_agent(runtime, x, y);
    let node = s.graph.node_mut(id).expect("just added");
    if let Some(v) = name {
        node.name = v;
    }
    if let Some(v) = description {
        node.description = v;
    }
    if let Some(v) = system_prompt {
        node.system_prompt = v;
    }
    if let Some(v) = model {
        node.model = v;
    }
    if let Some(v) = effort {
        node.effort = v;
    }
    let out = json!({ "id": id, "name": node.name, "runtime": runtime.label() });
    s.graph_rev += 1;
    let graph = s.graph.clone();
    drop(s);
    // Creates the node's runtime state (inbox, token) the same way an editor sync would.
    rt.sync_graph(&graph);
    nudge(rt);
    Ok(out)
}

fn edit_edge(rt: &AgentRuntime, body: &Value, add: bool) -> ApiResult {
    let (Some(from), Some(to)) = (body["from"].as_u64(), body["to"].as_u64()) else {
        return Err(api_err(400, "`from` and `to` ids are required"));
    };
    let mut s = rt.lock();
    if add {
        s.graph.add_edge(from, to).map_err(|e| api_err(400, e))?;
    } else {
        let before = s.graph.edges.len();
        s.graph.edges.retain(|e| !(e.from == from && e.to == to));
        if s.graph.edges.len() == before {
            return Err(api_err(404, format!("no edge {from} → {to}")));
        }
    }
    s.graph_rev += 1;
    drop(s);
    nudge(rt);
    Ok(json!({ "ok": true }))
}

fn terminal_json(terminal: &TerminalRunner, since: u64) -> Value {
    let (cwd, running, lines) = terminal.snapshot(MAX_TERM_LINES);
    let next_seq = lines.last().map_or(0, |l| l.seq + 1);
    let lines: Vec<Value> = lines
        .iter()
        .filter(|l| l.seq >= since)
        .map(|l| {
            let kind = match l.kind {
                TermLineKind::Command => "command",
                TermLineKind::Stdout => "stdout",
                TermLineKind::Stderr => "stderr",
                TermLineKind::System => "system",
            };
            json!({ "seq": l.seq, "kind": kind, "text": l.text })
        })
        .collect();
    json!({
        "cwd": cwd.display().to_string(),
        "running": running,
        "version": terminal.version(),
        "lines": lines,
        "next_seq": next_seq,
    })
}

/// Redacts bearer tokens and `?token=...` query parameters from log text before returning it.
fn redact_log_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &input[i..];
        let matched = if rest.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("token=")) {
            Some((6, "token=***"))
        } else if rest.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("bearer ")) {
            Some((7, "Bearer ***"))
        } else {
            None
        };
        if let Some((prefix_len, replacement)) = matched {
            out.push_str(replacement);
            i += prefix_len;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'&' | b'"' | b'\'' | b')' | b'>' | b',')
            {
                i += 1;
            }
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn read_tail_string(path: &Path, max_bytes: u64) -> String {
    use std::io::Seek as _;
    let Ok(mut file) = std::fs::File::open(path) else { return String::new() };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max_bytes {
        let _ = file.seek(std::io::SeekFrom::End(-(max_bytes as i64)));
    }
    let mut buf = Vec::new();
    let _ = file.take(max_bytes).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).into_owned();
    // If we seeked mid-line, drop the partial first line unless it was the only line.
    if len > max_bytes
        && let Some((_, rest)) = text.split_once('\n')
        && !rest.is_empty()
    {
        return rest.to_string();
    }
    text
}

fn read_daemon_log(hub: &Hub, query: &[(String, String)]) -> ApiResult {
    let limit = query_get(query, "lines").and_then(|s| s.parse::<usize>().ok()).unwrap_or(100).clamp(1, 500);
    let path = hub.store.root().join("daemon.log");
    let raw = read_tail_string(&path, MAX_DAEMON_LOG_TAIL_BYTES);
    let tail: Vec<&str> = raw.lines().rev().take(limit).collect::<Vec<_>>().into_iter().rev().collect();
    let redacted = redact_log_secrets(&tail.join("\n"));
    Ok(json!({
        "path": path.display().to_string(),
        "lines": redacted,
    }))
}

fn allowed_attachment_roots(hub: &Hub) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(att) = crate::attachments::attachments_dir().canonicalize() {
        roots.push(att);
    }
    let index = hub.index();
    for ws in &index.workspaces {
        if !ws.path.trim().is_empty()
            && let Ok(canon) = PathBuf::from(&ws.path).canonicalize()
            && !roots.contains(&canon)
        {
            roots.push(canon);
        }
    }
    for g in &index.graphs {
        if !g.workspace.trim().is_empty()
            && let Ok(canon) = PathBuf::from(&g.workspace).canonicalize()
            && !roots.contains(&canon)
        {
            roots.push(canon);
        }
    }
    roots
}

fn content_type_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

fn read_allowed_attachment_bytes(hub: &Hub, query: &[(String, String)]) -> Result<(Vec<u8>, &'static str), (u16, String)> {
    let raw_path = query_get(query, "path").map(str::trim).filter(|p| !p.is_empty())
        .ok_or_else(|| api_err(400, "`path` query parameter is required"))?;
    if raw_path.chars().any(char::is_control) {
        return Err(api_err(400, "invalid attachment path"));
    }
    let canonical = PathBuf::from(raw_path).canonicalize()
        .map_err(|e| api_err(404, format!("attachment not found: {e}")))?;
    if !canonical.is_file() {
        return Err(api_err(400, "attachment path is not a file"));
    }
    let roots = allowed_attachment_roots(hub);
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(api_err(403, "attachment path is outside allowed workspaces and attachments directory"));
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| api_err(500, format!("reading attachment metadata: {e}")))?;
    if meta.len() > MAX_RAW_ATTACHMENT_BYTES {
        return Err(api_err(413, "attachment exceeds maximum allowed size"));
    }
    let bytes = std::fs::read(&canonical).map_err(|e| api_err(500, format!("reading attachment: {e}")))?;
    Ok((bytes, content_type_for_path(&canonical)))
}

fn upload_attachment(body: &Value) -> ApiResult {
    let ext = body["ext"].as_str().map(str::trim).unwrap_or_default().to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp") {
        return Err(api_err(400, "unsupported image extension"));
    }
    let b64 = body["data_base64"].as_str().unwrap_or_default();
    if b64.is_empty() {
        return Err(api_err(400, "`data_base64` is required"));
    }
    let bytes = decode_base64(b64).map_err(|e| api_err(400, format!("invalid base64: {e}")))?;
    if bytes.is_empty() || bytes.len() > 3 * 1024 * 1024 {
        return Err(api_err(400, "attachment size out of bounds"));
    }
    let path = crate::attachments::save_clipboard_image(&ext, &bytes)
        .map_err(|e| api_err(500, format!("saving attachment: {e:#}")))?;
    Ok(json!({ "path": path.display().to_string() }))
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn decode_base64(input: &str) -> Result<Vec<u8>, &'static str> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let v = val(b).ok_or("invalid character")?;
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

fn authorized(req: &tiny_http::Request, query: &[(String, String)], token: &str) -> bool {
    let header = req
        .headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))
        .and_then(|h| {
            let v = h.value.as_str().trim();
            v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).map(str::trim)
        });
    if let Some(given) = header
        && ct_eq(given.as_bytes(), token.as_bytes())
    {
        return true;
    }
    query_get(query, "token").is_some_and(|given| ct_eq(given.as_bytes(), token.as_bytes()))
}

/// Constant-time comparison: the time taken doesn't depend on where the inputs differ.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// 32 bytes as 64 hex chars, from SipHash keyed by the OS-seeded `RandomState`.
pub(crate) fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut out = String::with_capacity(64);
    for i in 0..4u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        h.write_u64(i);
        h.write_u32(std::process::id());
        h.write_usize(&out as *const String as usize);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

fn read_body(req: &mut tiny_http::Request) -> Result<Value, (u16, String)> {
    let mut buf = Vec::new();
    if req.as_reader().take(MAX_BODY_BYTES + 1).read_to_end(&mut buf).is_err() {
        return Err(api_err(400, "could not read the request body"));
    }
    if buf.len() as u64 > MAX_BODY_BYTES {
        return Err(api_err(413, "request too large"));
    }
    if buf.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&buf).map_err(|e| api_err(400, format!("invalid JSON: {e}")))
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

fn query_get<'a>(q: &'a [(String, String)], key: &str) -> Option<&'a str> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn percent_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => match (b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn header(s: &str) -> tiny_http::Header {
    s.parse().expect("static header")
}

fn respond_bytes(req: tiny_http::Request, code: u16, body: Vec<u8>, content_type: Option<&str>) {
    let mut resp = tiny_http::Response::from_data(body)
        .with_status_code(code)
        .with_header(header("Cache-Control: no-store"))
        .with_header(header("X-Content-Type-Options: nosniff"))
        .with_header(header("Referrer-Policy: no-referrer"));
    if let Some(ct) = content_type {
        resp = resp.with_header(header(&format!("Content-Type: {ct}")));
    }
    if code == 401 {
        resp = resp.with_header(header("WWW-Authenticate: Bearer"));
    }
    req.respond(resp).ok();
}

fn respond_json(req: tiny_http::Request, code: u16, v: &Value) {
    respond_bytes(req, code, v.to_string().into_bytes(), Some("application/json; charset=utf-8"));
}

fn respond_html(req: tiny_http::Request) {
    let resp = tiny_http::Response::from_data(CONSOLE_HTML.as_bytes().to_vec())
        .with_header(header("Content-Type: text/html; charset=utf-8"))
        .with_header(header("Cache-Control: no-store"))
        .with_header(header("X-Content-Type-Options: nosniff"))
        .with_header(header("Referrer-Policy: no-referrer"))
        .with_header(header("X-Frame-Options: DENY"))
        .with_header(header(
            "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ));
    req.respond(resp).ok();
}

// ───────────────────────────── SSH tunnel ─────────────────────────────

/// An `ssh -N -L` child process forwarding a local port to the remote machine's API port.
/// The process is killed on `stop` or drop.
pub struct SshTunnel {
    target: String,
    local_port: u16,
    child: Mutex<Option<Child>>,
    stderr: Arc<Mutex<String>>,
}

impl SshTunnel {
    /// Starts `ssh` forwarding `127.0.0.1:<local_port>` → the target's `127.0.0.1:<remote_port>`.
    /// `local_port: None` picks a free port. Fails right away if `ssh` can't start or exits at once
    /// (bad host, auth, or the forward can't be set up); use [`SshTunnel::wait_ready`] to wait until
    /// the forward accepts connections.
    #[cfg(test)]
    pub fn start(
        ssh_target: &str,
        remote_port: u16,
        local_port: Option<u16>,
        ssh_port: Option<u16>,
        identity_file: Option<&str>,
    ) -> anyhow::Result<Self> {
        Self::start_with_options(ssh_target, remote_port, local_port, ssh_port, identity_file, None, None)
    }

    pub fn start_with_options(
        ssh_target: &str,
        remote_port: u16,
        local_port: Option<u16>,
        ssh_port: Option<u16>,
        identity_file: Option<&str>,
        proxy_jump: Option<&str>,
        askpass: Option<&crate::machines::AskpassEnv>,
    ) -> anyhow::Result<Self> {
        let target = ssh_target.trim();
        validate_ssh_target(target)?;
        let local_port = match local_port {
            Some(p) if p != 0 => p,
            _ => free_local_port()?,
        };
        let args = ssh_args(
            target,
            remote_port,
            local_port,
            ssh_port,
            identity_file.map(str::trim).filter(|s| !s.is_empty()),
            proxy_jump.map(str::trim).filter(|s| !s.is_empty()),
            askpass.is_none(),
        );
        let mut cmd = Command::new("ssh");
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        if let Some(env) = askpass {
            crate::machines::apply_askpass_env(&mut cmd, env);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().context("could not start `ssh` (is OpenSSH installed and on PATH?)")?;
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(pipe) = child.stderr.take() {
            let sink = stderr.clone();
            std::thread::spawn(move || drain_stderr(pipe, sink));
        }
        let tunnel = Self { target: target.to_string(), local_port, child: Mutex::new(Some(child)), stderr };
        // Catch immediate failures (unknown host, refused auth, port in use) before reporting success.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(400) {
            if !tunnel.is_alive() {
                std::thread::sleep(Duration::from_millis(100));
                bail!("ssh exited: {}", tunnel.last_error().unwrap_or_else(|| "no output".into()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(tunnel)
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn is_alive(&self) -> bool {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// What `ssh` last wrote to stderr (trimmed), if anything.
    pub fn last_error(&self) -> Option<String> {
        let s = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    }

    /// Blocks until the local end accepts connections, ssh dies, or `timeout` passes.
    pub fn wait_ready(&self, timeout: Duration) -> anyhow::Result<()> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.local_port));
        let start = Instant::now();
        loop {
            if !self.is_alive() {
                bail!("ssh exited: {}", self.last_error().unwrap_or_else(|| "no output".into()));
            }
            if TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                bail!("the tunnel to {} did not come up within {:?}", self.target, timeout);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Kills the ssh process. Idempotent.
    pub fn stop(&self) {
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            c.kill().ok();
            c.wait().ok();
        }
    }
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Rejects targets that ssh would parse as options (e.g. `-oProxyCommand=…`) or split.
fn validate_ssh_target(target: &str) -> anyhow::Result<()> {
    if target.is_empty() {
        bail!("the SSH target is empty");
    }
    if target.starts_with('-') || target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("invalid SSH target {target:?}");
    }
    Ok(())
}

fn ssh_args(
    target: &str,
    remote_port: u16,
    local_port: u16,
    ssh_port: Option<u16>,
    identity: Option<&str>,
    proxy_jump: Option<&str>,
    batch_mode: bool,
) -> Vec<String> {
    let mut args: Vec<String> = ["-N", "-T", "-C"].map(String::from).to_vec();
    let mut opts = vec![
        "ExitOnForwardFailure=yes",
        "ServerAliveInterval=5",
        "ServerAliveCountMax=3",
        "TCPKeepAlive=yes",
        "ConnectTimeout=10",
        "StrictHostKeyChecking=accept-new",
    ];
    if batch_mode {
        opts.push("BatchMode=yes");
    }
    for opt in opts {
        args.push("-o".into());
        args.push(opt.into());
    }
    if let Some(jump) = proxy_jump {
        args.push("-J".into());
        args.push(jump.to_string());
    }
    if let Some(p) = ssh_port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    if let Some(i) = identity {
        args.push("-o".into());
        args.push("IdentitiesOnly=yes".into());
        args.push("-i".into());
        args.push(i.to_string());
    }
    args.push("-L".into());
    args.push(format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"));
    // `--` ends option parsing so the target is never read as a flag.
    args.push("--".into());
    args.push(target.to_string());
    args
}

fn free_local_port() -> anyhow::Result<u16> {
    let l = TcpListener::bind("127.0.0.1:0").context("finding a free local port")?;
    Ok(l.local_addr()?.port())
}

fn drain_stderr(mut pipe: impl std::io::Read, sink: Arc<Mutex<String>>) {
    const KEEP: usize = 4096;
    let mut buf = [0u8; 1024];
    while let Ok(n) = pipe.read(&mut buf) {
        if n == 0 {
            break;
        }
        let mut s = sink.lock().unwrap_or_else(|e| e.into_inner());
        s.push_str(&String::from_utf8_lossy(&buf[..n]));
        if s.len() > KEEP {
            let mut cut = s.len() - KEEP;
            while !s.is_char_boundary(cut) {
                cut += 1;
            }
            s.drain(..cut);
        }
    }
}

// ───────────────────────────── client ─────────────────────────────

/// Structured backend rejection, separate from transport/protocol failures.
#[derive(Debug)]
pub struct RemoteApiError {
    pub status: u16,
    pub message: String,
    method: String,
    path: String,
}

impl std::fmt::Display for RemoteApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: HTTP {}: {}", self.method, self.path, self.status, self.message)
    }
}

impl std::error::Error for RemoteApiError {}

/// A dependency-free HTTP/1.1 JSON client for a [`RemoteServer`] on `127.0.0.1:<port>`
/// (usually the local end of an [`SshTunnel`]).
#[derive(Clone, Debug)]
pub struct RemoteClient {
    host: String,
    port: u16,
    token: String,
    timeout: Duration,
}

impl RemoteClient {
    pub fn new(base_port: u16, token: String) -> Self {
        Self { host: "127.0.0.1".into(), port: base_port, token: token.trim().to_string(), timeout: Duration::from_secs(5) }
    }

    /// The same client with another read/write timeout (long polls need more than 5 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[allow(dead_code)]
    pub fn port(&self) -> u16 {
        self.port
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn fetch_state(&self) -> anyhow::Result<Value> {
        self.call("GET", "/api/state", None)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn fetch_node_log(&self, node_id: u64, since: u64) -> anyhow::Result<Value> {
        self.call("GET", &format!("/api/node/{node_id}/log?since={since}"), None)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn send_message(&self, node_id: u64, content: &str) -> anyhow::Result<crate::runtime::MessageReceipt> {
        let v = self.call("POST", &format!("/api/node/{node_id}/message"), Some(&json!({ "content": content })))?;
        Ok(serde_json::from_value(v)?)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn stop_node(&self, node_id: u64) -> anyhow::Result<()> {
        self.call("POST", &format!("/api/node/{node_id}/stop"), Some(&json!({}))).map(drop)
    }

    #[allow(dead_code)]
    pub fn reset_node(&self, node_id: u64) -> anyhow::Result<()> {
        self.call("POST", &format!("/api/node/{node_id}/reset"), Some(&json!({}))).map(drop)
    }

    #[allow(dead_code)]
    pub fn set_archived(&self, node_id: u64, archived: bool) -> anyhow::Result<()> {
        self.call("POST", &format!("/api/node/{node_id}/archive"), Some(&json!({ "archived": archived }))).map(drop)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn stop_all(&self) -> anyhow::Result<()> {
        self.call("POST", "/api/stop_all", Some(&json!({}))).map(drop)
    }

    /// Adds an agent; returns `{id, name, runtime}`.
    #[allow(dead_code)]
    pub fn add_agent(&self, runtime: &str, name: Option<&str>, description: Option<&str>) -> anyhow::Result<Value> {
        self.call("POST", "/api/agent", Some(&json!({ "runtime": runtime, "name": name, "description": description })))
    }

    #[allow(dead_code)]
    pub fn add_edge(&self, from: u64, to: u64) -> anyhow::Result<()> {
        self.call("POST", "/api/edge", Some(&json!({ "from": from, "to": to }))).map(drop)
    }

    #[allow(dead_code)]
    pub fn remove_edge(&self, from: u64, to: u64) -> anyhow::Result<()> {
        self.call("DELETE", "/api/edge", Some(&json!({ "from": from, "to": to }))).map(drop)
    }

    #[allow(dead_code)]
    pub fn run_terminal(&self, command: &str) -> anyhow::Result<()> {
        self.call("POST", "/api/terminal/run", Some(&json!({ "command": command }))).map(drop)
    }

    #[allow(dead_code)]
    pub fn stop_terminal(&self) -> anyhow::Result<()> {
        self.call("POST", "/api/terminal/stop", Some(&json!({}))).map(drop)
    }

    #[allow(dead_code)]
    pub fn fetch_terminal(&self) -> anyhow::Result<Value> {
        self.call("GET", "/api/terminal", None)
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn web_url(&self) -> String {
        format!("http://{}:{}/?token={}", self.host, self.port, self.token)
    }

    /// A JSON call; non-2xx statuses become errors carrying the server's `error` message.
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<Value> {
        let (code, text) = self.request_raw(method, path, body)?;
        let value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).with_context(|| format!("{method} {path}: invalid JSON response"))?
        };
        if !(200..300).contains(&code) {
            let msg = value["error"].as_str().unwrap_or("request failed");
            return Err(RemoteApiError { status: code, message: msg.into(), method: method.into(), path: path.into() }.into());
        }
        Ok(value)
    }

    /// Sends one request (`Connection: close`) and returns the status code and body text.
    pub fn request_raw(&self, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<(u16, String)> {
        let (code, bytes) = self.request_raw_bytes(method, path, body)?;
        Ok((code, String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Sends one request with a single overall deadline and 16 MiB response cap, returning raw bytes.
    pub fn request_raw_bytes(&self, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<(u16, Vec<u8>)> {
        let deadline = Instant::now() + self.timeout;
        let remaining = || -> anyhow::Result<Duration> {
            deadline.checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| anyhow::anyhow!("{method} {path}: request timed out after {:?}", self.timeout))
        };
        let addr: SocketAddr = format!("{}:{}", self.host, self.port).parse().context("invalid remote address")?;
        let mut stream = TcpStream::connect_timeout(&addr, remaining()?).with_context(|| format!("connecting to {addr}"))?;
        stream.set_write_timeout(Some(remaining()?))?;
        let payload = body.map(Value::to_string).unwrap_or_default();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nAccept: application/json\r\nConnection: close\r\n",
            self.host, self.port
        );
        if !self.token.is_empty() {
            head.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        if body.is_some() {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", payload.len()));
        stream.write_all(head.as_bytes())?;
        stream.write_all(payload.as_bytes())?;
        stream.flush()?;

        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            stream.set_read_timeout(Some(remaining()?))?;
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if raw.len() + n > MAX_RESPONSE_BYTES {
                        bail!("{method} {path}: response exceeded {MAX_RESPONSE_BYTES} bytes");
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e).with_context(|| format!("reading the response to {method} {path}")),
            }
        }
        parse_http_response_bytes(&raw)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
fn parse_http_response(raw: &[u8]) -> anyhow::Result<(u16, String)> {
    let (code, bytes) = parse_http_response_bytes(raw)?;
    Ok((code, String::from_utf8_lossy(&bytes).into_owned()))
}

fn parse_http_response_bytes(raw: &[u8]) -> anyhow::Result<(u16, Vec<u8>)> {
    let split = find(raw, b"\r\n\r\n").context("malformed HTTP response (no header end)")?;
    let head = std::str::from_utf8(&raw[..split]).context("non-UTF-8 HTTP headers")?;
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    let code: u16 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).context("malformed HTTP status line")?;
    let (mut chunked, mut length) = (false, None);
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if k == "content-length" {
            length = v.parse::<usize>().ok();
        }
    }
    let body = &raw[split + 4..];
    if chunked {
        Ok((code, decode_chunked(body)?))
    } else if let Some(n) = length {
        Ok((code, body[..n.min(body.len())].to_vec()))
    } else {
        Ok((code, body.to_vec()))
    }
}

fn decode_chunked(mut b: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let pos = find(b, b"\r\n").context("malformed chunk header")?;
        let line = std::str::from_utf8(&b[..pos])?;
        let size = usize::from_str_radix(line.split(';').next().unwrap_or_default().trim(), 16).context("bad chunk size")?;
        b = &b[pos + 2..];
        if size == 0 {
            return Ok(out);
        }
        if b.len() < size {
            bail!("truncated chunk");
        }
        out.extend_from_slice(&b[..size]);
        b = b[size..].strip_prefix(b"\r\n").unwrap_or(&b[size..]);
    }
}

// ───────────────────────────── web console ─────────────────────────────

const CONSOLE_HTML: &str = r###"<!doctype html>
<html lang="ko">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="referrer" content="no-referrer">
<title>AI Graph 원격 콘솔</title>
<style>
:root{--bg:#1a1918;--panel:#201f1e;--card:#262624;--line:#363431;--text:#ebe7e1;--muted:#9b958c;--accent:#d97757;--ok:#7bc47f;--warn:#e0b252;--err:#e0685a;--blue:#7ea6f0}
*{box-sizing:border-box}
html,body{margin:0;height:100%;background:var(--bg);color:var(--text);font:14px/1.5 system-ui,-apple-system,"Segoe UI","Malgun Gothic",sans-serif}
button,select,input,textarea{font:inherit;color:inherit}
button{background:var(--card);border:1px solid var(--line);border-radius:7px;padding:5px 11px;cursor:pointer}
button:hover{border-color:var(--accent)}
button.primary{background:var(--accent);border-color:var(--accent);color:#1a1918;font-weight:600}
button.danger{background:#3a2420;border-color:#6b3a30;color:#f0a596}
button.danger:hover{border-color:var(--err)}
input,select,textarea{background:var(--card);border:1px solid var(--line);border-radius:7px;padding:6px 9px;outline:none}
input:focus,select:focus,textarea:focus{border-color:var(--accent)}
header{display:flex;align-items:center;gap:12px;height:52px;padding:0 16px;background:var(--panel);border-bottom:1px solid var(--line)}
header h1{font-size:15px;margin:0;font-weight:600}
header h1 span{color:var(--accent)}
.dot{width:9px;height:9px;border-radius:50%;background:var(--muted);flex:none}
.dot.on{background:var(--ok)}.dot.off{background:var(--err)}
.stat{color:var(--muted);font-size:12px}
.spacer{flex:1}
main{display:grid;grid-template-columns:290px 1fr;height:calc(100% - 52px)}
aside{background:var(--panel);border-right:1px solid var(--line);display:flex;flex-direction:column;min-height:0}
aside h2{font-size:12px;color:var(--muted);text-transform:uppercase;letter-spacing:.06em;margin:14px 14px 6px}
#agents{flex:1;overflow:auto;padding:0 8px 8px}
.agent{display:flex;align-items:center;gap:8px;padding:8px 10px;border-radius:8px;cursor:pointer;border:1px solid transparent}
.agent:hover{background:var(--card)}
.agent.sel{background:var(--card);border-color:var(--accent)}
.agent .nm{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.agent .rt{font-size:11px;color:var(--muted)}
.agent.archived .nm{color:var(--muted);text-decoration:line-through}
.badge{font-size:11px;padding:1px 8px;border-radius:99px;background:#34322f;color:var(--muted);white-space:nowrap}
.badge.running{background:var(--accent);color:#1a1918}
.badge.waiting{background:#2b3550;color:var(--blue)}
.badge.error{background:#43241f;color:var(--err)}
.badge.answered{background:#263a28;color:var(--ok)}
.badge.interrupted{background:#3d3420;color:var(--warn)}
.badge.open{background:#3a2a22;color:var(--accent)}
.newagent{border-top:1px solid var(--line);padding:10px;display:grid;grid-template-columns:1fr 1fr;gap:6px}
.newagent input{grid-column:1/3}
section{display:flex;flex-direction:column;min-height:0;min-width:0}
.tabs{display:flex;gap:2px;padding:8px 12px 0;border-bottom:1px solid var(--line);background:var(--panel)}
.tab{border:none;background:none;border-radius:7px 7px 0 0;padding:7px 14px;color:var(--muted)}
.tab.on{background:var(--bg);color:var(--text);box-shadow:inset 0 2px 0 var(--accent)}
.view{display:none;flex:1;flex-direction:column;min-height:0}
.view.on{display:flex}
.bar{display:flex;align-items:center;gap:8px;padding:10px 16px;border-bottom:1px solid var(--line);flex-wrap:wrap}
.bar .title{font-weight:600}
.scroll{flex:1;overflow:auto;padding:10px 16px;min-height:0}
.empty{color:var(--muted);padding:30px;text-align:center}
.e{padding:6px 10px;margin:4px 0;border-radius:8px;background:var(--panel);border-left:3px solid var(--line);white-space:pre-wrap;word-break:break-word}
.e .k{font-size:11px;color:var(--muted);margin-right:6px}
.e.UserIn{border-left-color:var(--accent);background:#2a2320}
.e.Assistant,.e.ReplyOut{border-left-color:var(--ok)}
.e.Thinking{color:var(--muted);font-style:italic}
.e.Tool,.e.ToolResult{font-family:ui-monospace,Consolas,monospace;font-size:12px;color:#c9c3ba}
.e.SendOut,.e.RequestIn,.e.ReplyIn{border-left-color:var(--blue)}
.e.System{color:var(--muted);background:transparent}
.e.Error{border-left-color:var(--err);color:#f0a596}
.composer{display:flex;gap:8px;padding:10px 16px;border-top:1px solid var(--line);background:var(--panel)}
.composer textarea{flex:1;resize:none;height:58px}
.req{background:var(--panel);border:1px solid var(--line);border-radius:9px;padding:9px 12px;margin:6px 0}
.req .hd{display:flex;gap:8px;align-items:center;font-size:12px;color:var(--muted);margin-bottom:4px}
.req .hd b{color:var(--text)}
.req .c{white-space:pre-wrap;word-break:break-word}
.req .r{white-space:pre-wrap;word-break:break-word;margin-top:6px;padding-top:6px;border-top:1px dashed var(--line);color:#cfd8c9}
#term{font-family:ui-monospace,Consolas,monospace;font-size:12.5px;white-space:pre-wrap;word-break:break-all}
#term .command{color:var(--accent)}#term .stderr{color:var(--err)}#term .system{color:var(--muted)}
.composer input{flex:1;font-family:ui-monospace,Consolas,monospace}
.modal{position:fixed;inset:0;background:rgba(0,0,0,.6);display:none;align-items:center;justify-content:center;z-index:10}
.modal.on{display:flex}
.modal .box{background:var(--panel);border:1px solid var(--line);border-radius:12px;padding:20px;width:min(420px,92vw);display:flex;flex-direction:column;gap:10px}
.modal .box p{margin:0;color:var(--muted);font-size:13px}
#toast{position:fixed;right:16px;bottom:16px;background:var(--card);border:1px solid var(--line);border-radius:9px;padding:9px 14px;display:none;max-width:60vw;z-index:20}
#toast.on{display:block}
@media(max-width:760px){main{grid-template-columns:1fr;grid-template-rows:auto 1fr}aside{max-height:36vh}}
</style>
</head>
<body>
<header>
  <div class="dot" id="conn"></div>
  <h1>AI Graph <span>원격</span></h1>
  <span class="stat" id="stats"></span>
  <div class="spacer"></div>
  <button class="danger" id="stopAll">■ 모두 정지</button>
</header>
<main>
  <aside>
    <h2>에이전트</h2>
    <div id="agents"></div>
    <div class="newagent">
      <select id="newRt"><option value="claude">Claude</option><option value="codex">Codex</option><option value="agy">Antigravity</option></select>
      <button class="primary" id="addAgent">+ 추가</button>
      <input id="newName" placeholder="이름 (선택)">
    </div>
  </aside>
  <section>
    <div class="tabs">
      <button class="tab on" data-tab="log">로그 · 채팅</button>
      <button class="tab" data-tab="timeline">타임라인</button>
      <button class="tab" data-tab="term">터미널</button>
    </div>
    <div class="view on" id="v-log">
      <div class="bar" id="nodeBar"><span class="stat">왼쪽에서 에이전트를 선택하세요.</span></div>
      <div class="scroll" id="log"></div>
      <div class="composer">
        <textarea id="msg" placeholder="메시지 입력 — Enter 전송, Shift+Enter 줄바꿈"></textarea>
        <button class="primary" id="send">전송</button>
      </div>
    </div>
    <div class="view" id="v-timeline">
      <div class="scroll" id="timeline"></div>
    </div>
    <div class="view" id="v-term">
      <div class="bar"><span class="stat" id="termCwd"></span><span class="spacer"></span><span class="badge" id="termState">idle</span></div>
      <div class="scroll" id="term"></div>
      <div class="composer">
        <input id="cmd" placeholder="명령 입력 후 Enter">
        <button class="primary" id="run">실행</button>
        <button class="danger" id="termStop">중지</button>
      </div>
    </div>
  </section>
</main>
<div class="modal" id="tokModal"><div class="box">
  <b>접속 토큰</b>
  <p id="tokMsg">서버를 띄운 콘솔에 표시된 토큰을 입력하세요.</p>
  <input id="tokIn" type="password" placeholder="64자리 토큰" autocomplete="off">
  <button class="primary" id="tokOk">연결</button>
</div></div>
<div id="toast"></div>
<script>
"use strict";
const $=s=>document.getElementById(s);
let token=null,sel=null,tab="log",st=null,busy=false;
let logNode=null,logNext=0,termNext=0;
const KIND={UserIn:"사용자",RequestIn:"요청 수신",ReplyIn:"답장 수신",Assistant:"응답",Thinking:"생각",Tool:"도구",ToolResult:"도구 결과",SendOut:"요청 전송",ReplyOut:"답장",System:"시스템",Error:"오류"};
const STATUS={idle:"대기",running:"실행 중",waiting:"답장 대기",error:"오류",archived:"보관됨"};
(function(){const u=new URL(location.href);const t=u.searchParams.get("token");if(t){token=t;u.searchParams.delete("token");history.replaceState(null,"",u.pathname+u.search+u.hash);}})();
function el(tag,cls,text){const e=document.createElement(tag);if(cls)e.className=cls;if(text!=null)e.textContent=text;return e;}
let toastT=null;
function toast(m){const t=$("toast");t.textContent=m;t.classList.add("on");clearTimeout(toastT);toastT=setTimeout(()=>t.classList.remove("on"),3500);}
function askToken(m){$("tokMsg").textContent=m||"서버를 띄운 콘솔에 표시된 토큰을 입력하세요.";$("tokModal").classList.add("on");$("tokIn").focus();}
$("tokOk").onclick=()=>{const v=$("tokIn").value.trim();if(!v)return;token=v;$("tokIn").value="";$("tokModal").classList.remove("on");poll();};
$("tokIn").onkeydown=e=>{if(e.key==="Enter")$("tokOk").click();};
async function api(method,path,body){
  const h={"Authorization":"Bearer "+token};
  if(body!==undefined)h["Content-Type"]="application/json";
  const r=await fetch(path,{method,headers:h,body:body!==undefined?JSON.stringify(body):undefined,cache:"no-store"});
  if(r.status===401){token=null;askToken("토큰이 올바르지 않아요. 다시 입력하세요.");throw new Error("401");}
  const j=await r.json().catch(()=>({}));
  if(!r.ok)throw new Error(j.error||("HTTP "+r.status));
  return j;
}
async function act(method,path,body,ok){try{await api(method,path,body);if(ok)toast(ok);poll();}catch(e){if(e.message!=="401")toast("실패: "+e.message);}}
function setConn(on){$("conn").className="dot "+(on?"on":"off");}
function node(id){return st&&st.nodes.find(n=>n.id===id);}
function renderHeader(){
  const run=st.nodes.filter(n=>n.status==="running").length;
  $("stats").textContent=`에이전트 ${st.nodes.length} · 실행 중 ${run} · 턴 ${st.total_turns}/${st.max_total_turns} · v${st.version}`;
}
function renderAgents(){
  const box=$("agents");box.replaceChildren();
  if(!st.nodes.length){box.append(el("div","empty","에이전트가 없어요"));return;}
  for(const n of st.nodes){
    const a=el("div","agent"+(n.id===sel?" sel":"")+(n.archived?" archived":""));
    const t=el("div","nm");t.append(el("div",null,n.name));t.append(el("div","rt",n.runtime_label+(n.queued?` · 대기열 ${n.queued}`:"")+(n.turns?` · ${n.turns}턴`:"")));
    a.append(t,el("span","badge "+n.status,STATUS[n.status]||n.status));
    a.onclick=()=>{sel=n.id;setTab("log");renderAgents();poll();};
    box.append(a);
  }
}
function renderNodeBar(n){
  const bar=$("nodeBar");bar.replaceChildren();
  if(!n){bar.append(el("span","stat","왼쪽에서 에이전트를 선택하세요."));return;}
  bar.append(el("span","title",n.name),el("span","badge "+n.status,STATUS[n.status]||n.status));
  if(n.usage&&n.usage.has_usage)bar.append(el("span","stat",`토큰 ${n.usage.input_tokens}/${n.usage.output_tokens}`+(n.usage.has_cost?` · $${n.usage.cost_usd.toFixed(3)}`:"")));
  bar.append(el("span","spacer"));
  const b1=el("button","danger","■ 중지");b1.onclick=()=>act("POST",`/api/node/${n.id}/stop`,{},"중지했어요");
  const b2=el("button",null,"세션 초기화");b2.onclick=()=>{if(confirm(n.name+" 의 세션을 초기화할까요?"))act("POST",`/api/node/${n.id}/reset`,{},"세션을 초기화했어요");};
  const b3=el("button",null,n.archived?"복원":"보관");b3.onclick=()=>act("POST",`/api/node/${n.id}/archive`,{archived:!n.archived});
  bar.append(b1,b2,b3);
}
async function pollLog(){
  const n=sel!=null?node(sel):null;renderNodeBar(n);
  const box=$("log");
  if(!n){if(logNode!==null){box.replaceChildren();logNode=null;}if(!box.childNodes.length)box.append(el("div","empty","선택된 에이전트가 없어요"));return;}
  if(logNode!==sel){box.replaceChildren();logNode=sel;logNext=0;}
  if(n.log_next_seq===logNext&&box.childNodes.length)return;
  const j=await api("GET",`/api/node/${sel}/log?since=${logNext}`);
  if(logNode!==sel)return;
  if(j.reset||j.next_seq<logNext){box.replaceChildren();}
  const atBottom=box.scrollHeight-box.scrollTop-box.clientHeight<60;
  const empty=box.querySelector(".empty");if(empty&&j.entries.length)empty.remove();
  for(const e of j.entries){const d=el("div","e "+e.kind);d.append(el("span","k",`${e.time} ${KIND[e.kind]||e.kind}`),document.createTextNode(e.text));box.append(d);}
  while(box.childNodes.length>2000)box.firstChild.remove();
  if(!box.childNodes.length)box.append(el("div","empty","로그가 없어요"));
  logNext=j.next_seq;
  if(atBottom||j.entries.length===box.childNodes.length)box.scrollTop=box.scrollHeight;
}
function short(s,n){s=s||"";return s.length>n?s.slice(0,n)+"…":s;}
function renderTimeline(){
  const box=$("timeline");box.replaceChildren();
  const reqs=st.requests.slice().reverse();
  if(!reqs.length){box.append(el("div","empty","요청이 아직 없어요"));return;}
  const LBL={Open:"진행 중",Answered:"응답함",Error:"오류",Interrupted:"중단"};
  for(const r of reqs){
    const c=el("div","req");const hd=el("div","hd");
    hd.append(el("b",null,`#${r.id}`),el("span",null,`${r.from_name} → ${r.to_name}`),el("span","badge "+String(r.status).toLowerCase(),LBL[r.status]||r.status),el("span","spacer"),el("span",null,r.created_at+(r.finished_ms&&r.created_ms?` · ${((r.finished_ms-r.created_ms)/1000).toFixed(1)}s`:"")));
    c.append(hd,el("div","c",short(r.content,600)));
    if(r.reply)c.append(el("div","r",short(r.reply,800)));
    box.append(c);
  }
}
async function pollTerm(){
  const j=await api("GET",`/api/terminal?since=${termNext}`);
  $("termCwd").textContent=j.cwd;const s=$("termState");s.textContent=j.running?"실행 중":"대기";s.className="badge "+(j.running?"running":"idle");
  const box=$("term");
  if(j.next_seq<termNext){box.replaceChildren();termNext=0;return;}
  const atBottom=box.scrollHeight-box.scrollTop-box.clientHeight<60;
  for(const l of j.lines){box.append(el("div",l.kind,(l.kind==="command"?"> ":"")+l.text));}
  while(box.childNodes.length>3000)box.firstChild.remove();
  termNext=j.next_seq;
  if(atBottom)box.scrollTop=box.scrollHeight;
}
async function poll(){
  if(!token){askToken();return;}
  if(busy)return;busy=true;
  try{
    st=await api("GET","/api/state");setConn(true);renderHeader();renderAgents();
    if(tab==="log")await pollLog();else if(tab==="timeline")renderTimeline();else await pollTerm();
  }catch(e){if(e.message!=="401")setConn(false);}
  finally{busy=false;}
}
function setTab(t){tab=t;for(const b of document.querySelectorAll(".tab"))b.classList.toggle("on",b.dataset.tab===t);for(const v of ["log","timeline","term"])$("v-"+v).classList.toggle("on",v===t);}
for(const b of document.querySelectorAll(".tab"))b.onclick=()=>{setTab(b.dataset.tab);poll();};
async function send(){
  const t=$("msg").value;if(!t.trim())return;
  if(sel==null){toast("먼저 에이전트를 선택하세요");return;}
  try{await api("POST",`/api/node/${sel}/message`,{content:t});$("msg").value="";poll();}catch(e){if(e.message!=="401")toast("전송 실패: "+e.message);}
}
$("send").onclick=send;
$("msg").onkeydown=e=>{if(e.key==="Enter"&&!e.shiftKey&&!e.isComposing){e.preventDefault();send();}};
$("stopAll").onclick=()=>{if(confirm("모든 에이전트와 터미널을 정지할까요?"))act("POST","/api/stop_all",{},"모두 정지했어요");};
$("addAgent").onclick=async()=>{
  const name=$("newName").value.trim();
  try{const j=await api("POST","/api/agent",{runtime:$("newRt").value,name:name||undefined});$("newName").value="";sel=j.id;toast(`${j.name} 을(를) 추가했어요`);poll();}catch(e){if(e.message!=="401")toast("추가 실패: "+e.message);}
};
async function runCmd(){const c=$("cmd").value;if(!c.trim())return;try{await api("POST","/api/terminal/run",{command:c});$("cmd").value="";poll();}catch(e){if(e.message!=="401")toast("실행 실패: "+e.message);}}
$("run").onclick=runCmd;
$("cmd").onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing){e.preventDefault();runCmd();}};
$("termStop").onclick=()=>act("POST","/api/terminal/stop",{},"터미널을 중지했어요");
setInterval(poll,1000);
poll();
</script>
</body>
</html>
"###;

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Graph;
    use crate::runtime::LogKind;

    struct Fixture {
        rt: AgentRuntime,
        server: RemoteServer,
        node: u64,
        hub: Arc<Hub>,
        dir: std::path::PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.stop();
            self.hub.shutdown();
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    /// One agent with `max_turns = 0`, so messages are recorded but no CLI is ever launched.
    fn fixture() -> Fixture {
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        let n = g.node_mut(node).unwrap();
        n.name = "boss".into();
        n.max_turns = 0;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("aig-remote-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let store = crate::store::Store::in_dir(dir.clone());
        let mut index = crate::store::StoreIndex::default();
        let project = crate::model::Project { graph: g, ..Default::default() };
        let meta = store.create_graph(&mut index, "", "test", &project).unwrap();
        store.set_active(&mut index, Some(meta.id)).unwrap();
        let hub = Hub::open(store).expect("hub");
        let rt = hub.active().unwrap().rt.clone();
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).expect("server");
        Fixture { rt, server, node, hub, dir }
    }

    fn client(f: &Fixture) -> RemoteClient {
        RemoteClient::new(f.server.port(), f.server.token().to_string())
    }

    fn fs_endpoint(path: &Path) -> String {
        // Encode every byte here so the HTTP tests are independent of the client's encoder.
        let encoded: String = path.to_string_lossy().bytes().map(|byte| format!("%{byte:02X}")).collect();
        format!("/api/fs/list?path={encoded}")
    }

    #[test]
    fn fs_list_filters_sorts_and_marks_directories_without_an_active_graph() {
        let f = fixture();
        let browse = f.dir.join("browse");
        std::fs::create_dir(&browse).unwrap();
        for name in ["z-last", "alpha", "Bravo", "project", "marker-file", ".secret"] {
            std::fs::create_dir(browse.join(name)).unwrap();
        }
        std::fs::create_dir(browse.join("project").join(".ai-graph")).unwrap();
        std::fs::write(browse.join("marker-file").join(".ai-graph"), b"not a directory").unwrap();
        std::fs::write(browse.join("ordinary-file"), b"not a directory").unwrap();

        let graph = f.hub.active().unwrap().id.clone();
        f.hub.store_op("delete_graph", &json!({ "id": graph })).unwrap();
        assert!(f.hub.active().is_err(), "filesystem routes must not require a graph");

        let listing: DirListing = serde_json::from_value(client(&f).call("GET", &fs_endpoint(&browse.join(".")), None).unwrap()).unwrap();
        let resolved = browse.canonicalize().unwrap();
        assert_eq!(listing.path, strip_windows_verbatim(&resolved));
        assert_eq!(listing.parent, resolved.parent().map(strip_windows_verbatim));
        assert_eq!(listing.dirs.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), ["Bravo", "alpha", "marker-file", "project", "z-last"]);
        for entry in &listing.dirs {
            assert_eq!(entry.path, strip_windows_verbatim(&resolved.join(&entry.name)));
            assert!(Path::new(&entry.path).is_absolute());
            assert_eq!(entry.has_ai_graph, entry.name == "project");
        }

        let hidden: DirListing = serde_json::from_value(client(&f).call("GET", &format!("{}&hidden=1", fs_endpoint(&browse)), None).unwrap()).unwrap();
        assert_eq!(hidden.dirs.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), [".secret", "Bravo", "alpha", "marker-file", "project", "z-last"]);
        for flag in ["0", "true"] {
            let visible: DirListing = serde_json::from_value(client(&f).call("GET", &format!("{}&hidden={flag}", fs_endpoint(&browse)), None).unwrap()).unwrap();
            assert_eq!(visible, listing, "only hidden=1 reveals dot directories");
        }
    }

    #[test]
    fn fs_list_caps_after_sorting_and_applying_the_hidden_filter() {
        let f = fixture();
        let browse = f.dir.join("many");
        std::fs::create_dir(&browse).unwrap();
        for i in (0..205).rev() {
            std::fs::create_dir(browse.join(format!("dir-{i:03}"))).unwrap();
        }
        std::fs::create_dir(browse.join(".hidden-dir")).unwrap();
        std::fs::write(browse.join("000-file"), b"ignored").unwrap();
        let endpoint = fs_endpoint(&browse);
        let visible: DirListing = serde_json::from_value(client(&f).call("GET", &endpoint, None).unwrap()).unwrap();
        assert_eq!(visible.dirs.len(), 200);
        assert_eq!(visible.dirs.iter().map(|entry| entry.name.clone()).collect::<Vec<_>>(), (0..200).map(|i| format!("dir-{i:03}")).collect::<Vec<_>>());
        let hidden: DirListing = serde_json::from_value(client(&f).call("GET", &format!("{endpoint}&hidden=1"), None).unwrap()).unwrap();
        assert_eq!(hidden.dirs.len(), 200);
        assert_eq!(hidden.dirs.first().unwrap().name, ".hidden-dir");
        assert_eq!(hidden.dirs.last().unwrap().name, "dir-198");
    }

    #[test]
    fn fs_list_authenticates_before_access_and_reports_missing_or_file_paths() {
        let f = fixture();
        let missing = fs_endpoint(&f.dir.join("missing"));
        for token in [String::new(), "wrong-token".into()] {
            let anonymous = RemoteClient::new(f.server.port(), token);
            let (code, body) = anonymous.request_raw("GET", &missing, None).unwrap();
            assert_eq!(code, 401);
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "error": "unauthorized" }));
        }
        let (code, body) = client(&f).request_raw("GET", &missing, None).unwrap();
        assert_eq!(code, 404);
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].as_str().unwrap().contains("missing"));
        let file = f.dir.join("file");
        std::fs::write(&file, b"file").unwrap();
        let (code, body) = client(&f).request_raw("GET", &fs_endpoint(&file), None).unwrap();
        assert_eq!(code, 400);
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_string());

        let query_auth = format!("{}&token={}", fs_endpoint(&f.dir), f.server.token());
        let anonymous = RemoteClient::new(f.server.port(), String::new());
        assert_eq!(anonymous.request_raw("GET", &query_auth, None).unwrap().0, 200);
    }

    #[test]
    fn fs_list_client_roundtrips_unicode_reserved_characters_and_resolved_paths() {
        let f = fixture();
        let browse = f.dir.join("한글 space & # + %");
        let child = browse.join("sub & = # + % 한글");
        std::fs::create_dir_all(child.join(".ai-graph")).unwrap();
        let backend = crate::client::connect_remote(f.server.port(), f.server.token().to_string(), "filesystem".into()).unwrap();
        let input = browse.join(".").to_string_lossy().into_owned();
        let listing = backend.list_dir(Some(&input), false).unwrap();
        assert_eq!(listing, DirListing {
            path: strip_windows_verbatim(&browse.canonicalize().unwrap()),
            parent: browse.canonicalize().unwrap().parent().map(strip_windows_verbatim),
            dirs: vec![DirEntry {
                name: "sub & = # + % 한글".into(),
                path: strip_windows_verbatim(&child.canonicalize().unwrap()),
                has_ai_graph: true,
            }],
        });
        assert_eq!(backend.list_dir(Some(&listing.path), false).unwrap(), listing);
        let entered = backend.list_dir(Some(&listing.dirs[0].path), false).unwrap();
        assert_eq!(entered.parent.as_deref(), Some(listing.path.as_str()));
        assert!(entered.dirs.is_empty(), "the .ai-graph marker remains hidden by default");
        let entered_hidden = backend.list_dir(Some(&listing.dirs[0].path), true).unwrap();
        assert!(entered_hidden.dirs.iter().any(|d| d.name == ".ai-graph"));
    }

    #[test]
    fn fs_list_uses_the_backend_home_and_returns_no_parent_for_roots() {
        let f = fixture();
        let backend = crate::client::connect_remote(f.server.port(), f.server.token().to_string(), "filesystem".into()).unwrap();
        #[cfg(windows)]
        let home = std::env::var_os("USERPROFILE");
        #[cfg(not(windows))]
        let home = std::env::var_os("HOME");
        // Read the real process environment without changing it, so parallel tests stay safe.
        if let Some(home) = home.filter(|home| !home.is_empty()) {
            let requested = PathBuf::from(home);
            match requested.canonicalize().and_then(|path| std::fs::read_dir(&path).map(|_| path)) {
                Ok(home) => {
                    let expected = strip_windows_verbatim(&home);
                    assert_eq!(backend.list_dir(None, false).unwrap().path, expected);
                    assert_eq!(backend.list_dir(Some(""), false).unwrap().path, expected);
                }
                Err(_) => {
                    assert!(backend.list_dir(None, false).is_err());
                    assert!(backend.list_dir(Some(""), false).is_err());
                }
            }
        } else {
            assert_eq!(client(&f).request_raw("GET", "/api/fs/list", None).unwrap().0, 500);
            assert_eq!(client(&f).request_raw("GET", "/api/fs/list?path=", None).unwrap().0, 500);
        }
        let resolved = f.dir.canonicalize().unwrap();
        let root = resolved.ancestors().last().unwrap().to_string_lossy().into_owned();
        let listing = backend.list_dir(Some(&root), false).unwrap();
        assert!(listing.parent.is_none());
        assert!(Path::new(&listing.path).is_absolute());
    }

    #[test]
    fn receipts_retry_cancel_and_live_fields_roundtrip_through_mirror() {
        use crate::runtime::{InboxItem, LogEntry, RequestStatus};
        let f = fixture();
        f.rt.lock().paused = true;
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let first = mirror.user_message(f.node, "first".into()).unwrap();
        assert!(first.queued);
        let second = mirror.user_message(f.node, "second".into()).unwrap();
        mirror.cancel_queued(second.request_id).unwrap();
        assert!(wait_for(|| {
            let s = mirror.lock();
            s.requests.get(&second.request_id).is_some_and(|r| r.status == RequestStatus::Cancelled)
                && s.nodes[&f.node].inbox.len() == 1 && s.nodes[&f.node].queued() == 1
        }));
        f.rt.stop_node(f.node);
        let retried = mirror.retry_request(first.request_id).unwrap();
        assert_ne!(retried.request_id, first.request_id);
        let entry = LogEntry { seq: 500, time: "12:00:00".into(), ms: 1_712_345_678_901, kind: LogKind::Assistant, text: "kept".into() };
        {
            let mut s = f.rt.lock();
            let n = s.nodes.get_mut(&f.node).unwrap();
            n.dropped_entries = 500;
            n.log = vec![entry.clone()];
            n.draft = Some(LogEntry { seq: 501, text: "streamed draft".into(), ..entry });
            n.current = Some(InboxItem::Request(first.request_id));
        }
        nudge(&f.rt);
        assert!(wait_for(|| {
            let s = mirror.lock();
            let n = &s.nodes[&f.node];
            n.dropped_entries == 500 && n.current == Some(InboxItem::Request(first.request_id))
                && n.draft.as_ref().is_some_and(|d| d.text == "streamed draft")
                && n.log.len() == 1 && n.log[0].seq == 500 && n.log[0].ms == 1_712_345_678_901
                && n.draft.as_ref().is_some_and(|d| d.ms == 1_712_345_678_901)
        }));
        f.rt.set_archived(f.node, true);
        let error = client(&f).send_message(f.node, "rejected" ).unwrap_err();
        let api = error.downcast_ref::<RemoteApiError>().unwrap();
        assert_eq!(api.status, 409);
        assert_eq!(api.message, "보관한 에이전트예요. 먼저 복원해 주세요");
        assert_eq!(mirror.user_message(f.node, "rejected".into()).unwrap_err().to_string(), "보관한 에이전트예요. 먼저 복원해 주세요");
        assert_eq!(mirror.user_message(999, "missing".into()).unwrap_err().to_string(), "대상 에이전트가 없어요 (#999)");
        assert_eq!(mirror.binding().unwrap().last_error().unwrap(), "대상 에이전트가 없어요 (#999)");
        mirror.shutdown();
        let health: crate::runtime::health::HealthReport = serde_json::from_value(client(&f).call("GET", "/api/health", None).unwrap()).unwrap();
        assert_eq!(health.runtimes.len(), 3);
        assert!(health.workdirs.iter().any(|w| w.node_id == f.node));
    }

    #[test]
    fn mirror_resets_after_clear_even_with_an_empty_or_repopulated_log() {
        let f = fixture();
        f.rt.lock().paused = true;
        f.rt.user_message(f.node, "old".into()).unwrap();
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let old_cursor = mirror.lock().nodes[&f.node].log_next_seq();
        let mut cursors = serde_json::Map::new();
        cursors.insert(f.node.to_string(), json!(old_cursor));
        let body = json!({"logs": cursors});
        mirror.clear_log(f.node);
        mirror.wait_sent();
        let cleared_cursor = f.rt.lock().nodes[&f.node].log_next_seq();
        assert!(cleared_cursor > old_cursor);
        let response = mirror_json(&f.rt, &body);
        let node = response["nodes"].as_array().unwrap().iter().find(|n| n["id"] == f.node).unwrap();
        assert_eq!(node["reset"], true);
        assert_eq!(node["next_seq"], cleared_cursor);
        assert!(wait_for(|| {
            let s = mirror.lock();
            s.nodes[&f.node].log.is_empty() && s.nodes[&f.node].log_next_seq() == cleared_cursor
        }));
        f.rt.user_message(f.node, "replacement".into()).unwrap();
        let response = mirror_json(&f.rt, &body);
        let node = response["nodes"].as_array().unwrap().iter().find(|n| n["id"] == f.node).unwrap();
        assert_eq!(node["reset"], true);
        assert_eq!(node["log"][0]["seq"], cleared_cursor);
        assert!(wait_for(|| {
            let s = mirror.lock();
            let n = &s.nodes[&f.node];
            n.log.len() == 1 && n.log[0].text == "replacement" && n.log[0].seq == cleared_cursor
        }));
        mirror.shutdown();
    }

    #[test]
    fn mirror_can_move_nodes_in_a_legacy_graph_with_duplicate_names() {
        let f = fixture();
        f.rt.lock().paused = true;
        let mut graph = f.rt.lock().graph.clone();
        let duplicate = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        graph.node_mut(duplicate).unwrap().name = "boss".into();
        f.rt.sync_graph(&graph);
        let gid = f.hub.active().unwrap().id.clone();
        let mirror = AgentRuntime::attach(client(&f), &gid).unwrap();
        let mut edited = mirror.lock().graph.clone();
        let mut rev = mirror.lock().graph_rev;
        edited.node_mut(f.node).unwrap().x = 234.;
        mirror.sync_editor(&mut edited, &mut rev);
        mirror.wait_sent();
        assert!(mirror.binding().unwrap().last_error().is_none());
        assert_eq!(f.rt.lock().graph.node(f.node).unwrap().x, 234.);
        mirror.shutdown();
    }

    fn wait_for(cond: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn generates_hex_token_and_helpers() {
        let f = fixture();
        let tok = f.server.token();
        assert_eq!(tok.len(), 64);
        assert!(tok.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(tok, random_token());
        let p = f.server.port();
        assert!(p > 0);
        assert_eq!(f.server.addr(), format!("127.0.0.1:{p}"));
        assert_eq!(f.server.ssh_command("me@box"), format!("ssh -N -L {p}:127.0.0.1:{p} me@box"));
        assert_eq!(f.server.web_url(), format!("http://127.0.0.1:{p}/?token={tok}"));
        assert_eq!(client(&f).web_url(), f.server.web_url());
    }

    #[test]
    fn ping_exposes_protocol_build_and_os_without_changing_legacy_fields() {
        let f = fixture();
        let ping = client(&f).call("GET", "/api/ping", None).unwrap();
        assert_eq!(ping["ok"], true);
        assert_eq!(ping["pid"], std::process::id());
        assert_eq!(ping["started_ms"], f.hub.started_ms);
        assert_eq!(ping["proto"], crate::daemon::PROTOCOL_VERSION);
        assert_eq!(ping["build_id"], crate::client::build_id());
        assert_eq!(ping["os"], std::env::consts::OS);

        let backend = crate::client::connect_remote(f.server.port(), f.server.token().to_string(), "test remote".into()).unwrap();
        assert_eq!(backend.info.proto, ping["proto"].as_u64().unwrap() as u32);
        assert_eq!(backend.info.version, ping["build_id"].as_str().unwrap());
        assert_eq!(backend.remote_label.as_deref(), Some("test remote"));
    }

    #[test]
    fn rejects_missing_or_wrong_token() {
        let f = fixture();
        let none = RemoteClient::new(f.server.port(), String::new());
        assert_eq!(none.request_raw("GET", "/api/state", None).unwrap().0, 401);
        let wrong = RemoteClient::new(f.server.port(), "0".repeat(64));
        assert_eq!(wrong.request_raw("GET", "/api/state", None).unwrap().0, 401);
        assert!(wrong.fetch_state().is_err());
        assert_eq!(wrong.request_raw("POST", "/api/stop_all", Some(&json!({}))).unwrap().0, 401);
        // The query-string form works too.
        let path = format!("/api/state?token={}", f.server.token());
        assert_eq!(none.request_raw("GET", &path, None).unwrap().0, 200);
    }

    #[test]
    fn state_message_log_and_stop_all() {
        let f = fixture();
        let c = client(&f);
        let state = c.fetch_state().unwrap();
        let nodes = state["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["name"], "boss");
        assert!(nodes[0]["status"].is_string());
        assert!(state["terminal"]["cwd"].is_string());
        assert!(state["version"].is_u64());

        c.send_message(f.node, "hello remote").unwrap();
        {
            let s = f.rt.lock();
            assert!(s.requests.values().any(|r| r.from == Party::User && r.to == f.node && r.content == "hello remote"));
            assert!(s.nodes[&f.node].log.iter().any(|e| e.kind == LogKind::UserIn && e.text == "hello remote"));
        }
        let log = c.fetch_node_log(f.node, 0).unwrap();
        let entries = log["entries"].as_array().unwrap();
        assert!(entries.iter().any(|e| e["kind"] == "UserIn" && e["text"] == "hello remote"));
        let next = log["next_seq"].as_u64().unwrap();
        assert!(c.fetch_node_log(f.node, next).unwrap()["entries"].as_array().unwrap().iter().all(|e| e["seq"].as_u64().unwrap() >= next));
        let state = c.fetch_state().unwrap();
        assert!(state["requests"].as_array().unwrap().iter().any(|r| r["content"] == "hello remote" && r["from_name"] == "user"));

        assert!(c.send_message(f.node, "   ").is_err());
        assert!(c.send_message(9999, "x").is_err());

        c.stop_all().unwrap();
        assert!(f.rt.lock().nodes[&f.node].log.iter().any(|e| e.kind == LogKind::System && e.text.contains("전체 정지")));
        assert!(wait_for(|| f.rt.lock().requests.values().all(|r| !r.open)));
    }

    #[test]
    fn graph_edits_and_node_actions() {
        let f = fixture();
        let c = client(&f);
        let rev = f.rt.lock().graph_rev;
        let added = c.add_agent("codex", Some("helper"), Some("does math")).unwrap();
        let helper = added["id"].as_u64().unwrap();
        {
            let s = f.rt.lock();
            assert!(s.graph_rev > rev);
            assert!(s.nodes.contains_key(&helper), "runtime state created for the new agent");
            assert_eq!(s.graph.node(helper).unwrap().description, "does math");
        }
        assert!(c.add_agent("codex", Some("helper"), None).is_err(), "duplicate name");
        assert!(c.add_agent("nope", None, None).is_err());

        c.add_edge(f.node, helper).unwrap();
        assert!(f.rt.lock().graph.can_send(f.node, helper));
        assert!(c.add_edge(helper, f.node).is_err(), "cycle");
        c.remove_edge(f.node, helper).unwrap();
        assert!(c.remove_edge(f.node, helper).is_err());

        c.set_archived(helper, true).unwrap();
        assert!(f.rt.lock().graph.node(helper).unwrap().archived);
        c.set_archived(helper, false).unwrap();
        c.reset_node(f.node).unwrap();
        c.stop_node(f.node).unwrap();
        assert_eq!(c.fetch_state().unwrap()["nodes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn terminal_endpoints() {
        let f = fixture();
        let c = client(&f);
        let t = c.fetch_terminal().unwrap();
        assert!(t["cwd"].is_string());
        assert_eq!(t["running"], false);
        assert!(c.run_terminal("").is_err());
        c.stop_terminal().unwrap();
    }

    #[test]
    fn serves_web_console_and_404s() {
        let f = fixture();
        let anon = RemoteClient::new(f.server.port(), String::new());
        let (code, html) = anon.request_raw("GET", "/", None).unwrap();
        assert_eq!(code, 200);
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("AI Graph") && html.contains("#d97757"));
        assert!(!html.contains(f.server.token()));
        assert_eq!(anon.request_raw("GET", "/nope", None).unwrap().0, 404);
        assert_eq!(client(&f).request_raw("GET", "/api/nope", None).unwrap().0, 404);
    }

    #[test]
    fn stop_releases_port_and_thread() {
        let f = fixture();
        let c = client(&f);
        c.fetch_state().unwrap();
        let start = Instant::now();
        f.server.stop();
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(!f.server.is_running());
        f.server.stop(); // idempotent
        let addr = SocketAddr::from(([127, 0, 0, 1], f.server.port()));
        assert!(
            wait_for(|| TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err()),
            "port should stop accepting connections"
        );
        assert!(c.fetch_state().is_err());
    }

    #[test]
    fn rejects_bad_body_and_large_body() {
        let f = fixture();
        let c = client(&f);
        let big = "x".repeat(MAX_BODY_BYTES as usize + 10);
        let r = c.request_raw("POST", &format!("/api/node/{}/message", f.node), Some(&json!({ "content": big })));
        // The server may close before reading everything; either a 413 or a broken connection is fine.
        if let Ok((code, _)) = r {
            assert_eq!(code, 413);
        }
        assert!(!f.rt.lock().requests.values().any(|r| r.content.len() > 1000));
    }

    #[test]
    fn helpers() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
        assert!(!ct_eq(b"", b"a"));
        assert_eq!(percent_decode("a%20b+c%2"), "a b c%2");
        assert_eq!(parse_query("since=5&token=ab%3D"), vec![("since".into(), "5".into()), ("token".into(), "ab=".into())]);
        assert_eq!(decode_chunked(b"3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
        let (code, body) = parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!((code, body.as_str()), (200, "{}"));
    }

    #[test]
    fn ssh_tunnel_args_and_validation() {
        let args = ssh_args("me@box", 7878, 5000, Some(2222), Some("C:\\keys\\id"), Some("bastion"), true);
        let joined = args.join(" ");
        assert!(joined.starts_with("-N -T -C -o ExitOnForwardFailure=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=3 -o TCPKeepAlive=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o BatchMode=yes"));
        assert!(joined.contains("-J bastion") && joined.contains("-p 2222") && joined.contains("-o IdentitiesOnly=yes -i C:\\keys\\id"));
        assert!(joined.ends_with("-L 127.0.0.1:5000:127.0.0.1:7878 -- me@box"));
        let askpass_args = ssh_args("me@box", 7878, 5000, None, None, None, false);
        assert!(!askpass_args.iter().any(|a| a.contains("BatchMode")));
        assert!(validate_ssh_target("me@box").is_ok());
        assert!(SshTunnel::start("-oProxyCommand=calc", 7878, None, None, None).is_err());
        assert!(SshTunnel::start("me@box evil", 7878, None, None, None).is_err());
        assert!(SshTunnel::start("", 7878, None, None, None).is_err());
        assert!(free_local_port().unwrap() > 0);
        assert_eq!(decode_base64(&encode_base64(b"hello world")).unwrap(), b"hello world");
    }

    #[test]
    fn daemon_log_redacts_tokens_and_reads_tail() {
        let redacted = redact_log_secrets("url: http://127.0.0.1:7878/?token=abcdef0123456789&x=1\nAuth: Bearer secret123");
        assert!(!redacted.contains("abcdef0123456789"));
        assert!(!redacted.contains("secret123"));
        assert!(redacted.contains("token=***&x=1"));
        assert!(redacted.contains("Bearer ***"));

        let f = fixture();
        let log_path = f.dir.join("big.log");
        let content = format!("{}final-line\n", "log-entry-line\n".repeat(15_000));
        std::fs::write(&log_path, content).unwrap();
        let tail = read_tail_string(&log_path, 4096);
        assert!(tail.ends_with("final-line\n"));
        assert!(tail.len() <= 4096);
    }

    #[test]
    fn raw_attachment_endpoint_allows_uploaded_and_blocks_outside_paths() {
        let f = fixture();
        let backend = crate::client::connect_remote(f.server.port(), f.server.token().to_string(), "att".into()).unwrap();
        let saved = backend.upload_attachment("png", b"\x89PNG\r\n\x1a\ntest").unwrap();
        let fetched = backend.fetch_file(&saved.to_string_lossy()).unwrap();
        assert_eq!(fetched, b"\x89PNG\r\n\x1a\ntest");
        let _ = std::fs::remove_file(&saved);

        // Outside file (in fixture dir, not a registered workspace or attachments_dir) is rejected with 403.
        let secret = f.dir.join("outside.txt");
        std::fs::write(&secret, b"nope").unwrap();
        assert!(backend.fetch_file(&secret.to_string_lossy()).is_err());
        let (code, _) = RemoteClient::new(f.server.port(), "wrong-token".into())
            .request_raw("GET", "/api/attachments/raw?path=/etc/passwd", None)
            .unwrap();
        assert_eq!(code, 401);
    }
}

#[cfg(test)]
mod backend_tests {
    use super::*;
    use crate::model::Graph;
    use crate::runtime::LogKind;

    /// The desktop app's view of a backend: a mirror runtime plus store operations over HTTP.
    #[test]
    fn mirror_follows_backend_and_forwards_edits() {
        let dir = std::env::temp_dir().join(format!("aig-mirror-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let store = crate::store::Store::in_dir(dir.clone());
        let mut index = crate::store::StoreIndex::default();
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        g.node_mut(node).unwrap().max_turns = 0; // never launches a CLI
        let meta = store.create_graph(&mut index, "", "t", &crate::model::Project { graph: g, ..Default::default() }).unwrap();
        store.set_active(&mut index, Some(meta.id.clone())).unwrap();
        let hub = Hub::open(store).unwrap();
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        let backend = crate::client::Backend {
            client: RemoteClient::new(server.port(), server.token().to_string()),
            remote_label: None,
            info: Default::default(),
        };
        let backend_rt = hub.graph(&meta.id).unwrap().rt.clone();

        let mirror = AgentRuntime::attach(backend.client.clone(), &meta.id).unwrap();
        assert_eq!(mirror.lock().graph.nodes.len(), 1);

        // A chat message goes to the backend and its log comes back through the long poll.
        mirror.user_message(node, "hi from the app".into()).unwrap();
        assert!(backend_rt.lock().nodes[&node].log.iter().any(|e| e.kind == LogKind::UserIn && e.text == "hi from the app"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mirror.lock().nodes.get(&node).is_some_and(|n| n.log.iter().any(|e| e.text == "hi from the app")) {
            assert!(Instant::now() < deadline, "mirror never saw the log entry");
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(mirror.lock().requests.values().any(|r| r.content == "hi from the app"));

        // Graph edits are applied by the backend and adopted by the mirror.
        let mut edited = mirror.lock().graph.clone();
        let mut rev = mirror.lock().graph_rev;
        let second = edited.add_agent(Runtime::CodexCli, 100.0, 0.0);
        edited.node_mut(second).unwrap().name = "helper".into();
        mirror.sync_editor(&mut edited, &mut rev);
        mirror.wait_sent();
        mirror.take_graph_update(&mut rev);
        assert!(backend_rt.lock().graph.node(second).is_some_and(|n| n.name == "helper"));
        assert_eq!(rev, backend_rt.lock().graph_rev);
        assert!(edited.node(second).is_some());

        // Store operations go through the backend too.
        let sc = backend.store();
        let mut idx = sc.load_index().unwrap();
        let created = sc.create_graph(&mut idx, "", "second", &crate::model::Project::default()).unwrap();
        assert!(idx.graph(&created.id).is_some());
        sc.rename_graph(&mut idx, &created.id, "renamed").unwrap();
        assert_eq!(hub.index().graph(&created.id).unwrap().name, "renamed");
        sc.delete_graph(&mut idx, &created.id).unwrap();
        assert!(hub.index().graph(&created.id).is_none());

        // Closing the app's mirror leaves the backend's agents alone.
        mirror.shutdown();
        assert!(!backend_rt.is_shutdown());

        // Saving writes the graph file.
        hub.save_changed();
        let saved = hub.store.load_graph(&meta.id).unwrap();
        assert!(saved.graph.node(second).is_some());
        server.stop();
        hub.shutdown();
        std::fs::remove_dir_all(&dir).ok();
    }
}
