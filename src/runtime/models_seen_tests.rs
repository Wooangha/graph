//! Which version each Claude setting ran as, where the backend notes and tells it
//! (`docs/model-version-spec.md` 8, V2–V4, V7, V8, V10). The names are examples.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::cli::parse_claude;
use super::defaults::{CliDefaults, Found, Origin, RuntimeDefaults};
use super::resume_tests::{start, stream};
use super::scheduler::{Ev, TurnJob, TurnOutcome};
use super::standin::{Readiness, ReadySource};
use super::{AgentRuntime, BlockKey, LogKind, MODELS_SEEN_FILE, ModelsSeen, RuntimeBlocks};
use crate::capabilities::SeenModel;
use crate::model::{Graph, LongBlock, Runtime};
use crate::quota::{QuotaScope, QuotaWindow};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const NOW: i64 = 1_790_000_000_000;

type Snapshot = Vec<(Runtime, Option<PathBuf>, CliDefaults)>;

/// CLI settings that name `model`; "" for none.
fn settings(model: &str) -> CliDefaults {
    let found = Found::new(model, Origin::File { path: "~/.claude/settings.json".into(), key: "model".into() });
    CliDefaults { model: (!model.is_empty()).then_some(found), ..Default::default() }
}

/// lead (Claude) → writer (Claude) and core (Codex), noting in `models`.
fn team(models: &Arc<ModelsSeen>, defaults: Snapshot, edit: impl FnOnce(&mut Graph)) -> (AgentRuntime, [u64; 3]) {
    let mut g = Graph::default();
    let ids = [("lead", Runtime::ClaudeCli), ("writer", Runtime::ClaudeCli), ("core", Runtime::CodexCli)].map(
        |(name, runtime)| {
            let id = g.add_agent(runtime, 0., 0.);
            g.node_mut(id).unwrap().name = name.into();
            id
        },
    );
    g.add_edge(ids[0], ids[1]).unwrap();
    g.add_edge(ids[0], ids[2]).unwrap();
    edit(&mut g);
    let rt = AgentRuntime::inert();
    rt.share_defaults(Arc::new(RuntimeDefaults::with(defaults)));
    rt.share_models(models.clone());
    rt.sync_graph(&g);
    (rt, ids)
}

fn answer(model: &str) -> Value {
    json!({"type":"assistant","parent_tool_use_id":null,
        "message":{"model":model,"role":"assistant","content":[{"type":"text","text":"working on it"}]}})
}

fn result(cost: Option<f64>) -> Value {
    let mut v = json!({"type":"result","is_error":false,"result":"done","session_id":"s","usage":{"input_tokens":10,"output_tokens":5}});
    if let Some(cost) = cost {
        v["total_cost_usd"] = json!(cost);
    }
    v
}

fn begin(rt: &AgentRuntime, node: u64) -> TurnJob {
    rt.user_message(node, "task".into()).unwrap();
    start(rt, crate::quota::now_secs())
}

/// A whole turn of `node` that `model` answers.
fn turn(rt: &AgentRuntime, node: u64, model: &str) {
    let job = begin(rt, node);
    stream(rt, &job, &[answer(model), result(Some(0.01))], crate::quota::now_secs());
}

fn apply(rt: &AgentRuntime, job: &TurnJob, event: &Value) -> bool {
    let events = parse_claude(event);
    rt.apply_turn_events(job.node.id, job.turn_seq, events, &mut TurnOutcome::default(), &mut Instant::now())
}

/// The rows as (asked, id), the one seen last at the end.
fn rows(models: &ModelsSeen) -> Vec<(String, String)> {
    models.list().into_iter().map(|s| (s.asked, s.id)).collect()
}

fn row(asked: &str, id: &str) -> (String, String) {
    (asked.into(), id.into())
}

fn ran_as(models: &ModelsSeen, asked: &str) -> Option<String> {
    models.ran_as(asked).map(|s| s.id)
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("wovi-models-{}", super::new_token())))
    }

    fn file(&self) -> PathBuf {
        self.0.join(MODELS_SEEN_FILE)
    }

    /// What the file has now.
    fn saved(&self) -> Vec<SeenModel> {
        let v: Value = serde_json::from_slice(&std::fs::read(self.file()).unwrap()).unwrap();
        serde_json::from_value(v["models"].clone()).unwrap()
    }

    fn put(&self, text: &str) {
        std::fs::create_dir_all(&self.0).unwrap();
        std::fs::write(self.file(), text).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

// ---- V2. Reading the CLI ----

#[test]
fn v2_an_answer_names_its_model_but_the_clis_own_words_and_a_subagents_dont() {
    let named = |v: &Value| -> Vec<String> {
        parse_claude(v)
            .into_iter()
            .filter_map(|e| match e {
                Ev::Model(id) => Some(id),
                _ => None,
            })
            .collect()
    };
    assert_eq!(named(&answer("claude-opus-5-6")), ["claude-opus-5-6"]);
    let mut without_field = answer("claude-opus-5-6");
    without_field.as_object_mut().unwrap().remove("parent_tool_use_id");
    assert_eq!(named(&without_field), ["claude-opus-5-6"]);

    assert!(named(&answer("<synthetic>")).is_empty());
    assert!(named(&answer("  ")).is_empty());
    let mut no_model = answer("x");
    no_model["message"].as_object_mut().unwrap().remove("model");
    assert!(named(&no_model).is_empty());
    let mut subagent = answer("claude-haiku-5");
    subagent["parent_tool_use_id"] = json!("toolu_1");
    assert!(named(&subagent).is_empty());
    assert!(parse_claude(&subagent).iter().any(|e| matches!(e, Ev::Text(_))), "its text is read as before");
}

// ---- V3. The table ----

#[test]
fn v3_the_version_that_ran_last_wins_and_both_stay_in_the_table() {
    let models = Arc::<ModelsSeen>::default();
    let (rt, [_, writer, _]) = team(&models, vec![], |g| g.nodes[1].model = "opus".into());
    turn(&rt, writer, "claude-opus-5-5");
    turn(&rt, writer, "claude-opus-5-6");
    assert_eq!(ran_as(&models, "opus").as_deref(), Some("claude-opus-5-6"));
    assert_eq!(rows(&models), [row("opus", "claude-opus-5-5"), row("opus", "claude-opus-5-6")]);
    turn(&rt, writer, "claude-opus-5-5");
    assert_eq!(ran_as(&models, "opus").as_deref(), Some("claude-opus-5-5"));
    assert_eq!(models.list().len(), 2);
    // Another graph of the backend sees it too.
    let (other, [lead, ..]) = team(&models, vec![], |g| g.nodes[1].model = "opus".into());
    assert_eq!(other.tool_list_peers(lead, false)["peers"][0]["model_version"], "Opus 5.5");

    // A clock set back doesn't leave the older version on top.
    let models = ModelsSeen::default();
    models.note("opus", "claude-opus-5-5", NOW);
    models.note("opus", "claude-opus-5-6", NOW - HOUR);
    assert_eq!(ran_as(&models, "opus").as_deref(), Some("claude-opus-5-6"));
}

#[test]
fn v3_asked_is_the_agents_model_the_projects_the_clis_or_nothing() {
    let on_opus = || vec![(Runtime::ClaudeCli, None, settings("opus"))];
    let no_model = || vec![(Runtime::ClaudeCli, None, settings(""))];
    for (own, project, snapshot, asked) in [
        ("sonnet", "haiku", on_opus(), "sonnet"),
        ("", "haiku", on_opus(), "haiku"),
        ("", "", on_opus(), "opus"),
        ("", "", no_model(), ""),
        ("", "", vec![], ""),
    ] {
        let models = Arc::<ModelsSeen>::default();
        let (rt, [_, writer, _]) = team(&models, snapshot, |g| {
            g.nodes[1].model = own.into();
            g.default_models.insert(Runtime::ClaudeCli, project.into());
        });
        turn(&rt, writer, "claude-opus-5-6");
        assert_eq!(rows(&models), [row(asked, "claude-opus-5-6")], "own {own:?}, project {project:?}");
    }
}

#[test]
fn v3_a_stand_in_turn_is_noted_as_what_the_stand_in_asked_for() {
    let work = std::env::temp_dir().join("wovi-models-standin");
    let machine = || (Runtime::ClaudeCli, None, settings("opus"));
    let codex = || (Runtime::CodexCli, Some(work.clone()), settings("gpt-6.1-sol"));
    let folder = || (Runtime::ClaudeCli, Some(work.clone()), settings("sonnet"));
    for (snapshot, asked) in [(vec![machine(), codex()], "opus"), (vec![machine(), codex(), folder()], "sonnet")] {
        let models = Arc::<ModelsSeen>::default();
        let (rt, [_, _, core]) = team(&models, snapshot, |g| {
            g.limits.long_block = LongBlock::StandIn;
            g.nodes[2].workdir = work.display().to_string();
            g.nodes[2].model = "gpt-6-luna".into();
        });
        rt.lock().ready = ReadySource::fixed(Runtime::ALL.map(|r| (r, Readiness::READY)));
        let blocks = Arc::<RuntimeBlocks>::default();
        rt.share_blocks(blocks.clone(), "g");
        let now = crate::quota::now_secs();
        let key = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
        blocks.record(key, (now + 3 * 86_400) * 1000, QuotaWindow::Weekly, "core", "g", now * 1000);
        rt.user_message(core, "task".into()).unwrap();
        // The first tick holds the agent, a later one stands in.
        let job = (0..3).find_map(|_| rt.collect_tick_at(now).pop()).expect("a stand-in turn");
        assert_eq!(job.node.runtime, Runtime::ClaudeCli);
        stream(&rt, &job, &[answer("claude-opus-5-6"), result(Some(0.01))], now);
        assert_eq!(rows(&models), [row(asked, "claude-opus-5-6")]);
    }
}

#[test]
fn v3_a_model_changed_during_the_turn_doesnt_change_what_it_asked_for() {
    let models = Arc::<ModelsSeen>::default();
    let (rt, [_, writer, _]) = team(&models, vec![], |g| g.nodes[1].model = "opus".into());
    let job = begin(&rt, writer);
    let mut g = rt.lock().graph.clone();
    g.node_mut(writer).unwrap().model = "sonnet".into();
    rt.sync_graph(&g);
    assert!(apply(&rt, &job, &answer("claude-opus-5-6")));
    assert_eq!(rows(&models), [row("opus", "claude-opus-5-6")]);
}

/// 2.3: the same name again in a turn is skipped, a name alone redraws nothing, and an answer of a
/// turn that is over isn't noted.
#[test]
fn v3_a_name_is_noted_once_a_turn_and_alone_doesnt_redraw() {
    let dir = Dir::new();
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let models = Arc::new(ModelsSeen::open(dir.file(), NOW).writing_with(move |_, _| {
        count.fetch_add(1, Ordering::Relaxed);
        anyhow::bail!("so that every row noted tries to write")
    }));
    let (rt, [_, writer, _]) = team(&models, vec![], |g| g.nodes[1].model = "opus".into());
    let job = begin(&rt, writer);
    let alone = |model: &str| json!({"type":"assistant","message":{"model":model,"content":[]}});

    let version = rt.version();
    for _ in 0..3 {
        assert!(apply(&rt, &job, &alone("claude-opus-5-6")));
    }
    assert_eq!(writes.load(Ordering::Relaxed), 1, "noted once");
    assert_eq!(rt.version(), version, "nothing on screen changed");
    assert!(apply(&rt, &job, &answer("claude-opus-5-6")));
    assert_ne!(rt.version(), version, "its text did");
    assert!(apply(&rt, &job, &alone("claude-opus-5-5")));
    assert_eq!(writes.load(Ordering::Relaxed), 2, "another model in the same turn");

    rt.finish_turn(writer, job.turn_seq, TurnOutcome::default());
    assert!(!apply(&rt, &job, &alone("claude-opus-9")));
    assert_eq!(models.list().len(), 2);
}

// ---- V4. The file ----

#[test]
fn v4_the_table_outlives_a_restart_with_names_and_times_only() {
    let dir = Dir::new();
    let models = Arc::new(ModelsSeen::open(dir.file(), NOW));
    assert!(models.list().is_empty() && !dir.file().exists(), "no file yet");
    let (rt, [_, writer, _]) = team(&models, vec![], |g| g.nodes[1].model = "opus".into());
    turn(&rt, writer, "claude-opus-5-6");
    let again = ModelsSeen::open(dir.file(), chrono::Utc::now().timestamp_millis());
    assert_eq!(again.list(), models.list());
    assert_eq!(ran_as(&again, "opus").as_deref(), Some("claude-opus-5-6"));

    let v: Value = serde_json::from_slice(&std::fs::read(dir.file()).unwrap()).unwrap();
    assert_eq!(v.as_object().unwrap().keys().collect::<Vec<_>>(), ["models"]);
    let mut keys: Vec<&String> = v["models"][0].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["asked", "id", "ms"]);
}

#[test]
fn v4_the_file_is_written_only_for_something_new_or_an_hour_later() {
    let dir = Dir::new();
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let models = ModelsSeen::open(dir.file(), NOW).writing_with(move |file, bytes| {
        count.fetch_add(1, Ordering::Relaxed);
        crate::store::write_atomic(file, bytes)
    });
    let wrote = |asked: &str, id: &str, at: i64| {
        let before = writes.load(Ordering::Relaxed);
        models.note(asked, id, at);
        writes.load(Ordering::Relaxed) - before
    };
    assert_eq!(wrote("opus", "5.5", NOW), 1, "a new row");
    assert_eq!(wrote("opus", "5.5", NOW + HOUR), 0, "the same within the hour");
    assert_eq!(models.ran_as("opus").unwrap().ms, NOW + HOUR, "but known in memory");
    assert_eq!(wrote("opus", "5.5", NOW + HOUR + 1), 1, "older than an hour in the file");
    assert_eq!(wrote("opus", "5.6", NOW + HOUR + 2), 1);
    assert_eq!(wrote("opus", "5.5", NOW + HOUR + 3), 1, "a known row that is the newest again");
    assert_eq!(wrote("sonnet", "5.5", NOW + HOUR + 4), 1, "a new row for another setting");
    assert_eq!(wrote("opus", "5.5", NOW + HOUR + 5), 0);
    assert_eq!(dir.saved().len(), 3);
    // Read again: the hour counts from the times in the file.
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let models = ModelsSeen::open(dir.file(), NOW + 2 * HOUR).writing_with(move |_, _| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    models.note("opus", "5.5", NOW + HOUR + 6);
    assert_eq!(writes.load(Ordering::Relaxed), 0);
}

#[test]
fn v4_old_rows_and_rows_over_the_limit_are_dropped() {
    let dir = Dir::new();
    let models = ModelsSeen::open(dir.file(), NOW);
    models.note("old", "x", NOW - 180 * DAY - 1);
    models.note("kept", "x", NOW - 180 * DAY);
    assert_eq!(models.list().len(), 2);
    let again = ModelsSeen::open(dir.file(), NOW);
    assert_eq!(rows(&again), [row("kept", "x")]);
    assert_eq!(dir.saved().len(), 1, "from the file too");
    // While it runs as well.
    again.note("new", "x", NOW + 1);
    assert_eq!(rows(&again), [row("new", "x")]);

    for i in 0..70 {
        again.note(&format!("m{i}"), "x", NOW + 2 + i);
    }
    let left = again.list();
    assert_eq!((left.len(), left[0].asked.as_str(), left[63].asked.as_str()), (64, "m6", "m69"));
    assert_eq!(dir.saved(), left);
    // A file with too many, in any order.
    let many: Vec<Value> = (0..70).rev().map(|i| json!({"asked": format!("m{i}"), "id": "x", "ms": NOW + i})).collect();
    dir.put(&json!({ "models": many }).to_string());
    let read = ModelsSeen::open(dir.file(), NOW + 100).list();
    assert_eq!((read.len(), read[0].asked.as_str()), (64, "m6"));
}

#[test]
fn v4_a_broken_file_is_an_empty_table_that_is_written_anew() {
    let dir = Dir::new();
    for text in ["", "{\"models\": [", "[]", "{\"models\": [{\"asked\": 3}]}"] {
        dir.put(text);
        let models = ModelsSeen::open(dir.file(), NOW);
        assert!(models.list().is_empty(), "{text:?}");
        models.note("opus", "x", NOW);
        assert_eq!(dir.saved().len(), 1, "{text:?}");
    }
    // A time ahead of the clock counts as now: it can't stay on top for good.
    dir.put(&json!({"models": [{"asked": "opus", "id": "x", "ms": NOW + 900 * DAY}]}).to_string());
    assert_eq!(ModelsSeen::open(dir.file(), NOW).list()[0].ms, NOW);
}

#[test]
fn v4_a_failed_write_doesnt_stop_the_turn_and_is_tried_again() {
    let dir = Dir::new();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let failing = fail.clone();
    let models = Arc::new(ModelsSeen::open(dir.file(), NOW).writing_with(move |file, bytes| {
        anyhow::ensure!(!failing.load(Ordering::Relaxed), "disk full");
        crate::store::write_atomic(file, bytes)
    }));
    let (rt, [_, writer, _]) = team(&models, vec![], |g| g.nodes[1].model = "opus".into());
    turn(&rt, writer, "claude-opus-5-6");
    let s = rt.lock();
    assert_eq!(s.nodes[&writer].status, super::Status::Idle);
    assert!(s.requests.values().all(|r| !r.open), "the turn answered");
    drop(s);
    assert!(!dir.file().exists());
    assert_eq!(ran_as(&models, "opus").as_deref(), Some("claude-opus-5-6"), "known in memory");
    fail.store(false, Ordering::Relaxed);
    turn(&rt, writer, "claude-opus-5-6");
    assert_eq!(dir.saved(), models.list(), "the same row again, well within the hour");
}

/// A writer that, the first time, says it has begun and waits to be let go. Returns it with its
/// ends: whoever holds a lock the test needs meanwhile makes it time out, which it reports.
struct Gate {
    begun: mpsc::Receiver<()>,
    go: mpsc::Sender<()>,
    timed_out: Arc<Mutex<bool>>,
    writes: Arc<AtomicUsize>,
}

fn gated(models: ModelsSeen) -> (Arc<ModelsSeen>, Gate) {
    let (begin, begun) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let ends = Mutex::new((begin, wait));
    let gate = Gate { begun, go, timed_out: Arc::new(Mutex::new(false)), writes: Arc::new(AtomicUsize::new(0)) };
    let (timed_out, writes) = (gate.timed_out.clone(), gate.writes.clone());
    let models = models.writing_with(move |file: &Path, bytes: &[u8]| {
        if writes.fetch_add(1, Ordering::Relaxed) == 0 {
            let (begin, wait) = &*ends.lock().unwrap();
            begin.send(()).unwrap();
            *timed_out.lock().unwrap() = wait.recv_timeout(Duration::from_secs(20)).is_err();
        }
        crate::store::write_atomic(file, bytes)
    });
    (Arc::new(models), gate)
}

/// While the write of a turn's thread is held up, this thread can lock the graph and the table.
#[test]
fn v4_no_lock_of_the_graph_or_the_table_is_held_while_the_file_is_written() {
    let dir = Dir::new();
    let (models, gate) = gated(ModelsSeen::open(dir.file(), NOW));
    let (rt, [_, writer, _]) = team(&models, vec![], |g| g.nodes[1].model = "opus".into());
    let job = begin(&rt, writer);
    let reader = rt.clone();
    let turn = std::thread::spawn(move || apply(&reader, &job, &answer("claude-opus-5-6")));
    gate.begun.recv_timeout(Duration::from_secs(20)).expect("the write began");
    // Blocks until the write is over if the turn's thread still holds the state.
    let s = rt.lock();
    assert!(s.nodes[&writer].log.iter().any(|e| e.kind == LogKind::Assistant));
    assert_eq!(s.models.list().len(), 1, "the table can be looked at too, the state held");
    drop(s);
    gate.go.send(()).unwrap();
    assert!(turn.join().unwrap());
    assert!(!*gate.timed_out.lock().unwrap(), "a lock was held while the file was written");
    assert_eq!(dir.saved(), models.list());
}

/// Two rows noted while an older copy is still being written: the file ends with both, by one
/// write more.
#[test]
fn v4_an_older_copy_is_never_the_last_one_written() {
    let dir = Dir::new();
    let (models, gate) = gated(ModelsSeen::open(dir.file(), NOW));
    let note = |id: &'static str, at: i64| {
        let models = models.clone();
        std::thread::spawn(move || models.note("opus", id, at))
    };
    let first = note("claude-opus-5-4", NOW);
    gate.begun.recv_timeout(Duration::from_secs(20)).expect("the first write began");
    let later = [note("claude-opus-5-5", NOW + 1), note("claude-opus-5-6", NOW + 2)];
    let deadline = Instant::now() + Duration::from_secs(20);
    while models.list().len() < 3 {
        assert!(Instant::now() < deadline, "the others note while the first writes");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(gate.writes.load(Ordering::Relaxed), 1, "one writer at a time");
    gate.go.send(()).unwrap();
    first.join().unwrap();
    later.into_iter().for_each(|t| t.join().unwrap());
    assert_eq!(dir.saved(), models.list());
    assert_eq!(dir.saved().len(), 3);
    assert_eq!(gate.writes.load(Ordering::Relaxed), 2, "the one that waited longest took the other's row along");
}

// ---- V7. The command ----

#[test]
fn v7_the_command_passes_the_setting_whatever_the_table_has() {
    for seen in [false, true] {
        let models = Arc::<ModelsSeen>::default();
        if seen {
            for asked in ["opus", "claude-opus-5-5", ""] {
                models.note(asked, "claude-opus-5-6", NOW);
            }
        }
        for (model, passed) in [("opus", Some("opus")), ("claude-opus-5-5", Some("claude-opus-5-5")), ("", None)] {
            let defaults = vec![(Runtime::ClaudeCli, None, settings("opus"))];
            let (rt, [_, writer, _]) = team(&models, defaults, |g| g.nodes[1].model = model.into());
            let job = begin(&rt, writer);
            let (cmd, _) = super::cli::build_claude_command(&job, Path::new("claude"), Path::new("mcp.json"));
            let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            let given = args.iter().position(|a| a == "--model").map(|i| args[i + 1].as_str());
            assert_eq!(given, passed, "seen {seen}: {args:?}");
        }
    }
}

// ---- V8. What agents are told ----

#[test]
fn v8_list_peers_adds_the_version_and_prompts_stay_as_they_are() {
    let models = Arc::<ModelsSeen>::default();
    let defaults =
        vec![(Runtime::ClaudeCli, None, settings("opus")), (Runtime::CodexCli, None, settings("gpt-6.1-sol"))];
    let (rt, [lead, writer, _]) = team(&models, defaults, |g| g.nodes[1].model = "opus".into());
    let peer = |name: &str| {
        let out = rt.tool_list_peers(lead, false);
        out["peers"].as_array().unwrap().iter().find(|p| p["name"] == name).cloned().unwrap()
    };
    let told = || {
        let s = rt.lock();
        let prompts: Vec<String> = s.graph.nodes.iter().map(|n| s.system_text(n)).collect();
        (s.peer_list(lead), s.peer_list(writer), prompts)
    };
    let before = told();
    assert_eq!(peer("writer")["model"], "opus");
    assert!(peer("writer").get("model_version").is_none(), "not known yet");

    models.note("opus", "claude-opus-5-5", NOW);
    models.note("gpt-6.1-sol", "claude-opus-5-5", NOW);
    assert_eq!((&peer("writer")["model"], &peer("writer")["model_version"]), (&json!("opus"), &json!("Opus 5.5")));
    models.note("opus", "claude-opus-5-6", NOW + 1);
    assert_eq!(peer("writer")["model_version"], "Opus 5.6");
    assert!(peer("core").get("model_version").is_none(), "Codex's model has its version");
    assert!(before == told(), "not one character of the prompts changed");
    assert!(!before.2.concat().contains("5.6"));

    // On its CLI's own default as well.
    let mut g = rt.lock().graph.clone();
    g.node_mut(writer).unwrap().model.clear();
    rt.sync_graph(&g);
    assert_eq!((&peer("writer")["model"], &peer("writer")["model_version"]), (&json!("opus"), &json!("Opus 5.6")));

    let defs = crate::mcp::tool_defs();
    let list = defs.as_array().unwrap().iter().find(|d| d["name"] == "list_peers").unwrap();
    assert!(list["description"].as_str().unwrap().ends_with(
        "model_version is what that model last ran as on this machine. When you create an agent, pass the alias (\"opus\"), not a version, unless the user asked for a fixed one."
    ));
}

// ---- V10. The line that ends a turn ----

#[test]
fn v10_the_turn_end_line_names_the_model_that_answered_last() {
    let models = Arc::<ModelsSeen>::default();
    let (rt, [_, writer, _]) = team(&models, vec![], |_| {});
    let line = |events: &[Value]| {
        let job = begin(&rt, writer);
        stream(&rt, &job, events, crate::quota::now_secs());
        let s = rt.lock();
        let end = s.nodes[&writer].log.iter().rev().find(|e| e.usage.is_some()).unwrap();
        assert!(end.kind == LogKind::System);
        end.text.clone()
    };
    assert_eq!(line(&[answer("claude-opus-5-6"), result(Some(0.0123))]), "턴 종료 · Opus 5.6 · 비용 $0.0123");
    assert_eq!(
        line(&[answer("claude-opus-5-5"), answer("claude-opus-5-6"), result(None)]),
        "턴 종료 · Opus 5.6 · 비용을 확인하지 못했어요"
    );
    assert_eq!(line(&[answer("my-proxy/model"), result(None)]), "턴 종료 · my-proxy/model · 비용을 확인하지 못했어요");
    // Nothing of an earlier turn's model.
    assert_eq!(line(&[result(Some(0.0223))]), "턴 종료 · 비용 $0.0100");
    assert_eq!(line(&[result(None)]), "턴 종료 · 비용을 확인하지 못했어요");
}
