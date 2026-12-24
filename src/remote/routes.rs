//! The API's routes and handlers: graphs, nodes, the store, files, logs and attachments.

use std::borrow::Cow;

use super::*;
use crate::runtime::cli_jobs::JobKind;
use crate::runtime::{AnswerError, AskOutcome, LogEntry, LogKind, MessageIntent, QuestionClosed, UserAnswer};

pub(super) type ApiResult = Result<Value, (u16, String)>;

pub(super) fn api_err(code: u16, msg: impl Into<String>) -> (u16, String) {
    (code, msg.into())
}

/// Graph `gid`, which is open: this never opens one, as that can start its agents.
fn open_graph(hub: &Hub, gid: &str) -> Result<Arc<crate::daemon::Loaded>, (u16, String)> {
    hub.loaded(gid).ok_or_else(|| match hub.index().graph(gid) {
        Some(_) => api_err(409, "the graph isn't open"),
        None => api_err(404, format!("unknown graph {gid:?}")),
    })
}

/// Whether a call changes what the backend saves, so it is refused once the backend is stopping.
/// A new route counts as one unless it is named here.
pub(super) fn changes_state(method: &tiny_http::Method, segs: &[&str]) -> bool {
    if *method == tiny_http::Method::Get {
        return false;
    }
    // Waits for changes and makes none; hears of the stop by itself.
    let polls = matches!(segs, ["api", "mirror"] | ["api", "g", _, "mirror"]);
    // Nothing of these is in the last save: the stop itself, the CLIs and their check, the
    // terminal, files that are on the disk when the call answers, and drawings, which nothing keeps.
    let not_saved = matches!(
        segs,
        ["api", "shutdown" | "health" | "runtime" | "terminal" | "fs" | "attachments" | "phone" | "drawing", ..]
    );
    !polls && !not_saved
}

/// The refusal of a change by a backend that is stopping. Clients keep what they sent.
pub(super) const STOPPING: &str = "백엔드를 종료하는 중이라 받지 못했어요. 백엔드가 다시 켜지면 다시 시도해 주세요";
/// The answer to a change that took so long that the last save may not have it.
pub(super) const STOPPED_MEANWHILE: &str =
    "백엔드를 종료하는 중이라 저장했는지 알 수 없어요. 백엔드가 다시 켜지면 확인해 주세요";

pub(super) fn route<'a>(
    hub: impl FnOnce() -> &'a Hub,
    method: &tiny_http::Method,
    segs: &[&str],
    query: &[(String, String)],
    body: &Value,
) -> ApiResult {
    use tiny_http::Method::{Get, Post, Put};
    if matches!((method, segs), (Get, ["api", "models"])) {
        return serde_json::to_value(crate::model::model_catalog()).map_err(|e| api_err(500, e.to_string()));
    }
    // Words in, places out: it needs no graph, and holds up nobody.
    if matches!((method, segs), (Post, ["api", "drawing", "flow"])) {
        return super::drawing::flow(body);
    }
    let hub = hub();
    let internal = |e: anyhow::Error| api_err(400, format!("{e:#}"));
    // Backend-wide routes.
    match (method, segs) {
        (Get, ["api", "ping"]) => {
            return Ok(json!({
                "ok": true,
                // A phone gets less, and on its own port (mobile spec 4.4).
                "access": "full",
                "pid": std::process::id(),
                "started_ms": hub.started_ms,
                "proto": crate::daemon::PROTOCOL_VERSION,
                "build_id": crate::client::build_id(),
                "app_version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
                // What an app may find missing on an older backend, by name.
                "features": crate::client::FEATURES,
            }));
        }
        (Get, ["api", "health"]) => {
            return Ok(serde_json::to_value(hub.health()).unwrap_or_default());
        }
        // "다시 확인": probe the CLIs again (at most every few seconds); answers the report so far.
        // `force`: right now, as something is known to have changed (a login just ended).
        (Post, ["api", "health", "refresh"]) => {
            if body["force"] == true {
                crate::runtime::health::rescan_now();
            } else {
                crate::runtime::health::rescan();
            }
            return Ok(serde_json::to_value(hub.health()).unwrap_or_default());
        }
        // Installs or updates a CLI of this machine. The commands are fixed in the backend.
        (Post, ["api", "runtime", cli, op @ ("install" | "update" | "cancel")]) => {
            let runtime = crate::model::Runtime::ALL
                .into_iter()
                .find(|rt| crate::runtime::health::program(*rt) == *cli)
                .ok_or_else(|| api_err(404, format!("unknown CLI {cli:?}")))?;
            let jobs = &hub.cli_jobs;
            match *op {
                "install" => jobs.start(runtime, JobKind::Install),
                "update" => jobs.start(runtime, JobKind::Update),
                _ => jobs.cancel(runtime),
            }
            .map_err(|e| api_err(409, e))?;
            return Ok(serde_json::to_value(hub.health()).unwrap_or_default());
        }
        (Get, ["api", "fs", "list"]) => return list_directory(query),
        (Post, ["api", "fs", "mkdir"]) => return make_directory(body),
        // The app's phone card (mobile spec 4.7).
        (_, ["api", "phone", rest @ ..]) => return hub.phone.app_api(method, rest, query, body),
        (Get, ["api", "daemon", "log"]) => return read_daemon_log(hub, query),
        (Get, ["api", "quota", "claude"]) => {
            let now = crate::quota::now_secs();
            hub.claude_usage.watched(now);
            return Ok(serde_json::to_value(hub.claude_usage.latest(now)).unwrap_or(Value::Null));
        }
        (Post, ["api", "attachments"]) => return upload_attachment(body),
        (Get, ["api", "graphs"]) => {
            // Only an app's window says so: a status check or a backend swap asks this too.
            if query_get(query, "watching").is_some() {
                hub.claude_usage.watched(crate::quota::now_secs());
            }
            return Ok(json!({
                "index": hub.index(),
                "status": hub.graphs_status(),
                "blocks": hub.blocks_status(),
                "claude_models": hub.claude_models(),
                "claude_quota": hub.claude_usage.latest(crate::quota::now_secs()),
                "inbox_rev": hub.inbox_rev(),
                "started_ms": hub.started_ms,
            }));
        }
        // Every graph's questions and recent replies (ask-user spec 3).
        (Get, ["api", "inbox"]) => return serde_json::to_value(hub.inbox()).map_err(|e| api_err(500, e.to_string())),
        // A reply in full. Before the graph routes: those would load the graph for it.
        (Get, ["api", "g", gid, "request", id]) => {
            let id: u64 = id.parse().map_err(|_| api_err(400, "the request id must be a number"))?;
            let text = hub.request_text(gid, id).ok_or_else(|| api_err(404, "no such request; it may be pruned"))?;
            return serde_json::to_value(text).map_err(|e| api_err(500, e.to_string()));
        }
        // What the console asks for every few seconds. Here too: it must not load the graph.
        (Get, ["api", "g", gid, "brief"]) => return brief(hub, gid, query),
        // How the graph is laid out, when `brief` says that changed. It must not load the graph either.
        (Get, ["api", "g", gid, "map"]) => {
            return Ok(map(&open_graph(hub, gid)?.rt.lock()));
        }
        // A request and all that came of it (phone-screens spec 2.4). It must not load the graph.
        (Get, ["api", "g", gid, "request", id, "flow"]) => {
            let id: u64 = id.parse().map_err(|_| api_err(400, "the request id must be a number"))?;
            let flow = flow(&open_graph(hub, gid)?.rt.lock(), id);
            return flow.ok_or_else(|| api_err(404, "no such request; it may be pruned"));
        }
        // The only way for a screen to open a graph: that may start its agents (mobile spec 3.1).
        (Post, ["api", "g", gid, "open"]) => {
            if hub.index().graph(gid).is_none() {
                return Err(api_err(404, format!("unknown graph {gid:?}")));
            }
            hub.graph(gid).map_err(|e| api_err(500, format!("{e:#}")))?;
            return Ok(json!({ "ok": true }));
        }
        // `[기다리기]`: the user waits this usage limit out, on every screen.
        (Post, ["api", "blocks", runtime, scope, "wait"]) => {
            let key = block_key(runtime, scope)?;
            if !hub.blocks().mark_waiting(key) {
                return Err(api_err(404, "no such block"));
            }
            return Ok(json!({ "ok": true, "blocks": hub.blocks_status() }));
        }
        // `[Claude로 대신하기]` on the limit's inbox item: every agent it holds that another CLI
        // may run (quota-routing spec 5.3). `rest`: those that wait.
        (Post, ["api", "blocks", runtime, scope, "standin"]) => {
            let key = block_key(runtime, scope)?;
            if !hub.blocks().current(chrono::Utc::now().timestamp_millis()).iter().any(|b| b.key() == key) {
                return Err(api_err(404, "no such block"));
            }
            let (started, rest) = hub.standin_block(key);
            let note = (rest > 0).then(|| format!("{rest}개는 대신할 수 없어서 기다려요"));
            return Ok(json!({
                "ok": true,
                "started": started,
                "rest": rest,
                "note": note,
                "blocks": hub.blocks_status(),
            }));
        }
        // The CLIs' usage limits as this machine sees them (its accounts, not the app's PC).
        (Get, ["api", "quota"]) => {
            hub.claude_usage.watched(crate::quota::now_secs());
            let mut quotas = crate::quota::read_quotas(&|rt| hub.cli_jobs.locate(rt));
            // Not the turns' own reading: it may be of a window that has reset since.
            let claude = hub.claude_usage.latest(quotas.checked_at);
            quotas.claude = claude.map_or_else(crate::quota::claude_unknown, crate::quota::QuotaInfo::Available);
            return serde_json::to_value(quotas).map_err(|e| api_err(500, e.to_string()));
        }
        (Post, ["api", "store", op]) => return hub.store_op(op, body).map_err(internal),
        (Get, ["api", "settings"]) => return Ok(serde_json::to_value(hub.settings()).unwrap_or_default()),
        (Put, ["api", "settings"]) => {
            // Over the current ones: an older client doesn't send the settings it doesn't know.
            let mut all = serde_json::to_value(hub.settings()).unwrap_or_default();
            let new = body.as_object().ok_or_else(|| api_err(400, "settings must be an object"))?;
            if let Some(all) = all.as_object_mut() {
                all.extend(new.clone());
            }
            let s: crate::daemon::Settings = serde_json::from_value(all).map_err(|e| api_err(400, e.to_string()))?;
            hub.set_settings(s).map_err(internal)?;
            return Ok(serde_json::to_value(hub.settings()).unwrap_or_default());
        }
        // `if_replaceable`: only when every graph is still `replaceable`, else 409 `busy`.
        (Post, ["api", "shutdown"]) => {
            if body["if_replaceable"] == true {
                hub.quit_if_replaceable().map_err(|e| api_err(409, e))?;
            } else {
                hub.request_quit().map_err(|e| api_err(409, e))?;
            }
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
        ["api", "g", gid, rest @ ..] => (
            hub.graph(gid).map_err(|e| api_err(404, format!("{e:#}")))?,
            std::iter::once("api").chain(rest.iter().copied()).collect(),
        ),
        // An empty store has no active graph yet: its state is a valid "nothing here" answer.
        ["api", "state"] if matches!(method, Get) && hub.index().graphs.is_empty() => {
            return Ok(json!({ "graph": null, "graphs": [] }));
        }
        _ => (hub.active().map_err(|e| api_err(404, format!("{e:#}")))?, segs.to_vec()),
    };
    let rt = &loaded.rt;
    match (method, rest.as_slice()) {
        (Get, ["api", "state"]) => Ok(state_json(rt, &hub.terminal, &loaded.id)),
        // A poll that is already waiting gets the last state; the next one hears that it's over.
        (Post, ["api", "mirror"]) if rt.is_shutdown() => Err(api_err(503, "the backend is stopping")),
        (Post, ["api", "mirror"]) => Ok(mirror_json(rt, body)),
        (Put, ["api", "graph"]) => put_graph(rt, body),
        (Post, ["api", "reserve_ids"]) => reserve_ids(hub, &loaded),
        (Get, ["api", "node", id, "log"]) => node_log(rt, parse_id(id)?, &LogQuery::parse(query)?),
        (Get, ["api", "requests"]) => requests_page(rt, query),
        // The whole log, also what memory no longer holds, in pieces: ask again from `next_seq`
        // while there is `more`.
        (Get, ["api", "node", id, "full_log"]) => full_log_response(&loaded, parse_id(id)?, query),
        // These three may be sent again when their answer got lost (mobile spec 3.4).
        (Post, ["api", "node", id, "message"]) => {
            let id = parse_id(id)?;
            loaded.once.run(&rest.join("/"), body, |body| node_action(rt, id, "message", body))
        }
        (Post, ["api", "question", id, "answer"]) => {
            let id = parse_id(id)?;
            loaded.once.run(&rest.join("/"), body, |body| answer_question(rt, id, body))
        }
        (Post, ["api", "request", id, "retry"]) => {
            let id = parse_id(id)?;
            loaded.once.run(&rest.join("/"), body, |_| retry_request(rt, id))
        }
        (Post, ["api", "node", id, action]) => node_action(rt, parse_id(id)?, action, body),
        (Post, ["api", "request", id, "cancel"]) => cancel_request(rt, parse_id(id)?),
        (Post, ["api", "request", id, "edit"]) => {
            let content = body["content"].as_str().unwrap_or_default().to_string();
            rt.edit_queued(parse_id(id)?, content).map_err(|e| api_err(409, e.to_string()))?;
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
        (Post, ["api", "reset_usage"]) => {
            rt.reset_usage();
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "clear_completed_requests"]) => {
            rt.clear_completed_requests();
            Ok(json!({ "ok": true }))
        }
        (Post, ["api", "graph_undo"]) => {
            let id = body["id"].as_u64().ok_or_else(|| api_err(400, "`id` of a graph edit is required"))?;
            let message = rt.undo_graph_edit(id).map_err(|e| api_err(e.status(), e.message()))?;
            Ok(json!({ "ok": true, "message": message }))
        }
        (Post, ["api", "agent"]) => add_agent(rt, body),
        (Post, ["api", "edge"]) => edit_edge(rt, body, true),
        (tiny_http::Method::Delete, ["api", "edge"]) => edit_edge(rt, body, false),
        _ => Err(api_err(404, "not found")),
    }
}

/// A block in a path: its CLI as the API names it (`CodexCli`) or as a program (`codex`), and
/// its scope (`account`, `opus`, `sonnet`).
fn block_key(runtime: &str, scope: &str) -> Result<crate::runtime::BlockKey, (u16, String)> {
    let runtime = crate::model::Runtime::ALL
        .into_iter()
        .find(|rt| crate::runtime::health::program(*rt) == runtime || json!(rt) == runtime)
        .ok_or_else(|| api_err(404, format!("unknown CLI {runtime:?}")))?;
    let scope = serde_json::from_value(json!(scope)).map_err(|_| api_err(404, format!("unknown scope {scope:?}")))?;
    Ok(crate::runtime::BlockKey { runtime, scope })
}

pub(super) fn directory_error(error: std::io::Error, path: &Path) -> (u16, String) {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => 404,
        std::io::ErrorKind::PermissionDenied => 403,
        std::io::ErrorKind::NotADirectory | std::io::ErrorKind::InvalidInput => 400,
        _ => 500,
    };
    api_err(code, format!("cannot list directory {}: {error}", path.display()))
}

pub(super) fn strip_windows_verbatim(path: &Path) -> String {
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

pub(super) fn list_directory(query: &[(String, String)]) -> ApiResult {
    let requested = match query_get(query, "path").filter(|path| !path.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            #[cfg(windows)]
            const HOME_VAR: &str = "USERPROFILE";
            #[cfg(not(windows))]
            const HOME_VAR: &str = "HOME";
            let home = std::env::var_os(HOME_VAR)
                .filter(|home| !home.is_empty())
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
    let listing =
        DirListing { parent: path.parent().map(strip_windows_verbatim), path: strip_windows_verbatim(&path), dirs };
    serde_json::to_value(listing).map_err(|error| api_err(500, format!("serializing directory listing: {error}")))
}

/// A single new folder name: no separators, no `.`/`..`, nothing Windows refuses in a name.
pub(super) fn validate_dir_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("폴더 이름을 입력해 주세요".into());
    }
    if name == "." || name == ".." {
        return Err("`.`이나 `..`는 폴더 이름으로 쓸 수 없어요".into());
    }
    if name.len() > 255 {
        return Err("폴더 이름이 너무 길어요".into());
    }
    if let Some(c) =
        name.chars().find(|c| c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(format!("폴더 이름에 `{}` 문자는 쓸 수 없어요", c.escape_default()));
    }
    Ok(())
}

/// Creates a directory on this backend for the remote folder picker.
/// `{parent, name}` makes one new child (409 if it exists); `{path}` makes an absolute path and
/// any missing parents (fine if it already is a directory). Answers the created path.
pub(super) fn make_directory(body: &Value) -> ApiResult {
    let mkdir_err = |error: std::io::Error, path: &Path| {
        let code = match error.kind() {
            std::io::ErrorKind::NotFound => 404,
            std::io::ErrorKind::PermissionDenied => 403,
            std::io::ErrorKind::AlreadyExists => 409,
            std::io::ErrorKind::NotADirectory | std::io::ErrorKind::InvalidInput => 400,
            _ => 500,
        };
        api_err(code, format!("cannot create directory {}: {error}", path.display()))
    };
    let target = if let Some(name) = body["name"].as_str() {
        let name = name.trim();
        validate_dir_name(name).map_err(|msg| api_err(400, msg))?;
        let raw = body["parent"].as_str().map(str::trim).unwrap_or_default();
        if raw.is_empty() {
            return Err(api_err(400, "`parent` is required"));
        }
        let parent = PathBuf::from(raw).canonicalize().map_err(|error| mkdir_err(error, Path::new(raw)))?;
        if !parent.is_dir() {
            return Err(api_err(400, format!("{} is not a directory", parent.display())));
        }
        let target = parent.join(name);
        std::fs::create_dir(&target).map_err(|error| mkdir_err(error, &target))?;
        target
    } else {
        let raw = body["path"].as_str().map(str::trim).unwrap_or_default();
        if raw.is_empty() {
            return Err(api_err(400, "`path` or `parent`+`name` is required"));
        }
        let target = PathBuf::from(raw);
        if !target.is_absolute() {
            return Err(api_err(400, format!("an absolute path is required: {raw}")));
        }
        std::fs::create_dir_all(&target).map_err(|error| mkdir_err(error, &target))?;
        target
    };
    let resolved = target.canonicalize().map_err(|error| mkdir_err(error, &target))?;
    Ok(json!({ "path": strip_windows_verbatim(&resolved) }))
}

pub(crate) fn full_log_response(loaded: &crate::daemon::Loaded, node: u64, query: &[(String, String)]) -> ApiResult {
    if let Some(before) = query_get(query, "before") {
        let before = before.parse::<u64>().map_err(|_| api_err(400, "invalid before sequence"))?;
        let limit = match query_get(query, "limit") {
            None => 500,
            Some(limit) => limit
                .parse::<usize>()
                .ok()
                .filter(|&limit| limit > 0)
                .ok_or_else(|| api_err(400, "limit must be a positive integer"))?
                .min(2000),
        };
        let page = loaded.older_log(node, before, limit, FULL_LOG_PIECE).map_err(|error| {
            if error.to_string() == format!("unknown node {node}") {
                api_err(404, "unknown node")
            } else {
                api_err(500, format!("{error:#}"))
            }
        })?;
        return Ok(json!({ "entries": page.entries, "older": page.older, "lost": page.lost }));
    }
    let since = query_get(query, "since").and_then(|s| s.parse().ok()).unwrap_or(0);
    let (entries, more, lost) =
        loaded.full_log(node, since, FULL_LOG_PIECE).map_err(|e| api_err(404, format!("{e:#}")))?;
    let next = entries.last().map_or(since, |e| e.seq + 1);
    Ok(json!({ "entries": entries, "more": more, "next_seq": next, "lost": lost }))
}

/// About how much of a log one `full_log` answer carries; clients take at most 16 MiB.
const FULL_LOG_PIECE: usize = 4 * 1024 * 1024;

/// Whether some node has log entries this client has not been sent yet (`body.logs` holds the
/// next sequence number the client wants per node).
fn client_is_behind(rt: &AgentRuntime, body: &Value) -> bool {
    let s = rt.lock();
    s.nodes.iter().any(|(id, st)| body["logs"][id.to_string()].as_u64().is_some_and(|have| have < st.log_next_seq()))
}

/// Long-poll for a client mirroring a graph: waits (up to `wait_ms`, at most 25 s) until the
/// runtime version differs from `version`, then returns everything a UI shows. Logs are sent
/// incrementally from each node's `logs[id]` (next seq the client lacks); `reset` means the client
/// must replace that node's log.
///
/// A client that sends `requests_have` (its tag of each request it has) gets only the requests it
/// lacks or that changed, with their `request_tags`, and the ids of the others in `requests_same`.
/// `log_bytes` asks for less log than one answer may carry.
pub(super) fn mirror_json(rt: &AgentRuntime, body: &Value) -> Value {
    let known = body["version"].as_u64();
    let wait = Duration::from_millis(body["wait_ms"].as_u64().unwrap_or(0).min(25_000));
    // A client that is still catching up on a long log asks again at once.
    if let Some(known) = known
        && !client_is_behind(rt, body)
    {
        rt.wait_change(known, wait);
    }
    let version = rt.version();
    let s = rt.lock();
    // Per node: whether the client starts over, and the entries it is missing.
    let mut missing: Vec<(bool, Vec<&crate::runtime::LogEntry>)> = Vec::new();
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
            missing.push((reset, entries));
            let (current, current_more) = flat_current(st);
            let mut v = json!({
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
                "inbox": st.flat_inbox(),
                "current": current,
                "current_more": current_more,
                "notices": st.notices,
                "dropped_entries": st.dropped_entries,
                "log_file": s.log_file(*id),
                "resumed": st.resumed,
                "failure_kind": st.failure_kind,
                "quota_retry_at_ms": st.quota_retry_at_ms,
                "quota_known": st.quota_known,
                "quota_since_ms": st.quota_since_ms,
                "held_by_block": st.held_by_block,
                "standin": st.standin,
                "usage_by_runtime": st.usage_by_runtime,
                "turn_standin": st.turn_standin(),
                "steering": st.steering(),
                "stopping": st.stopping(),
                "retry": st.retry,
                "first_seq": first,
                "next_seq": next,
                "idle_ms": st.idle_ms(),
                "reset": reset,
                "log": [],
                "draft": st.draft,
            });
            // The running turn's number (the `turn_id` of its lines, `running_from`'s turn): a
            // mirror knows it before the turn's first line, and doesn't take the last turn for it.
            if let Some(turn) = st.running_turn() {
                v["running_turn"] = turn.into();
            }
            v
        })
        .collect();
    let mut requests: Vec<&crate::runtime::Request> = s.requests.values().collect();
    requests.sort_by_key(|r| r.id);
    let have = body["requests_have"].as_object();
    let (mut same, mut tags) = (Vec::new(), serde_json::Map::new());
    if let Some(have) = have {
        requests.retain(|r| {
            let (id, tag) = (r.id.to_string(), request_tag(r));
            if have.get(&id).and_then(Value::as_str) == Some(tag.as_str()) {
                same.push(r.id);
                return false;
            }
            tags.insert(id, tag.into());
            true
        });
    }
    let mut out = json!({
        "version": version,
        "graph_rev": s.graph_rev,
        "graph_changes": true,
        // Agents' graph edits; an editor that finds none of this field talks to an older backend.
        "graph_edits": s.graph_edits_json(),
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
    });
    if have.is_some() {
        out["requests_same"] = json!(same);
        out["request_tags"] = tags.into();
    }
    let log_bytes = body["log_bytes"].as_u64().map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
    fill_mirror_logs(&mut out, &missing, log_bytes);
    out
}

/// Changes whenever anything of the request as a mirror gets it does. Clients only send it back.
fn request_tag(r: &crate::runtime::Request) -> String {
    use std::hash::Hasher as _;
    let mut h = std::hash::DefaultHasher::new();
    h.write(&serde_json::to_vec(r).unwrap_or_default());
    format!("{:016x}", h.finish())
}

/// Puts each node's missing log entries into the answer, within a total size shared fairly
/// between the nodes. A node that starts over gets its newest entries; one that is catching up
/// gets the oldest it is missing, with `next_seq` at the end of what was sent so that its next
/// poll continues there. Older clients read exactly that.
fn fill_mirror_logs(out: &mut Value, missing: &[(bool, Vec<&crate::runtime::LogEntry>)], most: usize) {
    use super::mirror_log::{
        LOG_BUDGET_MAX, LOG_BUDGET_MIN, fair_shares, log_budget, pick, shrink_entry, upper_bound, wire_size,
    };
    let most = most.clamp(LOG_BUDGET_MIN, LOG_BUDGET_MAX);
    let small = missing.iter().map(|(_, entries)| upper_bound(entries)).sum::<usize>() <= most;
    let picked: Vec<std::ops::Range<usize>> = if small {
        missing.iter().map(|(_, entries)| 0..entries.len()).collect()
    } else {
        let budget = log_budget(serde_json::to_vec(&*out).map_or(0, |bytes| bytes.len())).min(most);
        let sizes: Vec<Vec<usize>> =
            missing.iter().map(|(_, entries)| entries.iter().map(|e| wire_size(&shrink_entry(e))).collect()).collect();
        let needs: Vec<usize> = sizes.iter().map(|s| s.iter().sum()).collect();
        let shares = fair_shares(&needs, budget);
        missing
            .iter()
            .zip(&sizes)
            .zip(&shares)
            .map(|(((reset, _), sizes), &share)| pick(sizes, share, *reset))
            .collect()
    };
    let Some(nodes) = out["nodes"].as_array_mut() else { return };
    for ((node, (reset, entries)), range) in nodes.iter_mut().zip(missing).zip(picked) {
        let sent: Vec<_> = entries[range.clone()].iter().map(|e| shrink_entry(e)).collect();
        node["log"] = serde_json::to_value(&sent).unwrap_or_else(|_| json!([]));
        if *reset && range.start > 0 {
            // The backend still has these; the client may ask for them later.
            node["omitted_older"] = json!(range.start);
        } else if !*reset && range.end < entries.len() {
            node["next_seq"] = json!(entries[range.end - 1].seq + 1);
        }
    }
}

/// A client's save. Newer clients send `changes`: the diffs they made, each with its own
/// `save_id`; each is applied or refused on its own and answered in `results`. Older ones send
/// the whole `graph` and the `seen_rev` it was based on, and the backend works out what they
/// changed (`runtime/graph_merge.rs`). Either way what agents did meanwhile stays, and the merged
/// graph and its revision come back.
pub(super) fn put_graph(rt: &AgentRuntime, body: &Value) -> ApiResult {
    if let Some(changes) = body.get("changes") {
        let invalid = |e: String| api_err(400, format!("invalid changes: {e}"));
        let list = changes.as_array().ok_or_else(|| invalid("expected a list".into()))?;
        let mut parsed = Vec::with_capacity(list.len());
        for (i, change) in list.iter().enumerate() {
            let save_id = change["save_id"].as_str().ok_or_else(|| invalid(format!("[{i}] has no save_id")))?;
            let diff = serde_json::from_value(change["diff"].clone()).map_err(|e| invalid(format!("[{i}] {e}")))?;
            let base_rev = change["base_rev"].as_u64();
            parsed.push(crate::runtime::EditorChange { save_id: save_id.to_string(), diff, base_rev });
        }
        // Who saved, as the app says it (for the record of what a save deleted); short.
        let client = body["client"].as_str().map(|c| c.chars().take(80).collect::<String>());
        let out = rt.apply_editor_changes(&parsed, client.as_deref()).map_err(|e| api_err(400, e.to_string()))?;
        return Ok(json!({ "graph": out.graph, "graph_rev": out.rev, "rev": out.rev, "results": out.results }));
    }
    if !body["graph"].is_object() {
        return Err(api_err(400, "invalid graph: expected an object"));
    }
    let seen = body["seen_rev"].as_u64().unwrap_or(0);
    let (graph, rev) = rt
        .apply_editor_received(crate::runtime::Received::Json(&body["graph"]), seen)
        .map_err(|e| api_err(400, e.to_string()))?;
    Ok(json!({ "graph": graph, "graph_rev": rev }))
}

/// Gives a client a range of ids for the agents and groups it makes: `{"start": N, "count": 100}`
/// is N, N + 1, …. The graph's id watermark is past the range, and on disk, before this answers,
/// so even a backend that is killed right after never gives the range out again.
pub(super) fn reserve_ids(hub: &Hub, loaded: &crate::daemon::Loaded) -> ApiResult {
    let start = loaded.rt.reserve_ids().map_err(|e| api_err(409, e.to_string()))?;
    hub.save_now(loaded).map_err(|e| api_err(500, format!("saving the graph failed: {e:#}")))?;
    Ok(json!({ "start": start, "count": crate::runtime::RESERVED_IDS }))
}

pub(super) fn parse_id(s: &str) -> Result<u64, (u16, String)> {
    s.parse().map_err(|_| api_err(400, format!("invalid id {s:?}")))
}

/// Bumps the runtime's UI version after a direct graph edit (`bump` is private to the runtime;
/// clearing the log of a node that can't exist changes nothing else).
pub(super) fn nudge(rt: &AgentRuntime) {
    rt.clear_log(u64::MAX);
}

/// What a node is working on, as older clients know it: one item. The other replies of a batch
/// go in a field of their own.
fn flat_current(st: &crate::runtime::NodeState) -> (Option<InboxItem>, Vec<InboxItem>) {
    let mut items = st.current.iter().flat_map(InboxItem::flat);
    (items.next(), items.collect())
}

/// Who sent a request, by the name lists show.
pub(super) fn party_name(s: &crate::runtime::State, p: Party) -> String {
    match p {
        Party::User => "user".to_string(),
        Party::Node(id) => s.graph.node(id).map(|n| n.name.clone()).unwrap_or_else(|| format!("#{id}")),
    }
}

pub(super) fn state_json(rt: &AgentRuntime, terminal: &TerminalRunner, graph_id: &str) -> Value {
    let version = rt.version();
    let s = rt.lock();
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
                    // Shown as `질문 대기` (ask-user spec 4.1).
                    v["waiting_for_user"] = json!(s.waits_for_user(n.id));
                    v["queued"] = json!(st.queued());
                    let (current, current_more) = flat_current(st);
                    v["inbox"] = json!(st.flat_inbox());
                    v["current"] = json!(current);
                    v["current_more"] = json!(current_more);
                    v["notices"] = json!(st.notices);
                    v["dropped_entries"] = json!(st.dropped_entries);
                    v["failure_kind"] = json!(st.failure_kind);
                    v["retry"] = json!(st.retry);
                    v["quota_retry_at_ms"] = json!(st.quota_retry_at_ms);
                    v["quota_known"] = json!(st.quota_known);
                    v["quota_since_ms"] = json!(st.quota_since_ms);
                    v["held_by_block"] = json!(st.held_by_block);
                    v["standin"] = json!(st.standin);
                    v["usage_by_runtime"] = json!(st.usage_by_runtime);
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
    // Judged among the requests sent: a message whose request isn't there keeps its card.
    let joined = crate::runtime::JoinedMessages::of(reqs[skip..].iter().copied());
    let requests: Vec<Value> = reqs[skip..]
        .iter()
        .map(|r| {
            let mut v = serde_json::to_value(r).unwrap_or_else(|_| json!({ "id": r.id }));
            v["from_name"] = json!(party_name(&s, r.from));
            v["from_id"] = json!(match r.from {
                Party::User => None,
                Party::Node(id) => Some(id),
            });
            // A question to the user goes to `사용자`, never `#0` (ask-user spec 2.1).
            v["to_name"] = json!(s.request_to_name(r));
            // The user's words that joined a request show inside it (steer spec 4).
            if let Some(shown_in) = joined.shown_in(r.id) {
                v["shown_in"] = json!(shown_in);
            }
            if !r.added.is_empty() {
                v["added_from"] = json!(joined.added_from(r));
            }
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

/// A log line as the web console gets it: with how it folds into another line when shown
/// (reply-rules spec 5.2, step 4). Only in the answer; the kept `LogEntry` has no such fields, and
/// a client reading the lines as `LogEntry` passes over them.
#[derive(serde::Serialize)]
struct ShownEntry<'a> {
    #[serde(flatten)]
    entry: Cow<'a, LogEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    folded_into: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fold_kind: Option<crate::runtime::FoldKind>,
    /// Some of it is left out: `only` gets it whole.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    cut: bool,
}

/// Which lines of an agent's log are asked for.
pub(super) enum LogPart {
    Since(u64),
    Last(usize),
    Before(u64, usize),
    Only(u64),
}

/// What a client asks of `GET /api/node/{id}/log` (mobile spec 3.2).
pub(super) struct LogQuery {
    part: LogPart,
    /// Cuts long lines that are neither the user's words nor an answer to so many characters.
    max_text: Option<usize>,
    /// Something but `since` was asked for; else the answer is what it was before there was more.
    paged: bool,
    /// Never marks a line `cut` for its `details`: who asks doesn't get them at all.
    without_details: bool,
}

impl LogQuery {
    /// Lines in front of `before` when `limit` doesn't say how many.
    const LIMIT: usize = 100;

    pub(super) fn parse(query: &[(String, String)]) -> Result<Self, (u16, String)> {
        let has = |key: &str| query_get(query, key).is_some();
        if !["last", "before", "limit", "only", "max_text"].into_iter().any(has) {
            let since = query_get(query, "since").and_then(|s| s.parse().ok()).unwrap_or(0);
            return Ok(Self { part: LogPart::Since(since), max_text: None, paged: false, without_details: false });
        }
        if ["since", "last", "before", "only"].into_iter().filter(|key| has(key)).count() > 1 {
            return Err(api_err(400, "only one of `since`, `last`, `before` and `only` can be asked for"));
        }
        let limit = query_count(query, "limit")?;
        if limit.is_some() && !has("before") {
            return Err(api_err(400, "`limit` goes with `before`"));
        }
        let part = if let Some(before) = query_number(query, "before")? {
            LogPart::Before(before, limit.unwrap_or(Self::LIMIT))
        } else if let Some(last) = query_count(query, "last")? {
            LogPart::Last(last)
        } else if let Some(seq) = query_number(query, "only")? {
            LogPart::Only(seq)
        } else {
            LogPart::Since(query_number(query, "since")?.unwrap_or(0))
        };
        let max_text = query_number(query, "max_text")?.map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        Ok(Self { part, max_text, paged: true, without_details: false })
    }

    /// For a phone (spec 3.2), which leaves the `details` out of the answer.
    pub(super) fn without_details(self) -> Self {
        Self { without_details: true, ..self }
    }
}

/// `e` with its text within `max` characters and without `details`, and whether that left
/// something of the text out. The user's words and answers stay whole.
fn cut_entry(e: &LogEntry, max: usize) -> (Cow<'_, LogEntry>, bool) {
    let from_user = || e.peer.as_deref() == Some(crate::runtime::USER_NAME);
    let cuts = match e.kind {
        LogKind::ToolResult | LogKind::Thinking | LogKind::SendOut | LogKind::RequestIn => true,
        LogKind::ReplyIn => !from_user(),
        // Another agent's failure comes with its words; an error of the turn itself has no peer.
        LogKind::Error => e.peer.is_some(),
        _ => false,
    };
    let (text, text_cut) = if cuts { cut(&e.text, max) } else { (e.text.as_str(), false) };
    if !text_cut && e.details.is_none() {
        return (Cow::Borrowed(e), false);
    }
    (Cow::Owned(LogEntry { text: text.to_string(), details: None, ..e.clone() }), text_cut)
}

/// The first line of the turn running now.
pub(super) fn running_from(st: &crate::runtime::NodeState) -> Option<u64> {
    let turn = st.running_turn()?;
    st.log.iter().find(|e| e.turn_id == Some(turn)).map(|e| e.seq)
}

pub(super) fn node_log(rt: &AgentRuntime, id: u64, asked: &LogQuery) -> ApiResult {
    let s = rt.lock();
    let st = s.nodes.get(&id).ok_or_else(|| api_err(404, format!("unknown node {id}")))?;
    let picked: Vec<&LogEntry> = match asked.part {
        LogPart::Since(since) => st.log.iter().filter(|e| e.seq >= since).collect(),
        LogPart::Last(n) => st.log[st.log.len().saturating_sub(n)..].iter().collect(),
        LogPart::Before(seq, n) => {
            let end = st.log.partition_point(|e| e.seq < seq);
            st.log[end.saturating_sub(n)..end].iter().collect()
        }
        LogPart::Only(seq) => st.log.iter().filter(|e| e.seq == seq).collect(),
    };
    // Judged on the whole log: a line here can fold into one the console got before.
    let marks: std::collections::HashMap<u64, crate::runtime::FoldMark> = if picked.is_empty() {
        Default::default()
    } else {
        crate::runtime::fold_marks(&st.log, st.running_turn()).into_iter().map(|m| (m.seq, m)).collect()
    };
    let entries: Vec<ShownEntry> = picked
        .iter()
        .map(|e| {
            let mark = marks.get(&e.seq);
            let (entry, text_cut) = asked.max_text.map_or((Cow::Borrowed(*e), false), |max| cut_entry(e, max));
            let cut = text_cut || (asked.max_text.is_some() && e.details.is_some() && !asked.without_details);
            ShownEntry { entry, folded_into: mark.map(|m| m.into), fold_kind: mark.map(|m| m.kind), cut }
        })
        .collect();
    let first_seq = st.log.first().map_or(st.log_next_seq(), |l| l.seq);
    let mut out = json!({
        "node": id,
        "entries": entries,
        "first_seq": first_seq,
        "next_seq": st.log_next_seq(),
        "reset": matches!(asked.part, LogPart::Since(since) if since < first_seq || since > st.log_next_seq()),
        "log_len": st.log.len(),
        "dropped_entries": st.dropped_entries,
    });
    if asked.paged {
        // Of the lines in memory, as everything here.
        let from = picked.first().map(|e| e.seq).or(match asked.part {
            LogPart::Since(seq) | LogPart::Before(seq, _) | LogPart::Only(seq) => Some(seq),
            LogPart::Last(_) => None,
        });
        out["older"] = from.is_some_and(|seq| st.log.first().is_some_and(|e| e.seq < seq)).into();
    }
    // The first line of the turn running now: its lines aren't judged yet, so the console gets
    // them again from here once the turn is over.
    if let Some(seq) = running_from(st) {
        out["running_from"] = seq.into();
    }
    Ok(out)
}

pub(super) fn retry_request(rt: &AgentRuntime, id: u64) -> ApiResult {
    let receipt = rt.retry_request(id).map_err(|e| api_err(409, e.to_string()))?;
    Ok(json!({ "ok": true, "request_id": receipt.request_id, "queued": receipt.queued }))
}

pub(super) fn cancel_request(rt: &AgentRuntime, id: u64) -> ApiResult {
    rt.cancel_queued(id).map_err(|e| api_err(409, e.to_string()))?;
    Ok(json!({ "ok": true }))
}

pub(super) fn node_action(rt: &AgentRuntime, id: u64, action: &str, body: &Value) -> ApiResult {
    if rt.lock().graph.node(id).is_none() {
        return Err(api_err(404, format!("대상 에이전트가 없어요 (#{id})")));
    }
    match action {
        "message" => {
            let content = body["content"].as_str().unwrap_or_default();
            if content.trim().is_empty() {
                return Err(api_err(400, "메시지를 입력해 주세요"));
            }
            // The chat box: the answer to the agent's open questions, or a new request
            // (docs/ask-user-spec.md 4.6). Without either field, the rule decides.
            let intent = if body["new_request"] == true {
                MessageIntent::NewRequest
            } else if let Some(ids) = body["answer_to"].as_array() {
                let ids: Option<Vec<u64>> = ids.iter().map(Value::as_u64).collect();
                MessageIntent::AnswerTo(ids.ok_or_else(|| api_err(400, "`answer_to` is a list of question ids"))?)
            } else {
                MessageIntent::Auto
            };
            let receipt = rt.chat_message(id, content.to_string(), intent).map_err(|e| match e.downcast_ref() {
                Some(closed @ QuestionClosed { .. }) => api_err(409, closed_message(closed)),
                None => api_err(409, e.to_string()),
            })?;
            Ok(json!({
                "ok": true,
                "request_id": receipt.request_id,
                "queued": receipt.queued,
                "answered": receipt.answered,
            }))
        }
        "stop" => {
            rt.stop_node(id);
            Ok(json!({ "ok": true }))
        }
        // `지금 전하기`: the user's words join the request it works on (steer spec 3).
        "steer" => {
            let number = |key: &str| match &body[key] {
                Value::Null => Ok(None),
                v => v.as_u64().map(Some).ok_or_else(|| api_err(400, format!("`{key}` is a request id"))),
            };
            let (request, working_on) = (number("request")?, number("working_on")?);
            let text = body["text"].as_str().unwrap_or_default();
            if request.is_none() && text.trim().is_empty() {
                return Err(api_err(400, "메시지를 입력해 주세요"));
            }
            let outcome =
                rt.steer(id, text.to_string(), request, working_on).map_err(|e| api_err(409, e.to_string()))?;
            Ok(serde_json::to_value(outcome).unwrap_or_default())
        }
        // The activity band's `[Claude로 대신하기]` and `[대신하기 그만]` (quota-routing spec 5.3).
        "standin" => match body["on"].as_bool() {
            Some(true) => {
                let runtime = rt.standin_on(id).map_err(|e| api_err(409, e))?;
                Ok(json!({ "ok": true, "runtime": runtime }))
            }
            Some(false) => {
                rt.standin_off(id).map_err(|e| api_err(409, e))?;
                Ok(json!({ "ok": true }))
            }
            None => Err(api_err(400, "`on` must be true or false")),
        },
        "retry_now" => {
            rt.retry_quota_now(id);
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

/// `POST /question/{id}/answer`: `{choice?, text?}` or `{delegate: true}`. A question closed
/// already is 409 with why and how; the same answer again succeeds.
pub(super) fn answer_question(rt: &AgentRuntime, question: u64, body: &Value) -> ApiResult {
    let answer: UserAnswer =
        serde_json::from_value(body.clone()).map_err(|e| api_err(400, format!("invalid answer: {e}")))?;
    match rt.answer_question(question, answer) {
        // A paused graph hands the answer on when it goes on (ask-user spec 4.3).
        Ok(()) => Ok(json!({ "ok": true, "question_id": question, "paused": rt.lock().paused })),
        Err(AnswerError::NotFound) => Err(api_err(404, format!("질문이 없어요 (#{question})"))),
        Err(AnswerError::Invalid(why)) => Err(api_err(400, why)),
        Err(AnswerError::Closed { reason, outcome }) => {
            Err(api_err(409, closed_message(&QuestionClosed { question, reason, outcome })))
        }
    }
}

/// The 409 for a closed question: why, and the answer it got if any (docs/ask-user-spec.md 3).
fn closed_message(closed: &QuestionClosed) -> String {
    let answer = match &closed.outcome {
        Some(AskOutcome::Answered { choice, text, .. }) => {
            [choice.as_deref(), text.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" · ")
        }
        Some(AskOutcome::Delegated) => "알아서 해 주세요".into(),
        _ => String::new(),
    };
    match answer.is_empty() {
        true => format!("질문이 이미 닫혔어요 (#{}): {}", closed.question, closed.reason),
        false => format!("질문이 이미 닫혔어요 (#{}): {} · 앞의 답: {answer}", closed.question, closed.reason),
    }
}

pub(super) fn add_agent(rt: &AgentRuntime, body: &Value) -> ApiResult {
    add_agent_with(rt, body, || {})
}

pub(crate) fn add_agent_with(rt: &AgentRuntime, body: &Value, after_unlock: impl FnOnce()) -> ApiResult {
    let runtime_name = body["runtime"].as_str().unwrap_or("claude");
    let runtime =
        Runtime::parse(runtime_name).ok_or_else(|| api_err(400, format!("unknown runtime {runtime_name:?}")))?;
    let text = |k: &str| body[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let (name, description, system_prompt, model) =
        (text("name"), text("description"), text("system_prompt"), text("model"));
    let effort = text("effort");

    let mut s = rt.lock();
    let out = s.change_graph(crate::runtime::ChangeSource::app(), |graph| {
        if let Some(raw) = body["name"].as_str() {
            graph.validate_name(raw, None).map_err(|e| api_err(409, e))?;
        }
        let x = graph.nodes.iter().map(|n| n.x).fold(f32::MAX, f32::min);
        let y = graph.nodes.iter().map(|n| n.y).fold(f32::MIN, f32::max);
        let (x, y) = if graph.nodes.is_empty() { (40.0, 40.0) } else { (x, y + NODE_H + 40.0) };
        let id = graph.add_agent(runtime, x, y);
        let node = graph.node_mut(id).expect("just added");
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
        Ok(json!({ "id": id, "name": node.name, "runtime": runtime.label() }))
    })?;
    drop(s);
    after_unlock();
    nudge(rt);
    Ok(out)
}

pub(super) fn edit_edge(rt: &AgentRuntime, body: &Value, add: bool) -> ApiResult {
    let (Some(from), Some(to)) = (body["from"].as_u64(), body["to"].as_u64()) else {
        return Err(api_err(400, "`from` and `to` ids are required"));
    };
    let mut s = rt.lock();
    s.change_graph(crate::runtime::ChangeSource::app(), |graph| {
        if add {
            graph.add_edge(from, to).map_err(|e| api_err(400, e))?;
        } else {
            let before = graph.edges.len();
            graph.edges.retain(|e| !(e.from == from && e.to == to));
            if graph.edges.len() == before {
                return Err(api_err(404, format!("no edge {from} → {to}")));
            }
        }
        Ok(())
    })?;
    drop(s);
    nudge(rt);
    Ok(json!({ "ok": true }))
}

pub(super) fn terminal_json(terminal: &TerminalRunner, since: u64) -> Value {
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
pub(crate) fn redact_log_secrets(input: &str) -> String {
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

pub(super) fn read_daemon_log(hub: &Hub, query: &[(String, String)]) -> ApiResult {
    let limit = query_get(query, "lines").and_then(|s| s.parse::<usize>().ok()).unwrap_or(100).clamp(1, 500);
    let root = hub.store.root();
    Ok(json!({
        "path": crate::daemon_log::path(root).display().to_string(),
        "lines": crate::daemon_log::tail(root, limit),
    }))
}

pub(super) fn allowed_attachment_roots(hub: &Hub) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    // The attachments folder, the fallback (and old) one, and the old Windows one.
    for dir in crate::attachments::attachment_roots().into_iter().chain(crate::attachments::legacy_windows_dir()) {
        if let Ok(att) = dir.canonicalize()
            && !roots.contains(&att)
        {
            roots.push(att);
        }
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

pub(super) fn content_type_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

pub(super) fn read_allowed_attachment_bytes(
    hub: &Hub,
    query: &[(String, String)],
) -> Result<(Vec<u8>, &'static str), (u16, String)> {
    let raw_path = query_get(query, "path")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| api_err(400, "`path` query parameter is required"))?;
    if raw_path.chars().any(char::is_control) {
        return Err(api_err(400, "invalid attachment path"));
    }
    let canonical = canonicalize_attachment_path_with(raw_path, Path::canonicalize)?;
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

fn canonicalize_attachment_path_with(
    raw_path: &str,
    canonicalize: impl FnOnce(&Path) -> std::io::Result<PathBuf>,
) -> Result<PathBuf, (u16, String)> {
    if crate::attachments::is_network_or_device_path(raw_path) {
        return Err(api_err(400, "invalid attachment path"));
    }
    canonicalize(Path::new(raw_path)).map_err(|e| api_err(404, format!("attachment not found: {e}")))
}

pub(super) fn upload_attachment(body: &Value) -> ApiResult {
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

pub(super) fn decode_base64(input: &str) -> Result<Vec<u8>, &'static str> {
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

#[cfg(test)]
mod attachment_path_tests {
    use super::*;

    #[test]
    fn network_attachment_paths_are_rejected_before_canonicalization() {
        let calls = std::cell::Cell::new(0);
        for raw in [r"\\server\share\a.png", "//server/share/a.png", r"\??\UNC\server\share\a.png"] {
            let result = canonicalize_attachment_path_with(raw, |_| {
                calls.set(calls.get() + 1);
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            });
            assert_eq!(result, Err(api_err(400, "invalid attachment path")), "{raw:?}");
        }
        assert_eq!(calls.get(), 0);
        let result = canonicalize_attachment_path_with("a.png", |_| {
            calls.set(calls.get() + 1);
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        });
        assert_eq!(result.unwrap_err().0, 404);
        assert_eq!(calls.get(), 1);
    }
}

#[cfg(test)]
mod model_catalog_tests {
    use super::*;

    #[test]
    fn model_catalog_route_needs_no_hub_or_active_graph() {
        let value = route(
            || panic!("model catalogs must work without accessing a hub or an active graph"),
            &tiny_http::Method::Get,
            &["api", "models"],
            &[],
            &Value::Null,
        )
        .unwrap();
        let catalog: crate::model::ModelCatalog = serde_json::from_value(value).unwrap();
        for list in [catalog.codex, catalog.agy] {
            if let Some((id, _)) = list.models.first() {
                assert!(id.is_empty());
            } else {
                assert!(list.pending);
            }
        }
    }

    #[test]
    fn model_catalog_route_requires_the_same_bearer_auth_as_other_apis() {
        let request = |token: Option<&str>, path: &str| -> tiny_http::Request {
            let mut request = tiny_http::TestRequest::new().with_path(path);
            if let Some(token) = token {
                request = request.with_header(tiny_http::Header::from_bytes("Authorization", token).unwrap());
            }
            request.into()
        };
        let allowed = |request| super::super::server::authorized(&request, "secret");
        assert!(!allowed(request(None, "/api/models")));
        assert!(!allowed(request(Some("Bearer wrong"), "/api/models")));
        assert!(!allowed(request(None, "/api/models?token=secret")));
        assert!(allowed(request(Some("Bearer secret"), "/api/models")));
    }
}

#[cfg(test)]
mod unlimited_tests {
    use super::*;

    #[test]
    fn unlimited_mirror_and_state_keep_total_turn_limit_numeric() {
        let rt = AgentRuntime::inert();
        let mut graph = crate::model::Graph::default();
        graph.limits.set_value(crate::model::LimitKind::TotalTurns, 200);
        graph.limits.set_unlimited(crate::model::LimitKind::TotalTurns, true);
        rt.sync_graph(&graph);
        let mirror = mirror_json(&rt, &json!({}));
        assert_eq!(mirror["max_total_turns"].as_u64(), Some(u64::from(crate::model::UNLIMITED)));
        assert_eq!(mirror["graph"]["limits"]["max_total_turns_before"], 200);
        let terminal = TerminalRunner::new(std::env::temp_dir());
        let state = state_json(&rt, &terminal, "unlimited");
        assert_eq!(state["max_total_turns"].as_u64(), Some(u64::from(crate::model::UNLIMITED)));
    }
}

#[cfg(test)]
mod graph_change_tests {
    use super::*;

    #[test]
    fn app_routes_record_add_edge_archive_and_restore_once_per_actual_change() {
        let rt = AgentRuntime::inert();
        let a = add_agent(&rt, &json!({"name":"a"})).unwrap()["id"].as_u64().unwrap();
        let b = add_agent(&rt, &json!({"name":"b"})).unwrap()["id"].as_u64().unwrap();
        assert_eq!(rt.lock().graph_history.entries().len(), 2);
        edit_edge(&rt, &json!({"from":a,"to":b}), true).unwrap();
        assert_eq!(rt.lock().graph_history.entries().len(), 3);
        edit_edge(&rt, &json!({"from":a,"to":b}), false).unwrap();
        assert_eq!(rt.lock().graph_history.entries().len(), 4);
        rt.set_archived(b, true);
        assert_eq!(rt.lock().graph_history.entries().len(), 5);
        let rev = rt.lock().graph_rev;
        rt.set_archived(b, true);
        assert_eq!(rt.lock().graph_rev, rev);
        rt.set_archived(b, false);
        let s = rt.lock();
        assert_eq!(s.graph_history.entries().len(), 6);
        assert!(
            s.graph_history
                .entries()
                .iter()
                .all(|entry| entry.source.by == crate::runtime::ChangeAuthor::App && !entry.source.editor_save)
        );
    }
}
