//! Saving ahead (quota-routing spec 6): when a limit window runs out at the pace it is used, and
//! the backend's latest reading of each CLI's account, for `list_peers` and for Antigravity
//! failures that don't say when their limit resets (spec 8).

use crate::model::Runtime;
use crate::quota::{AccountQuota, LimitWindow, QuotaInfo, window_minutes_of_label};

/// A week, in minutes.
pub const WEEK_MINUTES: u64 = 10080;
/// From how full a window may warn.
const WARN_FROM_PERCENT: f64 = 50.;
/// How old a reading is before `list_peers` says when it is from.
const OLD_AFTER_SECS: i64 = 3600;
/// How old the backend's reading of Codex and Antigravity may get before `list_peers` asks again.
#[cfg_attr(test, allow(dead_code))]
const REFRESH_AFTER_SECS: i64 = 20 * 60;

/// How long `w` is: what the CLI said, else what its name says (readings saved before the length
/// was kept).
pub fn window_minutes(w: &LimitWindow) -> Option<u64> {
    w.minutes.or_else(|| window_minutes_of_label(&w.label))
}

pub fn is_weekly(w: &LimitWindow) -> bool {
    window_minutes(w) == Some(WEEK_MINUTES)
}

/// When `w` runs out if it is used on as it was since the window started (unix seconds), seen as
/// a straight line. `None` when that can't be told: no length or reset, nothing used, or the
/// window has only just started. A full window ran out now.
pub fn runs_out_at(w: &LimitWindow, now: i64) -> Option<i64> {
    let start = w.resets_at? - window_minutes(w)? as i64 * 60;
    let elapsed = now - start;
    if elapsed <= 0 {
        return None;
    }
    if w.used_percent >= 100. {
        return Some(now);
    }
    if w.used_percent <= 0. {
        return None;
    }
    let per_sec = w.used_percent / elapsed as f64;
    Some(now.saturating_add(((100. - w.used_percent) / per_sec) as i64))
}

/// Whether `w` is half used or more and runs out before it resets, at this pace.
pub fn runs_out_before_reset(w: &LimitWindow, now: i64) -> bool {
    w.used_percent >= WARN_FROM_PERCENT
        && w.resets_at.is_some_and(|reset| runs_out_at(w, now).is_some_and(|at| at < reset))
}

/// The weekly window of an account that matters most: the one that runs out first, else the
/// fullest. Claude has one per model family too, Antigravity one per model group.
pub fn weekly_window(q: &AccountQuota, now: i64) -> Option<&LimitWindow> {
    let weekly = || q.windows.iter().filter(|w| is_weekly(w));
    weekly()
        .filter(|w| runs_out_before_reset(w, now))
        .min_by_key(|w| runs_out_at(w, now))
        .or_else(|| weekly().max_by(|a, b| a.used_percent.total_cmp(&b.used_percent)))
}

/// "화요일 14시": a time this week or next, by the day's name.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn day_and_hour(at: i64) -> Option<String> {
    use chrono::Datelike;
    let at = chrono::DateTime::from_timestamp(at, 0)?.with_timezone(&chrono::Local);
    let day = ["월", "화", "수", "목", "금", "토", "일"][at.weekday().num_days_from_monday() as usize];
    Some(format!("{day}요일 {}", at.format("%-H시")))
}

/// The usage tab's warning under a window that runs out before it resets:
/// `이 속도면 화요일 14시쯤 바닥나요 (초기화 목요일 02:24)`; one already used up says so,
/// `다 썼어요 (초기화 목요일 02:24)`, not when "it runs out" (now).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn warning(w: &LimitWindow, now: i64) -> Option<String> {
    if !runs_out_before_reset(w, now) {
        return None;
    }
    let reset = chrono::DateTime::from_timestamp(w.resets_at?, 0)?.with_timezone(&chrono::Local);
    let reset_day = day_and_hour(w.resets_at?)?;
    let reset_day = reset_day.split(' ').next()?;
    let reset = format!("(초기화 {reset_day} {})", reset.format("%H:%M"));
    if w.used_percent >= 100. {
        return Some(format!("다 썼어요 {reset}"));
    }
    Some(format!("이 속도면 {}쯤 바닥나요 {reset}", day_and_hour(runs_out_at(w, now)?)?))
}

/// Whether the Antigravity window `label` ("Gemini Models · 주간") is of the group that runs
/// `model`: the group's name names the model's family. Not known without a model.
pub fn agy_group_runs(label: &str, model: &str) -> bool {
    let group = label.split(" · ").next().unwrap_or_default().to_ascii_lowercase();
    let model = model.to_ascii_lowercase();
    ["gemini", "claude", "gpt"].iter().any(|family| model.contains(family) && group.contains(family))
}

/// "3h ago", "2d ago".
fn ago(at: i64, now: i64) -> String {
    let secs = (now - at).max(0);
    if secs < 86_400 { format!("{}h ago", secs / 3600) } else { format!("{}d ago", secs / 86_400) }
}

/// What `list_peers` says of a CLI's account beside its limit (spec 6):
/// `{"weekly_used": 82, "runs_out_before_reset": true, "as_of": "3h ago"}`, the last only for a
/// reading older than an hour. `None` without a reading or a weekly window.
pub fn runtime_usage(runtime: Runtime, now: i64) -> Option<serde_json::Map<String, serde_json::Value>> {
    let (q, read_at) = reading(runtime)?;
    let w = weekly_window(&q, now)?;
    let mut out = serde_json::Map::new();
    out.insert("weekly_used".into(), (w.used_percent.round().clamp(0., 100.) as u64).into());
    out.insert("runs_out_before_reset".into(), runs_out_before_reset(w, now).into());
    let at = q.observed_at.unwrap_or(read_at);
    if now - at > OLD_AFTER_SECS {
        out.insert("as_of".into(), ago(at, now).into());
    }
    Some(out)
}

// ---- The backend's latest readings ----

#[cfg(not(test))]
static READINGS: std::sync::Mutex<Vec<(Runtime, AccountQuota, i64)>> = std::sync::Mutex::new(Vec::new());
#[cfg(not(test))]
static LAST_ASKED: std::sync::Mutex<Option<i64>> = std::sync::Mutex::new(None);
/// Claude's reading from its file when this process has none in memory, and when it was read:
/// the file is read once a minute at most (callers hold the runtime's lock).
#[cfg(not(test))]
static CLAUDE_FILE: std::sync::Mutex<Option<(i64, Option<AccountQuota>)>> = std::sync::Mutex::new(None);

#[cfg(test)]
thread_local! {
    // Tests run side by side: each sees only the readings it put in.
    static READINGS: std::cell::RefCell<Vec<(Runtime, AccountQuota, i64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Keeps what a lookup of `runtime`'s account found (Codex and Antigravity; Claude's is kept by
/// [`crate::quota::record_claude_rate_limit`]).
pub fn remember(runtime: Runtime, info: &QuotaInfo) {
    let QuotaInfo::Available(q) = info else { return };
    let entry = (runtime, q.clone(), crate::quota::now_secs());
    let put = |all: &mut Vec<(Runtime, AccountQuota, i64)>| {
        all.retain(|(r, ..)| *r != runtime);
        all.push(entry);
    };
    #[cfg(not(test))]
    if let Ok(mut all) = READINGS.lock() {
        put(&mut all);
    }
    #[cfg(test)]
    READINGS.with(|all| put(&mut all.borrow_mut()));
}

/// The latest reading of `runtime`'s account and when it was taken (unix seconds).
pub fn reading(runtime: Runtime) -> Option<(AccountQuota, i64)> {
    let kept = |all: &Vec<(Runtime, AccountQuota, i64)>| {
        all.iter().find(|(r, ..)| *r == runtime).map(|(_, q, at)| (q.clone(), *at))
    };
    #[cfg(test)]
    return READINGS.with(|all| kept(&all.borrow()));
    #[cfg(not(test))]
    {
        if runtime == Runtime::ClaudeCli {
            let now = crate::quota::now_secs();
            let q = match crate::quota::claude_quota_in_memory() {
                Some(q) => q,
                None => {
                    let mut file = CLAUDE_FILE.lock().ok()?;
                    if file.as_ref().is_none_or(|(at, _)| now - at >= 60) {
                        *file = Some((now, crate::quota::claude_quota_latest()));
                    }
                    file.as_ref()?.1.clone()?
                }
            };
            let at = q.observed_at.unwrap_or(now);
            return Some((q, at));
        }
        READINGS.lock().ok().and_then(|all| kept(&all))
    }
}

/// Asks Codex and Antigravity for their accounts again, on another thread, when the last time is
/// [`REFRESH_AFTER_SECS`] ago (or never). These lookups spend no model tokens.
pub fn refresh_if_old() {
    #[cfg(not(test))]
    {
        let now = crate::quota::now_secs();
        let Ok(mut last) = LAST_ASKED.lock() else { return };
        if last.is_some_and(|at| now - at < REFRESH_AFTER_SECS) {
            return;
        }
        *last = Some(now);
        std::thread::spawn(|| {
            crate::quota::read_snapshot_with(&crate::runtime::health::executable);
        });
    }
}

#[cfg(test)]
#[path = "quota_ahead_tests.rs"]
mod tests;
