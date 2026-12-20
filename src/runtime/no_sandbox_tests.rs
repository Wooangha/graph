//! `docs/security-gaps-spec.md` 8: a Codex agent's `샌드박스 없이 실행` switch is the user's
//! alone. `edit_graph` can't set it, a child never has it, an agent without it can't change one
//! with it, a stand-in run never uses it, and an older editor's save or file keeps or reads it.

use serde_json::{Value, json};

use crate::graph_diff::GraphDiff;
use crate::model::{AgentNode, Graph, Runtime};
use crate::runtime::{AgentRuntime, Received};

/// `head` (Codex, may edit the graph and make agents) sends to `dev` (Codex).
fn backend(head_on: bool, dev_on: bool) -> (AgentRuntime, u64, u64) {
    let mut g = Graph::default();
    let head = g.add_agent(Runtime::CodexCli, 0., 0.);
    let dev = g.add_agent(Runtime::CodexCli, 0., 0.);
    for (id, name, on) in [(head, "head", head_on), (dev, "dev", dev_on)] {
        let n = g.node_mut(id).unwrap();
        n.name = name.into();
        n.no_sandbox = on;
    }
    g.node_mut(head).unwrap().allow_edit_graph = true;
    g.node_mut(head).unwrap().allow_spawn = true;
    g.add_edge(head, dev).unwrap();
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    (rt, head, dev)
}

fn on(rt: &AgentRuntime, id: u64) -> bool {
    rt.lock().graph.node(id).unwrap().no_sandbox
}

fn edit(rt: &AgentRuntime, caller: u64, change: Value) -> Result<Value, String> {
    let rev = rt.lock().graph_rev;
    rt.tool_edit_graph(caller, &json!({ "rev": rev, "changes": [change] }))
}

#[test]
fn edit_graph_cannot_set_it_and_a_child_never_has_it() {
    let (rt, head, _) = backend(true, false);
    let graph = serde_json::to_string(&rt.lock().graph).unwrap();
    for (change, op) in [
        (json!({"op": "update_agent", "agent": "dev", "no_sandbox": true}), "update_agent"),
        (json!({"op": "update_agent", "agent": "head", "no_sandbox": false}), "update_agent"),
        (json!({"op": "add_agent", "name": "x", "description": "d", "no_sandbox": true}), "add_agent"),
    ] {
        let err = edit(&rt, head, change.clone()).unwrap_err();
        assert!(err.contains(&format!("no_sandbox doesn't apply to {op}")), "{change}: {err}");
    }
    assert_eq!(serde_json::to_string(&rt.lock().graph).unwrap(), graph, "nothing changed");
    // An agent it adds is in the sandbox.
    let out = edit(&rt, head, json!({"op": "add_agent", "name": "x", "description": "d"})).unwrap();
    let added = rt.lock().graph.nodes.iter().find(|n| n.name == "x").map(|n| n.id).unwrap();
    assert!(!on(&rt, added), "{out}");

    // A child never has it, though its parent does and it asks.
    for args in
        [json!({"name": "kid", "description": "w"}), json!({"name": "kid2", "description": "w", "no_sandbox": true})]
    {
        let child = rt.tool_spawn_node(head, &args).unwrap()["id"].as_u64().unwrap();
        let s = rt.lock();
        let c = s.graph.node(child).unwrap();
        assert!(!c.no_sandbox && c.allow_shell && c.runtime == Runtime::CodexCli, "{args}");
    }
    // `get_graph` says who has it.
    let shown = rt.tool_get_graph(head, &json!({})).unwrap();
    let perms = |name: &str| {
        shown["agents"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap()["permissions"].clone()
    };
    assert!(perms("head").as_array().unwrap().contains(&json!("no_sandbox")), "{shown}");
    assert!(!perms("dev").as_array().unwrap().contains(&json!("no_sandbox")), "{shown}");
}

/// Graph-edit spec 2.2 rule 1, by the saved value: even a read-only agent with the switch on
/// (where it does nothing) is stronger than one without it.
#[test]
fn an_agent_without_it_cannot_change_one_with_it() {
    for dev_shell in [true, false] {
        let (rt, head, dev) = backend(false, true);
        let mut g = rt.lock().graph.clone();
        g.node_mut(dev).unwrap().allow_shell = dev_shell;
        rt.sync_graph(&g);
        let change = json!({"op": "update_agent", "agent": "dev", "description": "new"});
        let err = edit(&rt, head, change.clone()).unwrap_err();
        assert!(err.contains("dev has a permission you don't: no_sandbox"), "{err}");
        let shown = rt.tool_get_graph(head, &json!({})).unwrap();
        let dev_row = shown["agents"].as_array().unwrap().iter().find(|a| a["name"] == "dev").unwrap().clone();
        assert_eq!(dev_row["editable"], json!(false), "{dev_row}");
        // With it, it may.
        let (rt, head, dev) = backend(true, true);
        edit(&rt, head, change).unwrap();
        assert_eq!(rt.lock().graph.node(dev).unwrap().description, "new");
    }
}

#[test]
fn an_older_file_or_an_odd_value_reads_as_off_and_it_is_always_written() {
    let g: Graph = serde_json::from_value(json!({
        "nodes": [
            {"id": 1, "name": "old", "runtime": "CodexCli"},
            {"id": 2, "name": "text", "no_sandbox": "yes"},
            {"id": 3, "name": "number", "no_sandbox": 1},
            {"id": 4, "name": "on", "no_sandbox": true},
        ],
    }))
    .unwrap();
    let flags: Vec<bool> = g.nodes.iter().map(|n| n.no_sandbox).collect();
    assert_eq!(flags, [false, false, false, true]);
    assert_eq!(g.node(1).unwrap().runtime, Runtime::CodexCli, "the rest as saved");
    let written = serde_json::to_value(&g).unwrap();
    assert!(written["nodes"].as_array().unwrap().iter().all(|n| n.get("no_sandbox").is_some()), "{written}");
}

#[test]
fn an_older_editors_save_keeps_it_and_the_users_editor_changes_it() {
    // The whole graph of an editor that doesn't know it, with its own change.
    let (rt, _, dev) = backend(false, true);
    let mut known = rt.lock().graph.clone();
    let seen = rt.lock().graph_rev;
    known.node_mut(dev).unwrap().description = "renamed by an old editor".into();
    let mut old = serde_json::to_value(&known).unwrap();
    for node in old["nodes"].as_array_mut().unwrap() {
        node.as_object_mut().unwrap().remove("no_sandbox");
    }
    let (merged, _) = rt.apply_editor_received(Received::Json(&old), seen).unwrap();
    assert!(merged.node(dev).unwrap().no_sandbox);
    assert_eq!(merged.node(dev).unwrap().description, "renamed by an old editor");

    // A diff of an editor that doesn't know it, built from its own graph (the field off): the
    // field is the same on both sides, so not touched.
    let (rt, _, dev) = backend(false, true);
    let mut before = rt.lock().graph.clone();
    before.node_mut(dev).unwrap().no_sandbox = false;
    let mut after = before.clone();
    after.node_mut(dev).unwrap().description = "d".into();
    let diff = GraphDiff::between(&before, &after).unwrap();
    let results = rt.apply_editor_diffs(&[("s-1".into(), diff)]).unwrap().results;
    assert!(results.iter().all(|r| r.ok), "{results:?}");
    assert!(on(&rt, dev));
    assert_eq!(rt.lock().graph.node(dev).unwrap().description, "d");

    // The user's editor turns it off over the wire, and undo turns it on again.
    let before = rt.lock().graph.clone();
    let mut after = before.clone();
    after.node_mut(dev).unwrap().no_sandbox = false;
    let diff: GraphDiff =
        serde_json::from_str(&serde_json::to_string(&GraphDiff::between(&before, &after).unwrap()).unwrap()).unwrap();
    rt.apply_editor_diffs(&[("s-2".into(), diff.clone())]).unwrap();
    assert!(!on(&rt, dev));
    rt.apply_editor_diffs(&[("s-3".into(), diff.inverse())]).unwrap();
    assert!(on(&rt, dev));
    // A save and a restart keep it.
    let graph = rt.lock().graph.clone();
    let saved = serde_json::to_vec(&rt.snapshot(&graph)).unwrap();
    let again = AgentRuntime::inert();
    again.resume_project(&serde_json::from_slice(&saved).unwrap(), true);
    assert!(on(&again, dev));
}

#[test]
fn a_stand_in_run_is_always_in_its_sandbox() {
    let g = Graph::default();
    // A Codex agent with it stands in on another CLI, and an agent that kept it from when it was
    // on Codex is stood in for by Codex: neither run is without the sandbox.
    for (own, target) in [(Runtime::CodexCli, Runtime::ClaudeCli), (Runtime::ClaudeCli, Runtime::CodexCli)] {
        let node = AgentNode { runtime: own, allow_shell: true, no_sandbox: true, ..AgentNode::default() };
        let on = super::standin::standin_node(&g, &node, target);
        assert_eq!(on.runtime, target);
        assert!(!on.no_sandbox && !on.runs_without_sandbox(), "{own:?} → {target:?}");
        assert!(on.allow_shell, "the other permissions go with it");
    }
}

/// Picking another CLI turns the switch off: no other CLI shows it, and back on Codex it would
/// run unsandboxed unseen.
#[test]
fn another_cli_turns_it_off() {
    let mut n = AgentNode { runtime: Runtime::CodexCli, allow_shell: true, no_sandbox: true, ..AgentNode::default() };
    n.model = "gpt-x".into();
    n.switch_runtime(Runtime::CodexCli);
    assert!(n.runs_without_sandbox() && n.model == "gpt-x", "the same CLI changes nothing");
    n.switch_runtime(Runtime::ClaudeCli);
    assert!(!n.no_sandbox && n.model.is_empty());
    n.switch_runtime(Runtime::CodexCli);
    assert!(!n.runs_without_sandbox(), "back on Codex: still off until the user turns it on");
}
