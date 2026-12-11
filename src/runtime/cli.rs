//! Claude CLI & Codex CLI subprocess execution and streaming JSON event parsing.

use std::io::{BufRead, BufReader, Write as _};
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use serde_json::{Value, json};

use crate::model::Runtime as Rt;

use super::scheduler::{Ev, StderrTail, TurnJob, TurnOutcome, configure_no_window};
use super::{AgentRuntime, LogKind, OUR_TOOLS as BASE_TOOLS, retained, short};

/// Complete graph tool registry shared by CLI allowlists and ACP permissions.
pub(super) const OUR_TOOLS: [&str; BASE_TOOLS.len() + 3] = {
    let mut tools = [""; BASE_TOOLS.len() + 3];
    let mut i = 0;
    while i < BASE_TOOLS.len() {
        tools[i] = BASE_TOOLS[i];
        i += 1;
    }
    tools[i] = "spawn_group";
    tools[i + 1] = "archive_group";
    tools[i + 2] = "peek_log";
    tools
};

impl AgentRuntime {
    /// Reads the CLI's JSON event stream until it exits.
    pub(super) fn drive_cli(&self, id: u64, runtime: Rt, mut child: Child) -> TurnOutcome {
        let stdout = child.stdout.take();
        let err_tail = StderrTail::spawn(child.stderr.take());
        let child = self.register_process(id, child);

        let mut out = TurnOutcome { final_text: String::new(), error: None };
        let mut last_touch = Instant::now();
        if let Some(stdout) = stdout {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let events = match runtime {
                    Rt::ClaudeCli => parse_claude(&v),
                    Rt::CodexCli | Rt::Agy => parse_codex(&v),
                };
                if !self.apply_turn_events(id, events, &mut out, &mut last_touch) {
                    break;
                }
            }
        }

        let status = child.lock().unwrap().wait();
        if out.error.is_none()
            && let Ok(st) = status
            && !st.success()
        {
            out.error = Some(format!("프로세스 종료 코드 {:?}\n{}", st.code(), err_tail.text()));
        }
        out
    }
}

pub(super) fn spawn_cli(job: &TurnJob) -> anyhow::Result<Child> {
    let workdir = &job.workdir;
    anyhow::ensure!(workdir.is_dir(), "작업 폴더가 없어요: {}", workdir.display());

    let (mut cmd, prompt) = match job.node.runtime {
        Rt::ClaudeCli => (build_claude_command(job), job.prompt_with_image_guidance()),
        Rt::CodexCli => build_codex_command(job),
        Rt::Agy => anyhow::bail!("Antigravity는 ACP로 실행돼요"),
    };

    cmd.current_dir(workdir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_no_window(&mut cmd);

    let mut child =
        cmd.spawn().map_err(|e| anyhow::anyhow!("{} 실행 실패: {e}", job.node.runtime.label()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes())?;
    }
    Ok(child)
}

fn build_claude_command(job: &TurnJob) -> Command {
    let n = &job.node;
    let mut cmd = Command::new("claude");
    let mcp = json!({ "mcpServers": { "graph": { "type": "http", "url": job.mcp_url } } }).to_string();
    let mut tools: Vec<String> = OUR_TOOLS.iter().map(|t| format!("mcp__graph__{t}")).collect();
    tools.extend(["Read", "Glob", "Grep", "WebSearch", "WebFetch"].map(String::from));
    if n.allow_shell {
        tools.extend(["Edit", "Write", "Bash"].map(String::from));
    }

    cmd.args(["-p", "--output-format", "stream-json", "--verbose", "--strict-mcp-config"])
        .arg("--mcp-config")
        .arg(mcp)
        .args(["--permission-mode", if n.allow_shell { "acceptEdits" } else { "default" }])
        .arg("--allowedTools")
        .arg(tools.join(","))
        .arg("--append-system-prompt")
        .arg(&job.system);
    if !n.model.trim().is_empty() {
        cmd.args(["--model", n.model.trim()]);
    }
    if let Some(effort) = crate::capabilities::cli_effort(n.runtime, &n.effort) {
        cmd.args(["--effort", effort]);
    }
    if let Some(sid) = &job.session {
        cmd.args(["--resume", sid]);
    }
    cmd
}

pub(super) fn build_codex_command(job: &TurnJob) -> (Command, String) {
    let n = &job.node;
    let mut cmd = Command::new("codex");
    let sandbox = if n.allow_shell { "workspace-write" } else { "read-only" };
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
        user_prompt
    };
    (cmd, prompt)
}

pub(super) fn tool_brief(name: &str, input: &Value) -> String {
    let name = name.strip_prefix("mcp__graph__").unwrap_or(name);
    let pick = |keys: &[&str]| keys.iter().find_map(|key| input[*key].as_str());
    let path = pick(&["file_path", "path", "file", "target_file", "TargetFile", "AbsolutePath"]);
    match name.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "run_command" | "command" | "exec_command" => {
            if let Some(cmd) = pick(&["command", "cmd", "CommandLine"]) { return format!("$ {}", short(cmd, 160)); }
        }
        "read" | "read_file" | "view_file" => {
            if let Some(path) = path { return format!("Read {}", short(path, 160)); }
        }
        "edit" | "write" | "write_file" | "edit_file" | "replace_file_content" | "multiedit" => {
            if let Some(path) = path { return format!("Edit {}", short(path, 160)); }
        }
        "send_message" => {
            if let Some(to) = pick(&["target", "to", "recipient"]) {
                return format!("→ {to}: {}", short(input["content"].as_str().unwrap_or(""), 140));
            }
        }
        "reply_message" => {
            if let Some(id) = input["request_id"].as_u64() {
                return format!("↩ req {id}: {}", short(input["content"].as_str().unwrap_or(""), 140));
            }
        }
        _ => {}
    }
    let args = match input {
        Value::Object(m) if m.len() == 1 => m
            .values()
            .next()
            .map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))
            .unwrap_or_default(),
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
        Some("rate_limit_event") => crate::quota::record_claude_rate_limit(&v["rate_limit_info"]),
        _ => {}
    }
    out
}

fn parse_claude_assistant(v: &Value, out: &mut Vec<Ev>) {
    for b in v["message"]["content"].as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => {
                let t = b["text"].as_str().unwrap_or_default();
                if !t.trim().is_empty() {
                    out.push(Ev::Text(t.to_string()));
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
                out.push(Ev::Log(LogKind::Tool, tool_brief(name, &b["input"])));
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
            Value::Array(parts) => {
                parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n")
            }
            other => other.to_string(),
        };
        let kind = if b["is_error"] == true { LogKind::Error } else { LogKind::ToolResult };
        out.push(Ev::Log(kind, retained(&text, 6144)));
    }
}

fn parse_claude_result(v: &Value, out: &mut Vec<Ev>) {
    if let Some(sid) = v["session_id"].as_str() {
        out.push(Ev::Session(sid.to_string()));
    }
    let cost = v["total_cost_usd"].as_f64();
    if let Some(c) = cost {
        out.push(Ev::Log(LogKind::System, format!("턴 종료 · 비용 ${c:.4}")));
    }
    let u = &v["usage"];
    let tok = |k: &str| u[k].as_u64().unwrap_or(0);
    let input = tok("input_tokens") + tok("cache_read_input_tokens") + tok("cache_creation_input_tokens");
    let output = tok("output_tokens");
    if input > 0 || output > 0 || cost.is_some() {
        out.push(Ev::Usage { input, output, cost });
    }
    if v["is_error"] == true {
        let msg = v["result"].as_str().unwrap_or("error").to_string();
        out.push(Ev::Failed(msg));
    } else if let Some(r) = v["result"].as_str() {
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
        Some("item.completed") => parse_codex_item(&v["item"], &mut out),
        Some("turn.completed") => {
            let u = &v["usage"];
            let input = u["input_tokens"].as_u64();
            let output = u["output_tokens"].as_u64();
            if input.is_some() || output.is_some() {
                let i = input.unwrap_or(0);
                let o = output.unwrap_or(0);
                out.push(Ev::Log(LogKind::System, format!("턴 종료 · 입력 {i} / 출력 {o} 토큰")));
                out.push(Ev::Usage { input: i, output: o, cost: None });
            }
        }
        Some("turn.failed") => {
            let msg = v["error"]["message"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| v["error"].to_string());
            out.push(Ev::Failed(short(&msg, 500)));
        }
        Some("error") => {
            out.push(Ev::Failed(short(v["message"].as_str().unwrap_or("error"), 500)));
        }
        _ => {}
    }
    out
}

fn parse_codex_item(it: &Value, out: &mut Vec<Ev>) {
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
            let cmd = it["command"].as_str().unwrap_or_default();
            out.push(Ev::Log(LogKind::Tool, format!("$ {}", short(cmd, 200))));
            let o = it["aggregated_output"].as_str().unwrap_or_default();
            if !o.trim().is_empty() {
                out.push(Ev::Log(LogKind::ToolResult, retained(o, 6144)));
            }
        }
        Some("mcp_tool_call") => {
            let tool = it["tool"].as_str().unwrap_or("tool");
            out.push(Ev::Log(LogKind::Tool, tool_brief(tool, &it["arguments"])));
            if it["status"] == "failed" {
                out.push(Ev::Log(LogKind::Error, retained(&it["error"].to_string(), 6144)));
            } else if let Some(result) = it.get("result").filter(|r| !r.is_null()) {
                let text = match result["content"].as_array() {
                    Some(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
                    None => result.as_str().map(String::from).unwrap_or_else(|| result.to_string()),
                };
                if !text.trim().is_empty() { out.push(Ev::Log(LogKind::ToolResult, retained(&text, 6144))); }
            }
        }
        Some("file_change") => {
            let files: Vec<String> = it["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    format!(
                        "{} {}",
                        c["kind"].as_str().unwrap_or(""),
                        c["path"].as_str().unwrap_or("")
                    )
                })
                .collect();
            out.push(Ev::Log(LogKind::Tool, format!("파일 변경: {}", files.join(", "))));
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

    #[test]
    fn orchestration_tools_are_allowed_in_claude_and_codex_commands() {
        let job = TurnJob {
            node: AgentNode { runtime: Runtime::CodexCli, allow_shell: false, ..AgentNode::default() },
            workdir: ".".into(),
            session: None,
            first_turn: true,
            mcp_url: "http://127.0.0.1:1/mcp/test".into(),
            system: String::new(),
            prompt: "Inspect orchestration tools".into(),
        };
        let claude = build_claude_command(&job);
        let claude_args: Vec<_> = claude.get_args().map(|arg| arg.to_string_lossy()).collect();
        let allowlist = claude_args.windows(2)
            .find(|pair| pair[0] == "--allowedTools").unwrap()[1].split(',').collect::<Vec<_>>();
        let (codex, _) = build_codex_command(&job);
        let codex_args: Vec<_> = codex.get_args().map(|arg| arg.to_string_lossy()).collect();
        for tool in ["spawn_group", "archive_group", "peek_log"] {
            assert!(allowlist.contains(&format!("mcp__graph__{tool}").as_str()));
            let setting = format!("mcp_servers.graph.tools.{tool}.approval_mode=\"approve\"");
            assert!(codex_args.windows(2).any(|pair| pair[0] == "-c" && pair[1] == setting));
        }
    }
}
