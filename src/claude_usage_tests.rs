//! With a fake CLI: nothing here runs the real one, but for the ignored test at the end.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde_json::json;

use super::*;
use crate::runtime::RuntimeSlots;
use crate::runtime::cli_jobs::fake::{FakeCli, usage_cli};

const NOW: i64 = 1_800_000_000;
const HOUR: i64 = 3600;

/// What 2.1.355 writes, with other numbers and without the parts not read here.
fn output(limits: Value) -> String {
    [
        json!({"type": "system", "subtype": "init", "tools": ["Bash"], "mcp_servers": []}),
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Current session: 12% used"}]},
            "usage_report": {
                "session": {"total_cost_usd": 0, "model_usage": {}},
                "rate_limits": {"limits": limits, "extra_usage": {"is_enabled": false}}}}),
        json!({"type": "result", "subtype": "success", "num_turns": 0, "total_cost_usd": 0}),
    ]
    .map(|line| format!("{line}\n"))
    .concat()
}

fn limits(session: f64) -> Value {
    json!([
        {"kind": "weekly_all", "group": "weekly", "percent": 34, "resets_at": "2026-12-28T05:00:00+00:00",
         "scope": null, "severity": "normal", "is_active": false},
        {"kind": "weekly_scoped", "group": "weekly", "percent": 56, "resets_at": "2026-12-28T05:00:00+00:00",
         "scope": {"model": {"display_name": "Fable"}, "surface": null}, "severity": "normal", "is_active": false},
        {"kind": "session", "group": "session", "percent": session, "resets_at": null,
         "scope": null, "severity": "normal", "is_active": true},
    ])
}

fn usage(cli: &FakeCli) -> Arc<ClaudeUsage> {
    usage_with(cli, || None, Duration::from_secs(60))
}

fn usage_with(
    cli: &FakeCli,
    turns: impl Fn() -> Option<AccountQuota> + Send + Sync + 'static,
    timeout: Duration,
) -> Arc<ClaudeUsage> {
    let store = cli.dir.join("store");
    let sources = cli.sources("http://127.0.0.1:9/none".into());
    ClaudeUsage::with(&store, CliJobs::new(&store, Arc::<RuntimeSlots>::default(), sources), Box::new(turns), timeout)
}

/// An app looks at `now`, and the lookup, if one started, is over.
fn look(usage: &Arc<ClaudeUsage>, now: i64) {
    usage.watched(now);
    finished(usage);
}

fn finished(usage: &ClaudeUsage) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while usage.state().asking {
        assert!(Instant::now() < deadline, "the lookup doesn't end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What the CLI was asked, `--version` aside.
fn calls(cli: &FakeCli) -> Vec<String> {
    let all = std::fs::read_to_string(cli.dir.join("calls")).unwrap_or_default();
    all.lines().map(|l| l.trim().to_string()).collect()
}

fn of_a_turn(used_percent: f64, at: i64) -> AccountQuota {
    let window = LimitWindow { label: "5시간".into(), used_percent, resets_at: None, minutes: Some(300) };
    AccountQuota { windows: vec![window], observed_at: Some(at), ..Default::default() }
}

fn session(q: Option<AccountQuota>) -> Option<f64> {
    q.map(|q| q.windows[0].used_percent)
}

#[test]
fn reads_the_limits_of_the_usage_report() {
    let q = parse_usage(&output(limits(12.5)), NOW).unwrap();
    let window = |label: &str, used_percent, resets_at, minutes| LimitWindow {
        label: label.into(),
        used_percent,
        resets_at,
        minutes: Some(minutes),
    };
    let reset = Some(1_798_434_000);
    assert_eq!(
        q.windows,
        [
            window("5시간", 12.5, None, 300),
            window("주간", 34., reset, 10080),
            window("주간 · Fable", 56., reset, 10080)
        ]
    );
    assert_eq!((q.note, q.plan, q.observed_at), (None, None, Some(NOW)));

    // Rows it can't read are left out; what the server calls a warning is noted as a turn's is.
    let odd = json!([
        {"kind": "session", "percent": 250, "resets_at": "soon", "severity": "critical"},
        {"kind": "weekly_scoped", "percent": 5, "scope": {"model": null, "surface": {"display_name": "Web"}}},
        {"kind": "weekly_scoped", "percent": 5, "scope": null},
        {"kind": "weekly_all", "percent": "many"},
        {"kind": "monthly", "percent": 5},
        {"percent": 5}, 7, null,
    ]);
    let q = parse_usage(&output(odd), NOW).unwrap();
    assert_eq!(q.windows, [window("5시간", 100., None, 300), window("주간 · Web", 5., None, 10080)]);
    assert_eq!(q.note.as_deref(), Some("한도 경고 구간"));

    for nothing in [json!([]), json!(null), json!({"session": 5}), json!([{"kind": "session"}])] {
        assert_eq!(parse_usage(&output(nothing.clone()), NOW), None, "{nothing}");
    }
    for out in
        ["", "Unknown command: /usage", "{\"usage_report\":", "{\"usage_report\":{\"rate_limits\":null}}", "[]\n7"]
    {
        assert_eq!(parse_usage(out, NOW), None, "{out}");
    }
}

#[test]
fn only_versions_with_a_usage_report_are_asked() {
    for (version, asked) in [
        ("2.1.355 (Claude Code)", true),
        ("2.1.273", true),
        ("3.0.0 (Claude Code)", true),
        ("2.1.272 (Claude Code)", false),
        ("1.9.999 (Claude Code)", false),
        ("Claude Code", false),
        ("", false),
    ] {
        assert_eq!(has_usage_report(version), asked, "{version:?}");
    }
}

#[test]
fn many_apps_looking_make_one_lookup_and_the_next_when_it_is_ten_minutes_old() {
    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    let usage = usage(&cli);
    assert_eq!(usage.latest(), None);
    assert!(calls(&cli).is_empty(), "nobody looked yet");

    cli.put("gate", "");
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| (0..20).for_each(|i| usage.watched(NOW + i)));
        }
    });
    assert!(usage.state().asking);
    assert_eq!(usage.latest(), None, "an app doesn't wait for it");
    cli.remove("gate");
    finished(&usage);
    assert_eq!(session(usage.latest()), Some(12.));
    assert_eq!(calls(&cli).len(), 1, "{:?}", calls(&cli));

    cli.put("report", &output(limits(20.)));
    look(&usage, NOW + 9 * 60);
    assert_eq!((calls(&cli).len(), session(usage.latest())), (1, Some(12.)));
    look(&usage, NOW + 11 * 60);
    assert_eq!((calls(&cli).len(), session(usage.latest())), (2, Some(20.)));
}

#[test]
fn a_lookup_is_no_session_and_leaves_nothing_where_agents_work() {
    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    let usage = usage(&cli);
    look(&usage, NOW);
    let calls = calls(&cli);
    assert_eq!(calls.len(), 1);
    let start =
        "-p /usage --output-format stream-json --verbose --no-session-persistence --strict-mcp-config --settings ";
    assert!(calls[0].starts_with(start), "{calls:?}");
    // Its own folder, with nothing in it but what keeps the user's hooks out.
    let own = cli.dir.join("store").join("claude-usage");
    let cwd = std::fs::read_to_string(cli.dir.join("cwd")).unwrap();
    assert_eq!(std::fs::canonicalize(cwd.trim()).unwrap(), std::fs::canonicalize(&own).unwrap());
    let files: Vec<_> = std::fs::read_dir(&own).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(files, ["settings.json"]);
    let settings: Value = serde_json::from_slice(&std::fs::read(own.join("settings.json")).unwrap()).unwrap();
    assert_eq!(settings, json!({"disableAllHooks": true}));
}

#[test]
fn the_newer_of_a_turns_reading_and_the_lookup_shows() {
    let turn = Arc::new(Mutex::new(Some(of_a_turn(50., NOW - 60))));
    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    let read = turn.clone();
    let usage = usage_with(&cli, move || read.lock().unwrap().clone(), Duration::from_secs(60));

    look(&usage, NOW);
    assert!(calls(&cli).is_empty(), "a turn told a minute ago");
    assert_eq!(session(usage.latest()), Some(50.));

    look(&usage, NOW + HOUR);
    assert_eq!(calls(&cli).len(), 1);
    assert_eq!(session(usage.latest()), Some(12.), "the lookup is newer");

    *turn.lock().unwrap() = Some(of_a_turn(60., NOW + HOUR + 5));
    assert_eq!(session(usage.latest()), Some(60.), "a turn since then is newer");
    look(&usage, NOW + HOUR + 10 * 60);
    assert_eq!(calls(&cli).len(), 1, "and keeps the next lookup away");
}

/// Showing only: what decides how long a turn that hit a limit waits doesn't see the lookup.
#[test]
fn a_lookup_does_not_change_when_a_turn_is_tried_again() {
    let reset = chrono::Utc::now().timestamp() + 3 * 24 * HOUR;
    let at = chrono::DateTime::from_timestamp(reset, 0).unwrap().to_rfc3339();
    let full = json!([{"kind": "weekly_scoped", "percent": 100, "resets_at": at, "severity": "critical",
        "scope": {"model": {"display_name": "Only here"}}}]);
    let cli = usage_cli("2.1.355 (Claude Code)", &output(full));
    let usage = usage(&cli);
    let now = chrono::Utc::now().timestamp();
    look(&usage, now);
    assert_eq!(usage.latest().unwrap().windows[0].resets_at, Some(reset));

    let known = crate::quota::claude_quota_latest();
    assert!(!known.is_some_and(|q| q.windows.iter().any(|w| w.label.contains("Only here"))));
    let plan = crate::quota::quota_retry_plan(Runtime::ClaudeCli, "usage limit reached", now, 0, None);
    assert!(plan.reset_secs != reset && plan.at_secs < reset, "{plan:?}");
}

#[test]
fn a_lookup_that_fails_shows_what_was_there_and_waits_longer_each_time() {
    let good = output(limits(12.));
    let cli = usage_cli("2.1.355 (Claude Code)", &good);
    let usage = usage(&cli);
    look(&usage, NOW);
    let shown = usage.latest();
    assert!(shown.is_some());

    // Not logged in, no plan to report on, something else entirely.
    let mut now = NOW + HOUR;
    let bad = [output(json!(null)), "Not logged in · Please run /login\n".to_string(), "{}\n".into(), String::new()];
    for (i, (out, wait)) in bad.iter().zip([30, 60, 120, 120]).enumerate() {
        cli.put("report", out);
        look(&usage, now);
        assert_eq!((calls(&cli).len(), usage.latest()), (i + 2, shown.clone()));
        look(&usage, now + wait * 60 - 1);
        assert_eq!(calls(&cli).len(), i + 2, "failure {i} waits {wait} min");
        now += wait * 60;
    }

    // One that works starts over.
    cli.put("report", &good);
    look(&usage, now);
    assert_eq!(usage.latest().unwrap().observed_at, Some(now));
    cli.put("fail", "");
    look(&usage, now + HOUR);
    assert_eq!(usage.state().failures, 1);
    assert_eq!(usage.latest().unwrap().observed_at, Some(now), "an exit code of failure is one");
}

#[test]
fn an_older_cli_is_never_given_the_text() {
    let cli = usage_cli("2.1.200 (Claude Code)", &output(limits(12.)));
    let usage = usage(&cli);
    look(&usage, NOW);
    assert_eq!((usage.latest(), usage.state().failures), (None, 1));
    assert!(calls(&cli).is_empty(), "it might take it for a prompt");
    // Updated meanwhile: asked at the next try.
    cli.put("version", "2.1.355 (Claude Code)");
    look(&usage, NOW + 30 * 60);
    assert_eq!(session(usage.latest()), Some(12.));
}

#[test]
fn a_cli_that_does_not_answer_is_stopped() {
    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    cli.put("gate", "");
    let usage = usage_with(&cli, || None, Duration::from_secs(3));
    let from = Instant::now();
    look(&usage, NOW);
    assert!(from.elapsed() < Duration::from_secs(40));
    assert_eq!((usage.latest(), usage.state().failures), (None, 1));
}

#[test]
fn a_missing_cli_or_one_being_updated_is_no_failure() {
    let missing = FakeCli::new(None);
    let nothing = usage(&missing);
    look(&nothing, NOW);
    assert_eq!(nothing.latest(), None);
    let (failures, next) = {
        let state = nothing.state();
        (state.failures, state.next)
    };
    assert_eq!((failures, next), (0, NOW + NOT_NOW_SECS));

    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    let usage = usage(&cli);
    let update = usage.jobs.lock_cli_for_test(Runtime::ClaudeCli);
    look(&usage, NOW);
    assert_eq!((usage.latest(), usage.state().failures), (None, 0));
    assert!(calls(&cli).is_empty());
    drop(update);
    look(&usage, NOW + NOT_NOW_SECS);
    assert_eq!(session(usage.latest()), Some(12.));
}

#[test]
fn a_clock_that_was_set_back_does_not_stop_the_lookups() {
    // Known "in the future", or a wait longer than any there is.
    assert!(due(Some(NOW + 24 * HOUR), 0, NOW));
    assert!(due(None, NOW + 24 * HOUR, NOW));
    assert!(!due(None, NOW + 2 * HOUR, NOW));
    assert!(!due(Some(NOW + 30), 0, NOW), "a small difference is none");
}

#[test]
fn a_lookup_that_panics_lets_the_next_one_start() {
    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    let usage = usage(&cli);
    let ended = Arc::new(AtomicBool::new(false));
    usage.state().asking = true;
    let (lookup, seen) = (Lookup { of: usage.clone(), now: NOW, asked: Asked::Failed }, ended.clone());
    std::thread::spawn(move || {
        let _lookup = lookup;
        seen.store(true, Ordering::SeqCst);
        panic!("a test's own panic");
    })
    .join()
    .unwrap_err();
    assert!(ended.load(Ordering::SeqCst) && !usage.state().asking);
    look(&usage, NOW + 30 * 60);
    assert_eq!(session(usage.latest()), Some(12.));
}

/// Needs a logged-in `claude` and uses no tokens: `cargo test claude_usage_live -- --ignored`.
#[test]
#[ignore]
fn claude_usage_live_lookup_answers() {
    let cli = FakeCli::new(None);
    let usage = usage(&cli);
    let claude = crate::runtime::health::executable(Runtime::ClaudeCli).expect("claude installed");
    let q = usage.run(&claude, crate::quota::now_secs()).expect("a usage report");
    // Names only: the numbers are the user's.
    println!("{:?}", q.windows.iter().map(|w| (&w.label, w.resets_at.is_some())).collect::<Vec<_>>());
    assert!(!q.windows.is_empty());
}
