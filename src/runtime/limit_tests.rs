use std::process::{Command, Stdio};

use serde_json::{Value, json};

use super::scheduler::{TurnJob, TurnOutcome};
use super::{AgentRuntime, LogKind, Status, new_token};
use crate::model::{Graph, Runtime};

const FIVE_HOUR: &str = "You've hit your 5-hour limit · resets 2:30am (Asia/Seoul)";

fn fixture() -> (AgentRuntime, u64) {
    let mut graph = Graph::default();
    let node = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    (rt, node)
}

fn start(rt: &AgentRuntime) -> TurnJob {
    let mut jobs = rt.collect_tick();
    assert_eq!(jobs.len(), 1);
    jobs.remove(0)
}

pub(super) fn stream(rt: &AgentRuntime, job: &TurnJob, events: &[Value]) -> TurnOutcome {
    let dir = std::env::temp_dir().join(format!("wovi-limit-{}", new_token()));
    std::fs::create_dir_all(&dir).unwrap();
    let data = dir.join("stream.jsonl");
    std::fs::write(&data, events.iter().map(|event| format!("{event}\n")).collect::<String>()).unwrap();
    #[cfg(unix)]
    let program = {
        let path = dir.join("fake-cli");
        std::fs::write(&path, "#!/bin/sh\ncat \"$1\"\n").unwrap();
        path
    };
    #[cfg(windows)]
    let program = {
        let path = dir.join("fake-cli.cmd");
        std::fs::write(&path, "@echo off\r\ntype \"%~1\"\r\n").unwrap();
        path
    };
    #[cfg(unix)]
    let mut command = {
        let mut cmd = Command::new("sh");
        cmd.arg(program);
        cmd
    };
    #[cfg(windows)]
    let mut command = Command::new(program);
    command.arg(data).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    super::scheduler::configure_no_window(&mut command);
    super::proc::tree_command(&mut command);
    let child = command.spawn().unwrap();
    let outcome = rt.drive_cli(job.node.id, job.turn_seq, Runtime::ClaudeCli, child, job.prompt.clone());
    std::fs::remove_dir_all(dir).unwrap();
    outcome
}

#[test]
fn claude_five_hour_stream_waits_and_then_completes_the_same_request() {
    let (rt, node) = fixture();
    let request = rt.user_message(node, "first task".into()).unwrap().request_id;
    let job = start(&rt);
    let next = rt.user_message(node, "next task".into()).unwrap().request_id;
    let reset = crate::quota::now_secs() + 3600;
    let outcome = stream(
        &rt,
        &job,
        &[
            json!({"type":"assistant","message":{"content":[{"type":"text","text":FIVE_HOUR}]}}),
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":reset}}),
            json!({"type":"result","is_error":true,"result":FIVE_HOUR}),
        ],
    );
    assert_eq!(outcome.claude_rejection.as_ref().unwrap().rate_limit_type.as_deref(), Some("five_hour"));
    rt.finish_turn(node, job.turn_seq, outcome);
    assert!(rt.collect_tick().is_empty(), "quota wait must hold back later queued work");
    {
        let mut state = rt.lock();
        assert!(state.requests[&request].open, "five-hour rejection must keep the current request open");
        assert!(state.requests[&next].open);
        let current = state.nodes.get_mut(&node).unwrap();
        assert_eq!(current.status, Status::Error);
        assert!(current.quota_retry_at_ms.is_some());
        assert_eq!(current.quota_retry_at_ms, Some((reset + 15) * 1000));
        assert!(current.log.iter().any(|entry| entry.kind == LogKind::System && entry.text.starts_with('⏳')));
        current.quota_retry_at_ms = Some(0);
        current.retry.as_mut().unwrap().at_ms = 0;
    }
    let retry = start(&rt);
    assert_eq!(rt.lock().nodes[&node].active, Some(request));
    let outcome = stream(&rt, &retry, &[json!({"type":"result","is_error":false,"result":"finished"})]);
    rt.finish_turn(node, retry.turn_seq, outcome);
    let state = rt.lock();
    assert_eq!(state.requests[&request].reply.as_deref(), Some("finished"));
    assert!(state.requests[&next].open);
}

fn rejected(reset: i64) -> Value {
    json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":reset,"utilization":1.0}})
}

#[test]
fn claude_limit_wording_is_specific_and_keeps_existing_quota_phrases() {
    use super::health::{FailureKind, classify_failure};
    for text in [
        "You've hit your limit",
        "You've hit your usage limit",
        "You've hit your session limit",
        FIVE_HOUR,
        "You've hit your fast limit",
        "Sonnet limit",
        "Opus limit",
        "You've reached your Fable limit for this week",
        "Fable limit reached",
        "weekly limit",
        "credit balance",
        "billing",
        "quota",
        "rate limit",
        "429",
        "한도",
    ] {
        assert_eq!(classify_failure(text), FailureKind::Quota, "{text}");
    }
    for text in [
        "limit",
        "context limit",
        r#"{"tool":"search","limit":100}"#,
        "preweekly limit",
        "Opus limitations",
        "Fable limitations",
        "5-hour limitation",
        "You've hit your monthly spend limit",
        "You've hit your channel's monthly spend limit",
        "You're out of usage credits",
        "You're out of extra usage",
        "credits depleted",
        "크레딧 소진",
    ] {
        assert_eq!(classify_failure(text), FailureKind::Other, "{text}");
    }
}

#[test]
fn claude_signal_handles_unknown_failure_but_respects_nonquota_failures() {
    use super::health::FailureKind;
    for (message, expected) in [
        ("unknown rejection", FailureKind::Quota),
        ("connection lost", FailureKind::Quota),
        (super::health::NO_FOLDER, FailureKind::MissingFolder),
        ("program not found", FailureKind::NotInstalled),
        ("401 Unauthorized", FailureKind::Auth),
        ("You've hit your monthly spend limit", FailureKind::Other),
        ("Your channel's monthly spend limit", FailureKind::Other),
        ("You're out of usage credits", FailureKind::Other),
        ("You're out of extra usage", FailureKind::Other),
        ("credits exhausted", FailureKind::Other),
    ] {
        let (rt, node) = fixture();
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt);
        let outcome = stream(
            &rt,
            &job,
            &[rejected(crate::quota::now_secs() + 600), json!({"type":"result","is_error":true,"result":message})],
        );
        rt.finish_turn(node, job.turn_seq, outcome);
        let state = rt.lock();
        let current = &state.nodes[&node];
        assert_eq!(current.failure_kind, Some(expected), "{message}");
        assert_eq!(state.requests[&request].open, expected == FailureKind::Quota, "{message}");
        assert_eq!(current.quota_retry_at_ms.is_some(), expected == FailureKind::Quota, "{message}");
    }
}

#[test]
fn claude_text_only_limits_wait_and_nonrejected_events_do_not_promote_errors() {
    for status in [None, Some("allowed"), Some("allowed_warning")] {
        let (rt, node) = fixture();
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt);
        let mut events = Vec::new();
        if let Some(status) = status {
            events.push(json!({"type":"rate_limit_event","rate_limit_info":{"status":status,"rateLimitType":"five_hour","utilization":1.0,"resetsAt":crate::quota::now_secs()+900}}));
        }
        events.push(
            json!({"type":"result","is_error":true,"result":if status.is_none() {FIVE_HOUR} else {"unknown failure"}}),
        );
        let outcome = stream(&rt, &job, &events);
        rt.finish_turn(node, job.turn_seq, outcome);
        let state = rt.lock();
        assert_eq!(state.requests[&request].open, status.is_none());
        assert_eq!(state.nodes[&node].quota_retry_at_ms.is_some(), status.is_none());
    }
}

#[test]
fn claude_allowed_status_clears_an_earlier_rejection() {
    use super::health::FailureKind;
    for status in ["allowed", "allowed_warning"] {
        let (rt, node) = fixture();
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt);
        let outcome = stream(
            &rt,
            &job,
            &[
                rejected(crate::quota::now_secs() + 4 * 86_400),
                json!({"type":"rate_limit_event","rate_limit_info":{"status":status}}),
                json!({"type":"result","is_error":true,"result":"Prompt is too long"}),
            ],
        );
        rt.finish_turn(node, job.turn_seq, outcome);
        let state = rt.lock();
        assert_eq!(state.nodes[&node].failure_kind, Some(FailureKind::Other), "{status}");
        assert!(state.nodes[&node].quota_retry_at_ms.is_none());
        assert!(!state.requests[&request].open);
    }
}

#[test]
fn claude_overage_rejection_does_not_signal_a_quota_failure() {
    use super::health::FailureKind;
    let (rt, node) = fixture();
    let request = rt.user_message(node, "task".into()).unwrap().request_id;
    let job = start(&rt);
    let mut event = rejected(crate::quota::now_secs() + 4 * 86_400);
    event["rate_limit_info"]["isUsingOverage"] = json!(true);
    let outcome = stream(&rt, &job, &[event, json!({"type":"result","is_error":true,"result":"Prompt is too long"})]);
    rt.finish_turn(node, job.turn_seq, outcome);
    let state = rt.lock();
    assert_eq!(state.nodes[&node].failure_kind, Some(FailureKind::Other));
    assert!(state.nodes[&node].quota_retry_at_ms.is_none());
    assert!(!state.requests[&request].open);
}

#[test]
fn claude_refusal_from_successful_turn_or_another_agent_does_not_leak() {
    let (rt, a) = fixture();
    let mut graph = rt.lock().graph.clone();
    let b = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    rt.sync_graph(&graph);
    let request = rt.user_message(a, "successful task".into()).unwrap().request_id;
    let job = start(&rt);
    let outcome = stream(
        &rt,
        &job,
        &[rejected(crate::quota::now_secs() + 900), json!({"type":"result","result":"finished","is_error":false})],
    );
    rt.finish_turn(a, job.turn_seq, outcome);
    assert_eq!(rt.lock().requests[&request].reply.as_deref(), Some("finished"));
    assert!(rt.lock().nodes[&a].quota_retry_at_ms.is_none());
    for node in [b, a] {
        let request = rt.user_message(node, "unrelated task".into()).unwrap().request_id;
        let job = start(&rt);
        let outcome = stream(&rt, &job, &[json!({"type":"result","result":"unknown failure","is_error":true})]);
        assert!(outcome.claude_rejection.is_none());
        rt.finish_turn(node, job.turn_seq, outcome);
        let state = rt.lock();
        assert!(!state.requests[&request].open);
        assert!(state.nodes[&node].quota_retry_at_ms.is_none());
    }
}

#[test]
fn claude_result_api_quota_codes_are_exact_and_only_apply_to_errors() {
    for (field, value, wait) in [
        ("api_error_status", json!(429), true),
        ("api_error_type", json!("rate_limit_error"), true),
        ("error", json!({"type":"rate_limit_error"}), true),
        ("api_error_status", json!(403), false),
        ("api_error_status", json!("429"), false),
        ("api_error_type", json!("rate_limit_error_extra"), false),
        ("api_error_type", json!("overloaded_error"), false),
    ] {
        let (rt, node) = fixture();
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt);
        let mut result = json!({"type":"result","is_error":true,"result":"unknown failure"});
        result[field] = value;
        let outcome = stream(&rt, &job, &[result]);
        rt.finish_turn(node, job.turn_seq, outcome);
        assert_eq!(rt.lock().requests[&request].open, wait, "{field}");
    }
    for text in ["You've hit your monthly spend limit", "You're out of usage credits"] {
        let (rt, node) = fixture();
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt);
        let outcome =
            stream(&rt, &job, &[json!({"type":"result","is_error":true,"result":text,"api_error_status":429})]);
        rt.finish_turn(node, job.turn_seq, outcome);
        assert!(!rt.lock().requests[&request].open);
    }
}

#[test]
fn claude_delegated_request_stays_open_until_quota_retry_succeeds() {
    let (rt, node) = fixture();
    let mut graph = rt.lock().graph.clone();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    rt.sync_graph(&graph);
    let (root, child) = {
        let mut state = rt.lock();
        let root = state.new_request(super::Party::User, caller, "parent task".into(), None);
        state.nodes.get_mut(&caller).unwrap().inbox.clear();
        state.requests.get_mut(&root).unwrap().started_ms = Some(1);
        let child = state.new_request(super::Party::Node(caller), node, "child task".into(), Some(root));
        (root, child)
    };
    let job = start(&rt);
    let outcome = stream(
        &rt,
        &job,
        &[rejected(crate::quota::now_secs() + 600), json!({"type":"result","is_error":true,"result":FIVE_HOUR})],
    );
    rt.finish_turn(node, job.turn_seq, outcome);
    {
        let state = rt.lock();
        assert!(state.requests[&child].open);
        assert_eq!(state.requests[&root].pending, 1);
        assert!(state.nodes[&caller].inbox.is_empty());
        assert!(state.requests[&child].reply.is_none());
    }
    rt.retry_quota_now(node);
    let job = start(&rt);
    let outcome = stream(&rt, &job, &[json!({"type":"result","result":"answer","is_error":false})]);
    rt.finish_turn(node, job.turn_seq, outcome);
    let state = rt.lock();
    assert_eq!(state.requests[&root].pending, 0);
    assert_eq!(state.requests[&child].reply.as_deref(), Some("answer"));
    assert!(!state.nodes[&caller].inbox[0].has_error());
}

#[test]
fn claude_quota_wait_survives_restart_and_stop_and_retry_now_keep_their_meaning() {
    for stop in [false, true] {
        let (rt, node) = fixture();
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt);
        let outcome = stream(
            &rt,
            &job,
            &[rejected(crate::quota::now_secs() + 1200), json!({"type":"result","is_error":true,"result":FIVE_HOUR})],
        );
        rt.finish_turn(node, job.turn_seq, outcome);
        let graph = rt.lock().graph.clone();
        let saved = rt.snapshot(&graph);
        let again = AgentRuntime::inert();
        again.resume_project(&serde_json::from_value(serde_json::to_value(saved).unwrap()).unwrap(), false);
        assert!(again.is_paused());
        assert!(again.lock().requests[&request].open);
        assert!(again.lock().nodes[&node].quota_retry_at_ms.is_some());
        if stop {
            again.stop_node(node);
            assert!(!again.lock().requests[&request].open);
            assert!(again.lock().nodes[&node].quota_retry_at_ms.is_none());
        } else {
            again.continue_paused();
            again.retry_quota_now(node);
            let job = start(&again);
            assert_eq!(again.lock().nodes[&node].active, Some(request));
            let outcome = stream(&again, &job, &[json!({"type":"result","result":"resumed answer","is_error":false})]);
            again.finish_turn(node, job.turn_seq, outcome);
            assert_eq!(again.lock().requests[&request].reply.as_deref(), Some("resumed answer"));
        }
    }
}
