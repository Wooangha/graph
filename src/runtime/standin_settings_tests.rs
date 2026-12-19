//! `docs/quota-routing-spec.md` 11장 2단계 자 7: only the user changes the stand-in settings;
//! `edit_graph` can't, and an older editor's save keeps them (5.1, graph-edit spec 5.3).

use serde_json::{Value, json};

use crate::graph_diff::GraphDiff;
use crate::model::{AgentStandin, Graph, LongBlock, Runtime};
use crate::runtime::{AgentRuntime, ChangeSource, Received};

/// A graph whose user set every stand-in setting away from its default, with `head` (it may edit
/// the graph) and `dev`.
fn backend() -> (AgentRuntime, u64, u64) {
    let mut g = Graph::default();
    let head = g.add_agent(Runtime::ClaudeCli, 0., 0.);
    let dev = g.add_agent(Runtime::CodexCli, 0., 0.);
    for (id, name) in [(head, "head"), (dev, "dev")] {
        g.node_mut(id).unwrap().name = name.into();
    }
    g.node_mut(head).unwrap().allow_edit_graph = true;
    g.node_mut(head).unwrap().allow_spawn = true;
    g.add_edge(head, dev).unwrap();
    g.limits.long_block = LongBlock::StandIn;
    g.limits.standin_for_codex = Runtime::Agy;
    g.node_mut(dev).unwrap().standin = AgentStandin::Never;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    (rt, head, dev)
}

fn settings(rt: &AgentRuntime, dev: u64) -> (LongBlock, Runtime, AgentStandin) {
    let s = rt.lock();
    (s.graph.limits.long_block, s.graph.limits.standin_for_codex, s.graph.node(dev).unwrap().standin)
}

const SET: (LongBlock, Runtime, AgentStandin) = (LongBlock::StandIn, Runtime::Agy, AgentStandin::Never);

#[test]
fn edit_graph_cannot_change_them() {
    let (rt, head, dev) = backend();
    let rev = rt.lock().graph_rev;
    let graph = serde_json::to_string(&rt.lock().graph).unwrap();
    for (change, field, op) in [
        (json!({"op": "update_agent", "agent": "dev", "standin": "graph"}), "standin", "update_agent"),
        (json!({"op": "update_agent", "agent": "dev", "standin": {"use": "ClaudeCli"}}), "standin", "update_agent"),
        (json!({"op": "update_agent", "agent": "dev", "runtime": "claude"}), "runtime", "update_agent"),
        (json!({"op": "add_agent", "name": "x", "description": "d", "standin": "never"}), "standin", "add_agent"),
        (json!({"op": "update_graph", "long_block": "wait"}), "", "update_graph"),
    ] {
        let err = rt.tool_edit_graph(head, &json!({ "rev": rev, "changes": [change] })).unwrap_err();
        let want =
            if field.is_empty() { format!("unknown op \"{op}\"") } else { format!("{field} doesn't apply to {op}") };
        assert!(err.contains(&want), "{change}: {err}");
        assert!(err.ends_with("Nothing was changed."), "{err}");
    }
    assert_eq!(serde_json::to_string(&rt.lock().graph).unwrap(), graph);
    assert_eq!(rt.lock().graph_rev, rev);
    assert_eq!(settings(&rt, dev), SET);
    // What it may change still works, and leaves them alone.
    rt.tool_edit_graph(
        head,
        &json!({ "rev": rev, "changes": [{"op": "update_agent", "agent": "dev", "description": "new"}] }),
    )
    .unwrap();
    assert_eq!(settings(&rt, dev), SET);
    // `get_graph` doesn't offer them as fields to edit either.
    let shown = rt.tool_get_graph(head, &json!({})).unwrap().to_string();
    assert!(!shown.contains("standin") && !shown.contains("long_block"), "{shown}");
}

/// `v` without the keys an editor before stage 2 doesn't know.
fn as_old_editor(mut v: Value) -> Value {
    for key in ["long_block", "standin_for_claude", "standin_for_codex", "standin_for_agy"] {
        v["limits"].as_object_mut().unwrap().remove(key);
    }
    for n in v["nodes"].as_array_mut().unwrap() {
        n.as_object_mut().unwrap().remove("standin");
    }
    v
}

#[test]
fn an_older_editors_save_keeps_them() {
    // The whole graph of an editor before 0.3.1, with its own change: a name and a limit.
    let (rt, _, dev) = backend();
    let mut known = rt.lock().graph.clone();
    let seen = rt.lock().graph_rev;
    known.node_mut(dev).unwrap().name = "dev-2".into();
    known.limits.max_nodes = 9;
    let old = as_old_editor(serde_json::to_value(&known).unwrap());
    assert!(old.to_string().find("standin").is_none());
    rt.apply_editor_received(Received::Json(&old), seen).unwrap();
    assert_eq!(settings(&rt, dev), SET);
    let g = rt.lock().graph.clone();
    assert_eq!((g.node(dev).unwrap().name.as_str(), g.limits.max_nodes), ("dev-2", 9));

    // A diff of an editor that doesn't know them: they are not in it, so not touched.
    let (rt, _, dev) = backend();
    let before = rt.lock().graph.clone();
    let mut after = before.clone();
    after.limits.max_total_turns = 77;
    after.node_mut(dev).unwrap().description = "d".into();
    let diff = GraphDiff::between(&before, &after).unwrap();
    // Only the touched limit is in it; the agent's untouched fields are the same on both sides,
    // which applying reads as "not changed".
    let wire = serde_json::to_value(&diff).unwrap();
    assert_eq!(wire["limits"].as_object().unwrap().keys().collect::<Vec<_>>(), ["max_total_turns"]);
    // As an old editor would build it: from its own graph, which has the defaults.
    let mut old_before = before.clone();
    old_before.limits.long_block = LongBlock::Ask;
    old_before.limits.standin_for_codex = Runtime::ClaudeCli;
    old_before.node_mut(dev).unwrap().standin = AgentStandin::Graph;
    let mut old_after = old_before.clone();
    old_after.limits.max_total_turns = 77;
    let old_diff = GraphDiff::between(&old_before, &old_after).unwrap();
    let results = rt.apply_editor_diffs(&[("s-1".into(), diff), ("s-2".into(), old_diff)]).unwrap().results;
    assert!(results.iter().all(|r| r.ok), "{results:?}");
    assert_eq!(settings(&rt, dev), SET);
    assert_eq!(rt.lock().graph.limits.max_total_turns, 77);
}

#[test]
fn the_users_editor_changes_them_and_undo_brings_them_back() {
    let (rt, _, dev) = backend();
    let before = rt.lock().graph.clone();
    let mut after = before.clone();
    after.limits.long_block = LongBlock::Wait;
    after.limits.standin_for_claude = Runtime::Agy;
    after.node_mut(dev).unwrap().standin = AgentStandin::Use(Runtime::ClaudeCli);
    let diff = GraphDiff::between(&before, &after).unwrap();
    let diff: GraphDiff = serde_json::from_str(&serde_json::to_string(&diff).unwrap()).unwrap();
    // Meanwhile an agent changed something else: both stay.
    rt.lock()
        .change_graph(ChangeSource::user_save(), |g| {
            g.limits.standin_for_agy = Runtime::CodexCli;
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap();
    rt.apply_editor_diffs(&[("s-1".into(), diff.clone())]).unwrap();
    {
        let s = rt.lock();
        let l = s.graph.limits;
        assert_eq!(
            (l.long_block, l.standin_for_claude, l.standin_for_codex, l.standin_for_agy),
            (LongBlock::Wait, Runtime::Agy, Runtime::Agy, Runtime::CodexCli)
        );
        assert_eq!(s.graph.node(dev).unwrap().standin, AgentStandin::Use(Runtime::ClaudeCli));
    }
    rt.apply_editor_diffs(&[("s-2".into(), diff.inverse())]).unwrap();
    assert_eq!(settings(&rt, dev), SET);
    assert_eq!(rt.lock().graph.limits.standin_for_agy, Runtime::CodexCli);
}

/// 11장 2단계 자 7b: a CLI name a later version added, or a value of the wrong shape, in a
/// stand-in setting reads as that field's default; the graph opens with everything else as saved.
#[test]
fn an_unknown_cli_or_shape_in_the_settings_reads_as_the_default() {
    let g: Graph = serde_json::from_value(json!({
        "limits": {
            "max_nodes": 9,
            "long_block": 7,
            "standin_for_claude": "FutureCli",
            "standin_for_codex": {"odd": true},
            "standin_for_agy": "CodexCli",
        },
        "nodes": [
            {"id": 1, "name": "a", "standin": {"use": "FutureCli"}},
            {"id": 2, "name": "b", "standin": 5},
            {"id": 3, "name": "c", "standin": {"use": "Agy"}},
        ],
    }))
    .unwrap();
    let l = g.limits;
    assert_eq!(l.max_nodes, 9);
    assert_eq!(l.long_block, LongBlock::Ask);
    assert_eq!(
        (l.standin_for_claude, l.standin_for_codex, l.standin_for_agy),
        (Runtime::CodexCli, Runtime::ClaudeCli, Runtime::CodexCli)
    );
    let standin = |id| g.node(id).unwrap().standin;
    assert_eq!(
        (standin(1), standin(2), standin(3)),
        (AgentStandin::Graph, AgentStandin::Graph, AgentStandin::Use(Runtime::Agy))
    );
    assert_eq!(g.node(1).unwrap().name, "a");

    // A diff a later screen sent the same way (the mirror and `PUT /graph` read it so): the
    // other changes in it still apply.
    let (rt, _, dev) = backend();
    let before = rt.lock().graph.clone();
    let mut after = before.clone();
    after.limits.max_total_turns = 55;
    after.limits.standin_for_claude = Runtime::Agy;
    after.node_mut(dev).unwrap().standin = AgentStandin::Use(Runtime::ClaudeCli);
    after.node_mut(dev).unwrap().description = "new".into();
    let mut wire = serde_json::to_value(GraphDiff::between(&before, &after).unwrap()).unwrap();
    let text = wire
        .to_string()
        .replace("\"Agy\"", "\"FutureCli\"")
        .replace("{\"use\":\"ClaudeCli\"}", "{\"use\":\"FutureCli\"}");
    assert_ne!(text, wire.to_string());
    wire = serde_json::from_str(&text).unwrap();
    let diff: GraphDiff = serde_json::from_value(wire).unwrap();
    let results = rt.apply_editor_diffs(&[("s-1".into(), diff)]).unwrap().results;
    assert!(results.iter().all(|r| r.ok), "{results:?}");
    let s = rt.lock();
    assert_eq!(s.graph.limits.max_total_turns, 55);
    assert_eq!(s.graph.limits.standin_for_claude, Runtime::CodexCli, "unknown: its default");
    assert_eq!(s.graph.node(dev).unwrap().description, "new");
    assert_eq!(s.graph.node(dev).unwrap().standin, AgentStandin::Graph, "unknown: its default");
}
