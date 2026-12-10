//! Minimal MCP server (streamable HTTP, JSON responses) on 127.0.0.1.
//!
//! Each node talks to `/mcp/<token>`. The token identifies the caller, so `from`
//! is never taken from tool arguments and edges are enforced server-side.


use std::io::Read as _;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::runtime::AgentRuntime;

/// Maximum JSON-RPC request body size (4 MiB).
const MAX_BODY_BYTES: u64 = 4 * 1024 * 1024;

pub fn serve(server: Arc<tiny_http::Server>, rt: AgentRuntime) {
    for req in server.incoming_requests() {
        if rt.is_shutdown() {
            break;
        }
        let rt = rt.clone();
        std::thread::spawn(move || handle_http(req, rt));
    }
}

fn parse_token(url: &str) -> Option<&str> {
    url.strip_prefix("/mcp/")?.split(['?', '/']).next().filter(|t| !t.is_empty())
}

fn handle_http(mut req: tiny_http::Request, rt: AgentRuntime) {
    let Some(token) = parse_token(req.url()).map(str::to_string) else {
        respond(req, 401, None);
        return;
    };
    let Some(node) = rt.node_for_token(&token) else {
        respond(req, 401, None);
        return;
    };
    match req.method() {
        tiny_http::Method::Post => {}
        tiny_http::Method::Delete => {
            respond(req, 200, None);
            return;
        }
        _ => {
            // No server-initiated stream.
            respond(req, 405, None);
            return;
        }
    }
    let mut body = String::new();
    if req.as_reader().take(MAX_BODY_BYTES + 1).read_to_string(&mut body).is_err() {
        respond(req, 400, None);
        return;
    }
    if body.len() as u64 > MAX_BODY_BYTES {
        respond(req, 413, Some(error_obj(Value::Null, -32600, "request too large")));
        return;
    }
    let Ok(msg) = serde_json::from_str::<Value>(&body) else {
        respond(req, 400, Some(error_obj(Value::Null, -32700, "parse error")));
        return;
    };
    let reply = match msg {
        Value::Array(batch) => {
            let out: Vec<Value> = batch.into_iter().filter_map(|m| handle(&rt, node, m)).collect();
            (!out.is_empty()).then_some(Value::Array(out))
        }
        m => handle(&rt, node, m),
    };
    match reply {
        Some(v) => respond(req, 200, Some(v)),
        None => respond(req, 202, None),
    }
}

fn respond(req: tiny_http::Request, code: u16, body: Option<Value>) {
    let resp = match body {
        Some(v) => tiny_http::Response::from_string(v.to_string())
            .with_status_code(code)
            .with_header("Content-Type: application/json".parse::<tiny_http::Header>().unwrap()),
        None => tiny_http::Response::from_string(String::new()).with_status_code(code),
    };
    req.respond(resp).ok();
}

fn error_obj(id: Value, code: i64, msg: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": msg } })
}

/// Handles one JSON-RPC message. Notifications (no id) return None.
fn handle(rt: &AgentRuntime, node: u64, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => {
            let version = msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18");
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "ai-graph", "version": "0.1.0" },
                "instructions": "Tools for talking to other agents in the graph. You can only send to your peers."
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let allowed = rt.tools_for(node);
            let tools: Vec<Value> = tool_defs()
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|t| t["name"].as_str().is_some_and(|n| allowed.contains(&n)))
                .collect();
            json!({ "tools": tools })
        }
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or_default();
            let args = &msg["params"]["arguments"];
            let content = args["content"].as_str().or(args["message"].as_str());
            let out = if !rt.tools_for(node).contains(&name) {
                Err(format!("tool {name} is not available to you"))
            } else {
                match name {
                    "list_peers" => Ok(rt.tool_list_peers(node)),
                    "send_message" => match (args["target"].as_str().or(args["to"].as_str()), content) {
                        (Some(t), Some(c)) => rt.tool_send(node, t, c),
                        _ => Err("send_message needs `target` and `content`".to_string()),
                    },
                    "reply_message" => {
                        let rid = args["request_id"]
                            .as_u64()
                            .or_else(|| args["request_id"].as_str().and_then(|s| s.trim().parse().ok()));
                        match (rid, content) {
                            (Some(r), Some(c)) => rt.tool_reply(node, r, c),
                            _ => Err("reply_message needs `request_id` and `content`".to_string()),
                        }
                    }
                    "post_group" => match content {
                        Some(c) => {
                            let mentions: Vec<String> = match &args["mentions"] {
                                Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
                                Value::String(s) => s.split([',', ' ']).filter(|x| !x.is_empty()).map(String::from).collect(),
                                _ => Vec::new(),
                            };
                            rt.tool_post_group(node, c, &mentions)
                        }
                        None => Err("post_group needs `content`".to_string()),
                    },
                    "add_member" => rt.tool_add_member(node, args),
                    "spawn_node" => rt.tool_spawn_node(node, args),
                    "archive_node" => match args["target"].as_str().or(args["name"].as_str()) {
                        Some(t) => rt.tool_archive_node(node, t),
                        None => Err("archive_node needs `target`".to_string()),
                    },
                    other => Err(format!("unknown tool {other}")),
                }
            };
            match out {
                Ok(v) => json!({ "content": [{ "type": "text", "text": v.to_string() }], "isError": false }),
                Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
            }
        }
        "resources/list" => json!({ "resources": [] }),
        "prompts/list" => json!({ "prompts": [] }),
        _ => return Some(error_obj(id, -32601, "method not found")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn tool_defs() -> Value {
    json!([
        {
            "name": "list_peers",
            "description": "List the agents you can send requests to (your outgoing edges), with their role and status.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "send_message",
            "description": "Send a request to one of your peers. Asynchronous: returns a request_id immediately; the reply arrives later as a new turn. After sending, end your turn rather than waiting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Peer name or id (see list_peers)." },
                    "content": { "type": "string", "description": "The request. Include all context the peer needs." }
                },
                "required": ["target", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "reply_message",
            "description": "Answer a request you received. Each request can be answered once.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "request_id": { "type": "integer", "description": "The id from the [request N from ...] header." },
                    "content": { "type": "string", "description": "Your answer." }
                },
                "required": ["request_id", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "post_group",
            "description": "Send the same request to your group mates: everyone, or only those in `mentions`. Each copy is an async request; every reply arrives later as a new turn. End your turn after posting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": { "type": "string", "description": "The request, with all context the members need." },
                    "mentions": { "type": "array", "items": { "type": "string" }, "description": "Member names to address. Omit for the whole group." }
                },
                "required": ["content"],
                "additionalProperties": false
            }
        },
        {
            "name": "add_member",
            "description": "Vector groups only: add a new specialist agent to your group (up to the group's size cap). It inherits at most your permissions.",
            "inputSchema": agent_schema()
        },
        {
            "name": "spawn_node",
            "description": "Create a new child agent for a sub-task. It is connected to you automatically (you → it) so you can send it requests. Inherits at most your permissions. Limited in total count, children per agent and depth.",
            "inputSchema": agent_schema()
        },
        {
            "name": "archive_node",
            "description": "Retire an agent you created when its work is done. It keeps its log but receives nothing more, and stops counting toward your limits.",
            "inputSchema": {
                "type": "object",
                "properties": { "target": { "type": "string", "description": "Name or id of an agent you spawned." } },
                "required": ["target"],
                "additionalProperties": false
            }
        }
    ])
}

/// Arguments for creating an agent (`spawn_node`, `add_member`).
fn agent_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "Short unique name, e.g. \"tester\"." },
            "description": { "type": "string", "description": "What it does; shown to agents that can reach it." },
            "system_prompt": { "type": "string", "description": "Instructions for the new agent." },
            "runtime": { "type": "string", "enum": ["claude", "codex", "agy"], "description": "Which CLI runs it. Defaults to yours." },
            "model": { "type": "string", "description": "Model id. Defaults to yours when the runtime is the same." },
            "allow_shell": { "type": "boolean", "description": "Let it edit files and run commands (never more than you)." },
            "allow_spawn": { "type": "boolean", "description": "Let it create agents too (spawn_node only; within the depth limit)." }
        },
        "required": ["name", "description"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::parse_token;

    #[test]
    fn parse_token_requires_mcp_prefix() {
        assert_eq!(parse_token("/mcp/abc123"), Some("abc123"));
        assert_eq!(parse_token("/mcp/abc123?foo=1"), Some("abc123"));
        assert_eq!(parse_token("/mcp/abc123/extra"), Some("abc123"));
        assert_eq!(parse_token("/mcp/"), None);
        assert_eq!(parse_token("/other/abc123"), None);
        assert_eq!(parse_token("abc123"), None);
    }
}
