//! Claude CLI & Codex CLI subprocess execution and streaming JSON event parsing.

use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::model::Runtime as Rt;

use super::scheduler::{Ev, StderrTail, TurnJob, TurnOutcome, configure_no_window};
use super::{AgentRuntime, LogKind, OUR_TOOLS as BASE_TOOLS, retained, short};

/// Complete graph tool registry shared by CLI allowlists and ACP permissions.
pub(super) const OUR_TOOLS: [&str; BASE_TOOLS.len() + 6] = {
    let mut tools = [""; BASE_TOOLS.len() + 6];
    let mut i = 0;
    while i < BASE_TOOLS.len() {
        tools[i] = BASE_TOOLS[i];
        i += 1;
    }
    tools[i] = "spawn_group";
    tools[i + 1] = "archive_group";
    tools[i + 2] = "peek_log";
    tools[i + 3] = "create_graph";
    tools[i + 4] = "get_graph";
    tools[i + 5] = "edit_graph";
    tools
};

impl AgentRuntime {
    /// Reads the CLI's JSON event stream until it exits.
    pub(super) fn drive_cli(&self, id: u64, seq: u64, runtime: Rt, mut child: Child, prompt: String) -> TurnOutcome {
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let err_tail = StderrTail::spawn(child.stderr.take());
        // Registered before anything can block, so a stop always finds the process to kill.
        let child = self.register_process(id, seq, child);
        // The prompt goes in on its own thread: a CLI that writes a lot before reading its input
        // would otherwise fill the stdout pipe while we wait to finish writing (deadlock).
        if let Some(mut stdin) = stdin {
            std::thread::spawn(move || {
                stdin.write_all(prompt.as_bytes()).ok();
            });
        }

        let mut out = TurnOutcome::default();
        let mut last_touch = Instant::now();
        let mut ended = false;
        // A Claude session with background work answers what that work left queued (a task
        // notification) before our prompt, with a result of its own that asked nothing of the
        // model. Such a result is not the end of our turn.
        let mut only_notices = false;
        let lines = stdout.map(|stdout| {
            let (tx, rx) = std::sync::mpsc::channel::<String>();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            rx
        });
        if let Some(lines) = lines {
            loop {
                // After the turn's end the CLI may still go on (another queued turn): what it
                // says next is taken in, and the last answer counts. Don't wait for EOF beyond a
                // short quiet spell: a background job the agent started (a dev server, a hung
                // shell) can hold stdout open forever and the next request would never run.
                let line = if ended { lines.recv_timeout(TURN_END_QUIET).ok() } else { lines.recv().ok() };
                let Some(line) = line else { break };
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let notice = runtime == Rt::ClaudeCli && is_claude_notice_result(&v);
                if is_turn_end(runtime, &v) {
                    if notice {
                        only_notices |= !ended;
                    } else {
                        ended = true;
                        only_notices = false;
                    }
                }
                let events = match runtime {
                    Rt::ClaudeCli => parse_claude(&v),
                    Rt::CodexCli | Rt::Agy => parse_codex(&v),
                };
                if !self.apply_turn_events(id, seq, events, &mut out, &mut last_touch) {
                    break;
                }
            }
        }
        if only_notices && !ended && out.error.is_none() {
            // The CLI stopped after answering only what background work left queued: our prompt
            // got no answer. Not an empty reply that closes the request.
            out.error = Some("CLI가 요청에 답하기 전에 끝났어요 (백그라운드 작업 알림만 처리함)".into());
        }

        let status = if ended {
            // Give the CLI a moment to exit on its own, then end it and whatever it left running.
            let deadline = Instant::now() + TURN_END_EXIT_GRACE;
            let exited = loop {
                match child.lock().unwrap().try_wait() {
                    Ok(Some(st)) => break Some(st),
                    Ok(None) if Instant::now() < deadline => {}
                    _ => break None,
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            let mut tree = child.lock().unwrap();
            // Also ends descendants of a CLI that did exit (the Job / process group still holds them).
            tree.kill().ok();
            match exited {
                Some(st) => Ok(st),
                None => {
                    tree.wait().ok();
                    // Killed by us after a finished turn: not a failure.
                    return out;
                }
            }
        } else {
            child.lock().unwrap().wait()
        };
        out.cut_off = status.as_ref().is_ok_and(super::proc::ended_from_outside);
        if out.error.is_none()
            && let Ok(st) = status
            && !st.success()
        {
            out.error = Some(format!("프로세스 종료 코드 {:?}\n{}", st.code(), err_tail.text()));
        }
        out
    }
}

/// After the turn's end, how long the CLI may stay quiet before what it still prints is no longer
/// waited for (it normally exits at once).
const TURN_END_QUIET: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(3) };

/// A Claude `result` that asked nothing of the model: the CLI's own "No response requested." to a
/// notification from background work, not to a prompt.
pub(super) fn is_claude_notice_result(v: &Value) -> bool {
    if v["type"] != "result" || v["is_error"] == true {
        return false;
    }
    let u = &v["usage"];
    let tokens: u64 = ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
        .iter()
        .map(|k| u[*k].as_u64().unwrap_or(0))
        .sum();
    // Not the cost: `total_cost_usd` adds up over the run, so a notice after an answer carries it.
    tokens == 0 && v["result"].as_str().is_some_and(|r| r.trim() == CLAUDE_NO_RESPONSE)
}

/// The text Claude Code puts in place of an answer when nothing was asked (a background task's
/// notification): never a turn's answer.
const CLAUDE_NO_RESPONSE: &str = "No response requested.";

/// How long a CLI may linger after its final event before it (and its leftovers) are ended.
const TURN_END_EXIT_GRACE: Duration = if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(10) };

/// The CLI's own "this turn is finished" event: Claude's `result`, Codex's `turn.completed` / `turn.failed`.
pub(super) fn is_turn_end(runtime: Rt, v: &Value) -> bool {
    match runtime {
        Rt::ClaudeCli => v["type"] == "result",
        Rt::CodexCli | Rt::Agy => matches!(v["type"].as_str(), Some("turn.completed" | "turn.failed")),
    }
}

/// A file that exists for one turn (the MCP config), removed when the turn ends.
pub(super) struct TurnFile(pub(super) PathBuf);

impl Drop for TurnFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

/// The CLI to start: the file the health check finds too (a `.exe`, or the `.cmd`/`.bat` shim
/// npm installs), so what is checked is what runs.
fn launcher(job: &TurnJob) -> PathBuf {
    job.program
        .clone()
        .or_else(|| super::health::executable(job.node.runtime))
        .unwrap_or_else(|| PathBuf::from(super::health::program(job.node.runtime)))
}

/// A Windows batch shim (`claude.cmd`). It is started directly, but cmd.exe reads its command
/// line: nothing multi-line or full of quotes and `&` may go there.
fn is_batch(program: &Path) -> bool {
    program
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// Starts the turn's CLI and writes the prompt to it. The returned files must outlive the
/// process.
/// Starts the turn's CLI. Returns it with the text for its stdin (written by `drive_cli` once the
/// process is registered) and the files that must outlive it.
pub(super) fn spawn_cli(job: &TurnJob) -> anyhow::Result<(Child, String, Vec<TurnFile>)> {
    let workdir = &job.workdir;
    anyhow::ensure!(!workdir.as_os_str().is_empty(), "{}", super::health::NO_FOLDER);
    anyhow::ensure!(workdir.is_dir(), "작업 폴더가 없어요: {}", workdir.display());

    let program = launcher(job);
    let mut files = Vec::new();
    let (mut cmd, prompt) = match job.node.runtime {
        Rt::ClaudeCli => {
            let mcp = write_turn_file(job, "mcp.json", &claude_mcp_config(job))?;
            let built = build_claude_command(job, &program, &mcp.0);
            files.push(mcp);
            built
        }
        Rt::CodexCli => {
            // A stand-in CLI isn't checked: it would answer like Codex only by accident.
            let guards = if job.program.is_some() || cfg!(test) {
                super::codex_guard::stand_in()
            } else {
                super::codex_guard::guards_for(&program)
            };
            build_codex_command_with(job, &program, &guards)
        }
        Rt::Agy => anyhow::bail!("Antigravity는 ACP로 실행돼요"),
    };

    cmd.current_dir(workdir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    super::proc::tree_command(&mut cmd);

    let child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("{} 실행 실패 ({}): {e}", job.node.runtime.label(), program.display()))?;
    Ok((child, prompt, files))
}

/// Claude's MCP config: the token goes in a header, not the URL.
fn claude_mcp_config(job: &TurnJob) -> String {
    let (url, token) = match job.mcp_url.rsplit_once('/') {
        Some((base, token)) if base.ends_with("/mcp") => (base, token),
        _ => (job.mcp_url.as_str(), ""),
    };
    let headers = if token.is_empty() { json!({}) } else { json!({ "Authorization": format!("Bearer {token}") }) };
    json!({ "mcpServers": { "graph": { "type": "http", "url": url, "headers": headers } } }).to_string()
}

/// Where this process keeps its turns' files: `<store root>/turns/<pid>`, next to the token it
/// protects rather than in a shared temp folder. Set by the daemon to its store; otherwise the
/// default store.
static TURN_ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Puts turn files under `store_root` (the daemon's store).
pub(crate) fn set_turn_files_root(store_root: &Path) {
    *TURN_ROOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(store_root.to_path_buf());
}

/// The store this process works for (the daemon's, else the default one).
pub(super) fn store_root() -> PathBuf {
    // Tests run side by side and delete their own stores: turn files stay out of those.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("aig-test-store-{}", std::process::id()));
    }
    TURN_ROOT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| crate::store::Store::open_default().root().to_path_buf())
}

fn turns_dir() -> PathBuf {
    store_root().join("turns").join(std::process::id().to_string())
}

/// What Claude must not use for `node`, as `--disallowedTools` rules (a deny wins over the user's
/// own allow rules in ~/.claude). Its own question tool never; a read-only node can't edit or run anything, nor read the
/// store, where the tokens are; a node without the web can't search or fetch.
pub(super) fn claude_denied_tools(node: &crate::model::AgentNode, store_root: &Path) -> Vec<String> {
    // Nobody can answer it in a run that only gives output; `ask` asks (ask-user spec 1.6).
    let mut denied = vec!["AskUserQuestion".to_string()];
    if !node.allow_shell {
        denied.extend(["Edit", "Write", "Bash", "NotebookEdit", "MultiEdit"].map(String::from));
        for path in claude_path_patterns(store_root) {
            for tool in ["Read", "Glob", "Grep"] {
                denied.push(format!("{tool}({path})"));
            }
        }
    }
    if !node.allow_web {
        denied.extend(["WebSearch", "WebFetch"].map(String::from));
    }
    denied
}

/// `dir` and everything in it as Claude path rules (`//` starts an absolute path). Windows gets
/// both spellings Claude may use for a drive path.
fn claude_path_patterns(dir: &Path) -> Vec<String> {
    let p = dir.display().to_string().replace('\\', "/");
    let p = p.trim_start_matches("//?/").trim_end_matches('/').to_string();
    let mut out = vec![format!("/{}/**", if p.starts_with('/') { p.clone() } else { format!("/{p}") })];
    if let Some((drive, rest)) = p.split_once(":/")
        && drive.len() == 1
    {
        out.push(format!("//{}/{rest}/**", drive.to_ascii_lowercase()));
    }
    out
}

/// Writes `contents` to a file of this turn, readable only by this user.
fn write_turn_file(job: &TurnJob, name: &str, contents: &str) -> anyhow::Result<TurnFile> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = turns_dir();
    let path = dir.join(format!("{}-{seq}-{name}", job.node.id));
    write_private(&dir, &path, contents)
        .map_err(|e| anyhow::anyhow!("임시 파일을 쓰지 못했어요 ({}): {e}", path.display()))?;
    Ok(TurnFile(path))
}

/// Creates `path` in `dir` so only this user can read it (0600 in a 0700 folder on Unix).
pub(super) fn write_private(dir: &Path, path: &Path, contents: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        open.mode(0o600);
    }
    open.open(path)?.write_all(contents.as_bytes())
}

/// Removes the turn folders of processes that are gone (a crash leaves them behind); a running
/// process's folder is left alone. Called when the daemon starts.
pub(crate) fn clean_stale_turn_files(store_root: &Path) {
    let Ok(entries) = std::fs::read_dir(store_root.join("turns")) else { return };
    for e in entries.flatten() {
        let alive = e
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|pid| pid == std::process::id() || super::proc::pid_alive(pid));
        if !alive {
            std::fs::remove_dir_all(e.path()).ok();
        }
    }
}

/// Claude's command and the text for its stdin. The system prompt goes in a flag, except
/// through a batch shim, where it can't be on the command line: then the first turn carries it
/// in the prompt, as Codex's always does.
pub(super) fn build_claude_command(job: &TurnJob, program: &Path, mcp_config: &Path) -> (Command, String) {
    let n = &job.node;
    let mut cmd = Command::new(program);
    let mut tools: Vec<String> = OUR_TOOLS.iter().map(|t| format!("mcp__graph__{t}")).collect();
    tools.extend(["Read", "Glob", "Grep"].map(String::from));
    if n.allow_web {
        tools.extend(["WebSearch", "WebFetch"].map(String::from));
    }
    if n.allow_shell {
        tools.extend(["Edit", "Write", "Bash"].map(String::from));
    }

    cmd.args(["-p", "--output-format", "stream-json", "--verbose", "--strict-mcp-config"])
        .arg("--mcp-config")
        .arg(mcp_config)
        .args(["--permission-mode", if n.allow_shell { "acceptEdits" } else { "default" }])
        .arg("--allowedTools")
        .arg(tools.join(","));
    let denied = claude_denied_tools(n, &store_root());
    if !denied.is_empty() {
        cmd.arg("--disallowedTools").arg(denied.join(","));
    }
    let user_prompt = job.prompt_with_image_guidance();
    let prompt = if !is_batch(program) {
        // Given the current system prompt every turn: no setup note, no drawing guide.
        cmd.arg("--append-system-prompt").arg(&job.system);
        user_prompt
    } else if job.first_turn && !job.system.trim().is_empty() {
        format!("{}\n\n===\n\n{}", job.system, user_prompt)
    } else {
        job.with_setup_note(user_prompt)
    };
    if !n.model.trim().is_empty() {
        cmd.args(["--model", n.model.trim()]);
    }
    if let Some(effort) = crate::capabilities::cli_effort(n.runtime, &n.effort) {
        cmd.args(["--effort", effort]);
    }
    if let Some(sid) = &job.session {
        cmd.args(["--resume", sid]);
    }
    (cmd, prompt)
}

/// Codex's command without guard settings, as for a CLI that wasn't checked.
#[cfg(test)]
pub(super) fn build_codex_command(job: &TurnJob, program: &Path) -> (Command, String) {
    build_codex_command_with(job, program, &super::codex_guard::stand_in())
}

/// Codex's command and the text for its stdin. `guards`: which of the app's permission settings
/// this Codex takes (`docs/security-gaps-spec.md` 2); only those are passed.
pub(super) fn build_codex_command_with(
    job: &TurnJob,
    program: &Path,
    guards: &super::health::Guards,
) -> (Command, String) {
    let n = &job.node;
    let mut cmd = Command::new(program);
    let sandbox = if n.runs_without_sandbox() {
        "danger-full-access"
    } else if n.allow_shell {
        "workspace-write"
    } else {
        "read-only"
    };
    let model = if n.model.trim().is_empty() { n.runtime.default_model() } else { n.model.trim() };

    cmd.arg("exec");
    if let Some(sid) = &job.session {
        cmd.args(["resume", sid]);
    }
    cmd.args(["--json", "--skip-git-repo-check"])
        .arg("-c")
        .arg(format!("sandbox_mode=\"{sandbox}\""))
        .arg("-c")
        .arg("approval_policy=\"never\"")
        .args(super::codex_guard::guard_args(n, guards, &store_root()))
        .arg("-c")
        .arg(format!("mcp_servers.graph.url=\"{}\"", job.mcp_url));
    for t in OUR_TOOLS {
        cmd.arg("-c").arg(format!("mcp_servers.graph.tools.{t}.approval_mode=\"approve\""));
    }
    if !model.is_empty() {
        cmd.args(["-m", model]);
    }
    if let Some(effort) = crate::capabilities::cli_effort(n.runtime, &n.effort) {
        cmd.arg("-c").arg(format!("model_reasoning_effort=\"{effort}\""));
    }
    // Both `exec` and `exec resume` accept repeated -i flags in their own option scope.
    for image in job.image_paths() {
        cmd.arg("-i").arg(image);
    }
    // `exec --image` is variadic, so terminate options before the stdin prompt marker.
    cmd.args(["--", "-"]);

    // Codex has no system-prompt flag; the first turn carries it.
    let user_prompt = job.prompt_with_image_guidance();
    let prompt = if job.first_turn {
        format!("{}\n\n===\n\n{}", job.system, user_prompt)
    } else {
        job.with_setup_note(user_prompt)
    };
    (cmd, prompt)
}

/// How much of a command the log keeps: its row shows one line, opening it shows the rest.
const COMMAND_CHARS: usize = 2000;

pub(super) fn tool_brief(name: &str, input: &Value) -> String {
    let brief = call_brief(name, input);
    // A request sent for another open request than the turn's says which (reply-rules spec 2.4).
    let id = |key: &str| input[key].as_u64().or_else(|| input[key].as_str().and_then(|s| s.trim().parse().ok()));
    match (name.strip_prefix("mcp__graph__").unwrap_or(name), id("for_request")) {
        ("send_message" | "post_group", Some(r)) => format!("{brief} → req {r}"),
        _ => brief,
    }
}

fn call_brief(name: &str, input: &Value) -> String {
    let name = name.strip_prefix("mcp__graph__").unwrap_or(name);
    let pick = |keys: &[&str]| keys.iter().find_map(|key| input[*key].as_str());
    let path = pick(&["file_path", "path", "file", "target_file", "TargetFile", "AbsolutePath"]);
    match name.to_ascii_lowercase().as_str() {
        "bash" | "powershell" | "shell" | "run_command" | "command" | "exec_command" => {
            if let Some(cmd) = pick(&["command", "cmd", "CommandLine"]) {
                return format!("$ {}", short(cmd, COMMAND_CHARS));
            }
        }
        "read" | "read_file" | "view_file" => {
            if let Some(path) = path {
                return format!("Read {}", short(path, 160));
            }
        }
        "edit" | "write" | "write_file" | "edit_file" | "replace_file_content" | "multiedit" => {
            if let Some(path) = path {
                return format!("Edit {}", short(path, 160));
            }
        }
        "send_message" => {
            if let Some(to) = pick(&["target", "to", "recipient"]) {
                return format!("→ {to}: {}", short(input["content"].as_str().unwrap_or(""), 140));
            }
        }
        "notify" => {
            if let Some(to) = pick(&["target", "to"]) {
                return format!("→ {to} (알림): {}", short(input["content"].as_str().unwrap_or(""), 140));
            }
        }
        "ask" => {
            if let Some(question) = input["question"].as_str() {
                let head = if input["to"] == "user" { "사용자에게 질문" } else { "질문" };
                return format!("{head}: {}", short(question, 140));
            }
        }
        "reply_message" => {
            if let Some(id) = input["request_id"].as_u64() {
                return format!("↩ req {id}: {}", short(input["content"].as_str().unwrap_or(""), 140));
            }
        }
        "cancel_request" => {
            if let Some(id) = input["request_id"].as_u64() {
                // Only asked to stop waiting: the work may go on (reply-rules spec 3.4).
                let head = if input["stop_waiting"] == true {
                    format!("✕ req {id} (기다리지 않기)")
                } else {
                    format!("✕ req {id}")
                };
                return match input["reason"].as_str().filter(|r| !r.trim().is_empty()) {
                    Some(reason) => format!("{head}: {}", short(reason, 140)),
                    None => head,
                };
            }
        }
        "drawing_guide" => return "그리는 법 읽기".into(),
        "edit_graph" => {
            if let Some(changes) = input["changes"].as_array() {
                let one = |c: &Value| {
                    let op = c["op"].as_str().unwrap_or("?");
                    let pick = |k: &str| c[k].as_str().or_else(|| c[k].as_u64().map(|_| "#")).unwrap_or("");
                    match op {
                        "add_edge" | "remove_edge" => format!("{op} {} → {}", pick("from"), pick("to")),
                        "add_agent" => format!("{op} {}", pick("name")),
                        _ => format!("{op} {}", pick("agent")),
                    }
                };
                let list: Vec<String> = changes.iter().take(4).map(one).collect();
                let more = changes.len().saturating_sub(4);
                let tail = if more > 0 { format!(" 외 {more}개") } else { String::new() };
                return short(&format!("edit_graph: {}{tail}", list.join(" · ")), 300);
            }
        }
        _ => {}
    }
    let args = match input {
        Value::Object(m) if m.len() == 1 => {
            m.values().next().map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_default()
        }
        Value::Null => String::new(),
        v => v.to_string(),
    };
    format!("{name}({})", short(&args, 160))
}

pub(super) fn parse_claude(v: &Value) -> Vec<Ev> {
    let mut out = Vec::new();
    match v["type"].as_str() {
        Some("system") if v["subtype"] == "init" => {
            if let Some(sid) = v["session_id"].as_str() {
                out.push(Ev::Session(sid.to_string()));
            }
        }
        Some("assistant") => parse_claude_assistant(v, &mut out),
        Some("user") => parse_claude_user(v, &mut out),
        Some("result") => parse_claude_result(v, &mut out),
        Some("rate_limit_event") => {
            let info = &v["rate_limit_info"];
            crate::quota::record_claude_rate_limit(info);
            if info["status"] == "rejected" && info["isUsingOverage"] != true {
                out.push(Ev::ClaudeQuotaRejected(crate::quota::ClaudeRejection {
                    rate_limit_type: info["rateLimitType"].as_str().map(String::from),
                    resets_at: info["resetsAt"].as_i64(),
                }));
            } else if matches!(info["status"].as_str(), Some("allowed" | "allowed_warning"))
                || (info["status"] == "rejected" && info["isUsingOverage"] == true)
            {
                out.push(Ev::ClaudeQuotaAllowed);
            }
        }
        _ => {}
    }
    out
}

fn parse_claude_assistant(v: &Value, out: &mut Vec<Ev>) {
    let synthetic = v["message"]["model"] == "<synthetic>";
    // A subagent's answer (its `parent_tool_use_id` names the call it belongs to) can be another
    // model's than the agent's own.
    if !synthetic
        && v["parent_tool_use_id"].is_null()
        && let Some(model) = v["message"]["model"].as_str().map(str::trim).filter(|m| !m.is_empty())
    {
        out.push(Ev::Model(model.to_string()));
    }
    for b in v["message"]["content"].as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => {
                let t = b["text"].as_str().unwrap_or_default();
                if synthetic && t.trim() == CLAUDE_NO_RESPONSE {
                    continue;
                }
                if !t.trim().is_empty() {
                    // The CLI's own words (a usage limit, say) are not the model answering.
                    out.push(if synthetic { Ev::CliText(t.to_string()) } else { Ev::Text(t.to_string()) });
                }
            }
            Some("thinking") => {
                let t = b["thinking"].as_str().unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(Ev::Log(LogKind::Thinking, retained(t, 4096)));
                }
            }
            Some("tool_use") => {
                let name = b["name"].as_str().unwrap_or("tool");
                let call = Ev::tool(name, tool_brief(name, &b["input"]), b["id"].as_str());
                out.push(call.with_note(b["input"]["description"].as_str()));
            }
            _ => {}
        }
    }
}

fn parse_claude_user(v: &Value, out: &mut Vec<Ev>) {
    for b in v["message"]["content"].as_array().into_iter().flatten() {
        if b["type"] != "tool_result" {
            continue;
        }
        let text = match &b["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
            other => other.to_string(),
        };
        out.push(Ev::tool_result(&text, b["is_error"] == true, b["tool_use_id"].as_str()));
    }
}

fn parse_claude_result(v: &Value, out: &mut Vec<Ev>) {
    if let Some(sid) = v["session_id"].as_str() {
        out.push(Ev::Session(sid.to_string()));
    }
    let cost = v["total_cost_usd"].as_f64();
    let u = &v["usage"];
    let tok = |k: &str| u[k].as_u64().unwrap_or(0);
    let input = tok("input_tokens") + tok("cache_read_input_tokens") + tok("cache_creation_input_tokens");
    let output = tok("output_tokens");
    // A notice result used nothing, and its cost (0) is not the session's running total: taking it
    // as one would count the session's earlier cost again at the next result.
    if (input > 0 || output > 0 || cost.is_some()) && !is_claude_notice_result(v) {
        out.push(Ev::ClaudeUsage {
            session: v["session_id"].as_str().map(String::from),
            input,
            output,
            cumulative: cost,
        });
    }
    if v["is_error"] == true {
        if v["api_error_status"].as_u64() == Some(429)
            || v["api_error_type"] == "rate_limit_error"
            || v["error"]["type"] == "rate_limit_error"
        {
            out.push(Ev::ClaudeQuotaRejected(crate::quota::ClaudeRejection::default()));
        }
        let msg = v["result"].as_str().unwrap_or("error").to_string();
        out.push(Ev::Failed(msg));
    } else if let Some(r) = v["result"].as_str()
        && !is_claude_notice_result(v)
    {
        out.push(Ev::Final(r.to_string()));
    }
}

pub(super) fn parse_codex(v: &Value) -> Vec<Ev> {
    let mut out = Vec::new();
    match v["type"].as_str() {
        Some("thread.started") => {
            if let Some(sid) = v["thread_id"].as_str() {
                out.push(Ev::Session(sid.to_string()));
            }
        }
        // The call shows while it runs; its result comes with the same id.
        Some("item.started") => out.extend(codex_call(&v["item"])),
        Some("item.completed") => parse_codex_item(&v["item"], &mut out),
        Some("turn.completed") => {
            let u = &v["usage"];
            let input = u["input_tokens"].as_u64();
            let output = u["output_tokens"].as_u64();
            if input.is_some() || output.is_some() {
                let i = input.unwrap_or(0);
                let o = output.unwrap_or(0);
                out.push(Ev::summary(format!("턴 종료 · 입력 {i} / 출력 {o} 토큰"), i, o, None));
                out.push(Ev::Usage { input: i, output: o, cost: None });
            }
        }
        Some("turn.failed") => {
            let msg = v["error"]["message"].as_str().map(String::from).unwrap_or_else(|| v["error"].to_string());
            out.push(Ev::Failed(short(&msg, 500)));
        }
        Some("error") => {
            out.push(Ev::Failed(short(v["message"].as_str().unwrap_or("error"), 500)));
        }
        _ => {}
    }
    out
}

/// The log entry of a command or tool call: the same one when it starts and when it is done, as
/// older versions of Codex only report the end. [`apply_events_to_node`] logs it once.
///
/// [`apply_events_to_node`]: super::scheduler::apply_events_to_node
fn codex_call(it: &Value) -> Option<Ev> {
    let (name, line) = match it["type"].as_str()? {
        "command_execution" => {
            let cmd = it["command"].as_str().unwrap_or_default();
            ("Bash", format!("$ {}", short(cmd, COMMAND_CHARS)))
        }
        "mcp_tool_call" => {
            let tool = it["tool"].as_str().unwrap_or("tool");
            (tool, tool_brief(tool, &it["arguments"]))
        }
        _ => return None,
    };
    Some(Ev::tool(name, line, it["id"].as_str()))
}

fn parse_codex_item(it: &Value, out: &mut Vec<Ev>) {
    let call = it["id"].as_str();
    match it["type"].as_str() {
        Some("agent_message") => {
            let t = it["text"].as_str().unwrap_or_default();
            if !t.trim().is_empty() {
                out.push(Ev::Text(t.to_string()));
            }
        }
        Some("reasoning") => {
            let t = it["text"].as_str().unwrap_or_default();
            if !t.trim().is_empty() {
                out.push(Ev::Log(LogKind::Thinking, retained(t, 4096)));
            }
        }
        Some("command_execution") => {
            out.extend(codex_call(it));
            let o = it["aggregated_output"].as_str().unwrap_or_default();
            let failed = it["exit_code"].as_i64().is_some_and(|c| c != 0)
                || matches!(it["status"].as_str(), Some("failed" | "declined"));
            // Also without output: it says that the command is done.
            out.push(Ev::tool_result(o, failed, call));
        }
        Some("mcp_tool_call") => {
            out.extend(codex_call(it));
            if it["status"] == "failed" {
                out.push(Ev::tool_result(&it["error"].to_string(), true, call));
            } else {
                let result = &it["result"];
                let text = match result["content"].as_array() {
                    Some(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
                    None if result.is_null() => String::new(),
                    None => result.as_str().map(String::from).unwrap_or_else(|| result.to_string()),
                };
                out.push(Ev::tool_result(&text, false, call));
            }
        }
        Some("file_change") => {
            let files: Vec<String> = it["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| format!("{} {}", c["kind"].as_str().unwrap_or(""), c["path"].as_str().unwrap_or("")))
                .collect();
            out.push(Ev::tool("Edit", format!("파일 변경: {}", files.join(", ")), call));
            out.push(Ev::tool_result("", it["status"] == "failed", call));
        }
        Some("error") => {
            let m = it["message"].as_str().unwrap_or_default();
            out.push(Ev::Log(LogKind::System, short(m, 300)));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{AgentNode, Runtime};

    use super::{TurnJob, build_claude_command, build_codex_command};

    /// npm installs `claude.cmd`. A system prompt with newlines, `&`, quotes and `%` must not
    /// reach cmd.exe's command line, and the turn must still run.
    #[cfg(windows)]
    #[test]
    fn a_batch_shim_runs_a_turn_whose_system_prompt_has_newlines_ampersands_and_quotes() {
        use std::io::Read as _;
        let dir = std::env::temp_dir().join(format!("aig-shim-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let shim = dir.join("claude.cmd");
        std::fs::write(
            &shim,
            "@echo off\r\nmore > \"%~dp0stdin.txt\"\r\necho %* > \"%~dp0args.txt\"\r\necho {\"type\":\"result\",\"subtype\":\"success\",\"result\":\"ok\"}\r\n",
        )
        .unwrap();
        let system = "Rule 1\nA & B \"quoted\" | <x> %PATH% ^caret";
        let job = TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode { runtime: Runtime::ClaudeCli, ..AgentNode::default() },
            workdir: dir.clone(),
            session: None,
            first_turn: true,
            mcp_url: "http://127.0.0.1:1/mcp/test".into(),
            system: system.into(),
            prompt: "hello".into(),
            program: Some(shim),
            turn_seq: 0,
        };
        let (mut child, prompt, files) = super::spawn_cli(&job).expect("the shim starts");
        let mut stdin = child.stdin.take().unwrap();
        std::thread::spawn(move || {
            use std::io::Write as _;
            stdin.write_all(prompt.as_bytes()).ok();
        });
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        assert!(child.wait().unwrap().success());
        assert!(out.contains("\"result\":\"ok\""), "the turn ran: {out}");

        let stdin = std::fs::read_to_string(dir.join("stdin.txt")).unwrap();
        assert!(stdin.contains("A & B \"quoted\" | <x> %PATH% ^caret") && stdin.contains("hello"), "{stdin}");
        let args = std::fs::read_to_string(dir.join("args.txt")).unwrap();
        assert!(
            !args.contains("A & B") && !args.contains("Rule 1"),
            "the system prompt stays off the command line: {args}"
        );
        assert!(args.contains("--mcp-config"));
        assert!(files.iter().all(|f| f.0.is_file()), "the MCP config exists while the turn runs");
        let paths: Vec<_> = files.iter().map(|f| f.0.clone()).collect();
        drop(files);
        assert!(paths.iter().all(|p| !p.exists()), "and is removed after");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn claudes_mcp_config_carries_the_token_in_a_header_not_the_url() {
        let job = TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode::default(),
            workdir: ".".into(),
            session: None,
            first_turn: true,
            mcp_url: "http://127.0.0.1:9/mcp/sekret".into(),
            system: String::new(),
            prompt: String::new(),
            program: None,
            turn_seq: 0,
        };
        let v: serde_json::Value = serde_json::from_str(&super::claude_mcp_config(&job)).unwrap();
        let graph = &v["mcpServers"]["graph"];
        assert_eq!(graph["url"], "http://127.0.0.1:9/mcp");
        assert_eq!(graph["headers"]["Authorization"], "Bearer sekret");
    }

    #[test]
    fn turn_files_are_private_and_live_in_the_store() {
        let root = std::env::temp_dir().join(format!("aig-turnroot-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let dir = root.join("turns").join(std::process::id().to_string());
        let path = dir.join("x-mcp.json");
        super::write_private(&dir, &path, "{\"token\":\"t\"}").unwrap();
        assert!(path.starts_with(&root));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"token\":\"t\"}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn startup_cleans_turn_files_of_gone_processes_only() {
        let root = std::env::temp_dir().join(format!("aig-turnclean-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        // A process that is still running, besides this one.
        #[cfg(windows)]
        let mut other = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(unix)]
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let dirs = [std::process::id(), other.id(), u32::MAX - 7].map(|pid| root.join("turns").join(pid.to_string()));
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("f"), "x").unwrap();
        }
        super::clean_stale_turn_files(&root);
        assert!(dirs[0].exists(), "this process's files stay");
        assert!(dirs[1].exists(), "a running process's files stay");
        assert!(!dirs[2].exists(), "a crashed process's files go");
        other.kill().ok();
        other.wait().ok();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_mcp_config_goes_in_a_file_and_an_exe_gets_the_system_prompt_as_a_flag() {
        let job = TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode { runtime: Runtime::ClaudeCli, ..AgentNode::default() },
            workdir: ".".into(),
            session: None,
            first_turn: true,
            mcp_url: "http://127.0.0.1:1/mcp/test".into(),
            system: "SYSTEM".into(),
            prompt: "hi".into(),
            program: None,
            turn_seq: 0,
        };
        let (cmd, prompt) =
            build_claude_command(&job, std::path::Path::new("claude.exe"), std::path::Path::new("m.json"));
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.windows(2).any(|p| p[0] == "--mcp-config" && p[1] == "m.json"));
        assert!(args.windows(2).any(|p| p[0] == "--append-system-prompt" && p[1] == "SYSTEM"));
        assert!(!prompt.contains("SYSTEM"));
        // Through a batch shim the first turn's prompt carries it; later turns don't repeat it.
        let (cmd, prompt) =
            build_claude_command(&job, std::path::Path::new("claude.CMD"), std::path::Path::new("m.json"));
        assert!(!cmd.get_args().any(|a| a == "--append-system-prompt" || a == "SYSTEM"));
        assert!(prompt.starts_with("SYSTEM") && prompt.ends_with("hi"));
        let later = TurnJob { first_turn: false, ..job };
        let (_, prompt) =
            build_claude_command(&later, std::path::Path::new("claude.cmd"), std::path::Path::new("m.json"));
        assert_eq!(prompt, "hi");
    }

    #[test]
    fn orchestration_tools_are_allowed_in_claude_and_codex_commands() {
        let job = TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode { runtime: Runtime::CodexCli, allow_shell: false, ..AgentNode::default() },
            workdir: ".".into(),
            session: None,
            first_turn: true,
            mcp_url: "http://127.0.0.1:1/mcp/test".into(),
            system: String::new(),
            prompt: "Inspect orchestration tools".into(),
            program: None,
            turn_seq: 0,
        };
        let (claude, _) = build_claude_command(&job, std::path::Path::new("claude"), std::path::Path::new("mcp.json"));
        let claude_args: Vec<_> = claude.get_args().map(|arg| arg.to_string_lossy()).collect();
        let allowlist =
            claude_args.windows(2).find(|pair| pair[0] == "--allowedTools").unwrap()[1].split(',').collect::<Vec<_>>();
        let (codex, _) = build_codex_command(&job, std::path::Path::new("codex"));
        let codex_args: Vec<_> = codex.get_args().map(|arg| arg.to_string_lossy()).collect();
        for tool in ["spawn_group", "archive_group", "peek_log", "notify"] {
            assert!(allowlist.contains(&format!("mcp__graph__{tool}").as_str()));
            let setting = format!("mcp_servers.graph.tools.{tool}.approval_mode=\"approve\"");
            assert!(codex_args.windows(2).any(|pair| pair[0] == "-c" && pair[1] == setting));
        }
    }
}
