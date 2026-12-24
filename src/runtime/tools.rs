//! MCP graph tool implementations exposed to authenticated agent nodes.

use serde_json::{Value, json};

use crate::model::{Graph, Group, GroupKind, NewAgent, NewGraph, NewGroup, Runtime as Rt};

use super::limit_notice;
use super::types::{LogMeta, MAX_NOTICES};
use super::{
    AgentRuntime, ChangeSource, InboxItem, LogKind, NodeState, Notice, Party, ReqId, RequestStatus, State, Status,
    stop_node_locked,
};

impl AgentRuntime {
    /// The graph tools `node` may use right now (others are hidden from its tool list).
    pub fn tools_for(&self, node: u64) -> Vec<&'static str> {
        let s = self.lock();
        let g = &s.graph;
        let mut out =
            vec!["list_peers", "send_message", "notify", "reply_message", "cancel_request", "ask", "drawing_guide"];
        let Some(n) = g.node(node) else { return out };
        if n.allow_spawn && !n.archived && (n.group.is_none() || g.is_leader(node)) {
            out.extend(["spawn_node", "archive_node", "spawn_group", "archive_group", "peek_log"]);
            if s.create_graph.is_some() {
                out.push("create_graph");
            }
        }
        if n.allow_edit_graph && !n.archived {
            out.extend(["get_graph", "edit_graph"]);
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
        let now_ms = chrono::Utc::now().timestamp_millis();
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
                let cli = s.cli_defaults(p);
                let (model, model_from) = super::defaults::agent_model(&s.graph, p, cli.as_ref());
                let (effort, effort_from) = super::defaults::agent_effort(&s.graph, p, cli.as_ref());
                let mut peer = json!({
                    "id": p.id,
                    "name": p.name,
                    "description": p.description,
                    "runtime": p.runtime.label(),
                    "model": model,
                    "model_from": model_from.as_str(),
                    "effort": effort,
                    "effort_from": effort_from.as_str(),
                    "profile": s.profile_of(p).to_json(),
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
                });
                if let Some(version) = s.model_version(p) {
                    peer["model_version"] = json!(version);
                }
                // Asking the user and waiting for the answer: no need to hurry it (ask-user 1.6).
                if s.waits_for_user(p.id) {
                    peer["waiting_for_user"] = json!(true);
                }
                // Only for a peer that a usage limit keeps from working.
                if let Some(limit) = limit_notice::peer_limit(&s, p.id, now_ms) {
                    peer["limit"] = limit_notice::limit_json(limit, now_ms);
                }
                peer
            })
            .collect();
        let mut result = json!({ "peers": peers, "runtimes": limit_notice::runtimes_json(&s, now_ms) });
        crate::quota_ahead::refresh_if_old();
        if s.graph.node(node).is_some_and(|node| node.allow_spawn) {
            result["creation_limits"] = json!(s.creation_limits());
        }
        result
    }

    /// For the request of this turn; tests send this way.
    #[cfg(test)]
    pub fn tool_send(&self, node: u64, target: &str, content: &str) -> Result<Value, String> {
        self.tool_send_for(node, target, content, None, None)
    }

    /// `send_message`, for the open request `for_request` of `node`'s (reply-rules spec 2.4), or
    /// for the request of its turn. `title`: what the user's screens call it.
    pub fn tool_send_for(
        &self,
        node: u64,
        target: &str,
        content: &str,
        for_request: Option<ReqId>,
        title: Option<&str>,
    ) -> Result<Value, String> {
        let mut s = self.lock();
        let to = reachable(&s, node, target)?;
        let parent = parent_for(&mut s, node, for_request)?;
        let id = s.new_request(Party::Node(node), to, content.to_string(), parent);
        name_request(&mut s, id, title);
        let to_name = s.name(to);
        let warning = limit_warning(&mut s, to, id);
        let line = format!("→ {to_name} (req {id}): {content}");
        s.log_with(node, LogKind::SendOut, line, LogMeta::message(id, to_name));
        drop(s);
        self.bump();
        let mut result = json!({
            "request_id": id,
            "note": "Sent. The reply will arrive later as a new turn; end your turn now if you have nothing else to do."
        });
        if let Some(warning) = warning {
            result["warning"] = json!(warning);
        }
        Ok(result)
    }

    /// Without taking questions back; tests answer this way.
    #[cfg(test)]
    pub fn tool_reply(&self, node: u64, request_id: ReqId, content: &str) -> Result<Value, String> {
        self.tool_reply_with(node, request_id, content, false)
    }

    /// `reply_message`; with `withdraw_questions`, the questions asked for the request are taken
    /// back first (ask-user spec 1.5).
    pub fn tool_reply_with(
        &self,
        node: u64,
        request_id: ReqId,
        content: &str,
        withdraw_questions: bool,
    ) -> Result<Value, String> {
        let mut s = self.lock();
        // Only the user answers a question to the user, whoever it seems to be sent to (2.1).
        if s.requests.get(&request_id).is_some_and(|r| r.is_user_question()) {
            return Err(format!("request {request_id} is a question to the user; only the user answers it"));
        }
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
        // Not while it waits for questions, nor before their answers are read (ask-user spec 1.5).
        let questions = s.open_questions(request_id, true);
        if !questions.is_empty() && !withdraw_questions {
            let ids = questions.iter().map(ReqId::to_string).collect::<Vec<_>>().join(", ");
            return Err(format!(
                "request {request_id} has open questions ({ids}). End your turn and wait, or pass withdraw_questions:true to drop them and answer now"
            ));
        }
        if withdraw_questions {
            for q in s.open_questions(request_id, false) {
                s.close_question(q, super::AskOutcome::Withdrawn);
            }
        }
        if let Some((question, _)) = s.unread_answer(node, request_id) {
            drop(s);
            self.bump();
            return Err(format!("the answer to question {question} has arrived; end your turn to read it first"));
        }
        // Not before what was asked for it is in (reply-rules spec 2.1).
        let children = s.open_children(request_id);
        let unread = s.unread_reply(node, request_id);
        if !children.is_empty() || unread.is_some() {
            return Err(refuse_reply(&mut s, node, request_id, &children, unread));
        }
        s.deliver_reply(request_id, content.to_string(), false);
        drop(s);
        self.bump();
        Ok(json!({ "ok": true }))
    }

    /// `cancel_request`: `node` takes back a request it sent, with every open request under it
    /// (quota-routing spec 3). Nobody gets a reply turn: the sender took it back itself. With
    /// `stop_waiting`, one that someone is working on is let go instead (reply-rules spec 3.4).
    pub fn tool_cancel_request(
        &self,
        node: u64,
        request_id: ReqId,
        reason: Option<&str>,
        stop_waiting: bool,
    ) -> Result<Value, String> {
        let mut s = self.lock();
        let Some(req) = s.requests.get(&request_id) else {
            if request_id == 0 || request_id > s.next_req {
                return Err(format!("unknown request {request_id}"));
            }
            return Err(format!("request {request_id} is already answered or closed"));
        };
        if req.from != Party::Node(node) {
            return Err(format!("request {request_id} was not sent by you"));
        }
        if !req.open {
            return Err(format!("request {request_id} is already answered or closed"));
        }
        // A question is taken back, not cancelled (ask-user spec 1.5).
        if req.ask.is_some() {
            s.close_question(request_id, super::AskOutcome::Withdrawn);
            drop(s);
            self.bump();
            return Ok(json!({ "ok": true, "note": format!("Question {request_id} is taken back.") }));
        }
        let to = req.to;
        let bundle = open_bundle(&s, request_id);
        if let Some(worker) = working_on(&s, &bundle) {
            if !stop_waiting {
                return Err(format!(
                    "{} is working on it now. Wait for its reply, or ask the user to stop it. Or stop waiting for it with cancel_request({request_id}, stop_waiting=true).",
                    s.name(worker)
                ));
            }
            stop_waiting_for(&mut s, node, request_id);
            let to_name = s.name(to);
            drop(s);
            self.bump();
            return Ok(json!({
                "ok": true,
                "note": format!("You no longer wait for request {request_id}. {to_name} keeps working; its reply will only be logged.")
            }));
        }
        let reason = reason.map(str::trim).filter(|r| !r.is_empty()).map(|r| summarize(r, MAX_CANCEL_REASON));
        cancel_bundle(&mut s, node, &bundle, reason.as_deref());
        let to_name = s.name(to);
        drop(s);
        self.bump();
        Ok(json!({ "ok": true, "note": format!("Cancelled. {to_name} won't do it.") }))
    }

    pub fn tool_spawn_node(&self, parent: u64, args: &Value) -> Result<Value, String> {
        let mut spec = new_agent_spec(args)?;
        let mut s = self.lock();
        // On a stand-in run a child gets the CLI that runs, not the one held back (quota-routing
        // spec 5.3).
        let standin = s.nodes.get(&parent).and_then(|n| n.standin.as_ref()).map(|st| st.runtime);
        let inherited = match (spec.runtime, standin, s.graph.node(parent)) {
            (None, Some(on), Some(own)) => {
                spec.runtime = Some(on);
                Some((on, own.runtime))
            }
            _ => None,
        };
        let child_id = s.change_graph(ChangeSource::agent(parent), |graph| graph.spawn_child(parent, spec))?;
        let child = s.graph.node(child_id).unwrap().clone();
        if let Some((on, own)) = inherited {
            s.log(parent, LogKind::System, super::standin_engine::child_line(&child.name, on, own));
        }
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

    /// For the request of this turn; tests send this way.
    #[cfg(test)]
    pub fn tool_post_group(&self, caller: u64, content: &str, mentions: &[String]) -> Result<Value, String> {
        self.tool_post_group_for(caller, content, mentions, None, None)
    }

    /// `post_group`: sends the same request to group mates (all, or the mentioned ones).
    /// Each copy is a normal request: its reply comes back to the poster as a new turn. It is for
    /// the open request `for_request` of `caller`'s, or the request of its turn (see
    /// [`Self::tool_send_for`]).
    pub fn tool_post_group_for(
        &self,
        caller: u64,
        content: &str,
        mentions: &[String],
        for_request: Option<ReqId>,
        title: Option<&str>,
    ) -> Result<Value, String> {
        let mut s = self.lock();
        let (targets, peer) = group_post_targets(&s, caller, mentions)?;
        let parent = parent_for(&mut s, caller, for_request)?;
        let mut ids = Vec::new();
        let mut warnings = Vec::new();
        for &t in &targets {
            let id = s.new_request(Party::Node(caller), t, content.to_string(), parent);
            name_request(&mut s, id, title);
            ids.push(json!({ "to": s.name(t), "request_id": id }));
            warnings.extend(limit_warning(&mut s, t, id));
        }
        // One line for every copy, so there is no single request id to record.
        let line = format!("→ {peer}: {content}");
        s.log_with(caller, LogKind::SendOut, line, LogMeta { peer: Some(peer), ..LogMeta::default() });
        drop(s);
        self.bump();
        let mut result = json!({
            "sent": ids,
            "note": "Posted. Each member's reply arrives later as a new turn; end your turn now."
        });
        // One line for each member that a usage limit keeps from starting.
        if !warnings.is_empty() {
            result["warning"] = json!(warnings.join("\n"));
        }
        Ok(result)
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

/// Gives `request` the title its sender wrote, if something of it can be read. A bad one is no
/// reason to turn the request down (phone-screens spec 2.1).
fn name_request(s: &mut State, request: ReqId, title: Option<&str>) {
    if let Some(r) = s.requests.get_mut(&request) {
        r.title = title.and_then(super::given_title);
    }
}

/// The warning for request `request` just sent to `to`, when a usage limit keeps `to` from starting
/// it (spec 2.2). The sender knows then: the request gets no status notice for this limit.
fn limit_warning(s: &mut State, to: u64, request: ReqId) -> Option<String> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let limit = limit_notice::peer_limit(s, to, now_ms)?;
    if let Some(r) = s.requests.get_mut(&request) {
        r.limit_notice_ms = Some(now_ms);
    }
    Some(limit_notice::send_warning(&s.name(to), limit, request, now_ms))
}

/// The most of a `cancel_request` reason the receiver's log keeps, in characters.
const MAX_CANCEL_REASON: usize = 500;

/// `request` and every open request under it, `request` first.
/// Questions are not in it: they close with the request they were asked for (ask-user spec 2.2).
fn open_bundle(s: &State, request: ReqId) -> Vec<ReqId> {
    let mut bundle = vec![request];
    let mut i = 0;
    while let Some(&parent) = bundle.get(i) {
        let mut children: Vec<ReqId> = s
            .requests
            .values()
            .filter(|r| r.open && r.parent == Some(parent) && r.ask.is_none())
            .map(|r| r.id)
            .collect();
        children.sort_unstable();
        children.retain(|c| !bundle.contains(c));
        bundle.extend(children);
        i += 1;
    }
    bundle
}

/// The request a request `node` sends now is for: the one of its turn, or `for_request` (reply-rules
/// spec 2.4), which must be an open request to `node` that it has read. That one waits for the new
/// request then: a turn queued to finish it would hand over its text again, so it goes.
fn parent_for(s: &mut State, node: u64, for_request: Option<ReqId>) -> Result<Option<ReqId>, String> {
    let Some(r) = for_request else { return Ok(s.nodes.get(&node).and_then(|n| n.active)) };
    let fits = s.requests.get(&r).is_some_and(|q| q.to == node && q.open && q.started_ms.is_some());
    if !fits {
        return Err(format!("for_request {r} must be an open request sent to you that you have started"));
    }
    if s.requests.get(&r).is_some_and(|q| q.finish_due)
        && let Some(n) = s.nodes.get_mut(&node)
        && let Some(at) = n.inbox.iter().position(|item| *item == InboxItem::Request(r))
    {
        n.inbox.remove(at);
        // The next item is not what an interrupted turn was doing.
        if at == 0 {
            n.resumed = false;
        }
    }
    Ok(Some(r))
}

/// Lets go of `request`, which `by` sent and someone is working on (reply-rules spec 3.4): it
/// stays open and its work goes on, but nothing waits for it any more. Its reply will only be
/// logged. The request it was sent for may then wait for nothing: that one gets a turn to finish.
fn stop_waiting_for(s: &mut State, by: u64, request: ReqId) {
    let Some(req) = s.requests.get_mut(&request) else { return };
    let parent = req.parent.filter(|p| *p != super::state::GONE);
    req.parent = Some(super::state::GONE);
    if let Some(p) = parent.and_then(|p| s.requests.get_mut(&p)).filter(|p| p.open) {
        p.pending = p.pending.saturating_sub(1);
    }
    if let Some(parent) = parent {
        give_parent_a_turn(s, parent);
    }
    s.refresh_status(by);
}

/// Why `reply_message` doesn't answer `request` now (reply-rules spec 2.1, 2.2): `children` (the
/// open requests sent for it) or an `unread` reply for it. A second refusal for the same request
/// in the same turn is short.
fn refuse_reply(s: &mut State, node: u64, request: ReqId, children: &[ReqId], unread: Option<(ReqId, u64)>) -> String {
    let unread = unread.map(|(child, from)| (child, s.name(from)));
    if children.is_empty() {
        let (child, name) = unread.unwrap_or_default();
        return format!(
            "Not sent: a reply for request {request} arrived that you haven't read yet ({child} from {name}). End your turn to read it, then answer."
        );
    }
    let again = s.nodes.get_mut(&node).is_some_and(|n| {
        if n.refused_replies.0 != n.turn_seq {
            n.refused_replies = (n.turn_seq, Vec::new());
        }
        let again = n.refused_replies.1.contains(&request);
        if !again {
            n.refused_replies.1.push(request);
        }
        again
    });
    let ids = || children.iter().map(ReqId::to_string).collect::<Vec<_>>().join(", ");
    if again {
        return format!("Not sent: request {request} still waits for {}. End your turn.", ids());
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut text = format!("Not sent: request {request} still waits for replies to requests you sent for it:\n");
    for &child in children {
        let to = s.requests.get(&child).map_or(0, |c| c.to);
        text.push_str(&format!("- {child} to {}: {}\n", s.name(to), child_state(s, child, now_ms)));
    }
    text.push_str(&format!(
        "Your final message in this turn won't be sent as the answer either.\n\
         End your turn now. Their replies start a new turn, and you answer {request} then.\n\
         To answer without them, take each back first with cancel_request(id). If cancel_request refuses because someone is working on it (or it went to another graph), use cancel_request(id, stop_waiting=true): it keeps working, you stop waiting, and its reply will only be logged."
    ));
    if let Some((child, name)) = unread {
        text.push_str(&format!("\nA reply you haven't read yet is also waiting: {child} from {name}."));
    }
    text
}

/// Where open request `child` stands, for a refused `reply_message` (reply-rules spec 2.2): the
/// first that fits of working on it, waiting for its own requests, held by a usage limit, queued.
fn child_state(s: &State, child: ReqId, now_ms: i64) -> String {
    let Some(to) = s.requests.get(&child).map(|c| c.to) else { return "queued".into() };
    let n = s.nodes.get(&to);
    if n.is_some_and(|n| n.status == Status::Running && n.active == Some(child)) {
        return "working on it now".into();
    }
    if !s.open_children(child).is_empty() {
        return "waiting for replies of its own".into();
    }
    // A reset time that isn't known is only the next try: no time to tell.
    let queued =
        n.is_some_and(|n| n.inbox.iter().any(|item| !item.is_notice() && item_request(s, item) == Some(child)));
    match limit_notice::peer_limit(s, to, now_ms).filter(|limit| limit.known && queued) {
        Some(limit) => format!("held by a usage limit until {}", limit_notice::clock(limit.until_ms)),
        None => "queued".into(),
    }
}

/// The request an inbox item is work on: a request itself, or the one whose handling asked for
/// the replies (status notices included).
fn item_request(s: &State, item: &InboxItem) -> Option<ReqId> {
    match item {
        InboxItem::Request(r) => Some(*r),
        replies => replies.reply_child().and_then(|c| s.requests.get(&c)).and_then(|c| c.parent),
    }
}

/// An agent running a turn on one of `bundle`'s requests.
fn working_on(s: &State, bundle: &[ReqId]) -> Option<u64> {
    let mut running: Vec<u64> = s
        .nodes
        .iter()
        .filter(|(_, n)| n.status == Status::Running)
        .filter(|(_, n)| {
            n.active.is_some_and(|r| bundle.contains(&r))
                || n.current.as_ref().and_then(|item| item_request(s, item)).is_some_and(|r| bundle.contains(&r))
        })
        .map(|(id, _)| *id)
        .collect();
    running.sort_unstable();
    running.first().copied()
}

/// Closes `bundle` (the cancelled request first, then the open requests under it) for `by`, and
/// takes its work out of every inbox (spec 3, steps 1–5).
fn cancel_bundle(s: &mut State, by: u64, bundle: &[ReqId], reason: Option<&str>) {
    let now_ms = chrono::Local::now().timestamp_millis();
    let by_name = s.name(by);
    // Replies are matched to the request they belong to while every request still says so.
    let gone = |s: &State, item: &InboxItem| item_request(s, item).is_some_and(|r| bundle.contains(&r));
    let ids: Vec<u64> = s.nodes.keys().copied().collect();
    for &id in &ids {
        let inbox = std::mem::take(&mut s.nodes.get_mut(&id).unwrap().inbox);
        let front_gone = inbox.front().is_some_and(|item| gone(s, item));
        let kept = inbox.into_iter().filter(|item| !gone(s, item)).collect();
        let n = s.nodes.get_mut(&id).unwrap();
        n.inbox = kept;
        // The next item is not what an interrupted turn was doing.
        if front_gone {
            n.resumed = false;
        }
    }

    let mut receivers = Vec::new();
    let mut parent = None;
    for (i, &rid) in bundle.iter().enumerate() {
        let Some(req) = s.requests.get_mut(&rid) else { continue };
        let line = match reason {
            Some(reason) => format!("요청 #{rid}을 {by_name}가 거뒀어요: {reason}"),
            None => format!("요청 #{rid}을 {by_name}가 거뒀어요"),
        };
        let to = req.to;
        if i == 0 {
            parent = req.parent;
            req.open = false;
            req.pending = 0;
            req.status = RequestStatus::Cancelled;
            req.reply = Some(line.clone());
            req.finished_ms = Some(now_ms);
            if let Some(parent) = parent.and_then(|p| s.requests.get_mut(&p)).filter(|p| p.open) {
                parent.pending = parent.pending.saturating_sub(1);
            }
        } else {
            super::interrupt_request(req, now_ms);
        }
        if let Some(n) = s.nodes.get_mut(&to) {
            n.push_log_with(LogKind::System, line, LogMeta::message(rid, by_name.clone()));
            // Its session may still hold the work; the next turn hears that it is over, once.
            n.notices.push(Notice {
                from: by_name.clone(),
                content: format!("Request {rid} was cancelled by {by_name}; don't continue it."),
                expires_ms: None,
            });
            let over = n.notices.len().saturating_sub(MAX_NOTICES);
            n.notices.drain(..over);
        }
        if !receivers.contains(&to) {
            receivers.push(to);
        }
    }

    // A retry or usage-limit wait for work that is gone waits for nothing. One with other work
    // left keeps waiting: the limit still holds that work back. Other errors stay as they are.
    for &id in &receivers {
        let me = s.blocks.me(id);
        let Some(n) = s.nodes.get_mut(&id) else { continue };
        let retrying = n.retry.is_some() || n.quota_retry_at_ms.is_some() || n.held_by_block;
        if !retrying || !n.inbox.is_empty() || n.status == Status::Running {
            continue;
        }
        n.end_wait();
        n.clear_block_wait();
        n.quota_retries = 0;
        n.net_retries = 0;
        n.status = Status::Idle;
        // A probe of a block that has nothing left to test lets the next agent test it.
        if let Some(key) = n.probe.take() {
            s.blocks.blocks.end_probe(key, &me);
        }
    }
    s.close_orphan_questions();
    if let Some(parent) = parent {
        give_parent_a_turn(s, parent);
    }
    for id in receivers.into_iter().chain([by]) {
        s.refresh_status(id);
    }
}

/// An open request that waits for nothing more (a cancel took its last pending request) but that
/// no turn would answer: none runs on it, none is queued for it (a status notice about its work is
/// old news then, and is dropped), and no reply will come to start one. Its agent gets a short
/// turn that asks it to finish the request (see [`super::Request::finish_due`]); that turn's end
/// answers it as usual. Checked after a cancel, at the end of a turn on it, and when a status
/// notice about its work is dropped. Returns whether it queued the turn.
pub(super) fn give_parent_a_turn(s: &mut State, parent: ReqId) -> bool {
    // The same count as `reply_message`'s (reply-rules spec 2.1).
    let Some(to) = s.requests.get(&parent).filter(|p| p.open).map(|p| p.to) else { return false };
    if !s.open_children(parent).is_empty() {
        return false;
    }
    let Some(n) = s.nodes.get(&to) else { return false };
    // Running on it: the end of that turn answers it (or checks again).
    if n.status == Status::Running && n.active == Some(parent) {
        return false;
    }
    if working_on(s, &[parent]).is_some()
        || n.inbox.iter().any(|item| !item.is_notice() && item_request(s, item) == Some(parent))
    {
        return false;
    }
    s.requests.get_mut(&parent).unwrap().finish_due = true;
    s.nodes.get_mut(&to).unwrap().inbox.push_back(InboxItem::Request(parent));
    true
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
