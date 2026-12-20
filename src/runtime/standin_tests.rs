//! `docs/quota-routing-spec.md` 11장 2단계 자 2: which CLI may stand in, by the permissions an
//! agent has off (5.2).

use super::*;
use crate::model::{AgentNode, AgentStandin, Graph, LongBlock, Runtime};

const ALL_OK: Guards = Guards {
    store_read: GuardState::Ok,
    web_off: GuardState::Ok,
    apps_off: GuardState::Ok,
    cannot_check: false,
    net_on: true,
};

fn agent(runtime: Runtime, allow_shell: bool, allow_web: bool) -> AgentNode {
    AgentNode { runtime, allow_shell, allow_web, ..AgentNode::default() }
}

fn ready(guards: Option<Guards>) -> Readiness {
    Readiness { ready: Ready::Yes, guards }
}

/// Every (own CLI, target, shell, web) and whether the target may stand in, with Codex's checks
/// as `guards`.
fn table(guards: Option<Guards>) -> Vec<(Runtime, Runtime, bool, bool, bool)> {
    let mut out = Vec::new();
    for from in Runtime::ALL {
        for to in Runtime::ALL.into_iter().filter(|t| *t != from) {
            for (shell, web) in [(true, true), (false, true), (true, false), (false, false)] {
                let ok = check(&agent(from, shell, web), to, ready(guards), false).is_ok();
                out.push((from, to, shell, web, ok));
            }
        }
    }
    out
}

#[test]
fn codex_stands_in_only_where_its_checks_keep_what_is_off() {
    // Codex's checks unknown (`guards` missing, an unchecked or older Codex): only agents with
    // both on. Claude and Antigravity take every combination.
    for guards in [
        None,
        Some(Guards::default()),
        Some(Guards {
            store_read: GuardState::Unsupported,
            web_off: GuardState::Unsupported,
            apps_off: GuardState::Unsupported,
            cannot_check: true,
            net_on: true,
        }),
    ] {
        for (from, to, shell, web, ok) in table(guards) {
            let want = to != Runtime::CodexCli || (shell && web);
            assert_eq!(ok, want, "{from:?} → {to:?}, shell {shell}, web {web}, guards {guards:?}");
        }
    }
    // Every check Ok: every combination.
    assert!(table(Some(ALL_OK)).iter().all(|row| row.4));
    // Each check covers its own permission only.
    let only = |store, web, apps| Guards {
        store_read: store,
        web_off: web,
        apps_off: apps,
        cannot_check: false,
        net_on: true,
    };
    use GuardState::{Ok as Y, Unknown as N};
    for (guards, read_only, no_web) in [
        (only(Y, N, N), true, false),
        (only(N, Y, N), false, false),
        (only(N, N, Y), false, false),
        (only(N, Y, Y), false, true),
        (only(Y, Y, N), true, false),
    ] {
        let can =
            |shell, web| check(&agent(Runtime::ClaudeCli, shell, web), Runtime::CodexCli, ready(Some(guards)), false);
        assert_eq!(can(false, true).is_ok(), read_only, "read-only agent, {guards:?}");
        assert_eq!(can(true, false).is_ok(), no_web, "agent without the web, {guards:?}");
        assert_eq!(can(false, false).is_ok(), read_only && no_web, "both off, {guards:?}");
        assert!(can(true, true).is_ok());
    }
    // The refusal names Codex.
    let why = check(&agent(Runtime::ClaudeCli, false, true), Runtime::CodexCli, ready(None), false).unwrap_err();
    assert_eq!(why, Refusal::Guards);
    assert_eq!(
        why.line(Runtime::CodexCli),
        "Codex로 대신할 수 없어요: 이 에이전트의 꺼진 권한을 Codex가 지키지 못해요"
    );
}

#[test]
fn no_combination_gives_more_and_one_that_gives_less_is_chosen_and_said() {
    // What runs is the agent with only its CLI changed: its permissions are the same fields.
    let g = Graph::default();
    for from in Runtime::ALL {
        for to in Runtime::ALL.into_iter().filter(|t| *t != from) {
            for (shell, web, spawn) in
                [(true, true, true), (false, false, false), (true, false, true), (false, true, false)]
            {
                let node = AgentNode { allow_spawn: spawn, workdir: "/w".into(), ..agent(from, shell, web) };
                let on = standin_node(&g, &node, to);
                assert_eq!(on.runtime, to);
                assert_eq!(
                    (on.allow_shell, on.allow_web, on.allow_spawn, on.allow_edit_graph, on.workdir.as_str()),
                    (shell, web, spawn, false, "/w")
                );
                // Today every CLI gives what is on: nothing is lost.
                assert_eq!(check(&node, to, ready(Some(ALL_OK)), false), Ok(Vec::new()));
            }
        }
    }
    // A CLI that couldn't give the web would take it away, never add: it is chosen, and said.
    let node = agent(Runtime::CodexCli, true, true);
    assert_eq!(lost_with(&node, (true, false)), vec![Lost::Web]);
    assert_eq!(lost_with(&node, (false, false)), vec![Lost::Shell, Lost::Web]);
    assert!(lost_with(&agent(Runtime::CodexCli, false, false), (false, false)).is_empty());
    assert_eq!(Lost::Web.line(Runtime::Agy), "Antigravity로 대신하는 동안 웹을 쓸 수 없어요");
}

#[test]
fn install_login_block_and_the_agents_own_setting_come_first() {
    let node = agent(Runtime::CodexCli, true, true);
    let with = |ready: Ready| Readiness { ready, guards: None };
    assert_eq!(check(&node, Runtime::ClaudeCli, with(Ready::NotInstalled), false), Err(Refusal::NotInstalled));
    assert_eq!(check(&node, Runtime::ClaudeCli, with(Ready::LoginNeeded), false), Err(Refusal::LoginNeeded));
    assert_eq!(check(&node, Runtime::ClaudeCli, with(Ready::Checking), false), Err(Refusal::Checking));
    assert_eq!(check(&node, Runtime::ClaudeCli, with(Ready::Yes), true), Err(Refusal::Blocked));
    assert_eq!(check(&node, Runtime::ClaudeCli, with(Ready::Yes), false), Ok(Vec::new()));
    // Its own CLI never stands in for itself.
    assert_eq!(check(&node, Runtime::CodexCli, with(Ready::Yes), false), Err(Refusal::OptedOut));
    let never = AgentNode { standin: AgentStandin::Never, ..node.clone() };
    assert_eq!(check(&never, Runtime::ClaudeCli, with(Ready::Yes), false), Err(Refusal::OptedOut));
    let only_agy = AgentNode { standin: AgentStandin::Use(Runtime::Agy), ..node.clone() };
    assert_eq!(check(&only_agy, Runtime::ClaudeCli, with(Ready::Yes), false), Err(Refusal::OptedOut));
    assert_eq!(check(&only_agy, Runtime::Agy, with(Ready::Yes), false), Ok(Vec::new()));
    for (why, text) in [
        (Refusal::NotInstalled, "Claude로 대신할 수 없어요: 설치되지 않았어요"),
        (Refusal::LoginNeeded, "Claude로 대신할 수 없어요: 로그인이 필요해요"),
        (Refusal::Checking, "Claude로 대신할 수 없어요: 실행 환경을 점검하고 있어요"),
        (Refusal::Blocked, "Claude로 대신할 수 없어요: Claude도 한도에 걸렸어요"),
        (Refusal::OptedOut, "Claude로 대신할 수 없어요: 이 에이전트는 대신하지 않도록 설정돼 있어요"),
    ] {
        assert_eq!(why.line(Runtime::ClaudeCli), text);
    }
}

#[test]
fn candidates_follow_the_graph_then_the_others_or_only_the_agents_choice() {
    let mut g = Graph::default();
    // Defaults: Codex → Claude, Claude → Codex, Antigravity → Claude; the long-block mode asks.
    assert_eq!(g.limits.long_block, LongBlock::Ask);
    let codex = agent(Runtime::CodexCli, true, true);
    let claude = agent(Runtime::ClaudeCli, true, true);
    let agy = agent(Runtime::Agy, true, true);
    assert_eq!(candidates(&g.limits, &codex), vec![Runtime::ClaudeCli, Runtime::Agy]);
    assert_eq!(candidates(&g.limits, &claude), vec![Runtime::CodexCli, Runtime::Agy]);
    assert_eq!(candidates(&g.limits, &agy), vec![Runtime::ClaudeCli, Runtime::CodexCli]);
    g.limits.standin_for_codex = Runtime::Agy;
    assert_eq!(candidates(&g.limits, &codex), vec![Runtime::Agy, Runtime::ClaudeCli]);
    // A setting naming the CLI itself picks nothing first.
    g.limits.standin_for_codex = Runtime::CodexCli;
    assert_eq!(candidates(&g.limits, &codex), vec![Runtime::ClaudeCli, Runtime::Agy]);
    let only = AgentNode { standin: AgentStandin::Use(Runtime::Agy), ..codex.clone() };
    assert_eq!(candidates(&g.limits, &only), vec![Runtime::Agy]);
    let never = AgentNode { standin: AgentStandin::Never, ..codex.clone() };
    assert!(candidates(&g.limits, &never).is_empty());

    // `choose`: the first that passes; else why each didn't.
    let g = Graph::default();
    let all = |_| Readiness::READY;
    assert_eq!(choose(&g, &codex, all, |_| false), Ok((Runtime::ClaudeCli, Vec::new())));
    let claude_blocked = |n: &AgentNode| n.runtime == Runtime::ClaudeCli;
    assert_eq!(choose(&g, &codex, all, claude_blocked), Ok((Runtime::Agy, Vec::new())));
    let no_agy =
        |r| if r == Runtime::Agy { Readiness { ready: Ready::NotInstalled, guards: None } } else { Readiness::READY };
    assert_eq!(
        choose(&g, &codex, no_agy, claude_blocked),
        Err(vec![(Runtime::ClaudeCli, Refusal::Blocked), (Runtime::Agy, Refusal::NotInstalled)])
    );
    assert_eq!(choose(&g, &never, all, |_| false), Err(vec![(Runtime::ClaudeCli, Refusal::OptedOut)]));
}

#[test]
fn the_standin_takes_the_graphs_model_and_keeps_an_effort_it_takes() {
    let mut g = Graph::default();
    g.default_models.insert(Runtime::ClaudeCli, "claude-opus-5-5".into());
    g.default_efforts.insert(Runtime::CodexCli, "xhigh".into());
    let codex = AgentNode { model: "gpt-x".into(), ..agent(Runtime::CodexCli, true, true) };
    let on = standin_node(&g, &codex, Runtime::ClaudeCli);
    // Its own model is Codex's: the graph's model for Claude is used (begin_turn fills it in).
    assert_eq!(on.model, "");
    assert_eq!(g.model_for(&on), "claude-opus-5-5");
    let takes = crate::capabilities::effort_options(Runtime::ClaudeCli).contains(&"xhigh");
    assert_eq!(on.effort, if takes { "xhigh" } else { "" });
    let odd = AgentNode { effort: "no-such-effort".into(), ..codex };
    assert_eq!(standin_node(&g, &odd, Runtime::ClaudeCli).effort, "");
}

#[test]
fn readiness_reads_the_cli_check() {
    let health = |status: &str, login| RuntimeHealth {
        runtime: Runtime::ClaudeCli,
        path: None,
        version: None,
        status: status.into(),
        failure_kind: None,
        hint: None,
        diagnostic: None,
        login,
        job: None,
        install: String::new(),
        guards: Some(ALL_OK),
        defaults: None,
    };
    assert_eq!(Readiness::of(&health("available", LoginState::Ready)), ready(Some(ALL_OK)));
    // Not known to be signed out: tried.
    assert_eq!(Readiness::of(&health("available", LoginState::Unknown)).ready, Ready::Yes);
    assert_eq!(Readiness::of(&health("available", LoginState::Needed)).ready, Ready::LoginNeeded);
    assert_eq!(Readiness::of(&health("checking", LoginState::Unknown)).ready, Ready::Checking);
    assert_eq!(Readiness::of(&health("unavailable", LoginState::Unknown)).ready, Ready::NotInstalled);
    let fixed = ReadySource::fixed([(Runtime::ClaudeCli, Readiness::READY)]);
    assert_eq!(fixed.get(Runtime::ClaudeCli), Readiness::READY);
    assert_eq!(fixed.get(Runtime::Agy).ready, Ready::NotInstalled);
}

#[test]
fn settings_have_their_defaults_and_an_unknown_mode_reads_as_ask() {
    let g: Graph = serde_json::from_str(r#"{"limits":{"long_block":"stand-in"}}"#).unwrap();
    assert_eq!(g.limits.long_block, LongBlock::StandIn);
    assert_eq!(
        (g.limits.standin_for_claude, g.limits.standin_for_codex, g.limits.standin_for_agy),
        (Runtime::CodexCli, Runtime::ClaudeCli, Runtime::ClaudeCli)
    );
    let g: Graph = serde_json::from_str(r#"{"limits":{"long_block":"later-mode"}}"#).unwrap();
    assert_eq!(g.limits.long_block, LongBlock::Ask);
    let n: AgentNode = serde_json::from_str(r#"{"standin":{"use":"Agy"}}"#).unwrap();
    assert_eq!(n.standin, AgentStandin::Use(Runtime::Agy));
    let n: AgentNode = serde_json::from_str(r#"{"standin":"never"}"#).unwrap();
    assert_eq!(n.standin, AgentStandin::Never);
    assert_eq!(serde_json::to_value(AgentNode::default()).unwrap()["standin"], "graph");
    // A later version's choice doesn't keep the graph from being read.
    let n: AgentNode = serde_json::from_str(r#"{"name":"a","standin":"later-choice"}"#).unwrap();
    assert_eq!((n.name.as_str(), n.standin), ("a", AgentStandin::Graph));
}
