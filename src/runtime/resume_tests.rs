use std::process::{Command, Stdio};

use chrono::TimeZone;
use serde_json::{Value, json};

use super::health::FailureKind;
use super::scheduler::{TurnJob, finish_turn_locked_at};
use super::{AgentRuntime, LogKind, Party, Status, new_token};
use crate::model::{Graph, Runtime};

pub(super) fn local(month: u32, day: u32, hour: u32, min: u32, sec: u32) -> i64 {
    chrono::Local.with_ymd_and_hms(2026, month, day, hour, min, sec).earliest().unwrap().timestamp()
}

pub(super) fn fixture(runtime: Runtime) -> (AgentRuntime, u64) {
    let mut graph = Graph::default();
    let node = graph.add_agent(runtime, 0., 0.);
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    (rt, node)
}

pub(super) fn stream(rt: &AgentRuntime, job: &TurnJob, events: &[Value], now: i64) {
    let path = std::env::temp_dir().join(format!("wovi-resume-{}.jsonl", new_token()));
    std::fs::write(&path, events.iter().map(|event| format!("{event}\n")).collect::<String>()).unwrap();
    #[cfg(unix)]
    let mut command = {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "cat \"$1\"", "fake-cli"]);
        cmd
    };
    #[cfg(windows)]
    let mut command = {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "type"]);
        cmd
    };
    command.arg(&path).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    super::scheduler::configure_no_window(&mut command);
    super::proc::tree_command(&mut command);
    let out = rt.drive_cli(job.node.id, job.turn_seq, job.node.runtime, command.spawn().unwrap(), job.prompt.clone());
    let first = rt.lock().nodes[&job.node.id].log_next_seq();
    assert!(finish_turn_locked_at(&mut rt.lock(), job.node.id, job.turn_seq, out, now));
    for entry in rt.lock().nodes.get_mut(&job.node.id).unwrap().log.iter_mut().filter(|entry| entry.seq >= first) {
        entry.ms = (now * 1000) as u64;
    }
    std::fs::remove_file(path).unwrap();
}

pub(super) fn failure(runtime: Runtime, text: &str) -> Value {
    match runtime {
        Runtime::ClaudeCli => {
            json!({"type":"result","is_error":true,"result":text,"total_cost_usd":0,"usage":{"input_tokens":0,"output_tokens":0}})
        }
        _ => json!({"type":"turn.failed","error":{"message":text}}),
    }
}

pub(super) fn success(runtime: Runtime) -> Vec<Value> {
    match runtime {
        Runtime::ClaudeCli => vec![json!({"type":"result","is_error":false,"result":"finished"})],
        _ => vec![
            json!({"type":"item.completed","item":{"type":"agent_message","text":"finished"}}),
            json!({"type":"turn.completed"}),
        ],
    }
}

pub(super) fn start(rt: &AgentRuntime, now: i64) -> TurnJob {
    let mut jobs = rt.collect_tick_at(now);
    assert_eq!(jobs.len(), 1);
    jobs.remove(0)
}

#[test]
fn codex_repeated_reset_at_2059_retries_after_two_minutes_and_finishes() {
    repeated_reset(Runtime::CodexCli, "You've hit your usage limit. try again at 8:59 PM.");
}

#[test]
fn claude_repeated_reset_at_2059_retries_after_two_minutes_and_finishes() {
    repeated_reset(Runtime::ClaudeCli, "You've hit your usage limit · resets 8:59pm");
}

fn repeated_reset(runtime: Runtime, text: &str) {
    let (rt, node) = fixture(runtime);
    let request = rt.user_message(node, "task".into()).unwrap().request_id;
    let before = local(12, 15, 19, 17, 27);
    let wake = local(12, 15, 20, 59, 15);
    let rejected = local(12, 15, 20, 59, 19);
    stream(&rt, &start(&rt, before), &[failure(runtime, text)], before);
    assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some(wake * 1000));
    assert!(rt.collect_tick_at(wake - 1).is_empty());
    let job = start(&rt, wake);
    stream(&rt, &job, &[failure(runtime, text)], rejected);
    assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((rejected + 120) * 1000));
    assert!(rt.lock().requests[&request].open);
    assert!(
        rt.lock().nodes[&node]
            .log
            .iter()
            .rev()
            .find(|entry| entry.text.starts_with('⏳'))
            .unwrap()
            .text
            .contains("2분")
    );
    assert!(rt.collect_tick_at(rejected + 119).is_empty());
    let job = start(&rt, rejected + 120);
    assert_eq!(rt.lock().nodes[&node].active, Some(request));
    stream(&rt, &job, &success(runtime), rejected + 121);
    assert_eq!(rt.lock().requests[&request].reply.as_deref(), Some("finished"));
}

#[test]
fn repeated_clock_rejections_keep_using_progressive_backoff_beyond_one_hour() {
    for runtime in [Runtime::ClaudeCli, Runtime::CodexCli] {
        for text in ["usage limit · resets 8:59pm", "usage limit · resets Dec 15, 2026 at 8:59pm"] {
            let (rt, node) = fixture(runtime);
            let request = rt.user_message(node, "task".into()).unwrap().request_id;
            let mut now = local(12, 15, 20, 59, 19);
            for delay in [120, 300, 900, 1800, 1800, 1800] {
                let job = start(&rt, now);
                stream(&rt, &job, &[failure(runtime, text)], now);
                assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((now + delay) * 1000));
                assert!(rt.lock().requests[&request].open);
                now += delay;
            }
            let job = start(&rt, now);
            stream(&rt, &job, &success(runtime), now);
            assert_eq!(rt.lock().requests[&request].reply.as_deref(), Some("finished"));
        }
    }
}

#[test]
fn newly_reported_reset_times_end_an_existing_backoff_sequence() {
    for (runtime, signal) in [(Runtime::ClaudeCli, false), (Runtime::CodexCli, false), (Runtime::ClaudeCli, true)] {
        let (rt, node) = fixture(runtime);
        let now = local(12, 15, 20, 59, 19);
        rt.user_message(node, "task".into()).unwrap();
        let job = start(&rt, now);
        let old = "usage limit · resets 8:59pm";
        stream(&rt, &job, &[failure(runtime, old)], now);
        let job = start(&rt, now + 120);
        let mut events = Vec::new();
        if signal {
            events.push(json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":now+1800}}));
        }
        events.push(failure(runtime, if signal { old } else { "usage limit · resets 11pm" }));
        stream(&rt, &job, &events, now + 120);
        let wake = if signal { now + 1800 + 15 } else { local(12, 15, 23, 0, 0) + 15 };
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some(wake * 1000));
        assert_eq!(rt.lock().nodes[&node].quota_retries, 0);
    }
}

#[test]
fn user_messages_wake_quota_waits_and_preserve_request_order_after_another_limit() {
    for runtime in [Runtime::ClaudeCli, Runtime::CodexCli] {
        let (rt, node) = fixture(runtime);
        let now = local(12, 15, 19, 17, 27);
        let original = rt.user_message(node, "original".into()).unwrap().request_id;
        let job = start(&rt, now);
        stream(&rt, &job, &[failure(runtime, "usage limit · try again in 2 hours")], now);
        assert_eq!(rt.lock().nodes[&node].status, Status::Error);
        if runtime == Runtime::CodexCli {
            rt.lock().nodes.get_mut(&node).unwrap().quota_retry_at_ms = None;
        }
        assert!(rt.collect_tick_at(now + 1).is_empty());
        let next = rt.user_message(node, "new message".into()).unwrap();
        assert!(next.queued);
        assert!(rt.lock().nodes[&node].quota_retry_at_ms.is_none());
        assert!(rt.lock().nodes[&node].retry.is_none());
        let job = start(&rt, now + 1);
        assert_eq!(rt.lock().nodes[&node].active, Some(original));
        stream(&rt, &job, &[failure(runtime, "usage limit · try again in 3 hours")], now + 2);
        let wake = now + 2 + 3 * 3600 + 15;
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some(wake * 1000));
        assert!(rt.lock().requests[&original].open);
        assert!(rt.lock().requests[&next.request_id].open);
        assert_eq!(rt.lock().requests.len(), 2, "no failed request should be duplicated");
        assert!(rt.collect_tick_at(wake - 1).is_empty());
        let job = start(&rt, wake);
        assert_eq!(rt.lock().nodes[&node].active, Some(original));
        stream(&rt, &job, &success(runtime), wake);
        let job = start(&rt, wake + 1);
        assert_eq!(rt.lock().nodes[&node].active, Some(next.request_id));
        stream(&rt, &job, &success(runtime), wake + 1);
        assert!(
            rt.lock().nodes[&node]
                .log
                .iter()
                .any(|entry| entry.kind == LogKind::System && entry.text.starts_with('⏳'))
        );
    }
}

#[test]
fn tool_requests_do_not_wake_quota_waits() {
    let (rt, node) = fixture(Runtime::ClaudeCli);
    let mut graph = rt.lock().graph.clone();
    let peer = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.add_edge(peer, node).unwrap();
    let name = graph.node(node).unwrap().name.clone();
    rt.sync_graph(&graph);
    let now = local(12, 15, 19, 17, 27);
    let original = rt.user_message(node, "original".into()).unwrap().request_id;
    let job = start(&rt, now);
    stream(&rt, &job, &[failure(Runtime::ClaudeCli, "usage limit · try again in 2 hours")], now);
    let wake = rt.lock().nodes[&node].quota_retry_at_ms;
    let sent = rt.tool_send(peer, &name, "another request").unwrap()["request_id"].as_u64().unwrap();
    assert_eq!(rt.lock().requests[&sent].from, Party::Node(peer));
    assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, wake);
    assert!(rt.lock().requests[&original].open);
    assert!(rt.collect_tick_at(now + 1).is_empty());
}

#[test]
fn user_messages_do_not_skip_network_retry_or_change_ordinary_nodes() {
    let (rt, node) = fixture(Runtime::ClaudeCli);
    let now = local(12, 15, 19, 17, 27);
    let original = rt.user_message(node, "original".into()).unwrap().request_id;
    let job = start(&rt, now);
    stream(&rt, &job, &[failure(Runtime::ClaudeCli, "connection reset by peer")], now);
    let retry = rt.lock().nodes[&node].retry;
    assert_eq!(retry.unwrap().kind, FailureKind::Network);
    let next = rt.user_message(node, "new message".into()).unwrap().request_id;
    assert_eq!(rt.lock().nodes[&node].retry, retry);
    assert!(rt.collect_tick_at(now).is_empty());
    assert!(rt.lock().requests[&original].open && rt.lock().requests[&next].open);
    let (ordinary, node) = fixture(Runtime::ClaudeCli);
    let request = ordinary.user_message(node, "ordinary task".into()).unwrap().request_id;
    assert!(ordinary.lock().nodes[&node].retry.is_none());
    let job = start(&ordinary, now);
    stream(&ordinary, &job, &success(Runtime::ClaudeCli), now);
    assert_eq!(ordinary.lock().requests[&request].reply.as_deref(), Some("finished"));
}

#[test]
fn user_message_wakes_legacy_quota_markers_without_retrying_a_closed_request() {
    let (rt, node) = fixture(Runtime::ClaudeCli);
    let now = local(12, 15, 19, 17, 27);
    let failed = rt.user_message(node, "failed request".into()).unwrap().request_id;
    let job = start(&rt, now);
    stream(&rt, &job, &[failure(Runtime::ClaudeCli, "permanent failure")], now);
    rt.lock().nodes.get_mut(&node).unwrap().quota_retry_at_ms = Some((now + 86400) * 1000);
    let next = rt.user_message(node, "new request".into()).unwrap().request_id;
    let job = start(&rt, now);
    assert_eq!(rt.lock().nodes[&node].active, Some(next));
    assert_eq!(rt.lock().requests.len(), 2);
    assert!(!rt.lock().requests[&failed].open);
    stream(&rt, &job, &success(Runtime::ClaudeCli), now);
}

#[test]
fn overage_rejection_clears_an_earlier_rejection_before_an_unrelated_failure() {
    let (rt, node) = fixture(Runtime::ClaudeCli);
    let now = local(12, 15, 19, 17, 27);
    let request = rt.user_message(node, "task".into()).unwrap().request_id;
    let job = start(&rt, now);
    stream(
        &rt,
        &job,
        &[
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":now+4*86400}}),
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","isUsingOverage":true}}),
            failure(Runtime::ClaudeCli, "Prompt is too long"),
        ],
        now,
    );
    assert_eq!(rt.lock().nodes[&node].failure_kind, Some(FailureKind::Other));
    assert!(rt.lock().nodes[&node].quota_retry_at_ms.is_none());
    assert!(!rt.lock().requests[&request].open);
}

pub(super) fn restarted(rt: &AgentRuntime) -> AgentRuntime {
    let graph = rt.lock().graph.clone();
    let saved = serde_json::to_vec(&rt.snapshot(&graph)).unwrap();
    let again = AgentRuntime::inert();
    again.resume_project(&serde_json::from_slice(&saved).unwrap(), true);
    again
}

#[test]
fn quota_clock_history_survives_a_restart_and_starts_over_after_success() {
    for runtime in [Runtime::ClaudeCli, Runtime::CodexCli] {
        let (rt, node) = fixture(runtime);
        let first = local(12, 15, 20, 59, 19);
        let text = "usage limit · resets 8:59pm";
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt, first);
        stream(&rt, &job, &[failure(runtime, text)], first);
        let again = restarted(&rt);
        let later = local(12, 15, 22, 10, 19);
        let job = start(&again, later);
        stream(&again, &job, &[failure(runtime, text)], later);
        assert_eq!(again.lock().nodes[&node].quota_retry_at_ms, Some((later + 300) * 1000));
        assert!(again.lock().requests[&request].open);
        let job = start(&again, later + 300);
        stream(&again, &job, &success(runtime), later + 301);
        if runtime == Runtime::ClaudeCli {
            again.user_message(node, "new quota event".into()).unwrap();
            let job = start(&again, later + 302);
            stream(&again, &job, &[failure(runtime, text)], later + 302);
            assert_eq!(again.lock().nodes[&node].quota_retry_at_ms, Some((local(12, 16, 20, 59, 0) + 15) * 1000));
        }
    }
}

#[test]
fn quota_clock_history_survives_an_intervening_network_failure() {
    for runtime in [Runtime::ClaudeCli, Runtime::CodexCli] {
        let (rt, node) = fixture(runtime);
        let first = local(12, 15, 20, 59, 19);
        let text = "usage limit · resets 8:59pm";
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt, first);
        stream(&rt, &job, &[failure(runtime, text)], first);
        let job = start(&rt, first + 120);
        stream(&rt, &job, &[failure(runtime, "connection reset by peer")], first + 120);
        let later = local(12, 15, 22, 10, 19);
        let job = start(&rt, later);
        stream(&rt, &job, &[failure(runtime, text)], later);
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((later + 300) * 1000));
        assert!(rt.lock().requests[&request].open);
        let job = start(&rt, later + 300);
        stream(&rt, &job, &[failure(runtime, "usage limit · resets 11pm")], later + 300);
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((local(12, 15, 23, 0, 0) + 15) * 1000));
    }
}

#[test]
fn weekly_clock_limits_use_tomorrow_after_the_recent_hour() {
    for label in ["weekly limit", "Opus limit", "Sonnet limit", "주간 한도"] {
        let (rt, node) = fixture(Runtime::ClaudeCli);
        let first = local(12, 15, 20, 30, 0);
        let text = format!("{label} · resets 8pm");
        let request = rt.user_message(node, "task".into()).unwrap().request_id;
        let job = start(&rt, first);
        stream(&rt, &job, &[failure(Runtime::ClaudeCli, &text)], first);
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((first + 120) * 1000));
        let later = local(12, 15, 21, 1, 0);
        let job = start(&rt, later);
        stream(&rt, &job, &[failure(Runtime::ClaudeCli, &text)], later);
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((local(12, 16, 20, 0, 0) + 15) * 1000));
        assert!(rt.lock().requests[&request].open);
    }
}

#[test]
fn todays_near_future_reset_is_not_restored_from_yesterdays_unfinished_incident() {
    for runtime in [Runtime::ClaudeCli, Runtime::CodexCli] {
        let (rt, node) = fixture(runtime);
        let text = "usage limit · resets 8pm";
        let first = local(12, 15, 20, 1, 0);
        rt.user_message(node, "task".into()).unwrap();
        let job = start(&rt, first);
        stream(&rt, &job, &[failure(runtime, text)], first);
        let today = local(12, 16, 18, 0, 0);
        let job = start(&rt, today);
        stream(&rt, &job, &[failure(runtime, text)], today);
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((local(12, 16, 20, 0, 0) + 15) * 1000));
    }
}

#[test]
fn a_restored_reset_still_in_the_future_uses_the_reported_time() {
    let (rt, node) = fixture(Runtime::ClaudeCli);
    let first = local(12, 15, 9, 0, 0);
    let text = "usage limit · resets 8pm";
    rt.user_message(node, "task".into()).unwrap();
    let job = start(&rt, first);
    stream(&rt, &job, &[failure(Runtime::ClaudeCli, text)], first);
    rt.user_message(node, "try once".into()).unwrap();
    let job = start(&rt, first + 3600);
    stream(&rt, &job, &[failure(Runtime::ClaudeCli, text)], first + 3600);
    assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((local(12, 15, 20, 0, 0) + 15) * 1000));
}

#[test]
fn codex_dated_reset_ignores_five_hour_cache_in_the_turn_pipeline() {
    let (rt, node) = fixture(Runtime::CodexCli);
    let now = local(12, 15, 9, 0, 0);
    let quota = crate::quota::AccountQuota {
        windows: vec![crate::quota::LimitWindow {
            label: crate::quota::window_label(300),
            used_percent: 100.,
            resets_at: Some(now + 3600),
            minutes: None,
        }],
        ..Default::default()
    };
    rt.user_message(node, "task".into()).unwrap();
    let job = start(&rt, now);
    crate::quota::with_test_codex_quota(quota, || {
        stream(&rt, &job, &[failure(Runtime::CodexCli, "usage limit · Try again at Dec 18th, 2026 8:59 PM.")], now)
    });
    assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((local(12, 18, 20, 59, 0) + 15) * 1000));
}

#[test]
fn codex_unexhausted_windows_use_backoff_in_the_turn_pipeline() {
    for (short, weekly, delay) in [(None, 50., 120), (None, 99., 96 * 3600 + 15), (Some(99.), 50., 3600 + 15)] {
        let (rt, node) = fixture(Runtime::CodexCli);
        let now = local(12, 15, 9, 0, 0);
        let mut windows = vec![crate::quota::LimitWindow {
            label: crate::quota::window_label(10080),
            used_percent: weekly,
            resets_at: Some(now + 96 * 3600),
            minutes: None,
        }];
        if let Some(percent) = short {
            windows.push(crate::quota::LimitWindow {
                label: crate::quota::window_label(300),
                used_percent: percent,
                resets_at: Some(now + 3600),
                minutes: None,
            });
        }
        rt.user_message(node, "task".into()).unwrap();
        let job = start(&rt, now);
        crate::quota::with_test_codex_quota(crate::quota::AccountQuota { windows, ..Default::default() }, || {
            stream(&rt, &job, &[failure(Runtime::CodexCli, "usage limit")], now)
        });
        assert_eq!(rt.lock().nodes[&node].quota_retry_at_ms, Some((now + delay) * 1000));
    }
}
