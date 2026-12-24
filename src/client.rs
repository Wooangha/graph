//! The desktop app's side of the backend: find the always-on daemon for this store (starting it
//! if it isn't running), and store operations over its HTTP API. The same client works for a
//! remote PC's backend reached through an SSH tunnel.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::daemon::{DaemonInfo, read_info};
use crate::model::Project;
use crate::remote::{RemoteApiError, RemoteClient};
use crate::store::{GraphMeta, Store, StoreIndex};

/// A child directory returned by the backend's filesystem browser.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub has_ai_graph: bool,
}

/// A resolved backend directory and its visible child directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirListing {
    pub path: String,
    pub parent: Option<String>,
    pub dirs: Vec<DirEntry>,
}

/// What this backend can do beyond its protocol version, by name (`/api/ping`'s `features`).
pub const FEATURES: &[&str] = &["steer", "attach_files"];

/// Said for a backend without the phone link.
pub const PHONE_TOO_OLD: &str = "백엔드를 업데이트하면 쓸 수 있어요";

/// A connection to a backend.
#[derive(Clone, Debug)]
pub struct Backend {
    pub client: RemoteClient,
    /// `None` for this PC's own daemon; otherwise a label like `user@host` for a remote one.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub remote_label: Option<String>,
    pub info: DaemonInfo,
    /// The [`FEATURES`] it told when the app connected; none from an older backend.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub features: Vec<String>,
}

/// The features in a `/api/ping` answer.
fn features(ping: &Value) -> Vec<String> {
    serde_json::from_value(ping["features"].clone()).unwrap_or_default()
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))] // Desktop operations; CLI bootstrap uses the connection fields.
impl Backend {
    /// This PC's phone link (docs/mobile-spec.md 4.7). `card`: the card is on screen, so Tailscale is
    /// worth reading often. `again`: read it first, which can take ten seconds.
    pub fn phone_status(&self, card: bool, again: bool) -> Result<crate::phone::PhoneStatus> {
        self.phone_call("GET", &format!("/api/phone?card={}&again={}", u8::from(card), u8::from(again)), None)
    }

    pub fn phone_enable(&self, on: bool) -> Result<crate::phone::PhoneStatus> {
        self.phone_call("PUT", "/api/phone", Some(&json!({ "enabled": on })))
    }

    /// Has it write what it couldn't, without turning anything on or off.
    pub fn phone_save_again(&self) -> Result<crate::phone::PhoneStatus> {
        self.phone_call("PUT", "/api/phone", Some(&json!({})))
    }

    /// A new code, in place of the one before. Can take ten seconds.
    pub fn phone_code(&self) -> Result<crate::phone::NewCode> {
        self.phone_call("POST", "/api/phone/code", None)
    }

    pub fn phone_drop_code(&self) -> Result<crate::phone::PhoneStatus> {
        self.phone_call("DELETE", "/api/phone/code", None)
    }

    pub fn phone_disconnect(&self, device: &str) -> Result<crate::phone::PhoneStatus> {
        self.phone_call("DELETE", &format!("/api/phone/device/{}", encode_query_component(device)), None)
    }

    /// Its errors are what the card shows: the backend's own words where it refused, and never what
    /// was answered, as that can have a code in it.
    fn phone_call<T: serde::de::DeserializeOwned>(&self, method: &str, path: &str, body: Option<&Value>) -> Result<T> {
        let client = self.client.clone().with_timeout(Duration::from_secs(25));
        let answer = client.call(method, path, body).map_err(|e| match e.downcast_ref::<RemoteApiError>() {
            Some(e) if e.status == 404 => anyhow!(PHONE_TOO_OLD),
            Some(e) if matches!(e.status, 409 | 500) => anyhow!(e.message.clone()),
            _ => anyhow!("백엔드에 닿지 못했어요. 다시 시도해 주세요"),
        })?;
        serde_json::from_value(answer).map_err(|_| anyhow!("백엔드의 답을 읽지 못했어요. 다시 시도해 주세요"))
    }

    /// Whether the backend passes the user's words on to a running turn (`지금 전하기`).
    pub fn can_steer(&self) -> bool {
        self.features.iter().any(|f| f == "steer")
    }

    /// Whether the backend takes any file (`POST /api/attachments/file`), not only pictures.
    pub fn can_attach_files(&self) -> bool {
        self.features.iter().any(|f| f == "attach_files")
    }

    pub fn store(&self) -> StoreClient {
        StoreClient { client: self.client.clone() }
    }

    /// Asks the backend to save everything and exit (agents' work is kept for a resume).
    pub fn shutdown(&self) -> Result<()> {
        self.client.call("POST", "/api/shutdown", Some(&json!({}))).map(drop)
    }

    /// For a window that shows it: the backend keeps the Claude limits in it fresh meanwhile.
    pub fn graphs_status(&self) -> Result<Value> {
        self.client.call("GET", "/api/graphs?watching=1", None)
    }

    /// Every graph's questions and recent replies; `None` from a backend older than the inbox.
    #[allow(dead_code)] // For the inbox screen (ask-user spec 4.2, 4.5).
    pub fn inbox(&self) -> Result<Option<crate::inbox::InboxResponse>> {
        decode_unless_missing(self.client.call("GET", "/api/inbox", None))
    }

    /// A request with its whole reply; `None` once it is pruned, or from an older backend.
    #[allow(dead_code)] // For the inbox screen (ask-user spec 4.2, 4.5).
    pub fn request_text(&self, graph: &str, id: u64) -> Result<Option<crate::inbox::RequestText>> {
        let path = format!("/api/g/{}/request/{id}", encode_query_component(graph));
        decode_unless_missing(self.client.call("GET", &path, None))
    }

    /// Answers question `id` of `graph` (ask-user spec 3). Says whether the graph is paused: the
    /// answer then waits until it goes on (4.3).
    pub fn answer_question(&self, graph: &str, id: u64, answer: &crate::runtime::UserAnswer) -> Result<bool> {
        let path = format!("/api/g/{}/question/{id}/answer", encode_query_component(graph));
        let v = self.client.call("POST", &path, Some(&serde_json::to_value(answer)?))?;
        Ok(v["paused"].as_bool().unwrap_or(false))
    }

    /// A new request to agent `node` of `graph`, never an answer to its questions (4.6: `바꾸기`,
    /// `새 메시지로 보내기`). Answers the request's id.
    pub fn new_request(&self, graph: &str, node: u64, content: &str) -> Result<u64> {
        let path = format!("/api/g/{}/node/{node}/message", encode_query_component(graph));
        let v = self.client.call("POST", &path, Some(&json!({ "content": content, "new_request": true })))?;
        Ok(v["request_id"].as_u64().unwrap_or(0))
    }

    /// Lists directories on this backend; an omitted or empty path uses its home directory.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn list_dir(&self, path: Option<&str>, include_hidden: bool) -> Result<DirListing> {
        let mut params = Vec::new();
        if let Some(path) = path.filter(|p| !p.is_empty()) {
            params.push(format!("path={}", encode_query_component(path)));
        }
        if include_hidden {
            params.push("hidden=1".to_string());
        }
        let endpoint =
            if params.is_empty() { "/api/fs/list".to_string() } else { format!("/api/fs/list?{}", params.join("&")) };
        Ok(serde_json::from_value(self.client.call("GET", &endpoint, None)?)?)
    }

    /// Creates `name` inside `parent` on this backend and answers the new folder's path.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn make_dir(&self, parent: &str, name: &str) -> Result<String> {
        let v = self.client.call("POST", "/api/fs/mkdir", Some(&json!({ "parent": parent, "name": name })))?;
        v["path"].as_str().map(str::to_string).context("the backend did not answer the new folder's path")
    }

    /// Creates an absolute path (and any missing parents) on this backend; answers the resolved path.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn make_dir_all(&self, path: &str) -> Result<String> {
        let v = self.client.call("POST", "/api/fs/mkdir", Some(&json!({ "path": path })))?;
        v["path"].as_str().map(str::to_string).context("the backend did not answer the new folder's path")
    }

    #[allow(dead_code)] // Used by the phase-S runtime picker.
    pub fn health(&self) -> Result<crate::runtime::health::HealthReport> {
        Ok(serde_json::from_value(self.client.call("GET", "/api/health", None)?)?)
    }

    pub fn models(&self) -> Result<crate::model::ModelCatalog> {
        decode_model_catalog(self.client.call("GET", "/api/models", None))
    }

    /// Asks the backend to check its CLIs again (after an install or a login).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn refresh_health(&self) -> Result<crate::runtime::health::HealthReport> {
        Ok(serde_json::from_value(self.client.call("POST", "/api/health/refresh", Some(&json!({})))?)?)
    }

    /// The same, at once: something is known to have changed.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn refresh_health_now(&self) -> Result<crate::runtime::health::HealthReport> {
        let body = json!({ "force": true });
        Ok(serde_json::from_value(self.client.call("POST", "/api/health/refresh", Some(&body))?)?)
    }

    /// Starts (`install`, `update`) or gives up (`cancel`) a job for one of the backend's CLIs.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn cli_job(&self, runtime: crate::model::Runtime, op: &str) -> Result<crate::runtime::health::HealthReport> {
        let path = format!("/api/runtime/{}/{op}", crate::runtime::health::program(runtime));
        Ok(serde_json::from_value(self.client.call("POST", &path, Some(&json!({})))?)?)
    }

    pub fn settings(&self) -> Result<crate::daemon::Settings> {
        Ok(serde_json::from_value(self.client.call("GET", "/api/settings", None)?)?)
    }

    pub fn set_settings(&self, s: &crate::daemon::Settings) -> Result<()> {
        self.client.call("PUT", "/api/settings", Some(&serde_json::to_value(s)?)).map(drop)
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn daemon_log(&self, lines: usize) -> Result<String> {
        let v = self.client.call("GET", &format!("/api/daemon/log?lines={}", lines.clamp(1, 500)), None)?;
        Ok(v["lines"].as_str().unwrap_or_default().to_string())
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn upload_attachment(&self, ext: &str, bytes: &[u8]) -> Result<PathBuf> {
        if bytes.is_empty() || bytes.len() > 3 * 1024 * 1024 {
            bail!("첨부 이미지 크기가 허용 범위(최대 3 MiB)를 벗어났어요");
        }
        let encoded = crate::remote::encode_base64(bytes);
        let v = self.client.clone().with_timeout(Duration::from_secs(15)).call(
            "POST",
            "/api/attachments",
            Some(&json!({ "ext": ext, "data_base64": encoded })),
        )?;
        let path = v["path"].as_str().ok_or_else(|| anyhow!("no attachment path returned"))?;
        Ok(PathBuf::from(path))
    }

    /// Copies a file to the backend's attachments folder (`POST /api/attachments/file`); returns
    /// where it is there. Time: 15 s and 2 s more per MB.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn upload_file(&self, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        if bytes.len() as u64 > crate::attachments::MAX_FILE_BYTES {
            bail!("20MB를 넘어요");
        }
        let secs = 15 + 2 * (bytes.len() as u64).div_ceil(1024 * 1024);
        let endpoint = format!("/api/attachments/file?name={}", encode_query_component(name));
        let (code, body) = self
            .client
            .clone()
            .with_timeout(Duration::from_secs(secs))
            .request_bytes("POST", &endpoint, "application/octet-stream", bytes)
            .map_err(cut_connection)?;
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if !(200..300).contains(&code) {
            let msg = v["error"].as_str().map(String::from).unwrap_or_else(|| format!("HTTP {code}"));
            bail!("{msg}");
        }
        let path = v["path"].as_str().ok_or_else(|| anyhow!("no attachment path returned"))?;
        Ok(PathBuf::from(path))
    }

    /// Fetches raw bytes of a file inside the remote backend's attachments or registered workspaces.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn fetch_file(&self, path: &str) -> Result<Vec<u8>> {
        let endpoint = format!("/api/attachments/raw?path={}", encode_query_component(path));
        let (code, bytes) =
            self.client.clone().with_timeout(Duration::from_secs(15)).request_raw_bytes("GET", &endpoint, None)?;
        if !(200..300).contains(&code) {
            let text = String::from_utf8_lossy(&bytes);
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"].as_str().map(String::from))
                .unwrap_or_else(|| format!("HTTP {code}"));
            bail!("원격 파일을 읽지 못했어요 ({code}): {msg}");
        }
        Ok(bytes)
    }
}

/// An upload whose connection broke reads `연결이 끊겼어요`, not the HTTP parser's words.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn cut_connection(e: anyhow::Error) -> anyhow::Error {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    let io_cut = e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| matches!(io.kind(), BrokenPipe | ConnectionAborted | ConnectionReset | UnexpectedEof))
    });
    let parse_cut = e.chain().any(|c| c.to_string().contains("malformed HTTP response"));
    if io_cut || parse_cut { anyhow!("연결이 끊겼어요") } else { e }
}

fn decode_model_catalog(response: Result<Value>) -> Result<crate::model::ModelCatalog> {
    Ok(serde_json::from_value(response?)?)
}

/// An answer, or `None` when the backend says 404 (not there, or a backend that has no such route).
#[allow(dead_code)] // For the inbox screen (ask-user spec 4.2, 4.5).
fn decode_unless_missing<T: serde::de::DeserializeOwned>(response: Result<Value>) -> Result<Option<T>> {
    match response {
        Ok(v) => Ok(Some(serde_json::from_value(v)?)),
        Err(e) if e.downcast_ref::<crate::remote::RemoteApiError>().is_some_and(|e| e.status == 404) => Ok(None),
        Err(e) => Err(e),
    }
}

fn encode_query_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[(byte >> 4) as usize]));
            encoded.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

/// The daemon's `/api/ping` answer, if it is the process `info` names.
pub fn ping(info: &DaemonInfo) -> Result<Value> {
    let c = RemoteClient::new(info.port, info.token.clone()).with_timeout(Duration::from_secs(2));
    let v = c.call("GET", "/api/ping", None)?;
    if v["pid"].as_u64().is_some_and(|p| p as u32 != info.pid) {
        bail!("another process answers on port {}", info.port);
    }
    Ok(v)
}

/// Connects to this store's daemon, starting one if none answers. The daemon outlives the app.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn connect_local() -> Result<Backend> {
    let info = ensure_local_daemon()?;
    if info.version != build_id() {
        eprintln!(
            "백엔드는 이전 빌드 그대로예요: 에이전트가 일하는 중이라 바꾸지 않았어요. 일이 끝난 뒤 앱을 다시 켜면 바뀌어요."
        );
    }
    Ok(attach_daemon(info))
}

/// The connection to this PC's running daemon, with what it says it can do.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn attach_daemon(info: DaemonInfo) -> Backend {
    let features = ping(&info).map(|v| features(&v)).unwrap_or_default();
    local_backend(info, features)
}

/// Finds this store's daemon, starting it when necessary, without opening a desktop window.
pub fn ensure_local_daemon() -> Result<DaemonInfo> {
    let root = Store::open_default().root().to_path_buf();
    if let Some(info) = read_info(&root)
        && ping(&info).is_ok()
    {
        // A backend from an older build is replaced, but only while it has nothing to do.
        if info.version == build_id() || !replace_idle_backend(&info) {
            return Ok(info);
        }
    }
    spawn_daemon(&root)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(info) = read_info(&root)
            && ping(&info).is_ok()
        {
            return Ok(info);
        }
        if Instant::now() > deadline {
            let log = std::fs::read_to_string(crate::daemon_log::path(&root)).unwrap_or_default();
            let tail: String =
                log.lines().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            bail!("백엔드가 20초 안에 응답하지 않았어요.\n{tail}");
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Identifies this build: the exe's size and modified time (the daemon copy carries them in its name).
pub fn build_id() -> String {
    let Ok(me) = std::env::current_exe() else { return String::new() };
    if let Some(rest) = me.file_stem().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("ai-graph-daemon-")) {
        return rest.to_string();
    }
    let Ok(meta) = std::fs::metadata(&me) else { return String::new() };
    let stamp =
        meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    format!("{}-{stamp}", meta.len())
}

/// Stops an outdated backend when no agent is working and nothing is queued or open (or, as the
/// backend tells, its graphs only wait for usage limits to reset). Returns true once it is gone.
fn replace_idle_backend(info: &DaemonInfo) -> bool {
    let c = RemoteClient::new(info.port, info.token.clone()).with_timeout(Duration::from_secs(5));
    let Ok(v) = c.call("GET", "/api/graphs", None) else { return false };
    let Some(stop) = replacing_shutdown(&v) else { return false };
    if c.call("POST", "/api/shutdown", Some(&stop)).is_err() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if ping(info).is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    false
}

/// The `POST /api/shutdown` body that replaces a backend whose `/api/graphs` answer is `graphs`,
/// or `None` while it is busy. See [`backend_replaceable`].
fn replacing_shutdown(graphs: &Value) -> Option<Value> {
    let none = serde_json::Map::new();
    let status = graphs["status"].as_object().unwrap_or(&none);
    let sends_blocks = graphs.get("blocks").is_some();
    backend_replaceable(status.values(), sends_blocks).then(|| {
        if tells_replaceable(status.values(), sends_blocks) { json!({ "if_replaceable": true }) } else { json!({}) }
    })
}

/// Whether the backend tells `replaceable` itself: it sends `blocks`, or a graph has the field.
fn tells_replaceable<'a>(mut statuses: impl Iterator<Item = &'a Value>, sends_blocks: bool) -> bool {
    sends_blocks || statuses.any(|s| s.get("replaceable").is_some())
}

/// Whether this PC's backend may be replaced now (the rule an outdated backend is replaced by, and
/// the 2.3 line's `앱 다시 시작` button in docs/app-update-spec.md). `statuses` are the graphs of its
/// `/api/graphs` `status` (the screen: this PC's machine's `status` values); `sends_blocks` whether
/// that answer had `blocks`. A backend that tells `replaceable` is trusted with it (and checks it
/// again as it stops); an older one only when nothing runs, waits, is open or queued, and nothing
/// is paused.
pub fn backend_replaceable<'a, I>(statuses: I, sends_blocks: bool) -> bool
where
    I: IntoIterator<Item = &'a Value>,
    I::IntoIter: Clone,
{
    let statuses = statuses.into_iter();
    if tells_replaceable(statuses.clone(), sends_blocks) {
        return statuses.into_iter().all(|s| s["replaceable"] == true);
    }
    !statuses.into_iter().any(|s| {
        ["running", "waiting", "open_requests", "queued"].iter().any(|k| s[*k].as_u64().unwrap_or(0) > 0)
            || s["paused"].as_bool() == Some(true)
    })
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn local_backend(info: DaemonInfo, features: Vec<String>) -> Backend {
    Backend { client: RemoteClient::new(info.port, info.token.clone()), remote_label: None, info, features }
}

/// A backend on another PC, reached through a tunnel to `local_port`.
pub fn connect_remote(local_port: u16, token: String, label: String) -> Result<Backend> {
    let client = RemoteClient::new(local_port, token.clone());
    let v = client.call("GET", "/api/ping", None).context("원격 백엔드에 연결하지 못했어요")?;
    let info = DaemonInfo {
        pid: v["pid"].as_u64().unwrap_or(0) as u32,
        addr: format!("127.0.0.1:{local_port}"),
        port: local_port,
        token,
        started_ms: v["started_ms"].as_i64().unwrap_or(0),
        version: v["build_id"].as_str().unwrap_or_default().to_string(),
        app_version: v["app_version"].as_str().unwrap_or_default().to_string(),
        proto: v["proto"].as_u64().and_then(|p| p.try_into().ok()).unwrap_or(0),
    };
    Ok(Backend { client, remote_label: Some(label), info, features: features(&v) })
}

/// Starts `ai-graph daemon` fully detached (no console, survives the app). It runs from a copy of
/// this executable under the store so rebuilding the app never fights a locked file.
fn spawn_daemon(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root).ok();
    let exe = daemon_exe(root)?;
    crate::daemon_log::rotate(root);
    let log = std::fs::File::create(crate::daemon_log::path(root)).context("creating daemon.log")?;
    let mut cmd = Command::new(&exe);
    cmd.arg("daemon").current_dir(root).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log.try_clone()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        // Started over SSH the PATH is bare: give the daemon (and its CLIs) the login shell's.
        if let Some(path) = crate::machines::login_path::login_path() {
            cmd.env("PATH", path);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(_) => return Ok(()),
            Err(error) => {
                use std::io::Write as _;
                let _ = writeln!(
                    &log,
                    "warning: could not start daemon with job breakaway; retrying without CREATE_BREAKAWAY_FROM_JOB: {error}"
                );
            }
        }
        // Some job objects forbid breakaway.
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().with_context(|| format!("starting {}", exe.display()))?;
    Ok(())
}

/// `<root>/daemon-bin/ai-graph-daemon-<size>-<mtime>.exe`, copied from the current executable.
/// Apart from `<root>/bin`, which holds the installed `ai-graph` on Linux and macOS.
fn daemon_exe(root: &Path) -> Result<PathBuf> {
    let me = std::env::current_exe()?;
    let meta = std::fs::metadata(&me)?;
    let stamp =
        meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let ext = me.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let dir = root.join("daemon-bin");
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(format!("ai-graph-daemon-{}-{stamp}{ext}", meta.len()));
    if !target.exists() {
        let tmp = dir.join(format!("copy-{}.tmp", std::process::id()));
        std::fs::copy(&me, &tmp).context("copying the app for the backend")?;
        #[cfg(target_os = "macos")]
        drop_quarantine(&tmp);
        std::fs::rename(&tmp, &target).or_else(|e| if target.exists() { Ok(()) } else { Err(e) })?;
        remove_old_copies(&dir, &target);
        // Copies made before they had their own folder.
        remove_old_copies(&root.join("bin"), &target);
    }
    Ok(target)
}

/// A copy of a downloaded app is marked as downloaded too, and macOS may then refuse to start it
/// from here. The user has already allowed the app it was made from, which is running.
#[cfg(target_os = "macos")]
fn drop_quarantine(file: &Path) {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(file.as_os_str().as_bytes()) else { return };
    // SAFETY: both strings end with NUL and live through the call. It fails if there is no mark.
    unsafe { libc::removexattr(path.as_ptr(), c"com.apple.quarantine".as_ptr(), 0) };
}

/// Deletes the daemon copies (`ai-graph-daemon-*`) in `dir` except `keep`, and nothing else. A
/// copy that is still running can't be deleted on Windows and goes next time.
fn remove_old_copies(dir: &Path, keep: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let is_copy = e.file_name().to_str().is_some_and(|n| n.starts_with("ai-graph-daemon-"));
        if is_copy && e.path() != keep {
            std::fs::remove_file(e.path()).ok();
        }
    }
}

/// Store operations, performed by the backend (the only writer of the store).
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub struct StoreClient {
    client: RemoteClient,
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))] // HTTP store adapter for desktop clients.
impl StoreClient {
    fn op(&self, index: &mut StoreIndex, op: &str, body: Value) -> Result<Value> {
        let v = self.client.call("POST", &format!("/api/store/{op}"), Some(&body))?;
        *index = serde_json::from_value(v["index"].clone()).context("invalid index from backend")?;
        Ok(v)
    }

    pub fn load_index(&self) -> Result<StoreIndex> {
        let v = self.client.call("GET", "/api/graphs", None)?;
        Ok(serde_json::from_value(v["index"].clone())?)
    }

    pub fn ensure_workspace(&self, index: &mut StoreIndex, workspace: &str) -> String {
        self.op(index, "ensure_workspace", json!({ "workspace": workspace }))
            .ok()
            .and_then(|v| v["workspace"].as_str().map(String::from))
            .unwrap_or_else(|| crate::store::normalize_workspace(workspace))
    }

    /// Registers the folder, imports graphs saved in it, and returns the graph to open.
    pub fn open_workspace(&self, index: &mut StoreIndex, workspace: &str) -> Result<String> {
        let v = self.op(index, "open_workspace", json!({ "workspace": workspace }))?;
        v["graph"].as_str().map(String::from).ok_or_else(|| anyhow!("no graph returned"))
    }

    pub fn create_graph(
        &self,
        index: &mut StoreIndex,
        workspace: &str,
        name: &str,
        project: &Project,
    ) -> Result<GraphMeta> {
        let v = self.op(index, "create_graph", json!({ "workspace": workspace, "name": name, "project": project }))?;
        let id = v["graph"].as_str().unwrap_or_default();
        index.graph(id).cloned().ok_or_else(|| anyhow!("created graph missing from index"))
    }

    /// Saves a copy of graph `id` next to it: its agents, edges and settings as the backend has
    /// them now, without sessions or logs.
    pub fn duplicate_graph(&self, index: &mut StoreIndex, id: &str) -> Result<GraphMeta> {
        let meta = index.graph(id).cloned().ok_or_else(|| anyhow!("unknown graph {id:?}"))?;
        let client = self.client.clone().with_timeout(Duration::from_secs(15));
        let v = client.call("POST", &format!("/api/g/{id}/mirror"), Some(&json!({ "wait_ms": 0, "log_bytes": 0 })))?;
        let graph = serde_json::from_value(v["graph"].clone()).context("invalid graph from backend")?;
        let graph = crate::store::workspace_file_for(id, &meta.name, &graph).graph;
        let name = format!("{} 복사본", meta.name);
        self.create_graph(index, &meta.workspace, &name, &Project { graph, ..Default::default() })
    }

    pub fn rename_graph(&self, index: &mut StoreIndex, id: &str, name: &str) -> Result<()> {
        self.op(index, "rename_graph", json!({ "id": id, "name": name })).map(drop)
    }

    pub fn move_graph_workspace(&self, index: &mut StoreIndex, id: &str, workspace: &str) -> Result<()> {
        self.op(index, "move_graph_workspace", json!({ "id": id, "workspace": workspace })).map(drop)
    }

    pub fn delete_graph(&self, index: &mut StoreIndex, id: &str) -> Result<()> {
        self.op(index, "delete_graph", json!({ "id": id })).map(drop)
    }

    pub fn toggle_workspace_collapsed(&self, index: &mut StoreIndex, workspace: &str) -> Result<()> {
        self.op(index, "toggle_workspace_collapsed", json!({ "workspace": workspace })).map(drop)
    }

    pub fn remove_workspace(&self, index: &mut StoreIndex, workspace: &str) -> Result<()> {
        self.op(index, "remove_workspace", json!({ "workspace": workspace })).map(drop)
    }

    pub fn set_active(&self, index: &mut StoreIndex, id: Option<String>) -> Result<()> {
        self.op(index, "set_active", json!({ "id": id })).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_backend_tells_no_features() {
        let backend = |ping: Value| local_backend(DaemonInfo::default(), features(&ping));
        assert!(!backend(json!({ "ok": true, "pid": 1, "proto": 3 })).can_steer(), "no list at all");
        assert!(!backend(json!({ "features": ["other"] })).can_steer());
        assert!(!backend(json!({ "features": "steer" })).can_steer(), "not a list");
        assert!(backend(json!({ "features": ["other", "steer"] })).can_steer());
        // F6: an older backend takes pictures only.
        assert!(!backend(json!({ "features": ["steer"] })).can_attach_files());
        assert!(!backend(json!({})).can_attach_files());
        assert!(backend(json!({ "features": ["steer", "attach_files"] })).can_attach_files());
        assert!(FEATURES.contains(&"attach_files"));
    }

    /// Review 465, A5: a broken upload says so in plain words; other errors stay.
    #[test]
    fn a_cut_upload_says_the_connection_broke() {
        let said = |e: anyhow::Error| cut_connection(e).to_string();
        assert_eq!(said(anyhow!("malformed HTTP response (no header end)")), "연결이 끊겼어요");
        let reset = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset)).context("POST x");
        assert_eq!(said(reset), "연결이 끊겼어요");
        assert_eq!(said(anyhow!("the file is over 20 MB")), "the file is over 20 MB");
        assert!(FEATURES.contains(&"steer"));
    }

    #[test]
    fn a_backend_that_tells_replaceable_is_stopped_on_that_alone_and_an_older_one_by_the_old_rule() {
        let waits_for_a_limit = json!({ "running": 0, "waiting": 1, "open_requests": 2, "queued": 1, "paused": false });
        let with = |replaceable: bool| {
            let mut s = waits_for_a_limit.clone();
            s["replaceable"] = json!(replaceable);
            s
        };
        // A new backend: only `replaceable` counts, and it checks again as it stops.
        let new = json!({ "index": {}, "blocks": [], "status": { "a": with(true), "b": with(true) } });
        assert_eq!(replacing_shutdown(&new), Some(json!({ "if_replaceable": true })));
        let busy = json!({ "index": {}, "blocks": [], "status": { "a": with(true), "b": with(false) } });
        assert_eq!(replacing_shutdown(&busy), None);
        let idle_new = json!({ "index": {}, "blocks": [], "status": {} });
        assert_eq!(replacing_shutdown(&idle_new), Some(json!({ "if_replaceable": true })));
        // An older backend: the old rule, and a plain stop.
        let old = json!({ "index": {}, "status": { "a": waits_for_a_limit } });
        assert_eq!(replacing_shutdown(&old), None);
        let idle = json!({ "running": 0, "waiting": 0, "open_requests": 0, "queued": 0, "paused": false });
        assert_eq!(replacing_shutdown(&json!({ "index": {}, "status": { "a": idle } })), Some(json!({})));
        let paused = json!({ "running": 0, "waiting": 0, "open_requests": 0, "queued": 0, "paused": true });
        assert_eq!(replacing_shutdown(&json!({ "index": {}, "status": { "a": paused } })), None);
    }

    /// 8.14's rule, as the screen calls it with this PC's machine's `status` map.
    #[test]
    fn the_restart_button_follows_the_same_rule_as_replacing_the_backend() {
        use std::collections::HashMap;
        let status = |pairs: &[(&str, Value)]| -> HashMap<String, Value> {
            pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
        };
        let idle = json!({ "running": 0, "waiting": 0, "open_requests": 0, "queued": 0, "paused": false });
        let working = json!({ "running": 1, "waiting": 0, "open_requests": 0, "queued": 0, "paused": false });
        assert!(backend_replaceable(status(&[]).values(), false));
        assert!(backend_replaceable(status(&[("a", idle.clone())]).values(), false), "an older backend, idle");
        assert!(!backend_replaceable(status(&[("a", idle), ("b", working.clone())]).values(), false));
        let mut limited = working;
        limited["replaceable"] = json!(true);
        assert!(backend_replaceable(status(&[("a", limited.clone())]).values(), false), "it tells");
        limited["replaceable"] = json!(false);
        assert!(!backend_replaceable(status(&[("a", limited)]).values(), true));
    }

    #[test]
    fn an_old_backend_or_a_pruned_request_answers_none_and_other_errors_stay() {
        let missing = Err(crate::remote::RemoteApiError::refused(404, "not found").into());
        assert_eq!(decode_unless_missing::<crate::inbox::InboxResponse>(missing).unwrap(), None);
        let busy = Err(crate::remote::RemoteApiError::refused(500, "broken").into());
        assert!(decode_unless_missing::<crate::inbox::RequestText>(busy).is_err());
        let text = json!({ "id": 3, "content": "일", "reply": "답" });
        let text = decode_unless_missing::<crate::inbox::RequestText>(Ok(text)).unwrap().unwrap();
        assert_eq!((text.id, text.reply.as_deref()), (3, Some("답")));
    }

    #[test]
    fn model_catalog_client_preserves_an_old_backends_404() {
        let error =
            decode_model_catalog(Err(crate::remote::RemoteApiError::refused(404, "not found").into())).unwrap_err();
        let api = error.downcast_ref::<crate::remote::RemoteApiError>().unwrap();
        assert_eq!(api.status, 404);
        assert_eq!(api.message, "not found");
    }

    #[test]
    fn model_catalog_client_rejects_broken_json_and_invalid_catalogs() {
        for text in [
            "{broken",
            "null",
            "{}",
            r#"{"codex":{"models":[],"pending":"yes"},"agy":{"models":[],"pending":false}}"#,
            r#"{"codex":{"models":[["id"]],"pending":false},"agy":{"models":[],"pending":false}}"#,
        ] {
            let response = serde_json::from_str(text).map_err(anyhow::Error::from);
            let error = decode_model_catalog(response).unwrap_err();
            assert!(error.downcast_ref::<crate::remote::RemoteApiError>().is_none());
        }
        let valid = json!({
            "codex": {"models": [["", "기본값 (gpt-6.1-sol)"], ["remote-codex", "Remote Codex"]], "pending": false},
            "agy": {"models": [], "pending": true},
        });
        let catalog = decode_model_catalog(Ok(valid)).unwrap();
        assert_eq!(catalog.codex.models[1].0, "remote-codex");
        assert!(catalog.agy.pending);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_copy_loses_the_download_mark_the_app_had() {
        let dir = std::env::temp_dir().join(format!("aig-quarantine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (app, copy) = (dir.join("app"), dir.join("copy"));
        std::fs::write(&app, b"x").unwrap();
        let xattr = |args: &[&str], file: &Path| Command::new("xattr").args(args).arg(file).output().unwrap();
        let mark = "com.apple.quarantine";
        assert!(xattr(&["-w", mark, "0081;00000000;Safari;"], &app).status.success());
        std::fs::copy(&app, &copy).unwrap();
        assert!(xattr(&["-p", mark], &copy).status.success(), "std::fs::copy no longer copies the mark");
        drop_quarantine(&copy);
        assert!(!xattr(&["-p", mark], &copy).status.success());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daemon_copies_stay_out_of_bin_and_the_installed_app_is_never_deleted() {
        let root = std::env::temp_dir().join(format!("aig-daemon-bin-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let (bin, copies) = (root.join("bin"), root.join("daemon-bin"));
        let installed = ["ai-graph", "ai-graph.exe", "ai-graph-desktop", ".ai-graph.Xy12"];
        for dir in [&bin, &copies] {
            std::fs::create_dir_all(dir).unwrap();
            for name in installed.iter().chain(&["ai-graph-daemon-1-1", "ai-graph-daemon-2-2.exe"]) {
                std::fs::write(dir.join(name), b"x").unwrap();
            }
        }
        let exe = daemon_exe(&root).unwrap();
        assert_eq!(exe.parent(), Some(copies.as_path()));
        assert!(exe.is_file());
        let names = |dir: &Path| -> Vec<String> {
            let mut n: Vec<String> =
                std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            n.sort();
            n
        };
        let mut kept: Vec<String> = installed.iter().map(|s| s.to_string()).collect();
        kept.sort();
        assert_eq!(names(&bin), kept, "only the old copies leave bin");
        kept.push(exe.file_name().unwrap().to_str().unwrap().to_string());
        kept.sort();
        assert_eq!(names(&copies), kept);
        assert_eq!(daemon_exe(&root).unwrap(), exe, "the same build is not copied again");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn directory_query_encodes_utf8_reserved_characters_and_windows_paths() {
        assert_eq!(
            encode_query_component("한글 &=#?+%/\\:~_-.A0"),
            "%ED%95%9C%EA%B8%80%20%26%3D%23%3F%2B%25%2F%5C%3A~_-.A0"
        );
        assert_eq!(
            encode_query_component(r"C:\Users\A B\work&draft#1?+100%"),
            "C%3A%5CUsers%5CA%20B%5Cwork%26draft%231%3F%2B100%25"
        );
        assert_eq!(encode_query_component(""), "");
    }

    /// The answers of `/api/phone` that aren't a status, as the phone card says them.
    #[test]
    fn the_phone_calls_give_refusals_in_the_backends_words() {
        use std::io::{Read, Write};
        let serve = |status: &str, body: &str| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let answer =
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let served = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && socket.read(&mut byte).unwrap() > 0 {
                    head.push(byte[0]);
                }
                socket.write_all(answer.as_bytes()).unwrap();
                String::from_utf8(head).unwrap().lines().next().unwrap().to_string()
            });
            let info = DaemonInfo {
                pid: 1,
                addr: format!("127.0.0.1:{port}"),
                port,
                token: "t".into(),
                started_ms: 0,
                version: String::new(),
                app_version: String::new(),
                proto: 0,
            };
            (local_backend(info, vec![]), served)
        };
        let (backend, served) = serve("409 Conflict", r#"{"error":"아직 휴대폰을 연결할 준비가 되지 않았어요"}"#);
        let refused = backend.phone_code().map(|_| ()).unwrap_err();
        assert_eq!(refused.to_string(), "아직 휴대폰을 연결할 준비가 되지 않았어요");
        assert_eq!(served.join().unwrap(), "POST /api/phone/code HTTP/1.1");
        let (backend, served) = serve("404 Not Found", r#"{"error":"not found"}"#);
        assert_eq!(backend.phone_status(true, false).unwrap_err().to_string(), PHONE_TOO_OLD);
        assert_eq!(served.join().unwrap(), "GET /api/phone?card=1&again=0 HTTP/1.1");
        let (backend, served) = serve("200 OK", r#"{"code":"K7QM-3XWD"}"#);
        let unread = backend.phone_disconnect("00ff").map(|_| ());
        assert_eq!(served.join().unwrap(), "DELETE /api/phone/device/00ff HTTP/1.1");
        assert!(!format!("{unread:?}").contains("K7QM"), "never what was answered");
    }
}
