use std::collections::HashSet;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier, Mutex};

use serde_json::json;

use super::proc::ProcessTree;
use super::{AgentRuntime, Status};
use crate::model::{Graph, LimitKind, Runtime};

struct RunningProcess(Arc<Mutex<ProcessTree>>);

impl Drop for RunningProcess {
    fn drop(&mut self) {
        let mut process = self.0.lock().unwrap();
        process.kill().ok();
        process.wait().ok();
    }
}

#[test]
fn concurrent_http_and_agent_creation_keep_every_node_and_running_process() {
    let mut graph = Graph::default();
    for kind in [LimitKind::Nodes, LimitKind::Children, LimitKind::Depth] {
        graph.limits.set_unlimited(kind, true);
    }
    let parent = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(parent).unwrap().allow_spawn = true;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("sh");
        command.args(["-c", "read -r line"]);
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("cmd");
        command.args(["/C", "more"]);
        command
    };
    command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    super::proc::tree_command(&mut command);
    let running = RunningProcess(Arc::new(Mutex::new(ProcessTree::new(command.spawn().unwrap()))));
    {
        let mut s = rt.lock();
        let node = s.nodes.get_mut(&parent).unwrap();
        node.status = Status::Running;
        node.process = Some(running.0.clone());
    }
    let barrier = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|worker| {
            let rt = rt.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                (0..20)
                    .map(|index| {
                        let args = json!({"name":format!("worker-{worker}-{index}"),"description":"work"});
                        let value = if worker % 2 == 0 {
                            crate::remote::test_add_agent(&rt, &args, || {}).unwrap()
                        } else {
                            rt.tool_spawn_node(parent, &args).unwrap()
                        };
                        value["id"].as_u64().unwrap()
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let ids: Vec<_> = threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect();
    let s = rt.lock();
    assert_eq!(s.graph.nodes.len(), 161, "no creation may be overwritten by an older graph clone");
    assert_eq!(ids.iter().copied().collect::<HashSet<_>>().len(), 160);
    assert!(ids.iter().all(|id| s.graph.node(*id).is_some() && s.nodes.contains_key(id)));
    assert_eq!(s.nodes[&parent].status, Status::Running);
    assert!(s.nodes[&parent].kill_reason.is_none());
    assert!(running.0.lock().unwrap().try_wait().unwrap().is_none());
}

#[test]
fn an_agent_created_after_the_http_snapshot_keeps_its_running_process() {
    let mut graph = Graph::default();
    let parent = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(parent).unwrap().allow_spawn = true;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    let (snapshot, snapshot_ready) = std::sync::mpsc::channel();
    let (resume, resume_http) = std::sync::mpsc::channel();
    let http = rt.clone();
    let thread = std::thread::spawn(move || {
        crate::remote::test_add_agent(&http, &json!({"name":"http-agent"}), || {
            snapshot.send(()).unwrap();
            resume_http.recv().unwrap();
        })
        .unwrap()
    });
    snapshot_ready.recv().unwrap();
    let child = rt.tool_spawn_node(parent, &json!({"name":"running-agent","description":"work"})).unwrap()["id"]
        .as_u64()
        .unwrap();
    #[cfg(unix)]
    let mut command = {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read -r line"]);
        cmd
    };
    #[cfg(windows)]
    let mut command = {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "more"]);
        cmd
    };
    command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    super::proc::tree_command(&mut command);
    let running = RunningProcess(Arc::new(Mutex::new(ProcessTree::new(command.spawn().unwrap()))));
    {
        let mut s = rt.lock();
        let node = s.nodes.get_mut(&child).unwrap();
        node.status = Status::Running;
        node.process = Some(running.0.clone());
    }
    resume.send(()).unwrap();
    thread.join().unwrap();
    let s = rt.lock();
    assert!(s.graph.node(child).is_some(), "the HTTP snapshot must not erase a subsequently spawned agent");
    assert!(s.nodes.contains_key(&child));
    assert_eq!(s.nodes[&child].status, Status::Running);
    assert!(running.0.lock().unwrap().try_wait().unwrap().is_none());
}

#[test]
fn saved_projects_keep_the_runtime_revision() {
    let rt = AgentRuntime::inert();
    let mut graph = Graph::default();
    graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    rt.apply_editor_graph(&mut graph, 0).unwrap();
    let saved = rt.snapshot(&graph);
    assert_eq!(serde_json::to_value(saved).unwrap()["rev"].as_u64(), Some(rt.lock().graph_rev));
}

#[test]
fn restarting_with_a_saved_future_revision_never_goes_backwards() {
    let saved: crate::model::Project =
        serde_json::from_value(json!({"graph":Graph::default(),"rev":100_000_000_000u64})).unwrap();
    let rt = AgentRuntime::inert();
    assert!(
        rt.load_project(&saved) > 100_000_000_000u64,
        "a restart must advance past the saved revision even when wall time is earlier"
    );
}

fn editable() -> (AgentRuntime, u64) {
    let mut graph = Graph::default();
    let parent = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
    graph.node_mut(parent).unwrap().allow_spawn = true;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&graph);
    (rt, parent)
}

#[test]
fn every_agent_graph_tool_records_once_and_repeated_archive_records_nothing() {
    use super::ChangeAuthor;
    let (rt, parent) = editable();
    let child =
        rt.tool_spawn_node(parent, &json!({"name":"child","description":"work"})).unwrap()["id"].as_u64().unwrap();
    assert_eq!(rt.lock().graph_history.entries().len(), 1);
    let group = rt.tool_spawn_group(parent, &json!({"kind":"vector","name":"team"})).unwrap();
    assert_eq!(rt.lock().graph_history.entries().len(), 2);
    let member = group["leader"].as_u64().unwrap();
    rt.tool_add_member(member, &json!({"name":"extra","description":"work"})).unwrap();
    assert_eq!(rt.lock().graph_history.entries().len(), 3);
    rt.tool_archive_node(parent, &child.to_string()).unwrap();
    assert_eq!(rt.lock().graph_history.entries().len(), 4);
    let rev = rt.lock().graph_rev;
    rt.tool_archive_node(parent, &child.to_string()).unwrap();
    assert_eq!(rt.lock().graph_rev, rev);
    let s = rt.lock();
    assert_eq!(s.graph_history.entries().len(), 4);
    assert_eq!(s.graph_history.entries()[0].source.by, ChangeAuthor::Agent(parent));
    assert_eq!(s.graph_history.entries()[2].source.by, ChangeAuthor::Agent(member));
    assert!(s.graph_history.entries().iter().all(|entry| !entry.source.editor_save));
    assert!(s.graph.nodes.iter().all(|node| s.nodes.contains_key(&node.id)));
    drop(s);
    let (rt, parent) = editable();
    rt.tool_spawn_group(parent, &json!({"kind":"array","name":"owned"})).unwrap();
    rt.tool_archive_group(parent, "owned").unwrap();
    assert_eq!(rt.lock().graph_history.entries().len(), 2);
    let rev = rt.lock().graph_rev;
    rt.tool_archive_group(parent, "owned").unwrap();
    assert_eq!(rt.lock().graph_rev, rev);
}

#[test]
fn editor_changes_coalesce_three_hundred_moves_without_losing_the_prompt_edit() {
    let (rt, parent) = editable();
    let mut graph = rt.lock().graph.clone();
    graph.node_mut(parent).unwrap().system_prompt = "new instructions".into();
    let mut rev = rt.apply_editor_graph(&mut graph, 0).unwrap();
    assert_eq!(rt.apply_editor_graph(&mut graph, rev).unwrap(), rev);
    assert_eq!(rt.lock().graph_history.entries().len(), 1);
    for x in 1..=300 {
        graph.node_mut(parent).unwrap().x = x as f32;
        rt.sync_editor(&mut graph, &mut rev);
    }
    let s = rt.lock();
    assert_eq!(s.graph_rev, 301);
    assert_eq!(s.graph_history.entries().len(), 2);
    assert!(!s.graph_history.entries()[0].movement);
    assert!(s.graph_history.entries()[1].movement);
    assert_eq!(s.graph_history.entries()[1].base_rev, 1);
    assert!(s.graph_history.entries().iter().all(|entry| entry.source.editor_save));
    let mut before = s.graph.clone();
    s.graph_history.entries()[1].diff.inverse().apply(&mut before);
    assert_eq!(before.node(parent).unwrap().x, 0.);
    assert_eq!(before.node(parent).unwrap().system_prompt, "new instructions");
}

#[test]
fn cancelling_moves_still_coalesce_and_history_keeps_only_two_hundred_entries() {
    use super::ChangeSource;
    let (rt, parent) = editable();
    for x in [1., 0., 2.] {
        rt.lock()
            .change_graph(ChangeSource::app(), |graph| {
                graph.node_mut(parent).unwrap().x = x;
                Ok::<_, ()>(())
            })
            .unwrap();
    }
    assert_eq!(rt.lock().graph_history.entries().len(), 1);
    for index in 0..300 {
        rt.lock()
            .change_graph(ChangeSource::agent(parent), |graph| {
                graph.node_mut(parent).unwrap().system_prompt = index.to_string();
                Ok::<_, ()>(())
            })
            .unwrap();
    }
    let s = rt.lock();
    assert_eq!(s.graph_history.entries().len(), super::MAX_GRAPH_CHANGES);
    let oldest = s.graph_history.entries()[0].base_rev;
    assert!(s.graph_history.is_too_old(oldest - 1));
    assert!(!s.graph_history.is_too_old(oldest));
    assert!(!s.graph_history.is_too_old(s.graph_rev));
}

#[test]
fn restarting_revision_uses_injected_time_and_clears_all_in_memory_changes() {
    let (rt, parent) = editable();
    let graph = rt.lock().graph.clone();
    let initial = rt.snapshot(&graph);
    let first = rt.load_inner_at(&initial, false, 1000);
    assert_eq!(first, 1000);
    rt.tool_spawn_node(parent, &json!({"name":"after-load","description":"work"})).unwrap();
    let graph = rt.lock().graph.clone();
    let saved = rt.snapshot(&graph);
    let restored = AgentRuntime::inert();
    let second = restored.load_inner_at(&saved, false, 5);
    assert_eq!(second, saved.rev + 1);
    let s = restored.lock();
    assert_eq!(s.graph_history.start_rev(), second);
    assert!(s.graph_history.entries().is_empty());
    assert!(s.graph_history.is_too_old(saved.rev));
    assert!(!s.graph_history.is_too_old(second));
    drop(s);
    let legacy: crate::model::Project = serde_json::from_value(json!({"graph":graph})).unwrap();
    assert_eq!(AgentRuntime::inert().load_inner_at(&legacy, false, 2000), 2000);
}

#[test]
fn failed_changes_sessions_and_id_watermarks_do_not_create_history() {
    use super::ChangeSource;
    let (rt, parent) = editable();
    let result = rt.lock().change_graph(ChangeSource::app(), |graph| {
        graph.add_agent(Runtime::CodexCli, 0., 0.);
        Err::<(), _>("refused")
    });
    assert_eq!(result, Err("refused"));
    rt.lock()
        .change_graph(ChangeSource::app(), |graph| {
            graph.next_id_hint = 100;
            graph.node_mut(parent).unwrap().session_id = Some("stale-editor-session".into());
            Ok::<_, ()>(())
        })
        .unwrap();
    let s = rt.lock();
    assert_eq!(s.graph.nodes.len(), 1);
    assert_eq!(s.nodes.len(), 1);
    assert_eq!(s.graph_rev, 0);
    assert!(s.graph_history.entries().is_empty());
    assert_eq!(s.graph.next_id_hint, 100);
    assert!(s.graph.node(parent).unwrap().session_id.is_none());
}

#[test]
fn create_graph_keeps_the_caller_revision_and_history_and_creates_a_saved_file() {
    use crate::model::Project;
    let (rt, parent) = editable();
    let dir = std::env::temp_dir().join(format!("wovi-new-graph-{}", super::new_token()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("new.json");
    let output = file.clone();
    rt.lock().create_graph = Some(Arc::new(move |_, graph| {
        std::fs::write(&output, serde_json::to_vec(&Project { graph, ..Default::default() }).unwrap()).unwrap();
        Ok("new-graph".into())
    }));
    let before = rt.lock().graph_rev;
    rt.tool_create_graph(parent, &json!({"name":"new","agents":[{"name":"worker","description":"work"}]})).unwrap();
    assert_eq!(rt.lock().graph_rev, before);
    assert!(rt.lock().graph_history.entries().is_empty());
    let saved: Project = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved.graph.nodes.len(), 1);
    assert_eq!(saved.graph.nodes[0].name, "worker");
    let fresh = AgentRuntime::inert();
    fresh.load_inner_at(&saved, false, 1234);
    assert!(fresh.lock().graph_history.entries().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}
