use std::collections::VecDeque;

use serde_json::{Value, json};

use super::*;

fn fixture() -> (AgentRuntime, u64) {
    let mut graph = Graph::default();
    let caller = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(caller).unwrap().allow_spawn = true;
    let node = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(node).unwrap().spawned_by = Some(caller);
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    (rt, node)
}

fn send(rt: &AgentRuntime, node: u64, text: &str) -> ReqId {
    rt.user_message(node, text.into()).unwrap().request_id
}

fn start(rt: &AgentRuntime) -> scheduler::TurnJob {
    let mut jobs = rt.collect_tick();
    assert_eq!(jobs.len(), 1);
    jobs.remove(0)
}

fn finish(rt: &AgentRuntime, job: &scheduler::TurnJob, error: Option<&str>) {
    rt.finish_turn(
        job.node.id,
        job.turn_seq,
        scheduler::TurnOutcome { final_text: "done".into(), error: error.map(String::from), ..Default::default() },
    );
}

fn entries(rt: &AgentRuntime, node: u64) -> Vec<LogEntry> {
    rt.lock().nodes[&node].log.clone()
}

fn message(log: &[LogEntry], id: ReqId) -> &LogEntry {
    let found: Vec<_> = log.iter().filter(|entry| entry.kind == LogKind::UserIn && entry.req_id == Some(id)).collect();
    assert_eq!(found.len(), 1, "request {id}");
    found[0]
}

fn persist(rt: &AgentRuntime, logs: &mut crate::graph_logs::GraphLogs) {
    for batch in rt.take_save().logs {
        logs.append(batch.node, batch.clear, &batch.entries).unwrap();
        rt.log_written(&batch);
    }
    logs.sync().unwrap();
}

fn wire(rt: &AgentRuntime, node: u64, since: u64) -> Value {
    let s = rt.lock();
    let state = &s.nodes[&node];
    json!({
        "version": state.log_next_seq(), "graph_rev": s.graph_rev, "graph": s.graph,
        "requests": s.requests.values().collect::<Vec<_>>(),
        "nodes": [{"id":node, "status":state.status.label(), "active":state.active,
            "current":state.current, "inbox":state.flat_inbox(), "resumed":state.resumed,
            "log":state.log.iter().filter(|entry|entry.seq>=since).collect::<Vec<_>>() }],
    })
}

#[test]
fn r1_started_message_moves_once_in_memory_storage_mirror_pages_and_peek() {
    let (rt, node) = fixture();
    let a = send(&rt, node, "A");
    let first = start(&rt);
    let b = send(&rt, node, "old B");
    rt.edit_queued(b, "B".into()).unwrap();
    rt.lock().nodes.get_mut(&node).unwrap().push_log(LogKind::Tool, "A work");
    let dir = std::env::temp_dir().join(format!("wovi-pending-{}", new_token()));
    let mut disk = crate::graph_logs::GraphLogs::new(dir.clone());
    persist(&rt, &mut disk);
    let before = entries(&rt, node);
    let sent = rt.lock().requests[&b].created_at.clone();
    let mirror = AgentRuntime::inert();
    let initial = wire(&rt, node, 0);
    let raw_b = initial["requests"].as_array().unwrap().iter().find(|req| req["id"] == b).unwrap();
    assert!(raw_b.get("started_ms").unwrap().is_null());
    mirror.apply_test_mirror(&initial);
    let since = rt.lock().nodes[&node].log_next_seq();
    finish(&rt, &first, None);
    let second = start(&rt);
    rt.lock().nodes.get_mut(&node).unwrap().push_log(LogKind::Tool, "B work");
    let log = entries(&rt, node);
    assert_eq!(message(&log, b).sent_time.as_deref(), Some(sent.as_str()));
    assert_eq!(message(&log, b).turn_id, Some(second.turn_seq));
    let position = |text: &str| log.iter().position(|entry| entry.text == text).unwrap();
    assert!(
        position("A") < position("A work") && position("A work") < position("B") && position("B") < position("B work")
    );
    mirror.apply_test_mirror(&wire(&rt, node, since));
    assert_eq!(message(&entries(&mirror, node), b).sent_time.as_deref(), Some(sent.as_str()));
    assert!(mirror.lock().requests[&b].started_ms.is_some());
    persist(&rt, &mut disk);
    let raw = crate::graph_logs::read_tail(&disk.node_path(node), usize::MAX).unwrap().entries;
    assert_eq!(raw.iter().filter(|entry| entry.kind == LogKind::UserIn && entry.req_id == Some(b)).count(), 2);
    let graph = rt.lock().graph.clone();
    let mut saved = rt.snapshot(&graph);
    saved.logs.insert(node, raw);
    let saved: Project = serde_json::from_value(serde_json::to_value(saved).unwrap()).unwrap();
    let restored = AgentRuntime::inert();
    restored.resume_project(&saved, false);
    assert_eq!(message(&entries(&restored, node), b).sent_time.as_deref(), Some(sent.as_str()));
    let mut page = 0;
    let (full, _) = mirror::collect_full_log(|cursor| {
        page += 1;
        if page == 1 {
            assert_eq!(cursor, 0);
            Ok(json!({"entries":before,"more":true}))
        } else {
            Ok(json!({"entries":log.iter().filter(|entry|entry.seq>=cursor).collect::<Vec<_>>(),"more":false}))
        }
    })
    .unwrap();
    assert_eq!(message(&full, b).sent_time.as_deref(), Some(sent.as_str()));
    let caller = rt.lock().graph.node(node).unwrap().spawned_by.unwrap();
    let peek = rt.tool_peek_log(caller, &node.to_string(), Some(50)).unwrap();
    assert_eq!(
        peek["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["kind"] == "UserIn" && entry["text"] == "B")
            .count(),
        1
    );
    assert!(rt.lock().requests[&a].started_ms.is_some());
    drop(disk);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn r2_idle_messages_already_in_place_keep_their_sequence() {
    for two in [false, true] {
        let (rt, node) = fixture();
        let a = send(&rt, node, "A");
        if two {
            send(&rt, node, "B");
        }
        let original = message(&entries(&rt, node), a).seq;
        start(&rt);
        let log = entries(&rt, node);
        assert_eq!(message(&log, a).seq, original);
        assert!(message(&log, a).sent_time.is_none());
        assert!(rt.lock().requests[&a].started_ms.is_some());
    }
}

#[test]
fn r2_arrival_in_a_running_turn_is_rewritten_even_at_the_log_tail() {
    let (rt, node) = fixture();
    send(&rt, node, "A");
    let job = start(&rt);
    let b = send(&rt, node, "B");
    let before = message(&entries(&rt, node), b).seq;
    rt.lock().record_user_request(b, Some(job.turn_seq + 1), false);
    let log = entries(&rt, node);
    let entry = message(&log, b);
    assert!(entry.seq > before);
    assert_eq!(entry.turn_id, Some(job.turn_seq + 1));
    assert!(entry.sent_time.is_some());
}

#[test]
fn r3_retry_restart_and_reply_keep_the_first_start_and_message_position() {
    for error in ["connection reset by peer", "You've hit your usage limit. Try again in 30 minutes."] {
        let (rt, node) = fixture();
        let request = send(&rt, node, "original");
        let job = start(&rt);
        let timestamp = rt.lock().requests[&request].started_ms;
        let seq = message(&entries(&rt, node), request).seq;
        finish(&rt, &job, Some(error));
        let graph = rt.lock().graph.clone();
        let saved = rt.snapshot(&graph);
        assert!(saved.queues[&node].resumed);
        let restored = AgentRuntime::inert();
        restored.resume_project(&serde_json::from_value(serde_json::to_value(saved).unwrap()).unwrap(), true);
        assert!(restored.lock().nodes[&node].resumed);
        restored.retry_quota_now(node);
        let retry = start(&restored);
        assert!(retry.prompt.contains("[resumed]"));
        assert_eq!(restored.lock().requests[&request].started_ms, timestamp);
        assert_eq!(message(&entries(&restored, node), request).seq, seq);
        let caller = restored.lock().graph.node(node).unwrap().spawned_by.unwrap();
        let child = restored.lock().new_request(Party::Node(node), caller, "child".into(), Some(request));
        finish(&restored, &retry, None);
        restored.lock().deliver_reply(child, "answer".into(), false);
        start(&restored);
        assert_eq!(restored.lock().requests[&request].started_ms, timestamp);
        assert_eq!(message(&entries(&restored, node), request).seq, seq);
    }
}

#[test]
fn r4_unstarted_removals_keep_queue_order_message_reason_and_unowned_turns() {
    for reason in ["cancel", "stop", "archive", "group", "archived_tick", "budget", "stop_all", "discard"] {
        let (rt, node) = fixture();
        let b = send(&rt, node, "B");
        let c = send(&rt, node, "C");
        {
            let mut s = rt.lock();
            s.paused = true;
            let state = s.nodes.get_mut(&node).unwrap();
            state.inbox = VecDeque::from([InboxItem::Request(c), InboxItem::Request(b)]);
            state.push_log(LogKind::Tool, "work before removal");
        }
        match reason {
            "cancel" => {
                rt.cancel_queued(c).unwrap();
                rt.cancel_queued(b).unwrap();
            }
            "stop" => rt.stop_node(node),
            "archive" => rt.set_archived(node, true),
            "group" => {
                rt.lock().graph.groups.push(crate::model::Group {
                    id: 99,
                    name: "workers".into(),
                    members: vec![node],
                    ..Default::default()
                });
                rt.tool_archive_group(1, "workers").unwrap();
            }
            "archived_tick" | "budget" => {
                {
                    let mut s = rt.lock();
                    s.paused = false;
                    if reason == "budget" {
                        s.graph.node_mut(node).unwrap().max_turns = 0;
                    } else {
                        s.graph.node_mut(node).unwrap().archived = true;
                    }
                }
                assert!(rt.collect_tick().is_empty());
                assert!(rt.collect_tick().is_empty());
            }
            "stop_all" => rt.stop_all(),
            "discard" => rt.discard_paused(),
            _ => unreachable!(),
        }
        let log = entries(&rt, node);
        let cpos = log.iter().position(|entry| entry.kind == LogKind::UserIn && entry.req_id == Some(c)).unwrap();
        let bpos = log.iter().position(|entry| entry.kind == LogKind::UserIn && entry.req_id == Some(b)).unwrap();
        assert!(cpos < bpos, "{reason}");
        if let Some(marker) = log.iter().position(|entry| entry.text.starts_with('■')) {
            assert!(marker < cpos, "{reason}");
        }
        for id in [c, b] {
            let entry = message(&log, id);
            assert!(entry.sent_time.is_some(), "{reason}");
            assert!(entry.turn_id.is_none(), "{reason}");
            let pos = log.iter().position(|line| line.seq == entry.seq).unwrap();
            let next = &log[pos + 1];
            assert!(next.text.contains(&format!("#{id}")) || next.kind == LogKind::Error, "{reason}: {}", next.text);
            if ["stop_all", "discard"].contains(&reason) {
                assert_eq!(next.kind, LogKind::System);
                assert!(next.text.contains("전달되지 않았어요"));
            }
        }
    }
}

#[test]
fn r5_legacy_log_and_nullable_start_fields_round_trip() {
    let log: LogEntry = serde_json::from_value(json!({"time":"01:02:03","kind":"UserIn","text":"old"})).unwrap();
    assert!(log.sent_time.is_none());
    let again: LogEntry = serde_json::from_value(serde_json::to_value(log).unwrap()).unwrap();
    assert_eq!(again.text, "old");
    let request: Request = serde_json::from_value(json!({"id":1})).unwrap();
    let value = serde_json::to_value(request).unwrap();
    assert!(value.get("started_ms").unwrap().is_null());
    assert!(value.get("started_ms_missing").is_none());
    #[derive(serde::Deserialize)]
    struct OldRequest {
        id: u64,
    }
    let old: OldRequest = serde_json::from_value(value).unwrap();
    assert_eq!(old.id, 1);
}

#[test]
fn r4_previously_started_requests_are_not_rewritten_when_discarded() {
    for how in ["stop", "stop_all", "archive", "discard", "budget"] {
        let (rt, node) = fixture();
        let req = send(&rt, node, "started");
        start(&rt);
        let graph = rt.lock().graph.clone();
        let project = rt.snapshot(&graph);
        let restored = AgentRuntime::inert();
        restored.resume_project(&project, false);
        let sequence = message(&entries(&restored, node), req).seq;
        match how {
            "stop" => restored.stop_node(node),
            "stop_all" => restored.stop_all(),
            "archive" => restored.set_archived(node, true),
            "discard" => restored.discard_paused(),
            "budget" => {
                restored.lock().graph.node_mut(node).unwrap().max_turns = 0;
                restored.continue_paused();
                assert!(restored.collect_tick().is_empty());
            }
            _ => unreachable!(),
        }
        assert_eq!(message(&entries(&restored, node), req).seq, sequence, "{how}");
    }
}

#[test]
fn r6_legacy_start_backfill_covers_only_the_four_documented_cases() {
    for kind in [
        "running",
        "quota",
        "quota_running",
        "running_reply",
        "quota_reply",
        "pending",
        "orphan",
        "ordinary",
        "old_network",
        "closed",
    ] {
        let (rt, node) = fixture();
        let a = send(&rt, node, "A");
        let b = send(&rt, node, "B");
        let graph = rt.lock().graph.clone();
        let mut saved = rt.snapshot(&graph);
        for req in &mut saved.requests {
            req.created_ms = 1000 + req.id as i64;
            req.started_ms = None;
        }
        let queue = saved.queues.get_mut(&node).unwrap();
        match kind {
            "running" => {
                queue.running = Some(InboxItem::Request(a));
                queue.inbox.remove(0);
            }
            "quota_running" => {
                queue.running = Some(InboxItem::Request(a));
                queue.inbox.remove(0);
                queue.quota_retry_at_ms = Some(i64::MAX);
            }
            "running_reply" | "quota_reply" => {
                saved.requests.push(Request { id: 900, parent: Some(a), open: false, ..Default::default() });
                queue.inbox.remove(0);
                let reply =
                    InboxItem::Reply { child: 900, from: 1, content: "answer".into(), error: false, notice: false };
                if kind == "running_reply" {
                    queue.running = Some(reply);
                } else {
                    queue.inbox.insert(0, reply);
                    queue.quota_retry_at_ms = Some(i64::MAX);
                }
            }
            "quota" => queue.quota_retry_at_ms = Some(i64::MAX),
            "pending" => {
                saved.requests.iter_mut().find(|req| req.id == a).unwrap().pending = 1;
                queue.inbox.remove(0);
            }
            "orphan" => {
                queue.inbox.remove(0);
            }
            "closed" => {
                let req = saved.requests.iter_mut().find(|req| req.id == a).unwrap();
                req.open = false;
                req.pending = 1;
            }
            _ => {}
        }
        let restored = AgentRuntime::inert();
        restored.resume_project(&saved, false);
        let s = restored.lock();
        let req = &s.requests[&a];
        let started =
            ["running", "quota", "quota_running", "running_reply", "quota_reply", "pending", "orphan"].contains(&kind);
        assert_eq!(req.started_ms, started.then_some(req.created_ms), "{kind}");
        assert_eq!(s.requests[&b].started_ms, None, "{kind}");
        let waiting = waiting_inbox(&s.nodes[&node], &s.requests);
        assert_eq!(waiting.contains(&InboxItem::Request(a)), !started && kind != "closed", "{kind}");
        assert!(waiting.contains(&InboxItem::Request(b)), "{kind}");
    }
}

#[test]
fn r6_waiting_uses_request_starts_and_excludes_resumed_reply_prefixes() {
    let (rt, node) = fixture();
    let a = send(&rt, node, "started");
    let b = send(&rt, node, "waiting");
    {
        let mut s = rt.lock();
        s.requests.get_mut(&a).unwrap().started_ms = Some(1);
        let state = s.nodes.get_mut(&node).unwrap();
        state.inbox = VecDeque::from([InboxItem::Request(b), InboxItem::Request(a)]);
        state.resumed = true;
        assert_eq!(waiting_inbox(&s.nodes[&node], &s.requests), vec![InboxItem::Request(b)]);
    }
    rt.clear_log(node);
    {
        let s = rt.lock();
        assert_eq!(waiting_inbox(&s.nodes[&node], &s.requests), vec![InboxItem::Request(b)]);
    }
    rt.edit_queued(b, "edited".into()).unwrap();
    assert!(rt.cancel_queued(a).is_err());
    rt.stop_node(node);
    let fresh = send(&rt, node, "fresh");
    rt.edit_queued(fresh, "fresh edit".into()).unwrap();
    rt.cancel_queued(fresh).unwrap();
    let mut s = rt.lock();
    let parent = s.new_request(Party::User, node, "parent".into(), None);
    let children: Vec<_> = (0..3).map(|_| s.new_request(Party::Node(node), 1, "child".into(), Some(parent))).collect();
    let replies: Vec<_> = children
        .iter()
        .map(|id| InboxItem::Reply { child: *id, from: 1, content: "reply".into(), error: false, notice: false })
        .collect();
    let other = s.new_request(Party::Node(node), 1, "other".into(), None);
    let retry = s.new_request(Party::User, node, "retried other work".into(), None);
    s.requests.get_mut(&retry).unwrap().started_ms = Some(2);
    let expired = s.new_request(Party::User, node, "expired before starting".into(), None);
    s.requests.get_mut(&expired).unwrap().open = false;
    let request = s.requests.get_mut(&parent).unwrap();
    request.started_ms = Some(1);
    request.open = false;
    for batched in [false, true] {
        let mut inbox = if batched {
            VecDeque::from([InboxItem::from_replies(replies.iter().flat_map(InboxItem::replies).collect()).unwrap()])
        } else {
            VecDeque::from(replies.clone())
        };
        inbox.push_back(InboxItem::Request(a));
        inbox.push_back(InboxItem::Request(parent));
        inbox.push_back(InboxItem::Request(retry));
        inbox.push_back(InboxItem::Request(expired));
        inbox.push_back(InboxItem::Reply {
            child: other,
            from: 1,
            content: "new reply".into(),
            error: false,
            notice: false,
        });
        let state = s.nodes.get_mut(&node).unwrap();
        state.inbox = inbox;
        state.resumed = true;
        let waiting = waiting_inbox(&s.nodes[&node], &s.requests);
        assert_eq!(waiting.len(), 1);
        assert!(matches!(waiting[0],InboxItem::Reply{child,..} if child==other));
    }
}

#[test]
fn r6_old_remote_absence_and_new_remote_null_use_distinct_waiting_rules() {
    let (rt, node) = fixture();
    let request = send(&rt, node, "queued");
    let mut payload = wire(&rt, node, 0);
    payload["nodes"][0]["resumed"] = json!(true);
    let mirror = AgentRuntime::inert();
    mirror.apply_test_mirror(&payload);
    {
        let s = mirror.lock();
        assert!(!s.requests[&request].started_ms_missing);
        assert_eq!(waiting_inbox(&s.nodes[&node], &s.requests), vec![InboxItem::Request(request)]);
    }
    for raw in payload["requests"].as_array_mut().unwrap() {
        raw.as_object_mut().unwrap().remove("started_ms");
    }
    payload["version"] = json!(99);
    mirror.apply_test_mirror(&payload);
    let s = mirror.lock();
    assert!(s.requests[&request].started_ms_missing);
    assert!(waiting_inbox(&s.nodes[&node], &s.requests).is_empty());
}

#[test]
fn r7_editing_waiting_text_adds_no_system_break_and_keeps_sent_clock() {
    let (rt, node) = fixture();
    send(&rt, node, "A");
    start(&rt);
    let b = send(&rt, node, "B");
    let sent = rt.lock().requests[&b].created_at.clone();
    rt.lock().nodes.get_mut(&node).unwrap().push_log(LogKind::Tool, "ongoing work");
    let before: Vec<_> =
        entries(&rt, node).into_iter().filter(|entry| entry.kind != LogKind::UserIn).map(|entry| entry.seq).collect();
    rt.edit_queued(b, "edited".into()).unwrap();
    let log = entries(&rt, node);
    let after: Vec<_> = log.iter().filter(|entry| entry.kind != LogKind::UserIn).map(|entry| entry.seq).collect();
    assert_eq!(before, after);
    assert_eq!(message(&log, b).time, sent);
    assert!(!log.iter().any(|entry| entry.text.contains("고쳤어요")));
    rt.cancel_queued(b).unwrap();
    assert!(message(&entries(&rt, node), b).turn_id.is_none());
}

/// R6a: what `waiting_inbox` leaves out besides started requests.
#[test]
fn r6a_notices_and_the_users_answers_are_not_waiting_while_held_and_delegated_questions_are() {
    let (rt, node) = fixture();
    let mut s = rt.lock();
    let reply = |child: ReqId, notice: bool| InboxItem::Reply {
        child,
        from: 0,
        content: "answer".into(),
        error: false,
        notice,
    };
    // Only a status notice.
    let work = s.new_request(Party::Node(node), 1, "work".into(), None);
    s.nodes.get_mut(&node).unwrap().inbox = VecDeque::from([reply(work, true)]);
    assert!(waiting_inbox(&s.nodes[&node], &s.requests).is_empty());

    // Two questions to the user: one answered (kept until the other is), then both while it works.
    let parent = s.new_request(Party::User, node, "task".into(), None);
    s.requests.get_mut(&parent).unwrap().started_ms = Some(1);
    let questions: Vec<ReqId> = (0..2)
        .map(|i| {
            let q = s.new_request(Party::Node(node), 0, format!("question {i}"), Some(parent));
            s.requests.get_mut(&q).unwrap().ask =
                Some(Ask { to_user: true, question: format!("question {i}"), ..Default::default() });
            q
        })
        .collect();
    s.nodes.get_mut(&node).unwrap().inbox = VecDeque::from([reply(questions[0], false)]);
    assert!(waiting_inbox(&s.nodes[&node], &s.requests).is_empty(), "one answer kept");
    let state = s.nodes.get_mut(&node).unwrap();
    state.inbox = VecDeque::from([reply(questions[0], false), reply(questions[1], false)]);
    state.status = Status::Running;
    assert!(waiting_inbox(&s.nodes[&node], &s.requests).is_empty(), "both answered while it works");
    // A reply from an agent next to them still waits.
    s.nodes.get_mut(&node).unwrap().inbox.push_back(reply(work, false));
    assert_eq!(waiting_inbox(&s.nodes[&node], &s.requests), vec![reply(work, false)]);

    // A question its delegator asked it is an ordinary request.
    let delegated = s.new_request(Party::Node(1), node, "which file?".into(), None);
    s.requests.get_mut(&delegated).unwrap().ask = Some(Ask { question: "which file?".into(), ..Default::default() });
    let state = s.nodes.get_mut(&node).unwrap();
    state.inbox = VecDeque::from([InboxItem::Request(delegated)]);
    state.status = Status::Idle;
    assert_eq!(waiting_inbox(&s.nodes[&node], &s.requests), vec![InboxItem::Request(delegated)]);
    drop(s);

    // Held by a shared limit block without a turn: waiting, also after loading a file.
    let (rt, node) = fixture();
    let held = send(&rt, node, "held");
    {
        let mut s = rt.lock();
        let state = s.nodes.get_mut(&node).unwrap();
        state.held_by_block = true;
        state.quota_retry_at_ms = Some(i64::MAX);
        state.status = Status::Error;
        assert_eq!(waiting_inbox(&s.nodes[&node], &s.requests), vec![InboxItem::Request(held)]);
    }
    let graph = rt.lock().graph.clone();
    let mut saved = rt.snapshot(&graph);
    for req in &mut saved.requests {
        req.started_ms = None;
    }
    assert!(saved.queues.values().any(|q| q.held_by_block && q.quota_retry_at_ms.is_some()));
    let restored = AgentRuntime::inert();
    restored.resume_project(&saved, false);
    let s = restored.lock();
    assert_eq!(s.requests[&held].started_ms, None);
    assert_eq!(waiting_inbox(&s.nodes[&node], &s.requests), vec![InboxItem::Request(held)]);
}
