use super::*;
use serde_json::json;

#[test]
fn unlimited_fields_survive_serialization() {
    let written = json!({
        "limits": {
            "max_nodes": UNLIMITED, "max_nodes_before": 34,
            "max_children": UNLIMITED, "max_children_before": 12,
            "max_depth": UNLIMITED, "max_depth_before": 0,
            "max_total_turns": UNLIMITED, "max_total_turns_before": 500
        },
        "nodes": [{"id":1,"max_turns":UNLIMITED,"max_turns_before":42}],
        "groups": [{"id":2,"max_turns":UNLIMITED,"max_turns_before":90}]
    });
    let graph: Graph = serde_json::from_value(written.clone()).unwrap();
    let saved = serde_json::to_value(&graph).unwrap();
    for field in ["max_nodes", "max_children", "max_depth", "max_total_turns"] {
        assert_eq!(saved["limits"][field], written["limits"][field]);
        assert_eq!(saved["limits"][format!("{field}_before")], written["limits"][format!("{field}_before")]);
    }
    for field in ["nodes", "groups"] {
        assert_eq!(saved[field][0]["max_turns_before"], written[field][0]["max_turns_before"]);
    }
}

const KINDS: [LimitKind; 4] = [LimitKind::Nodes, LimitKind::Children, LimitKind::Depth, LimitKind::TotalTurns];

#[test]
fn set_value_clears_unlimited_restore_fields_and_only_sets_finite_values() {
    for kind in KINDS {
        for value in [0, 1, 34, 10_000, 10_001, UNLIMITED] {
            let mut limits = Limits::default();
            limits.set_value(kind, 34);
            limits.set_unlimited(kind, true);
            assert_eq!(limits.restore_value(kind), 34);
            limits.set_value(kind, value);
            assert!(limits.slot(kind).1.is_none(), "{kind:?}, value {value}");
            assert!(!limits.is_unlimited(kind));
            assert_eq!(limits.get(kind), value.clamp(if kind == LimitKind::Depth { 0 } else { 1 }, 10_000));
            let saved = serde_json::to_value(limits).unwrap();
            assert!(saved.as_object().unwrap().keys().all(|key| !key.ends_with("_before")));
        }
    }
}

#[test]
fn unlimited_toggles_restore_clamp_and_preserve_each_previous_value() {
    for kind in KINDS {
        let mut limits = Limits::default();
        limits.set_value(kind, 34);
        limits.set_unlimited(kind, true);
        assert!(limits.is_unlimited(kind));
        assert_eq!(limits.restore_value(kind), 34);
        limits.set_unlimited(kind, true);
        assert_eq!(limits.restore_value(kind), 34);
        limits.set_unlimited(kind, false);
        assert_eq!(limits.get(kind), 34);
        limits.set_unlimited(kind, false);
        assert_eq!(limits.get(kind), 34);
        let json = serde_json::to_value(limits).unwrap();
        assert!(!json.as_object().unwrap().keys().any(|key| key.ends_with("_before")));
        limits.set_value(kind, 10_000);
        limits.set_value(kind, limits.get(kind).saturating_add(1));
        assert_eq!(limits.get(kind), 10_000);
        assert!(!limits.is_unlimited(kind));
        limits.set_value(kind, UNLIMITED);
        assert_eq!(limits.get(kind), 10_000);
        limits.set_value(kind, 0);
        assert_eq!(limits.get(kind), if kind == LimitKind::Depth { 0 } else { 1 });
        for before in [None, Some(10_001), Some(UNLIMITED)] {
            let (value, slot) = limits.slot(kind);
            *value = UNLIMITED;
            *slot = before;
            limits.set_unlimited(kind, false);
            assert_eq!(limits.get(kind), Limits::fallback(kind));
        }
    }
    let mut limits = Limits::default();
    limits.set_value(LimitKind::Depth, 0);
    limits.set_unlimited(LimitKind::Depth, true);
    limits.set_unlimited(LimitKind::Depth, false);
    assert_eq!(limits.max_depth, 0);
}

#[test]
fn unlimited_agent_and_group_turn_toggles_restore_or_use_defaults() {
    let mut agent = AgentNode { max_turns: 34, ..Default::default() };
    let mut group = Group { max_turns: 34, ..Default::default() };
    agent.set_turns_unlimited(true);
    group.set_turns_unlimited(true);
    agent.set_turns_unlimited(true);
    group.set_turns_unlimited(true);
    assert!(agent.turns_unlimited() && group.turns_unlimited());
    assert_eq!((agent.turns_restore_value(), group.turns_restore_value()), (34, 34));
    agent.set_turns_unlimited(false);
    group.set_turns_unlimited(false);
    assert_eq!((agent.max_turns, group.max_turns), (34, 34));
    assert_eq!((agent.max_turns_before, group.max_turns_before), (None, None));
    for before in [None, Some(0), Some(1_001), Some(UNLIMITED)] {
        agent.max_turns = UNLIMITED;
        group.max_turns = UNLIMITED;
        agent.max_turns_before = before;
        group.max_turns_before = before;
        agent.set_turns_unlimited(false);
        group.set_turns_unlimited(false);
        assert_eq!((agent.max_turns, group.max_turns), (30, 60));
    }
    for before in [1, 1_000] {
        agent.max_turns_before = Some(before);
        group.max_turns_before = Some(before);
        assert_eq!((agent.turns_restore_value(), group.turns_restore_value()), (before, before));
    }
}

#[test]
fn unlimited_old_files_keep_defaults_and_zero_depth_without_new_fields() {
    let graph: Graph = serde_json::from_value(json!({
        "limits":{"max_depth":0,"unknown_future_field":true},
        "nodes":[{"id":1,"max_turns":9}], "groups":[{"id":2}]
    }))
    .unwrap();
    assert_eq!(
        (graph.limits.max_nodes, graph.limits.max_children, graph.limits.max_depth, graph.limits.max_total_turns),
        (UNLIMITED, UNLIMITED, 0, UNLIMITED)
    );
    assert_eq!((graph.nodes[0].max_turns, graph.groups[0].max_turns), (9, UNLIMITED));
    assert_eq!((graph.nodes[0].max_turns_before, graph.groups[0].max_turns_before), (None, None));
    let saved = serde_json::to_value(graph).unwrap();
    assert!(saved["limits"].as_object().unwrap().keys().all(|key| !key.ends_with("_before")));
    assert!(saved["nodes"][0].get("max_turns_before").is_none());
    assert!(saved["groups"][0].get("max_turns_before").is_none());
}

#[test]
fn unlimited_legacy_reader_drops_restore_values_but_preserves_numeric_caps() {
    #[derive(Serialize, Deserialize)]
    struct LegacyLimits {
        max_nodes: u32,
        max_children: u32,
        max_depth: u32,
        max_total_turns: u32,
    }
    #[derive(Serialize, Deserialize)]
    struct LegacyTurns {
        max_turns: u32,
    }
    #[derive(Serialize, Deserialize)]
    struct LegacyGraph {
        limits: LegacyLimits,
        nodes: Vec<LegacyTurns>,
        groups: Vec<LegacyTurns>,
    }
    let mut graph = Graph::default();
    graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.groups.push(Group::default());
    for kind in KINDS {
        graph.limits.set_unlimited(kind, true);
    }
    graph.nodes[0].set_turns_unlimited(true);
    graph.groups[0].set_turns_unlimited(true);
    let legacy: LegacyGraph = serde_json::from_value(serde_json::to_value(graph).unwrap()).unwrap();
    let mut restored: Graph = serde_json::from_value(serde_json::to_value(legacy).unwrap()).unwrap();
    for kind in KINDS {
        assert!(restored.limits.is_unlimited(kind));
        restored.limits.set_unlimited(kind, false);
        assert_eq!(restored.limits.get(kind), Limits::fallback(kind));
    }
    assert!(restored.nodes[0].turns_unlimited() && restored.groups[0].turns_unlimited());
    restored.nodes[0].set_turns_unlimited(false);
    restored.groups[0].set_turns_unlimited(false);
    assert_eq!((restored.nodes[0].max_turns, restored.groups[0].max_turns), (30, 60));
}

#[test]
fn unlimited_clone_create_graph_and_children_preserve_limits_and_restore_values() {
    let mut graph = Graph::default();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    let parent = graph.node_mut(caller).unwrap();
    parent.allow_spawn = true;
    parent.max_turns = 34;
    parent.set_turns_unlimited(true);
    for kind in KINDS {
        graph.limits.set_unlimited(kind, true);
    }
    let clone = graph.clone();
    assert_eq!(serde_json::to_value(&clone).unwrap(), serde_json::to_value(&graph).unwrap());
    let child = graph.spawn_child(caller, NewAgent { allow_spawn: Some(true), ..Default::default() }).unwrap();
    assert_eq!(
        (graph.node(child).unwrap().max_turns, graph.node(child).unwrap().max_turns_before),
        (UNLIMITED, Some(34))
    );
    let created = graph
        .new_graph(
            caller,
            NewGraph {
                agents: vec![NewAgent { name: Some("new-agent".into()), ..Default::default() }],
                groups: vec![NewGroup {
                    name: Some("team".into()),
                    members: vec![NewAgent { name: Some("member".into()), ..Default::default() }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(serde_json::to_value(created.limits).unwrap(), serde_json::to_value(graph.limits).unwrap());
    assert!(created.nodes.iter().all(|node| node.turns_unlimited() && node.max_turns_before == Some(34)));
    assert_eq!((created.groups[0].max_turns, created.groups[0].max_turns_before), (UNLIMITED, None));
    assert!(Limits::default().is_unlimited(LimitKind::TotalTurns));
    assert!(Graph::default().limits.is_unlimited(LimitKind::Nodes));
}

#[test]
fn unlimited_depth_does_not_reenable_spawn_permissions_and_depth_overflow_is_refused() {
    let mut graph = Graph::default();
    let parent = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(parent).unwrap().allow_spawn = true;
    graph.limits.max_depth = 1;
    let child = graph.spawn_child(parent, NewAgent { allow_spawn: Some(true), ..Default::default() }).unwrap();
    assert!(!graph.node(child).unwrap().allow_spawn);
    graph.limits.set_unlimited(LimitKind::Depth, true);
    assert!(graph.spawn_child(child, NewAgent::default()).unwrap_err().contains("allow_spawn is off"));
    graph.node_mut(parent).unwrap().spawn_depth = UNLIMITED;
    assert_eq!(graph.spawn_child(parent, NewAgent::default()).unwrap_err(), "creation depth limit reached");
    assert_eq!(graph.spawn_group(parent, NewGroup::default()).unwrap_err(), "creation depth limit reached");
}

#[test]
fn unlimited_disabling_node_cap_keeps_excess_agents_and_blocks_only_future_creation() {
    let mut graph = Graph::default();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(caller).unwrap().allow_spawn = true;
    graph.limits.set_value(LimitKind::Nodes, 1);
    graph.limits.set_unlimited(LimitKind::Nodes, true);
    let child = graph.spawn_child(caller, NewAgent::default()).unwrap();
    graph.limits.set_unlimited(LimitKind::Nodes, false);
    assert_eq!(graph.nodes.len(), 2);
    assert!(graph.node(child).is_some());
    assert_eq!(graph.spawn_child(caller, NewAgent::default()).unwrap_err(), "agent limit reached (1 live agents)");
}

/// Every cap starts unlimited however it is made, and turning "no limit" off without an earlier
/// number gives the numbers that used to be the defaults.
#[test]
fn every_new_cap_starts_unlimited_and_turns_off_to_the_old_default_numbers() {
    let limits = Limits::default();
    for kind in KINDS {
        assert!(limits.is_unlimited(kind), "{kind:?}");
    }
    let mut graph = Graph::default();
    let agent = graph.add_agent(Runtime::CodexCli, 0., 0.);
    let group = graph.add_group(GroupKind::Vector, 2, Runtime::Agy, 0., 0.);
    for node in &graph.nodes {
        assert!(node.turns_unlimited() && node.timeout_unlimited(), "{}", node.name);
        assert_eq!((node.max_turns_before, node.timeout_min_before), (None, None));
    }
    assert!(graph.group(group).unwrap().turns_unlimited());

    // A file without these fields (serde's defaults).
    let read: Graph = serde_json::from_value(json!({"nodes":[{"id":1}], "groups":[{"id":2}]})).unwrap();
    for kind in KINDS {
        assert!(read.limits.is_unlimited(kind), "{kind:?}");
    }
    assert!(read.nodes[0].turns_unlimited() && read.nodes[0].timeout_unlimited());
    assert!(read.groups[0].turns_unlimited());

    let mut limits = Limits::default();
    for (kind, number) in
        [(LimitKind::Nodes, 16), (LimitKind::Children, 4), (LimitKind::Depth, 2), (LimitKind::TotalTurns, 200)]
    {
        limits.set_unlimited(kind, false);
        assert_eq!(limits.get(kind), number, "{kind:?}");
    }
    let node = graph.node_mut(agent).unwrap();
    node.set_turns_unlimited(false);
    node.set_timeout_unlimited(false);
    assert_eq!((node.max_turns, node.timeout_min), (30, 30));
    let g = graph.group_mut(group).unwrap();
    g.set_turns_unlimited(false);
    assert_eq!(g.max_turns, 60);
}

/// Numbers already in a file stay as they are.
#[test]
fn saved_numbers_are_kept() {
    let graph: Graph = serde_json::from_value(json!({
        "limits":{"max_nodes":16,"max_children":4,"max_depth":2,"max_total_turns":200},
        "nodes":[{"id":1,"max_turns":30,"timeout_min":30}], "groups":[{"id":2,"max_turns":60}]
    }))
    .unwrap();
    assert_eq!(
        (graph.limits.max_nodes, graph.limits.max_children, graph.limits.max_depth, graph.limits.max_total_turns),
        (16, 4, 2, 200)
    );
    assert_eq!((graph.nodes[0].max_turns, graph.nodes[0].timeout_min, graph.groups[0].max_turns), (30, 30, 60));
}

#[test]
fn the_silence_timeout_turns_unlimited_and_back_like_the_turn_caps() {
    let mut node = AgentNode { timeout_min: 45, ..Default::default() };
    node.set_timeout_unlimited(true);
    node.set_timeout_unlimited(true); // again: the number is kept
    assert!(node.timeout_unlimited());
    assert_eq!((node.timeout_min_before, node.timeout_restore_value()), (Some(45), 45));
    let saved = serde_json::to_value(&node).unwrap();
    assert_eq!(saved["timeout_min"], json!(UNLIMITED));
    assert_eq!(saved["timeout_min_before"], json!(45));
    let mut node: AgentNode = serde_json::from_value(saved).unwrap();
    node.set_timeout_unlimited(false);
    assert_eq!((node.timeout_min, node.timeout_min_before), (45, None));
    assert!(serde_json::to_value(&node).unwrap().get("timeout_min_before").is_none());
    // An earlier number out of the field's range (1..=1440), or none: 30 minutes.
    for before in [None, Some(0), Some(1_441), Some(UNLIMITED)] {
        node.timeout_min = UNLIMITED;
        node.timeout_min_before = before;
        node.set_timeout_unlimited(false);
        assert_eq!(node.timeout_min, TIMEOUT_MIN_FALLBACK, "{before:?}");
    }
    node.timeout_min = UNLIMITED;
    node.timeout_min_before = Some(1_440);
    assert_eq!(node.timeout_restore_value(), 1_440);
}

/// Agents and groups an agent makes: a group without `max_turns` is unlimited, and a new agent
/// takes its maker's caps, as before.
#[test]
fn agents_and_groups_made_by_agents_start_unlimited_or_take_their_makers_caps() {
    let mut graph = Graph::default();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(caller).unwrap().allow_spawn = true;
    let child = graph.spawn_child(caller, NewAgent::default()).unwrap();
    let child = graph.node(child).unwrap();
    assert!(child.turns_unlimited() && child.timeout_unlimited());
    let (gid, members) = graph.spawn_group(caller, NewGroup::default()).unwrap();
    assert!(graph.group(gid).unwrap().turns_unlimited());
    assert!(members.iter().all(|m| graph.node(*m).unwrap().timeout_unlimited()));

    let maker = graph.node_mut(caller).unwrap();
    maker.max_turns = 12;
    maker.timeout_min = 45;
    maker.set_timeout_unlimited(true);
    let child = graph.spawn_child(caller, NewAgent::default()).unwrap();
    let child = graph.node(child).unwrap();
    assert_eq!((child.max_turns, child.timeout_min, child.timeout_min_before), (12, UNLIMITED, Some(45)));

    let made = graph
        .new_graph(
            caller,
            NewGraph {
                agents: vec![NewAgent { name: Some("a".into()), ..Default::default() }],
                groups: vec![NewGroup {
                    name: Some("team".into()),
                    members: vec![NewAgent { name: Some("m".into()), ..Default::default() }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .unwrap();
    assert!(made.groups[0].turns_unlimited());
    assert!(made.nodes.iter().all(|n| n.timeout_unlimited() && n.timeout_min_before == Some(45)));
}
