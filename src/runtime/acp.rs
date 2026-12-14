//! Antigravity (`agy`) turn driver and ACP (JSON-RPC on stdio) client state machine.

use std::io::{BufRead, BufReader, Write as _};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::cli::{OUR_TOOLS, tool_brief};
use super::scheduler::{Ev, StderrTail, TurnJob, TurnOutcome, configure_no_window};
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
        let mut out = TurnOutcome { final_text: String::new(), error: None };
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
        child.lock().unwrap().wait().ok();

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
}

impl Acp {
    pub(super) fn new(job: &TurnJob) -> Self {
        let mut prompt = job.prompt_with_image_guidance();
        let mut has_system = false;
        // The system text rides along with the first prompt, as with Codex.
        if job.first_turn || job.session.is_none() {
            prompt = format!("{}\n\n===\n\n{}", job.system, prompt);
            has_system = true;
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
                let mode = if self.allow_shell { "auto" } else { "default" };
                vec![Self::req(ACP_MODE, "session/set_mode", json!({ "sessionId": sid, "modeId": mode }))]
            }
            _ => vec![Self::req(
                ACP_PROMPT,
                "session/prompt",
                json!({ "sessionId": sid, "prompt": [{ "type": "text", "text": self.prompt }] }),
            )],
        }
    }

    /// Whether to approve a permission request. Our graph tools and read-only tools always pass;
    /// edits and commands pass only when the node may edit files.
    pub(super) fn approve(&self, tool: &Value) -> bool {
        let kind = tool["kind"].as_str().unwrap_or("");
        if kind == "fetch" && !self.allow_web {
            return false;
        }
        if matches!(kind, "read" | "search") {
            let paths = tool_paths(tool, &self.cwd);
            // The store holds every token; no read reaches in, whatever the node may do.
            if paths.iter().any(|p| is_under(p, &self.store_root)) {
                return false;
            }
            // A read-only node's read must say where it reads.
            if paths.is_empty() && !self.allow_shell {
                return false;
            }
        }
        if self.allow_shell || graph_call(tool).is_some() {
            return true;
        }
        if matches!(kind, "read" | "search" | "fetch" | "think") {
            return true;
        }
        if matches!(kind, "execute" | "edit" | "delete" | "move") {
            return false;
        }
        if ["title", "name", "toolName"].iter().filter_map(|k| tool[*k].as_str()).any(is_our_graph_tool) {
            return true;
        }
        is_lazy_graph_mcp_call(tool)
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

    fn handle_agent_request(&self, method: &str, rid: &Value, v: &Value, ev: &mut Vec<Ev>, send: &mut Vec<Value>) {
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

    fn handle_permission_request(&self, rid: &Value, params: &Value, ev: &mut Vec<Ev>, send: &mut Vec<Value>) {
        let allow = self.approve(&params["toolCall"]);
        let want: &[&str] = if allow { &["allow_once", "allow_always"] } else { &["reject_once", "reject_always"] };
        let options = params["options"].as_array().cloned().unwrap_or_default();
        let pick = options
            .iter()
            .find(|o| want.contains(&o["kind"].as_str().unwrap_or("")))
            .and_then(|o| o["optionId"].as_str())
            .map(String::from);
        let outcome = match pick {
            Some(opt) => json!({ "outcome": "selected", "optionId": opt }),
            None => json!({ "outcome": "cancelled" }),
        };
        if !allow {
            let title = params["toolCall"]["title"].as_str().unwrap_or("tool");
            ev.push(Ev::Log(
                LogKind::System,
                format!("권한 거부: {} (파일 수정·명령 실행이 꺼져 있어요)", short(title, 120)),
            ));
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
                let detail = tool_result_text(&update["content"]);
                let failed = update["status"] == "failed";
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
        ev.push(Ev::Final(String::new()));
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

/// Whether `path` is `dir` or inside it, after resolving `..` and (on Windows) ignoring case
/// and slash direction.
fn is_under(path: &std::path::Path, dir: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| {
        let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let mut out = std::path::PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                c => out.push(c),
            }
        }
        let s = out.display().to_string().replace('\\', "/");
        let s = s.trim_end_matches('/').to_string();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    let (p, d) = (norm(path), norm(dir));
    !d.is_empty() && (p == d || p.starts_with(&format!("{d}/")))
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

    use super::{Acp, TurnJob};

    #[test]
    fn streams_a_throttled_draft_and_keeps_complete_tool_output() {
        let job = TurnJob {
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
            assert!(acp.approve(&json!({ "kind": "other", "name": format!("mcp__graph__{tool}") })));
            assert!(acp.approve(&json!({
                "kind": "other", "name": "call_mcp_tool",
                "rawInput": { "ServerName": "graph", "ToolName": tool }
            })));
            assert!(!acp.approve(&json!({
                "kind": "other", "name": "call_mcp_tool",
                "rawInput": { "ServerName": "other", "ToolName": tool }
            })));
        }
        assert!(!acp.approve(&json!({ "kind": "execute", "name": "shell" })));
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
            assert!(acp.approve(&call("graph", tool, json!({}))), "{tool}");
        }
        assert!(!acp.approve(&call("other", "list_peers", json!({}))), "another server's tool of the same name");
        assert!(!acp.approve(&call("graph", "delete_all", json!({}))));
        let command = |text: &str| {
            json!({
                "sessionUpdate": "tool_call", "kind": "execute", "name": "run_command", "title": text,
                "rawInput": { "CommandLine": text, "ServerName": "graph", "ToolName": "list_peers" }
            })
        };
        for text in ["list_peers ; rm -r notes", "graph/list_peers", "mcp__graph__list_peers", "call_mcp_tool"] {
            assert!(!acp.approve(&command(text)), "{text}");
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
            assert!(!acp.approve(&read), "shell={shell}");
            let search = json!({ "kind": "search", "rawInput": { "path": root.display().to_string() } });
            assert!(!acp.approve(&search));
            // Sneaking in with `..` doesn't help.
            let sneaky = root.join("sub").join("..").join("daemon-token");
            assert!(
                !acp.approve(&json!({ "kind": "read", "rawInput": { "file_path": sneaky.display().to_string() } }))
            );
        }
        // A sibling folder that only starts with the same name is not the store.
        let sibling = std::env::temp_dir().join("aig-store-guard-other").join("f.txt");
        assert!(
            acp_for(false, true, &root)
                .approve(&json!({ "kind": "read", "locations": [{ "path": sibling.display().to_string() }] }))
        );
    }

    #[test]
    fn a_read_only_node_must_say_what_it_reads_and_the_web_follows_allow_web() {
        let root = std::env::temp_dir().join("aig-store-guard-2");
        let ro = acp_for(false, true, &root);
        assert!(!ro.approve(&json!({ "kind": "read", "title": "read_file" })), "no path, no read");
        assert!(ro.approve(&json!({ "kind": "read", "locations": [{ "path": "notes.md" }] })));
        assert!(ro.approve(&json!({ "kind": "fetch", "title": "web" })));
        assert!(!acp_for(false, false, &root).approve(&json!({ "kind": "fetch", "title": "web" })));
        assert!(
            !acp_for(true, false, &root).approve(&json!({ "kind": "fetch", "title": "web" })),
            "the web is separate from the shell"
        );
        assert!(
            acp_for(true, true, &root).approve(&json!({ "kind": "search", "title": "grep" })),
            "a trusted node may search anywhere else"
        );
    }
}
