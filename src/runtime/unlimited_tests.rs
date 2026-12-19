use super::AgentRuntime;
use crate::model::{Graph, LimitKind, Runtime, UNLIMITED};

const KINDS: [LimitKind; 4] = [LimitKind::Nodes, LimitKind::Children, LimitKind::Depth, LimitKind::TotalTurns];

#[test]
fn unlimited_creation_rules_and_peer_tool_views_use_words_and_null() {
    let mut graph = Graph::default();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    let peer = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.add_edge(caller, peer).unwrap();
    graph.node_mut(caller).unwrap().allow_spawn = true;
    graph.node_mut(peer).unwrap().set_turns_unlimited(true);
    for kind in KINDS {
        graph.limits.set_unlimited(kind, true);
    }
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    let listed = rt.tool_list_peers(caller, false);
    assert!(listed["peers"][0]["max_turns"].is_null());
    let limits = listed["creation_limits"].as_str().expect("creators need current limits");
    for phrase in [
        "any number of live agents in total",
        "any number of live children each",
        "any depth",
        "No limit is not a goal: create only the agents the task needs.",
    ] {
        assert!(limits.contains(phrase), "{limits}");
    }
    let s = rt.lock();
    let prompt = s.system_text(s.graph.node(caller).unwrap());
    assert!(prompt.contains(limits));
    assert!(prompt.contains("turns/max_turns (null = no limit)"));
    assert!(!prompt.contains(&UNLIMITED.to_string()));
    drop(s);
    assert!(rt.tool_list_peers(peer, false).get("creation_limits").is_none());
}

#[test]
fn unlimited_spawn_group_tool_reports_null_but_keeps_numeric_graph_value() {
    let mut graph = Graph::default();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(caller).unwrap().allow_spawn = true;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    let group = rt.tool_spawn_group(caller, &serde_json::json!({"kind":"vector","max_turns":UNLIMITED})).unwrap();
    assert!(group["max_turns"].is_null());
    assert_eq!(rt.lock().graph.groups[0].max_turns, UNLIMITED);
}

fn limits_for_mask(mask: u8) -> crate::model::Limits {
    let mut limits =
        crate::model::Limits { max_nodes: 1, max_children: 1, max_depth: 1, max_total_turns: 1, ..Default::default() };
    for (bit, kind) in KINDS.into_iter().enumerate() {
        limits.set_unlimited(kind, mask & (1 << bit) != 0);
    }
    limits
}

#[test]
fn unlimited_all_sixteen_masks_preserve_creation_and_turn_checks() {
    use crate::model::{GroupKind, NewAgent, NewGraph, NewGroup};
    for mask in 0..16 {
        let nodes = mask & 1 != 0;
        let children = mask & 2 != 0;
        let depth = mask & 4 != 0;
        let turns = mask & 8 != 0;
        let mut graph = Graph { limits: limits_for_mask(mask), ..Default::default() };
        let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        let peer = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        graph.node_mut(caller).unwrap().allow_spawn = true;
        graph.node_mut(caller).unwrap().spawn_depth = 1;
        graph.node_mut(peer).unwrap().spawned_by = Some(caller);
        let child_result = graph.clone().spawn_child(caller, NewAgent::default());
        let group_result = graph.clone().spawn_group(caller, NewGroup::default());
        let common_error = if !depth {
            Some("creation depth limit reached (max depth 1)")
        } else if !nodes {
            Some("agent limit reached (1 live agents)")
        } else {
            None
        };
        if let Some(error) = common_error {
            assert_eq!(child_result.unwrap_err(), error, "mask {mask}");
            assert_eq!(group_result.unwrap_err(), error, "mask {mask}");
        } else if !children {
            assert_eq!(
                child_result.unwrap_err(),
                "you already have 1 live children (max 1); archive one with archive_node first"
            );
            assert_eq!(group_result.unwrap_err(), "creating 2 members would exceed your live children limit (1)");
        } else {
            assert!(child_result.is_ok() && group_result.is_ok(), "mask {mask}");
        }
        let new_result = graph.new_graph(
            caller,
            NewGraph {
                agents: ["a", "b"]
                    .into_iter()
                    .map(|name| NewAgent { name: Some(name.into()), ..Default::default() })
                    .collect(),
                ..Default::default()
            },
        );
        if !depth {
            assert_eq!(new_result.unwrap_err(), "creation depth limit reached (max depth 1)");
        } else if !nodes {
            assert_eq!(new_result.unwrap_err(), "2 agents are too many for one graph (max 1)");
        } else {
            assert!(new_result.is_ok(), "mask {mask}");
        }
        let mut growing = Graph { limits: limits_for_mask(mask), ..Default::default() };
        let gid = growing.add_group(GroupKind::Vector, 2, Runtime::ClaudeCli, 0., 0.);
        let member = growing.group(gid).unwrap().members[0];
        let grown = growing.grow_group(member, NewAgent::default());
        if nodes {
            assert!(grown.is_ok(), "mask {mask}");
        } else {
            assert_eq!(grown.unwrap_err(), "agent limit reached (1 live agents)");
        }
        let rt = AgentRuntime::inert();
        rt.sync_graph(&graph);
        let mut s = rt.lock();
        s.total_turns = 1;
        let check = super::scheduler::check_turn_budget(&s, caller, s.graph.node(caller).unwrap());
        assert_eq!(check.is_none(), turns, "mask {mask}: {check:?}");
        if !turns {
            assert_eq!(check.unwrap(), "전체 턴 상한(1)에 도달했어요");
        }
        let rules = s.creation_limits();
        assert_eq!(rules.contains("any number of live agents in total"), nodes);
        assert_eq!(rules.contains("any number of live children each"), children);
        assert_eq!(rules.contains("any depth"), depth);
        assert_eq!(rules.contains("No limit is not a goal"), nodes || children || depth);
        assert!(!rules.contains(&UNLIMITED.to_string()));
    }
}

#[test]
fn unlimited_node_and_group_turn_caps_are_independent_and_budgets_still_block() {
    use crate::model::GroupKind;
    for node_unlimited in [false, true] {
        for group_unlimited in [false, true] {
            let mut graph = Graph::default();
            graph.limits.set_unlimited(LimitKind::TotalTurns, true);
            let gid = graph.add_group(GroupKind::Array, 2, Runtime::ClaudeCli, 0., 0.);
            let member = graph.group(gid).unwrap().members[0];
            graph.node_mut(member).unwrap().set_turns_unlimited(node_unlimited);
            graph.group_mut(gid).unwrap().set_turns_unlimited(group_unlimited);
            let rt = AgentRuntime::inert();
            rt.sync_graph(&graph);
            let mut s = rt.lock();
            s.nodes.get_mut(&member).unwrap().turns = 30;
            s.group_turns.insert(gid, 60);
            s.total_turns = 200;
            let check = super::scheduler::check_turn_budget(&s, member, s.graph.node(member).unwrap());
            if !node_unlimited {
                assert!(check.unwrap().contains("의 턴 상한(30)"));
            } else if !group_unlimited {
                assert!(check.unwrap().contains("그룹"));
            } else {
                assert!(check.is_none());
            }
            s.graph.limits.max_tokens = 1;
            s.total_usage.input_tokens = 1;
            assert!(
                super::scheduler::check_turn_budget(&s, member, s.graph.node(member).unwrap())
                    .unwrap()
                    .contains("토큰 예산")
            );
            s.graph.limits.max_tokens = 0;
            s.graph.limits.max_cost_usd = 1.;
            s.total_usage.cost_usd = 1.;
            assert!(
                super::scheduler::check_turn_budget(&s, member, s.graph.node(member).unwrap())
                    .unwrap()
                    .contains("비용 예산")
            );
        }
    }
}

#[test]
fn unlimited_creation_limits_in_peer_listing_follow_current_graph_without_notices() {
    let mut graph = Graph::default();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(caller).unwrap().allow_spawn = true;
    graph.limits.set_value(LimitKind::Nodes, 16);
    graph.limits.set_value(LimitKind::Children, 4);
    graph.limits.set_value(LimitKind::Depth, 2);
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    assert_eq!(
        rt.tool_list_peers(caller, false)["creation_limits"],
        "Limits: 16 live agents in total, 4 live children each, depth 2."
    );
    graph.limits.set_unlimited(LimitKind::Children, true);
    rt.sync_graph(&graph);
    assert!(
        rt.tool_list_peers(caller, false)["creation_limits"]
            .as_str()
            .unwrap()
            .contains("any number of live children each")
    );
    assert!(rt.lock().nodes[&caller].notices.is_empty());
}

#[test]
fn unlimited_create_graph_tool_keeps_all_caps_and_restore_values() {
    use std::sync::{Arc, Mutex};
    let mut graph = Graph::default();
    let caller = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(caller).unwrap().allow_spawn = true;
    graph.node_mut(caller).unwrap().max_turns = 30;
    graph.node_mut(caller).unwrap().set_turns_unlimited(true);
    for kind in KINDS {
        graph.limits.set_unlimited(kind, true);
    }
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    let made = Arc::new(Mutex::new(Vec::new()));
    let kept = made.clone();
    rt.lock().create_graph = Some(Arc::new(move |_, graph| {
        kept.lock().unwrap().push(graph);
        Ok("created".into())
    }));
    rt.tool_create_graph(
        caller,
        &serde_json::json!({"name":"unlimited-team","agents":[{"name":"worker","description":"work"}]}),
    )
    .unwrap();
    let made = made.lock().unwrap();
    assert_eq!(serde_json::to_value(made[0].limits).unwrap(), serde_json::to_value(graph.limits).unwrap());
    assert!(made[0].nodes[0].turns_unlimited());
    assert_eq!(made[0].nodes[0].max_turns_before, Some(30));
}

#[test]
fn unlimited_mirror_decoding_keeps_numeric_sentinel_and_restore_fields() {
    let mut graph = Graph::default();
    graph.limits.set_value(LimitKind::Nodes, 16);
    for kind in KINDS {
        graph.limits.set_unlimited(kind, true);
    }
    let node = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(node).unwrap().max_turns = 34;
    graph.node_mut(node).unwrap().set_turns_unlimited(true);
    let mirror = AgentRuntime::inert();
    mirror.apply_test_mirror(&serde_json::json!({
        "version":1,"graph_rev":1,"graph":graph,"total_turns":12,"max_total_turns":UNLIMITED,
        "nodes":[{"id":node,"status":"idle","next_seq":0,"log":[]}],"requests":[]
    }));
    let s = mirror.lock();
    assert_eq!(s.max_total_turns, UNLIMITED);
    assert_eq!(s.total_turns, 12);
    for kind in KINDS {
        assert!(s.graph.limits.is_unlimited(kind));
    }
    assert_eq!(s.graph.limits.max_nodes_before, Some(16));
    assert_eq!(s.graph.node(node).unwrap().max_turns_before, Some(34));
}
