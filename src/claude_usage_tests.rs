//! With a fake CLI: nothing here runs the real one, but for the ignored test at the end.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde_json::json;

use super::*;
use crate::runtime::RuntimeSlots;
use crate::runtime::cli_jobs::fake::{FakeCli, usage_cli};

const NOW: i64 = 1_800_000_000;
const HOUR: i64 = 3600;
const WEEKLY_RESET: i64 = NOW + 48 * HOUR;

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
    let reset = chrono::DateTime::from_timestamp(WEEKLY_RESET, 0).unwrap().to_rfc3339();
    json!([
        {"kind": "weekly_all", "group": "weekly", "percent": 34, "resets_at": reset,
         "scope": null, "severity": "normal", "is_active": false},
        {"kind": "weekly_scoped", "group": "weekly", "percent": 56, "resets_at": reset,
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

fn row_at(label: &str, used_percent: f64, resets_at: Option<i64>, minutes: u64) -> LimitWindow {
    LimitWindow { label: label.into(), used_percent, resets_at, minutes: Some(minutes) }
}

#[test]
fn reads_the_limits_of_the_usage_report() {
    let read = |out: &str| shown(None, parse_usage(out, NOW).as_ref(), NOW);
    let q = read(&output(limits(12.5))).unwrap();
    let reset = Some(WEEKLY_RESET);
    assert_eq!(
        q.windows,
        [
            row_at("5시간", 12.5, None, 300),
            row_at("주간", 34., reset, 10080),
            row_at("주간 · Fable", 56., reset, 10080)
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
    let q = read(&output(odd)).unwrap();
    assert_eq!(q.windows, [row_at("5시간", 100., None, 300), row_at("주간 · Web", 5., None, 10080)]);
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

/// `/usage` at `at` with rows of (kind, model, percent, reset, severity).
fn asked(at: i64, rows: &[(&str, &str, f64, i64, &str)]) -> Reading {
    let rows = rows.iter().map(|(kind, model, percent, reset, severity)| {
        let reset = chrono::DateTime::from_timestamp(*reset, 0).unwrap().to_rfc3339();
        json!({"kind": kind, "percent": percent, "resets_at": reset, "severity": severity,
            "scope": {"model": {"display_name": model}}})
    });
    parse_usage(&output(rows.collect()), at).unwrap()
}

/// A real `rate_limit_event`'s info, read at `at`, with (name, share used, reset).
fn turn(at: i64, status: &str, windows: &[(&str, f64, i64)]) -> AccountQuota {
    let windows: serde_json::Map<_, _> = windows
        .iter()
        .map(|(name, used, reset)| (name.to_string(), json!({"utilization": used, "resetsAt": reset})))
        .collect();
    let q = crate::quota::parse_claude_rate_limit(&json!({"status": status, "unifiedWindows": windows})).unwrap();
    AccountQuota { observed_at: Some(at), ..q }
}

fn lines(q: Option<AccountQuota>) -> Vec<(String, f64)> {
    q.into_iter().flat_map(|q| q.windows).map(|w| (w.label, w.used_percent)).collect()
}

fn line(label: &str, used: f64) -> (String, f64) {
    (label.into(), used)
}

const SOON: i64 = NOW + HOUR;
const LATER: i64 = NOW + 72 * HOUR;

#[test]
fn each_limit_shows_its_newer_reading_and_those_only_one_tells_stay() {
    let usage = |at| {
        asked(
            at,
            &[
                ("session", "", 10., SOON, "normal"),
                ("weekly_all", "", 20., LATER, "normal"),
                ("weekly_scoped", "Fable", 30., LATER, "normal"),
            ],
        )
    };
    let turns = turn(NOW - 5, "allowed", &[("five_hour", 0.5, SOON), ("seven_day", 0.25, LATER)]);
    // While agents work: the turn's numbers, and the model's row beside them.
    let q = shown(Some(&turns), Some(&usage(NOW - 300)), NOW);
    assert_eq!(q.as_ref().unwrap().observed_at, Some(NOW - 300), "not newer than its oldest row");
    assert_eq!(lines(q), [line("5시간", 50.), line("주간", 25.), line("주간 · Fable", 30.)]);
    // `/usage` read since.
    let q = shown(Some(&turns), Some(&usage(NOW - 1)), NOW);
    assert_eq!(q.as_ref().unwrap().observed_at, Some(NOW - 1));
    assert_eq!(lines(q), [line("5시간", 10.), line("주간", 20.), line("주간 · Fable", 30.)]);
    // One alone.
    assert_eq!(lines(shown(Some(&turns), None, NOW)), [line("5시간", 50.), line("주간", 25.)]);
    assert_eq!(shown(None, None, NOW), None);

    // A limit only the turn told, until `/usage` is read again without it. So with its own rows.
    let turns = turn(NOW - 5, "allowed", &[("seven_day_opus", 0.4, LATER)]);
    assert!(lines(shown(Some(&turns), Some(&usage(NOW - 300)), NOW)).contains(&line("주간 · Opus", 40.)));
    let without = asked(NOW, &[("weekly_all", "", 20., LATER, "normal")]);
    assert_eq!(lines(shown(Some(&turns), Some(&without), NOW)), [line("주간", 20.)]);
}

#[test]
fn a_limit_named_differently_by_turns_and_usage_is_one_line() {
    let usage = asked(
        NOW - 300,
        &[
            ("weekly_scoped", "Claude Opus", 10., LATER, "normal"),
            ("weekly_scoped", "Sonnet", 20., LATER, "normal"),
            ("weekly_scoped", "Fable", 30., LATER + 20, "normal"),
        ],
    );
    let told = |names: &[(&str, f64, i64)]| lines(shown(Some(&turn(NOW, "allowed", names)), Some(&usage), NOW));
    assert_eq!(
        told(&[
            ("seven_day_opus", 0.5, LATER),
            ("seven_day_sonnet", 0.6, LATER),
            ("seven_day_overage_included", 0.7, LATER)
        ]),
        [line("주간 · Claude Opus", 50.), line("주간 · Fable", 70.), line("주간 · Sonnet", 60.)]
    );
    // The last name doesn't say the model: another reset is another limit.
    assert_eq!(told(&[("seven_day_overage_included", 0.7, LATER + HOUR)]).len(), 4);
    // Nor with two models it could be.
    let two = asked(
        NOW - 300,
        &[("weekly_scoped", "Fable", 30., LATER, "normal"), ("weekly_scoped", "Other", 40., LATER, "normal")],
    );
    let turns = turn(NOW, "allowed", &[("seven_day_overage_included", 0.7, LATER)]);
    assert_eq!(lines(shown(Some(&turns), Some(&two), NOW)).len(), 3);
}

/// The CLI knows more weekly names than the documented ones, and a turn might tell them.
#[test]
fn a_weekly_limit_of_an_unknown_name_is_not_the_accounts() {
    let usage =
        asked(NOW - 300, &[("weekly_all", "", 20., LATER, "normal"), ("weekly_scoped", "Fable", 30., LATER, "normal")]);
    let told = |names: &[(&str, f64, i64)]| lines(shown(Some(&turn(NOW, "allowed", names)), Some(&usage), NOW));
    let (fable, apps) = (line("주간 · Fable", 30.), line("seven day oauth apps", 90.));
    assert_eq!(
        told(&[("seven_day", 0.25, LATER), ("seven_day_oauth_apps", 0.9, LATER)]),
        [apps.clone(), line("주간", 25.), fable.clone()]
    );
    assert_eq!(told(&[("seven_day_oauth_apps", 0.9, LATER)]), [apps, line("주간", 20.), fable]);
}

#[test]
fn a_limit_that_has_reset_shows_no_old_share() {
    let usage = asked(
        NOW - 300,
        &[("weekly_all", "", 20., LATER, "normal"), ("weekly_scoped", "Fable", 90., SOON, "critical")],
    );
    let turns = turn(NOW - 5, "rejected", &[("five_hour", 1., NOW + 60), ("seven_day", 0.25, LATER)]);
    let at = |now| shown(Some(&turns), Some(&usage), now).unwrap();
    assert_eq!(at(NOW + 59).windows.len(), 3);
    assert_eq!(at(NOW + 59).note.as_deref(), Some("한도 도달 — 초기화까지 요청이 거절돼요"));
    // The 5-hour limit is over, and what was said of it; the model's own warning still holds.
    assert_eq!(lines(Some(at(NOW + 60))), [line("주간", 25.), line("주간 · Fable", 90.)]);
    assert_eq!(at(NOW + 60).note.as_deref(), Some("한도 경고 구간"));
    let later = at(SOON);
    assert_eq!((later.note.clone(), later.observed_at), (None, Some(NOW - 5)));
    assert_eq!(lines(Some(later)), [line("주간", 25.)]);
    assert_eq!(shown(Some(&turns), Some(&usage), LATER), None);
}

#[test]
fn a_warning_goes_with_the_reading_it_came_from() {
    let usage = |at, weekly, fable| {
        asked(at, &[("weekly_all", "", 80., LATER, weekly), ("weekly_scoped", "Fable", 30., LATER, fable)])
    };
    let turns = |status| turn(NOW - 60, status, &[("seven_day", 0.8, LATER)]);
    let note = |status, usage: Reading| shown(Some(&turns(status)), Some(&usage), NOW).unwrap().note;
    let warning = Some("한도 경고 구간".to_string());
    // The turn has newer numbers for the limit `/usage` warned of, and no warning.
    assert_eq!(note("allowed", usage(NOW - 300, "warning", "normal")), None);
    assert_eq!(note("allowed", usage(NOW - 300, "normal", "warning")), warning, "that row still shows");
    assert_eq!(note("allowed_warning", usage(NOW - 300, "normal", "normal")), warning);
    // `/usage` is newer: the turn's note is over.
    assert_eq!(note("rejected", usage(NOW, "normal", "normal")), None);
    assert_eq!(note("rejected", usage(NOW, "warning", "normal")), warning);
}

/// Turns keep their own limits fresh, but not the ones only `/usage` tells.
#[test]
fn while_turns_run_usage_is_asked_for_what_only_it_tells() {
    let old = NOW - 10 * 60;
    let turns = turn(NOW - 1, "allowed", &[("five_hour", 0.5, SOON), ("seven_day", 0.25, LATER)]);
    let same = [("session", "", 1., SOON, "normal"), ("weekly_all", "", 1., LATER, "normal")];
    let more = [same[0], same[1], ("weekly_scoped", "Fable", 1., LATER, "normal")];
    assert!(due(Some(&turns), None, 0, NOW), "never asked: it may tell more");
    assert!(due(Some(&turns), Some(&asked(old, &more)), 0, NOW));
    assert!(!due(Some(&turns), Some(&asked(old + 1, &more)), 0, NOW));
    assert!(!due(Some(&turns), Some(&asked(old, &more)), NOW + 1, NOW), "a failure's wait holds");
    assert!(!due(Some(&turns), Some(&asked(old, &same)), 0, NOW), "the turns tell all of it");
    let rested = AccountQuota { observed_at: Some(old), ..turns };
    assert!(due(Some(&rested), Some(&asked(old, &same)), 0, NOW));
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
    assert_eq!(usage.latest(NOW), None);
    assert!(calls(&cli).is_empty(), "nobody looked yet");

    cli.put("gate", "");
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| (0..20).for_each(|i| usage.watched(NOW + i)));
        }
    });
    assert!(usage.state().asking);
    assert_eq!(usage.latest(NOW), None, "an app doesn't wait for it");
    cli.remove("gate");
    finished(&usage);
    assert_eq!(session(usage.latest(NOW)), Some(12.));
    assert_eq!(calls(&cli).len(), 1, "{:?}", calls(&cli));

    cli.put("report", &output(limits(20.)));
    look(&usage, NOW + 9 * 60);
    assert_eq!((calls(&cli).len(), session(usage.latest(NOW))), (1, Some(12.)));
    look(&usage, NOW + 11 * 60);
    assert_eq!((calls(&cli).len(), session(usage.latest(NOW))), (2, Some(20.)));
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
fn a_model_limit_stays_and_is_kept_fresh_while_turns_run() {
    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    let turn = Arc::new(Mutex::new(of_a_turn(50., NOW - 60)));
    let read = turn.clone();
    let usage = usage_with(&cli, move || Some(read.lock().unwrap().clone()), Duration::from_secs(60));
    let used = |now| lines(usage.latest(now)).into_iter().map(|(_, used)| used).collect::<Vec<_>>();
    assert_eq!(used(NOW), [50.]);
    look(&usage, NOW);
    assert_eq!((calls(&cli).len(), used(NOW)), (1, vec![12., 34., 56.]));
    // A turn every minute.
    for minute in 1..=20 {
        let now = NOW + minute * 60;
        *turn.lock().unwrap() = of_a_turn(50. + minute as f64, now);
        look(&usage, now);
        assert_eq!(calls(&cli).len() as i64, 1 + minute / 10, "minute {minute}");
        assert_eq!(used(now), [50. + minute as f64, 34., 56.]);
    }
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
    assert_eq!(usage.latest(now).unwrap().windows[0].resets_at, Some(reset));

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
    let shown = usage.latest(NOW);
    assert!(shown.is_some());

    // Not logged in, no plan to report on, something else entirely.
    let mut now = NOW + HOUR;
    let bad = [output(json!(null)), "Not logged in · Please run /login\n".to_string(), "{}\n".into(), String::new()];
    for (i, (out, wait)) in bad.iter().zip([30, 60, 120, 120]).enumerate() {
        cli.put("report", out);
        look(&usage, now);
        assert_eq!((calls(&cli).len(), usage.latest(NOW)), (i + 2, shown.clone()));
        look(&usage, now + wait * 60 - 1);
        assert_eq!(calls(&cli).len(), i + 2, "failure {i} waits {wait} min");
        now += wait * 60;
    }

    // One that works starts over.
    cli.put("report", &good);
    look(&usage, now);
    assert_eq!(usage.latest(NOW).unwrap().observed_at, Some(now));
    cli.put("fail", "");
    look(&usage, now + HOUR);
    assert_eq!(usage.state().failures, 1);
    assert_eq!(usage.latest(NOW).unwrap().observed_at, Some(now), "an exit code of failure is one");
}

#[test]
fn an_older_cli_is_never_given_the_text() {
    let cli = usage_cli("2.1.200 (Claude Code)", &output(limits(12.)));
    let usage = usage(&cli);
    look(&usage, NOW);
    assert_eq!((usage.latest(NOW), usage.state().failures), (None, 1));
    assert!(calls(&cli).is_empty(), "it might take it for a prompt");
    // Updated meanwhile: asked at the next try.
    cli.put("version", "2.1.355 (Claude Code)");
    look(&usage, NOW + 30 * 60);
    assert_eq!(session(usage.latest(NOW)), Some(12.));
}

#[test]
fn a_cli_that_does_not_answer_is_stopped() {
    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    cli.put("gate", "");
    let usage = usage_with(&cli, || None, Duration::from_secs(3));
    let from = Instant::now();
    look(&usage, NOW);
    assert!(from.elapsed() < Duration::from_secs(40));
    assert_eq!((usage.latest(NOW), usage.state().failures), (None, 1));
}

#[test]
fn a_missing_cli_or_one_being_updated_is_no_failure() {
    let missing = FakeCli::new(None);
    let nothing = usage(&missing);
    look(&nothing, NOW);
    assert_eq!(nothing.latest(NOW), None);
    let (failures, next) = {
        let state = nothing.state();
        (state.failures, state.next)
    };
    assert_eq!((failures, next), (0, NOW + NOT_NOW_SECS));

    let cli = usage_cli("2.1.355 (Claude Code)", &output(limits(12.)));
    let usage = usage(&cli);
    let update = usage.jobs.lock_cli_for_test(Runtime::ClaudeCli);
    look(&usage, NOW);
    assert_eq!((usage.latest(NOW), usage.state().failures), (None, 0));
    assert!(calls(&cli).is_empty());
    drop(update);
    look(&usage, NOW + NOT_NOW_SECS);
    assert_eq!(session(usage.latest(NOW)), Some(12.));
}

#[test]
fn a_clock_that_was_set_back_does_not_stop_the_lookups() {
    // Known "in the future", or a wait longer than any there is.
    let known = |at| asked(at, &[("session", "", 1., SOON, "normal")]);
    assert!(due(None, Some(&known(NOW + 24 * HOUR)), 0, NOW));
    assert!(due(None, None, NOW + 24 * HOUR, NOW));
    assert!(!due(None, None, NOW + 2 * HOUR, NOW));
    assert!(!due(None, Some(&known(NOW + 30)), 0, NOW), "a small difference is none");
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
    assert_eq!(session(usage.latest(NOW)), Some(12.));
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
    println!("{:?}", q.rows.iter().map(|r| (&r.window.label, r.window.resets_at.is_some())).collect::<Vec<_>>());
    assert!(!q.rows.is_empty());
}
