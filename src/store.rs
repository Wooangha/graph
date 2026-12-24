//! Persistent multi-graph store, grouped by workspace folder.
//!
//! Layout under the store root (`%APPDATA%\ai-graph` by default):
//! - `index.json`: workspaces, graph metadata and the last active graph ([`StoreIndex`]).
//! - `graphs/<id>.json`: one [`Project`] per graph, without its logs: what a restart needs.
//! - `logs/<id>/`: each node's whole log and the finished requests ([`crate::graph_logs`]).
//!
//! Every write but the logs' goes to a temporary file first and is then renamed over the target, so a crash
//! never leaves a half-written file behind.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::graph_logs;
use crate::model::Project;
use crate::runtime::{LogFileInfo, MAX_LOG_ENTRIES, number_legacy_log};

/// A workspace folder shown as one collapsible group in the sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceGroup {
    /// Normalized folder path (see [`normalize_workspace`]). Empty = graphs without a folder.
    pub path: String,
    pub collapsed: bool,
}

/// What the sidebar needs to list a graph without loading it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphMeta {
    pub id: String,
    pub name: String,
    /// Normalized path of the workspace group this graph belongs to.
    pub workspace: String,
    pub updated_at_ms: i64,
    pub node_count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreIndex {
    pub workspaces: Vec<WorkspaceGroup>,
    pub graphs: Vec<GraphMeta>,
    pub active_graph: Option<String>,
}

impl StoreIndex {
    pub fn graph(&self, id: &str) -> Option<&GraphMeta> {
        self.graphs.iter().find(|g| g.id == id)
    }

    fn graph_mut(&mut self, id: &str) -> Option<&mut GraphMeta> {
        self.graphs.iter_mut().find(|g| g.id == id)
    }

    pub fn workspace(&self, path: &str) -> Option<&WorkspaceGroup> {
        self.workspaces.iter().find(|w| same_workspace(&w.path, path))
    }

    fn workspace_mut(&mut self, path: &str) -> Option<&mut WorkspaceGroup> {
        self.workspaces.iter_mut().find(|w| same_workspace(&w.path, path))
    }

    /// Repairs an index read from disk: merges duplicate workspaces, registers every graph's
    /// workspace, drops duplicate graph ids and an `active_graph` that no longer exists.
    fn sanitize(&mut self) {
        let mut workspaces: Vec<WorkspaceGroup> = Vec::new();
        for w in std::mem::take(&mut self.workspaces) {
            let path = normalize_workspace(&w.path);
            if !workspaces.iter().any(|x| same_workspace(&x.path, &path)) {
                workspaces.push(WorkspaceGroup { path, collapsed: w.collapsed });
            }
        }
        self.workspaces = workspaces;
        let mut graphs: Vec<GraphMeta> = Vec::new();
        for mut g in std::mem::take(&mut self.graphs) {
            if !valid_id(&g.id) || graphs.iter().any(|x| x.id == g.id) {
                continue;
            }
            g.workspace = normalize_workspace(&g.workspace);
            if let Some(w) = self.workspace(&g.workspace) {
                g.workspace = w.path.clone();
            } else {
                self.workspaces.push(WorkspaceGroup { path: g.workspace.clone(), collapsed: false });
            }
            graphs.push(g);
        }
        self.graphs = graphs;
        if self.active_graph.as_deref().is_some_and(|id| self.graph(id).is_none()) {
            self.active_graph = self.graphs.first().map(|g| g.id.clone());
        }
    }
}

/// Canonical form of a workspace path: trimmed, without trailing separators (a drive root keeps
/// its `\`, e.g. `C:\`), and with `\` separators on Windows.
pub fn normalize_workspace(path: &str) -> String {
    let p = path.trim();
    let p = if cfg!(windows) { p.replace('/', "\\") } else { p.to_string() };
    let trimmed = p.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        // "/" or "\" stays a root; "" stays empty.
        return p.chars().next().map(String::from).unwrap_or_default();
    }
    if is_drive(trimmed) {
        return format!("{trimmed}\\");
    }
    trimmed.to_string()
}

/// Whether two workspace paths name the same folder (case-insensitive on Windows).
pub fn same_workspace(a: &str, b: &str) -> bool {
    let (a, b) = (normalize_workspace(a), normalize_workspace(b));
    if cfg!(windows) { a.to_lowercase() == b.to_lowercase() } else { a == b }
}

/// `C:` style drive designator.
fn is_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Graph ids become file names, so only a safe alphabet is allowed.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to `path` atomically: a sibling temp file, flushed, then renamed over the target.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_through_temp(path, bytes, false)
}

/// [`write_atomic`] for a file only this user may read (Unix: 0600). The temp file is made that
/// way: changing it afterwards would leave a moment for others to open it.
pub(crate) fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<()> {
    write_through_temp(path, bytes, true)
}

/// Opens the next temp file of `name`. A private one is always new: never what a crashed process
/// left there with its own permissions, nor a link to somewhere else.
fn open_temp(dir: &Path, name: &str, private: bool) -> (PathBuf, std::io::Result<std::fs::File>) {
    loop {
        let tmp = dir.join(format!("{name}.{}-{}.tmp", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        if !private {
            let file = std::fs::File::create(&tmp);
            return (tmp, file);
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&tmp) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            file => return (tmp, file),
        }
    }
}

fn write_through_temp(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("target has no parent folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = path.file_name().context("target has no file name")?.to_string_lossy();
    let (tmp, file) = open_temp(dir, &name, private);
    let mut file = file.with_context(|| format!("writing {}", tmp.display()))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", tmp.display()));
    }
    if let Err(ReplaceError { error, target_removed }) = replace_file(&tmp, path) {
        if target_removed {
            // The old file is gone and the temp file now holds the only copy: keep it.
            return Err(error).with_context(|| {
                format!("replacing {} (the new contents are kept in {})", path.display(), tmp.display())
            });
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("replacing {}", path.display()));
    }
    Ok(())
}

/// A failed [`replace_file`], saying whether the target had already been deleted.
struct ReplaceError {
    error: std::io::Error,
    target_removed: bool,
}

/// `rename` that also works when Windows refuses to replace an existing (briefly locked) target:
/// retry a few times, then remove the target and rename again.
fn replace_file(from: &Path, to: &Path) -> std::result::Result<(), ReplaceError> {
    let mut last = None;
    for attempt in 0..5 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
    }
    if to.is_file() {
        std::fs::remove_file(to).map_err(|error| ReplaceError { error, target_removed: false })?;
        return std::fs::rename(from, to).map_err(|error| ReplaceError { error, target_removed: true });
    }
    Err(ReplaceError { error: last.unwrap(), target_removed: false })
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    write_atomic(path, &bytes)
}

#[cfg(test)]
pub(crate) fn test_store_root() -> PathBuf {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        std::env::temp_dir().join(format!(
            "wovi-test-store-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        ))
    })
    .clone()
}

/// Handle to the store folder. Cheap to clone; holds no open files.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// `$AI_GRAPH_STORE` if set, else `%APPDATA%\ai-graph`, else `$HOME/.ai-graph`, else `.ai-graph`
    /// in the current folder.
    pub fn open_default() -> Self {
        if let Some(dir) = std::env::var_os("AI_GRAPH_STORE").filter(|v| !v.is_empty()) {
            return Self::in_dir(PathBuf::from(dir));
        }
        Self::user_default()
    }

    /// This user's own store, whatever `$AI_GRAPH_STORE` says.
    #[cfg(not(test))]
    pub fn user_default() -> Self {
        let root = match std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            Some(appdata) => PathBuf::from(appdata).join("ai-graph"),
            None => std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
                .join(".ai-graph"),
        };
        Self::in_dir(root)
    }

    #[cfg(test)]
    pub fn user_default() -> Self {
        Self::in_dir(test_store_root())
    }

    /// A store rooted at `root` (created on the first write).
    pub fn in_dir(root: PathBuf) -> Self {
        Self { root }
    }

    #[allow(dead_code)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn graphs_dir(&self) -> PathBuf {
        self.root.join("graphs")
    }

    pub fn graph_path(&self, id: &str) -> PathBuf {
        self.graphs_dir().join(format!("{id}.json"))
    }

    /// Where graph `id` keeps its logs.
    pub fn logs_dir(&self, id: &str) -> PathBuf {
        self.root.join("logs").join(id)
    }

    /// Reads `index.json`.
    /// - Missing: the index is rebuilt from the files in `graphs/` (empty if there are none).
    /// - Not valid JSON: it is moved aside to `index.json.corrupt-<ms>`, then rebuilt the same way.
    /// - Any other I/O error (permissions, a lock, …) is returned, so callers never mistake an
    ///   unreadable index for an empty one and overwrite it.
    pub fn load_index(&self) -> Result<StoreIndex> {
        let path = self.index_path();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return self.recover_index(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        match serde_json::from_slice::<StoreIndex>(&bytes) {
            Ok(mut index) => {
                index.sanitize();
                Ok(index)
            }
            Err(_) => {
                let backup = self.root.join(format!("index.json.corrupt-{}", now_ms()));
                std::fs::rename(&path, &backup)
                    .with_context(|| format!("backing up the damaged {} to {}", path.display(), backup.display()))?;
                self.recover_index()
            }
        }
    }

    /// Rebuilds an index from `graphs/*.json`: one entry per readable graph file with a valid id,
    /// named `복구된 그래프 N`, dated by the file's modification time. Unparsable files are skipped
    /// (and left in place).
    fn recover_index(&self) -> Result<StoreIndex> {
        let dir = self.graphs_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StoreIndex::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
        };
        let mut found: Vec<(String, PathBuf)> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| {
                let id = p.file_stem()?.to_str()?.to_string();
                valid_id(&id).then_some((id, p))
            })
            .collect();
        found.sort();
        let mut index = StoreIndex::default();
        for (id, path) in found {
            let Some(project) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Project>(&b).ok())
            else {
                continue;
            };
            let updated_at_ms = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or_else(now_ms, |d| d.as_millis() as i64);
            let name = format!("복구된 그래프 {}", index.graphs.len() + 1);
            index.graphs.push(GraphMeta {
                id,
                name,
                workspace: normalize_workspace(&project.graph.workspace),
                updated_at_ms,
                node_count: project.graph.nodes.len(),
            });
        }
        index.sanitize();
        index.active_graph = index.graphs.iter().max_by_key(|g| g.updated_at_ms).map(|g| g.id.clone());
        Ok(index)
    }

    pub fn save_index(&self, index: &StoreIndex) -> Result<()> {
        write_atomic(&self.index_path(), &serde_json::to_vec_pretty(index)?)
    }

    /// Registers `workspace` if no equivalent path is registered yet. Returns the path the index
    /// uses for it (the first spelling registered wins).
    pub fn ensure_workspace(&self, index: &mut StoreIndex, workspace: &str) -> String {
        if let Some(w) = index.workspace(workspace) {
            return w.path.clone();
        }
        let path = normalize_workspace(workspace);
        index.workspaces.push(WorkspaceGroup { path: path.clone(), collapsed: false });
        path
    }

    /// A fresh id no indexed graph or file uses.
    fn new_id(&self, index: &StoreIndex) -> String {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        loop {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let id = format!("g{:x}{:x}{:04x}", now_ms(), std::process::id(), seq & 0xffff);
            if index.graph(&id).is_none() && !self.graph_path(&id).exists() {
                return id;
            }
        }
    }

    /// `그래프 1`, `그래프 2`, … : the first name no graph in `workspace` uses.
    fn default_name(index: &StoreIndex, workspace: &str) -> String {
        (1..)
            .map(|i| format!("그래프 {i}"))
            .find(|n| !index.graphs.iter().any(|g| same_workspace(&g.workspace, workspace) && &g.name == n))
            .unwrap()
    }

    /// `base`, or `base 2`, `base 3`, … : the first name no other graph in `workspace` uses
    /// (`skip` is the graph being renamed or imported, which doesn't clash with itself).
    fn unique_name(index: &StoreIndex, workspace: &str, base: &str, skip: Option<&str>) -> String {
        let taken = |n: &str| {
            index
                .graphs
                .iter()
                .any(|g| Some(g.id.as_str()) != skip && same_workspace(&g.workspace, workspace) && g.name == n)
        };
        if !taken(base) {
            return base.to_string();
        }
        (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap()
    }

    /// Saves `project` as a new graph in `workspace` and writes the index. An empty `name` gets a
    /// default one. If the project has no workspace folder of its own, the saved copy gets this one.
    pub fn create_graph(
        &self,
        index: &mut StoreIndex,
        workspace: &str,
        name: &str,
        project: &Project,
    ) -> Result<GraphMeta> {
        if project.graph.node(0).is_some() {
            bail!("번호 0인 에이전트가 있어서 열 수 없어요");
        }
        // Questions came along from where the file was: asked there, answered there.
        let mut closed = project.clone();
        let project = if Self::close_imported_questions(&mut closed) { &closed } else { project };
        let workspace = self.ensure_workspace(index, workspace);
        let name = match name.trim() {
            "" => Self::default_name(index, &workspace),
            n => Self::unique_name(index, &workspace, n, None),
        };
        let id = self.new_id(index);
        if project.graph.workspace.trim().is_empty() && !workspace.is_empty() {
            let mut p = project.clone();
            p.graph.workspace = workspace.clone();
            write_json(&self.graph_path(&id), &p)?;
        } else {
            write_json(&self.graph_path(&id), project)?;
        }
        let meta = GraphMeta { id, name, workspace, updated_at_ms: now_ms(), node_count: project.graph.nodes.len() };
        index.graphs.push(meta.clone());
        self.save_index(index)?;
        Ok(meta)
    }

    /// Closes the open questions of an imported graph (docs/ask-user-spec.md 6), and the open requests
    /// to 0 that an older version saved without saying what they were, and gives their parents the
    /// replies back. Returns whether there were any.
    fn close_imported_questions(project: &mut Project) -> bool {
        use crate::runtime::{AskOutcome, RequestStatus};
        let now = chrono::Local::now().timestamp_millis();
        let mut parents = Vec::new();
        let mut any = false;
        for r in project.requests.iter_mut().filter(|r| r.open && (r.ask.is_some() || r.to == 0)) {
            any = true;
            r.open = false;
            r.pending = 0;
            r.status = RequestStatus::Cancelled;
            r.reply = Some("파일에서 열어서 질문을 닫았어요".into());
            r.finished_ms = Some(now);
            let blocking = r.ask.as_ref().is_none_or(|a| a.default.is_none());
            if let Some(ask) = &mut r.ask {
                ask.outcome = Some(AskOutcome::Closed { reason: "파일에서 열었어요".into() });
            }
            if blocking && let Some(p) = r.parent {
                parents.push(p);
            }
        }
        for p in parents {
            if let Some(parent) = project.requests.iter_mut().find(|r| r.id == p) {
                parent.pending = parent.pending.saturating_sub(1);
            }
        }
        any
    }

    /// Graph `id` with the recent part of its logs. Entries still in the state file itself (an
    /// imported graph, or a save by a version without log files) follow those in the log files and
    /// count as not written there.
    pub fn load_graph(&self, id: &str) -> Result<Project> {
        let mut project = self.load_state(id)?;
        let dir = self.logs_dir(id);
        for node in project.graph.nodes.iter().map(|n| n.id) {
            let path = dir.join(graph_logs::node_file(node));
            let tail = graph_logs::read_tail(&path, MAX_LOG_ENTRIES).unwrap_or_else(|e| {
                crate::daemon_log::line(&format!("로그 파일을 읽지 못했어요 ({}): {e}", path.display()));
                Default::default()
            });
            let next_seq = tail.next_seq();
            let mut inline = project.logs.remove(&node).unwrap_or_default();
            number_legacy_log(&mut inline);
            // A crash between writing the two files leaves the same entries in both.
            inline.retain(|e| {
                tail.entries
                    .binary_search_by_key(&e.seq, |t| t.seq)
                    .map_or(true, |i| tail.entries[i].ms != e.ms || tail.entries[i].text != e.text)
            });
            let shift = inline.first().map_or(0, |e| next_seq.saturating_sub(e.seq));
            inline.iter_mut().for_each(|e| e.seq += shift);
            project.log_files.insert(node, LogFileInfo { next_seq, older: tail.older });
            let mut log = tail.entries;
            log.append(&mut inline);
            if !log.is_empty() {
                project.logs.insert(node, log);
            }
        }
        Ok(project)
    }

    /// The state file of graph `id` as it is, without the logs in their own files.
    pub fn load_state(&self, id: &str) -> Result<Project> {
        if !valid_id(id) {
            bail!("invalid graph id {id:?}");
        }
        let path = self.graph_path(id);
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
    }

    /// Writes the state file of graph `id`: `state` is a serialized [`Project`]. Follow it with
    /// [`Self::graph_saved`].
    pub fn write_state(&self, id: &str, state: &[u8]) -> Result<()> {
        if !valid_id(id) {
            bail!("invalid graph id {id:?}");
        }
        write_atomic(&self.graph_path(id), state)
    }

    /// Refreshes a saved graph's metadata (time, node count, and the workspace when the graph
    /// names a different, non-empty one), then writes the index.
    pub fn graph_saved(&self, index: &mut StoreIndex, id: &str, graph: &crate::model::Graph) -> Result<()> {
        if index.graph(id).is_none() {
            bail!("unknown graph {id:?}");
        }
        let ws = graph.workspace.trim();
        let new_ws = (!ws.is_empty()).then(|| self.ensure_workspace(index, ws));
        let meta = index.graph_mut(id).unwrap();
        meta.updated_at_ms = now_ms().max(meta.updated_at_ms);
        meta.node_count = graph.nodes.len();
        if let Some(ws) = new_ws {
            meta.workspace = ws;
        }
        self.save_index(index)
    }

    pub fn rename_graph(&self, index: &mut StoreIndex, id: &str, new_name: &str) -> Result<()> {
        let name = new_name.trim();
        if name.is_empty() {
            bail!("그래프 이름이 비어 있어요");
        }
        let ws = index.graph(id).ok_or_else(|| anyhow!("unknown graph {id:?}"))?.workspace.clone();
        if Self::unique_name(index, &ws, name, Some(id)) != name {
            bail!("같은 폴더에 '{name}' 그래프가 이미 있어요");
        }
        let meta = index.graph_mut(id).ok_or_else(|| anyhow!("unknown graph {id:?}"))?;
        meta.name = name.to_string();
        self.save_index(index)
    }

    /// Moves a graph to another workspace group (registering it if new). The graph file's
    /// `graph.workspace` is rewritten too, so the next save keeps the move; callers holding
    /// the project in memory should set `graph.workspace` to the returned group's path as well.
    pub fn move_graph_workspace(&self, index: &mut StoreIndex, id: &str, new_workspace: &str) -> Result<()> {
        if index.graph(id).is_none() {
            bail!("unknown graph {id:?}");
        }
        let ws = self.ensure_workspace(index, new_workspace);
        if let Ok(mut project) = self.load_state(id)
            && !same_workspace(&project.graph.workspace, &ws)
        {
            project.graph.workspace = ws.clone();
            write_json(&self.graph_path(id), &project)?;
        }
        let meta = index.graph_mut(id).unwrap();
        meta.workspace = ws;
        meta.updated_at_ms = now_ms().max(meta.updated_at_ms);
        self.save_index(index)
    }

    /// Deletes the graph file, its logs and its metadata. If it was active, the most recently updated graph
    /// of the same workspace becomes active, else the first graph, else none.
    pub fn delete_graph(&self, index: &mut StoreIndex, id: &str) -> Result<()> {
        let pos = index.graphs.iter().position(|g| g.id == id).ok_or_else(|| anyhow!("unknown graph {id:?}"))?;
        match std::fs::remove_file(self.graph_path(id)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("deleting the graph file"),
        }
        if valid_id(id) {
            let _ = std::fs::remove_dir_all(self.logs_dir(id));
        }
        let removed = index.graphs.remove(pos);
        // The workspace copy goes too, or opening the folder again would bring the graph back.
        if let Some(dir) = workspace_graph_dir(&removed.workspace).filter(|_| valid_id(id)) {
            let _ = std::fs::remove_file(dir.join(format!("{id}.json")));
        }
        if index.active_graph.as_deref() == Some(id) {
            index.active_graph = index
                .graphs
                .iter()
                .filter(|g| same_workspace(&g.workspace, &removed.workspace))
                .max_by_key(|g| g.updated_at_ms)
                .or_else(|| index.graphs.first())
                .map(|g| g.id.clone());
        }
        self.save_index(index)
    }

    pub fn toggle_workspace_collapsed(&self, index: &mut StoreIndex, workspace: &str) -> Result<()> {
        let w = index.workspace_mut(workspace).ok_or_else(|| anyhow!("unknown workspace {workspace:?}"))?;
        w.collapsed = !w.collapsed;
        self.save_index(index)
    }

    /// Unregisters an empty workspace. Fails while any graph still belongs to it.
    pub fn remove_workspace(&self, index: &mut StoreIndex, workspace: &str) -> Result<()> {
        let count = index.graphs.iter().filter(|g| same_workspace(&g.workspace, workspace)).count();
        if count > 0 {
            bail!("워크스페이스에 그래프가 {count}개 남아 있어 제거할 수 없어요");
        }
        index.workspaces.retain(|w| !same_workspace(&w.path, workspace));
        self.save_index(index)
    }

    pub fn set_active(&self, index: &mut StoreIndex, id: Option<String>) -> Result<()> {
        if let Some(id) = &id
            && index.graph(id).is_none()
        {
            bail!("unknown graph {id:?}");
        }
        index.active_graph = id;
        self.save_index(index)
    }

    /// Workspaces in index order, each with its graphs, most recently updated first.
    /// Graphs whose workspace isn't registered are left out (the mutating API and `load_index`
    /// always register it).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn grouped(index: &StoreIndex) -> Vec<(&WorkspaceGroup, Vec<&GraphMeta>)> {
        index
            .workspaces
            .iter()
            .map(|w| {
                let mut graphs: Vec<&GraphMeta> =
                    index.graphs.iter().filter(|g| same_workspace(&g.workspace, &w.path)).collect();
                graphs.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then_with(|| a.name.cmp(&b.name)));
                (w, graphs)
            })
            .collect()
    }
}

// ───────────────────────────── workspace graph files ─────────────────────────────

/// Folder inside a workspace where its graphs are kept, so opening the folder (on any machine)
/// brings its graphs back.
pub const WORKSPACE_DIR: &str = ".ai-graph";

/// A graph definition stored in `<workspace>/.ai-graph/<id>.json` (no logs or sessions).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceGraphFile {
    pub format: String,
    pub id: String,
    pub name: String,
    pub graph: crate::model::Graph,
}

const WORKSPACE_FORMAT: &str = "ai-graph/graph-v1";

/// `<workspace>/.ai-graph`, if the workspace is a real folder.
pub fn workspace_graph_dir(workspace: &str) -> Option<PathBuf> {
    let ws = workspace.trim();
    if ws.is_empty() {
        return None;
    }
    let dir = PathBuf::from(ws);
    dir.is_dir().then(|| dir.join(WORKSPACE_DIR))
}

/// The definition-only copy of a graph written into its workspace. Session ids are dropped:
/// they belong to this machine's CLI history.
pub fn workspace_file_for(id: &str, name: &str, graph: &crate::model::Graph) -> WorkspaceGraphFile {
    let mut graph = graph.clone();
    for n in &mut graph.nodes {
        n.session_id = None;
    }
    WorkspaceGraphFile { format: WORKSPACE_FORMAT.into(), id: id.into(), name: name.into(), graph }
}

/// Writes `file` to `<workspace>/.ai-graph/<id>.json` unless it already holds the same bytes.
/// Returns whether it wrote.
pub fn write_workspace_file(workspace: &str, file: &WorkspaceGraphFile) -> Result<bool> {
    let Some(dir) = workspace_graph_dir(workspace) else { return Ok(false) };
    if !valid_id(&file.id) {
        bail!("invalid graph id {:?}", file.id);
    }
    let path = dir.join(format!("{}.json", file.id));
    let bytes = serde_json::to_vec_pretty(file)?;
    if std::fs::read(&path).is_ok_and(|old| old == bytes) {
        return Ok(false);
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    write_atomic(&path, &bytes)?;
    Ok(true)
}

/// Every readable graph file in `<workspace>/.ai-graph/`, sorted by id.
pub fn read_workspace_files(workspace: &str) -> Vec<WorkspaceGraphFile> {
    let Some(dir) = workspace_graph_dir(workspace) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<WorkspaceGraphFile> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| serde_json::from_slice::<WorkspaceGraphFile>(&std::fs::read(&p).ok()?).ok())
        .filter(|f| f.format == WORKSPACE_FORMAT && valid_id(&f.id))
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

impl Store {
    /// Registers `workspace` and imports every graph saved in its `.ai-graph` folder that the
    /// index doesn't know yet (keeping its id). Returns the graph to show for this workspace:
    /// the most recently updated one, or a new empty graph when it has none.
    pub fn open_workspace(&self, index: &mut StoreIndex, workspace: &str) -> Result<String> {
        let ws = self.ensure_workspace(index, workspace);
        for file in read_workspace_files(&ws) {
            if index.graph(&file.id).is_some() || self.graph_path(&file.id).exists() {
                continue;
            }
            let mut graph = file.graph;
            graph.workspace = ws.clone();
            let project = Project { graph, ..Default::default() };
            write_json(&self.graph_path(&file.id), &project)?;
            let name = match file.name.trim() {
                "" => Self::default_name(index, &ws),
                n => Self::unique_name(index, &ws, n, None),
            };
            index.graphs.push(GraphMeta {
                id: file.id.clone(),
                name,
                workspace: ws.clone(),
                updated_at_ms: now_ms(),
                node_count: project.graph.nodes.len(),
            });
        }
        if let Some(w) = index.workspace_mut(&ws) {
            w.collapsed = false;
        }
        let existing = index
            .graphs
            .iter()
            .filter(|g| same_workspace(&g.workspace, &ws))
            .max_by_key(|g| g.updated_at_ms)
            .map(|g| g.id.clone());
        let id = match existing {
            Some(id) => id,
            None => {
                let project = Project {
                    graph: crate::model::Graph { workspace: ws.clone(), ..Default::default() },
                    ..Default::default()
                };
                self.create_graph(index, &ws, "", &project)?.id
            }
        };
        index.active_graph = Some(id.clone());
        self.save_index(index)?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Graph, Runtime};
    use crate::runtime::{LogEntry, LogKind, Request};

    /// A throwaway store folder, removed on drop.
    struct TempStore {
        store: Store,
    }

    impl TempStore {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("ai-graph-store-{tag}-{}-{nanos}", std::process::id()));
            Self { store: Store::in_dir(root) }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.store.root());
        }
    }

    fn save_graph(s: &Store, index: &mut StoreIndex, id: &str, project: &Project) -> Result<()> {
        s.write_state(id, &serde_json::to_vec(project)?)?;
        s.graph_saved(index, id, &project.graph)
    }

    fn project(nodes: usize, workspace: &str) -> Project {
        let mut graph = Graph { workspace: workspace.into(), ..Default::default() };
        for _ in 0..nodes {
            graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        }
        Project { graph, ..Default::default() }
    }

    #[test]
    fn normalizes_workspace_paths() {
        assert_eq!(normalize_workspace(""), "");
        assert_eq!(normalize_workspace("  "), "");
        if cfg!(windows) {
            assert_eq!(normalize_workspace("/"), "\\");
            assert_eq!(normalize_workspace(r"C:\Users\hyeon\projects\ai-graph\"), r"C:\Users\hyeon\projects\ai-graph");
            assert_eq!(normalize_workspace("C:/work//"), r"C:\work");
            assert_eq!(normalize_workspace(r"C:\"), r"C:\");
            assert_eq!(normalize_workspace("C:"), r"C:\");
            assert_eq!(normalize_workspace("D:/"), r"D:\");
            assert!(same_workspace(r"C:\Users\hyeon\projects\ai-graph", r"c:\users\hyeon\projects\ai-graph\"));
            assert!(same_workspace("C:/work", r"c:\WORK\"));
            assert!(same_workspace("C:", r"c:\"));
        } else {
            assert_eq!(normalize_workspace("/"), "/");
            assert_eq!(normalize_workspace("/home/u/proj///"), "/home/u/proj");
            assert!(same_workspace("/home/u/proj", "/home/u/proj/"));
            assert!(!same_workspace("/home/u/Proj", "/home/u/proj"));
        }
        assert!(!same_workspace("/a/b", "/a/bc"));
        assert!(!same_workspace("", "/a"));
    }

    #[test]
    fn equivalent_paths_share_one_workspace_group() {
        let t = TempStore::new("group");
        let s = &t.store;
        let mut idx = StoreIndex::default();
        let first = s.ensure_workspace(&mut idx, r"C:\Users\hyeon\projects\ai-graph\");
        assert_eq!(first, normalize_workspace(r"C:\Users\hyeon\projects\ai-graph"));
        let again = s.ensure_workspace(&mut idx, r"C:\Users\hyeon\projects\ai-graph");
        assert_eq!(again, first, "the first registered spelling wins");
        if cfg!(windows) {
            let a = s.create_graph(&mut idx, r"c:\users\hyeon\projects\ai-graph\", "", &project(1, "")).unwrap();
            assert_eq!(a.workspace, first);
            assert_eq!(idx.workspaces.len(), 1);
            let groups = Store::grouped(&idx);
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].1.len(), 1);
        } else {
            assert_eq!(idx.workspaces.len(), 1);
        }
    }

    #[test]
    fn a_graph_opened_from_a_file_brings_no_open_question_and_no_agent_zero() {
        use crate::runtime::{Ask, AskOutcome, Party, RequestStatus};
        let t = TempStore::new("questions");
        let s = &t.store;
        let mut idx = StoreIndex::default();
        let mut p = project(2, "");
        let req = |id, from, to, parent, pending, ask: Option<Ask>| Request {
            id,
            from,
            to,
            parent,
            pending,
            open: true,
            ask,
            content: format!("요청 {id}"),
            ..Default::default()
        };
        let question = |default: Option<&str>| Ask {
            to_user: true,
            question: "어느 쪽?".into(),
            default: default.map(Into::into),
            ..Default::default()
        };
        p.requests = vec![
            // The user's request to agent 1, which asked the user twice (once with a default) and
            // once in a version that didn't say it was a question, and asked agent 2 for work.
            req(1, Party::User, 1, None, 3, None),
            req(2, Party::Node(1), 0, Some(1), 0, Some(question(None))),
            req(3, Party::Node(1), 0, Some(1), 0, Some(question(Some("A")))),
            req(4, Party::Node(1), 0, Some(1), 0, None),
            req(5, Party::Node(1), 2, Some(1), 0, None),
        ];
        let meta = s.create_graph(&mut idx, "", "opened", &p).unwrap();
        let opened = s.load_state(&meta.id).unwrap();
        let by_id = |id| opened.requests.iter().find(|r| r.id == id).unwrap();
        for id in [2, 3, 4] {
            assert!(!by_id(id).open, "{id}");
            assert_eq!(by_id(id).status, RequestStatus::Cancelled);
        }
        assert!(matches!(by_id(2).ask.as_ref().unwrap().outcome, Some(AskOutcome::Closed { .. })));
        assert!(by_id(1).open && by_id(5).open, "the rest opens paused as before");
        assert_eq!(by_id(1).pending, 1, "still waits for agent 2, not for the closed questions");
        // Agent 0 can't come in.
        let mut zero = project(1, "");
        zero.graph.nodes[0].id = 0;
        let err = s.create_graph(&mut idx, "", "zero", &zero).unwrap_err();
        assert_eq!(err.to_string(), "번호 0인 에이전트가 있어서 열 수 없어요");
    }

    #[test]
    fn graph_lifecycle_roundtrip() {
        let t = TempStore::new("life");
        let s = &t.store;
        let mut idx = s.load_index().unwrap();
        assert_eq!(idx, StoreIndex::default(), "missing index is empty");

        let ws_a = std::env::temp_dir().join("ws-a").display().to_string();
        let ws_b = std::env::temp_dir().join("ws-b").display().to_string();

        // Create with sessions, logs and requests.
        let mut p = project(2, "");
        let node = p.graph.nodes[0].id;
        p.graph.nodes[0].session_id = Some("sess-123".into());
        p.logs.insert(
            node,
            vec![LogEntry {
                time: "10:00".into(),
                ms: 0,
                kind: LogKind::Assistant,
                text: "안녕".into(),
                seq: 0,
                ..Default::default()
            }],
        );
        p.requests.push(Request { to: node, content: "do it".into(), ..Default::default() });
        let a = s.create_graph(&mut idx, &ws_a, "", &p).unwrap();
        assert_eq!(a.name, "그래프 1");
        assert_eq!(a.node_count, 2);
        assert!(s.graph_path(&a.id).is_file());
        let b = s.create_graph(&mut idx, &ws_a, "  ", &project(0, "")).unwrap();
        assert_eq!(b.name, "그래프 2", "default names are unique within the workspace");
        assert_ne!(a.id, b.id);
        let c = s.create_graph(&mut idx, &ws_b, "other", &project(1, "")).unwrap();
        let d = s.create_graph(&mut idx, &ws_b, "", &project(0, "")).unwrap();
        assert_eq!(d.name, "그래프 1", "numbering is per workspace");

        // Reload from disk: index and project both survive.
        let mut idx = s.load_index().unwrap();
        assert_eq!(idx.graphs.len(), 4);
        assert_eq!(idx.workspaces.len(), 2);
        let back = s.load_graph(&a.id).unwrap();
        assert_eq!(back.graph.nodes[0].session_id.as_deref(), Some("sess-123"));
        assert_eq!(back.logs[&node][0].text, "안녕");
        assert_eq!(back.requests[0].content, "do it");
        assert_eq!(back.graph.workspace, normalize_workspace(&ws_a), "an empty project workspace is filled in");

        // Save an update.
        let mut upd = back.clone();
        upd.graph.add_agent(Runtime::CodexCli, 0., 0.);
        idx.graph_mut(&a.id).unwrap().updated_at_ms = 0;
        save_graph(s, &mut idx, &a.id, &upd).unwrap();
        let meta = s.load_index().unwrap().graph(&a.id).cloned().unwrap();
        assert_eq!(meta.node_count, 3);
        assert!(meta.updated_at_ms > 0);
        assert_eq!(s.load_graph(&a.id).unwrap().graph.nodes.len(), 3);
        assert!(save_graph(s, &mut idx, "nope", &upd).is_err());

        // Rename.
        s.rename_graph(&mut idx, &a.id, "  메인  ").unwrap();
        assert_eq!(s.load_index().unwrap().graph(&a.id).unwrap().name, "메인");
        assert!(s.rename_graph(&mut idx, &a.id, " ").is_err());

        // Move to another workspace: index and file both follow, and a later save keeps it there.
        let ws_c = std::env::temp_dir().join("ws-c").display().to_string();
        s.move_graph_workspace(&mut idx, &a.id, &format!("{ws_c}/")).unwrap();
        let idx2 = s.load_index().unwrap();
        assert!(same_workspace(&idx2.graph(&a.id).unwrap().workspace, &ws_c));
        assert!(idx2.workspace(&ws_c).is_some());
        let moved = s.load_graph(&a.id).unwrap();
        assert!(same_workspace(&moved.graph.workspace, &ws_c));
        save_graph(s, &mut idx, &a.id, &moved).unwrap();
        assert!(same_workspace(&idx.graph(&a.id).unwrap().workspace, &ws_c));

        // save_graph follows a workspace changed inside the project.
        let mut re = s.load_graph(&c.id).unwrap();
        re.graph.workspace = ws_a.clone();
        save_graph(s, &mut idx, &c.id, &re).unwrap();
        assert!(same_workspace(&idx.graph(&c.id).unwrap().workspace, &ws_a));

        // Delete with active fallback: same workspace first, then any graph, then none.
        // Now: ws_a = {b, c}, ws_b = {d}, ws_c = {a}.
        idx.graph_mut(&b.id).unwrap().updated_at_ms = 1;
        idx.graph_mut(&c.id).unwrap().updated_at_ms = 2;
        s.set_active(&mut idx, Some(b.id.clone())).unwrap();
        s.delete_graph(&mut idx, &b.id).unwrap();
        assert!(!s.graph_path(&b.id).exists());
        assert!(s.load_graph(&b.id).is_err());
        assert_eq!(idx.active_graph.as_deref(), Some(c.id.as_str()), "same workspace first");
        s.delete_graph(&mut idx, &c.id).unwrap();
        assert_eq!(idx.active_graph, idx.graphs.first().map(|g| g.id.clone()), "then the first graph");
        assert!(idx.active_graph.is_some());
        s.delete_graph(&mut idx, &a.id).unwrap();
        s.delete_graph(&mut idx, &d.id).unwrap();
        assert_eq!(idx.active_graph, None, "then none");
        assert!(s.delete_graph(&mut idx, &d.id).is_err(), "already gone");
        assert_eq!(s.load_index().unwrap().graphs.len(), 0);
        assert!(s.set_active(&mut idx, Some("missing".into())).is_err());
        s.set_active(&mut idx, None).unwrap();
    }

    #[test]
    fn deleting_an_inactive_graph_keeps_the_active_one() {
        let t = TempStore::new("inactive");
        let s = &t.store;
        let mut idx = StoreIndex::default();
        let a = s.create_graph(&mut idx, "/w", "a", &project(0, "")).unwrap();
        let b = s.create_graph(&mut idx, "/w", "b", &project(0, "")).unwrap();
        s.set_active(&mut idx, Some(a.id.clone())).unwrap();
        s.delete_graph(&mut idx, &b.id).unwrap();
        assert_eq!(s.load_index().unwrap().active_graph.as_deref(), Some(a.id.as_str()));
    }

    #[test]
    fn workspace_collapse_and_removal() {
        let t = TempStore::new("ws");
        let s = &t.store;
        let mut idx = StoreIndex::default();
        let full = s.ensure_workspace(&mut idx, "/full");
        let empty = s.ensure_workspace(&mut idx, "/empty/");
        s.create_graph(&mut idx, &full, "", &project(0, "")).unwrap();

        s.toggle_workspace_collapsed(&mut idx, "/full/").unwrap();
        assert!(s.load_index().unwrap().workspace("/full").unwrap().collapsed);
        s.toggle_workspace_collapsed(&mut idx, &full).unwrap();
        assert!(!s.load_index().unwrap().workspace("/full").unwrap().collapsed);
        assert!(s.toggle_workspace_collapsed(&mut idx, "/nowhere").is_err());

        assert!(s.remove_workspace(&mut idx, &full).is_err(), "still has a graph");
        assert!(idx.workspace(&full).is_some());
        s.remove_workspace(&mut idx, &empty).unwrap();
        assert!(s.load_index().unwrap().workspace(&empty).is_none());
        assert_eq!(s.load_index().unwrap().workspaces.len(), 1);
    }

    #[test]
    fn grouped_sorts_by_recency_within_each_workspace() {
        let t = TempStore::new("grouped");
        let s = &t.store;
        let mut idx = StoreIndex::default();
        let mut ids = Vec::new();
        for (ws, name) in [("/one", "old"), ("/two", "x"), ("/one", "new"), ("/one", "mid"), ("/two", "y")] {
            ids.push(s.create_graph(&mut idx, ws, name, &project(0, "")).unwrap().id);
        }
        for (id, t) in ids.iter().zip([10, 50, 30, 20, 40]) {
            idx.graph_mut(id).unwrap().updated_at_ms = t;
        }
        s.ensure_workspace(&mut idx, "/three");
        let groups = Store::grouped(&idx);
        let view: Vec<(&str, Vec<&str>)> =
            groups.iter().map(|(w, gs)| (w.path.as_str(), gs.iter().map(|g| g.name.as_str()).collect())).collect();
        let (one, two, three) =
            (normalize_workspace("/one"), normalize_workspace("/two"), normalize_workspace("/three"));
        assert_eq!(
            view,
            vec![(one.as_str(), vec!["new", "mid", "old"]), (two.as_str(), vec!["x", "y"]), (three.as_str(), vec![])]
        );
    }

    fn corrupt_backups(s: &Store) -> usize {
        std::fs::read_dir(s.root())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("index.json.corrupt-"))
            .count()
    }

    #[test]
    fn corrupt_index_without_graphs_is_backed_up_and_reset() {
        let t = TempStore::new("corrupt");
        let s = &t.store;
        std::fs::create_dir_all(s.root()).unwrap();
        std::fs::write(s.root().join("index.json"), b"{ not json").unwrap();
        assert_eq!(s.load_index().unwrap(), StoreIndex::default());
        assert_eq!(corrupt_backups(s), 1);
        assert!(!s.root().join("index.json").exists());
    }

    /// Two graphs in two workspaces plus junk files that recovery must skip.
    fn seed_graphs(s: &Store) -> (GraphMeta, GraphMeta) {
        let mut idx = StoreIndex::default();
        let a = s.create_graph(&mut idx, "/rec/a", "first", &project(2, "")).unwrap();
        let b = s.create_graph(&mut idx, "/rec/b/", "second", &project(1, "")).unwrap();
        let dir = s.root().join("graphs");
        std::fs::write(dir.join("broken.json"), b"{ nope").unwrap();
        std::fs::write(dir.join("not-a-graph.txt"), b"x").unwrap();
        std::fs::write(dir.join("bad id.json"), serde_json::to_vec(&project(0, "/rec/c")).unwrap()).unwrap();
        (a, b)
    }

    fn assert_recovered(idx: &StoreIndex, a: &GraphMeta, b: &GraphMeta) {
        assert_eq!(idx.graphs.len(), 2, "only the two valid graph files come back: {idx:?}");
        for m in [a, b] {
            let r = idx.graph(&m.id).expect("graph recovered");
            assert!(same_workspace(&r.workspace, &m.workspace));
            assert_eq!(r.node_count, m.node_count);
            assert!(r.name.starts_with("복구된 그래프 "));
            assert!(r.updated_at_ms > 0);
        }
        assert_eq!(idx.workspaces.len(), 2);
        assert!(idx.active_graph.as_deref().is_some_and(|id| idx.graph(id).is_some()));
        assert_eq!(Store::grouped(idx).iter().map(|(_, gs)| gs.len()).sum::<usize>(), 2);
    }

    #[test]
    fn missing_index_is_rebuilt_from_graph_files() {
        let t = TempStore::new("missing");
        let s = &t.store;
        let (a, b) = seed_graphs(s);
        std::fs::remove_file(s.root().join("index.json")).unwrap();
        let idx = s.load_index().unwrap();
        assert_recovered(&idx, &a, &b);
        assert_eq!(corrupt_backups(s), 0);
        // The recovered index is usable as-is.
        let mut idx = idx;
        s.rename_graph(&mut idx, &a.id, "first again").unwrap();
        assert_eq!(s.load_index().unwrap().graph(&a.id).unwrap().name, "first again");
    }

    #[test]
    fn corrupt_index_is_backed_up_and_rebuilt_from_graph_files() {
        let t = TempStore::new("corrupt-rec");
        let s = &t.store;
        let (a, b) = seed_graphs(s);
        std::fs::write(s.root().join("index.json"), b"\0garbage").unwrap();
        let idx = s.load_index().unwrap();
        assert_recovered(&idx, &a, &b);
        assert_eq!(corrupt_backups(s), 1);
        assert!(s.root().join("graphs").join("broken.json").exists(), "unparsable graph files are left alone");
    }

    #[test]
    fn unreadable_index_is_an_error_not_an_empty_index() {
        let t = TempStore::new("unreadable");
        let s = &t.store;
        // A directory where index.json should be: reading fails with something other than NotFound.
        std::fs::create_dir_all(s.root().join("index.json")).unwrap();
        assert!(s.load_index().is_err());
        assert!(s.root().join("index.json").is_dir(), "left untouched");
        assert_eq!(corrupt_backups(s), 0);
    }

    #[test]
    fn failed_replace_keeps_the_target_and_cleans_up() {
        let t = TempStore::new("replace");
        // A non-empty directory can't be replaced by a file nor removed with remove_file.
        let target = t.store.root().join("busy.json");
        std::fs::create_dir_all(target.join("inner")).unwrap();
        assert!(write_atomic(&target, b"new").is_err());
        assert!(target.join("inner").is_dir(), "target untouched");
        let leftovers = std::fs::read_dir(t.store.root())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "target was not removed, so the temp file is cleaned up");
    }

    #[test]
    fn load_index_repairs_inconsistencies() {
        let t = TempStore::new("repair");
        let s = &t.store;
        let raw = StoreIndex {
            workspaces: vec![
                WorkspaceGroup { path: "/a/".into(), collapsed: true },
                WorkspaceGroup { path: "/a".into(), collapsed: false },
            ],
            graphs: vec![
                GraphMeta { id: "g1".into(), name: "x".into(), workspace: "/b/".into(), ..Default::default() },
                GraphMeta { id: "g1".into(), name: "dup".into(), workspace: "/a".into(), ..Default::default() },
                GraphMeta { id: "../evil".into(), name: "bad".into(), ..Default::default() },
            ],
            active_graph: Some("gone".into()),
        };
        s.save_index(&raw).unwrap();
        let idx = s.load_index().unwrap();
        assert_eq!(
            idx.workspaces,
            vec![
                WorkspaceGroup { path: normalize_workspace("/a"), collapsed: true },
                WorkspaceGroup { path: normalize_workspace("/b"), collapsed: false },
            ]
        );
        assert_eq!(idx.graphs.len(), 1);
        assert_eq!(idx.graphs[0].workspace, normalize_workspace("/b"));
        assert_eq!(idx.active_graph.as_deref(), Some("g1"));
        assert!(s.load_graph("../evil").is_err());
    }

    /// The mobile spec's 2a.4: private from the first moment, and never through something already there.
    #[cfg(unix)]
    #[test]
    fn a_private_file_is_private_while_it_is_a_temp_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let t = TempStore::new("private");
        let dir = t.store.root();
        std::fs::create_dir_all(dir).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let (tmp, file) = open_temp(dir, "p.json", true);
        file.unwrap();
        assert_eq!(mode(&tmp), 0o600, "before a byte is written");

        // Links where the next temp files go, to a file that isn't ours to write.
        let other = dir.join("other");
        std::fs::write(&other, b"keep").unwrap();
        let next = TMP_SEQ.load(Ordering::Relaxed);
        for seq in next..next + 200 {
            let link = dir.join(format!("p.json.{}-{seq}.tmp", std::process::id()));
            std::os::unix::fs::symlink(&other, link).unwrap();
        }
        let path = dir.join("p.json");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic_private(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(!path.is_symlink());
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read(&other).unwrap(), b"keep");
    }

    #[test]
    fn atomic_write_replaces_existing_files_and_leaves_no_temp() {
        let t = TempStore::new("atomic");
        let path = t.store.root().join("sub").join("f.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let leftovers = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    #[test]
    fn opening_a_workspace_imports_its_graph_files() {
        let base = std::env::temp_dir().join(format!("aig-ws-{}-{}", std::process::id(), now_ms()));
        let ws = base.join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_s = ws.display().to_string();

        // Machine A saves a graph into the workspace.
        let mut g = crate::model::Graph { workspace: ws_s.clone(), ..Default::default() };
        let id = g.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        g.node_mut(id).unwrap().session_id = Some("secret-session".into());
        let file = workspace_file_for("gshared1", "팀", &g);
        assert!(write_workspace_file(&ws_s, &file).unwrap());
        assert!(!write_workspace_file(&ws_s, &file).unwrap(), "unchanged content is not rewritten");

        // Machine B (an empty store) opens the folder.
        let store = Store::in_dir(base.join("store"));
        let mut index = StoreIndex::default();
        let active = store.open_workspace(&mut index, &ws_s).unwrap();
        assert_eq!(active, "gshared1");
        assert_eq!(index.graph("gshared1").unwrap().name, "팀");
        let loaded = store.load_graph("gshared1").unwrap();
        assert_eq!(loaded.graph.nodes.len(), 1);
        assert_eq!(loaded.graph.nodes[0].session_id, None);

        // Opening again doesn't duplicate; a folder without graphs gets a fresh one.
        store.open_workspace(&mut index, &ws_s).unwrap();
        assert_eq!(index.graphs.len(), 1);
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let fresh = store.open_workspace(&mut index, &empty.display().to_string()).unwrap();
        assert_ne!(fresh, "gshared1");
        assert_eq!(index.graphs.len(), 2);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn deleted_graphs_stay_deleted_and_names_stay_unique_per_folder() {
        let base = std::env::temp_dir().join(format!("aig-ws-del-{}-{}", std::process::id(), now_ms()));
        let ws = base.join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_s = ws.display().to_string();
        let store = Store::in_dir(base.join("store"));
        let mut index = StoreIndex::default();
        let project = Project {
            graph: crate::model::Graph { workspace: ws_s.clone(), ..Default::default() },
            ..Default::default()
        };

        // A deleted graph's workspace copy goes too, so reopening the folder doesn't revive it.
        let a = store.create_graph(&mut index, &ws_s, "", &project).unwrap();
        assert!(write_workspace_file(&ws_s, &workspace_file_for(&a.id, &a.name, &project.graph)).unwrap());
        store.delete_graph(&mut index, &a.id).unwrap();
        store.open_workspace(&mut index, &ws_s).unwrap();
        assert!(index.graph(&a.id).is_none());

        // Explicit names, imports and renames never repeat a name within one folder.
        let t1 = store.create_graph(&mut index, &ws_s, "리뷰 팀", &project).unwrap();
        let t2 = store.create_graph(&mut index, &ws_s, "리뷰 팀", &project).unwrap();
        assert_eq!((t1.name.as_str(), t2.name.as_str()), ("리뷰 팀", "리뷰 팀 2"));
        assert!(store.rename_graph(&mut index, &t2.id, "리뷰 팀").is_err());
        store.rename_graph(&mut index, &t1.id, "리뷰 팀").unwrap();
        assert!(write_workspace_file(&ws_s, &workspace_file_for("gimported1", "리뷰 팀", &project.graph)).unwrap());
        store.open_workspace(&mut index, &ws_s).unwrap();
        assert_eq!(index.graph("gimported1").unwrap().name, "리뷰 팀 3");
        std::fs::remove_dir_all(&base).ok();
    }
}
