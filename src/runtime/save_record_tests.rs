//! What an editor's save may delete: nothing someone else made after the graph it changed, and
//! what it does delete is written down where the user can find it after a restart.

use std::path::PathBuf;

use super::SAVE_DELETIONS_FILE;
use crate::graph_diff::GraphDiff;
use crate::model::{Graph, GroupKind, Runtime};
use crate::runtime::{AgentRuntime, ChangeSource, EditorChange, Received, SaveResult};

/// A backend with `alpha` (a), `beta` (b), `gamma` (c) and the edge b → c.
fn backend() -> (AgentRuntime, [u64; 3]) {
    let mut g = Graph::default();
    let ids = ["alpha", "beta", "gamma"].map(|name| {
        let id = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let n = g.node_mut(id).unwrap();
        n.name = name.into();
        n.max_turns = 0;
        id
    });
    g.add_edge(ids[1], ids[2]).unwrap();
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    (rt, ids)
}

fn rev(rt: &AgentRuntime) -> u64 {
    rt.lock().graph_rev
}

fn graph(rt: &AgentRuntime) -> Graph {
    rt.lock().graph.clone()
}

/// What an agent's `edit_graph` did in the lost edit: three agents and four edges.
fn agent_adds_a_team(rt: &AgentRuntime, from: u64) -> Vec<u64> {
    let mut made = Vec::new();
    rt.lock()
        .change_graph(ChangeSource::agent(from), |g| {
            for name in ["t-lead", "t-dev", "t-review"] {
                let id = g.add_agent(Runtime::ClaudeCli, 300., 0.);
                g.node_mut(id).unwrap().name = name.into();
                g.node_mut(id).unwrap().max_turns = 0;
                made.push(id);
            }
            g.add_edge(from, made[0]).unwrap();
            g.add_edge(made[0], made[1]).unwrap();
            g.add_edge(made[0], made[2]).unwrap();
            g.add_edge(made[1], made[2]).unwrap();
            Ok::<_, ()>(())
        })
        .unwrap();
    made
}

fn by_agent(rt: &AgentRuntime, agent: u64, edit: impl FnOnce(&mut Graph)) {
    rt.lock()
        .change_graph(ChangeSource::agent(agent), |g| {
            edit(g);
            Ok::<_, ()>(())
        })
        .unwrap();
}

fn edited(base: &Graph, edit: impl FnOnce(&mut Graph)) -> Graph {
    let mut g = base.clone();
    edit(&mut g);
    g
}

/// The diff from `before` to `after`, saved as `save_id` on top of revision `base_rev`.
fn change(save_id: &str, before: &Graph, after: &Graph, base_rev: Option<u64>) -> EditorChange {
    let diff = GraphDiff::between(before, after).expect("something changed");
    EditorChange { save_id: save_id.into(), diff, base_rev }
}

fn save_one(rt: &AgentRuntime, c: EditorChange) -> SaveResult {
    let out = rt.apply_editor_changes(&[c], Some("Wovi test (linux)")).unwrap();
    assert!(out.results[0].ok, "{:?}", out.results[0]);
    out.results[0].clone()
}

/// A limit changed on a copy of `with_team` that lacks the team: the diff deletes it.
fn a_limit_changed_on_a_copy_without(with_team: &Graph, team: &[u64]) -> Graph {
    edited(with_team, |g| {
        for id in team {
            g.remove_node(*id);
        }
        g.limits.max_nodes = 7;
    })
}

#[test]
fn a_diff_made_before_an_agent_added_a_team_keeps_the_team_and_says_how_much_it_kept() {
    let (rt, [a, ..]) = backend();
    let base = rev(&rt);
    let team = agent_adds_a_team(&rt, a);
    let with_team = graph(&rt);
    let mine = a_limit_changed_on_a_copy_without(&with_team, &team);
    let result = save_one(&rt, change("s-1", &with_team, &mine, Some(base)));
    let g = graph(&rt);
    for id in &team {
        assert!(g.node(*id).is_some(), "{id}: an agent made after the editor's graph stays");
    }
    assert_eq!(g.edges.len(), 5, "the four new edges and b → c: {:?}", g.edges);
    assert_eq!(g.limits.max_nodes, 7, "the limit is saved");
    assert_eq!(result.kept, 7, "three agents and four edges were not deleted");
}

#[test]
fn a_diff_deletes_what_its_editor_saw_and_what_its_own_session_made_since() {
    let (rt, [a, b, c]) = backend();
    let team = agent_adds_a_team(&rt, a);
    // The editor took the graph with the team: it may delete from it, and b → c.
    let seen = rev(&rt);
    let known = graph(&rt);
    let without = edited(&known, |g| {
        g.remove_node(team[2]);
        g.edges.retain(|e| !(e.from == b && e.to == c));
    });
    assert_eq!(save_one(&rt, change("s-1", &known, &without, Some(seen))).kept, 0);
    let g = graph(&rt);
    assert!(g.node(team[2]).is_none());
    assert!(!g.edges.iter().any(|e| e.from == b && e.to == c));
    // It adds an agent, and an agent connects it, before the editor takes either answer.
    let before_mine = graph(&rt);
    let mut with_mine = before_mine.clone();
    let mine = with_mine.add_agent(Runtime::ClaudeCli, 9., 9.);
    with_mine.node_mut(mine).unwrap().name = "mine".into();
    assert_eq!(save_one(&rt, change("s-2", &before_mine, &with_mine, Some(seen))).kept, 0);
    by_agent(&rt, a, |g| g.add_edge(a, mine).unwrap());
    // Another editor (session t) that saw none of it can't delete the agent; session s can, but
    // not the agent's edge to it, which goes with it all the same.
    let gone = edited(&with_mine, |g| g.remove_node(mine));
    assert_eq!(save_one(&rt, change("t-1", &with_mine, &gone, Some(seen))).kept, 1);
    assert!(graph(&rt).node(mine).is_some(), "another session's agent stays");
    assert_eq!(save_one(&rt, change("s-3", &with_mine, &gone, Some(seen))).kept, 0);
    assert!(graph(&rt).node(mine).is_none(), "its own session deletes it");
    assert!(!graph(&rt).edges.iter().any(|e| e.to == mine));
}

#[test]
fn a_diff_from_before_a_restart_or_past_the_history_deletes_nothing_and_still_changes_values() {
    for case in ["restart", "long ago", "ahead"] {
        let (rt, [a, b, c]) = backend();
        let base = rev(&rt);
        let known = graph(&rt);
        let rt = match case {
            "restart" => {
                let restarted = AgentRuntime::inert();
                restarted.load_inner_at(&rt.snapshot(&known), false, 10);
                assert!(rev(&restarted) > base);
                restarted
            }
            "long ago" => {
                for i in 0..250 {
                    by_agent(&rt, a, |g| g.node_mut(a).unwrap().description = format!("step {i}"));
                }
                assert!(rt.lock().graph_history.is_too_old(base));
                rt
            }
            _ => rt,
        };
        let base = if case == "ahead" { base + 1000 } else { base };
        let mine = edited(&known, |g| {
            g.remove_node(c);
            g.node_mut(b).unwrap().x = 42.;
        });
        let result = save_one(&rt, change("s-1", &known, &mine, Some(base)));
        let g = graph(&rt);
        assert!(g.node(c).is_some(), "{case}: nothing tells what the editor saw, so nothing is deleted");
        assert!(g.edges.iter().any(|e| e.from == b && e.to == c), "{case}");
        assert_eq!(g.node(b).unwrap().x, 42., "{case}: the move is saved");
        assert_eq!(result.kept, 2, "{case}: gamma and b → c");
    }
}

#[test]
fn a_diff_that_does_not_say_its_base_deletes_as_before() {
    let (rt, [a, ..]) = backend();
    let team = agent_adds_a_team(&rt, a);
    let with_team = graph(&rt);
    let mine = a_limit_changed_on_a_copy_without(&with_team, &team);
    let result = save_one(&rt, change("s-1", &with_team, &mine, None));
    assert_eq!(result.kept, 0);
    let g = graph(&rt);
    assert!(team.iter().all(|id| g.node(*id).is_none()), "an editor before 0.3.3 deletes what its diff says");
}

/// A folder of its own for the graph's logs.
fn log_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wovi-save-record-{}-{name}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

fn record(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join(SAVE_DELETIONS_FILE)).unwrap_or_default()
}

#[test]
fn what_a_users_save_deletes_is_written_down_and_stays_after_a_restart() {
    let dir = log_dir("record");
    let (rt, [a, b, c]) = backend();
    rt.lock().saving.log_dir = Some(dir.clone());
    let mut group = 0;
    by_agent(&rt, a, |g| {
        group = g.add_group(GroupKind::Array, 1, Runtime::ClaudeCli, 500., 0.);
        g.group_mut(group).unwrap().name = "crew".into();
    });
    // What agents delete is not the user's: no record.
    let team = agent_adds_a_team(&rt, a);
    by_agent(&rt, a, |g| g.remove_node(team[2]));
    assert_eq!(record(&dir), "");
    // A diff that deletes gamma (and with it b → c) and the group.
    let known = graph(&rt);
    let members = known.group(group).unwrap().members.clone();
    let mine = edited(&known, |g| {
        g.remove_node(c);
        for m in &members {
            g.remove_node(*m);
        }
        g.groups.retain(|x| x.id != group);
    });
    save_one(&rt, change("s-7", &known, &mine, Some(rev(&rt))));
    let text = record(&dir);
    let at = rev(&rt);
    for item in ["에이전트 'gamma' (3)", "선 beta → gamma (2 → 3)", "그룹 'crew' ("] {
        let line = text.lines().find(|l| l.contains(item)).unwrap_or_else(|| panic!("no {item} in {text}"));
        assert!(line.contains("사용자 저장이 지웠어요"), "{line}");
        assert!(line.contains(&format!("rev {at}")), "{line}");
        assert!(line.contains("save_id s-7"), "{line}");
        assert!(line.contains("Wovi test (linux)"), "{line}");
    }
    assert!(!text.contains("t-review"), "what the agent deleted is not the user's: {text}");
    // The whole graph of an editor before 0.3.1 deletes beta.
    let (known, seen) = (graph(&rt), rev(&rt));
    let without_beta = edited(&known, |g| g.remove_node(b));
    rt.apply_editor_received(Received::Json(&serde_json::to_value(&without_beta).unwrap()), seen).unwrap();
    let text = record(&dir);
    let line = text.lines().find(|l| l.contains("에이전트 'beta' (2)")).unwrap_or_else(|| panic!("{text}"));
    assert!(line.contains("save_id 없음(통째 저장)") && line.contains("0.3.2 이전 앱"), "{line}");
    // A backend started again on the same graph adds to the same record.
    let restarted = AgentRuntime::inert();
    restarted.load_inner_at(&rt.snapshot(&graph(&rt)), false, 10);
    restarted.lock().saving.log_dir = Some(dir.clone());
    let (known, seen) = (graph(&restarted), rev(&restarted));
    let without_t = edited(&known, |g| g.remove_node(team[1]));
    save_one(&restarted, change("u-1", &known, &without_t, Some(seen)));
    let text = record(&dir);
    assert!(text.contains("에이전트 'gamma' (3)"), "the record from before the restart is still there");
    assert!(text.contains("에이전트 't-dev'"), "{text}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_full_record_starts_over_and_keeps_the_one_before() {
    let dir = log_dir("full");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(SAVE_DELETIONS_FILE), "x".repeat((1 << 20) + 1)).unwrap();
    let (rt, [_, _, c]) = backend();
    rt.lock().saving.log_dir = Some(dir.clone());
    let known = graph(&rt);
    let mine = edited(&known, |g| g.remove_node(c));
    save_one(&rt, change("s-1", &known, &mine, Some(rev(&rt))));
    let text = record(&dir);
    assert!(text.starts_with(|ch: char| ch.is_ascii_digit()) && text.contains("'gamma'"), "{text}");
    let before = std::fs::read_to_string(dir.join(format!("{SAVE_DELETIONS_FILE}.1"))).unwrap();
    assert_eq!(before.len(), (1 << 20) + 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn what_a_client_sends_stays_on_its_line_of_the_record() {
    let dir = log_dir("one-line");
    let (rt, [_, _, c]) = backend();
    rt.lock().saving.log_dir = Some(dir.clone());
    let known = graph(&rt);
    let mine = edited(&known, |g| g.remove_node(c));
    let save_id = format!("s\n2026-01-01 00:00:00 사용자 저장이 지웠어요: 가짜{}-1", "x".repeat(500));
    let change = EditorChange { base_rev: Some(rev(&rt)), ..change(&save_id, &known, &mine, None) };
    let client = "Wovi\r\n가짜 줄";
    let out = rt.apply_editor_changes(&[change], Some(client)).unwrap();
    assert!(out.results[0].ok);
    let text = record(&dir);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "gamma and b → c, one line each: {text}");
    for line in lines {
        assert!(line.contains("사용자 저장이 지웠어요: ") && line.contains("Wovi  가짜 줄"), "{line}");
        assert!(line.chars().count() < 300, "a long save id is cut: {line}");
        assert!(line.contains("…"), "{line}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The record waits for the disk without holding the backend's state: here a pipe nobody reads.
#[cfg(unix)]
#[test]
fn the_record_is_written_without_holding_the_state() {
    use std::sync::mpsc;
    use std::time::Duration;
    let dir = log_dir("unlocked");
    std::fs::create_dir_all(&dir).unwrap();
    let pipe = dir.join(SAVE_DELETIONS_FILE);
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let (rt, [_, _, c]) = backend();
    rt.lock().saving.log_dir = Some(dir.clone());
    let known = graph(&rt);
    let mine = edited(&known, |g| g.remove_node(c));
    let saving = {
        let rt = rt.clone();
        let change = change("s-1", &known, &mine, Some(rev(&rt)));
        std::thread::spawn(move || rt.apply_editor_changes(&[change], None).unwrap())
    };
    // Someone else reads the graph while the save waits for the record.
    let (tx, rx) = mpsc::channel();
    {
        let rt = rt.clone();
        std::thread::spawn(move || {
            while rt.lock().graph.node(c).is_some() {
                std::thread::sleep(Duration::from_millis(5));
            }
            tx.send(()).ok();
        });
    }
    let read = rx.recv_timeout(Duration::from_secs(20));
    // Lets the save finish either way.
    let text = std::fs::read_to_string(&pipe).unwrap();
    let out = saving.join().unwrap();
    assert!(read.is_ok(), "the state was held while the record waited for the disk");
    assert!(out.results[0].ok);
    assert!(text.contains("에이전트 'gamma'"), "{text}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_diff_without_a_save_id_is_not_recorded_as_a_whole_graph() {
    let dir = log_dir("no-id");
    let (rt, [_, _, c]) = backend();
    rt.lock().saving.log_dir = Some(dir.clone());
    let known = graph(&rt);
    let mine = edited(&known, |g| g.remove_node(c));
    let out = rt.apply_editor_changes(&[change("", &known, &mine, Some(rev(&rt)))], None).unwrap();
    assert!(out.results[0].ok);
    let text = record(&dir);
    assert!(text.contains("에이전트 'gamma'"), "{text}");
    for line in text.lines() {
        assert!(line.contains("save_id 없음 · ") && !line.contains("통째"), "{line}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn saves_at_once_at_the_size_limit_keep_the_older_record() {
    let dir = log_dir("at-once");
    std::fs::create_dir_all(&dir).unwrap();
    let old = format!("{}\n", "o".repeat(1 << 20));
    std::fs::write(dir.join(SAVE_DELETIONS_FILE), &old).unwrap();
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let (rt, [_, _, c]) = backend();
                rt.lock().saving.log_dir = Some(dir);
                let known = graph(&rt);
                let mine = edited(&known, |g| g.remove_node(c));
                save_one(&rt, change(&format!("s{i}-1"), &known, &mine, Some(rev(&rt))));
            })
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
    let before = std::fs::read_to_string(dir.join(format!("{SAVE_DELETIONS_FILE}.1"))).unwrap();
    assert_eq!(before, old, "the record before the limit is kept whole");
    let now = record(&dir);
    assert_eq!(now.lines().count(), 16, "two lines from each of the eight saves: {now}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_editor_makes_no_agent_zero_but_edits_a_graph_that_has_one() {
    // A diff or a whole graph that adds agent 0 is refused.
    let (rt, [a, ..]) = backend();
    let known = graph(&rt);
    let mut zero = known.clone();
    let id = zero.add_agent(Runtime::ClaudeCli, 1., 1.);
    let n = zero.nodes.iter_mut().find(|n| n.id == id).unwrap();
    n.id = 0;
    n.name = "zero".into();
    let out = rt.apply_editor_changes(&[change("s-1", &known, &zero, Some(rev(&rt)))], None).unwrap();
    assert!(!out.results[0].ok);
    assert_eq!(out.results[0].error.as_deref(), Some("번호 0인 에이전트는 만들 수 없어요"));
    let whole = rt.apply_editor_received(Received::Json(&serde_json::to_value(&zero).unwrap()), rev(&rt));
    assert_eq!(whole.unwrap_err().to_string(), "번호 0인 에이전트는 만들 수 없어요");
    assert!(graph(&rt).node(0).is_none());
    // A graph saved with one already stays editable, by diff and whole.
    let mut g = known.clone();
    g.nodes.iter_mut().find(|n| n.id == a).unwrap().id = 0;
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    let known = graph(&rt);
    let moved = edited(&known, |g| g.node_mut(0).unwrap().x = 5.);
    assert!(rt.apply_editor_changes(&[change("s-1", &known, &moved, Some(rev(&rt)))], None).unwrap().results[0].ok);
    let moved = edited(&graph(&rt), |g| g.node_mut(0).unwrap().y = 6.);
    rt.apply_editor_received(Received::Json(&serde_json::to_value(&moved).unwrap()), rev(&rt)).unwrap();
    assert_eq!(graph(&rt).node(0).unwrap().y, 6.);
}
