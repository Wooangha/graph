//! MCP graph tool implementations exposed to authenticated agent nodes.

use serde_json::{Value, json};

use crate::model::{Graph, Group, GroupKind, NewAgent, NewGraph, NewGroup, Runtime as Rt};

use super::types::LogMeta;
use super::{AgentRuntime, ChangeSource, LogKind, NodeState, Party, ReqId, State, Status, stop_node_locked};

impl AgentRuntime {
    /// The graph tools `node` may use right now (others are hidden from its tool list).
    pub fn tools_for(&self, node: u64) -> Vec<&'static str> {
        let s = self.lock();
        let g = &s.graph;
        let mut out = vec!["list_peers", "send_message", "notify", "reply_message"];
        let Some(n) = g.node(node) else { return out };
        if n.allow_spawn && !n.archived && (n.group.is_none() || g.is_leader(node)) {
            out.extend(["spawn_node", "archive_node", "spawn_group", "archive_group", "peek_log"]);
            if s.create_graph.is_some() {
                out.push("create_graph");
            }
        }
        if let Some(grp) = g.group_of(node) {
            out.push("post_group");
            if grp.kind == GroupKind::Vector {
                out.push("add_member");
            }
        }
        out
    }

    /// The node calling with `token`. Compared in constant time; an archived node gets nothing.
    pub fn node_for_token(&self, token: &str) -> Option<u64> {
        let s = self.lock();
        let id = s
            .nodes
            .iter()
            .find(|(_, n)| crate::remote::ct_eq(n.token.as_bytes(), token.as_bytes()))
            .map(|(id, _)| *id)?;
        s.graph.node(id).is_some_and(|n| !n.archived).then_some(id)
    }

    pub fn tool_list_peers(&self, node: u64, include_archived: bool) -> Value {
        let s = self.lock();
        let peers: Vec<Value> = s
            .graph
            .peers(node)
            .iter()
            .filter(|p| include_archived || !p.archived)
            .map(|p| {
                let state = s.nodes.get(&p.id);
                let status = state.map(|n| n.status.label()).unwrap_or(if p.archived { "archived" } else { "idle" });
                let last_tool = state.and_then(|n| {
                    n.log
                        .iter()
                        .rev()
                        .find(|entry| entry.kind == LogKind::Tool)
                        .map(|entry| summarize(&entry.text, 100))
                });
                let mut open_requests_from_me: Vec<ReqId> = s
                    .requests
                    .values()
                    .filter(|r| r.open && r.from == Party::Node(node) && r.to == p.id)
                    .map(|r| r.id)
                    .collect();
                open_requests_from_me.sort_unstable();
                json!({
                    "id": p.id,
                    "name": p.name,
                    "description": p.description,
                    "runtime": p.runtime.label(),
                    "model": s.graph.model_for(p),
                    "effort": s.graph.effort_for(p),
                    "profile": crate::capabilities::node_profile(&s.graph, p).to_json(),
                    "status": status,
                    "archived": p.archived,
                    "spawned_by": p.spawned_by,
                    "group": p.group.and_then(|g| s.graph.group(g)).map(|g| g.name.clone()),
                    "leader": s.graph.is_leader(p.id),
                    "active_request": state.and_then(|n| n.active),
                    "inbox_len": state.map_or(0, NodeState::queued),
                    "turns": state.map_or(0, |n| n.turns),
                    "max_turns": (!p.turns_unlimited()).then_some(p.max_turns),
                    "idle_for_s": state.map_or(0, |n| n.last_activity.elapsed().as_secs()),
                    "last_tool": last_tool,
                    "open_requests_from_me": open_requests_from_me,
                })
            })
            .collect();
        let mut result = json!({ "peers": peers });
        if s.graph.node(node).is_some_and(|node| node.allow_spawn) {
            result["creation_limits"] = json!(s.creation_limits());
        }
        result
    }

    pub fn tool_send(&self, node: u64, target: &str, content: &str) -> Result<Value, String> {
        let mut s = self.lock();
        let to = reachable(&s, node, target)?;
        let parent = s.nodes.get(&node).and_then(|n| n.active);
        let id = s.new_request(Party::Node(node), to, content.to_string(), parent);
        let to_name = s.name(to);
        let line = format!("→ {to_name} (req {id}): {content}");
        s.log_with(node, LogKind::SendOut, line, LogMeta::message(id, to_name));
        drop(s);
        self.bump();
        Ok(json!({
            "request_id": id,
            "note": "Sent. The reply will arrive later as a new turn; end your turn now if you have nothing else to do."
        }))
    }

    pub fn tool_reply(&self, node: u64, request_id: ReqId, content: &str) -> Result<Value, String> {
        let mut s = self.lock();
        let Some(req) = s.requests.get(&request_id) else {
            if request_id == 0 || request_id > s.next_req {
                return Err(format!("unknown request {request_id}"));
            }
            // It finished long ago and was pruned: the answer is kept where its author looks.
            let line =
                format!("늦은 답장 (req {request_id}) — 오래전에 끝나 정리된 요청이라 기록만 남겨요:\n{content}");
            s.log_with(node, LogKind::System, line, LogMeta { req_id: Some(request_id), ..LogMeta::default() });
            drop(s);
            self.bump();
            return Err(format!("request {request_id} was closed long ago; your answer was only logged"));
        };
        if req.to != node {
            return Err(format!("request {request_id} was not sent to you"));
        }
        if !req.open {
            return Err(format!("request {request_id} is already answered or closed"));
        }
        s.deliver_reply(request_id, content.to_string(), false);
        drop(s);
        self.bump();
        Ok(json!({ "ok": true }))
    }

    pub fn tool_spawn_node(&self, parent: u64, args: &Value) -> Result<Value, String> {
        let spec = new_agent_spec(args)?;
        let mut s = self.lock();
        let child_id = s.change_graph(ChangeSource::agent(parent), |graph| graph.spawn_child(parent, spec))?;
        let child = s.graph.node(child_id).unwrap().clone();
        let parent_name = s.name(parent);
        s.nodes
            .get_mut(&child_id)
            .unwrap()
            .push_log(LogKind::System, format!("{parent_name} 이(가) 만들었어요 (깊이 {})", child.spawn_depth));
        s.log(
            parent,
            LogKind::System,
            format!("에이전트 생성: {} (id {}, {})", child.name, child.id, child.runtime.label()),
        );
        drop(s);
        self.bump();
        Ok(json!({
            "id": child.id,
            "name": child.name,
            "runtime": child.runtime.label(),
            "allow_shell": child.allow_shell,
            "allow_web": child.allow_web,
            "allow_spawn": child.allow_spawn,
            "spawn_depth": child.spawn_depth,
            "note": "Created and connected as your peer. You can now send requests to it with send_message."
        }))
    }

    /// Creates the whole team before exposing any member to the scheduler.
    pub fn tool_spawn_group(&self, parent: u64, args: &Value) -> Result<Value, String> {
        let spec = new_group_spec(args)?;
        let mut s = self.lock();
        let (gid, member_ids) = s.change_graph(ChangeSource::agent(parent), |graph| graph.spawn_group(parent, spec))?;
        let group = s.graph.group(gid).unwrap().clone();
        let parent_name = s.name(parent);
        let mut members = Vec::with_capacity(member_ids.len());
        for id in member_ids {
            let child = s.graph.node(id).unwrap().clone();
            s.nodes
                .get_mut(&id)
                .unwrap()
                .push_log(LogKind::System, format!("Created by {parent_name} in group {}", group.name));
            members.push(json!({
                "id": child.id,
                "name": child.name,
                "runtime": child.runtime.label(),
                "allow_shell": child.allow_shell,
                "allow_web": child.allow_web,
                "allow_spawn": child.allow_spawn,
                "spawn_depth": child.spawn_depth,
            }));
        }
        s.log(parent, LogKind::System, format!("Created {} group {} (id {gid})", group.kind.label(), group.name));
        drop(s);
        self.bump();
        Ok(json!({
            "id": group.id,
            "name": group.name,
            "kind": group.kind.label(),
            "leader": group.leader(),
            "members": members,
            "max_members": group.max_members,
            "max_turns": (!group.turns_unlimited()).then_some(group.max_turns),
            "note": "Created and connected as your peer. Send requests to the group's name or id to reach its leader."
        }))
    }

    /// Makes a separate graph in the backend's store. Nothing runs there until the user starts it.
    pub fn tool_create_graph(&self, caller: u64, args: &Value) -> Result<Value, String> {
        let (name, spec) = new_graph_spec(args)?;
        let (graph, create) = {
            let mut s = self.lock();
            require_spawn_privileges(&s.graph, caller)?;
            let create = s.create_graph.clone().ok_or("graphs can only be created in a backend")?;
            let graph = s.change_graph(ChangeSource::agent(caller), |graph| graph.new_graph(caller, spec))?;
            (graph, create)
        };
        let agents: Vec<Value> = graph
            .nodes
            .iter()
            .map(|n| {
                json!({
                    "name": n.name,
                    "group": graph.group_of(n.id).map(|g| &g.name),
                    "runtime": n.runtime.label(),
                    "model": graph.model_for(n),
                    "effort": graph.effort_for(n),
                    "allow_shell": n.allow_shell,
                    "allow_web": n.allow_web,
                    "allow_spawn": n.allow_spawn,
                })
            })
            .collect();
        let edges = graph.edges.len();
        let id = create(&name, graph)?;
        self.lock().log(
            caller,
            LogKind::System,
            format!("새 그래프 생성: {name} (에이전트 {}개, 연결 {edges}개)", agents.len()),
        );
        self.bump();
        Ok(json!({
            "id": id,
            "name": name,
            "agents": agents,
            "edges": edges,
            "note": "Created, and nothing runs in it yet. It is in the app's graph list, under this graph's folder: the user opens it there and starts it with a message to one of its agents. You cannot message them."
        }))
    }

    pub fn tool_archive_group(&self, caller: u64, target: &str) -> Result<Value, String> {
        let mut s = self.lock();
        require_spawn_privileges(&s.graph, caller)?;
        let target = target.trim();
        let group = target
            .parse::<u64>()
            .ok()
            .and_then(|id| s.graph.group(id))
            .or_else(|| s.graph.groups.iter().find(|g| g.name == target))
            .cloned()
            .ok_or_else(|| format!("unknown group: {target}"))?;
        if group.members.is_empty()
            || !group.members.iter().all(|id| s.graph.node(*id).is_some_and(|n| n.spawned_by == Some(caller)))
        {
            return Err("you can only archive groups whose members were all spawned by you".into());
        }

        // Validate ownership before changing any member, then keep the batch under one lock.
        for &id in &group.members {
            stop_node_locked(&mut s, id);
        }
        s.change_graph(ChangeSource::agent(caller), |graph| {
            for &id in &group.members {
                graph.node_mut(id).unwrap().archived = true;
            }
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap();
        for &id in &group.members {
            if let Some(state) = s.nodes.get_mut(&id) {
                if state.status != Status::Running {
                    state.status = Status::Archived;
                }
                state.push_log(LogKind::System, format!("Archived with group {}", group.name));
            }
        }
        // A running member may have queued requests beyond its active turn. Stopping the
        // process clears that queue, so close every remaining request before losing it.
        let pending: Vec<ReqId> =
            s.requests.values().filter(|r| r.open && group.members.contains(&r.to)).map(|r| r.id).collect();
        for request in pending {
            s.record_user_request(request, None, true);
            s.deliver_reply(request, "[system_error] group was archived".into(), true);
        }
        // Replies between members may have been queued while closing their requests.
        for &id in &group.members {
            if let Some(state) = s.nodes.get_mut(&id) {
                state.inbox.clear();
                state.resumed = false;
                state.notices.clear();
            }
        }
        s.log(caller, LogKind::System, format!("Archived group {} (id {})", group.name, group.id));
        drop(s);
        self.bump();
        Ok(json!({ "ok": true, "archived": group.name, "members": group.members }))
    }

    pub fn tool_peek_log(&self, caller: u64, target: &str, limit: Option<usize>) -> Result<Value, String> {
        let s = self.lock();
        require_spawn_privileges(&s.graph, caller)?;
        let child = s.graph.resolve(target).ok_or_else(|| format!("unknown agent: {target}"))?;
        if child.spawned_by != Some(caller) {
            return Err(format!(
                "you can only inspect logs of agents you spawned ({} was not spawned by you)",
                child.name
            ));
        }
        let state = s.nodes.get(&child.id);
        let status = state.map(|n| n.status.label()).unwrap_or(if child.archived { "archived" } else { "idle" });
        let limit = limit.unwrap_or(10).min(50);
        let entries: Vec<Value> = state
            .map(|n| {
                n.log
                    .iter()
                    .skip(n.log.len().saturating_sub(limit))
                    .map(|entry| {
                        json!({
                            "time": entry.time,
                            "kind": entry.kind,
                            "text": summarize(&entry.text, 300),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({ "target": child.name, "status": status, "entries": entries }))
    }

    /// `add_member`: a member of a vector group adds a new member.
    pub fn tool_add_member(&self, caller: u64, args: &Value) -> Result<Value, String> {
        let spec = new_agent_spec(args)?;
        let mut s = self.lock();
        let id = s.change_graph(ChangeSource::agent(caller), |graph| graph.grow_group(caller, spec))?;
        let child = s.graph.node(id).unwrap().clone();
        let group = s.graph.group_of(id).map(|g| g.name.clone()).unwrap_or_default();
        let caller_name = s.name(caller);
        s.nodes
            .get_mut(&id)
            .unwrap()
            .push_log(LogKind::System, format!("{caller_name} 이(가) 그룹 {group}에 추가했어요"));
        s.log(caller, LogKind::System, format!("그룹 멤버 추가: {} (id {})", child.name, child.id));
        drop(s);
        self.bump();
        Ok(json!({
            "id": child.id,
            "name": child.name,
            "group": group,
            "note": "Added to your group. Send it work with send_message or post_group."
        }))
    }

    /// `notify`: an FYI for `target`'s next turn. No turn, no request, no reply.
    pub fn tool_notify(&self, node: u64, target: &str, content: &str, ttl_min: Option<u32>) -> Result<Value, String> {
        let mut s = self.lock();
        let to = reachable(&s, node, target)?;
        s.add_notice(node, to, content, ttl_min);
        let to_name = s.name(to);
        let line = format!("→ {to_name} (알림): {content}");
        s.log_with(node, LogKind::SendOut, line, LogMeta { peer: Some(to_name), ..LogMeta::default() });
        drop(s);
        self.bump();
        Ok(json!({ "ok": true, "note": NOTICE_NOTE }))
    }

    /// `post_group` with `fyi`: a notice for each group mate (or the mentioned ones).
    pub fn tool_post_group_fyi(
        &self,
        caller: u64,
        content: &str,
        mentions: &[String],
        ttl_min: Option<u32>,
    ) -> Result<Value, String> {
        let mut s = self.lock();
        let (targets, peer) = group_post_targets(&s, caller, mentions)?;
        for &t in &targets {
            s.add_notice(caller, t, content, ttl_min);
        }
        let names: Vec<String> = targets.iter().map(|t| s.name(*t)).collect();
        let line = format!("→ {peer} (알림): {content}");
        s.log_with(caller, LogKind::SendOut, line, LogMeta { peer: Some(peer), ..LogMeta::default() });
        drop(s);
        self.bump();
        Ok(json!({ "notified": names, "note": NOTICE_NOTE }))
    }

    /// `post_group`: sends the same request to group mates (all, or the mentioned ones).
    /// Each copy is a normal request: its reply comes back to the poster as a new turn.
    pub fn tool_post_group(&self, caller: u64, content: &str, mentions: &[String]) -> Result<Value, String> {
        let mut s = self.lock();
        let (targets, peer) = group_post_targets(&s, caller, mentions)?;
        let parent = s.nodes.get(&caller).and_then(|n| n.active);
        let mut ids = Vec::new();
        for &t in &targets {
            let id = s.new_request(Party::Node(caller), t, content.to_string(), parent);
            ids.push(json!({ "to": s.name(t), "request_id": id }));
        }
        // One line for every copy, so there is no single request id to record.
        let line = format!("→ {peer}: {content}");
        s.log_with(caller, LogKind::SendOut, line, LogMeta { peer: Some(peer), ..LogMeta::default() });
        drop(s);
        self.bump();
        Ok(json!({
            "sent": ids,
            "note": "Posted. Each member's reply arrives later as a new turn; end your turn now."
        }))
    }

    pub fn tool_archive_node(&self, caller: u64, target: &str) -> Result<Value, String> {
        let mut s = self.lock();
        let node = s.graph.resolve(target).ok_or_else(|| format!("unknown agent: {target}"))?;
        if node.spawned_by != Some(caller) {
            return Err(format!("you can only archive agents you spawned ({} was not spawned by you)", node.name));
        }
        let (target_id, target_name) = (node.id, node.name.clone());
        super::set_archived_locked(&mut s, target_id, true, ChangeSource::agent(caller));
        s.log(caller, LogKind::System, format!("하위 에이전트 보관(archived): {target_name}"));
        drop(s);
        self.bump();
        Ok(json!({ "ok": true, "archived": target_name }))
    }
}

fn require_spawn_privileges(graph: &Graph, caller: u64) -> Result<(), String> {
    let node = graph.node(caller).ok_or_else(|| format!("unknown agent: {caller}"))?;
    if node.archived {
        return Err("archived agents cannot manage children".into());
    }
    if !node.allow_spawn {
        return Err("you are not allowed to manage children (allow_spawn is off)".into());
    }
    if node.group.is_some() && !graph.is_leader(caller) {
        return Err("only the group leader may manage children".into());
    }
    Ok(())
}

/// Truncate by Unicode scalar values, without adding characters beyond the requested cap.
fn summarize(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn new_group_spec(args: &Value) -> Result<NewGroup, String> {
    let kind = match args["kind"].as_str().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("vector") => GroupKind::Vector,
        Some("array") => GroupKind::Array,
        _ => return Err("a group needs `kind`: vector or array".into()),
    };
    let members = match args.get("members") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(members)) => members
            .iter()
            .map(|member| {
                if !member.is_object() {
                    return Err("each group member must be an agent specification object".into());
                }
                new_agent_spec(member)
            })
            .collect::<Result<Vec<_>, String>>()?,
        Some(_) => return Err("`members` must be an array of agent specifications".into()),
    };
    let cap = |key: &str| -> Result<Option<u32>, String> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .map(Some)
                .ok_or_else(|| format!("`{key}` must be a positive 32-bit integer")),
        }
    };
    Ok(NewGroup {
        kind,
        name: args["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        description: args["description"].as_str().unwrap_or_default().trim().to_string(),
        members,
        max_members: cap("max_members")?,
        max_turns: cap("max_turns")?,
    })
}

/// Reads `create_graph` arguments: the graph's name and what goes in it.
fn new_graph_spec(args: &Value) -> Result<(String, NewGraph), String> {
    let name = args["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("create_graph needs `name`")?;
    let list = |key: &str| args[key].as_array().into_iter().flatten();
    let edge = |pair: &Value| match pair.as_array().map(Vec::as_slice) {
        Some([Value::String(from), Value::String(to)]) => Ok((from.clone(), to.clone())),
        _ => Err(format!("an edge is two names, [from, to], not {pair}")),
    };
    let spec = NewGraph {
        agents: list("agents").map(new_agent_spec).collect::<Result<_, _>>()?,
        groups: list("groups").map(new_group_spec).collect::<Result<_, _>>()?,
        edges: list("edges").map(edge).collect::<Result<_, _>>()?,
    };
    Ok((name.to_string(), spec))
}

const NOTICE_NOTE: &str =
    "Left for their next turn. It starts no turn and no reply will come; carry on with your own work.";

/// The agent `node` means by `target`, if it may send there.
fn reachable(s: &State, node: u64, target: &str) -> Result<u64, String> {
    let target_node = s.graph.resolve(target).ok_or_else(|| format!("unknown agent: {target}"))?;
    if target_node.archived {
        return Err(format!("cannot send to {}: agent is archived", target_node.name));
    }
    if !s.graph.can_send(node, target_node.id) {
        return Err(format!(
            "you cannot send to {target}: there is no edge from you to it. Use list_peers to see who you can reach."
        ));
    }
    Ok(target_node.id)
}

/// Who a `post_group` from `caller` reaches, and how the log names them.
fn group_post_targets(s: &State, caller: u64, mentions: &[String]) -> Result<(Vec<u64>, String), String> {
    let g = s.graph.group_of(caller).ok_or("you are not in a group")?;
    let targets = select_group_targets(&s.graph, g, caller, mentions);
    if targets.is_empty() {
        return Err("no group member matched; use names from list_peers or leave mentions empty for everyone".into());
    }
    let names: Vec<String> = targets.iter().map(|t| s.name(*t)).collect();
    Ok((targets, format!("그룹 {} [{}]", g.name, names.join(", "))))
}

fn select_group_targets(graph: &Graph, group: &Group, caller: u64, mentions: &[String]) -> Vec<u64> {
    let broadcast = mentions.is_empty() || mentions.iter().any(|x| x.trim().trim_start_matches('@') == "all");
    group
        .members
        .iter()
        .copied()
        .filter(|m| *m != caller)
        .filter(|&m| {
            let Some(n) = graph.node(m) else { return false };
            if n.archived {
                return false;
            }
            if broadcast {
                return true;
            }
            mentions.iter().any(|x| {
                let x = x.trim().trim_start_matches('@');
                x == n.name || x == n.id.to_string()
            })
        })
        .collect()
}

/// Reads `spawn_node` / `add_member` arguments.
fn new_agent_spec(args: &Value) -> Result<NewAgent, String> {
    let text = |k: &str| args[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let runtime = match text("runtime") {
        Some(r) => {
            Some(Rt::parse(&r).ok_or_else(|| format!("unknown runtime `{r}` (expected claude, codex, or agy)"))?)
        }
        None => None,
    };
    Ok(NewAgent {
        name: text("name"),
        description: text("description").unwrap_or_default(),
        system_prompt: text("system_prompt").or_else(|| text("instructions")).unwrap_or_default(),
        runtime,
        model: text("model"),
        effort: text("effort"),
        allow_shell: args["allow_shell"].as_bool(),
        allow_web: args["allow_web"].as_bool(),
        allow_spawn: args["allow_spawn"].as_bool(),
    })
}
