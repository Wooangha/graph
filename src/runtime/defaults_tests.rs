//! The CLIs' defaults where the backend uses them (`docs/runtime-defaults-spec.md` 2.1, 2.3, 5;
//! section 6 items 8–11, 13, 14 and 18). Reading the files is tested in `defaults_read`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::defaults::{CliDefaults, Found, Origin, RuntimeDefaults, Sources};
use super::health::{RuntimeHealth, WorkdirHealth};
use super::{AgentRuntime, BlockKey, RuntimeBlocks};
use crate::model::{Graph, Runtime};
use crate::quota::{QuotaScope, QuotaWindow};

fn file(value: &str, key: &str) -> Found {
    Found::new(value, Origin::File { path: "~/.claude/settings.json".into(), key: key.into() })
}

/// This PC as the spec describes it: Claude opus · xhigh from its settings, Codex the app's model
/// and medium.
fn machine() -> Vec<(Runtime, Option<PathBuf>, CliDefaults)> {
    let claude = CliDefaults {
        model: Some(file("opus", "model")),
        effort: Some(file("xhigh", "effortLevel")),
        problems: vec![],
    };
    let codex = CliDefaults {
        model: Some(Found::new(Runtime::CodexCli.default_model(), Origin::App)),
        effort: Some(Found::new(
            "medium",
            Origin::File { path: "~/.codex/config.toml".into(), key: "model_reasoning_effort".into() },
        )),
        problems: vec![],
    };
    vec![
        (Runtime::ClaudeCli, None, claude),
        (Runtime::CodexCli, None, codex),
        (Runtime::Agy, None, CliDefaults::default()),
    ]
}

/// lead (Claude) → writer (Claude), core (Codex), and gem (Antigravity), with no models of their
/// own and no folder. The snapshot is `defaults`, which fails the test if anything reads files.
fn team(defaults: Vec<(Runtime, Option<PathBuf>, CliDefaults)>) -> (AgentRuntime, Arc<RuntimeBlocks>, [u64; 4]) {
    let mut g = Graph::default();
    let mut add = |name: &str, rt: Runtime| {
        let id = g.add_agent(rt, 0., 0.);
        g.node_mut(id).unwrap().name = name.into();
        id
    };
    let ids = [
        add("lead", Runtime::ClaudeCli),
        add("writer", Runtime::ClaudeCli),
        add("core", Runtime::CodexCli),
        add("gem", Runtime::Agy),
    ];
    for to in &ids[1..] {
        g.add_edge(ids[0], *to).unwrap();
    }
    let blocks = Arc::<RuntimeBlocks>::default();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "graph-a");
    rt.share_defaults(Arc::new(RuntimeDefaults::with(defaults)));
    rt.sync_graph(&g);
    (rt, blocks, ids)
}

fn peer(rt: &AgentRuntime, from: u64, name: &str) -> Value {
    let out = rt.tool_list_peers(from, false);
    out["peers"].as_array().unwrap().iter().find(|p| p["name"] == name).cloned().unwrap()
}

fn shown(p: &Value) -> (&str, &str, &str, &str) {
    let s = |k: &str| p[k].as_str().unwrap();
    (s("model"), s("model_from"), s("effort"), s("effort_from"))
}

/// Item 8 and 27: a peer's model and effort are the ones it runs with, and say where they come from.
#[test]
fn list_peers_shows_the_default_in_use_and_where_it_comes_from() {
    let (rt, _, [lead, writer, ..]) = team(machine());
    assert_eq!(shown(&peer(&rt, lead, "writer")), ("opus", "cli", "xhigh", "cli"));
    assert_eq!(shown(&peer(&rt, lead, "core")), ("gpt-6.1-sol", "app", "medium", "cli"));
    assert_eq!(shown(&peer(&rt, lead, "gem")), ("", "unknown", "", "unknown"));
    assert!(peer(&rt, lead, "writer")["profile"]["summary"].as_str().unwrap().contains("Opus"));

    // The agent's own value, then the project's, come first.
    let mut g = rt.lock().graph.clone();
    g.node_mut(writer).unwrap().model = "sonnet".into();
    g.default_efforts.insert(Runtime::ClaudeCli, "low".into());
    rt.sync_graph(&g);
    assert_eq!(shown(&peer(&rt, lead, "writer")), ("sonnet", "agent", "low", "graph"));

    // The tool tells agents not to write a default into a new agent.
    let defs = crate::mcp::tool_defs();
    let list = defs.as_array().unwrap().iter().find(|d| d["name"] == "list_peers").unwrap();
    assert!(list["description"].as_str().unwrap().contains("model_from"));
}

/// Item 9: the commands are built as before; the CLI still picks its own default.
#[test]
fn the_commands_still_leave_the_default_to_the_cli() {
    let (rt, _, [lead, writer, core, _]) = team(machine());
    let now = crate::quota::now_secs();
    for to in [writer, core] {
        rt.user_message(to, "hello".into()).unwrap();
    }
    let jobs = rt.collect_tick_at(now);
    let job = |id: u64| jobs.iter().find(|j| j.node.id == id).unwrap();
    let args = |cmd: &std::process::Command| -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    };
    let (claude, _) = super::cli::build_claude_command(job(writer), Path::new("claude"), Path::new("mcp.json"));
    let claude = args(&claude);
    assert!(!claude.contains(&"--model".to_string()) && !claude.contains(&"--effort".to_string()), "{claude:?}");
    let (codex, _) = super::cli::build_codex_command(job(core), Path::new("codex"));
    let codex = args(&codex);
    assert!(codex.windows(2).any(|w| w[0] == "-m" && w[1] == "gpt-6.1-sol"), "{codex:?}");
    assert!(!codex.iter().any(|a| a.contains("model_reasoning_effort")), "{codex:?}");
    let _ = lead;
}

/// Item 10: a Claude agent on its CLI's Opus is held by an Opus block, and `list_peers` says so.
#[test]
fn an_agent_on_its_clis_opus_is_held_by_an_opus_limit() {
    let opus = BlockKey { runtime: Runtime::ClaudeCli, scope: QuotaScope::Opus };
    let (rt, blocks, [lead, writer, ..]) = team(machine());
    let s = rt.lock();
    let cfg = s.graph.node(writer).unwrap().clone();
    assert_eq!(
        super::model_family(&s.graph, &cfg, s.defaults.for_node(&s.graph, &cfg).as_ref()),
        Some(QuotaScope::Opus)
    );
    assert_eq!(super::model_family(&s.graph, &cfg, None), None, "not known: as before");
    drop(s);
    let now = crate::quota::now_secs() * 1000;
    blocks.record(opus, now + 3_600_000, QuotaWindow::Weekly, "other", "graph-b", now);
    assert!(peer(&rt, lead, "writer").get("limit").is_some());

    // Without the snapshot it isn't known to be Opus: only account-wide blocks hold it.
    let (rt, blocks, [lead, ..]) = team(vec![]);
    blocks.record(opus, now + 3_600_000, QuotaWindow::Weekly, "other", "graph-b", now);
    assert!(peer(&rt, lead, "writer").get("limit").is_none());
}

/// Items 11 and 13: an older backend's health, and an origin a newer one added, still read.
#[test]
fn older_and_newer_health_reads() {
    let mut old = serde_json::to_value(RuntimeHealth::checking(Runtime::ClaudeCli)).unwrap();
    old.as_object_mut().unwrap().remove("defaults");
    let read: RuntimeHealth = serde_json::from_value(old).unwrap();
    assert!(read.defaults.is_none());
    let read: WorkdirHealth =
        serde_json::from_value(json!({"graph_id": "g", "node_id": 1, "path": "D:/w", "exists": true})).unwrap();
    assert!(read.defaults.is_none() && read.runtime.is_none());

    let newer = json!({
        "model": {"value": "gemini-x", "from": {"kind": "agy_config", "file": "x"}},
        "effort": {"value": "high", "from": {"kind": "env", "name": "E"}},
        "future": 1
    });
    let read: CliDefaults = serde_json::from_value(newer).unwrap();
    assert_eq!(read.model, Some(Found::new("gemini-x", Origin::Unknown)));
    assert_eq!(read.effort, Some(Found::new("high", Origin::Env { name: "E".into() })));
    // The wire form: {"kind": "...", ...}.
    let file = serde_json::to_value(file("opus", "model")).unwrap();
    assert_eq!(
        file,
        json!({"value": "opus", "from": {"kind": "file", "path": "~/.claude/settings.json", "key": "model"}})
    );
    assert_eq!(serde_json::to_value(Origin::App).unwrap(), json!({"kind": "app"}));
}

/// A node's defaults say which runtime they were read for, in the form `RuntimeHealth` uses, and
/// read back the same; an older app reading them skips the field.
#[test]
fn workdir_health_says_the_runtime_its_defaults_are_for() {
    let w = WorkdirHealth {
        graph_id: "g".into(),
        node_id: 1,
        path: "D:/w".into(),
        exists: true,
        defaults: Some(CliDefaults { model: Some(file("opus", "model")), effort: None, problems: vec![] }),
        runtime: Some(Runtime::ClaudeCli),
    };
    let wire = serde_json::to_value(&w).unwrap();
    assert_eq!(wire["runtime"], json!("ClaudeCli"));
    assert_eq!(wire["runtime"], serde_json::to_value(RuntimeHealth::checking(Runtime::ClaudeCli)).unwrap()["runtime"]);
    let read: WorkdirHealth = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!((read.runtime, read.defaults), (w.runtime, w.defaults));
    for rt in Runtime::ALL {
        let read: WorkdirHealth =
            serde_json::from_value(json!({"graph_id": "g", "node_id": 1, "path": "", "exists": false, "runtime": rt}))
                .unwrap();
        assert_eq!(read.runtime, Some(rt));
    }

    /// An app from before the field: the struct as it was, without `runtime`.
    #[derive(serde::Deserialize)]
    struct Older {
        node_id: u64,
        defaults: Option<CliDefaults>,
    }
    let older: Older = serde_json::from_value(wire).unwrap();
    assert_eq!((older.node_id, older.defaults.unwrap().model), (1, Some(file("opus", "model"))));
}

/// Item 14: a profile by what the agent runs with; without defaults, as before. Under tests the
/// backend reads nothing of the machine's.
#[test]
fn a_profile_uses_the_clis_default_and_tests_read_nothing() {
    let (rt, ..) = team(machine());
    let s = rt.lock();
    for node in &s.graph.nodes {
        let before = crate::capabilities::profile(node.runtime, &s.graph.model_for(node), &s.graph.effort_for(node));
        assert_eq!(crate::capabilities::node_profile(&s.graph, node, None).one_line(), before.one_line());
    }
    let writer = s.graph.nodes.iter().find(|n| n.name == "writer").unwrap();
    let opus = crate::capabilities::node_profile(&s.graph, writer, s.cli_defaults(writer).as_ref());
    assert!(opus.summary.contains("Opus"), "{}", opus.summary);
    assert!(s.system_text(writer).contains(&opus.one_line()), "the system prompt's own profile");
    drop(s);

    let real = Sources::real();
    assert!(real.home.is_none() && real.env.is_empty() && real.managed.is_none());
    let defaults = RuntimeDefaults::default();
    assert!(defaults.get(Runtime::ClaudeCli, None).is_none());
    defaults.refresh([(Runtime::ClaudeCli, Some(PathBuf::from("/nowhere")))]);
    assert_eq!(defaults.get(Runtime::ClaudeCli, None).unwrap().model, None, "no home to read");
}

/// Item 18: ticks, `list_peers` and limits only look at the snapshot (its reader fails the test if
/// called), and an agent whose (CLI, folder) isn't in it yet is not known.
#[test]
fn the_snapshot_is_only_looked_at() {
    let (rt, _, [lead, writer, ..]) = team(machine());
    let now = crate::quota::now_secs();
    rt.user_message(writer, "hello".into()).unwrap();
    rt.collect_tick_at(now);
    rt.tool_list_peers(lead, false);
    super::outside::held_agents(&rt.lock(), now * 1000);

    let mut g = rt.lock().graph.clone();
    g.node_mut(writer).unwrap().workdir = std::env::temp_dir().display().to_string();
    rt.sync_graph(&g);
    assert_eq!(shown(&peer(&rt, lead, "writer")), ("", "unknown", "", "unknown"));
}
