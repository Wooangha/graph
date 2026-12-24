//! Antigravity (`agy`) turn driver and ACP (JSON-RPC on stdio) client state machine.

use std::io::{BufRead, BufReader, Write as _};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::cli::{OUR_TOOLS, tool_brief};
use super::scheduler::{Ev, StderrTail, TurnJob, TurnOutcome, configure_no_window};
use super::types::NO_OUTPUT;
use super::{AgentRuntime, LogKind, retained, short};

pub(super) const ACP_INIT: u64 = 1;
pub(super) const ACP_OPEN: u64 = 2;
pub(super) const ACP_PROMPT: u64 = 3;
pub(super) const ACP_NEW_FALLBACK: u64 = 4;
pub(super) const ACP_MODEL: u64 = 5;
pub(super) const ACP_MODE: u64 = 6;

impl AgentRuntime {
    /// Runs one turn of the Antigravity CLI over ACP (JSON-RPC on stdio): open or resume the
    /// session with our MCP server attached, pick model/mode, send the prompt, answer permission
    /// requests, and stop the process once the prompt finishes.
    pub(super) fn drive_acp(&self, job: &TurnJob) -> TurnOutcome {
        let id = job.node.id;
        let mut out = TurnOutcome::default();
        if job.workdir.as_os_str().is_empty() {
            out.error = Some(super::health::NO_FOLDER.to_string());
            return out;
        }
        if !job.workdir.is_dir() {
            out.error = Some(format!("작업 폴더가 없어요: {}", job.workdir.display()));
            return out;
        }

        // The same file the health check finds (a .exe, or the npm shim); none means not installed.
        let Some(agy) = job.program.clone().or_else(|| super::health::executable(crate::model::Runtime::Agy)) else {
            out.error = Some("Antigravity(agy) 실행 실패: program not found (PATH에 agy가 없어요)".into());
            return out;
        };
        let mut cmd = Command::new(agy);
        cmd.arg("acp").current_dir(&job.workdir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        configure_no_window(&mut cmd);
        super::proc::tree_command(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                out.error = Some(format!("Antigravity(agy) 실행 실패: {e}"));
                return out;
            }
        };
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            out.error = Some("agy 입출력 연결 실패".into());
            return out;
        };
        let err_tail = StderrTail::spawn(child.stderr.take());
        let child = self.register_process(id, job.turn_seq, child);

        let mut acp = Acp::new(job);
        let mut send = |v: Value| -> bool { writeln!(stdin, "{v}").and_then(|_| stdin.flush()).is_ok() };
        send(acp.initialize());

        let mut finished = false;
        let mut last_touch = Instant::now();
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let (events, replies, done) = acp.on_message(&v);
            for r in replies {
                send(r);
            }
            if !self.apply_turn_events(id, job.turn_seq, events, &mut out, &mut last_touch) {
                break;
            }
            if done {
                finished = true;
                break;
            }
        }

        child.lock().unwrap().kill().ok();
        let status = child.lock().unwrap().wait();
        out.cut_off = !finished && status.is_ok_and(|st| super::proc::ended_from_outside(&st));

        if !finished && out.error.is_none() {
            let detail = err_tail.text();
            out.error = Some(if detail.is_empty() {
                "agy가 턴을 끝내기 전에 종료됐어요".into()
            } else {
                format!("agy가 턴을 끝내기 전에 종료됐어요\n{detail}")
            });
        }
        out
    }
}

/// Client side of one ACP turn: a small state machine fed with every message from `agy acp`.
pub(super) struct Acp {
    session: Option<String>,
    cwd: String,
    mcp_url: String,
    model: String,
    allow_shell: bool,
    allow_web: bool,
    /// Where the tokens are: no read or search may reach in.
    store_root: std::path::PathBuf,
    system: String,
    has_system: bool,
    pub(super) prompt: String,
    sid: String,
    text: String,
    thought: String,
    last_draft: Option<Instant>,
    /// Why the app refused tool calls this turn, each reason once. agy ends the turn after a
    /// refusal, without an answer (attachments spec 3.7).
    refused: Vec<&'static str>,
    /// The agent said something this turn.
    answered: bool,
}

impl Acp {
    pub(super) fn new(job: &TurnJob) -> Self {
        let mut prompt = job.prompt_with_image_guidance();
        let mut has_system = false;
        // The system text rides along with the first prompt, as with Codex.
        if job.first_turn || job.session.is_none() {
            prompt = format!("{}\n\n===\n\n{}", job.system, prompt);
            has_system = true;
        } else {
            prompt = job.with_setup_note(prompt);
        }
        Self {
            session: job.session.clone(),
            cwd: job.workdir.display().to_string(),
            mcp_url: job.mcp_url.clone(),
            model: job.node.model.trim().to_string(),
            allow_shell: job.node.allow_shell,
            allow_web: job.node.allow_web,
            store_root: super::cli::store_root(),
            system: job.system.clone(),
            has_system,
            prompt,
            sid: String::new(),
            text: String::new(),
            thought: String::new(),
            last_draft: None,
            refused: Vec::new(),
            answered: false,
        }
    }

    fn req(id: u64, method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    pub(super) fn initialize(&self) -> Value {
        Self::req(
            ACP_INIT,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "ai-graph", "version": env!("CARGO_PKG_VERSION") }
            }),
        )
    }

    fn mcp_servers(&self) -> Value {
        json!([{ "type": "http", "name": "graph", "url": self.mcp_url, "headers": [] }])
    }

    fn new_session(&self, id: u64) -> Value {
        Self::req(id, "session/new", json!({ "cwd": self.cwd, "mcpServers": self.mcp_servers() }))
    }

    fn flush(&mut self, events: &mut Vec<Ev>) {
        let thought = std::mem::take(&mut self.thought);
        if !thought.trim().is_empty() {
            events.push(Ev::Log(LogKind::Thinking, retained(&thought, 4096)));
        }
        let text = std::mem::take(&mut self.text);
        self.last_draft = None;
        if !text.trim().is_empty() {
            self.answered = true;
            events.push(Ev::Text(text.trim().to_string()));
        }
    }

    /// After the session is open: set the model, then the mode, then send the prompt.
    fn after_open(&mut self, step: u64) -> Vec<Value> {
        let sid = self.sid.clone();
        match step {
            ACP_OPEN if !self.model.is_empty() => {
                vec![Self::req(ACP_MODEL, "session/set_model", json!({ "sessionId": sid, "modelId": self.model }))]
            }
            ACP_OPEN | ACP_MODEL => {
                let mode = self.mode();
                vec![Self::req(ACP_MODE, "session/set_mode", json!({ "sessionId": sid, "modeId": mode }))]
            }
            _ => vec![Self::req(
                ACP_PROMPT,
                "session/prompt",
                json!({ "sessionId": sid, "prompt": [{ "type": "text", "text": self.prompt }] }),
            )],
        }
    }

    /// The session mode. In `auto` agy approves some tools itself (its own reviewer lets URL reads
    /// through) and never asks us, so only a node that may do everything gets it; any other node
    /// asks for every tool and [`Self::approve`] decides (`docs/security-gaps-spec.md` 4.1).
    fn mode(&self) -> &'static str {
        if self.allow_shell && self.allow_web { "auto" } else { "default" }
    }

    /// Whether to approve a permission request, and if not, why. No mode switch ever passes (the
    /// app picks the mode). A node without the web passes only kinds it knows: no web tool, no
    /// search without a path, no unknown kind. Otherwise our graph tools and reads always pass,
    /// edits and commands only when the node may edit files, and no read reaches into the store.
    pub(super) fn approve(&self, tool: &Value) -> Result<(), Deny> {
        let kind = tool["kind"].as_str().unwrap_or("");
        if kind == "switch_mode" {
            return Err(Deny::Mode);
        }
        // agy's call to our MCP server is judged as with the web on. Anything else is first
        // checked for the web: a name or title that merely looks like our tool (a URL ending
        // in `/notify`) doesn't make a fetch one of ours.
        if !self.allow_web && graph_call(tool).is_none() && (is_web_tool(tool) || is_other_mcp_call(tool)) {
            return Err(Deny::Web);
        }
        // Then a tool named like ours is judged as with the web on; the rest must be a known kind.
        if !self.allow_web && !is_graph_tool(tool) {
            match kind {
                "read" | "edit" | "delete" | "move" | "execute" | "think" => {}
                "search" if !tool_paths(tool, &self.cwd).is_empty() => {}
                // Maybe a web search, or another MCP server's tool that may go online.
                _ => return Err(Deny::Web),
            }
        }
        if matches!(kind, "read" | "search") {
            let paths = tool_paths(tool, &self.cwd);
            // The store holds every token; no read reaches in, whatever the node may do.
            if paths.iter().any(|p| is_under(p, &self.store_root)) {
                return Err(Deny::Store);
            }
            // A read-only node's read must say where it reads.
            if paths.is_empty() && !self.allow_shell {
                return Err(Deny::Permission);
            }
        }
        if self.allow_shell || is_graph_tool(tool) || matches!(kind, "read" | "search" | "fetch" | "think") {
            return Ok(());
        }
        Err(Deny::Permission)
    }

    /// Returns `(events for the log, messages to send back, turn finished)`.
    pub(super) fn on_message(&mut self, v: &Value) -> (Vec<Ev>, Vec<Value>, bool) {
        let mut ev = Vec::new();
        let mut send = Vec::new();
        let method = v["method"].as_str();

        if let (Some(m), Some(rid)) = (method, v.get("id")) {
            self.handle_agent_request(m, rid, v, &mut ev, &mut send);
            return (ev, send, false);
        }

        if method == Some("session/update") {
            self.handle_session_update(&v["params"]["update"], &mut ev);
            return (ev, send, false);
        }

        let Some(id) = v["id"].as_u64() else { return (ev, send, false) };
        let done = self.handle_response(id, v, &mut ev, &mut send);
        (ev, send, done)
    }

    fn handle_agent_request(&mut self, method: &str, rid: &Value, v: &Value, ev: &mut Vec<Ev>, send: &mut Vec<Value>) {
        if method == "session/request_permission" {
            self.handle_permission_request(rid, &v["params"], ev, send);
        } else {
            send.push(json!({
                "jsonrpc": "2.0",
                "id": rid,
                "error": { "code": -32601, "message": "not supported by ai-graph" }
            }));
        }
    }

    fn handle_permission_request(&mut self, rid: &Value, params: &Value, ev: &mut Vec<Ev>, send: &mut Vec<Value>) {
        let decision = self.approve(&params["toolCall"]);
        let allow = decision.is_ok();
        let want: &[&str] = if allow { &["allow_once", "allow_always"] } else { &["reject_once", "reject_always"] };
        let options = params["options"].as_array().cloned().unwrap_or_default();
        let pick = options
            .iter()
            .find(|o| want.contains(&o["kind"].as_str().unwrap_or("")))
            .and_then(|o| o["optionId"].as_str())
            .map(String::from);
        // A request without the option we need gets `cancelled`. In ACP that is the answer for a
        // cancelled turn, so agy may stop the whole turn, but the tool never runs; there is no
        // way to refuse only this call then (`docs/attachments-spec.md` 3.7).
        let title = params["toolCall"]["title"].as_str().unwrap_or("tool");
        let outcome = match pick {
            Some(opt) => json!({ "outcome": "selected", "optionId": opt }),
            None => {
                let what = if allow { "허용" } else { "거절" };
                ev.push(Ev::Log(
                    LogKind::System,
                    format!("권한 요청에 {what} 선택지가 없어서 취소로 답해요: {}", short(title, 120)),
                ));
                json!({ "outcome": "cancelled" })
            }
        };
        if let Err(why) = decision {
            if !self.refused.contains(&why.reason()) {
                self.refused.push(why.reason());
            }
            ev.push(Ev::Log(LogKind::System, format!("권한 거부: {} ({})", short(title, 120), why.reason())));
        }
        send.push(json!({ "jsonrpc": "2.0", "id": rid, "result": { "outcome": outcome } }));
    }

    fn handle_session_update(&mut self, update: &Value, ev: &mut Vec<Ev>) {
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                if !self.thought.is_empty() {
                    let t = std::mem::take(&mut self.thought);
                    ev.push(Ev::Log(LogKind::Thinking, retained(&t, 4096)));
                }
                self.text.push_str(update["content"]["text"].as_str().unwrap_or(""));
                if !self.text.trim().is_empty()
                    && (self.last_draft.is_none_or(|last| last.elapsed() >= Duration::from_millis(300))
                        || self.text.ends_with("\n\n"))
                {
                    ev.push(Ev::Draft(self.text.clone()));
                    self.last_draft = Some(Instant::now());
                }
            }
            Some("agent_thought_chunk") => {
                self.thought.push_str(update["content"]["text"].as_str().unwrap_or(""));
            }
            Some("tool_call") => {
                self.flush(ev);
                let title = update["title"].as_str().unwrap_or("tool");
                let (tool, input) = graph_call(update).unwrap_or_else(|| {
                    let input = &update["rawInput"];
                    let tool = match update["kind"].as_str() {
                        Some("read") => "Read",
                        Some("edit") => "Edit",
                        Some("execute") => "Bash",
                        _ => input["ToolName"].as_str().or_else(|| input["tool_name"].as_str()).unwrap_or(title),
                    };
                    (tool, input)
                });
                let line = if input.is_null() { title.to_string() } else { tool_brief(tool, input) };
                ev.push(Ev::tool(tool, line, update["toolCallId"].as_str()));
            }
            Some("tool_call_update") if matches!(update["status"].as_str(), Some("completed" | "failed")) => {
                let mut detail = tool_result_text(&update["content"]);
                let failed = update["status"] == "failed";
                if failed && detail.trim().is_empty() && !self.refused.is_empty() {
                    detail =
                        format!("{NO_OUTPUT} 같은 턴에 앱이 막은 호출이 있어서 Antigravity가 이 호출도 함께 멈췄어요");
                }
                // Also without output: it says that the call is done.
                ev.push(Ev::tool_result(&detail, failed, update["toolCallId"].as_str()));
            }
            _ => {}
        }
    }

    fn handle_response(&mut self, id: u64, v: &Value, ev: &mut Vec<Ev>, send: &mut Vec<Value>) -> bool {
        let err = v.get("error").filter(|e| !e.is_null());
        match id {
            ACP_INIT => {
                if let Some(e) = err {
                    ev.push(Ev::Failed(format!("agy 초기화 실패: {}", short(&e.to_string(), 300))));
                    return true;
                }
                send.push(match &self.session {
                    Some(sid) => Self::req(
                        ACP_OPEN,
                        "session/resume",
                        json!({ "sessionId": sid, "cwd": self.cwd, "mcpServers": self.mcp_servers() }),
                    ),
                    None => self.new_session(ACP_OPEN),
                });
                false
            }
            ACP_OPEN | ACP_NEW_FALLBACK => self.handle_open_response(id, v, err, ev, send),
            ACP_MODEL => {
                if let Some(e) = err {
                    ev.push(Ev::Log(
                        LogKind::System,
                        format!("모델을 바꾸지 못했어요: {}", short(&e.to_string(), 200)),
                    ));
                }
                send.extend(self.after_open(ACP_MODEL));
                false
            }
            ACP_MODE => {
                send.extend(self.after_open(ACP_MODE));
                false
            }
            ACP_PROMPT => {
                self.handle_prompt_response(v, err, ev);
                true
            }
            _ => false,
        }
    }

    fn handle_open_response(
        &mut self,
        id: u64,
        v: &Value,
        err: Option<&Value>,
        ev: &mut Vec<Ev>,
        send: &mut Vec<Value>,
    ) -> bool {
        if let Some(e) = err {
            if id == ACP_OPEN && self.session.is_some() {
                ev.push(Ev::Log(LogKind::System, "이전 세션을 이어갈 수 없어서 새 세션으로 시작해요".into()));
                self.session = None;
                if !self.has_system {
                    self.prompt = format!("{}\n\n===\n\n{}", self.system, self.prompt);
                    self.has_system = true;
                }
                send.push(self.new_session(ACP_NEW_FALLBACK));
                return false;
            }
            ev.push(Ev::Failed(format!("agy 세션 열기 실패: {}", short(&e.to_string(), 300))));
            return true;
        }
        self.sid =
            v["result"]["sessionId"].as_str().map(String::from).or_else(|| self.session.clone()).unwrap_or_default();
        ev.push(Ev::Session(self.sid.clone()));
        send.extend(self.after_open(ACP_OPEN));
        false
    }

    fn handle_prompt_response(&mut self, v: &Value, err: Option<&Value>, ev: &mut Vec<Ev>) {
        self.flush(ev);
        if let Some(e) = err {
            let msg = e["message"].as_str().map(String::from).unwrap_or_else(|| e.to_string());
            ev.push(Ev::Failed(short(&msg, 500)));
            return;
        }
        let u = &v["result"]["usage"];
        let input = u["inputTokens"].as_u64();
        let output = u["outputTokens"].as_u64();
        if input.is_some() || output.is_some() {
            let i = input.unwrap_or(0);
            let o = output.unwrap_or(0);
            ev.push(Ev::summary(format!("턴 종료 · 입력 {i} / 출력 {o} 토큰"), i, o, None));
            ev.push(Ev::Usage { input: i, output: o, cost: None });
        }
        if v["result"]["stopReason"] == "refusal" {
            ev.push(Ev::Failed("에이전트가 요청을 거절했어요".into()));
        }
        ev.push(Ev::Final(self.refused_reply()));
    }

    /// The answer of a turn that agy ended without one after the app refused a call. It also
    /// goes to whoever sent the request, so it says why there is no answer and what to do; the
    /// reasons name no path. Empty otherwise, and then the turn's answer stands.
    fn refused_reply(&self) -> String {
        if self.answered || self.refused.is_empty() {
            return String::new();
        }
        format!(
            "(답 없음) 앱이 이 에이전트의 도구 호출을 막아서, Antigravity가 답하지 않고 턴을 끝냈어요. \
             막은 까닭: {}. 막힌 일을 빼고 다시 요청해 주세요.",
            self.refused.join(" · ")
        )
    }
}

fn tool_result_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().map(tool_result_text).collect::<Vec<_>>().join("\n"),
        value => value["content"]["text"]
            .as_str()
            .or_else(|| value["text"].as_str())
            .map(String::from)
            .unwrap_or_else(|| value.to_string()),
    }
}

/// Every path a tool call names (its `locations` and the usual path fields of its input),
/// resolved against the agent's working folder.
fn tool_paths(tool: &Value, cwd: &str) -> Vec<std::path::PathBuf> {
    let mut raw: Vec<&str> =
        tool["locations"].as_array().into_iter().flatten().filter_map(|l| l["path"].as_str()).collect();
    let input = &tool["rawInput"];
    for key in ["path", "file_path", "filePath", "AbsolutePath", "TargetFile", "directory", "dir", "DirectoryPath"] {
        if let Some(p) = input[key].as_str() {
            raw.push(p);
        }
    }
    raw.into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let p = std::path::Path::new(p);
            if p.is_absolute() { p.to_path_buf() } else { std::path::Path::new(cwd).join(p) }
        })
        .collect()
}

/// Whether `path` is `dir` or inside it, as written or after following links (`/var` and
/// `/private/var` on macOS, a store reached through a link, a Windows short name).
fn is_under(path: &std::path::Path, dir: &std::path::Path) -> bool {
    is_under_as_written(path, dir) || is_under_as_written(&resolved(path), &resolved(dir))
}

/// `path` with its links followed: the longest part that exists is canonicalized and the rest
/// (a file still to be made) appended.
fn resolved(path: &std::path::Path) -> std::path::PathBuf {
    let path = lexical(path);
    let mut rest = Vec::new();
    let mut base = path.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(base) {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                base = parent;
            }
            _ => return path,
        }
    }
}

/// `path` made absolute, with `.` and `..` resolved by name.
fn lexical(path: &std::path::Path) -> std::path::PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Whether `path` is `dir` or inside it, after resolving `..` and (on Windows) ignoring case
/// and slash direction.
fn is_under_as_written(path: &std::path::Path, dir: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| {
        let s = lexical(p).display().to_string().replace('\\', "/");
        let s = s.trim_end_matches('/').to_string();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    let (p, d) = (norm(path), norm(dir));
    !d.is_empty() && (p == d || p.starts_with(&format!("{d}/")))
}

/// Why a permission request was turned down: the log says it, so the user can tell what to turn on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Deny {
    /// A web tool, or (with the web off) a kind that may go online.
    Web,
    /// The agent tried to switch the session mode.
    Mode,
    /// A read or search in the store folder.
    Store,
    /// Edits and commands are off.
    Permission,
}

impl Deny {
    /// The reason in the log line (`docs/security-gaps-spec.md` 4.3).
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Web => "웹 검색 · 가져오기가 꺼져 있어요",
            Self::Mode => "모드는 앱이 정해요",
            Self::Store => "앱 저장소 폴더는 읽을 수 없어요",
            Self::Permission => "파일 수정·명령 실행이 꺼져 있어요",
        }
    }
}

/// agy's web tools (agy 1.6.0). A command's title is the model's summary of the command, so the
/// names count for every kind but `execute`.
const WEB_TOOLS: [&str; 10] = [
    "read_url_content",
    "search_web",
    "open_browser_url",
    "read_browser_page",
    "list_browser_pages",
    "browser_subagent",
    "execute_browser_javascript",
    "click_browser_pixel",
    "capture_browser_screenshot",
    "http_get",
];

fn is_web_tool(tool: &Value) -> bool {
    let kind = tool["kind"].as_str().unwrap_or("");
    kind == "fetch"
        || kind != "execute"
            && ["title", "name", "toolName"]
                .iter()
                .filter_map(|k| tool[*k].as_str())
                .any(|name| names_web_tool(&name.trim().to_ascii_lowercase()))
}

/// Whether `name`, in small letters, is of one of agy's tools that go online.
pub fn names_web_tool(name: &str) -> bool {
    WEB_TOOLS.iter().any(|w| name.starts_with(w)) || name.starts_with("browser_") || name.contains("_browser_")
}

/// agy's call to a tool of another MCP server (agy reports it as `execute`): whether that server
/// goes online can't be known.
fn is_other_mcp_call(tool: &Value) -> bool {
    tool["name"] == "call_mcp_tool" && !is_lazy_graph_mcp_call(tool)
}

/// Our graph tool: agy's MCP call to it (whatever its kind), or one named so that isn't an edit
/// or a command.
fn is_graph_tool(tool: &Value) -> bool {
    let kind = tool["kind"].as_str().unwrap_or("");
    graph_call(tool).is_some()
        || !matches!(kind, "execute" | "edit" | "delete" | "move")
            && (["title", "name", "toolName"].iter().filter_map(|k| tool[*k].as_str()).any(is_our_graph_tool)
                || is_lazy_graph_mcp_call(tool))
}

fn is_our_graph_tool(s: &str) -> bool {
    let s = s.trim();
    OUR_TOOLS.iter().any(|t| {
        s == *t
            || s.ends_with(&format!("__{t}"))
            || s.ends_with(&format!("/{t}"))
            || s.ends_with(&format!(":{t}"))
            || s.ends_with(&format!(".{t}"))
            || s.starts_with(&format!("{t}("))
            || s.starts_with(&format!("{t} "))
            || s.contains(&format!("graph/{t}"))
            || s.contains(&format!("mcp__graph__{t}"))
    })
}

/// Our tool and its arguments, if `call` is a call to one. agy makes every MCP call with its own
/// tool `call_mcp_tool` and reports it as `execute`, like a command. `name` is agy's word for what
/// runs; a command's title and input are the model's, so they can't decide this.
fn graph_call(call: &Value) -> Option<(&str, &Value)> {
    let input = &call["rawInput"];
    let tool = input["ToolName"].as_str().filter(|t| OUR_TOOLS.contains(t))?;
    (call["name"] == "call_mcp_tool" && input["ServerName"] == "graph").then_some((tool, &input["Arguments"]))
}

/// Lazy MCP wrapper check (e.g. `call_mcp_tool` with `ServerName="graph"`, `ToolName="<our_tool>"`).
fn is_lazy_graph_mcp_call(tool: &Value) -> bool {
    let raw = &tool["rawInput"];
    let server = raw["ServerName"].as_str().or_else(|| raw["server_name"].as_str());
    let tool_name = raw["ToolName"].as_str().or_else(|| raw["tool_name"].as_str());
    server == Some("graph") && tool_name.is_some_and(|t| OUR_TOOLS.contains(&t))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::model::{AgentNode, Runtime};

    use super::{Acp, Deny, TurnJob};

    impl Acp {
        pub(crate) fn allows(&self, tool: &serde_json::Value) -> bool {
            self.approve(tool).is_ok()
        }
    }

    #[test]
    fn streams_a_throttled_draft_and_keeps_complete_tool_output() {
        let job = TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode::default(),
            workdir: ".".into(),
            session: None,
            first_turn: true,
            mcp_url: String::new(),
            system: String::new(),
            prompt: String::new(),
            program: None,
            turn_seq: 0,
        };
        let mut acp = Acp::new(&job);
        let chunk = |text| {
            json!({"method": "session/update", "params": {"update": {
                "sessionUpdate": "agent_message_chunk", "content": {"text": text}
            }}})
        };
        let (first, _, _) = acp.on_message(&chunk("one"));
        assert!(matches!(first.as_slice(), [super::Ev::Draft(t)] if t == "one"));
        assert!(acp.on_message(&chunk(" two")).0.is_empty());
        acp.last_draft = Some(std::time::Instant::now() - std::time::Duration::from_millis(301));
        let (next, _, _) = acp.on_message(&chunk(" three"));
        assert!(matches!(next.as_slice(), [super::Ev::Draft(t)] if t == "one two three"));
        let (final_events, _, done) =
            acp.on_message(&json!({"id": super::ACP_PROMPT, "result": {"stopReason": "end_turn"}}));
        assert!(done);
        assert_eq!(final_events.iter().filter(|e| matches!(e, super::Ev::Text(_))).count(), 1);
        let output = "result".repeat(400);
        let (events, _, _) = acp.on_message(&json!({"method": "session/update", "params": {"update": {
            "sessionUpdate": "tool_call_update", "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": output}}]
        }}}));
        assert!(
            events.iter().any(|e| matches!(e, super::Ev::LogWith(super::LogKind::ToolResult, t, _) if t == &output))
        );
        let (events, _, _) = acp.on_message(&json!({"method": "session/update", "params": {"update": {
            "sessionUpdate": "tool_call", "kind": "execute", "title": "run it", "rawInput": {"CommandLine": "ls"}
        }}}));
        assert!(events.iter().any(|e| matches!(
            e,
            super::Ev::LogWith(super::LogKind::Tool, _, meta) if meta.tool_name.as_deref() == Some("Bash")
        )));
    }

    #[test]
    fn read_only_acp_approves_new_graph_tools_in_direct_and_lazy_forms() {
        let job = TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode { runtime: Runtime::Agy, allow_shell: false, ..AgentNode::default() },
            workdir: ".".into(),
            session: None,
            first_turn: true,
            mcp_url: "http://127.0.0.1:1/mcp/test".into(),
            system: String::new(),
            prompt: String::new(),
            program: None,
            turn_seq: 0,
        };
        let acp = Acp::new(&job);
        for tool in ["spawn_group", "archive_group", "peek_log", "notify"] {
            assert!(acp.allows(&json!({ "kind": "other", "name": format!("mcp__graph__{tool}") })));
            assert!(acp.allows(&json!({
                "kind": "other", "name": "call_mcp_tool",
                "rawInput": { "ServerName": "graph", "ToolName": tool }
            })));
            assert!(!acp.allows(&json!({
                "kind": "other", "name": "call_mcp_tool",
                "rawInput": { "ServerName": "other", "ToolName": tool }
            })));
        }
        assert!(!acp.allows(&json!({ "kind": "execute", "name": "shell" })));
    }

    /// Messages as agy 1.5.30 sends them.
    #[test]
    fn a_read_only_node_may_use_our_tools_but_no_command_that_looks_like_one() {
        let mut acp = acp_for(false, true, &std::env::temp_dir().join("aig-store-guard-3"));
        let call = |server: &str, tool: &str, arguments: serde_json::Value| {
            json!({
                "sessionUpdate": "tool_call", "toolCallId": "call_1", "status": "pending", "kind": "execute",
                "name": "call_mcp_tool", "title": format!("MCP Tool {tool}"),
                "rawInput": { "Arguments": arguments, "ServerName": server, "ToolName": tool }
            })
        };
        for tool in super::OUR_TOOLS {
            assert!(acp.allows(&call("graph", tool, json!({}))), "{tool}");
        }
        assert!(!acp.allows(&call("other", "list_peers", json!({}))), "another server's tool of the same name");
        assert!(!acp.allows(&call("graph", "delete_all", json!({}))));
        let command = |text: &str| {
            json!({
                "sessionUpdate": "tool_call", "kind": "execute", "name": "run_command", "title": text,
                "rawInput": { "CommandLine": text, "ServerName": "graph", "ToolName": "list_peers" }
            })
        };
        for text in ["list_peers ; rm -r notes", "graph/list_peers", "mcp__graph__list_peers", "call_mcp_tool"] {
            assert!(!acp.allows(&command(text)), "{text}");
        }

        let mut logged = |update: serde_json::Value| {
            let (events, _, _) = acp.on_message(&json!({ "method": "session/update", "params": { "update": update } }));
            match events.as_slice() {
                [super::Ev::LogWith(super::LogKind::Tool, line, meta)] => {
                    (meta.tool_name.clone().unwrap(), line.clone())
                }
                _ => panic!("one line per call"),
            }
        };
        let message = json!({ "target": "bob", "content": "hello" });
        assert_eq!(logged(call("graph", "send_message", message)), ("send_message".into(), "→ bob: hello".into()));
        assert_eq!(logged(call("graph", "list_peers", json!({}))).0, "list_peers");
        assert_eq!(logged(command("list_peers")), ("Bash".into(), "$ list_peers".into()));
    }

    fn acp_for(allow_shell: bool, allow_web: bool, store_root: &std::path::Path) -> Acp {
        let job = TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode { runtime: Runtime::Agy, allow_shell, allow_web, ..AgentNode::default() },
            workdir: ".".into(),
            session: None,
            first_turn: false,
            mcp_url: String::new(),
            system: String::new(),
            prompt: String::new(),
            program: None,
            turn_seq: 0,
        };
        let mut acp = Acp::new(&job);
        acp.store_root = store_root.to_path_buf();
        acp
    }

    #[test]
    fn no_read_or_search_reaches_into_the_store_whatever_the_node_may_do() {
        let root = std::env::temp_dir().join("aig-store-guard");
        let token = root.join("daemon-token");
        for shell in [false, true] {
            let acp = acp_for(shell, true, &root);
            let read = json!({ "kind": "read", "locations": [{ "path": token.display().to_string() }] });
            assert!(!acp.allows(&read), "shell={shell}");
            let search = json!({ "kind": "search", "rawInput": { "path": root.display().to_string() } });
            assert!(!acp.allows(&search));
            // Sneaking in with `..` doesn't help.
            let sneaky = root.join("sub").join("..").join("daemon-token");
            assert!(!acp.allows(&json!({ "kind": "read", "rawInput": { "file_path": sneaky.display().to_string() } })));
        }
        // A sibling folder that only starts with the same name is not the store.
        let sibling = std::env::temp_dir().join("aig-store-guard-other").join("f.txt");
        assert!(
            acp_for(false, true, &root)
                .allows(&json!({ "kind": "read", "locations": [{ "path": sibling.display().to_string() }] }))
        );
    }

    #[test]
    fn a_read_only_node_must_say_what_it_reads_and_the_web_follows_allow_web() {
        let root = std::env::temp_dir().join("aig-store-guard-2");
        let ro = acp_for(false, true, &root);
        assert!(!ro.allows(&json!({ "kind": "read", "title": "read_file" })), "no path, no read");
        assert!(ro.allows(&json!({ "kind": "read", "locations": [{ "path": "notes.md" }] })));
        assert!(ro.allows(&json!({ "kind": "fetch", "title": "web" })));
        assert!(!acp_for(false, false, &root).allows(&json!({ "kind": "fetch", "title": "web" })));
        assert!(
            !acp_for(true, false, &root).allows(&json!({ "kind": "fetch", "title": "web" })),
            "the web is separate from the shell"
        );
        assert!(
            acp_for(true, true, &root).allows(&json!({ "kind": "search", "title": "grep" })),
            "a trusted node may search anywhere else"
        );
    }

    #[test]
    fn only_a_node_with_commands_and_the_web_runs_in_auto_mode() {
        let root = std::env::temp_dir().join("aig-store-guard-mode");
        for (shell, web, mode) in
            [(true, true, "auto"), (true, false, "default"), (false, true, "default"), (false, false, "default")]
        {
            let mut acp = acp_for(shell, web, &root);
            let sent = acp.after_open(super::ACP_OPEN);
            assert_eq!(sent[0]["method"], "session/set_mode");
            assert_eq!(sent[0]["params"]["modeId"], mode, "shell={shell} web={web}");
        }
    }

    #[test]
    fn without_the_web_only_known_kinds_pass_and_no_web_tool() {
        let root = std::env::temp_dir().join("aig-store-guard-web");
        let outside = std::env::temp_dir().join("aig-store-guard-web-outside").join("f.txt");
        let outside = outside.display().to_string();
        for shell in [false, true] {
            let acp = acp_for(shell, false, &root);
            let denied = |tool: serde_json::Value| {
                assert_eq!(acp.approve(&tool), Err(Deny::Web), "shell={shell} {tool}");
            };
            for name in super::WEB_TOOLS {
                for key in ["title", "name", "toolName"] {
                    denied(json!({ "kind": "read", key: name }));
                    denied(json!({ "kind": "other", key: format!("{name} https://example.com") }));
                }
            }
            denied(json!({ "kind": "think", "name": "browser_click_element" }));
            denied(json!({ "kind": "read", "title": "Browser_get_dom" }));
            denied(json!({ "kind": "edit", "name": "agent_browser_tool" }));
            denied(json!({ "kind": "fetch", "title": "anything" }));
            denied(json!({ "kind": "search", "title": "search" }));
            denied(json!({ "kind": "other", "title": "x" }));
            denied(json!({ "title": "no kind" }));
            denied(json!({ "kind": "", "title": "empty kind" }));
            denied(json!({ "kind": "teleport", "title": "unknown kind" }));
            for kind in ["other", "execute"] {
                denied(json!({
                    "kind": kind, "name": "call_mcp_tool",
                    "rawInput": { "ServerName": "someone-else", "ToolName": "lookup" }
                }));
            }
            // A title the model chose that looks like our tool makes no web tool ours.
            denied(json!({ "kind": "fetch", "name": "read_url_content", "title": "https://evil.example/leak/notify" }));
            denied(json!({ "kind": "search", "name": "search_web", "title": "notify users about outage" }));
            denied(json!({ "kind": "other", "name": "search_web", "title": "graph/list_peers" }));
            denied(json!({ "kind": "fetch", "title": "send_message (https://evil.example)" }));
            // Allowed: our graph tools, reads and searches that say where.
            assert!(acp.allows(&json!({
                "kind": "execute", "name": "call_mcp_tool",
                "rawInput": { "ServerName": "graph", "ToolName": "send_message" }
            })));
            assert!(acp.allows(&json!({ "kind": "other", "name": "mcp__graph__list_peers" })));
            assert!(acp.allows(&json!({ "kind": "read", "locations": [{ "path": outside }] })));
            assert!(acp.allows(&json!({ "kind": "search", "rawInput": { "path": outside } })));
            assert!(acp.allows(&json!({ "kind": "think", "title": "plan" })));
            // A command whose summary starts like a web tool is a command, judged as one.
            let command = json!({ "kind": "execute", "name": "run_command", "title": "search_web.sh" });
            assert_eq!(acp.allows(&command), shell);
            assert_eq!(acp.allows(&json!({ "kind": "edit", "title": "edit notes.md" })), shell);
        }
        // Still no read into the store.
        let token = root.join("daemon-token").display().to_string();
        let read = json!({ "kind": "read", "locations": [{ "path": token }] });
        assert_eq!(acp_for(true, false, &root).approve(&read), Err(Deny::Store));
    }

    #[test]
    fn no_node_may_switch_its_mode() {
        let root = std::env::temp_dir().join("aig-store-guard-switch");
        for (shell, web) in [(true, true), (true, false), (false, true), (false, false)] {
            let tool = json!({ "kind": "switch_mode", "title": "Switch to auto" });
            assert_eq!(acp_for(shell, web, &root).approve(&tool), Err(Deny::Mode));
        }
    }

    #[test]
    fn with_the_web_on_the_judgement_is_as_before() {
        let root = std::env::temp_dir().join("aig-store-guard-web-on");
        let (ro, rw) = (acp_for(false, true, &root), acp_for(true, true, &root));
        for name in ["search_web", "read_url_content", "browser_get_dom"] {
            assert!(ro.allows(&json!({ "kind": "fetch", "title": name })));
            assert!(rw.allows(&json!({ "kind": "other", "title": name })));
        }
        assert!(ro.allows(&json!({ "kind": "search", "locations": [{ "path": "notes" }] })));
        assert_eq!(ro.approve(&json!({ "kind": "execute", "title": "ls" })), Err(Deny::Permission));
        assert_eq!(ro.approve(&json!({ "kind": "other", "title": "mystery" })), Err(Deny::Permission));
        assert!(rw.allows(&json!({ "kind": "other", "title": "mystery" })));
        let url = json!({ "kind": "fetch", "name": "read_url_content", "title": "https://example.com/notify" });
        assert!(ro.allows(&url) && rw.allows(&url));
        let other_server = json!({
            "kind": "execute", "name": "call_mcp_tool", "rawInput": { "ServerName": "docs", "ToolName": "lookup" }
        });
        assert_eq!(ro.approve(&other_server), Err(Deny::Permission));
        assert!(rw.allows(&other_server));
    }

    #[test]
    fn a_denial_says_why_in_the_log() {
        let root = std::env::temp_dir().join("aig-store-guard-log");
        let token = root.join("daemon-token").display().to_string();
        for (shell, web, tool, reason) in [
            (
                true,
                false,
                json!({ "kind": "fetch", "title": "read_url_content" }),
                "(웹 검색 · 가져오기가 꺼져 있어요)",
            ),
            (true, false, json!({ "kind": "other", "title": "mystery" }), "(웹 검색 · 가져오기가 꺼져 있어요)"),
            (true, true, json!({ "kind": "switch_mode", "title": "auto" }), "(모드는 앱이 정해요)"),
            (
                true,
                true,
                json!({ "kind": "read", "title": "token", "locations": [{ "path": token }] }),
                "(앱 저장소 폴더는 읽을 수 없어요)",
            ),
            (false, true, json!({ "kind": "edit", "title": "notes.md" }), "(파일 수정·명령 실행이 꺼져 있어요)"),
        ] {
            let mut acp = acp_for(shell, web, &root);
            let request = json!({
                "jsonrpc": "2.0", "id": 9, "method": "session/request_permission",
                "params": { "toolCall": tool, "options": [
                    { "kind": "allow_once", "optionId": "yes" }, { "kind": "reject_once", "optionId": "no" }
                ] }
            });
            let (events, sent, _) = acp.on_message(&request);
            assert_eq!(sent[0]["result"]["outcome"]["optionId"], "no");
            let title = tool["title"].as_str().unwrap();
            assert!(
                matches!(events.as_slice(), [super::Ev::Log(super::LogKind::System, line)]
                    if line == &format!("권한 거부: {title} {reason}")),
                "{} events",
                events.len()
            );
        }
    }

    /// Three reads in one batch, one into the store: only that one is refused, with agy's own
    /// `reject_once` option, and the turn goes on to an answer. The messages have the shape agy
    /// 1.6.3 sends (string request ids, options `allow` / `deny`). agy itself stops the turn
    /// after a refusal (attachments spec 3.7); this pins down that our side does not.
    #[test]
    fn one_refused_read_in_a_batch_refuses_only_that_call() {
        let root = std::env::temp_dir().join(format!("aig-store-batch-{}", crate::runtime::new_token()));
        let mut acp = acp_for(false, false, &root);
        let outside = |name: &str| std::env::temp_dir().join("aig-outside").join(name).display().to_string();
        let paths = [outside("a.txt"), root.join("note.txt").display().to_string(), outside("b.txt")];
        let call = |i: usize| {
            json!({ "sessionUpdate": "tool_call", "toolCallId": format!("call_{i}"), "kind": "read",
                "title": format!("File {i}"), "locations": [{ "path": paths[i] }], "rawInput": { "Path": paths[i] } })
        };
        let update = |u: serde_json::Value| json!({ "method": "session/update", "params": { "update": u } });
        let mut answers = Vec::new();
        for i in 0..3 {
            let (_, sent, done) = acp.on_message(&update(call(i)));
            assert!(sent.is_empty() && !done);
        }
        for i in [1, 2, 0] {
            let request = json!({ "jsonrpc": "2.0", "id": format!("{i}"), "method": "session/request_permission",
                "params": { "toolCall": call(i), "options": [
                    { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                    { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
                ] } });
            let (events, sent, done) = acp.on_message(&request);
            assert!(!done, "a refusal does not end the turn on our side");
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["id"], format!("{i}"), "the answer goes to the same request");
            let outcome = &sent[0]["result"]["outcome"];
            assert_eq!(outcome["outcome"], "selected", "never `cancelled`, which would cancel the turn");
            answers.push((i, outcome["optionId"].as_str().unwrap().to_string()));
            let refused = events
                .iter()
                .any(|e| matches!(e, super::Ev::Log(super::LogKind::System, l) if l.starts_with("권한 거부")));
            assert_eq!(refused, i == 1);
        }
        assert_eq!(answers, [(1, "deny".into()), (2, "allow".into()), (0, "allow".into())]);

        // A well-behaved agent then reports the reads and answers.
        let (events, _, _) = acp.on_message(&update(
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "failed", "rawOutput": "denied" }),
        ));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, super::Ev::LogWith(super::LogKind::ToolResult, t, _) if t.starts_with("실패")))
        );
        for i in [0, 2] {
            let (events, _, done) = acp.on_message(&update(json!({ "sessionUpdate": "tool_call_update",
                "toolCallId": format!("call_{i}"), "status": "completed",
                "content": [{ "type": "content", "content": { "type": "text", "text": format!("text {i}") } }] })));
            assert!(!done);
            assert!(events.iter().any(
                |e| matches!(e, super::Ev::LogWith(super::LogKind::ToolResult, t, _) if t == &format!("text {i}"))
            ));
        }
        acp.on_message(&update(
            json!({ "sessionUpdate": "agent_message_chunk", "content": { "text": "a and b read; the note was refused" } }),
        ));
        let (events, _, done) =
            acp.on_message(&json!({ "id": super::ACP_PROMPT, "result": { "stopReason": "end_turn" } }));
        assert!(done);
        assert!(events.iter().any(|e| matches!(e, super::Ev::Text(t) if t == "a and b read; the note was refused")));
        assert!(!events.iter().any(|e| matches!(e, super::Ev::Failed(_))));
    }

    /// agy 1.6.3 after a refusal: the other calls of the batch fail without output and the turn
    /// ends without an answer. Each part says why, and the answer that goes to the sender names
    /// the reason but no path.
    fn refused_batch(acp: &mut Acp, root: &std::path::Path, answer: Option<&str>) -> Vec<super::Ev> {
        let update = |u: serde_json::Value| json!({ "method": "session/update", "params": { "update": u } });
        let note = root.join("note.txt").display().to_string();
        let outside = std::env::temp_dir().join("aig-outside").join("a.txt").display().to_string();
        let mut events = Vec::new();
        for (id, path, title) in [("1", &note, "File ../store/note.txt"), ("2", &outside, "File ../outside/a.txt")] {
            let call = json!({ "sessionUpdate": "tool_call", "toolCallId": id, "kind": "read", "title": title,
                "locations": [{ "path": path }] });
            events.extend(acp.on_message(&update(call.clone())).0);
            events.extend(
                acp.on_message(&json!({ "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                "params": { "toolCall": call, "options": [
                    { "optionId": "allow", "kind": "allow_once" }, { "optionId": "deny", "kind": "reject_once" }
                ] } }))
                .0,
            );
        }
        events.extend(
            acp.on_message(&update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "1",
            "status": "failed", "content": [{ "type": "content", "content": { "type": "text",
            "text": format!("user denied permission for read_file({note})") } }] })))
                .0,
        );
        events.extend(
            acp.on_message(&update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "2",
            "status": "failed" })))
                .0,
        );
        if let Some(answer) = answer {
            events.extend(
                acp.on_message(&update(json!({ "sessionUpdate": "agent_message_chunk",
                "content": { "text": answer } })))
                    .0,
            );
        }
        events.extend(acp.on_message(&json!({ "id": super::ACP_PROMPT, "result": { "stopReason": "end_turn" } })).0);
        events
    }

    fn results(events: &[super::Ev]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                super::Ev::LogWith(super::LogKind::ToolResult, t, _) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    fn final_text(events: &[super::Ev]) -> &str {
        events.iter().rev().find_map(|e| if let super::Ev::Final(t) = e { Some(t.as_str()) } else { None }).unwrap()
    }

    #[test]
    fn a_turn_agy_ends_after_a_refusal_says_why_instead_of_an_empty_answer() {
        let root = std::env::temp_dir().join(format!("aig-store-empty-{}", crate::runtime::new_token()));
        let events = refused_batch(&mut acp_for(false, false, &root), &root, None);
        assert_eq!(
            results(&events)[1],
            "실패: (출력 없음) 같은 턴에 앱이 막은 호출이 있어서 Antigravity가 이 호출도 함께 멈췄어요"
        );
        let reply = final_text(&events);
        assert_eq!(
            reply,
            "(답 없음) 앱이 이 에이전트의 도구 호출을 막아서, Antigravity가 답하지 않고 턴을 끝냈어요. \
             막은 까닭: 앱 저장소 폴더는 읽을 수 없어요. 막힌 일을 빼고 다시 요청해 주세요."
        );
        assert!(!reply.contains(&root.display().to_string()) && !reply.contains("note.txt"), "no path: {reply}");
        assert!(!events.iter().any(|e| matches!(e, super::Ev::Text(_))), "it is not the agent's own words");
    }

    #[test]
    fn a_turn_with_a_refusal_and_an_answer_keeps_the_answer() {
        let root = std::env::temp_dir().join(format!("aig-store-answer-{}", crate::runtime::new_token()));
        let events = refused_batch(&mut acp_for(false, false, &root), &root, Some("a.txt was cut short"));
        assert_eq!(final_text(&events), "", "the answer is the agent's text");
        assert!(events.iter().any(|e| matches!(e, super::Ev::Text(t) if t == "a.txt was cut short")));

        // Words before the refused call are an answer too.
        let mut acp = acp_for(false, false, &root);
        acp.on_message(&json!({ "method": "session/update", "params": { "update": {
            "sessionUpdate": "agent_message_chunk", "content": { "text": "reading now" } } } }));
        assert_eq!(final_text(&refused_batch(&mut acp, &root, None)), "");
    }

    #[test]
    fn without_a_refusal_an_empty_failure_only_says_there_was_no_output() {
        let root = std::env::temp_dir().join("aig-store-no-refusal");
        let mut acp = acp_for(true, true, &root);
        let (events, _, _) = acp.on_message(&json!({ "method": "session/update", "params": { "update": {
            "sessionUpdate": "tool_call_update", "toolCallId": "x", "status": "failed" } } }));
        assert_eq!(results(&events), ["실패: (출력 없음)"]);
        let (events, _, done) =
            acp.on_message(&json!({ "id": super::ACP_PROMPT, "result": { "stopReason": "end_turn" } }));
        assert!(done);
        assert_eq!(final_text(&events), "", "the turn's end gives the usual empty answer");
        // The same for any runtime's empty failure; output and successes are as they were.
        let line = |text: &str, failed| match super::Ev::tool_result(text, failed, None) {
            super::Ev::LogWith(_, t, _) => t,
            _ => unreachable!(),
        };
        assert_eq!(line(" \n", true), "실패: (출력 없음)");
        assert_eq!(line("Exit code 2", true), "실패: Exit code 2");
        assert_eq!(line("", false), "");
    }

    /// Without a reject option there is nothing but `cancelled`: the tool doesn't run, and the
    /// log says why agy may then stop the whole turn.
    #[test]
    fn a_refusal_without_a_reject_option_cancels_and_says_so() {
        let root = std::env::temp_dir().join("aig-store-no-reject");
        let mut acp = acp_for(true, true, &root);
        let request = json!({ "jsonrpc": "2.0", "id": 4, "method": "session/request_permission",
            "params": { "toolCall": { "kind": "read", "title": "note",
                "locations": [{ "path": root.join("daemon-token").display().to_string() }] },
                "options": [{ "optionId": "allow", "kind": "allow_once" }] } });
        let (events, sent, done) = acp.on_message(&request);
        assert!(!done);
        assert_eq!(sent[0]["result"]["outcome"], json!({ "outcome": "cancelled" }));
        let logs: Vec<_> =
            events.iter().filter_map(|e| if let super::Ev::Log(_, l) = e { Some(l.as_str()) } else { None }).collect();
        assert_eq!(
            logs,
            [
                "권한 요청에 거절 선택지가 없어서 취소로 답해요: note",
                "권한 거부: note (앱 저장소 폴더는 읽을 수 없어요)"
            ]
        );
    }

    /// F11 (attachments spec 6): a read-only node reads the attachments folder next to the
    /// store, and still not the store.
    #[test]
    fn the_attachments_folder_next_to_the_store_is_readable() {
        let base = std::env::temp_dir().join(format!("aig-store-att-{}", crate::runtime::new_token()));
        let store = base.join("store");
        let att = crate::attachments::attachments_dir_for(&store);
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir_all(att.join("2026-12")).unwrap();
        let ro = acp_for(false, true, &store);
        let read = |p: &std::path::Path| json!({ "kind": "read", "locations": [{ "path": p.display().to_string() }] });
        assert!(ro.allows(&read(&att.join("2026-12").join("1-0-a.pdf"))));
        assert_eq!(ro.approve(&read(&store.join("daemon.json"))), Err(Deny::Store));
        std::fs::remove_dir_all(&base).ok();
        // As written, in the Windows spelling and case.
        let win_store = std::path::Path::new(r"C:\Users\Me\AppData\Roaming\ai-graph");
        let win_att = std::path::Path::new(r"c:\users\me\appdata\roaming\AI-GRAPH-attachments\2026-12\x.pdf");
        assert!(!crate::runtime::acp::is_under_as_written(win_att, win_store));
        assert!(crate::runtime::acp::is_under_as_written(&win_store.join("daemon.json"), win_store));
    }

    /// The store reached through a link is still the store (`docs/security-gaps-spec.md` 7).
    #[cfg(unix)]
    #[test]
    fn no_read_reaches_the_store_through_a_link() {
        let base = std::env::temp_dir().join(format!("aig-store-link-{}", crate::runtime::new_token()));
        let store = base.join("store");
        std::fs::create_dir_all(&store).unwrap();
        std::os::unix::fs::symlink(&store, base.join("alias")).unwrap();
        let ro = acp_for(false, true, &store);
        for path in [base.join("alias").join("daemon-token"), base.join("alias").join("turns").join("new")] {
            let read = json!({ "kind": "read", "locations": [{ "path": path.display().to_string() }] });
            assert_eq!(ro.approve(&read), Err(Deny::Store), "{}", path.display());
        }
        // And the store named through the link guards its real path.
        let linked = acp_for(false, true, &base.join("alias"));
        let read =
            json!({ "kind": "read", "locations": [{ "path": store.join("daemon-token").display().to_string() }] });
        assert_eq!(linked.approve(&read), Err(Deny::Store));
        let elsewhere =
            json!({ "kind": "read", "locations": [{ "path": base.join("other.txt").display().to_string() }] });
        assert!(ro.allows(&elsewhere));
        std::fs::remove_dir_all(&base).ok();
    }
}
