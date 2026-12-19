//! Saving ahead (quota-routing spec 11, stage 3: tests 1 and 2, and spec 8's Antigravity reset).

use serde_json::json;

use super::*;
use crate::quota::{parse_agy_usage_json, parse_claude_rate_limit, parse_codex_live_rate_limits};

const NOW: i64 = 1_800_000_000;
const HOUR: i64 = 3600;
const DAY: i64 = 86_400;

fn window(label: &str, minutes: Option<u64>, used: f64, resets_in: i64) -> LimitWindow {
    LimitWindow { label: label.into(), used_percent: used, resets_at: Some(NOW + resets_in), minutes }
}

fn five_hour(used: f64, resets_in: i64) -> LimitWindow {
    window("5시간", Some(300), used, resets_in)
}

fn weekly(used: f64, resets_in: i64) -> LimitWindow {
    window("주간", Some(WEEK_MINUTES), used, resets_in)
}

#[test]
fn five_hours_run_out_on_a_straight_line() {
    // 3 of 5 hours gone, 60% used: 20% an hour, the rest lasts exactly until the reset.
    let even = five_hour(60., 2 * HOUR);
    assert_eq!(runs_out_at(&even, NOW), Some(NOW + 2 * HOUR));
    assert!(!runs_out_before_reset(&even, NOW), "not before the reset");
    // 90%: 30% an hour, 20 minutes left of the 2 hours.
    let fast = five_hour(90., 2 * HOUR);
    assert_eq!(runs_out_at(&fast, NOW), Some(NOW + 20 * 60));
    assert!(runs_out_before_reset(&fast, NOW));
}

#[test]
fn a_week_warns_from_half_used() {
    // 5 of 7 days gone.
    let w = weekly(82., 2 * DAY);
    let at = runs_out_at(&w, NOW).unwrap();
    assert!(at > NOW + DAY && at < NOW + 2 * DAY, "about 1.1 days: {}", (at - NOW) as f64 / DAY as f64);
    assert!(runs_out_before_reset(&w, NOW));
    // On the way to run out, but less than half used: no warning yet.
    let early = weekly(45., 6 * DAY);
    assert!(runs_out_at(&early, NOW).unwrap() < NOW + 6 * DAY);
    assert!(!runs_out_before_reset(&early, NOW));
}

#[test]
fn nothing_is_told_at_the_start_or_without_a_length() {
    // The window starts now, or later (a reset further away than its length).
    assert_eq!(runs_out_at(&weekly(60., 7 * DAY), NOW), None);
    assert_eq!(runs_out_at(&weekly(60., 8 * DAY), NOW), None);
    assert!(!runs_out_before_reset(&weekly(60., 7 * DAY), NOW));
    // Nothing used yet.
    assert_eq!(runs_out_at(&weekly(0., 2 * DAY), NOW), None);
    // No length and a name that doesn't tell one, or no reset.
    let unnamed = window("primary", None, 90., HOUR);
    assert_eq!(runs_out_at(&unnamed, NOW), None);
    assert!(!runs_out_before_reset(&unnamed, NOW));
    let no_reset = LimitWindow { resets_at: None, ..weekly(90., DAY) };
    assert_eq!(runs_out_at(&no_reset, NOW), None);
    // A reading saved before lengths were kept: the name tells it.
    assert_eq!(runs_out_at(&window("주간", None, 82., 2 * DAY), NOW), runs_out_at(&weekly(82., 2 * DAY), NOW));
}

#[test]
fn a_full_window_has_run_out() {
    let full = weekly(100., 2 * DAY);
    assert_eq!(runs_out_at(&full, NOW), Some(NOW));
    assert!(runs_out_before_reset(&full, NOW));
    let reset_passed = weekly(100., -HOUR);
    assert!(!runs_out_before_reset(&reset_passed, NOW), "it has reset meanwhile");
}

#[test]
fn window_lengths_come_from_each_cli() {
    let codex = parse_codex_live_rate_limits(&json!({"rateLimits": {
        "primary": {"usedPercent": 10, "windowDurationMins": 300, "resetsAt": NOW},
        "secondary": {"usedPercent": 20, "windowDurationMins": 10080, "resetsAt": NOW}}}))
    .unwrap();
    assert_eq!(codex.windows.iter().map(|w| w.minutes).collect::<Vec<_>>(), [Some(300), Some(WEEK_MINUTES)]);
    let claude = parse_claude_rate_limit(&json!({"unifiedWindows": {
        "five_hour": {"utilization": 0.1, "resetsAt": NOW},
        "seven_day_opus": {"utilization": 0.2, "resetsAt": NOW}}}))
    .unwrap();
    assert_eq!(claude.windows.iter().map(|w| w.minutes).collect::<Vec<_>>(), [Some(300), Some(WEEK_MINUTES)]);
    let agy = parse_agy_usage_json(&json!({"command": {"data": {"groups": [{"name": "Gemini", "buckets": [
        {"window": "weekly", "remaining_fraction": 0.5},
        {"window": "5h", "remaining_fraction": 0.5},
        {"name": "Other Limit Remaining", "remaining_fraction": 0.5}]}]}}}))
    .unwrap();
    assert_eq!(agy.windows.iter().map(|w| w.minutes).collect::<Vec<_>>(), [Some(WEEK_MINUTES), Some(300), None]);
    for (label, minutes) in
        [("주간 · Opus", Some(WEEK_MINUTES)), ("3일", Some(4320)), ("2시간", Some(120)), ("primary", None)]
    {
        assert_eq!(window_minutes(&window(label, None, 1., 0)), minutes, "{label}");
    }
}

#[test]
fn the_weekly_window_that_matters_is_the_one_that_runs_out() {
    let q = AccountQuota {
        windows: vec![five_hour(99., HOUR), weekly(95., HOUR), window("주간 · Opus", None, 60., 5 * DAY)],
        ..Default::default()
    };
    let w = weekly_window(&q, NOW).unwrap();
    assert!(!runs_out_before_reset(&q.windows[1], NOW));
    assert_eq!(
        w.label, "주간 · Opus",
        "95% lasts its last hour; 60% after 2 days doesn't last 5 more, though less full"
    );
    let calm = AccountQuota {
        windows: vec![weekly(10., DAY), window("주간 · Opus", None, 30., DAY)],
        ..Default::default()
    };
    assert_eq!(weekly_window(&calm, NOW).unwrap().label, "주간 · Opus", "the fullest");
    let no_week = AccountQuota { windows: vec![five_hour(99., HOUR)], ..Default::default() };
    assert!(weekly_window(&no_week, NOW).is_none());
}

#[test]
fn the_usage_tab_says_when_it_runs_out_and_when_it_resets() {
    let w = weekly(82., 2 * DAY);
    let text = warning(&w, NOW).unwrap();
    let local = |at: i64| chrono::DateTime::from_timestamp(at, 0).unwrap().with_timezone(&chrono::Local);
    let reset = local(NOW + 2 * DAY);
    assert!(text.starts_with("이 속도면 ") && text.contains("시쯤 바닥나요 (초기화 "), "{text}");
    assert!(text.ends_with(&format!("요일 {})", reset.format("%H:%M"))), "{text}");
    assert_eq!(warning(&weekly(30., 2 * DAY), NOW), None, "nothing while it lasts");
    // Used up: not "runs out about now".
    let full = warning(&weekly(100., 2 * DAY), NOW).unwrap();
    let reset_part = &text[text.find("(초기화 ").unwrap()..];
    assert_eq!(full, format!("다 썼어요 {reset_part}"));
}

#[test]
fn list_peers_gets_the_weekly_use_and_how_old_it_is() {
    let now = crate::quota::now_secs();
    let reading = |used: f64, observed: i64| {
        QuotaInfo::Available(AccountQuota {
            windows: vec![
                LimitWindow {
                    label: "5시간".into(),
                    used_percent: 5.,
                    resets_at: Some(now + HOUR),
                    minutes: Some(300),
                },
                LimitWindow {
                    label: "주간".into(),
                    used_percent: used,
                    resets_at: Some(now + 2 * DAY),
                    minutes: Some(WEEK_MINUTES),
                },
            ],
            observed_at: Some(observed),
            ..Default::default()
        })
    };
    assert!(runtime_usage(Runtime::CodexCli, now).is_none(), "no reading");
    remember(Runtime::CodexCli, &reading(82.4, now - 3 * HOUR - 60));
    assert_eq!(
        serde_json::Value::Object(runtime_usage(Runtime::CodexCli, now).unwrap()),
        json!({ "weekly_used": 82, "runs_out_before_reset": true, "as_of": "3h ago" })
    );
    remember(Runtime::CodexCli, &reading(20., now - 60));
    assert_eq!(
        serde_json::Value::Object(runtime_usage(Runtime::CodexCli, now).unwrap()),
        json!({ "weekly_used": 20, "runs_out_before_reset": false }),
        "a fresh reading says no time"
    );
    remember(Runtime::CodexCli, &reading(20., now - 3 * DAY));
    assert_eq!(runtime_usage(Runtime::CodexCli, now).unwrap()["as_of"], "3d ago");
    remember(Runtime::CodexCli, &QuotaInfo::Missing("gone".into()));
    assert!(runtime_usage(Runtime::CodexCli, now).is_some(), "a failed lookup keeps the last reading");
    assert!(runtime_usage(Runtime::Agy, now).is_none(), "each CLI by itself");
}

#[test]
fn an_antigravity_limit_without_a_time_waits_for_the_reset_of_its_model_group() {
    let now = crate::quota::now_secs();
    let text = "RESOURCE_EXHAUSTED: You have exhausted your capacity on this model.";
    let plan = |model: &str| crate::quota::quota_retry_plan_for(Runtime::Agy, model, text, now, 0, None);
    assert!(plan("gemini-3-pro").backoff, "nothing known yet");
    let reset = now + 3 * HOUR;
    let other_reset = now + 5 * DAY;
    let week = |label: &str, used: f64, resets_at: i64| LimitWindow {
        label: label.into(),
        used_percent: used,
        resets_at: Some(resets_at),
        minutes: Some(WEEK_MINUTES),
    };
    remember(
        Runtime::Agy,
        &QuotaInfo::Available(AccountQuota {
            windows: vec![
                LimitWindow {
                    label: "Gemini Models · 5시간".into(),
                    used_percent: 40.,
                    resets_at: Some(now + HOUR),
                    minutes: Some(300),
                },
                week("Gemini Models · 주간", 100., reset),
                week("Claude and GPT models · 주간", 100., other_reset),
            ],
            ..Default::default()
        }),
    );
    let gemini = plan("gemini-3-pro");
    assert!(!gemini.backoff);
    assert_eq!(gemini.reset_secs, reset);
    assert!(gemini.at_secs >= reset && gemini.at_secs - reset < 5 * 60, "a little after the reset");
    assert_eq!(plan("claude-sonnet-5").reset_secs, other_reset, "its own group's, though later");
    assert!(plan("").backoff, "without the model the group isn't known");
    assert!(crate::quota::quota_retry_plan(Runtime::Agy, text, now, 0, None).backoff);

    // Another group ran out; this one has room: a short wait, not that group's days.
    remember(
        Runtime::Agy,
        &QuotaInfo::Available(AccountQuota {
            windows: vec![
                week("Gemini Models · 주간", 30., reset),
                week("Claude and GPT models · 주간", 100., other_reset),
            ],
            ..Default::default()
        }),
    );
    assert!(plan("gemini-3-pro").backoff);
}

#[test]
fn an_antigravity_group_is_known_by_its_models_family() {
    assert!(agy_group_runs("Gemini Models · 주간", "Gemini-3-Pro"));
    assert!(agy_group_runs("Claude and GPT models · 5시간", "gpt-oss-120b"));
    assert!(agy_group_runs("Claude and GPT models · 5시간", "claude-opus-5"));
    assert!(!agy_group_runs("Claude and GPT models · 5시간", "gemini-3-flash"));
    assert!(!agy_group_runs("Gemini Models · 주간", ""));
    assert!(!agy_group_runs("Other · 주간", "some-model"));
}
