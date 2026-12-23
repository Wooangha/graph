//! The record of agents' graph edits and undoing them (docs/graph-edit-mcp-spec.md 6.2, 6.3, 7;
//! stage 2 tests 1, 2, 12, 13). The edits are made the way `edit_graph` commits them, so these
//! tests don't depend on the tool's own checks.

use super::graph_change::ChangeAuthor;
use super::{AgentRuntime, ChangeSource, GraphEditLine, LogKind, Status, UndoError};
use crate::model::{Graph, LimitKind, Runtime};

/// `head` (1, may edit the graph) → `dev` (2), and `qa-lead` (3) on its own.
fn backend() -> (AgentRuntime, [u64; 3]) {
    let mut g = Graph::default();
    let head = g.add_agent(Runtime::ClaudeCli, 0., 0.);
    let dev = g.add_agent(Runtime::ClaudeCli, 0., 100.);
    let qa = g.add_agent(Runtime::ClaudeCli, 0., 200.);
    for (id, name) in [(head, "head"), (dev, "dev"), (qa, "qa-lead")] {
        let n = g.node_mut(id).unwrap();
        n.name = name.into();
        n.system_prompt = format!("{name} instructions");
    }
    g.node_mut(head).unwrap().allow_edit_graph = true;
    g.add_edge(head, dev).unwrap();
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    (rt, [head, dev, qa])
}

/// What `edit_graph` does once its changes passed: commit them as the caller, then remember.
fn agent_edit(rt: &AgentRuntime, caller: u64, summary: &[&str], edit: impl FnOnce(&mut Graph)) -> u64 {
    let mut s = rt.lock();
    s.change_graph(ChangeSource::agent(caller), |g| {
        edit(g);
        Ok::<_, ()>(())
    })
    .unwrap();
    let rev = s.graph_rev;
    let summary: Vec<String> = summary.iter().map(|l| l.to_string()).collect();
    s.remember_graph_edit(caller, rev, &summary, &[]);
    rev
}

/// The user changes the graph from an editor.
fn user_edit(rt: &AgentRuntime, edit: impl FnOnce(&mut Graph)) {
    rt.lock()
        .change_graph(ChangeSource::user_save(), |g| {
            edit(g);
            Ok::<_, ()>(())
        })
        .unwrap();
}

/// head adds `qa`, connects head → qa and qa-lead → qa, and rewrites dev's instructions.
fn typical_edit(rt: &AgentRuntime, [head, dev, lead]: [u64; 3]) -> (u64, u64) {
    let mut qa = 0;
    let rev = agent_edit(rt, head, &["added qa", "connected head → qa", "dev: system_prompt changed"], |g| {
        qa = g.add_agent(Runtime::ClaudeCli, 0., 300.);
        g.node_mut(qa).unwrap().name = "qa".into();
        g.add_edge(head, qa).unwrap();
        g.add_edge(lead, qa).unwrap();
        g.node_mut(dev).unwrap().system_prompt = "new dev instructions".into();
    });
    (rev, qa)
}

fn last_line(rt: &AgentRuntime, id: u64) -> super::LogEntry {
    rt.lock().nodes[&id].log.last().cloned().unwrap()
}

#[test]
fn an_edit_is_logged_on_its_agent_and_on_every_agent_it_changed() {
    let (rt, ids @ [head, dev, _]) = backend();
    let (rev, _) = typical_edit(&rt, ids);
    let line = last_line(&rt, head);
    assert_eq!(line.kind, LogKind::System);
    assert_eq!(line.text, "그래프 편집 · dev 지시사항 변경 · qa 추가 · head → qa 연결 · qa-lead → qa 연결");
    assert_eq!(line.graph_edit, Some(rev));
    assert_eq!(line.graph_edit_kind, Some(GraphEditLine::Caller));
    let changed = last_line(&rt, dev);
    assert_eq!(changed.text, "head가 지시사항을 바꿨어요");
    assert_eq!(changed.graph_edit, Some(rev));
    assert_eq!(changed.graph_edit_kind, Some(GraphEditLine::Changed));
    let details = changed.details.unwrap();
    assert!(details.contains("dev instructions") && details.contains("new dev instructions"), "{details}");
    assert!(!changed.text.contains("instructions"), "the text stays short for peek_log and older editors");

    // More than four items: the rest are counted, and all of them are in the details.
    agent_edit(&rt, head, &["many"], |g| {
        for i in 0..6 {
            let id = g.add_agent(Runtime::ClaudeCli, 0., 400. + i as f32 * 100.);
            g.node_mut(id).unwrap().name = format!("w{i}");
        }
    });
    let line = last_line(&rt, head);
    assert_eq!(line.text, "그래프 편집 · w0 추가 · w1 추가 · w2 추가 · w3 추가 외 2개");
    assert_eq!(line.details.unwrap().lines().count(), 6);
}

/// `{by}이`/`{by}가` by the caller's name: 이 after a Hangul final consonant, 가 otherwise.
#[test]
fn a_changed_agents_line_takes_the_subject_particle_of_the_callers_name() {
    use super::graph_edits::subject_particle;
    for (word, particle) in [("리뷰어팀", "이"), ("검토자", "가"), ("head", "가"), ("qa-2", "가"), ("", "가")]
    {
        assert_eq!(subject_particle(word), particle, "{word:?}");
    }
    let (rt, [head, dev, qa]) = backend();
    rt.lock().graph.node_mut(head).unwrap().name = "리뷰어팀".into();
    agent_edit(&rt, head, &["dev: system_prompt changed"], |g| {
        g.node_mut(dev).unwrap().system_prompt = "new".into();
    });
    assert_eq!(last_line(&rt, dev).text, "리뷰어팀이 지시사항을 바꿨어요");
    agent_edit(&rt, head, &["archived qa-lead"], |g| g.node_mut(qa).unwrap().archived = true);
    assert_eq!(last_line(&rt, qa).text, "리뷰어팀이 보관했어요");
    rt.lock().graph.node_mut(head).unwrap().name = "검토자".into();
    agent_edit(&rt, head, &["restored qa-lead"], |g| g.node_mut(qa).unwrap().archived = false);
    assert_eq!(last_line(&rt, qa).text, "검토자가 복원했어요");
}

/// The list says which agents an edit added, by id, also through a mirror; an older backend's
/// list without them reads as `None`.
#[test]
fn the_list_names_the_agents_an_edit_added_by_id() {
    let (rt, ids) = backend();
    let (_, qa) = typical_edit(&rt, ids);
    let listed = serde_json::Value::Array(rt.lock().graph_edits_json());
    assert_eq!(listed[0]["added"], serde_json::json!([qa]));
    let decoded = super::graph_edits::decode_edits(&listed);
    assert_eq!(decoded[0].added, Some(vec![qa]));
    let mut older = listed.clone();
    older[0].as_object_mut().unwrap().remove("added");
    assert_eq!(super::graph_edits::decode_edits(&older)[0].added, None, "an older backend");
    // An edit that adds nobody lists none.
    let [head, dev, _] = ids;
    agent_edit(&rt, head, &["x"], |g| g.node_mut(dev).unwrap().model = "m".into());
    assert_eq!(rt.lock().graph_edits_json()[1]["added"], serde_json::json!([]));
}

#[test]
fn editors_see_the_last_twenty_edits_without_instructions() {
    let (rt, ids @ [head, ..]) = backend();
    let (rev, _) = typical_edit(&rt, ids);
    let edits = rt.lock().graph_edits_json();
    assert_eq!(edits.len(), 1);
    let e = &edits[0];
    assert_eq!((e["id"].as_u64(), e["rev"].as_u64(), e["by"].as_u64()), (Some(rev), Some(rev), Some(head)));
    assert_eq!(e["by_name"], "head");
    assert_eq!(e["undone"], false);
    assert!(e["ms"].as_i64().unwrap() > 0);
    let text = e.to_string();
    assert!(!text.contains("new dev instructions") && !text.contains("diff"), "{text}");
    for i in 0..25 {
        agent_edit(&rt, head, &["renamed"], |g| g.node_mut(head).unwrap().model = format!("m{i}"));
    }
    let edits = rt.lock().graph_edits_json();
    assert_eq!(edits.len(), super::graph_edits::MAX_GRAPH_EDITS);
    let refused =
        UndoError::Refused { status: 409, message: "이 변경은 오래돼서 되돌릴 수 없어요".into() };
    assert_eq!(rt.undo_graph_edit(rev), Err(refused), "older than the last twenty");
    // A restarted backend remembers none.
    let again = AgentRuntime::inert();
    again.sync_graph(&rt.lock().graph);
    assert!(again.lock().graph_edits_json().is_empty());
}

#[test]
fn undo_puts_back_what_nobody_changed_since_and_tells_the_agent() {
    let (rt, ids @ [head, dev, lead]) = backend();
    let before = rt.lock().graph.clone();
    let (rev, qa) = typical_edit(&rt, ids);
    let rev_before_undo = rt.lock().graph_rev;
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "head의 변경을 되돌렸어요");
    {
        let s = rt.lock();
        assert!(s.graph.node(qa).is_none(), "an agent that never worked is removed");
        assert!(!s.graph.edges.iter().any(|e| e.to == qa));
        assert_eq!(s.graph.node(dev).unwrap().system_prompt, "dev instructions");
        assert_eq!(s.graph.edges, before.edges);
        assert_eq!(s.graph.nodes.len(), before.nodes.len());
        assert_eq!(s.graph_rev, rev_before_undo + 1, "one change, one revision");
        let undo = s.graph_history.entries().back().unwrap();
        assert_eq!(undo.source.by, ChangeAuthor::User);
        let notice = s.nodes[&head].notices.last().unwrap();
        assert_eq!(notice.from, "user");
        assert!(notice.content.starts_with(&format!("The user undid your graph edit (rev {rev}): added qa")));
        assert!(s.nodes[&lead].notices.is_empty());
        assert_eq!(s.graph_edits_json()[0]["undone"], true);
    }
    let undone = last_line(&rt, head);
    assert!(undone.text.starts_with(&format!("그래프 편집을 되돌렸어요 (rev {rev})")));
    assert_eq!((undone.graph_edit, undone.graph_edit_kind), (Some(rev), Some(GraphEditLine::Undone)));
    // Again: nothing more happens.
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "되돌렸어요");
    assert_eq!(rt.lock().graph_rev, rev_before_undo + 1);
}

#[test]
fn undo_leaves_what_someone_changed_since() {
    let (rt, ids @ [_, dev, _]) = backend();
    let (rev, _) = typical_edit(&rt, ids);
    user_edit(&rt, |g| g.node_mut(dev).unwrap().system_prompt = "the user's own".into());
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "되돌렸어요. 그 뒤에 바뀐 1곳은 그대로 뒀어요");
    assert_eq!(rt.lock().graph.node(dev).unwrap().system_prompt, "the user's own");

    // Everything changed since: nothing to undo.
    let (rt, [head, dev, _]) = backend();
    let rev = agent_edit(&rt, head, &["dev: model changed"], |g| g.node_mut(dev).unwrap().model = "opus".into());
    user_edit(&rt, |g| g.node_mut(dev).unwrap().model = "sonnet".into());
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "그 뒤에 모두 바뀌어서 되돌릴 것이 없어요");
    assert_eq!(rt.lock().graph.node(dev).unwrap().model, "sonnet");
}

#[test]
fn an_added_agent_that_worked_or_changed_is_archived_and_a_busy_one_stays() {
    // It has a conversation.
    let (rt, ids) = backend();
    let (rev, qa) = typical_edit(&rt, ids);
    rt.lock().nodes.get_mut(&qa).unwrap().session_id = Some("s-1".into());
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "head의 변경을 되돌렸어요 · qa는 대화가 있어서 보관했어요");
    assert!(rt.lock().graph.node(qa).unwrap().archived);

    // Someone connected it since.
    let (rt, ids @ [_, dev, _]) = backend();
    let (rev, qa) = typical_edit(&rt, ids);
    user_edit(&rt, |g| g.add_edge(dev, qa).unwrap());
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "head의 변경을 되돌렸어요 · qa는 그 뒤에 바뀌어서 보관했어요");
    assert!(rt.lock().graph.node(qa).unwrap().archived);

    // Only moved since: that is no change, it goes.
    let (rt, ids) = backend();
    let (rev, qa) = typical_edit(&rt, ids);
    user_edit(&rt, |g| g.node_mut(qa).unwrap().x = 999.);
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "head의 변경을 되돌렸어요");
    assert!(rt.lock().graph.node(qa).is_none());

    // It is working now.
    let (rt, ids @ [head, dev, _]) = backend();
    let (rev, qa) = typical_edit(&rt, ids);
    rt.lock().nodes.get_mut(&qa).unwrap().status = Status::Running;
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "head의 변경을 되돌렸어요 · qa는 일하는 중이라 남겨 뒀어요");
    let s = rt.lock();
    assert!(!s.graph.node(qa).unwrap().archived);
    assert!(s.graph.edges.iter().any(|e| e.from == head && e.to == qa), "it keeps the edges it was given");
    assert_eq!(s.graph.node(dev).unwrap().system_prompt, "dev instructions", "the rest is undone");
    drop(s);

    // The changes since fell out of the history: it can't be told whether someone changed it.
    let (rt, ids) = backend();
    let (rev, qa) = typical_edit(&rt, ids);
    for i in 0..250 {
        user_edit(&rt, |g| g.node_mut(ids[1]).unwrap().description = format!("d{i}"));
    }
    assert!(rt.lock().graph_history.is_too_old(rev));
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "head의 변경을 되돌렸어요 · qa는 그 뒤에 바뀌어서 보관했어요");
    assert!(rt.lock().graph.node(qa).unwrap().archived);
}

#[test]
fn a_name_someone_took_and_an_edge_that_would_close_a_cycle_stay() {
    let (rt, [head, dev, lead]) = backend();
    let rev = agent_edit(&rt, head, &["renamed dev to builder", "disconnected head → dev"], |g| {
        g.node_mut(dev).unwrap().name = "builder".into();
        g.edges.retain(|e| !(e.from == head && e.to == dev));
    });
    user_edit(&rt, |g| {
        g.node_mut(lead).unwrap().name = "dev".into();
        g.add_edge(dev, head).unwrap();
    });
    assert_eq!(
        rt.undo_graph_edit(rev).unwrap(),
        "이름 dev는 다른 에이전트가 쓰고 있어서 그대로 뒀어요 · 연결 1개는 되살리지 못했어요"
    );
    let s = rt.lock();
    assert_eq!(s.graph.node(dev).unwrap().name, "builder");
    assert!(!s.graph.edges.iter().any(|e| e.from == head && e.to == dev));
}

#[test]
fn undoing_an_archive_keeps_the_agent_limit_and_undoing_a_restore_spares_a_busy_agent() {
    let (rt, [head, dev, lead]) = backend();
    let rev = agent_edit(&rt, head, &["archived qa-lead"], |g| g.node_mut(lead).unwrap().archived = true);
    user_edit(&rt, |g| {
        g.limits.set_unlimited(LimitKind::Nodes, false);
        g.limits.max_nodes = 2;
    });
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "에이전트 수 한도(2) 때문에 qa-lead는 되살리지 못했어요");
    assert!(rt.lock().graph.node(lead).unwrap().archived);

    let rev = agent_edit(&rt, head, &["restored qa-lead"], |g| {
        g.limits.max_nodes = 10;
        g.node_mut(lead).unwrap().archived = false;
    });
    rt.lock().nodes.get_mut(&lead).unwrap().status = Status::Running;
    assert!(rt.undo_graph_edit(rev).unwrap().contains("qa-lead는 일하는 중이라 남겨 뒀어요"));
    assert!(!rt.lock().graph.node(lead).unwrap().archived);
    let _ = dev;
}

#[test]
fn undoing_two_archives_counts_both_against_the_agent_limit() {
    // Limit 4; head archives dev and qa-lead (1 live), the user adds two (3 live): one fits back.
    let (rt, [head, dev, lead]) = backend();
    user_edit(&rt, |g| {
        g.limits.set_unlimited(LimitKind::Nodes, false);
        g.limits.max_nodes = 4;
    });
    let rev = agent_edit(&rt, head, &["archived dev", "archived qa-lead"], |g| {
        g.node_mut(dev).unwrap().archived = true;
        g.node_mut(lead).unwrap().archived = true;
    });
    user_edit(&rt, |g| {
        g.add_agent(Runtime::ClaudeCli, 0., 300.);
        g.add_agent(Runtime::ClaudeCli, 0., 400.);
    });
    let message = rt.undo_graph_edit(rev).unwrap();
    assert!(message.contains("에이전트 수 한도(4) 때문에"), "{message}");
    let s = rt.lock();
    assert_eq!(s.graph.nodes.iter().filter(|n| !n.archived).count(), 4);
    assert_eq!([dev, lead].iter().filter(|id| s.graph.node(**id).unwrap().archived).count(), 1);
    drop(s);

    // At the limit, what the same undo removes frees a place for what it restores.
    let (rt, [head, dev, _]) = backend();
    user_edit(&rt, |g| {
        g.limits.set_unlimited(LimitKind::Nodes, false);
        g.limits.max_nodes = 3;
    });
    let rev = agent_edit(&rt, head, &["archived dev", "added w"], |g| {
        g.node_mut(dev).unwrap().archived = true;
        g.add_agent(Runtime::ClaudeCli, 0., 300.);
    });
    assert_eq!(rt.undo_graph_edit(rev).unwrap(), "head의 변경을 되돌렸어요");
    let s = rt.lock();
    assert!(!s.graph.node(dev).unwrap().archived);
    assert_eq!(s.graph.nodes.iter().filter(|n| !n.archived).count(), 3);
}

#[test]
fn only_an_agent_with_the_switch_gets_the_tools_and_the_note() {
    let (rt, [head, dev, _]) = backend();
    let has = |id| {
        let tools = rt.tools_for(id);
        (tools.contains(&"get_graph"), tools.contains(&"edit_graph"))
    };
    assert_eq!(has(head), (true, true));
    assert_eq!(has(dev), (false, false));
    let prompt = |id| {
        let s = rt.lock();
        s.system_text(s.graph.node(id).unwrap())
    };
    let line = "You may change this graph with `get_graph` and `edit_graph`";
    assert!(prompt(head).contains(line));
    assert!(!prompt(dev).contains(line));
    // Turned on, it works at once; archived, the tools are gone.
    user_edit(&rt, |g| g.node_mut(dev).unwrap().allow_edit_graph = true);
    assert_eq!(has(dev), (true, true));
    user_edit(&rt, |g| g.node_mut(dev).unwrap().archived = true);
    assert_eq!(has(dev), (false, false));
}

/// Stage 2 test 2: in the registry every CLI's allowlist comes from (Claude's `--allowedTools`),
/// approved for Codex, and approved for Antigravity also on a read-only agent without the web.
#[test]
fn every_cli_may_call_the_two_tools() {
    let node = crate::model::AgentNode {
        runtime: Runtime::CodexCli,
        allow_shell: false,
        allow_web: false,
        allow_edit_graph: true,
        ..Default::default()
    };
    let job = super::scheduler::TurnJob {
        setup_note: None,
        drawing_guide: None,
        node,
        workdir: ".".into(),
        session: None,
        first_turn: true,
        mcp_url: "http://127.0.0.1:1/mcp/t".into(),
        system: String::new(),
        prompt: String::new(),
        program: None,
        turn_seq: 0,
    };
    let (codex, _) = super::cli::build_codex_command(&job, std::path::Path::new("codex"));
    let args: Vec<String> = codex.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    let acp = super::acp::Acp::new(&job);
    for tool in ["get_graph", "edit_graph"] {
        assert!(super::cli::OUR_TOOLS.contains(&tool));
        assert!(args.contains(&format!("mcp_servers.graph.tools.{tool}.approval_mode=\"approve\"")), "{tool}");
        let call = serde_json::json!({
            "kind": "execute", "name": "call_mcp_tool",
            "rawInput": { "ServerName": "graph", "ToolName": tool, "Arguments": {} }
        });
        assert!(acp.approve(&call).is_ok(), "{tool}");
    }
}

#[test]
fn a_mirror_takes_the_backends_list_and_an_older_backend_has_none() {
    let (rt, ids) = backend();
    typical_edit(&rt, ids);
    let listed = serde_json::Value::Array(rt.lock().graph_edits_json());
    let mirror = AgentRuntime::inert();
    let mut s = mirror.lock();
    s.graph_history.mirror_edits(Some(super::graph_edits::decode_edits(&listed)));
    let edits = s.graph_edits().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].by_name, "head");
    assert_eq!(edits[0].items[0], "dev 지시사항 변경");
    s.graph_history.mirror_edits(None);
    assert!(s.graph_edits().is_none(), "an older backend: the editor dims the switch");
    assert!(rt.lock().graph_edits().is_some(), "a backend knows its own");
}

#[test]
fn the_log_names_an_edit_graph_call_by_its_changes() {
    let call = serde_json::json!({ "rev": 3, "changes": [
        { "op": "add_agent", "name": "qa", "description": "x" },
        { "op": "add_edge", "from": "dev", "to": "qa" },
        { "op": "update_agent", "agent": "dev", "model": "" },
        { "op": "archive_agent", "agent": "old" },
        { "op": "remove_edge", "from": "head", "to": "old" }
    ]});
    assert_eq!(
        super::cli::tool_brief("mcp__graph__edit_graph", &call),
        "edit_graph: add_agent qa · add_edge dev → qa · update_agent dev · archive_agent old 외 1개"
    );
}

/// A mirror's undo that the backend refused carries the backend's own words and status, not the
/// request line around them; one that never reached it says so.
#[test]
fn a_refused_remote_undo_keeps_the_backends_message() {
    use crate::remote::RemoteApiError;
    // As `post_result` hands it on: the user's message on top, the refusal under it.
    let refused = anyhow::Error::new(RemoteApiError::refused(409, "이 변경은 오래돼서 되돌릴 수 없어요"))
        .context("이 변경은 오래돼서 되돌릴 수 없어요");
    let e = UndoError::from_remote(&refused);
    assert_eq!(e, UndoError::Refused { status: 409, message: "이 변경은 오래돼서 되돌릴 수 없어요".into() });
    assert_eq!((e.status(), e.message(), e.to_string().as_str()), (409, e.message(), e.message()));
    assert!(!e.message().contains("HTTP"));
    let old = UndoError::from_remote(&anyhow::Error::new(RemoteApiError::refused(404, "not found")));
    assert_eq!(old.status(), 404);
    assert!(old.message().contains("오래된 버전"), "{old}");
    let io = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
    let down = UndoError::from_remote(&anyhow::Error::new(io));
    assert!(matches!(&down, UndoError::Unreachable(m) if m.starts_with("백엔드에 연결할 수 없어요")), "{down:?}");
    assert_eq!(down.status(), 502);
}

/// The kind of a record line goes over the wire and into log files, is left out when there is
/// none, and an entry written before it existed (or by a newer backend's unknown kind) reads.
#[test]
fn the_record_lines_kind_round_trips_and_older_entries_read_without_it() {
    let line = super::LogEntry {
        kind: LogKind::System,
        text: "그래프 편집 · qa 추가".into(),
        graph_edit: Some(7),
        graph_edit_kind: Some(GraphEditLine::Caller),
        ..Default::default()
    };
    let json = serde_json::to_value(&line).unwrap();
    assert_eq!(json["graph_edit_kind"], "caller");
    let back: super::LogEntry = serde_json::from_value(json).unwrap();
    assert_eq!((back.graph_edit, back.graph_edit_kind), (Some(7), Some(GraphEditLine::Caller)));
    for (kind, word) in [(GraphEditLine::Changed, "changed"), (GraphEditLine::Undone, "undone")] {
        assert_eq!(serde_json::to_value(kind).unwrap(), word);
    }
    let plain = serde_json::to_value(super::LogEntry::default()).unwrap();
    assert!(plain.get("graph_edit_kind").is_none(), "no kind, no field");
    let old =
        serde_json::json!({ "time": "12:00:00", "kind": "System", "text": "그래프 편집 · qa 추가", "graph_edit": 7 });
    let old: super::LogEntry = serde_json::from_value(old).unwrap();
    assert_eq!((old.graph_edit, old.graph_edit_kind), (Some(7), None));
    let newer = serde_json::json!({ "time": "", "kind": "System", "text": "x", "graph_edit_kind": "merged" });
    let newer: super::LogEntry = serde_json::from_value(newer).unwrap();
    assert_eq!(newer.graph_edit_kind, Some(GraphEditLine::Other));
}
