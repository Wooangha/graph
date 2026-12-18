//! What an editor's save does to a graph agents are changing meanwhile
//! (docs/graph-edit-mcp-spec.md §5.3, §9 stage 1). Every case that both shapes of save can
//! express runs for the diffs of a new editor and for the whole graph of an old one (0.3.0).

use serde_json::{Value, json};

use super::{AgentRuntime, ChangeSource, Received};
use crate::graph_diff::GraphDiff;
use crate::model::{Graph, LimitKind, Runtime};

#[derive(Clone, Copy, Debug)]
enum Shape {
    /// `changes`: the diffs an editor made.
    New,
    /// `graph` and `seen_rev`.
    Old,
}

const SHAPES: [Shape; 2] = [Shape::New, Shape::Old];

/// A backend with three agents `a` (1, may spawn), `b` (2), `c` (3) and the edge b → c.
fn backend() -> (AgentRuntime, [u64; 3]) {
    let mut g = Graph::default();
    let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
    let b = g.add_agent(Runtime::ClaudeCli, 0., 100.);
    let c = g.add_agent(Runtime::ClaudeCli, 0., 200.);
    g.node_mut(a).unwrap().allow_spawn = true;
    g.node_mut(a).unwrap().name = "alpha".into();
    g.node_mut(b).unwrap().name = "beta".into();
    g.node_mut(c).unwrap().name = "gamma".into();
    g.add_edge(b, c).unwrap();
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    (rt, [a, b, c])
}

/// An agent (or the app) changes the graph.
fn by_agent(rt: &AgentRuntime, edit: impl FnOnce(&mut Graph)) {
    rt.lock()
        .change_graph(ChangeSource::agent(1), |g| {
            edit(g);
            Ok::<_, ()>(())
        })
        .unwrap();
}

fn graph_of(rt: &AgentRuntime) -> (Graph, u64) {
    let s = rt.lock();
    (s.graph.clone(), s.graph_rev)
}

fn edited(base: &Graph, edit: impl FnOnce(&mut Graph)) -> Graph {
    let mut g = base.clone();
    edit(&mut g);
    g
}

fn diff(base: &Graph, edit: impl FnOnce(&mut Graph)) -> GraphDiff {
    GraphDiff::between(base, &edited(base, edit)).expect("the edit changes something")
}

/// What an editor of that shape sends after turning `base` (the graph it received at `seen`)
/// into `after`; the merged graph it gets back.
fn save(rt: &AgentRuntime, shape: Shape, save_id: &str, base: &Graph, seen: u64, after: &Graph) -> Graph {
    match shape {
        Shape::New => {
            let d = GraphDiff::between(base, after).expect("something changed");
            let out = rt.apply_editor_changes(&[(save_id.to_string(), d)]).unwrap();
            assert!(out.results[0].ok, "{:?}", out.results[0]);
            out.graph
        }
        Shape::Old => rt.apply_editor_received(Received::Json(&serde_json::to_value(after).unwrap()), seen).unwrap().0,
    }
}

fn shape_of(g: &Graph) -> Value {
    json!([g.nodes, g.groups, g.edges])
}

fn name_of(g: &Graph, id: u64) -> String {
    g.node(id).unwrap().name.clone()
}

#[test]
fn what_agents_changed_stays_when_an_editor_that_knows_nothing_of_it_saves_a_move() {
    for shape in SHAPES {
        let (rt, [a, b, c]) = backend();
        let (known, seen) = graph_of(&rt);
        by_agent(&rt, |g| {
            g.node_mut(a).unwrap().system_prompt = "new instructions".into();
            g.add_edge(a, b).unwrap();
            g.edges.retain(|e| !(e.from == b && e.to == c));
        });
        let after = edited(&known, |g| g.node_mut(c).unwrap().x = 50.);
        let merged = save(&rt, shape, "s1", &known, seen, &after);
        assert_eq!(merged.node(c).unwrap().x, 50., "{shape:?}: the move");
        assert_eq!(merged.node(a).unwrap().system_prompt, "new instructions", "{shape:?}: the prompt");
        assert!(merged.edges.iter().any(|e| e.from == a && e.to == b), "{shape:?}: the new edge");
        assert!(!merged.edges.iter().any(|e| e.from == b && e.to == c), "{shape:?}: the deleted edge");
        assert_eq!(merged.nodes.len(), 3);
    }
}

#[test]
fn the_later_save_wins_a_field_and_different_limits_both_stay() {
    for shape in SHAPES {
        let (rt, [a, ..]) = backend();
        let (known, seen) = graph_of(&rt);
        let first = edited(&known, |g| {
            g.node_mut(a).unwrap().name = "one".into();
            g.limits.set_value(LimitKind::Nodes, 7);
        });
        let second = edited(&known, |g| {
            g.node_mut(a).unwrap().name = "two".into();
            g.limits.set_value(LimitKind::TotalTurns, 9);
        });
        save(&rt, shape, "s1", &known, seen, &first);
        let merged = save(&rt, shape, "s2", &known, seen, &second);
        assert_eq!(name_of(&merged, a), "two", "{shape:?}");
        assert_eq!(merged.limits.get(LimitKind::TotalTurns), 9, "{shape:?}: the second editor's limit");
        match shape {
            Shape::New => assert_eq!(merged.limits.get(LimitKind::Nodes), 7, "the first editor's limit stays"),
            // An old editor sends every value it holds; where it differs from what the other
            // editor saved, the later save wins, as it always did.
            Shape::Old => assert_eq!(merged.limits.get(LimitKind::Nodes), known.limits.get(LimitKind::Nodes)),
        }
    }
}

#[test]
fn an_edge_that_would_close_a_cycle_is_left_out_and_counted() {
    let (rt, [a, b, _]) = backend();
    let (known, _) = graph_of(&rt);
    by_agent(&rt, |g| g.add_edge(a, b).unwrap());
    let d = diff(&known, |g| g.add_edge(b, a).unwrap());
    let out = rt.apply_editor_changes(&[("s1".into(), d)]).unwrap();
    assert!(out.results[0].ok);
    assert_eq!(out.results[0].skipped, 1);
    assert!(!out.graph.edges.iter().any(|e| e.from == b && e.to == a));
    assert!(out.graph.edges.iter().any(|e| e.from == a && e.to == b));
}

#[test]
fn a_refused_diff_among_three_leaves_the_others_applied_and_both_graphs_equal() {
    let (rt, [a, b, c]) = backend();
    let (known, _) = graph_of(&rt);
    let d1 = diff(&known, |g| g.node_mut(a).unwrap().x = 10.);
    let d2 = diff(&known, |g| g.node_mut(b).unwrap().name = "gamma".into());
    let d3 = diff(&known, |g| g.node_mut(c).unwrap().x = 30.);
    let out = rt.apply_editor_changes(&[("1".into(), d1.clone()), ("2".into(), d2), ("3".into(), d3.clone())]).unwrap();
    let ok: Vec<bool> = out.results.iter().map(|r| r.ok).collect();
    assert_eq!(ok, [true, false, true]);
    assert!(out.results[1].error.is_some());
    // An editor drops the refused one and has what the backend has.
    let mut client = known.clone();
    d1.apply(&mut client);
    d3.apply(&mut client);
    assert_eq!(shape_of(&client), shape_of(&out.graph));
    // Its next edit is saved.
    let d4 = diff(&client, |g| g.node_mut(a).unwrap().x = 99.);
    let next = rt.apply_editor_changes(&[("4".into(), d4)]).unwrap();
    assert!(next.results[0].ok);
    assert_eq!(next.graph.node(a).unwrap().x, 99.);
}

#[test]
fn a_save_that_was_applied_is_answered_again_not_applied_twice() {
    let (rt, [a, ..]) = backend();
    let (known, _) = graph_of(&rt);
    let d = diff(&known, |g| {
        g.add_agent(Runtime::ClaudeCli, 5., 5.);
    });
    let first = rt.apply_editor_changes(&[("same".into(), d.clone())]).unwrap();
    let rev = first.rev;
    by_agent(&rt, |g| g.node_mut(a).unwrap().system_prompt = "later".into());
    let again = rt.apply_editor_changes(&[("same".into(), d)]).unwrap();
    assert_eq!(first.results[0], again.results[0]);
    assert_eq!(again.graph.nodes.len(), 4, "not added twice");
    assert_eq!(again.rev, rev + 1, "only the agent's change moved the revision");
}

#[test]
fn two_editors_and_an_agent_create_at_once_with_their_own_ids_and_a_resend_adds_nothing() {
    let (rt, [a, ..]) = backend();
    let (known, _) = graph_of(&rt);
    let first_range = rt.reserve_ids().unwrap();
    let second_range = rt.reserve_ids().unwrap();
    assert!(second_range >= first_range + super::RESERVED_IDS);
    let make = |start: u64| {
        diff(&known, |g| {
            g.next_id_hint = start;
            let id = g.add_agent(Runtime::ClaudeCli, 1., 1.);
            assert_eq!(id, start);
            g.node_mut(id).unwrap().name = "newcomer".into();
        })
    };
    let spawned =
        rt.tool_spawn_node(a, &json!({"name":"newcomer","description":"work"})).unwrap()["id"].as_u64().unwrap();
    let one = rt.apply_editor_changes(&[("e1".into(), make(first_range))]).unwrap();
    let two = rt.apply_editor_changes(&[("e2".into(), make(second_range))]).unwrap();
    assert_eq!(one.results[0].renamed.len(), 1, "the editor's newcomer gets a number");
    assert_eq!(two.results[0].renamed.len(), 1);
    let (g, _) = graph_of(&rt);
    assert_eq!(g.nodes.len(), 6);
    let mut ids: Vec<u64> = g.nodes.iter().map(|n| n.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 6, "{ids:?}");
    assert!([first_range, second_range, spawned].iter().all(|id| g.node(*id).is_some()));
    let mut names: Vec<_> = g.nodes.iter().map(|n| n.name.clone()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 6, "every name is its own");
    // The first editor sends its save again after losing the answer.
    let again = rt.apply_editor_changes(&[("e1".into(), make(first_range))]).unwrap();
    assert_eq!(again.results[0], one.results[0]);
    assert_eq!(again.graph.nodes.len(), 6);
}

#[test]
fn reserved_ids_are_not_given_out_again_after_a_restart() {
    let (rt, _) = backend();
    let first = rt.reserve_ids().unwrap();
    let (graph, _) = graph_of(&rt);
    let saved = rt.snapshot(&graph);
    let restarted = AgentRuntime::inert();
    restarted.load_inner_at(&saved, false, 10);
    let second = restarted.reserve_ids().unwrap();
    assert!(second >= first + super::RESERVED_IDS, "{first} {second}");
}

#[test]
fn an_old_editor_that_saves_late_leaves_the_agents_newest_values() {
    let (rt, [a, _, c]) = backend();
    let (known, seen) = graph_of(&rt);
    by_agent(&rt, |g| g.node_mut(a).unwrap().system_prompt = "v1".into());
    by_agent(&rt, |g| g.node_mut(c).unwrap().description = "other".into());
    by_agent(&rt, |g| g.node_mut(a).unwrap().system_prompt = "v10".into());
    let late = edited(&known, |g| g.node_mut(c).unwrap().x = 77.);
    let merged = save(&rt, Shape::Old, "", &known, seen, &late);
    assert_eq!(merged.node(a).unwrap().system_prompt, "v10");
    assert_eq!(merged.node(c).unwrap().description, "other");
    assert_eq!(merged.node(c).unwrap().x, 77.);
}

#[test]
fn an_old_editor_that_leaves_a_key_out_changes_nothing_but_the_default_models_it_removed() {
    let (rt, [a, ..]) = backend();
    by_agent(&rt, |g| {
        g.default_models.insert(Runtime::ClaudeCli, "sonnet".into());
        g.default_models.insert(Runtime::CodexCli, "gpt".into());
    });
    let (known, seen) = graph_of(&rt);
    let mut raw = serde_json::to_value(&known).unwrap();
    raw["default_models"].as_object_mut().unwrap().remove("ClaudeCli");
    raw["nodes"][0].as_object_mut().unwrap().remove("allow_spawn");
    raw["nodes"][0]["x"] = json!(12.0);
    raw["limits"].as_object_mut().unwrap().remove("max_nodes");
    let (merged, _) = rt.apply_editor_received(Received::Json(&raw), seen).unwrap();
    assert!(!merged.default_models.contains_key(&Runtime::ClaudeCli), "a removed default stays removed");
    assert!(merged.default_models.contains_key(&Runtime::CodexCli));
    assert!(merged.node(a).unwrap().allow_spawn, "the key it doesn't know is not 'off'");
    assert_eq!(merged.node(a).unwrap().x, 12.);
    assert_eq!(merged.limits.get(LimitKind::Nodes), known.limits.get(LimitKind::Nodes));
    // A section it doesn't know at all is not touched.
    let mut bare = serde_json::to_value(&merged).unwrap();
    bare.as_object_mut().unwrap().remove("limits");
    let rev = graph_of(&rt).1;
    let (again, _) = rt.apply_editor_received(Received::Json(&bare), rev).unwrap();
    assert_eq!(again.limits.get(LimitKind::Nodes), known.limits.get(LimitKind::Nodes));
}

#[test]
fn an_old_editors_number_that_an_agent_took_gets_a_new_one_and_a_resend_adds_no_third() {
    let (rt, [a, ..]) = backend();
    let (known, seen) = graph_of(&rt);
    let spawned =
        rt.tool_spawn_node(a, &json!({"name":"agent-made","description":"work"})).unwrap()["id"].as_u64().unwrap();
    let mut mine = known.clone();
    let id = mine.add_agent(Runtime::ClaudeCli, 5., 5.);
    assert_eq!(id, spawned, "the editor made up the same number");
    mine.node_mut(id).unwrap().name = "editor-made".into();
    let (first, _) = rt.apply_editor_received(Received::Json(&serde_json::to_value(&mine).unwrap()), seen).unwrap();
    assert_eq!(first.nodes.len(), 5);
    assert_eq!(name_of(&first, spawned), "agent-made");
    let theirs = first.nodes.iter().find(|n| n.name == "editor-made").unwrap().id;
    assert_ne!(theirs, spawned);
    // The same save again, then the node edited and saved again.
    let (second, _) = rt.apply_editor_received(Received::Json(&serde_json::to_value(&mine).unwrap()), seen).unwrap();
    assert_eq!(second.nodes.len(), 5, "no third agent");
    mine.node_mut(id).unwrap().description = "edited".into();
    let (third, _) = rt.apply_editor_received(Received::Json(&serde_json::to_value(&mine).unwrap()), seen).unwrap();
    assert_eq!(third.nodes.len(), 5);
    assert_eq!(third.node(theirs).unwrap().description, "edited");
    assert_eq!(third.node(spawned).unwrap().description, "work");
}

#[test]
fn an_editor_that_saw_the_agents_number_moves_the_agents_agent_and_not_the_editors_own() {
    let (rt, [a, ..]) = backend();
    let (known, seen) = graph_of(&rt);
    let spawned =
        rt.tool_spawn_node(a, &json!({"name":"agent-made","description":"work"})).unwrap()["id"].as_u64().unwrap();
    let (with_spawned, seen_spawned) = graph_of(&rt);
    // Editor 1 hadn't seen it and made the same number.
    let mut one = known.clone();
    let id = one.add_agent(Runtime::ClaudeCli, 5., 5.);
    assert_eq!(id, spawned);
    one.node_mut(id).unwrap().name = "editor-one".into();
    let (merged, _) = rt.apply_editor_received(Received::Json(&serde_json::to_value(&one).unwrap()), seen).unwrap();
    let theirs = merged.nodes.iter().find(|n| n.name == "editor-one").unwrap().id;
    // Editor 2 had seen the agent's agent, and moves it.
    let moved = edited(&with_spawned, |g| g.node_mut(spawned).unwrap().x = 321.);
    let (after, _) =
        rt.apply_editor_received(Received::Json(&serde_json::to_value(&moved).unwrap()), seen_spawned).unwrap();
    assert_eq!(after.node(spawned).unwrap().x, 321., "the agent's agent moved");
    assert_ne!(after.node(theirs).unwrap().x, 321., "the other editor's agent didn't");
    assert_eq!(after.nodes.len(), 5);
}

#[test]
fn an_old_editor_neither_removes_what_it_never_had_nor_keeps_what_it_deleted() {
    let (rt, [a, b, _]) = backend();
    let (known, seen) = graph_of(&rt);
    // The editor adds an agent and saves; it then gets a graph without it and saves something else.
    let added = edited(&known, |g| {
        g.add_agent(Runtime::ClaudeCli, 9., 9.);
    });
    let new_id = added.nodes.last().unwrap().id;
    let (merged, rev) = rt.apply_editor_received(Received::Json(&serde_json::to_value(&added).unwrap()), seen).unwrap();
    assert!(merged.node(new_id).is_some());
    let stale = edited(&known, |g| g.node_mut(a).unwrap().x = 4.);
    let (merged, rev2) =
        rt.apply_editor_received(Received::Json(&serde_json::to_value(&stale).unwrap()), seen).unwrap();
    assert!(rev2 >= rev);
    assert!(merged.node(new_id).is_some(), "the agent it added stays");
    // What it deletes itself is deleted.
    let current = merged.clone();
    let without_b = edited(&current, |g| g.remove_node(b));
    let (merged, _) =
        rt.apply_editor_received(Received::Json(&serde_json::to_value(&without_b).unwrap()), rev2).unwrap();
    assert!(merged.node(b).is_none());
    assert!(merged.node(new_id).is_some());
}

#[test]
fn without_history_back_to_what_the_editor_saw_nothing_is_deleted_and_agents_creations_stay() {
    let (rt, [a, ..]) = backend();
    let spawned =
        rt.tool_spawn_node(a, &json!({"name":"agent-made","description":"work"})).unwrap()["id"].as_u64().unwrap();
    // A restart: the history is gone.
    let (graph, _) = graph_of(&rt);
    let saved = rt.snapshot(&graph);
    let restarted = AgentRuntime::inert();
    restarted.load_inner_at(&saved, false, 10);
    let (current, rev) = graph_of(&restarted);
    // An editor that never saw the agent's agent saves, with a value of its own and one agent less.
    let theirs = edited(&current, |g| {
        g.remove_node(spawned);
        g.node_mut(a).unwrap().x = 8.;
    });
    let (merged, _) = restarted
        .apply_editor_received(Received::Json(&serde_json::to_value(&theirs).unwrap()), rev.saturating_sub(1))
        .unwrap();
    assert!(merged.node(spawned).is_some(), "an agent's agent doesn't vanish");
    assert_eq!(merged.node(a).unwrap().x, 8., "its value stands where it has one");
}

#[test]
fn an_old_editors_save_does_not_delete_what_a_new_editor_made_from_a_reserved_range() {
    for typed in [false, true] {
        let (rt, [a, ..]) = backend();
        // A new editor reserves ids 4.. and the graph's next number moves past them.
        let start = rt.reserve_ids().unwrap();
        let (seen_graph, seen) = graph_of(&rt);
        assert!(seen_graph.next_id() > start + 50);
        // The new editor makes agent `start`; the old editor has not seen it.
        let (known, _) = graph_of(&rt);
        let make = diff(&known, |g| {
            g.next_id_hint = start;
            let id = g.add_agent(Runtime::ClaudeCli, 3., 3.);
            assert_eq!(id, start);
            g.node_mut(id).unwrap().name = "from-new-editor".into();
        });
        let out = rt.apply_editor_changes(&[("n1".into(), make)]).unwrap();
        assert!(out.results[0].ok);
        // The old editor saves a move, based on the graph from before it.
        let moved = edited(&seen_graph, |g| g.node_mut(a).unwrap().x = 9.);
        let merged = if typed {
            rt.apply_editor_received(Received::Typed(&moved), seen).unwrap().0
        } else {
            rt.apply_editor_received(Received::Json(&serde_json::to_value(&moved).unwrap()), seen).unwrap().0
        };
        assert!(merged.node(start).is_some(), "typed={typed}: the agent a newer editor made stays");
        assert_eq!(merged.node(a).unwrap().x, 9.);
        // What the old editor deletes itself, it does delete.
        let (now, now_rev) = graph_of(&rt);
        let without_a = edited(&now, |g| g.remove_node(a));
        let (merged, _) =
            rt.apply_editor_received(Received::Json(&serde_json::to_value(&without_a).unwrap()), now_rev).unwrap();
        assert!(merged.node(a).is_none());
        assert!(merged.node(start).is_some());
    }
}

#[test]
fn after_a_restart_an_old_editors_number_that_an_agent_took_still_gets_a_new_one() {
    let (rt, [a, ..]) = backend();
    let (graph, seen) = graph_of(&rt);
    let saved = rt.snapshot(&graph);
    let restarted = AgentRuntime::inert();
    restarted.load_inner_at(&saved, false, 10);
    assert!(restarted.lock().graph_rev > seen);
    // The editor has not received the new graph yet; an agent makes agent 4.
    let spawned = restarted.tool_spawn_node(a, &json!({"name":"agent-made","description":"work"})).unwrap()["id"]
        .as_u64()
        .unwrap();
    let mut mine = graph.clone();
    let id = mine.add_agent(Runtime::ClaudeCli, 5., 5.);
    assert_eq!(id, spawned);
    mine.node_mut(id).unwrap().name = "editor-made".into();
    let (first, _) =
        restarted.apply_editor_received(Received::Json(&serde_json::to_value(&mine).unwrap()), seen).unwrap();
    assert_eq!(first.nodes.len(), 5);
    assert_eq!(first.node(spawned).unwrap().name, "agent-made", "the agent's node keeps its settings");
    assert!(first.nodes.iter().any(|n| n.name == "editor-made"));
    // The same save again adds nothing.
    let (second, _) =
        restarted.apply_editor_received(Received::Json(&serde_json::to_value(&mine).unwrap()), seen).unwrap();
    assert_eq!(second.nodes.len(), 5);
}

#[test]
fn a_diff_carries_the_edited_fields_not_the_whole_agent_and_the_history_has_a_byte_limit() {
    let (rt, [a, b, _]) = backend();
    by_agent(&rt, |g| g.node_mut(a).unwrap().system_prompt = "x".repeat(1 << 20));
    let (known, _) = graph_of(&rt);
    let d = diff(&known, |g| g.node_mut(a).unwrap().description = "one line".into());
    let size = serde_json::to_vec(&d).unwrap().len();
    assert!(size < 20_000, "{size}");
    // And it does the same as a diff of the whole agent did.
    let mut other = known.clone();
    other.node_mut(a).unwrap().system_prompt = "changed meanwhile".into();
    d.apply(&mut other);
    assert_eq!(other.node(a).unwrap().description, "one line");
    assert_eq!(other.node(a).unwrap().system_prompt, "changed meanwhile");
    let mut back = other.clone();
    d.inverse().apply(&mut back);
    assert_eq!(back.node(a).unwrap().description, known.node(a).unwrap().description);
    // A 400 MB history cannot happen.
    for round in 0..200 {
        by_agent(&rt, |g| g.node_mut(a).unwrap().description = format!("round {round}"));
    }
    let bytes: usize =
        rt.lock().graph_history.entries().iter().map(|e| serde_json::to_vec(&e.diff).unwrap().len()).sum();
    assert!(bytes < 1_000_000, "{bytes}");
    // Big things made over and over are kept to the limit, newest first.
    for round in 0..40 {
        by_agent(&rt, |g| {
            g.node_mut(b).unwrap().system_prompt = format!("{round}{}", "y".repeat(2 << 20));
        });
    }
    let s = rt.lock();
    let kept: usize = s.graph_history.entries().iter().map(|e| serde_json::to_vec(&e.diff).unwrap().len()).sum();
    assert!(kept <= super::graph_change::MAX_GRAPH_HISTORY_BYTES + (5 << 20), "{kept}");
    assert!(s.graph_history.entries().len() < 40);
    assert_eq!(s.graph_history.entries().back().unwrap().rev, s.graph_rev);
    assert!(s.graph_history.is_too_old(0));
}

/// The edit-graph switch goes on from an editor's save of either shape (also over HTTP:
/// `PUT /graph`), and an editor that doesn't know the field (0.3.0) leaves it on
/// (docs/graph-edit-mcp-spec.md 2, stage 2 test 13).
#[test]
fn the_edit_graph_switch_goes_on_from_a_save_and_an_old_editor_leaves_it_on() {
    for shape in SHAPES {
        let (rt, [a, b, _]) = backend();
        let (known, seen) = graph_of(&rt);
        assert!(!known.node(a).unwrap().allow_edit_graph, "off by default");
        let on = edited(&known, |g| g.node_mut(a).unwrap().allow_edit_graph = true);
        let merged = save(&rt, shape, "on", &known, seen, &on);
        assert!(merged.node(a).unwrap().allow_edit_graph, "{shape:?}");
        assert!(rt.tools_for(a).contains(&"edit_graph"), "{shape:?}");

        // An old editor's whole graph without the field: still on.
        let (known, seen) = graph_of(&rt);
        let mut raw = serde_json::to_value(&known).unwrap();
        for node in raw["nodes"].as_array_mut().unwrap() {
            node.as_object_mut().unwrap().remove("allow_edit_graph");
        }
        raw["nodes"][1]["description"] = json!("renamed by an old editor");
        let (merged, _) = rt.apply_editor_received(Received::Json(&raw), seen).unwrap();
        assert!(merged.node(a).unwrap().allow_edit_graph, "{shape:?}");
        assert_eq!(merged.node(b).unwrap().description, "renamed by an old editor");
        assert!(
            serde_json::to_value(merged.node(b).unwrap()).unwrap()["allow_edit_graph"] == json!(false),
            "always written"
        );
    }
}
