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
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::graph_logs::GraphLogs;
use crate::model::{Graph, Project};
use crate::runtime::change_gate::{CLOSE_WAIT, ChangeGate};
use crate::runtime::cli_jobs::{CliJobs, JobState, Sources};
use crate::runtime::{AgentRuntime, LogEntry, LogKind, Party, RequestStatus, SaveBatch, Status};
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

/// The persistent token, created on first use from the system's random numbers. Without those there
/// is none: nothing weaker takes its place (docs/mobile-spec.md 4.5).
pub fn persistent_token(root: &std::path::Path) -> Result<String> {
    let path = root.join("daemon-token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if t.len() >= 16 {
            return Ok(t);
        }
    }
    let t = crate::phone::new_token().map_err(|e| anyhow!("no random numbers: {e}"))?;
    std::fs::create_dir_all(root).ok();
    if let Err(e) = store::write_atomic_private(&path, t.as_bytes()) {
        crate::daemon_log::line(&format!("daemon-token 을 쓰지 못했어요: {e:#}"));
    }
    Ok(t)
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
    /// Held while the graph's files are written, moved or deleted. Taken before the index and the
    /// runtime's state, which are never held during that.
    files: Mutex<GraphFiles>,
    /// Changes a client may send twice, by its `client_id` (mobile spec 3.4).
    pub once: crate::remote::Once,
}

/// What a graph's files hold, so a save only writes what changed.
struct GraphFiles {
    logs: GraphLogs,
    /// Hash of the state file's contents.
    state: Option<u64>,
    /// Graph revision, name and folder of the workspace copy.
    workspace: Option<(u64, String, String)>,
    /// Graph revision whose nodes the log files were checked against.
    nodes_rev: Option<u64>,
    /// Hash of the state file's contents without the log entries it holds while the log files
    /// can't be written.
    plain: Option<u64>,
    /// When the state file last took such entries.
    inline_at: Option<Instant>,
}

impl GraphFiles {
    fn new(logs: GraphLogs) -> Self {
        Self { logs, state: None, workspace: None, nodes_rev: None, plain: None, inline_at: None }
    }
}

/// While the log files can't be written, how often the state file takes their new entries.
const INLINE_LOGS_EVERY: Duration = Duration::from_secs(5);

impl Loaded {
    fn files(&self) -> MutexGuard<'_, GraphFiles> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The entries of `node`'s whole log from seq `since` on, as many as fit in about `max_bytes`,
    /// whether there are more, and how many entries no file has (lost before logs had files).
    pub fn full_log(&self, node: u64, since: u64, max_bytes: usize) -> Result<(Vec<LogEntry>, bool, u64)> {
        let (mut log, lost) = self.read_full_log(node)?;
        log.drain(..log.partition_point(|e| e.seq < since));
        let mut bytes = 0;
        let mut count = 0;
        for e in &log {
            bytes += serde_json::to_vec(e)?.len();
            if count > 0 && bytes > max_bytes {
                break;
            }
            count += 1;
        }
        let more = count < log.len();
        log.truncate(count);
        Ok((log, more, lost))
    }

    /// The newest earlier entries, after combining the file and pending writes and deduplicating rewrites.
    pub fn older_log(
        &self,
        node: u64,
        before: u64,
        limit: usize,
        max_bytes: usize,
    ) -> Result<crate::runtime::OlderPage> {
        let (mut log, lost) = self.read_full_log(node)?;
        log.truncate(log.partition_point(|entry| entry.seq < before));
        let mut bytes = 0usize;
        let mut count = 0;
        for entry in log.iter().rev().take(limit) {
            let next = bytes.saturating_add(serde_json::to_vec(entry)?.len());
            if count > 0 && next > max_bytes {
                break;
            }
            bytes = next;
            count += 1;
        }
        let older = log.len() - count;
        log.drain(..older);
        Ok(crate::runtime::OlderPage { entries: log, older: Some(older as u64), lost })
    }

    fn read_full_log(&self, node: u64) -> Result<(Vec<LogEntry>, u64)> {
        // No save meanwhile: what it writes would be missing from both halves.
        let files = self.files();
        let saved = crate::graph_logs::read_tail(&files.logs.node_path(node), usize::MAX)?.entries;
        let (mut log, lost) = self.rt.with_unsaved_log(node, saved).ok_or_else(|| anyhow!("unknown node {node}"))?;
        drop(files);
        crate::runtime::drop_superseded(&mut log);
        Ok((log, lost))
    }
}

pub(crate) fn hash(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut h = DefaultHasher::new();
    h.write(bytes);
    h.finish()
}

/// How often the backend reads the CLIs' defaults again with no editor asking
/// (`docs/runtime-defaults-spec.md` 2.3).
const DEFAULTS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

pub struct Hub {
    /// For the runtimes it owns, whose agents can create graphs.
    me: Weak<Self>,
    pub store: Store,
    index: Mutex<StoreIndex>,
    graphs: Mutex<HashMap<String, Arc<Loaded>>>,
    settings: Mutex<Settings>,
    /// Applies `Settings::max_running` to every graph's runtime.
    slots: Arc<crate::runtime::RuntimeSlots>,
    /// Usage limits that hold back a CLI in every graph (`runtime-blocks.json`).
    blocks: Arc<crate::runtime::RuntimeBlocks>,
    /// The CLIs' own defaults, read outside every lock (`docs/runtime-defaults-spec.md` 2.3).
    defaults: Arc<crate::runtime::defaults::RuntimeDefaults>,
    /// What each Claude setting last ran as, in any graph (`models-seen.json`).
    models: Arc<crate::runtime::ModelsSeen>,
    /// Installs and updates of this machine's CLIs.
    pub cli_jobs: Arc<CliJobs>,
    /// Claude's account limits to show.
    pub claude_usage: Arc<crate::claude_usage::ClaudeUsage>,
    pub terminal: TerminalRunner,
    pub started_ms: i64,
    quit: AtomicBool,
    /// Every change from outside goes through it, so that the last save has what was taken.
    pub gate: Arc<ChangeGate>,
    /// One `if_replaceable` stop at a time: another must not let turns start again meanwhile.
    quitting: Mutex<()>,
    /// Last save error per graph, shown to clients.
    save_errors: Mutex<HashMap<String, String>>,
    /// Every graph's questions and recent replies (`GET /api/inbox`).
    inbox: Mutex<inbox::InboxCache>,
    /// The phones' way in (docs/mobile-spec.md 4): off until the user turns it on.
    pub phone: Arc<crate::remote::PhonePort>,
}

impl Hub {
    /// Opens the store and loads every graph that still has unfinished work (paused unless
    /// `auto_resume` is on), plus the active graph.
    pub fn open(store: Store) -> Result<Arc<Self>> {
        Self::open_with(store, Sources::default())
    }

    /// `sources`: where the CLIs and their installers are (tests use fake ones).
    pub fn open_with(store: Store, sources: Sources) -> Result<Arc<Self>> {
        let phone = crate::phone::PhoneLink::open(store.root());
        Self::open_with_phone(store, sources, phone)
    }

    /// `phone`: tests give one with a Tailscale of their own.
    pub fn open_with_phone(store: Store, sources: Sources, phone: crate::phone::PhoneLink) -> Result<Arc<Self>> {
        // Turn files (MCP config with its token) live in this store, not a shared temp folder.
        // First: the health scan checks that Codex keeps read-only agents out of this store.
        crate::runtime::set_turn_files_root(store.root());
        crate::runtime::health::cached();
        let index = store.load_index().context("reading the store index")?;
        let settings: Settings = std::fs::read(store.root().join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // No graph is created here: an empty store shows the first-run setup instead.
        let cwd = store.root().to_path_buf();
        let phone = crate::remote::PhonePort::new(phone, store.root());
        let slots = Arc::<crate::runtime::RuntimeSlots>::default();
        slots.set_limits(settings.max_running);
        let cli_jobs = CliJobs::new(store.root(), slots.clone(), sources);
        let claude_usage = crate::claude_usage::ClaudeUsage::new(store.root(), cli_jobs.clone());
        // Before any graph loads: its scheduler would otherwise start turns of a CLI that is blocked.
        let blocks = Arc::new(crate::runtime::RuntimeBlocks::open(
            store.root().join(crate::runtime::BLOCKS_FILE),
            chrono::Utc::now().timestamp_millis(),
        ));
        let models = Arc::new(crate::runtime::ModelsSeen::open(
            store.root().join(crate::runtime::MODELS_SEEN_FILE),
            chrono::Utc::now().timestamp_millis(),
        ));
        let hub = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            store,
            index: Mutex::new(index),
            graphs: Mutex::new(HashMap::new()),
            settings: Mutex::new(settings),
            slots,
            blocks,
            defaults: Arc::default(),
            models,
            cli_jobs,
            claude_usage,
            terminal: TerminalRunner::new(cwd),
            started_ms: chrono::Utc::now().timestamp_millis(),
            quit: AtomicBool::new(false),
            gate: Arc::default(),
            quitting: Mutex::new(()),
            save_errors: Mutex::new(HashMap::new()),
            inbox: Mutex::default(),
            phone,
        });
        for meta in hub.index().graphs {
            let id = meta.id;
            let project = hub.store.load_state(&id);
            // The inbox has the graphs that stay unloaded too (ask-user spec 3).
            if let Ok(p) = &project {
                hub.keep_inbox_from_file(&id, &meta.name, p);
            }
            let unfinished = project.is_ok_and(|p| !p.queues.is_empty() || p.requests.iter().any(|r| r.open));
            if unfinished && let Err(e) = hub.graph(&id) {
                crate::daemon_log::line(&format!("그래프 {id} 를 불러오지 못했어요: {e:#}"));
            }
        }
        if let Ok(g) = hub.active() {
            hub.sync_terminal_cwd(&g);
        }
        if !cfg!(test) {
            Self::read_defaults_every(Arc::downgrade(&hub), DEFAULTS_EVERY);
        }
        Ok(hub)
    }

    /// The CLIs and the agents' folders, with the CLIs' defaults read again first. Call it holding
    /// no lock.
    pub fn health(&self) -> crate::runtime::health::HealthReport {
        let graphs: Vec<_> = self.graphs.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        let mut workdirs = Vec::new();
        for loaded in &graphs {
            let s = loaded.rt.lock();
            for node in &s.graph.nodes {
                workdirs.push((loaded.id.clone(), node.id, node.runtime, s.graph.workdir_for(node)));
            }
        }
        self.defaults.refresh(workdirs.iter().map(|(_, _, rt, dir)| (*rt, dir.clone())));
        let mut report = crate::runtime::health::cached().lock().unwrap_or_else(|e| e.into_inner()).clone();
        for h in &mut report.runtimes {
            h.job = self.cli_jobs.get(h.runtime);
            h.defaults = self.defaults.get(h.runtime, None);
            if let Some(job) = h.job.as_mut().filter(|j| j.state == JobState::Waiting) {
                job.waiting_for = graphs.iter().flat_map(|g| g.rt.nodes_running(h.runtime)).collect();
            }
        }
        for (graph_id, node_id, runtime, path) in workdirs {
            report.workdirs.push(crate::runtime::health::WorkdirHealth {
                graph_id,
                node_id,
                path: path.as_ref().map_or_else(|| "(선택 안 함)".to_string(), |p| p.display().to_string()),
                exists: path.as_ref().is_some_and(|p| p.is_dir()),
                defaults: self.defaults.get(runtime, path.as_deref()),
                runtime: Some(runtime),
            });
        }
        report
    }

    /// The CLIs' defaults as last read, for the agents' tools and limits.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn defaults(&self) -> &Arc<crate::runtime::defaults::RuntimeDefaults> {
        &self.defaults
    }

    /// The agents of every loaded graph by (CLI, folder), read with each graph's state held briefly.
    fn defaults_keys(&self) -> Vec<(crate::model::Runtime, Option<std::path::PathBuf>)> {
        let graphs: Vec<_> = self.graphs.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        let mut keys = Vec::new();
        for loaded in graphs {
            let s = loaded.rt.lock();
            keys.extend(s.graph.nodes.iter().map(|n| (n.runtime, s.graph.workdir_for(n))));
        }
        keys
    }

    /// Reads the CLIs' defaults now and every `every` while the backend lives, so that
    /// `list_peers` and the limits stay close to the files with no editor open.
    fn read_defaults_every(hub: std::sync::Weak<Self>, every: std::time::Duration) {
        std::thread::spawn(move || {
            while let Some(hub) = hub.upgrade() {
                if hub.quit.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let keys = hub.defaults_keys();
                hub.defaults.refresh(keys);
                drop(hub);
                std::thread::sleep(every);
            }
        });
    }

    /// The usage limits that hold back a CLI in every graph now.
    pub fn blocks(&self) -> &Arc<crate::runtime::RuntimeBlocks> {
        &self.blocks
    }

    /// What each Claude setting last ran as on this machine, for clients (`/api/graphs`).
    pub fn claude_models(&self) -> Vec<crate::capabilities::SeenModel> {
        self.models.list()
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

    /// Graph `id` if it is loaded; it is not loaded for this.
    pub fn loaded(&self, id: &str) -> Option<Arc<Loaded>> {
        self.graphs.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
    }

    /// The loaded graph `id`, loading (and restoring) it first if needed.
    pub fn graph(&self, id: &str) -> Result<Arc<Loaded>> {
        // Before locking `graphs`: store operations lock the index first.
        let known = self.index().graph(id).is_some();
        let mut graphs = self.graphs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = graphs.get(id) {
            return Ok(g.clone());
        }
        if !known {
            bail!("unknown graph {id:?}");
        }
        let project = self.store.load_graph(id)?;
        let rt = AgentRuntime::start_with(self.slots.clone())?;
        rt.share_blocks(self.blocks.clone(), id);
        rt.share_gate(self.gate.clone());
        rt.share_defaults(self.defaults.clone());
        rt.share_models(self.models.clone());
        rt.resume_project(&project, self.settings().auto_resume);
        let log_dir = self.store.logs_dir(id);
        let hub = self.me.clone();
        {
            let mut s = rt.lock();
            s.saving.log_dir = Some(log_dir.clone());
            s.create_graph = Some(Arc::new(move |name, graph| match hub.upgrade() {
                Some(hub) => hub.create_agent_graph(name, graph).map_err(|e| format!("{e:#}")),
                None => Err("the backend is stopping".into()),
            }));
        }
        let loaded = Arc::new(Loaded {
            id: id.to_string(),
            saved: AtomicU64::new(u64::MAX), /* first save also writes the workspace copy */
            rt,
            files: Mutex::new(GraphFiles::new(GraphLogs::new(log_dir))),
            once: Default::default(),
        });
        graphs.insert(id.to_string(), loaded.clone());
        Ok(loaded)
    }

    /// Stores a graph that an agent made (`create_graph`) in the folder it names. It is neither
    /// opened nor loaded: clients find it in the index.
    fn create_agent_graph(&self, name: &str, graph: Graph) -> Result<String> {
        let mut index = self.index_mut();
        // Not "name 2": a call repeated because its answer got lost must not leave a second graph.
        if index.graphs.iter().any(|g| g.name == name && store::same_workspace(&g.workspace, &graph.workspace)) {
            bail!("this folder already has a graph named {name:?}; choose another name");
        }
        let project = Project { graph, ..Default::default() };
        let meta = self.store.create_graph(&mut index, &project.graph.workspace, name, &project)?;
        drop(index);
        self.inbox_changed(&meta.id);
        // A loaded graph's copy is written when it is saved.
        let copy = store::workspace_file_for(&meta.id, &meta.name, &project.graph);
        if let Err(e) = store::write_workspace_file(&meta.workspace, &copy) {
            crate::daemon_log::line(&format!("워크스페이스 파일 저장 실패 ({}): {e:#}", meta.id));
        }
        Ok(meta.id)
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
            let result = if g.saved.load(Ordering::Relaxed) == v {
                let synced = g.files().logs.sync_due(Instant::now());
                if synced.is_ok() {
                    continue;
                }
                synced.context("flushing the logs")
            } else {
                self.save_graph(&g, false)
            };
            let mut errors = self.save_errors.lock().unwrap_or_else(|e| e.into_inner());
            match result {
                Ok(()) => {
                    g.saved.store(v, Ordering::Relaxed);
                    if errors.remove(&g.id).is_some() {
                        crate::daemon_log::line(&format!("그래프 {} 저장이 다시 돼요", g.id));
                    }
                }
                Err(e) => {
                    let message = format!("{e:#}");
                    // Once per failure, not every second it goes on.
                    if errors.get(&g.id) != Some(&message) {
                        crate::daemon_log::line(&format!("그래프 {} 저장 실패: {message}", g.id));
                    }
                    errors.insert(g.id.clone(), message);
                }
            }
        }
    }

    /// Writes `g` to disk now, for an answer that must not be given before the disk has it.
    pub fn save_now(&self, g: &Loaded) -> Result<()> {
        let version = g.rt.version();
        self.save_graph(g, false)?;
        g.saved.store(version, Ordering::Relaxed);
        Ok(())
    }

    /// Writes what changed in `g` since its last save: new log entries and pruned requests to
    /// their files, the state file if something a restart needs changed, and the workspace copy
    /// for a new graph revision. `last`: the backend is stopping, so everything goes to the disk.
    fn save_graph(&self, g: &Loaded, last: bool) -> Result<()> {
        let mut files = g.files();
        let files = &mut *files;
        let Some(name) = self.index().graph(&g.id).map(|m| m.name.clone()) else {
            return Ok(()); // deleted meanwhile
        };
        let batch = g.rt.take_save();

        // Logs first: a crash in between leaves a log that is ahead of the state, not a gap.
        let logs = self.write_logs(g, files, &batch, last).context("writing the log files");
        let mut project = batch.project;
        // The log files tell where a log goes on, so new entries alone don't rewrite the state,
        // except after a clear.
        let cleared = batch.logs.iter().any(|b| b.clear);
        let next_seq = std::mem::take(&mut project.next_seq);
        // Through a `Value`, whose keys are sorted: equal states give equal text.
        let plain = hash(&serde_json::to_vec(&serde_json::to_value(&project)?)?);
        let mut state = plain;
        if logs.is_err() {
            // The graph is saved all the same: an agent's edit must not wait for the log files.
            // What they didn't take (and an older version's logs the state file may still hold)
            // goes into the state file, which a load reads after the log files.
            for b in batch.logs.iter().filter(|b| !b.entries.is_empty()) {
                project.logs.insert(b.node, b.entries.clone());
            }
            state = hash(&serde_json::to_vec(&serde_json::to_value(&project)?)?);
        }
        // Those entries grow while the failure lasts: for them alone the state is written now and
        // then, not at each save. A change of the graph's own state is written at once.
        let inline_due = logs.is_ok()
            || files.plain != Some(plain)
            || files.inline_at.is_none_or(|at| at.elapsed() >= INLINE_LOGS_EVERY);
        if last || cleared || (files.state != Some(state) && inline_due) {
            project.next_seq = next_seq;
            self.store.write_state(&g.id, &serde_json::to_vec(&project)?)?;
            self.store.graph_saved(&mut self.index_mut(), &g.id, &project.graph)?;
            files.state = Some(state);
            files.plain = Some(plain);
            files.inline_at = logs.is_err().then(Instant::now);
        }

        let copy = (batch.graph_rev, name, project.graph.workspace.clone());
        if files.workspace.as_ref() != Some(&copy) {
            let file = store::workspace_file_for(&g.id, &copy.1, &project.graph);
            match store::write_workspace_file(&copy.2, &file) {
                Ok(_) => files.workspace = Some(copy),
                Err(e) => crate::daemon_log::line(&format!("워크스페이스 파일 저장 실패 ({}): {e:#}", g.id)),
            }
        }
        logs
    }

    fn write_logs(&self, g: &Loaded, files: &mut GraphFiles, batch: &SaveBatch, last: bool) -> Result<()> {
        if files.nodes_rev != Some(batch.graph_rev) {
            files.logs.keep_only(&batch.project.graph.nodes.iter().map(|n| n.id).collect())?;
            files.nodes_rev = Some(batch.graph_rev);
        }
        for log in &batch.logs {
            files.logs.append(log.node, log.clear, &log.entries)?;
            g.rt.log_written(log);
        }
        files.logs.append_requests(&batch.pruned)?;
        g.rt.pruned_written(batch.pruned.len());
        if last {
            files.logs.sync()?
        } else {
            files.logs.sync_due(Instant::now())?
        }
        Ok(())
    }

    /// Takes no more changes, saves everything, then stops all running turns without failing
    /// their requests, so the next start can continue them.
    pub fn shutdown(&self) {
        self.phone.end();
        // No install or update may start any more. One that runs goes on by itself.
        self.cli_jobs.close().ok();
        self.quit.store(true, Ordering::Relaxed);
        // Before the graphs are listed: a change that is running may load one.
        if !self.gate.close(CLOSE_WAIT) {
            crate::daemon_log::line("종료 전에 끝나지 않은 요청이 있어요. 그 요청은 저장되지 않았을 수 있어요");
        }
        let loaded: Vec<Arc<Loaded>> =
            self.graphs.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        for g in &loaded {
            if let Err(e) = self.save_graph(g, true) {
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

    /// Asks the main loop to stop. Refused (with the reason) while a CLI is being installed or
    /// updated.
    pub fn request_quit(&self) -> std::result::Result<(), String> {
        self.cli_jobs.close()?;
        self.quit.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// For `POST /api/shutdown {"if_replaceable": true}`: asks the main loop to stop only while
    /// every graph is `replaceable`. New turns stop first, so none can start between the check and
    /// the stop; when something is busy they may start again and the answer is `busy`.
    pub fn quit_if_replaceable(&self) -> std::result::Result<(), String> {
        let _one = self.quitting.lock().unwrap_or_else(|e| e.into_inner());
        if self.quit_requested() {
            return Ok(());
        }
        self.slots.stop_new_turns(true);
        let status = self.graphs_status();
        let replaceable = status.as_object().is_none_or(|m| m.values().all(|g| g["replaceable"] == true));
        let quit = if replaceable { self.request_quit() } else { Err("busy".to_string()) };
        if quit.is_err() {
            self.slots.stop_new_turns(false);
        }
        quit
    }

    /// As if the last save of graph `id` had failed with `error`.
    #[cfg(test)]
    pub fn set_save_error(&self, id: &str, error: &str) {
        self.save_errors.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), error.to_string());
    }

    /// One line per graph for navigators: loaded or not, activity counts, save errors.
    /// `limited`: agents that wait for a long usage limit. `replaceable`: an outdated backend may
    /// be stopped for a new one, as the graph is idle or only waits for usage limits to reset.
    pub fn graphs_status(&self) -> Value {
        let graphs = self.graphs.lock().unwrap_or_else(|e| e.into_inner());
        let errors = self.save_errors.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = chrono::Utc::now().timestamp_millis();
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
            // Questions agents wait for the user to answer (docs/ask-user-spec.md 3, 8 stage 1):
            // the count for the graph's row, and who asks, for the toast. Default questions don't
            // hold anything up and aren't announced.
            let mut asked: Vec<&crate::runtime::Request> =
                s.requests.values().filter(|r| r.open && r.is_user_question() && r.is_blocking_question()).collect();
            asked.sort_by_key(|r| r.id);
            let question_nodes: Vec<Value> = asked
                .iter()
                .filter_map(|r| match r.from {
                    Party::Node(node) => Some(json!({ "id": node, "name": name(node), "request": r.id })),
                    Party::User => None,
                })
                .collect();
            let (running, waiting) = (count(Status::Running), count(Status::Waiting));
            let open_requests = s.requests.values().filter(|r| r.open).count();
            let queued = s.nodes.values().map(|n| n.queued()).sum::<usize>();
            let idle = running + waiting + open_requests + queued == 0;
            let replaceable =
                !s.paused && !errors.contains_key(id) && (idle || crate::runtime::waits_only_outside(&s, now_ms));
            out.insert(
                id.clone(),
                json!({
                    "loaded": true,
                    "running": running,
                    "waiting": waiting,
                    "errors": count(Status::Error),
                    "retrying": retrying,
                    "limited": crate::runtime::limited_agents(&s, now_ms),
                    "error_nodes": error_nodes,
                    "answered": answered,
                    "open_requests": open_requests,
                    "questions": s.open_user_questions(),
                    "question_nodes": question_nodes,
                    "queued": queued,
                    "paused": s.paused,
                    "save_error": errors.get(id),
                    "replaceable": replaceable,
                }),
            );
        }
        Value::Object(out)
    }

    /// The usage-limit blocks for clients (`/api/graphs`), each with the agents of the loaded
    /// graphs it holds back now: `held: [{graph, graph_name, node, name}]`.
    pub fn blocks_status(&self) -> Value {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let blocks = self.blocks.current(now_ms);
        let index = self.index();
        let mut held: HashMap<crate::runtime::BlockKey, Vec<Value>> = HashMap::new();
        // Who runs on another CLI because of it, in every loaded graph (quota-routing spec 5.5).
        let mut standing: HashMap<crate::runtime::BlockKey, Vec<Value>> = HashMap::new();
        {
            let graphs = self.graphs.lock().unwrap_or_else(|e| e.into_inner());
            let mut ids: Vec<&String> = graphs.keys().collect();
            ids.sort();
            for id in ids {
                let s = graphs[id].rt.lock();
                let graph_name = index.graph(id).map_or(id.as_str(), |g| g.name.as_str());
                let mut runs: Vec<(u64, &crate::runtime::Standin)> =
                    s.nodes.iter().filter_map(|(id, n)| Some((*id, n.standin.as_ref()?))).collect();
                runs.sort_by_key(|(node, _)| *node);
                for (node, run) in runs {
                    let key = crate::runtime::BlockKey { runtime: run.block.runtime, scope: run.block.scope };
                    let name = s.graph.node(node).map_or("", |n| n.name.as_str());
                    standing.entry(key).or_default().push(json!({
                        "graph": id,
                        "graph_name": graph_name,
                        "node": node,
                        "name": name,
                        "runtime": run.runtime,
                        "since_ms": run.since_ms,
                    }));
                }
                for (key, node) in crate::runtime::held_agents(&s, now_ms) {
                    let name = s.graph.node(node).map_or("", |n| n.name.as_str());
                    // What the stand-in button would do for it, and whether its graph asks at
                    // all (quota-routing spec 5.1, 5.3).
                    let offer = crate::runtime::standin_offer(&s, node);
                    held.entry(key).or_default().push(json!({
                        "graph": id,
                        "graph_name": graph_name,
                        "node": node,
                        "name": name,
                        "long_block": s.graph.limits.long_block,
                        "standin": offer.as_ref().ok(),
                        "standin_refusal": offer.as_ref().err(),
                    }));
                }
            }
        }
        let list = blocks
            .into_iter()
            .map(|b| {
                let mut v = serde_json::to_value(&b).unwrap_or_default();
                let held = held.remove(&b.key()).unwrap_or_default();
                // Every agent it holds is in a graph set to `기다리기`: no button, out of the badge.
                let waits = !held.is_empty() && held.iter().all(|h| h["long_block"] == "wait");
                v["waits_by_setting"] = json!(waits);
                v["held"] = Value::Array(held);
                v["standing"] = Value::Array(standing.remove(&b.key()).unwrap_or_default());
                v
            })
            .collect();
        Value::Array(list)
    }

    /// Every agent that `key` holds in a loaded graph and another CLI may run starts on it
    /// (quota-routing spec 5.3): (started, the rest that keep waiting).
    pub fn standin_block(&self, key: crate::runtime::BlockKey) -> (usize, usize) {
        let runtimes: Vec<_> = {
            let graphs = self.graphs.lock().unwrap_or_else(|e| e.into_inner());
            graphs.values().map(|g| g.rt.clone()).collect()
        };
        runtimes.iter().map(|rt| rt.standin_block(key)).fold((0, 0), |(a, b), (c, d)| (a + c, b + d))
    }

    /// Store operations for clients. Each returns `{index, ...}` with the updated index.
    pub fn store_op(&self, op: &str, body: &Value) -> Result<Value> {
        let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
        let mut extra = json!({});
        // The graph whose part of the inbox is made again (ask-user spec 3).
        let mut changed: Option<String> = None;
        // These touch the graph's files: not while they are being saved.
        let loaded = matches!(op, "move_graph_workspace" | "delete_graph")
            .then(|| self.graphs.lock().unwrap_or_else(|e| e.into_inner()).get(&text("id")).cloned())
            .flatten();
        {
            let mut files = loaded.as_ref().map(|g| g.files());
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
                    changed = Some(meta.id.clone());
                    extra = json!({ "graph": meta.id });
                }
                "rename_graph" => {
                    self.store.rename_graph(&mut index, &text("id"), &text("name"))?;
                    changed = Some(text("id"));
                }
                "move_graph_workspace" => {
                    let id = text("id");
                    let ws = self.store.ensure_workspace(&mut index, &text("workspace"));
                    // A loaded graph keeps its graph in memory: move it there, then save.
                    if let Some(g) = &loaded {
                        let mut s = g.rt.lock();
                        s.change_graph(crate::runtime::ChangeSource::app(), |graph| {
                            graph.workspace = ws.clone();
                            Ok::<_, std::convert::Infallible>(())
                        })
                        .unwrap();
                        drop(s);
                        g.rt.bump();
                    }
                    self.store.move_graph_workspace(&mut index, &id, &ws)?;
                    changed = Some(id);
                }
                "delete_graph" => {
                    let id = text("id");
                    if let Some(files) = &mut files {
                        files.logs.close();
                    }
                    self.store.delete_graph(&mut index, &id)?;
                    if let Some(g) = self.graphs.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                        g.rt.shutdown();
                    }
                    changed = Some(id);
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
        if let Some(id) = changed {
            self.inbox_changed(&id);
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
/// quit (`POST /api/shutdown`, or a signal: [`stop_signal`]). Exits right away if a daemon for this store already answers.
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
        println!("Wovi 백엔드가 이미 실행 중이에요 ({}, pid {}).", info.addr, info.pid);
        return;
    }
    // The store holds tokens: only this user may look inside (also fixes an existing store).
    std::fs::create_dir_all(&root).ok();
    make_private(&root);
    make_private(&root.join("daemon-token"));
    crate::daemon_log::attach(&root);
    crate::model::warm_codex_models();
    crate::model::warm_agy_models();
    // A crashed daemon may have left turn files behind.
    crate::runtime::clean_stale_turn_files(&root);
    let token = match token.map_or_else(|| persistent_token(&root), Ok) {
        Ok(token) => token,
        Err(e) => {
            crate::daemon_log::line(&format!("접속 토큰을 만들지 못했어요: {e:#}"));
            std::process::exit(1);
        }
    };
    let hub = match Hub::open(store) {
        Ok(h) => h,
        Err(e) => {
            crate::daemon_log::line(&format!("저장소를 열지 못했어요: {e:#}"));
            std::process::exit(1);
        }
    };
    // Before the API opens: from here on there is something to save.
    let stop_signal = stop_signal::listen(hub.gate.clone());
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
    crate::daemon_log::show(&format!("Wovi 백엔드 실행 중 — {} (pid {})", server.addr(), info.pid));
    crate::daemon_log::show(&format!(
        "  웹 콘솔  : http://{}/ (토큰은 앱 설정 또는 `ai-graph status`에서 확인)",
        server.addr()
    ));
    crate::daemon_log::show(&format!("  SSH 터널 : (조작할 PC에서) {}", server.ssh_command("<user>@<이 컴퓨터>")));
    crate::daemon_log::show("  앱을 닫아도 에이전트는 계속 실행돼요. 종료: 앱의 '백엔드 종료' 또는 POST /api/shutdown");

    // After the app's port: while the port of before is still held, that one answers already.
    hub.phone.start(&hub);
    while !hub.quit_requested() && !stop_signal.wait(Duration::from_millis(700)) {
        hub.save_changed();
    }
    // The phones' port first of all: the next backend needs the same one, and starts once
    // daemon.json is gone. It is only closed, not waited for: a signal leaves little time to save.
    hub.phone.end();
    // Remove daemon.json before slow shutdown work so a rapid reconnect does not attach to this dying process.
    if read_info(&root).is_some_and(|i| i.pid == std::process::id()) {
        std::fs::remove_file(info_path(&root)).ok();
    }
    hub.shutdown();
    server.stop();
    crate::daemon_log::show("Wovi 백엔드를 종료했어요.");
}

mod inbox;
#[cfg(test)]
mod inbox_tests;
#[cfg(test)]
mod log_history_tests;
mod stop_signal;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewritten_message_is_deduplicated_across_full_log_pages_without_a_server() {
        let mut graph = Graph::default();
        let node = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        let rt = AgentRuntime::inert();
        rt.sync_graph(&graph);
        let request = rt.user_message(node, "queued".into()).unwrap().request_id;
        rt.lock().nodes.get_mut(&node).unwrap().push_log(LogKind::Tool, "later work");
        let dir = std::env::temp_dir().join(format!("wovi-log-pages-{}", std::process::id()));
        let mut logs = GraphLogs::new(dir.clone());
        for batch in rt.take_save().logs {
            logs.append(batch.node, batch.clear, &batch.entries).unwrap();
            rt.log_written(&batch);
        }
        let loaded = Loaded {
            id: "test".into(),
            rt: rt.clone(),
            saved: AtomicU64::new(0),
            files: Mutex::new(GraphFiles::new(logs)),
            once: Default::default(),
        };
        let (mut all, more, _) = loaded.full_log(node, 0, 1).unwrap();
        assert!(more);
        assert_eq!(all[0].req_id, Some(request));
        rt.cancel_queued(request).unwrap();
        let mut since = all.last().unwrap().seq + 1;
        loop {
            let (part, more, _) = loaded.full_log(node, since, 1).unwrap();
            since = part.last().map_or(since, |entry| entry.seq + 1);
            all.extend(part);
            if !more {
                break;
            }
        }
        crate::runtime::drop_superseded(&mut all);
        let messages: Vec<_> = all.iter().filter(|entry| entry.kind == LogKind::UserIn).collect();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].sent_time.is_some());
        drop(loaded);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `if_replaceable` stops new turns before it looks; when the stop is then refused (a CLI is
    /// being updated), turns may start again.
    #[test]
    fn a_stop_refused_while_a_cli_updates_lets_turns_start_again() {
        use crate::runtime::cli_jobs::{JobKind, fake::FakeCli};
        let cli = FakeCli::new(Some("1.0"));
        cli.put("gate", "");
        let hub = Hub::open_with(Store::in_dir(cli.dir.join("store")), cli.sources(String::new())).unwrap();
        let job = || hub.cli_jobs.get(crate::model::Runtime::CodexCli);
        hub.cli_jobs.start(crate::model::Runtime::CodexCli, JobKind::Update).unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        while job().is_none_or(|j| j.state != JobState::Running) {
            assert!(Instant::now() < deadline, "the update never ran");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let refused = hub.quit_if_replaceable().unwrap_err();
        assert!(refused.contains("업데이트가 진행 중"), "{refused}");
        assert!(!hub.quit_requested());
        assert!(!hub.slots.stopping(), "turns may start again");
        cli.remove("gate");
        while job().is_some_and(|j| j.active()) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        hub.quit_if_replaceable().unwrap();
        assert!(hub.quit_requested() && hub.slots.stopping());
        hub.shutdown();
    }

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

    /// A store with one graph of one agent that never launches a CLI.
    struct TempHub {
        dir: PathBuf,
        id: String,
        node: u64,
    }

    impl TempHub {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aig-hub-{tag}-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            let store = Store::in_dir(dir.clone());
            let mut graph = Graph::default();
            let node = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
            graph.node_mut(node).unwrap().max_turns = 0;
            let project = Project { graph, ..Default::default() };
            let meta = store.create_graph(&mut StoreIndex::default(), "", "t", &project).unwrap();
            Self { dir, id: meta.id, node }
        }

        fn store(&self) -> Store {
            Store::in_dir(self.dir.clone())
        }

        fn open(&self) -> (Arc<Hub>, Arc<Loaded>) {
            let hub = Hub::open(self.store()).unwrap();
            let g = hub.graph(&self.id).unwrap();
            (hub, g)
        }

        fn log(&self, g: &Loaded, texts: std::ops::Range<usize>) {
            let mut s = g.rt.lock();
            let n = s.nodes.get_mut(&self.node).unwrap();
            texts.for_each(|i| n.push_log(LogKind::System, format!("항목 {i}")));
            drop(s);
            g.rt.bump();
        }
    }

    impl Drop for TempHub {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    #[test]
    fn logs_go_to_their_own_file_and_positions_survive_a_restart() {
        let t = TempHub::new("restart");
        let (hub, g) = t.open();
        t.log(&g, 0..10);
        hub.save_changed();
        let state = std::fs::read_to_string(hub.store.graph_path(&t.id)).unwrap();
        assert!(!state.contains("항목") && !state.contains('\n'), "the state file is compact and has no logs");
        t.log(&g, 10..12);
        hub.save_changed();
        let before = std::fs::read_to_string(hub.store.graph_path(&t.id)).unwrap();
        assert_eq!(before, state, "new log entries alone don't rewrite the state");
        let next = g.rt.lock().nodes[&t.node].log_next_seq();
        hub.shutdown();

        let (hub, g) = t.open();
        {
            let s = g.rt.lock();
            let n = &s.nodes[&t.node];
            assert_eq!(n.log_next_seq(), next);
            assert_eq!(n.log.iter().map(|e| e.seq).collect::<Vec<_>>(), (0..12).collect::<Vec<_>>());
        }
        // A cleared log stays cleared, and its positions are not used again.
        g.rt.clear_log(t.node);
        let next = g.rt.lock().nodes[&t.node].log_next_seq();
        hub.save_changed();
        hub.shutdown();
        let (hub, g) = t.open();
        {
            let s = g.rt.lock();
            assert!(s.nodes[&t.node].log.is_empty());
            assert_eq!(s.nodes[&t.node].log_next_seq(), next);
        }
        hub.shutdown();
    }

    #[test]
    fn an_agents_edit_is_saved_when_the_log_files_cant_be_written_and_its_log_follows() {
        let t = TempHub::new("logs-fail");
        let (hub, g) = t.open();
        t.log(&g, 0..3);
        // The log folder can't be written: something else is where it goes.
        let logs = hub.store.logs_dir(&t.id);
        std::fs::remove_dir_all(&logs).ok();
        std::fs::create_dir_all(logs.parent().unwrap()).unwrap();
        std::fs::write(&logs, "in the way").unwrap();
        // An agent adds an agent, as `edit_graph` does.
        let mut added = 0;
        g.rt.lock()
            .change_graph(crate::runtime::ChangeSource::agent(t.node), |graph| {
                added = graph.add_agent(crate::model::Runtime::ClaudeCli, 50., 50.);
                graph.node_mut(added).unwrap().name = "added".into();
                graph.node_mut(added).unwrap().max_turns = 0;
                Ok::<_, ()>(())
            })
            .unwrap();
        g.rt.bump();
        hub.save_changed();
        let error = hub.graphs_status()[&t.id]["save_error"].as_str().unwrap_or_default().to_string();
        assert!(error.contains("log files"), "the app hears of it: {error:?}");
        let state = hub.store.load_state(&t.id).unwrap();
        assert!(state.graph.node(added).is_some(), "the agent's edit is on disk");
        hub.shutdown();
        // The disk is right again; the backend starts again.
        std::fs::remove_file(&logs).unwrap();
        let (hub, g) = t.open();
        {
            let s = g.rt.lock();
            assert_eq!(s.graph.node(added).unwrap().name, "added");
            let texts: Vec<&str> = s.nodes[&t.node].log.iter().map(|e| e.text.as_str()).collect();
            assert_eq!(texts, ["항목 0", "항목 1", "항목 2"], "the log the files didn't take");
        }
        hub.save_changed();
        hub.shutdown();
        let (hub, g) = t.open();
        assert_eq!(g.rt.lock().nodes[&t.node].log.len(), 3, "in the log file now, once");
        assert!(hub.graphs_status()[&t.id]["save_error"].is_null());
        hub.shutdown();
    }

    #[test]
    fn while_the_log_files_fail_new_entries_alone_dont_rewrite_the_state_but_a_graph_change_does() {
        let t = TempHub::new("logs-fail-often");
        let (hub, g) = t.open();
        let logs = hub.store.logs_dir(&t.id);
        std::fs::remove_dir_all(&logs).ok();
        std::fs::create_dir_all(logs.parent().unwrap()).unwrap();
        std::fs::write(&logs, "in the way").unwrap();
        t.log(&g, 0..2);
        hub.save_changed();
        let first = std::fs::read_to_string(hub.store.graph_path(&t.id)).unwrap();
        assert!(first.contains("항목 1"), "the first failure puts the entries in the state");
        // More entries a moment later: not written yet.
        t.log(&g, 2..4);
        hub.save_changed();
        assert_eq!(std::fs::read_to_string(hub.store.graph_path(&t.id)).unwrap(), first);
        // A change of the graph is.
        g.rt.lock()
            .change_graph(crate::runtime::ChangeSource::agent(t.node), |graph| {
                graph.node_mut(t.node).unwrap().description = "changed".into();
                Ok::<_, ()>(())
            })
            .unwrap();
        g.rt.bump();
        hub.save_changed();
        let changed = std::fs::read_to_string(hub.store.graph_path(&t.id)).unwrap();
        assert!(changed.contains("changed") && changed.contains("항목 3"), "{changed}");
        // And the last save of a stopping backend writes everything.
        t.log(&g, 4..5);
        hub.shutdown();
        assert!(std::fs::read_to_string(hub.store.graph_path(&t.id)).unwrap().contains("항목 4"));
        std::fs::remove_file(&logs).unwrap();
    }

    #[test]
    fn a_trimmed_log_is_complete_on_disk_and_in_the_full_log() {
        let t = TempHub::new("trim");
        let (hub, g) = t.open();
        t.log(&g, 0..2100);
        // More than memory keeps, between two saves.
        hub.save_changed();
        t.log(&g, 2100..5000);
        {
            let s = g.rt.lock();
            assert!(s.nodes[&t.node].log.len() <= crate::runtime::MAX_LOG_ENTRIES);
            assert!(s.nodes[&t.node].dropped_entries >= 3000);
            let file = s.log_file(t.node).unwrap();
            assert!(file.contains(&t.id) && file.ends_with(&format!("{}.jsonl", t.node)), "{file}");
        }
        let whole = |g: &Loaded| {
            let (mut all, mut since) = (Vec::new(), 0);
            loop {
                let (part, more, lost) = g.full_log(t.node, since, 50_000).unwrap();
                assert_eq!(lost, 0);
                since = part.last().unwrap().seq + 1;
                all.extend(part.into_iter().map(|e| e.text));
                if !more {
                    return all;
                }
            }
        };
        let expected: Vec<String> = (0..5000).map(|i| format!("항목 {i}")).collect();
        assert_eq!(whole(&g), expected, "also with entries that are not written yet");
        hub.save_changed();
        assert_eq!(whole(&g), expected);
        hub.shutdown();

        let (hub, g) = t.open();
        assert_eq!(g.rt.lock().nodes[&t.node].dropped_entries, 3000);
        assert_eq!(whole(&g), expected);
        hub.shutdown();
    }

    #[test]
    fn logs_in_an_older_state_file_move_to_log_files() {
        let t = TempHub::new("legacy");
        let store = t.store();
        let mut project = store.load_state(&t.id).unwrap();
        // Every position is 0: saved before logs had them.
        let entry = |text: &str| LogEntry { text: text.into(), ms: 1, ..Default::default() };
        project.logs.insert(t.node, vec![entry("a"), entry("b"), entry("c")]);
        project.dropped_entries.insert(t.node, 200);
        store.write_state(&t.id, &serde_json::to_vec(&project).unwrap()).unwrap();
        let texts = |g: &Loaded| {
            let (log, _, lost) = g.full_log(t.node, 0, usize::MAX).unwrap();
            assert_eq!(lost, 200);
            assert_eq!(log.iter().map(|e| e.seq).collect::<Vec<_>>(), (0..log.len() as u64).collect::<Vec<_>>());
            log.into_iter().map(|e| e.text).collect::<Vec<_>>()
        };
        let (hub, g) = t.open();
        assert_eq!(texts(&g), ["a", "b", "c"]);
        hub.save_changed();
        assert!(store.load_state(&t.id).unwrap().logs.is_empty());
        hub.shutdown();

        // As if it had stopped between writing the log and the state, then an older version ran.
        let mut again = store.load_state(&t.id).unwrap();
        again.logs = project.logs.clone();
        again.logs.get_mut(&t.node).unwrap().iter_mut().enumerate().for_each(|(i, e)| e.seq = i as u64);
        again.logs.get_mut(&t.node).unwrap().push(LogEntry { seq: 3, ..entry("d") });
        store.write_state(&t.id, &serde_json::to_vec(&again).unwrap()).unwrap();
        let (hub, g) = t.open();
        assert_eq!(texts(&g), ["a", "b", "c", "d"], "nothing twice");
        assert_eq!(g.rt.lock().nodes[&t.node].dropped_entries, 200);
        hub.shutdown();
    }

    #[test]
    fn pruned_requests_move_to_their_own_file_and_ids_are_not_reused() {
        let t = TempHub::new("prune");
        let (hub, g) = t.open();
        let mut last = 0;
        for i in 0..510 {
            last = g.rt.user_message(t.node, format!("요청 {i}")).unwrap().request_id;
            g.rt.stop_node(t.node);
        }
        hub.save_changed();
        let kept = g.rt.lock().requests.len();
        assert_eq!(kept, 500);
        let path = hub.store.logs_dir(&t.id).join(crate::graph_logs::REQUESTS_FILE);
        let file = std::fs::read_to_string(&path).unwrap();
        let ids: Vec<u64> =
            file.lines().map(|l| serde_json::from_str::<crate::runtime::Request>(l).unwrap().id).collect();
        assert_eq!(ids, (1..=10).collect::<Vec<u64>>(), "the oldest, once each");
        hub.save_changed();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), file);
        g.rt.clear_completed_requests();
        hub.save_changed();
        hub.shutdown();

        let (hub, g) = t.open();
        assert_eq!(g.rt.user_message(t.node, "다음".into()).unwrap().request_id, last + 1);
        hub.shutdown();
        hub.store_op("delete_graph", &json!({ "id": t.id })).unwrap();
        assert!(!path.exists() && !hub.store.graph_path(&t.id).exists());
    }

    #[test]
    fn an_agent_creates_a_graph_next_to_its_own() {
        let t = TempHub::new("create");
        let (hub, g) = t.open();
        let ws = t.dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        hub.store_op("move_graph_workspace", &json!({ "id": t.id, "workspace": ws.display().to_string() })).unwrap();
        {
            let s = g.rt.lock();
            assert_eq!(s.graph_history.entries().len(), 1);
            assert_eq!(s.graph_history.entries()[0].source.by, crate::runtime::ChangeAuthor::App);
        }
        hub.store_op("set_active", &json!({ "id": t.id })).unwrap();
        g.rt.lock().graph.node_mut(t.node).unwrap().allow_spawn = true;
        let args = json!({
            "name": "팀",
            "agents": [{ "name": "a", "description": "" }, { "name": "b", "description": "" }],
            "edges": [["a", "b"]]
        });
        let previous_rev = g.rt.lock().graph_rev;
        let previous_history = g.rt.lock().graph_history.entries().len();
        let made = g.rt.tool_create_graph(t.node, &args).unwrap();
        assert_eq!(g.rt.lock().graph_rev, previous_rev);
        assert_eq!(g.rt.lock().graph_history.entries().len(), previous_history);
        let id = made["id"].as_str().unwrap();
        let index = hub.index();
        let (own, new) = (index.graph(&t.id).unwrap(), index.graph(id).unwrap());
        assert_eq!((new.name.as_str(), &new.workspace, new.node_count), ("팀", &own.workspace, 2));
        assert_eq!(index.active_graph.as_ref(), Some(&t.id), "what the user looks at stays");
        assert!(hub.graphs_status().get(id).is_none(), "not loaded, so nothing runs");
        let copy = ws.join(store::WORKSPACE_DIR).join(format!("{id}.json"));
        let written = std::fs::read(&copy).expect("its folder has a copy already");

        // The answer to a call can get lost; asking again must not make a second one.
        assert!(g.rt.tool_create_graph(t.node, &args).unwrap_err().contains("already has a graph named"));
        assert_eq!(hub.index().graphs.len(), 2);
        hub.shutdown();

        let (hub, _g) = t.open();
        let new = hub.graph(id).unwrap();
        {
            let s = new.rt.lock();
            let (a, b) = (s.graph.resolve("a").unwrap(), s.graph.resolve("b").unwrap());
            assert!(s.graph.can_send(a.id, b.id) && s.nodes.len() == 2);
        }
        hub.save_changed();
        assert_eq!(std::fs::read(&copy).unwrap(), written, "opening it changes nothing");
        hub.shutdown();
    }

    #[test]
    fn the_workspace_copy_is_written_for_a_new_graph_revision_only() {
        let t = TempHub::new("copy");
        let (hub, g) = t.open();
        let ws = t.dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        hub.store_op("move_graph_workspace", &json!({ "id": t.id, "workspace": ws.display().to_string() })).unwrap();
        hub.save_changed();
        let copy = ws.join(store::WORKSPACE_DIR).join(format!("{}.json", t.id));
        std::fs::remove_file(&copy).expect("written for the move");
        t.log(&g, 0..1);
        hub.save_changed();
        assert!(!copy.exists());
        g.rt.set_archived(t.node, true);
        hub.save_changed();
        assert!(copy.exists());
        hub.shutdown();
    }
}
