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

/// Protocol versions this server speaks, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// The version to answer `initialize` with: the client's if it is one of ours, else our newest
/// (a client that can't speak that one disconnects).
fn negotiated_version(asked: Option<&str>) -> &'static str {
    PROTOCOL_VERSIONS.into_iter().find(|v| Some(*v) == asked).unwrap_or(PROTOCOL_VERSIONS[0])
}

/// A tool call's answer while the backend is stopping.
const STOPPING: &str = "The backend is stopping, so this call may not be saved. Your turn stops now and is \
    continued after the restart: check then whether it was done, and make the call again if not.";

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

/// The caller's token: an `Authorization: Bearer` header (kept out of URLs and logs), or the
/// older `/mcp/<token>` path.
fn request_token(req: &tiny_http::Request) -> Option<String> {
    if !req.url().starts_with("/mcp") {
        return None;
    }
    let bearer = req
        .headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))
        .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    bearer.or_else(|| parse_token(req.url()).map(str::to_string))
}

fn handle_http(mut req: tiny_http::Request, rt: AgentRuntime) {
    // Agents' CLIs never send `Origin`; a browser does, for a page that tries to reach this
    // port (also through DNS rebinding).
    if req.headers().iter().any(|h| h.field.equiv("Origin")) {
        respond(req, 403, None);
        return;
    }
    let Some(token) = request_token(&req) else {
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
            let version = negotiated_version(msg["params"]["protocolVersion"].as_str());
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "ai-graph", "version": env!("CARGO_PKG_VERSION") },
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
            // An agent must not go on as if a message had gone out that a restart forgets. Its turn
            // is continued then, so it can make the call again.
            let change = rt.enter_change();
            let out = if change.is_none() {
                Err(STOPPING.to_string())
            } else if !rt.tools_for(node).contains(&name) {
                Err(format!("tool {name} is not available to you"))
            } else {
                match name {
                    "list_peers" => match args.get("include_archived") {
                        None => Ok(rt.tool_list_peers(node, false)),
                        Some(Value::Bool(include)) => Ok(rt.tool_list_peers(node, *include)),
                        Some(_) => Err("list_peers `include_archived` must be a boolean".to_string()),
                    },
                    "send_message" => match (args["target"].as_str().or(args["to"].as_str()), content) {
                        (Some(t), Some(c)) => for_request(args, "send_message")
                            .and_then(|r| rt.tool_send_for(node, t, c, r, args["title"].as_str())),
                        _ => Err("send_message needs `target` and `content`".to_string()),
                    },
                    "notify" => match (args["target"].as_str().or(args["to"].as_str()), content) {
                        (Some(t), Some(c)) if !c.trim().is_empty() => {
                            ttl_min(args).and_then(|ttl| rt.tool_notify(node, t, c, ttl))
                        }
                        _ => Err("notify needs `target` and `content`".to_string()),
                    },
                    "reply_message" => {
                        let rid = args["request_id"]
                            .as_u64()
                            .or_else(|| args["request_id"].as_str().and_then(|s| s.trim().parse().ok()));
                        let withdraw = match args.get("withdraw_questions") {
                            None | Some(Value::Null) => Ok(false),
                            Some(Value::Bool(w)) => Ok(*w),
                            Some(_) => Err("reply_message `withdraw_questions` must be a boolean".to_string()),
                        };
                        match (rid, content, withdraw) {
                            (_, _, Err(e)) => Err(e),
                            (Some(r), Some(c), Ok(w)) => rt.tool_reply_with(node, r, c, w),
                            _ => Err("reply_message needs `request_id` and `content`".to_string()),
                        }
                    }
                    "cancel_request" => {
                        let rid = args["request_id"]
                            .as_u64()
                            .or_else(|| args["request_id"].as_str().and_then(|s| s.trim().parse().ok()));
                        let stop_waiting = match args.get("stop_waiting") {
                            None | Some(Value::Null) => Ok(false),
                            Some(Value::Bool(stop)) => Ok(*stop),
                            Some(_) => Err("cancel_request `stop_waiting` must be a boolean".to_string()),
                        };
                        match (rid, args.get("reason"), stop_waiting) {
                            (None, _, _) => Err("cancel_request needs `request_id`".to_string()),
                            (_, _, Err(e)) => Err(e),
                            (Some(r), None | Some(Value::Null), Ok(stop)) => {
                                rt.tool_cancel_request(node, r, None, stop)
                            }
                            (Some(r), Some(Value::String(reason)), Ok(stop)) => {
                                rt.tool_cancel_request(node, r, Some(reason), stop)
                            }
                            (Some(_), Some(_), _) => Err("cancel_request `reason` must be a string".to_string()),
                        }
                    }
                    "post_group" => match content {
                        Some(c) => {
                            let mentions: Vec<String> = match &args["mentions"] {
                                Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
                                Value::String(s) => {
                                    s.split([',', ' ']).filter(|x| !x.is_empty()).map(String::from).collect()
                                }
                                _ => Vec::new(),
                            };
                            match args.get("fyi") {
                                None | Some(Value::Null | Value::Bool(false)) if args.get("ttl_min").is_some() => {
                                    Err("post_group `ttl_min` needs `fyi: true`".to_string())
                                }
                                None | Some(Value::Null | Value::Bool(false)) => for_request(args, "post_group")
                                    .and_then(|r| {
                                        rt.tool_post_group_for(node, c, &mentions, r, args["title"].as_str())
                                    }),
                                Some(Value::Bool(true)) if !args["for_request"].is_null() => {
                                    Err("post_group `for_request` is for requests, not with `fyi: true`".to_string())
                                }
                                Some(Value::Bool(true)) => {
                                    ttl_min(args).and_then(|ttl| rt.tool_post_group_fyi(node, c, &mentions, ttl))
                                }
                                Some(_) => Err("post_group `fyi` must be a boolean".to_string()),
                            }
                        }
                        None => Err("post_group needs `content`".to_string()),
                    },
                    "ask" => rt.tool_ask(node, args),
                    "drawing_guide" => Ok(crate::drawing::guide::guide().into()),
                    "add_member" => rt.tool_add_member(node, args),
                    "spawn_node" => rt.tool_spawn_node(node, args),
                    "spawn_group" => rt.tool_spawn_group(node, args),
                    "create_graph" => check_args(&graph_schema(), args, "create_graph")
                        .and_then(|()| rt.tool_create_graph(node, args)),
                    "archive_node" => match args["target"].as_str().or(args["name"].as_str()) {
                        Some(t) => rt.tool_archive_node(node, t),
                        None => Err("archive_node needs `target`".to_string()),
                    },
                    "archive_group" => match args["target"].as_str().or(args["name"].as_str()) {
                        Some(t) => rt.tool_archive_group(node, t),
                        None => Err("archive_group needs `target`".to_string()),
                    },
                    "peek_log" => match args["target"].as_str().or(args["name"].as_str()) {
                        Some(t) => log_limit(args).and_then(|limit| rt.tool_peek_log(node, t, limit)),
                        None => Err("peek_log needs `target`".to_string()),
                    },
                    "get_graph" => {
                        check_args(&get_graph_schema(), args, "get_graph").and_then(|()| rt.tool_get_graph(node, args))
                    }
                    "edit_graph" => check_args(&edit_graph_schema(), args, "edit_graph")
                        .and_then(|()| rt.tool_edit_graph(node, args)),
                    other => Err(format!("unknown tool {other}")),
                }
            };
            let kept = change.is_none_or(|c| c.is_kept());
            match out.and_then(|v| if kept { Ok(v) } else { Err(STOPPING.to_string()) }) {
                Ok(v) => {
                    // A text goes as it is: quoted, its own quotes would read as escaped.
                    let text = v.as_str().map_or_else(|| v.to_string(), String::from);
                    json!({ "content": [{ "type": "text", "text": text }], "isError": false })
                }
                Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
            }
        }
        "resources/list" => json!({ "resources": [] }),
        "prompts/list" => json!({ "prompts": [] }),
        _ => return Some(error_obj(id, -32601, "method not found")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn log_limit(args: &Value) -> Result<Option<usize>, String> {
    match args.get("limit") {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| "peek_log `limit` must be a non-negative integer".to_string()),
    }
}

/// The request a new request is for (`for_request`), given as a number or a numeric string;
/// `None` = the request of this turn.
fn for_request(args: &Value, tool: &str) -> Result<Option<u64>, String> {
    let value = &args["for_request"];
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
        .map(Some)
        .ok_or_else(|| format!("{tool} `for_request` must be a request id"))
}

/// How long a notice waits to be read, in minutes; `None` = until it is.
fn ttl_min(args: &Value) -> Result<Option<u32>, String> {
    match args.get("ttl_min") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| "`ttl_min` must be a whole number of minutes, at least 1".to_string()),
    }
}

/// Checks `value` against a tool's schema. Only for `create_graph`: what it makes stays, so a
/// misspelled or mistyped field must not be ignored silently.
fn check_args(schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    let kind = schema["type"].as_str().unwrap_or_default();
    let fits = match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_u64(),
        _ => true,
    };
    if !fits {
        return Err(format!("{at} must be of type {kind}"));
    }
    if let Some(allowed) = schema["enum"].as_array()
        && !allowed.contains(value)
    {
        return Err(format!("{at} must be one of {}", schema["enum"]));
    }
    for key in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if value[key].is_null() {
            return Err(format!("{at} needs `{key}`"));
        }
    }
    for (key, field) in value.as_object().into_iter().flatten() {
        let Some(schema) = schema["properties"].get(key) else { return Err(format!("{at} has no field `{key}`")) };
        if !field.is_null() {
            check_args(schema, field, &format!("{at}.{key}"))?;
        }
    }
    for (i, item) in value.as_array().into_iter().flatten().enumerate() {
        check_args(&schema["items"], item, &format!("{at}[{i}]"))?;
    }
    Ok(())
}

pub(crate) fn tool_defs() -> Value {
    json!([
        {
            "name": "list_peers",
            "description": "List reachable peers with role, status, active request, inbox length, turn usage, idle time, last tool, and your open request ids. Archived peers are hidden by default. A peer with \"limit\" can't work until then; prefer another peer for new work, or ask the user. When model_from or effort_from is \"cli\" or \"app\", the value is the default in use, not that agent's setting: a new agent doesn't need it written in. model_version is what that model last ran as on this machine. When you create an agent, pass the alias (\"opus\"), not a version, unless the user asked for a fixed one.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_archived": { "type": "boolean", "default": false, "description": "Include archived peers." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "send_message",
            "description": "Send a request to one of your peers. Asynchronous: returns a request_id immediately; the reply arrives later as a new turn. After sending, end your turn rather than waiting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Peer name or id (see list_peers)." },
                    "title": { "type": "string", "description": "Always give one. What you ask for, in a few words: the user sees it as the name of this work. Name the work and what it is about, in the user's language, up to 30 characters, like \"첨부 올리기 검토\" or \"Fix the login test\". No request ids, paths, greetings or markdown. The peer doesn't see it, so say everything in `content` too." },
                    "content": { "type": "string", "description": "The request. Include all context the peer needs." },
                    "for_request": { "type": "integer", "description": "Optional. An open request sent to you that this one is for. Defaults to the request of this turn." }
                },
                "required": ["target", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "notify",
            "description": "Leave an FYI for one of your peers. For FYIs that need no reply, use this instead of send_message: it starts no turn and gets no reply; the peer reads it at the top of its next turn.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Peer name or id (see list_peers)." },
                    "content": { "type": "string", "description": "What the peer should know." },
                    "ttl_min": { "type": "integer", "minimum": 1, "description": "Drop it if still unread after this many minutes. Omit to keep it until read." }
                },
                "required": ["target", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "reply_message",
            "description": "Answer a request you received. Each request can be answered once. Refused while requests you sent for it are still open, while questions you asked for it are open, and while an answer to them waits unread. After calling it, don't repeat the answer in your final message.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "request_id": { "type": "integer", "description": "The id from the [request N from ...] header." },
                    "content": { "type": "string", "description": "Your answer." },
                    "withdraw_questions": { "type": "boolean", "default": false, "description": "Optional. Take back the questions you asked for this request (ask) and answer now." }
                },
                "required": ["request_id", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "ask",
            "description": "Asks without closing your request; the answer comes as a new turn. Use to:\"user\" only for what only the user can decide. By default it asks whoever sent you the request you are handling. One question per call; ask everything you need before ending your turn.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": { "type": "string", "maxLength": 300, "description": "One question." },
                    "context": { "type": "string", "maxLength": 2000, "description": "Only the background needed to answer." },
                    "options": {
                        "type": "array", "minItems": 2, "maxItems": 6,
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": { "type": "string", "maxLength": 80 },
                                "detail": { "type": "string", "maxLength": 200 }
                            },
                            "required": ["label"],
                            "additionalProperties": false
                        },
                        "description": "Choices, each with a different label."
                    },
                    "recommend": { "type": "string", "description": "The label you recommend." },
                    "default": { "type": "string", "maxLength": 300, "description": "Only with to:\"user\" while handling a request: what you go on with meanwhile (a label if there are options). You keep working; the answer comes only if the user chooses something else." },
                    "to": { "type": "string", "enum": ["requester", "user"], "default": "requester", "description": "requester: whoever sent you the request you are handling. user: the user, directly." }
                },
                "required": ["question"],
                "additionalProperties": false
            }
        },
        {
            "name": "cancel_request",
            "description": "Take back a request you sent that nobody is working on right now, together with the requests it led to. The peer drops it and no reply comes; send the work to another peer if it still needs doing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "request_id": { "type": "integer", "description": "The id send_message or post_group gave you." },
                    "reason": { "type": "string", "maxLength": 500, "description": "Why, for the peer's log." },
                    "stop_waiting": { "type": "boolean", "default": false, "description": "Optional. If true and the request can't be cancelled because someone is working on it, stop waiting for it instead; its reply will only be logged." }
                },
                "required": ["request_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "post_group",
            "description": "Send the same request to your group mates: everyone, or only those in `mentions`. Each copy is an async request; every reply arrives later as a new turn. End your turn after posting. For FYIs that need no reply, set `fyi`: members read it at the top of their next turn, and it costs none.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Always give one, but not with `fyi`. What you ask for, in a few words, as the user will see it (see send_message)." },
                    "content": { "type": "string", "description": "The request, with all context the members need." },
                    "mentions": { "type": "array", "items": { "type": "string" }, "description": "Member names to address. Omit for the whole group." },
                    "fyi": { "type": "boolean", "default": false, "description": "Leave a notice instead of sending requests: no turn, no reply." },
                    "ttl_min": { "type": "integer", "minimum": 1, "description": "With `fyi`: drop the notice if still unread after this many minutes." },
                    "for_request": { "type": "integer", "description": "Optional. An open request sent to you that this one is for. Defaults to the request of this turn." }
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
            "name": "spawn_group",
            "description": "Create a vector or array group for a sub-task, connected to you automatically. Members inherit at most your permissions and start with spawning disabled; the first member is the leader. Empty or omitted members create two default agents. Only a group leader may spawn from inside a group.",
            "inputSchema": group_schema()
        },
        {
            "name": "create_graph",
            "description": "Create a separate new graph: a team of agents for the same work folder, shown in the app's graph list. Use it when the user asks for a new graph; to add agents to the graph you are in, use spawn_node or spawn_group. The agents get at most your permissions. They are not your peers: nothing runs until the user opens the graph and sends one of them a message.",
            "inputSchema": graph_schema()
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
        },
        {
            "name": "archive_group",
            "description": "Stop and archive every member of a group you created. Logs are kept, and archived members stop counting toward spawn limits.",
            "inputSchema": {
                "type": "object",
                "properties": { "target": { "type": "string", "description": "Name or id of a group whose members you spawned." } },
                "required": ["target"],
                "additionalProperties": false
            }
        },
        {
            "name": "drawing_guide",
            "description": "How to write the charts and flowcharts the app draws in the chat.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "get_graph",
            "description": "Read this graph: its agents (id, role, runtime, model, permissions, status, whether you may change them and why not), groups, edges and rev. Pass `agents` to also get their full system_prompt. Call it before edit_graph.",
            "inputSchema": get_graph_schema()
        },
        {
            "name": "edit_graph",
            "description": "Change this graph in one step: add agents, change their name, role, instructions, model or effort, archive or restore them, connect or disconnect them. Give the rev from get_graph. All changes apply or none do. You can't change limits, permissions, or agents with more permissions than you.",
            "inputSchema": edit_graph_schema()
        },
        {
            "name": "peek_log",
            "description": "Read recent log entries of an agent you spawned, including your spawned group members. Requires spawn permission; each entry is summarized to at most 300 characters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Name or id of an agent you spawned." },
                    "limit": { "type": "integer", "minimum": 0, "maximum": 50, "default": 10, "description": "Number of recent entries to return (at most 50)." }
                },
                "required": ["target"],
                "additionalProperties": false
            }
        }
    ])
}

fn get_graph_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "agents": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Names or ids of agents whose full system_prompt you want. Omit for the overview only."
            }
        },
        "additionalProperties": false
    })
}

/// One schema for every `op`, so every CLI takes it; which fields go with which op is checked by
/// the backend (`docs/graph-edit-mcp-spec.md` 3.2).
fn edit_graph_schema() -> Value {
    let agent = agent_schema();
    let field = |name: &str| agent["properties"][name].clone();
    let mut effort = field("effort");
    effort["enum"] = json!(["", "low", "medium", "high", "xhigh", "max"]);
    effort["description"] = json!("Reasoning effort; \"\" goes back to the default.");
    let mut model = field("model");
    model["description"] = json!("Model id; \"\" goes back to the default.");
    let change = json!({
        "type": "object",
        "properties": {
            "op": {
                "type": "string",
                "description": "add_agent (name, description; optional system_prompt, runtime, model, effort, allow_shell, allow_web, allow_spawn), update_agent (agent and at least one of name, description, system_prompt, model, effort), archive_agent / restore_agent (agent), add_edge / remove_edge (from, to)."
            },
            "agent": { "type": "string", "description": "The agent to change: name or id. A name added or changed earlier in this call works." },
            "name": { "type": "string", "description": "One line, at most 40 characters, with no hidden or direction-changing characters; not user or 사용자." },
            "description": { "type": "string", "description": "Role: one line, at most 500 characters." },
            "system_prompt": { "type": "string", "description": "The whole new instructions (at most 20000 characters)." },
            "runtime": field("runtime"),
            "model": model,
            "effort": effort,
            "allow_shell": field("allow_shell"),
            "allow_web": field("allow_web"),
            "allow_spawn": field("allow_spawn"),
            "from": { "type": "string", "description": "Sender: agent or group name, or id. A group by its own name, not a member's." },
            "to": { "type": "string", "description": "Receiver: agent or group name, or id." }
        },
        "required": ["op"],
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "properties": {
            "rev": { "type": "integer", "minimum": 0, "description": "The rev of your last get_graph or edit_graph." },
            "changes": { "type": "array", "items": change, "minItems": 1, "maxItems": 50, "description": "1 to 50 changes, applied in order. If one fails, nothing is changed." }
        },
        "required": ["rev", "changes"],
        "additionalProperties": false
    })
}

fn group_schema() -> Value {
    let mut member = agent_schema();
    member.as_object_mut().unwrap().remove("required");
    member["properties"]["allow_spawn"]["description"] =
        json!("New group members start with spawning disabled, including the leader.");
    json!({
        "type": "object",
        "properties": {
            "kind": { "type": "string", "enum": ["vector", "array"] },
            "name": { "type": "string", "description": "Short unique group name. Generated if omitted." },
            "description": { "type": "string", "description": "The group's task or role." },
            "members": { "type": "array", "items": member, "description": "Member specifications in leader-first order. Omit fields for inherited defaults; omit the array or use [] to create two default members." },
            "max_members": { "type": "integer", "minimum": 1, "maximum": u32::MAX, "description": "Group size cap." },
            "max_turns": { "type": "integer", "minimum": 1, "maximum": u32::MAX, "description": "Total group turn budget." }
        },
        "required": ["kind", "description"],
        "additionalProperties": false
    })
}

fn graph_schema() -> Value {
    let mut group = group_schema();
    group["required"] = json!(["name", "kind", "description", "members"]);
    let fields = &mut group["properties"];
    fields["kind"]["description"] = json!("array: fixed size. vector: its members may add members.");
    fields["name"]["description"] = json!("Short name. Agents and groups share one set of unique names.");
    fields["members"]["description"] = json!("The group's agents, the leader first. At least one.");
    fields["members"]["items"]["required"] = agent_schema()["required"].clone();
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "The graph's name, new for this folder." },
            "agents": { "type": "array", "items": agent_schema(), "description": "The agents that are in no group." },
            "groups": { "type": "array", "items": group, "description": "Groups. From outside, a group is one node: its leader receives the requests and is the only one who sends any." },
            "edges": {
                "type": "array",
                "items": { "type": "array", "items": { "type": "string" }, "minItems": 2, "maxItems": 2 },
                "description": "Who may send requests to whom: pairs of names, [from, to]. For a group use its own name, not a member's. No cycles; replies need no edge."
            }
        },
        "required": ["name"],
        "additionalProperties": false
    })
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
            "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description": "Reasoning effort (agy: up to xhigh). Higher = deeper but slower and costlier. Defaults to yours when the runtime is the same." },
            "allow_shell": { "type": "boolean", "description": "Let it edit files and run commands (never more than you)." },
            "allow_web": { "type": "boolean", "description": "Let it search and fetch the web (never more than you)." },
            "allow_spawn": { "type": "boolean", "description": "Let it create child agents or groups within spawn limits and group leadership rules (never more than you)." }
        },
        "required": ["name", "description"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use crate::model::{Graph, Runtime};
    use crate::runtime::AgentRuntime;

    use super::{
        PROTOCOL_VERSIONS, STOPPING, agent_schema, group_schema, handle, log_limit, negotiated_version, parse_token,
        tool_defs,
    };

    struct RunningMcp(AgentRuntime);

    impl Drop for RunningMcp {
        fn drop(&mut self) {
            self.0.shutdown();
        }
    }

    fn call(rt: &AgentRuntime, node: u64, name: &str, args: Value) -> Value {
        handle(
            rt,
            node,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }),
        )
        .unwrap()["result"]
            .clone()
    }

    fn success(rt: &AgentRuntime, node: u64, name: &str, args: Value) -> Value {
        let result = call(rt, node, name, args);
        assert_eq!(result["isError"], false, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    /// Stage 2 test 1: hidden and refused while the switch is off, there right after it goes on;
    /// arguments that don't fit the schema are refused before the backend looks at them.
    #[test]
    fn graph_edit_tools_follow_the_switch_and_their_schema() {
        let rt = AgentRuntime::inert();
        let mut graph = Graph::default();
        let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        rt.sync_graph(&graph);
        let listed = |rt: &AgentRuntime| {
            let out = handle(rt, caller, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).unwrap();
            let names: Vec<String> = out["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect();
            (names.contains(&"get_graph".into()), names.contains(&"edit_graph".into()))
        };
        assert_eq!(listed(&rt), (false, false));
        for tool in ["get_graph", "edit_graph"] {
            let refused = call(&rt, caller, tool, json!({}));
            assert_eq!(refused["isError"], true);
            assert_eq!(refused["content"][0]["text"], format!("tool {tool} is not available to you"));
        }
        graph.node_mut(caller).unwrap().allow_edit_graph = true;
        rt.sync_graph(&graph);
        assert_eq!(listed(&rt), (true, true));
        let text = |v: Value| v["content"][0]["text"].as_str().unwrap().to_string();
        for (tool, args, want) in [
            ("get_graph", json!({ "agent": ["x"] }), "get_graph has no field `agent`"),
            ("get_graph", json!({ "agents": "x" }), "get_graph.agents must be of type array"),
            ("edit_graph", json!({ "changes": [] }), "edit_graph needs `rev`"),
            ("edit_graph", json!({ "rev": "3", "changes": [] }), "edit_graph.rev must be of type integer"),
            (
                "edit_graph",
                json!({ "rev": 3, "changes": [{ "op": "add_edge", "form": "a" }] }),
                "edit_graph.changes[0] has no field `form`",
            ),
            (
                "edit_graph",
                json!({ "rev": 3, "changes": [{ "op": "update_agent", "effort": "huge" }] }),
                "edit_graph.changes[0].effort must be one of",
            ),
        ] {
            let out = call(&rt, caller, tool, args);
            assert_eq!(out["isError"], true);
            assert!(text(out).starts_with(want), "{tool}: {want}");
        }
        // "" puts the model and effort back to the default: the schema lets it through.
        let defs = tool_defs();
        let effort = &defs.as_array().unwrap().iter().find(|t| t["name"] == "edit_graph").unwrap()["inputSchema"];
        assert!(
            effort["properties"]["changes"]["items"]["properties"]["effort"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(""))
        );
    }

    /// Phone-screens spec 2.7, 1: whatever stands in `title`, the request is made; the agent it
    /// goes to isn't told the title.
    #[test]
    fn a_request_takes_the_title_its_sender_gives() {
        let mut graph = Graph::default();
        let gid = graph.add_group(crate::model::GroupKind::Array, 2, Runtime::ClaudeCli, 0., 0.);
        let members = graph.group(gid).unwrap().members.clone();
        let rt = AgentRuntime::inert();
        rt.sync_graph(&graph);
        let to = graph.node(members[1]).unwrap().name.clone();
        let long = "가".repeat(41);
        for (given, kept) in [
            (json!("첨부 올리기 검토"), Some("첨부 올리기 검토".to_string())),
            (json!(long), Some(format!("{}…", "가".repeat(39)))),
            (json!("Fix the\nlogin test"), Some("Fix the login test".into())),
            (json!("숨은\u{200B}\u{202E} 문자"), Some("숨은 문자".into())),
            (json!("**"), Some("**".into())),
            (json!("\u{3164}"), None),
            (json!(""), None),
            (json!(7), None),
            (json!(["x"]), None),
            (Value::Null, None),
        ] {
            let mut args = json!({ "target": to, "content": "로그인 시험을 고쳐 주세요.", "title": given });
            let sent = success(&rt, members[0], "send_message", args.clone())["request_id"].as_u64().unwrap();
            args.as_object_mut().unwrap().remove("target");
            let posted = success(&rt, members[0], "post_group", args)["sent"][0]["request_id"].as_u64().unwrap();
            let s = rt.lock();
            assert_eq!((&s.requests[&sent].title, &s.requests[&posted].title), (&kept, &kept), "{given}");
        }
        for args in [json!({ "target": to, "content": "x" }), json!({ "to": to, "message": "x" })] {
            let id = success(&rt, members[0], "send_message", args)["request_id"].as_u64().unwrap();
            assert_eq!(rt.lock().requests[&id].title, None);
        }
        // A notice has none, and is no worse for one.
        let before = rt.lock().requests.len();
        success(&rt, members[0], "post_group", json!({ "content": "x", "fyi": true, "title": "소식" }));
        assert_eq!(rt.lock().requests.len(), before);
        // Asked for in words only: a CLI that checks calls would refuse one without it.
        let defs = tool_defs();
        for (tool, required) in [("send_message", json!(["target", "content"])), ("post_group", json!(["content"]))] {
            let schema = &defs.as_array().unwrap().iter().find(|t| t["name"] == tool).unwrap()["inputSchema"];
            assert_eq!(schema["required"], required);
            assert!(schema["properties"]["title"]["description"].as_str().unwrap().starts_with("Always give one"));
        }
    }

    /// For every agent, also one that may only read; as text, not as a quoted string.
    #[test]
    fn every_agent_may_read_how_to_draw() {
        let rt = AgentRuntime::inert();
        let mut graph = Graph::default();
        for runtime in Runtime::ALL {
            let id = graph.add_agent(runtime, 0., 0.);
            let node = graph.node_mut(id).unwrap();
            (node.allow_shell, node.allow_web, node.allow_spawn, node.allow_edit_graph) = (false, false, false, false);
        }
        rt.sync_graph(&graph);
        for node in graph.nodes.iter().map(|n| n.id) {
            let list = handle(&rt, node, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).unwrap();
            let tools = list["result"]["tools"].as_array().unwrap();
            assert_eq!(tools.iter().filter(|t| t["name"] == "drawing_guide").count(), 1);
            for args in [json!({}), Value::Null] {
                let out = call(&rt, node, "drawing_guide", args);
                assert_eq!(out["isError"], false);
                assert_eq!(out["content"][0]["text"], crate::drawing::guide::guide());
            }
        }
        // What every turn pays for the tool stays small (drawing spec 7).
        let defs = tool_defs();
        let def = defs.as_array().unwrap().iter().find(|t| t["name"] == "drawing_guide").unwrap().to_string();
        assert!(def.len() + crate::drawing::guide::HINT.len() < crate::drawing::guide::guide().len() / 2, "{def}");
    }

    #[test]
    fn parse_token_requires_mcp_prefix() {
        assert_eq!(parse_token("/mcp/abc123"), Some("abc123"));
        assert_eq!(parse_token("/mcp/abc123?foo=1"), Some("abc123"));
        assert_eq!(parse_token("/mcp/abc123/extra"), Some("abc123"));
        assert_eq!(parse_token("/mcp/"), None);
        assert_eq!(parse_token("/other/abc123"), None);
        assert_eq!(parse_token("abc123"), None);
    }

    #[test]
    fn a_tool_call_while_the_backend_stops_says_so_and_does_nothing() {
        let mut g = Graph::default();
        let gid = g.add_group(crate::model::GroupKind::Array, 2, Runtime::ClaudeCli, 0., 0.);
        let m = g.group(gid).unwrap().members.clone();
        let rt = RunningMcp(AgentRuntime::start().unwrap());
        rt.0.load_project(&crate::model::Project { graph: g, ..Default::default() });
        let gate = std::sync::Arc::new(crate::runtime::change_gate::ChangeGate::default());
        rt.0.share_gate(gate.clone());
        let notify = |text: &str| call(&rt.0, m[0], "notify", json!({ "target": m[1].to_string(), "content": text }));
        assert_eq!(notify("one")["isError"], false);
        assert!(gate.close(std::time::Duration::ZERO), "the call before is over");
        let late = notify("two");
        assert_eq!((late["isError"].as_bool(), late["content"][0]["text"].as_str()), (Some(true), Some(STOPPING)));
        assert_eq!(rt.0.lock().nodes[&m[1]].notices.len(), 1);
    }

    #[test]
    fn fyi_tools_leave_notices_and_check_their_arguments() {
        let mut g = Graph::default();
        let gid = g.add_group(crate::model::GroupKind::Array, 2, Runtime::ClaudeCli, 0., 0.);
        let m = g.group(gid).unwrap().members.clone();
        let rt = RunningMcp(AgentRuntime::start().unwrap());
        rt.0.load_project(&crate::model::Project { graph: g, ..Default::default() });
        let peer = m[1].to_string();
        success(&rt.0, m[0], "notify", json!({ "target": peer, "content": "one", "ttl_min": 10 }));
        success(&rt.0, m[0], "post_group", json!({ "content": "two", "fyi": true }));
        {
            let s = rt.0.lock();
            let notices = &s.nodes[&m[1]].notices;
            assert_eq!(notices.iter().map(|n| n.expires_ms.is_some()).collect::<Vec<_>>(), [true, false]);
            assert!(s.requests.is_empty());
        }
        for (tool, args) in [
            ("notify", json!({ "target": peer, "content": " " })),
            ("notify", json!({ "target": peer, "content": "x", "ttl_min": 0 })),
            ("post_group", json!({ "content": "x", "fyi": "yes" })),
            ("post_group", json!({ "content": "x", "ttl_min": 5 })),
            ("post_group", json!({ "content": "x", "fyi": true, "for_request": 1 })),
            ("post_group", json!({ "content": "x", "for_request": "first" })),
            ("post_group", json!({ "content": "x", "for_request": 99 })),
            ("send_message", json!({ "target": peer, "content": "x", "for_request": [1] })),
            ("send_message", json!({ "target": peer, "content": "x", "for_request": 99 })),
        ] {
            assert_eq!(call(&rt.0, m[0], tool, args.clone())["isError"], true, "{tool} {args}");
        }
        assert!(rt.0.lock().requests.is_empty(), "a bad call sends nothing");
    }

    #[test]
    fn send_message_and_post_group_list_for_request() {
        let mut g = Graph::default();
        let gid = g.add_group(crate::model::GroupKind::Array, 2, Runtime::ClaudeCli, 0., 0.);
        let m = g.group(gid).unwrap().members.clone();
        let rt = RunningMcp(AgentRuntime::start().unwrap());
        rt.0.lock().paused = true; // nothing starts a turn
        rt.0.sync_graph(&g);
        let listed = handle(&rt.0, m[0], json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).unwrap();
        for name in ["send_message", "post_group"] {
            let tool = listed["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == name).unwrap();
            assert_eq!(
                tool["inputSchema"]["properties"]["for_request"]["description"],
                "Optional. An open request sent to you that this one is for. Defaults to the request of this turn.",
                "{name}"
            );
        }
    }

    #[test]
    fn cancel_request_is_listed_and_checks_its_arguments() {
        let mut g = Graph::default();
        let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let b = g.add_agent(Runtime::CodexCli, 0., 0.);
        g.add_edge(a, b).unwrap();
        let rt = RunningMcp(AgentRuntime::start().unwrap());
        rt.0.lock().paused = true; // nothing starts a turn
        rt.0.sync_graph(&g);
        let listed = handle(&rt.0, a, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        let tool = tools.iter().find(|t| t["name"] == "cancel_request").expect("listed");
        assert_eq!(tool["inputSchema"]["required"], json!(["request_id"]));
        assert_eq!(tool["inputSchema"]["properties"]["reason"]["maxLength"], 500);
        assert_eq!(
            tool["inputSchema"]["properties"]["stop_waiting"]["description"],
            "Optional. If true and the request can't be cancelled because someone is working on it, stop waiting for it instead; its reply will only be logged."
        );
        let reply = tools.iter().find(|t| t["name"] == "reply_message").expect("listed");
        assert_eq!(
            reply["description"],
            "Answer a request you received. Each request can be answered once. Refused while requests you sent for it are still open, while questions you asked for it are open, and while an answer to them waits unread. After calling it, don't repeat the answer in your final message."
        );

        let id = success(&rt.0, a, "send_message", json!({ "target": b.to_string(), "content": "x" }))["request_id"]
            .as_u64()
            .unwrap();
        for args in
            [json!({}), json!({ "request_id": id, "reason": 5 }), json!({ "request_id": id, "stop_waiting": "yes" })]
        {
            assert_eq!(call(&rt.0, a, "cancel_request", args.clone())["isError"], true, "{args}");
        }
        assert!(rt.0.lock().requests[&id].open);
        let out = success(&rt.0, a, "cancel_request", json!({ "request_id": id.to_string(), "reason": "not needed" }));
        assert_eq!(out["ok"], true);
        assert!(!rt.0.lock().requests[&id].open);
        // Nobody works on it: `stop_waiting` cancels it like before.
        let id = success(&rt.0, a, "send_message", json!({ "target": b.to_string(), "content": "x" }))["request_id"]
            .as_u64()
            .unwrap();
        let out = success(&rt.0, a, "cancel_request", json!({ "request_id": id, "stop_waiting": true }));
        assert_eq!(out["note"], format!("Cancelled. {} won't do it.", rt.0.lock().graph.node(b).unwrap().name));
        assert!(!rt.0.lock().requests[&id].open);
    }

    #[test]
    fn group_members_allow_inherited_defaults_without_weakening_agent_schema() {
        let schema = group_schema();
        assert_eq!(schema["required"], json!(["kind", "description"]));
        assert_eq!(schema["properties"]["kind"]["enum"], json!(["vector", "array"]));
        assert!(schema["properties"]["members"]["items"].get("required").is_none());
        assert_eq!(agent_schema()["required"], json!(["name", "description"]));
    }

    #[test]
    fn orchestration_tools_expose_optional_activity_and_log_arguments() {
        let tools = tool_defs();
        let defs = tools.as_array().unwrap();
        let schema = |name| &defs.iter().find(|tool| tool["name"] == name).expect("tool registered")["inputSchema"];
        let peers = schema("list_peers");
        let about = |name| defs.iter().find(|tool| tool["name"] == name).unwrap()["description"].as_str().unwrap();
        assert!(about("list_peers").contains(
            "A peer with \"limit\" can't work until then; prefer another peer for new work, or ask the user."
        ));
        assert_eq!(peers["properties"]["include_archived"]["type"], "boolean");
        assert_eq!(peers["properties"]["include_archived"]["default"], false);
        assert!(peers.get("required").is_none());
        assert_eq!(schema("spawn_group"), &group_schema());
        assert_eq!(schema("archive_group")["required"], json!(["target"]));
        let logs = schema("peek_log");
        assert_eq!(logs["properties"]["limit"]["default"], 10);
        assert_eq!(logs["properties"]["limit"]["maximum"], 50);
        assert_eq!(logs["required"], json!(["target"]));
    }

    #[test]
    fn create_graph_names_the_field_that_does_not_fit_its_schema() {
        let mut graph = Graph::default();
        let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        graph.node_mut(caller).unwrap().allow_spawn = true;
        let rt = RunningMcp(AgentRuntime::start().unwrap());
        rt.0.sync_graph(&graph);
        let agent = json!({ "name": "a", "description": "" });
        let args = json!({ "name": "team", "agents": [agent] });
        assert_eq!(call(&rt.0, caller, "create_graph", args.clone())["isError"], true, "no backend, no graphs");
        rt.0.lock().create_graph = Some(std::sync::Arc::new(|name, graph| Ok(format!("{name}-{}", graph.nodes.len()))));
        assert_eq!(success(&rt.0, caller, "create_graph", args)["id"], "team-1");

        let with = |key: &str, value: Value| {
            let mut b = json!({ "name": "b", "description": "" });
            b[key] = value;
            json!({ "name": "team", "agents": [agent, b] })
        };
        let group = |members: Value| json!({ "name": "g", "kind": "array", "description": "", "members": members });
        for (args, error) in [
            (Value::Null, "create_graph must be of type object"),
            (json!({ "agents": [agent] }), "create_graph needs `name`"),
            (json!({ "name": "t", "nodes": [agent] }), "create_graph has no field `nodes`"),
            (json!({ "name": "t", "agents": "[]" }), "create_graph.agents must be of type array"),
            (json!({ "name": "t", "agents": [{ "name": "a" }] }), "create_graph.agents[0] needs `description`"),
            (with("workdir", json!("/x")), "create_graph.agents[1] has no field `workdir`"),
            (with("allow_shell", json!("false")), "create_graph.agents[1].allow_shell must be of type boolean"),
            (with("effort", json!("ultra")), "create_graph.agents[1].effort must be one of [\"low\""),
            (json!({ "name": "t", "groups": [group(Value::Null)] }), "create_graph.groups[0] needs `members`"),
            (
                json!({ "name": "t", "groups": [group(json!([{ "name": "m" }]))] }),
                "create_graph.groups[0].members[0] needs `description`",
            ),
            (json!({ "name": "t", "agents": [agent], "edges": ["a"] }), "create_graph.edges[0] must be of type array"),
            (json!({ "name": "t", "agents": [agent], "edges": [["a", "b", "c"]] }), "an edge is two names, [from, to]"),
        ] {
            let result = call(&rt.0, caller, "create_graph", args.clone());
            assert_eq!(result["isError"], true, "{args}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.starts_with(error), "{args}: {text}");
        }
        // A field left empty is like one that is not there.
        success(&rt.0, caller, "create_graph", with("model", Value::Null));
    }

    #[test]
    fn peek_log_limit_rejects_invalid_types_and_preserves_runtime_clamping() {
        assert_eq!(log_limit(&json!({})).unwrap(), None);
        assert_eq!(log_limit(&json!({"limit": 0})).unwrap(), Some(0));
        assert_eq!(log_limit(&json!({"limit": 100})).unwrap(), Some(100));
        for limit in [json!(-1), json!(1.5), json!("10"), json!(null), json!(true)] {
            assert!(log_limit(&json!({"limit": limit})).is_err());
        }
    }

    #[test]
    fn mcp_orchestration_dispatch_and_visibility_follow_permissions() {
        let runtime = RunningMcp(AgentRuntime::start().expect("start MCP test runtime"));
        let rt = &runtime.0;
        let mut graph = Graph::default();
        let caller = graph.add_agent(Runtime::CodexCli, 0., 0.);
        graph.node_mut(caller).unwrap().allow_spawn = true;
        rt.sync_graph(&graph);

        let listed = handle(
            rt,
            caller,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/list"
            }),
        )
        .unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        for name in ["spawn_group", "archive_group", "peek_log"] {
            assert!(tools.iter().any(|tool| tool["name"] == name));
        }

        let group = success(
            rt,
            caller,
            "spawn_group",
            json!({
                "kind": "vector", "description": "Wire-test team", "name": "wire-team"
            }),
        );
        assert_eq!(group["members"].as_array().unwrap().len(), 2);
        let leader = group["leader"].as_u64().unwrap();
        let gid = group["id"].as_u64().unwrap().to_string();
        let target = leader.to_string();
        let logs = success(rt, caller, "peek_log", json!({ "target": target }));
        assert_eq!(logs["entries"].as_array().unwrap().len(), 1);
        let empty = success(rt, caller, "peek_log", json!({ "name": target, "limit": 0 }));
        assert_eq!(empty["entries"], json!([]));
        assert_eq!(call(rt, caller, "peek_log", json!({ "target": target, "limit": -1 }))["isError"], true);
        assert_eq!(call(rt, caller, "list_peers", json!({ "include_archived": "true" }))["isError"], true);
        assert_eq!(
            call(rt, leader, "spawn_group", json!({ "kind": "array", "description": "Denied" }))["isError"],
            true
        );

        let peers = success(rt, caller, "list_peers", json!({}));
        assert_eq!(peers["peers"].as_array().unwrap().len(), 1);
        assert!(peers["peers"][0].get("active_request").is_some());
        assert!(peers["peers"][0].get("open_requests_from_me").is_some());
        success(rt, caller, "archive_group", json!({ "name": gid }));
        assert_eq!(success(rt, caller, "list_peers", json!({}))["peers"], json!([]));
        let archived = success(rt, caller, "list_peers", json!({ "include_archived": true }));
        assert_eq!(archived["peers"].as_array().unwrap().len(), 1);
        assert_eq!(archived["peers"][0]["archived"], true);
    }

    /// One JSON-RPC call over HTTP; returns the status code.
    fn post(port: u16, path: &str, auth: Option<&str>) -> u16 {
        post_with(port, path, auth, "")
    }

    /// `post` with more header lines, each ending in CRLF.
    fn post_with(port: u16, path: &str, auth: Option<&str>, headers: &str) -> u16 {
        use std::io::{Read, Write};
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let auth = auth.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\n{auth}{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body.as_bytes()).unwrap();
        // Only the status line matters; the server may keep the connection open after it.
        s.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        while !out.windows(2).any(|w| w == b"\r\n") {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        String::from_utf8_lossy(&out).split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0)
    }

    #[test]
    fn answers_with_a_version_it_speaks() {
        for v in PROTOCOL_VERSIONS {
            assert_eq!(negotiated_version(Some(v)), v);
        }
        for odd in [None, Some(""), Some("2099-01-01"), Some("<script>")] {
            assert_eq!(negotiated_version(odd), "2025-06-18", "{odd:?}");
        }
        let rt = RunningMcp(AgentRuntime::start().unwrap());
        let ask =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2099-01-01" } });
        let reply = handle(&rt.0, 1, ask).unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn requests_from_a_browser_page_are_refused_even_with_the_token() {
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let rt = AgentRuntime::start().unwrap();
        rt.sync_graph(&g);
        let (port, token) = {
            let s = rt.lock();
            (s.port, s.nodes[&node].token.clone())
        };
        let _running = RunningMcp(rt);
        for origin in ["https://evil.example", "http://127.0.0.1:7878", "null"] {
            for name in ["Origin", "origin"] {
                let header = format!("{name}: {origin}\r\n");
                assert_eq!(post_with(port, "/mcp", Some(&token), &header), 403, "{header}");
            }
        }
        assert_eq!(post_with(port, "/mcp", Some(&token), "User-Agent: cli\r\n"), 200);
    }

    #[test]
    fn a_node_authenticates_by_bearer_header_or_its_path() {
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let rt = AgentRuntime::start().unwrap();
        rt.sync_graph(&g);
        let (port, token) = {
            let s = rt.lock();
            (s.port, s.nodes[&node].token.clone())
        };
        let _running = RunningMcp(rt);
        assert_eq!(post(port, "/mcp", Some(&token)), 200, "token in a header, not the URL");
        assert_eq!(post(port, &format!("/mcp/{token}"), None), 200, "the older path token still works");
        assert_eq!(post(port, "/mcp", None), 401);
        assert_eq!(post(port, "/mcp", Some("wrong")), 401);
        assert_eq!(post(port, "/other", Some(&token)), 401, "only the MCP path takes it");
    }
}
