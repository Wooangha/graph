//! MCP graph tool implementations exposed to authenticated agent nodes.

use serde_json::{Value, json};

use crate::model::{Graph, Group, GroupKind, NewAgent, Runtime as Rt};

use super::{AgentRuntime, LogKind, NodeState, Party, ReqId, new_token};

impl AgentRuntime {
    /// The graph tools `node` may use right now (others are hidden from its tool list).
    pub fn tools_for(&self, node: u64) -> Vec<&'static str> {
        let s = self.lock();
        let g = &s.graph;
        let mut out = vec!["list_peers", "send_message", "reply_message"];
        let Some(n) = g.node(node) else { return out };
        if n.allow_spawn && !n.archived && (n.group.is_none() || g.is_leader(node)) {
            out.extend(["spawn_node", "archive_node"]);
        }
        if let Some(grp) = g.group_of(node) {
            out.push("post_group");
            if grp.kind == GroupKind::Vector {
                out.push("add_member");
            }
        }
        out
    }

    pub fn node_for_token(&self, token: &str) -> Option<u64> {
        let s = self.lock();
        s.nodes.iter().find(|(_, n)| n.token == token).map(|(id, _)| *id)
    }

    pub fn tool_list_peers(&self, node: u64) -> Value {
        let s = self.lock();
        let peers: Vec<Value> = s
            .graph
            .peers(node)
            .iter()
            .map(|p| {
                let status = s.nodes.get(&p.id).map(|n| n.status.label()).unwrap_or("idle");
                json!({
                    "id": p.id,
                    "name": p.name,
                    "description": p.description,
                    "runtime": p.runtime.label(),
                    "status": status,
                    "archived": p.archived,
                    "spawned_by": p.spawned_by,
                    "group": p.group.and_then(|g| s.graph.group(g)).map(|g| g.name.clone()),
                    "leader": s.graph.is_leader(p.id),
                })
            })
            .collect();
        json!({ "peers": peers })
    }

    pub fn tool_send(&self, node: u64, target: &str, content: &str) -> Result<Value, String> {
        let mut s = self.lock();
        let target_node =
            s.graph.resolve(target).cloned().ok_or_else(|| format!("unknown agent: {target}"))?;
        let to = target_node.id;
        if target_node.archived {
            return Err(format!("cannot send to {}: agent is archived", target_node.name));
        }
        if !s.graph.can_send(node, to) {
            return Err(format!(
                "you cannot send to {target}: there is no edge from you to it. Use list_peers to see who you can reach."
            ));
        }
        let parent = s.nodes.get(&node).and_then(|n| n.active);
        let id = s.new_request(Party::Node(node), to, content.to_string(), parent);
        let to_name = s.name(to);
        s.log(node, LogKind::SendOut, format!("→ {to_name} (req {id}): {content}"));
        drop(s);
        self.bump();
        Ok(json!({
            "request_id": id,
            "note": "Sent. The reply will arrive later as a new turn; end your turn now if you have nothing else to do."
        }))
    }

    pub fn tool_reply(&self, node: u64, request_id: ReqId, content: &str) -> Result<Value, String> {
        let mut s = self.lock();
        let req = s.requests.get(&request_id).ok_or_else(|| format!("unknown request {request_id}"))?;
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
        let child_id = s.graph.spawn_child(parent, spec)?;
        let child = s.graph.node(child_id).unwrap().clone();
        let parent_name = s.name(parent);
        let mut st = NodeState::new(new_token());
        st.push_log(LogKind::System, format!("{parent_name} 이(가) 만들었어요 (깊이 {})", child.spawn_depth));
        s.nodes.insert(child_id, st);
        s.graph_rev += 1;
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
            "allow_spawn": child.allow_spawn,
            "spawn_depth": child.spawn_depth,
            "note": "Created and connected as your peer. You can now send requests to it with send_message."
        }))
    }

    /// `add_member`: a member of a vector group adds a new member.
    pub fn tool_add_member(&self, caller: u64, args: &Value) -> Result<Value, String> {
        let spec = new_agent_spec(args)?;
        let mut s = self.lock();
        let id = s.graph.grow_group(caller, spec)?;
        let child = s.graph.node(id).unwrap().clone();
        let group = s.graph.group_of(id).map(|g| g.name.clone()).unwrap_or_default();
        let caller_name = s.name(caller);
        let mut st = NodeState::new(new_token());
        st.push_log(LogKind::System, format!("{caller_name} 이(가) 그룹 {group}에 추가했어요"));
        s.nodes.insert(id, st);
        s.graph_rev += 1;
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

    /// `post_group`: sends the same request to group mates (all, or the mentioned ones).
    /// Each copy is a normal request: its reply comes back to the poster as a new turn.
    pub fn tool_post_group(&self, caller: u64, content: &str, mentions: &[String]) -> Result<Value, String> {
        let mut s = self.lock();
        let g = s.graph.group_of(caller).cloned().ok_or("you are not in a group")?;
        let targets = select_group_targets(&s.graph, &g, caller, mentions);
        if targets.is_empty() {
            return Err(
                "no group member matched; use names from list_peers or leave mentions empty for everyone"
                    .into(),
            );
        }
        let parent = s.nodes.get(&caller).and_then(|n| n.active);
        let mut ids = Vec::new();
        for &t in &targets {
            let id = s.new_request(Party::Node(caller), t, content.to_string(), parent);
            ids.push(json!({ "to": s.name(t), "request_id": id }));
        }
        let names: Vec<String> = targets.iter().map(|t| s.name(*t)).collect();
        s.log(caller, LogKind::SendOut, format!("→ 그룹 {} [{}]: {content}", g.name, names.join(", ")));
        drop(s);
        self.bump();
        Ok(json!({
            "sent": ids,
            "note": "Posted. Each member's reply arrives later as a new turn; end your turn now."
        }))
    }

    pub fn tool_archive_node(&self, caller: u64, target: &str) -> Result<Value, String> {
        let (target_id, target_name) = {
            let s = self.lock();
            let node = s.graph.resolve(target).ok_or_else(|| format!("unknown agent: {target}"))?;
            if node.spawned_by != Some(caller) {
                return Err(format!(
                    "you can only archive agents you spawned ({} was not spawned by you)",
                    node.name
                ));
            }
            (node.id, node.name.clone())
        };
        self.set_archived(target_id, true);
        {
            let mut s = self.lock();
            s.log(caller, LogKind::System, format!("하위 에이전트 보관(archived): {target_name}"));
        }
        self.bump();
        Ok(json!({ "ok": true, "archived": target_name }))
    }
}

fn select_group_targets(graph: &Graph, group: &Group, caller: u64, mentions: &[String]) -> Vec<u64> {
    let broadcast =
        mentions.is_empty() || mentions.iter().any(|x| x.trim().trim_start_matches('@') == "all");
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
        Some(r) => Some(
            Rt::parse(&r)
                .ok_or_else(|| format!("unknown runtime `{r}` (expected claude, codex, or agy)"))?,
        ),
        None => None,
    };
    Ok(NewAgent {
        name: text("name"),
        description: text("description").unwrap_or_default(),
        system_prompt: text("system_prompt").or_else(|| text("instructions")).unwrap_or_default(),
        runtime,
        model: text("model"),
        allow_shell: args["allow_shell"].as_bool(),
        allow_spawn: args["allow_spawn"].as_bool(),
    })
}
