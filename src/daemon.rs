//! The backend: one always-on process per store that owns every graph's runtime, saves them,
//! and serves the HTTP API that the desktop app (local or through an SSH tunnel) and the web
//! console use. Closing the app never stops agents; the daemon keeps running until it is told
//! to quit, even when every agent is idle, so the next app window attaches to it.
//!
//! Files in the store root:
//! - `daemon.json`: how to reach the running daemon (pid, address, token). Removed on exit.
//! - `daemon-token`: the bearer token, kept across restarts so remote clients stay valid.
//! - `settings.json`: backend settings ([`Settings`]).
//! - `daemon.log`, `daemon.log.1`: this run's messages and the last one's ([`crate::daemon_log`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{Graph, Project};
use crate::runtime::{AgentRuntime, LogKind, Party, RequestStatus, Status};
use crate::store::{self, Store, StoreIndex};
use crate::terminal::TerminalRunner;

/// Version of the backend protocol used by local and remote clients.
pub const PROTOCOL_VERSION: u32 = 1;

/// How the app finds the daemon: `<store root>/daemon.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonInfo {
    pub pid: u32,
    pub addr: String,
    pub port: u16,
    pub token: String,
    pub started_ms: i64,
    pub version: String,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub proto: u32,
}

/// Backend settings, `<store root>/settings.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Continue unfinished work automatically after a restart. Off: restored work waits, paused,
    /// until the user continues or discards it.
    pub auto_resume: bool,
    /// The most turns each CLI may run at once, over all graphs (off by default). Further turns
    /// wait in their agents' inboxes.
    pub max_running: crate::runtime::RuntimeLimits,
}

pub fn info_path(root: &std::path::Path) -> PathBuf {
    root.join("daemon.json")
}

pub fn read_info(root: &std::path::Path) -> Option<DaemonInfo> {
    serde_json::from_slice(&std::fs::read(info_path(root)).ok()?).ok()
}

/// The persistent token, created on first use.
pub fn persistent_token(root: &std::path::Path) -> String {
    let path = root.join("daemon-token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if t.len() >= 16 {
            return t;
        }
    }
    let t = crate::remote::random_token();
    std::fs::create_dir_all(root).ok();
    std::fs::write(&path, &t).ok();
    make_private(&path);
    t
}

/// Only this user may read `path` (Unix: 0600 for a file, 0700 for a folder). Windows keeps a
/// user's AppData private already.
pub fn make_private(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if path.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).ok();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// A graph whose runtime the daemon has loaded.
pub struct Loaded {
    pub id: String,
    pub rt: AgentRuntime,
    /// Runtime version last written to disk.
    saved: AtomicU64,
}

pub struct Hub {
    pub store: Store,
    index: Mutex<StoreIndex>,
    graphs: Mutex<HashMap<String, Arc<Loaded>>>,
    settings: Mutex<Settings>,
    /// Applies `Settings::max_running` to every graph's runtime.
    slots: Arc<crate::runtime::RuntimeSlots>,
    pub terminal: TerminalRunner,
    pub started_ms: i64,
    quit: AtomicBool,
    /// Last save error per graph, shown to clients.
    save_errors: Mutex<HashMap<String, String>>,
}

impl Hub {
    /// Opens the store and loads every graph that still has unfinished work (paused unless
    /// `auto_resume` is on), plus the active graph.
    pub fn open(store: Store) -> Result<Arc<Self>> {
        crate::runtime::health::cached();
        // Turn files (MCP config with its token) live in this store, not a shared temp folder.
        crate::runtime::set_turn_files_root(store.root());
        let index = store.load_index().context("reading the store index")?;
        let settings: Settings = std::fs::read(store.root().join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // No graph is created here: an empty store shows the first-run setup instead.
        let cwd = store.root().to_path_buf();
        let slots = Arc::<crate::runtime::RuntimeSlots>::default();
        slots.set_limits(settings.max_running);
        let hub = Arc::new(Self {
            store,
            index: Mutex::new(index),
            graphs: Mutex::new(HashMap::new()),
            settings: Mutex::new(settings),
            slots,
            terminal: TerminalRunner::new(cwd),
            started_ms: chrono::Utc::now().timestamp_millis(),
            quit: AtomicBool::new(false),
            save_errors: Mutex::new(HashMap::new()),
        });
        let ids: Vec<String> = hub.index().graphs.iter().map(|g| g.id.clone()).collect();
        for id in ids {
            let unfinished =
                hub.store.load_graph(&id).is_ok_and(|p| !p.queues.is_empty() || p.requests.iter().any(|r| r.open));
            if unfinished && let Err(e) = hub.graph(&id) {
                crate::daemon_log::line(&format!("그래프 {id} 를 불러오지 못했어요: {e:#}"));
            }
        }
        if let Ok(g) = hub.active() {
            hub.sync_terminal_cwd(&g);
        }
        Ok(hub)
    }

    pub fn health(&self) -> crate::runtime::health::HealthReport {
        let mut report = crate::runtime::health::cached().lock().unwrap_or_else(|e| e.into_inner()).clone();
        let graphs: Vec<_> = self.graphs.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        for loaded in graphs {
            let s = loaded.rt.lock();
            for node in &s.graph.nodes {
                let path = s.graph.workdir_for(node);
                report.workdirs.push(crate::runtime::health::WorkdirHealth {
                    graph_id: loaded.id.clone(),
                    node_id: node.id,
                    path: path.as_ref().map_or_else(|| "(선택 안 함)".to_string(), |p| p.display().to_string()),
                    exists: path.is_some_and(|p| p.is_dir()),
                });
            }
        }
        report
    }

    pub fn index(&self) -> StoreIndex {
        self.index.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn index_mut(&self) -> MutexGuard<'_, StoreIndex> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_settings(&self, s: Settings) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&s)?;
        std::fs::create_dir_all(self.store.root()).ok();
        std::fs::write(self.store.root().join("settings.json"), bytes)?;
        self.slots.set_limits(s.max_running);
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = s;
        Ok(())
    }

    /// The loaded graph `id`, loading (and restoring) it first if needed.
    pub fn graph(&self, id: &str) -> Result<Arc<Loaded>> {
        let mut graphs = self.graphs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = graphs.get(id) {
            return Ok(g.clone());
        }
        if self.index().graph(id).is_none() {
            bail!("unknown graph {id:?}");
        }
        let project = self.store.load_graph(id)?;
        let rt = AgentRuntime::start_with(self.slots.clone())?;
        rt.resume_project(&project, self.settings().auto_resume);
        let loaded = Arc::new(Loaded {
            id: id.to_string(),
            saved: AtomicU64::new(u64::MAX), /* first save also writes the workspace copy */
            rt,
        });
        graphs.insert(id.to_string(), loaded.clone());
        Ok(loaded)
    }

    /// The active graph (the first graph if none is marked active).
    pub fn active(&self) -> Result<Arc<Loaded>> {
        let index = self.index();
        let id = index
            .active_graph
            .clone()
            .or_else(|| index.graphs.first().map(|g| g.id.clone()))
            .ok_or_else(|| anyhow!("no graphs"))?;
        self.graph(&id)
    }

    fn sync_terminal_cwd(&self, g: &Loaded) {
        let ws = g.rt.lock().graph.workspace.trim().to_string();
        if !ws.is_empty() && std::path::Path::new(&ws).is_dir() {
            self.terminal.set_cwd(PathBuf::from(ws));
        }
    }

    /// Writes every graph whose runtime changed since its last save. Called about once a second.
    pub fn save_changed(&self) {
        let loaded: Vec<Arc<Loaded>> =
            self.graphs.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        for g in loaded {
            let v = g.rt.version();
            if g.saved.load(Ordering::Relaxed) == v {
                continue;
            }
            match self.save_graph(&g) {
                Ok(()) => {
                    g.saved.store(v, Ordering::Relaxed);
                    self.save_errors.lock().unwrap_or_else(|e| e.into_inner()).remove(&g.id);
                }
                Err(e) => {
                    self.save_errors.lock().unwrap_or_else(|e| e.into_inner()).insert(g.id.clone(), format!("{e:#}"));
                }
            }
        }
    }

    fn save_graph(&self, g: &Loaded) -> Result<()> {
        let graph = g.rt.lock().graph.clone();
        let project = g.rt.snapshot(&graph);
        let name = {
            let mut index = self.index_mut();
            if index.graph(&g.id).is_none() {
                return Ok(()); // deleted meanwhile
            }
            self.store.save_graph(&mut index, &g.id, &project)?;
            index.graph(&g.id).map(|m| m.name.clone()).unwrap_or_default()
        };
        let file = store::workspace_file_for(&g.id, &name, &project.graph);
        if let Err(e) = store::write_workspace_file(&project.graph.workspace, &file) {
            crate::daemon_log::line(&format!("워크스페이스 파일 저장 실패 ({}): {e:#}", g.id));
        }
        Ok(())
    }

    /// Saves everything, then stops all running turns without failing their requests, so the
    /// next start can continue them.
    pub fn shutdown(&self) {
        self.quit.store(true, Ordering::Relaxed);
        let loaded: Vec<Arc<Loaded>> =
            self.graphs.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        for g in &loaded {
            if let Err(e) = self.save_graph(g) {
                crate::daemon_log::line(&format!("종료 전 저장 실패 ({}): {e:#}", g.id));
            }
        }
        for g in &loaded {
            g.rt.suspend();
        }
        self.terminal.stop();
    }

    pub fn quit_requested(&self) -> bool {
        self.quit.load(Ordering::Relaxed)
    }

    pub fn request_quit(&self) {
        self.quit.store(true, Ordering::Relaxed);
    }

    /// One line per graph for navigators: loaded or not, activity counts, save errors.
    pub fn graphs_status(&self) -> Value {
        let graphs = self.graphs.lock().unwrap_or_else(|e| e.into_inner());
        let errors = self.save_errors.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = serde_json::Map::new();
        for (id, g) in graphs.iter() {
            let s = g.rt.lock();
            // A node waiting to retry on its own is "retrying", never an error.
            let count = |st: Status| s.nodes.values().filter(|n| n.status == st && n.retry.is_none()).count();
            let retrying = s.nodes.values().filter(|n| n.retry.is_some()).count();
            let name = |id: u64| s.graph.node(id).map_or("", |n| n.name.as_str());
            // Which agents stopped, and the newest answer to the user: what clients announce.
            let error_nodes: Vec<Value> = s
                .nodes
                .iter()
                .filter(|(_, n)| n.status == Status::Error && n.retry.is_none())
                .map(|(id, n)| {
                    let e = n.log.iter().rev().find(|e| e.kind == LogKind::Error);
                    let text: String = e.map_or("", |e| e.text.as_str()).chars().take(500).collect();
                    let seq = e.map_or(0, |e| e.seq);
                    json!({ "id": id, "name": name(*id), "seq": seq, "kind": n.failure_kind, "text": text })
                })
                .collect();
            let answered = s
                .requests
                .values()
                .filter(|r| r.from == Party::User && r.status == RequestStatus::Answered)
                .max_by_key(|r| r.finished_ms)
                .map(|r| json!({ "node": r.to, "name": name(r.to), "ms": r.finished_ms.unwrap_or(0) }));
            out.insert(
                id.clone(),
                json!({
                    "loaded": true,
                    "running": count(Status::Running),
                    "waiting": count(Status::Waiting),
                    "errors": count(Status::Error),
                    "retrying": retrying,
                    "error_nodes": error_nodes,
                    "answered": answered,
                    "open_requests": s.requests.values().filter(|r| r.open).count(),
                    "queued": s.nodes.values().map(|n| n.queued()).sum::<usize>(),
                    "paused": s.paused,
                    "save_error": errors.get(id),
                }),
            );
        }
        Value::Object(out)
    }

    /// Store operations for clients. Each returns `{index, ...}` with the updated index.
    pub fn store_op(&self, op: &str, body: &Value) -> Result<Value> {
        let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
        let mut extra = json!({});
        {
            let mut index = self.index_mut();
            match op {
                "ensure_workspace" => {
                    let ws = self.store.ensure_workspace(&mut index, &text("workspace"));
                    self.store.save_index(&index)?;
                    extra = json!({ "workspace": ws });
                }
                "open_workspace" => {
                    let id = self.store.open_workspace(&mut index, &text("workspace"))?;
                    extra = json!({ "graph": id });
                }
                "create_graph" => {
                    let project: Project = match body.get("project") {
                        Some(p) if !p.is_null() => serde_json::from_value(p.clone()).context("invalid project")?,
                        _ => Project {
                            graph: Graph { workspace: text("workspace"), ..Default::default() },
                            ..Default::default()
                        },
                    };
                    let meta = self.store.create_graph(&mut index, &text("workspace"), &text("name"), &project)?;
                    extra = json!({ "graph": meta.id });
                }
                "rename_graph" => self.store.rename_graph(&mut index, &text("id"), &text("name"))?,
                "move_graph_workspace" => {
                    let id = text("id");
                    let ws = self.store.ensure_workspace(&mut index, &text("workspace"));
                    // A loaded graph keeps its graph in memory: move it there, then save.
                    if let Some(g) = self.graphs.lock().unwrap_or_else(|e| e.into_inner()).get(&id) {
                        let mut s = g.rt.lock();
                        s.graph.workspace = ws.clone();
                        s.graph_rev += 1;
                    }
                    self.store.move_graph_workspace(&mut index, &id, &ws)?;
                }
                "delete_graph" => {
                    let id = text("id");
                    self.store.delete_graph(&mut index, &id)?;
                    if let Some(g) = self.graphs.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                        g.rt.shutdown();
                    }
                }
                "toggle_workspace_collapsed" => {
                    self.store.toggle_workspace_collapsed(&mut index, &text("workspace"))?
                }
                "remove_workspace" => self.store.remove_workspace(&mut index, &text("workspace"))?,
                "set_active" => {
                    let id = body["id"].as_str().map(String::from);
                    self.store.set_active(&mut index, id)?;
                }
                other => bail!("unknown store operation {other:?}"),
            }
        }
        if matches!(op, "set_active" | "open_workspace")
            && let Ok(g) = self.active()
        {
            self.sync_terminal_cwd(&g);
        }
        extra["index"] = serde_json::to_value(self.index())?;
        Ok(extra)
    }
}

/// `ai-graph daemon [addr] [--token T] [--workspace DIR]`: runs the backend in the foreground until it is asked to
/// quit (`POST /api/shutdown`). Exits right away if a daemon for this store already answers.
pub fn run(args: &[String]) {
    let mut bind: Option<String> = None;
    let mut token: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--token" => token = it.next().cloned(),
            "--workspace" => workspace = it.next().cloned(),
            s if !s.starts_with("--") => bind = Some(s.to_string()),
            other => {
                eprintln!("unknown option {other}");
                std::process::exit(2);
            }
        }
    }
    let store = Store::open_default();
    let root = store.root().to_path_buf();
    if let Some(info) = read_info(&root)
        && crate::client::ping(&info).is_ok()
    {
        println!("AI Graph 백엔드가 이미 실행 중이에요 ({}, pid {}).", info.addr, info.pid);
        return;
    }
    // The store holds tokens: only this user may look inside (also fixes an existing store).
    std::fs::create_dir_all(&root).ok();
    make_private(&root);
    make_private(&root.join("daemon-token"));
    crate::daemon_log::attach(&root);
    // A crashed daemon may have left turn files behind.
    crate::runtime::clean_stale_turn_files(&root);
    let token = token.unwrap_or_else(|| persistent_token(&root));
    let hub = match Hub::open(store) {
        Ok(h) => h,
        Err(e) => {
            crate::daemon_log::line(&format!("저장소를 열지 못했어요: {e:#}"));
            std::process::exit(1);
        }
    };
    // `--workspace <dir>` starts an empty graph there, but only for a store that has none.
    if let Some(ws) = workspace.filter(|w| !w.trim().is_empty())
        && hub.index().graphs.is_empty()
        && let Err(e) = hub.store_op("open_workspace", &json!({ "workspace": ws }))
    {
        crate::daemon_log::line(&format!("작업 폴더 {ws} 를 열지 못했어요: {e:#}"));
    }
    let bind = bind
        .map(|b| if b.parse::<std::net::SocketAddr>().is_err() && !b.contains(':') { format!("{b}:7878") } else { b })
        .unwrap_or_else(|| crate::remote::DEFAULT_BIND.to_string());
    let server = crate::remote::RemoteServer::start(&bind, Some(token.clone()), hub.clone()).or_else(|e| {
        crate::daemon_log::line(&format!("{bind} 을(를) 쓸 수 없어 다른 포트로 열어요 ({e:#})"));
        crate::remote::RemoteServer::start("127.0.0.1:0", Some(token.clone()), hub.clone())
    });
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            crate::daemon_log::line(&format!("API 서버를 시작하지 못했어요: {e:#}"));
            std::process::exit(1);
        }
    };
    let info = DaemonInfo {
        pid: std::process::id(),
        addr: server.addr(),
        port: server.port(),
        token: token.clone(),
        started_ms: hub.started_ms,
        version: crate::client::build_id(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        proto: PROTOCOL_VERSION,
    };
    std::fs::create_dir_all(&root).ok();
    if let Err(e) = std::fs::write(info_path(&root), serde_json::to_vec_pretty(&info).unwrap_or_default()) {
        crate::daemon_log::line(&format!("daemon.json 을 쓰지 못했어요: {e}"));
    } else {
        make_private(&info_path(&root));
    }
    println!("AI Graph 백엔드 실행 중 — {} (pid {})", server.addr(), info.pid);
    println!("  웹 콘솔  : http://{}/ (토큰은 앱 설정 또는 `ai-graph status`에서 확인)", server.addr());
    println!("  SSH 터널 : (조작할 PC에서) {}", server.ssh_command("<user>@<이 컴퓨터>"));
    println!("  앱을 닫아도 에이전트는 계속 실행돼요. 종료: 앱의 '백엔드 종료' 또는 POST /api/shutdown");

    while !hub.quit_requested() {
        std::thread::sleep(Duration::from_millis(700));
        hub.save_changed();
    }
    // Remove daemon.json before slow shutdown work so a rapid reconnect does not attach to this dying process.
    if read_info(&root).is_some_and(|i| i.pid == std::process::id()) {
        std::fs::remove_file(info_path(&root)).ok();
    }
    hub.shutdown();
    server.stop();
    println!("AI Graph 백엔드를 종료했어요.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_info_reads_legacy_metadata_and_preserves_protocol() {
        let legacy = json!({
            "pid": 42,
            "addr": "127.0.0.1:7878",
            "port": 7878,
            "token": "saved-token",
            "started_ms": 123,
            "version": "legacy-build",
        });
        let mut info: DaemonInfo = serde_json::from_value(legacy).unwrap();
        assert_eq!(info.proto, 0);
        assert_eq!(info.pid, 42);
        assert_eq!(info.version, "legacy-build");
        info.proto = PROTOCOL_VERSION;
        let encoded = serde_json::to_value(&info).unwrap();
        assert_eq!(encoded["proto"], PROTOCOL_VERSION);
        let decoded: DaemonInfo = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.proto, PROTOCOL_VERSION);
    }
}
