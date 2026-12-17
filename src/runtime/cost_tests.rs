use std::collections::HashSet;

use super::{AgentRuntime, LogKind};
use super::{Request, Usage, subtree_cost_gaps};
use crate::model::{Graph, Project, Runtime};
use serde_json::{Value, json};

fn usage_request(id: u64, parent: Option<u64>, has_usage: bool, has_cost: bool) -> Request {
    Request { id, parent, usage: Usage { has_usage, has_cost, ..Default::default() }, ..Default::default() }
}

#[test]
fn subtree_cost_gaps_all_costs_known() {
    let requests = [usage_request(1, None, true, true), usage_request(2, Some(1), true, true)];
    assert!(subtree_cost_gaps(&requests).is_empty());
}

#[test]
fn subtree_cost_gaps_some_costs_unknown() {
    let requests = [
        usage_request(1, None, true, true),
        usage_request(2, Some(1), true, true),
        usage_request(3, Some(2), true, false),
        usage_request(4, Some(1), true, true),
    ];
    assert_eq!(subtree_cost_gaps(&requests), HashSet::from([1, 2, 3]));
}

#[test]
fn subtree_cost_gaps_all_costs_unknown() {
    let requests = [usage_request(1, None, true, false), usage_request(2, Some(1), true, false)];
    assert_eq!(subtree_cost_gaps(&requests), HashSet::from([1, 2]));
}

#[test]
fn subtree_cost_gaps_without_descendants_or_usage() {
    let requests = [usage_request(1, None, true, false), usage_request(2, None, false, false)];
    assert_eq!(subtree_cost_gaps(&requests), HashSet::from([1]));
    assert!(subtree_cost_gaps(&[]).is_empty());
}

#[test]
fn subtree_cost_gaps_parent_cycles_are_counted_once() {
    let requests = [
        usage_request(1, Some(2), true, false),
        usage_request(2, Some(1), true, true),
        usage_request(3, Some(3), true, false),
        usage_request(4, Some(99), true, false),
    ];
    assert_eq!(subtree_cost_gaps(&requests), HashSet::from([1, 2, 3, 4]));
}

fn fixture() -> (AgentRuntime, u64) {
    let mut graph = Graph::default();
    let node = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    (rt, node)
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "cost {actual} must equal {expected}");
}

fn turn(rt: &AgentRuntime, node: u64, session: &str, cumulative: f64, tokens: bool) -> u64 {
    let request = rt.user_message(node, "cost task".into()).unwrap().request_id;
    let mut jobs = rt.collect_tick();
    assert_eq!(jobs.len(), 1);
    let job = jobs.remove(0);
    let result = result(session, cumulative, tokens);
    let out =
        super::limit_tests::stream(rt, &job, &[json!({"type":"system","subtype":"init","session_id":session}), result]);
    rt.finish_turn(node, job.turn_seq, out);
    request
}

fn result(session: &str, cumulative: f64, tokens: bool) -> Value {
    let usage = if tokens {
        json!({"input_tokens":10,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"output_tokens":4})
    } else {
        json!({"input_tokens":0,"output_tokens":0})
    };
    json!({"type":"result","session_id":session,"is_error":false,"result":"done","total_cost_usd":cumulative,"usage":usage})
}

fn restarted(rt: &AgentRuntime) -> AgentRuntime {
    let graph = rt.lock().graph.clone();
    let saved = serde_json::to_vec(&rt.snapshot(&graph)).unwrap();
    let project: Project = serde_json::from_slice(&saved).unwrap();
    let again = AgentRuntime::inert();
    again.resume_project(&project, true);
    again
}

#[test]
fn claude_costs_use_session_deltas_through_the_cli_and_restart() {
    for restart in [false, true] {
        let (mut rt, node) = fixture();
        let mut expected_total = 0.;
        let mut expected_input = 0;
        let mut expected_output = 0;
        let mut previous = 0.;
        for (index, cumulative) in
            [3.8348, 3.9027, 4.8369, 3.9027, 4.2581, 6.4439, 6.9999, 6.9999, 6.9999, 6.9999, 6.9999]
                .into_iter()
                .enumerate()
        {
            let tokens = index != 3 && index < 7;
            let delta = f64::max(cumulative - previous, 0.);
            expected_total += delta;
            expected_input += if tokens { 15 } else { 0 };
            expected_output += if tokens { 4 } else { 0 };
            let request = turn(&rt, node, "same-session", cumulative, tokens);
            let state = rt.lock();
            close(state.requests[&request].usage.cost_usd, delta);
            assert!(state.requests[&request].usage.has_cost);
            assert_eq!(state.requests[&request].usage.input_tokens, if tokens { 15 } else { 0 });
            assert_eq!(state.requests[&request].usage.output_tokens, if tokens { 4 } else { 0 });
            close(state.nodes[&node].usage.cost_usd, expected_total);
            close(state.total_usage.cost_usd, expected_total);
            assert_eq!(state.total_usage.input_tokens, expected_input);
            assert_eq!(state.total_usage.output_tokens, expected_output);
            let summary = state.nodes[&node].log.iter().rev().find(|e| e.usage.is_some()).unwrap();
            close(summary.usage.unwrap().cost_usd, delta);
            assert_eq!(summary.text, format!("턴 종료 · 비용 ${delta:.4}"));
            drop(state);
            previous = cumulative;
            if restart && index == 3 {
                rt = restarted(&rt);
            }
        }
    }
}

#[test]
fn claude_cost_drop_with_tokens_is_unknown_and_rebases() {
    let (rt, node) = fixture();
    turn(&rt, node, "session", 5., true);
    let request = turn(&rt, node, "session", 4., true);
    {
        let state = rt.lock();
        assert!(!state.requests[&request].usage.has_cost);
        close(state.requests[&request].usage.cost_usd, 0.);
        close(state.total_usage.cost_usd, 5.);
        let summary = state.nodes[&node].log.iter().rev().find(|e| e.usage.is_some()).unwrap();
        assert_eq!(summary.kind, LogKind::System);
        assert!(!summary.usage.unwrap().has_cost);
        assert!(!summary.text.contains('$'));
    }
    let again = restarted(&rt);
    let request = turn(&again, node, "session", 4.25, true);
    close(again.lock().requests[&request].usage.cost_usd, 0.25);
    close(again.lock().total_usage.cost_usd, 5.25);
}

#[test]
fn claude_legacy_sessions_never_charge_unmeasured_history() {
    for logs in [false, true] {
        for tokens in [false, true] {
            let (rt, node) = fixture();
            turn(&rt, node, "old-session", 2., true);
            let graph = rt.lock().graph.clone();
            let mut saved = serde_json::to_value(rt.snapshot(&graph)).unwrap();
            saved.as_object_mut().unwrap().remove("claude_cost");
            if !logs {
                saved.as_object_mut().unwrap().remove("logs");
            }
            let project: Project = serde_json::from_value(saved).unwrap();
            let again = AgentRuntime::inert();
            again.resume_project(&project, true);
            let request = turn(&again, node, "old-session", 100., tokens);
            close(again.lock().total_usage.cost_usd, 2.);
            assert_eq!(again.lock().requests[&request].usage.has_cost, !tokens);
            let again = restarted(&again);
            let request = turn(&again, node, "old-session", 100.25, true);
            close(again.lock().requests[&request].usage.cost_usd, 0.25);
            close(again.lock().total_usage.cost_usd, 2.25);
        }
    }
}

#[test]
fn claude_cost_baseline_is_optional_and_older_project_readers_ignore_it() {
    #[derive(serde::Deserialize)]
    struct LegacyProject {
        graph: Graph,
        total_usage: Usage,
        usage: std::collections::HashMap<u64, Usage>,
    }
    assert!(serde_json::to_value(Project::default()).unwrap().get("claude_cost").is_none());
    let (rt, node) = fixture();
    turn(&rt, node, "saved-session", 0.5, true);
    let graph = rt.lock().graph.clone();
    let saved = serde_json::to_value(rt.snapshot(&graph)).unwrap();
    assert_eq!(saved["claude_cost"][node.to_string()]["session_id"], "saved-session");
    close(saved["claude_cost"][node.to_string()]["total_cost_usd"].as_f64().unwrap(), 0.5);
    let old: LegacyProject = serde_json::from_value(saved).unwrap();
    assert_eq!(old.graph.nodes.len(), 1);
    close(old.total_usage.cost_usd, 0.5);
    close(old.usage[&node].cost_usd, 0.5);
}

#[test]
fn claude_cost_budget_uses_actual_spend_and_blocks_only_after_it_is_reached() {
    let (rt, node) = fixture();
    rt.lock().graph.limits.max_cost_usd = 1.2;
    turn(&rt, node, "budget-session", 0.7, true);
    turn(&rt, node, "budget-session", 1.1, true);
    turn(&rt, node, "budget-session", 1.3, true);
    close(rt.lock().total_usage.cost_usd, 1.3);
    let request = rt.user_message(node, "over budget".into()).unwrap().request_id;
    assert!(rt.collect_tick().is_empty());
    assert!(!rt.lock().requests[&request].open);
    assert_eq!(rt.lock().total_usage.input_tokens, 45);
}

#[test]
fn claude_new_sessions_and_session_resets_start_from_zero() {
    let (rt, node) = fixture();
    turn(&rt, node, "first", 1., true);
    turn(&rt, node, "first", 1.5, true);
    let request = turn(&rt, node, "new", 0.2, true);
    close(rt.lock().requests[&request].usage.cost_usd, 0.2);
    close(rt.lock().total_usage.cost_usd, 1.7);
    for all in [false, true] {
        if all {
            rt.reset_all_sessions();
        } else {
            rt.reset_session(node);
        }
        let request = turn(&rt, node, "new", 0.3, true);
        close(rt.lock().requests[&request].usage.cost_usd, 0.3);
    }
    let mut graph = rt.lock().graph.clone();
    graph.node_mut(node).unwrap().runtime = Runtime::CodexCli;
    rt.sync_graph(&graph);
    graph.node_mut(node).unwrap().runtime = Runtime::ClaudeCli;
    graph.node_mut(node).unwrap().model = "fable".into();
    rt.sync_graph(&graph);
    let request = turn(&rt, node, "after-runtime-and-model-change", 0.1, true);
    close(rt.lock().requests[&request].usage.cost_usd, 0.1);
}

#[test]
fn claude_every_result_of_a_run_is_accounted_once_and_usage_reset_keeps_the_baseline() {
    // A run can answer more than once (a background task's notification taken up by the model,
    // then the prompt): each result's cost counts once, from the session's running total.
    let (rt, node) = fixture();
    rt.user_message(node, "first result".into()).unwrap();
    let job = rt.collect_tick().remove(0);
    let out = super::limit_tests::stream(&rt, &job, &[result("session", 0.5, true), result("session", 50., true)]);
    rt.finish_turn(node, job.turn_seq, out);
    close(rt.lock().total_usage.cost_usd, 50.);
    assert_eq!(rt.lock().total_usage.input_tokens, 30);
    rt.reset_usage();
    let request = turn(&rt, node, "session", 50.2, true);
    close(rt.lock().requests[&request].usage.cost_usd, 0.2);
    close(rt.lock().total_usage.cost_usd, 0.2);
}

#[test]
fn claude_autosave_without_logs_preserves_the_cost_baseline() {
    let (rt, node) = fixture();
    turn(&rt, node, "session", 0.5, true);
    let project = rt.take_save().project;
    assert!(project.logs.is_empty());
    let project: Project = serde_json::from_slice(&serde_json::to_vec(&project).unwrap()).unwrap();
    let again = AgentRuntime::inert();
    again.resume_project(&project, true);
    let request = turn(&again, node, "session", 0.7, true);
    close(again.lock().requests[&request].usage.cost_usd, 0.2);
    close(again.lock().total_usage.cost_usd, 0.7);
}

#[test]
fn claude_late_result_after_a_session_reset_cannot_restore_the_baseline() {
    let (rt, node) = fixture();
    turn(&rt, node, "session", 0.5, true);
    rt.user_message(node, "late result".into()).unwrap();
    let job = rt.collect_tick().remove(0);
    rt.reset_session(node);
    let out = super::limit_tests::stream(&rt, &job, &[result("session", 0.7, true)]);
    rt.finish_turn(node, job.turn_seq, out);
    assert!(rt.lock().nodes[&node].session_id.is_none());
    assert!(rt.lock().nodes[&node].claude_cost.is_none());
    let request = turn(&rt, node, "new-session", 0.2, true);
    close(rt.lock().requests[&request].usage.cost_usd, 0.2);
}

fn turn_without_cost(rt: &AgentRuntime, node: u64, session: &str) -> u64 {
    let request = rt.user_message(node, "cost unavailable".into()).unwrap().request_id;
    let job = rt.collect_tick().remove(0);
    let mut result = result(session, 0., true);
    result.as_object_mut().unwrap().remove("total_cost_usd");
    let out = super::limit_tests::stream(rt, &job, &[result]);
    rt.finish_turn(node, job.turn_seq, out);
    request
}

#[test]
fn claude_missing_cost_keeps_the_same_session_baseline() {
    let (rt, node) = fixture();
    turn(&rt, node, "session", 1., true);
    let unknown = turn_without_cost(&rt, node, "session");
    {
        let state = rt.lock();
        assert!(!state.requests[&unknown].usage.has_cost);
        close(state.requests[&unknown].usage.cost_usd, 0.);
        close(state.nodes[&node].usage.cost_usd, 1.);
        close(state.total_usage.cost_usd, 1.);
        assert!(!state.nodes[&node].log.iter().rev().find_map(|entry| entry.usage).unwrap().has_cost);
    }
    let again = restarted(&rt);
    let request = turn(&again, node, "session", 2., true);
    close(again.lock().requests[&request].usage.cost_usd, 1.);
    close(again.lock().nodes[&node].usage.cost_usd, 2.);
    close(again.lock().total_usage.cost_usd, 2.);
}

#[test]
fn claude_missing_cost_in_a_new_session_does_not_reuse_the_old_baseline() {
    let (rt, node) = fixture();
    turn(&rt, node, "old-session", 1., true);
    let unknown = turn_without_cost(&rt, node, "new-session");
    assert!(!rt.lock().requests[&unknown].usage.has_cost);
    let again = restarted(&rt);
    let first_measured = turn(&again, node, "new-session", 2., true);
    assert!(!again.lock().requests[&first_measured].usage.has_cost);
    close(again.lock().total_usage.cost_usd, 1.);
    let request = turn(&again, node, "new-session", 2.5, true);
    close(again.lock().requests[&request].usage.cost_usd, 0.5);
    close(again.lock().total_usage.cost_usd, 1.5);
}

#[test]
fn claude_invalid_costs_preserve_the_baseline_without_charging_the_turn() {
    use super::scheduler::{Ev, TurnOutcome};
    for cumulative in [None, Some(-1.), Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
        for tokens in [false, true] {
            let (rt, node) = fixture();
            turn(&rt, node, "session", 1., true);
            let unknown = rt.user_message(node, "invalid cost".into()).unwrap().request_id;
            let job = rt.collect_tick().remove(0);
            let mut out = TurnOutcome::default();
            assert!(rt.apply_turn_events(
                node,
                job.turn_seq,
                vec![
                    Ev::ClaudeUsage {
                        session: Some("session".into()),
                        input: u64::from(tokens),
                        output: 0,
                        cumulative
                    },
                    Ev::Final("done".into()),
                ],
                &mut out,
                &mut std::time::Instant::now(),
            ));
            rt.finish_turn(node, job.turn_seq, out);
            assert!(!rt.lock().requests[&unknown].usage.has_cost);
            close(rt.lock().total_usage.cost_usd, 1.);
            let request = turn(&rt, node, "session", 2., true);
            close(rt.lock().requests[&request].usage.cost_usd, 1.);
            close(rt.lock().total_usage.cost_usd, 2.);
        }
    }
}
