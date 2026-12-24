//! Account rate-limit windows of the agent CLIs, read without spending quota.
//!
//! - Codex answers `account/rateLimits/read` over `codex app-server` with the live 5-hour /
//!   weekly usage %. When that fails we fall back to the `rate_limits` it writes into every session
//!   rollout under `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` (the newest one).
//! - Claude: `claude -p --output-format stream-json` emits a `rate_limit_event` each turn; the
//!   runtime records the latest here. For showing, the backend also asks `/usage`
//!   ([`crate::claude_usage`]).
//! - Antigravity has `agy usage --json`, a quota lookup that spends no model tokens.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::codex_limits;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LimitWindow {
    pub label: String,
    pub used_percent: f64,
    /// Unix seconds.
    pub resets_at: Option<i64>,
    /// How long the window is (300: five hours, 10080: a week), where the CLI says; readings saved
    /// before it was kept have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u64>,
}

/// A limit told as how many are left, not of how many: no share can be worked out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LimitCount {
    pub label: String,
    pub left: u64,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountQuota {
    pub windows: Vec<LimitWindow>,
    /// Apart from `windows`, whose readers (and older apps) all go by the share used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counts: Vec<LimitCount>,
    pub plan: Option<String>,
    /// Extra state worth showing (e.g. "크레딧 잔액 12").
    pub note: Option<String>,
    /// Codex's saved limit resets, when an asked one has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<codex_limits::LimitResets>,
    /// When the CLI reported these numbers (unix seconds).
    pub observed_at: Option<i64>,
}

/// Serialized as `{"Available": {...}}` or `{"Missing": "why"}` (`GET /api/quota`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum QuotaInfo {
    Available(AccountQuota),
    /// The CLI can report it, but there is nothing to read yet.
    Missing(String),
}

static CLAUDE_LATEST: Mutex<Option<AccountQuota>> = Mutex::new(None);

/// A refusal observed only in the current Claude turn, never persisted as scheduler state.
#[derive(Clone, Debug, Default)]
pub struct ClaudeRejection {
    pub rate_limit_type: Option<String>,
    pub resets_at: Option<i64>,
}

pub fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// How long a window named by [`window_label`] is: "5시간", "주간" (also after a group name, as
/// in "Gemini · 주간" or "주간 · Opus"), "3일", "2시간".
pub fn window_minutes_of_label(label: &str) -> Option<u64> {
    label.split(" · ").find_map(|part| match part.trim() {
        "주간" => Some(10080),
        p => {
            let (n, unit) = p.split_at(p.find(|c: char| !c.is_ascii_digit())?);
            let n: u64 = n.parse().ok()?;
            match unit {
                "시간" => Some(n * 60),
                "일" => Some(n * 1440),
                _ => None,
            }
        }
    })
}

/// "5시간", "주간", or a plain duration for other window lengths.
pub fn window_label(minutes: u64) -> String {
    match minutes {
        300 => "5시간".into(),
        10080 => "주간".into(),
        m if m % 1440 == 0 => format!("{}일", m / 1440),
        m if m % 60 == 0 => format!("{}시간", m / 60),
        m => format!("{m}분"),
    }
}

/// "2시간 14분 후 초기화" style countdown.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn reset_text(resets_at: i64, now: i64) -> String {
    let left = resets_at - now;
    if left <= 0 {
        return "초기화됨".into();
    }
    // Round up to whole minutes first so 59m01s reads "1시간", never "60분".
    let total_mins = (left + 59) / 60;
    let (d, h, m) = (total_mins / 1440, total_mins % 1440 / 60, total_mins % 60);
    let span = match (d, h, m) {
        (0, 0, m) => format!("{m}분"),
        (0, h, 0) => format!("{h}시간"),
        (0, h, m) => format!("{h}시간 {m}분"),
        (d, 0, _) => format!("{d}일"),
        (d, h, _) => format!("{d}일 {h}시간"),
    };
    format!("{span} 후 초기화")
}

/// Short remaining span without suffix, e.g. "2시간 14분" or "1분 미만".
pub fn remaining_span(resets_at: i64, now: i64) -> String {
    let left = resets_at - now;
    if left <= 0 {
        return "곧".into();
    }
    let total_mins = (left + 59) / 60;
    let (d, h, m) = (total_mins / 1440, total_mins % 1440 / 60, total_mins % 60);
    match (d, h, m) {
        (0, 0, m) => format!("{m}분"),
        (0, h, 0) => format!("{h}시간"),
        (0, h, m) => format!("{h}시간 {m}분"),
        (d, 0, _) => format!("{d}일"),
        (d, h, _) => format!("{d}일 {h}시간"),
    }
}

/// Human-friendly local clock + countdown for a scheduled quota revival, e.g. "05:38 (1시간 42분 후)".
pub fn format_retry_eta(retry_at_secs: i64, now_secs: i64) -> String {
    let clock = chrono::DateTime::from_timestamp(retry_at_secs, 0)
        .map(|utc| utc.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_else(|| "곧".into());
    let span = remaining_span(retry_at_secs, now_secs);
    if span == "곧" { format!("{clock} (곧)") } else { format!("{clock} ({span} 후)") }
}

/// Parses a quota reset timestamp from CLI error text (e.g. "try again at 5:38 AM",
/// "resets at 17:38", "in 2h 15m", "in 45 minutes", or RFC3339).
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_quota_reset_secs(text: &str, now_secs: i64) -> Option<i64> {
    match parse_quota_reset(text, now_secs) {
        ResetTime::Future(at) => Some(at),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ResetTime {
    Future(i64),
    RecentlyPassed(i64),
    Unknown,
}

fn recently_passed(at: i64, now: i64) -> bool {
    at <= now && now - at <= 3600
}

pub(crate) fn has_reset_clock(text: &str) -> bool {
    parse_clock_hhmm(&text.to_ascii_lowercase()).is_some()
}

pub(crate) fn reset_clock_is_near_future(text: &str, now: i64) -> bool {
    let ResetTime::Future(at) = parse_quota_reset(text, now) else { return false };
    at > now && at - now <= 315 * 60
}

pub(crate) fn reset_clock_at_first_seen(text: &str, first_seen: i64) -> Option<i64> {
    match parse_quota_reset(text, first_seen) {
        ResetTime::Future(at) | ResetTime::RecentlyPassed(at) => Some(at),
        ResetTime::Unknown => None,
    }
}

pub(crate) fn weekly_limit(text: &str, rejection: Option<&ClaudeRejection>) -> bool {
    if let Some(kind) = rejection.and_then(|info| info.rate_limit_type.as_deref()) {
        if kind.starts_with("seven_day") {
            return true;
        }
        if kind == "five_hour" {
            return false;
        }
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("weekly")
        || lower.contains("주간")
        || (!five_hour_limit(crate::model::Runtime::ClaudeCli, text, None)
            && (lower.contains("opus") || lower.contains("sonnet")))
}

fn parse_quota_reset(text: &str, now_secs: i64) -> ResetTime {
    // 1. RFC3339 timestamp anywhere in the text (e.g. 2026-12-12T05:38:00Z).
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | ':' | '+' | '.'));
        if cleaned.len() >= 19
            && cleaned.contains('T')
            && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(cleaned)
        {
            let ts = dt.timestamp();
            if ts > now_secs {
                return ResetTime::Future(ts);
            } else if recently_passed(ts, now_secs) {
                return ResetTime::RecentlyPassed(ts);
            }
        }
    }

    let lower = text.to_ascii_lowercase();

    // 2. Relative duration: "in 2h 15m", "in 45 minutes", "in 30s", "2시간 15분 후", "45분 후".
    if let Some(delta) = parse_relative_duration_secs(&lower)
        && delta > 0
    {
        return ResetTime::Future(now_secs + delta);
    }

    // Named regions with fixed modern offsets can be read without changing the process's TZ.
    if let Some((hour24, min)) = parse_clock_hhmm(&lower) {
        let date = parse_reset_date(&lower);
        let zone = lower.rsplit_once('(').and_then(|(_, zone)| zone.split_once(')')).map(|(zone, _)| zone.trim());
        let offset = match zone {
            Some("asia/seoul") => chrono::FixedOffset::east_opt(9 * 3600),
            Some("utc" | "etc/utc" | "gmt") => chrono::FixedOffset::east_opt(0),
            _ => None,
        };
        return match offset {
            Some(zone) => next_clock_secs(&zone, hour24, min, date, now_secs),
            None => next_clock_secs(&chrono::Local, hour24, min, date, now_secs),
        };
    }

    ResetTime::Unknown
}

fn parse_relative_duration_secs(lower: &str) -> Option<i64> {
    let mut total: i64 = 0;
    let mut found = false;
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    for (i, &tok) in tokens.iter().enumerate() {
        let clean = tok.trim_matches(|c: char| !c.is_alphanumeric());
        // Combined token like "2h", "15m", "30s", "2시간", "15분"
        if let Some(n) = clean.strip_suffix("시간").and_then(|s| s.parse::<i64>().ok()) {
            total += n * 3600;
            found = true;
            continue;
        }
        if let Some(n) = clean.strip_suffix("분").and_then(|s| s.parse::<i64>().ok()) {
            total += n * 60;
            found = true;
            continue;
        }
        if let Some(n) = clean.strip_suffix('h').and_then(|s| s.parse::<i64>().ok()) {
            total += n * 3600;
            found = true;
            continue;
        }
        if let Some(n) = clean.strip_suffix('m').and_then(|s| s.parse::<i64>().ok()) {
            total += n * 60;
            found = true;
            continue;
        }
        if let Some(n) = clean.strip_suffix('s').and_then(|s| s.parse::<i64>().ok()) {
            total += n;
            found = true;
            continue;
        }
        // Separated token like "45 minutes", "2 hours", "30 seconds"
        if let Ok(n) = clean.parse::<i64>()
            && let Some(next) = tokens.get(i + 1)
        {
            let unit = next.trim_matches(|c: char| !c.is_alphabetic());
            if matches!(unit, "hour" | "hours" | "hr" | "hrs") {
                total += n * 3600;
                found = true;
            } else if matches!(unit, "minute" | "minutes" | "min" | "mins") {
                total += n * 60;
                found = true;
            } else if matches!(unit, "second" | "seconds" | "sec" | "secs") {
                total += n;
                found = true;
            }
        }
    }
    found.then_some(total)
}

fn parse_clock_hhmm(lower: &str) -> Option<(u32, u32)> {
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    for (i, &tok) in tokens.iter().enumerate() {
        let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ':');
        let (hm, inline_ampm) = if let Some(s) = clean.strip_suffix("am") {
            (s, Some("am"))
        } else if let Some(s) = clean.strip_suffix("pm") {
            (s, Some("pm"))
        } else {
            (clean, None)
        };
        let (h_str, m_str) = hm.split_once(':').unwrap_or((hm, "0"));
        let Ok(h) = h_str.parse::<u32>() else { continue };
        let Ok(m) = m_str.parse::<u32>() else { continue };
        if m >= 60 {
            continue;
        }
        let next_ampm = inline_ampm.or_else(|| {
            tokens
                .get(i + 1)
                .map(|t| t.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
                .filter(|t| matches!(*t, "am" | "pm"))
        });
        if !hm.contains(':') && next_ampm.is_none() {
            continue;
        }
        let hour24 = match next_ampm {
            Some("am") if (1..=12).contains(&h) => h % 12,
            Some("pm") if (1..=12).contains(&h) => (h % 12) + 12,
            None if h < 24 => h,
            _ => continue,
        };
        return Some((hour24, m));
    }
    None
}

fn parse_reset_date(lower: &str) -> Option<(u32, u32, Option<i32>)> {
    let tokens: Vec<_> = lower.split_whitespace().collect();
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    for (index, pair) in tokens.windows(2).enumerate() {
        if let Some(month) =
            months.iter().position(|month| *month == pair[0].trim_matches(|c: char| !c.is_ascii_alphabetic()))
        {
            let Some(day) = pair[1]
                .trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<u32>()
                .ok()
                .filter(|day| (1..=31).contains(day))
            else {
                continue;
            };
            let year = tokens
                .get(index + 2)
                .map(|token| token.trim_matches(|c: char| !c.is_ascii_digit()))
                .filter(|token| token.len() == 4)
                .and_then(|token| token.parse().ok());
            return Some((month as u32 + 1, day, year));
        }
    }
    None
}

fn next_clock_secs<T: chrono::TimeZone>(
    zone: &T,
    hour24: u32,
    min: u32,
    date: Option<(u32, u32, Option<i32>)>,
    now_secs: i64,
) -> ResetTime {
    use chrono::Datelike;
    let Some(now) = chrono::DateTime::from_timestamp(now_secs, 0) else { return ResetTime::Unknown };
    let now_local = now.with_timezone(zone);
    if let Some((month, day, explicit_year)) = date {
        let at_year = |year| {
            let date = chrono::NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour24, min, 0)?;
            Some(zone.from_local_datetime(&date).earliest()?.timestamp())
        };
        let year = explicit_year.unwrap_or_else(|| now_local.year());
        let years = if explicit_year.is_some() { vec![year] } else { vec![year - 1, year, year + 1] };
        if let Some(at) = years.into_iter().filter_map(at_year).find(|&at| recently_passed(at, now_secs)) {
            return ResetTime::RecentlyPassed(at);
        }
        if let Some(at) = at_year(year).filter(|&at| at > now_secs) {
            return ResetTime::Future(at);
        }
        if explicit_year.is_some() {
            return ResetTime::Unknown;
        }
        // Only infer a missing year around New Year; a stale reset must fall back instead.
        return at_year(year + 1)
            .filter(|&at| at > now_secs && at - now_secs <= 60 * 86_400)
            .map_or(ResetTime::Unknown, ResetTime::Future);
    }
    let candidates: Vec<_> = [-1, 0, 1]
        .into_iter()
        .filter_map(|day| {
            let date = now_local.date_naive() + chrono::Duration::days(day);
            Some(zone.from_local_datetime(&date.and_hms_opt(hour24, min, 0)?).earliest()?.timestamp())
        })
        .collect();
    if let Some(&at) = candidates.iter().find(|&&at| recently_passed(at, now_secs)) {
        return ResetTime::RecentlyPassed(at);
    }
    candidates.into_iter().filter(|&at| at > now_secs).min().map_or(ResetTime::Unknown, ResetTime::Future)
}

/// Computes the Unix timestamp (seconds) when a quota-limited node should automatically revive.
/// Uses a Claude rejection's reset first, then error text, local quota windows, and progressive backoff.
#[cfg_attr(not(test), allow(dead_code))]
pub fn quota_retry_at_secs(
    runtime: crate::model::Runtime,
    error_text: &str,
    now_secs: i64,
    prior_retries: u32,
    rejection: Option<&ClaudeRejection>,
) -> i64 {
    quota_retry_plan(runtime, error_text, now_secs, prior_retries, rejection).at_secs
}

/// Which limit window ran out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuotaWindow {
    #[serde(rename = "5h")]
    FiveHour,
    #[serde(rename = "weekly")]
    Weekly,
    #[default]
    #[serde(rename = "unknown")]
    Unknown,
}

/// Which agents of a CLI a limit holds back: the whole account, or only those of one model
/// family (Claude's weekly Opus and Sonnet limits).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuotaScope {
    #[default]
    Account,
    Opus,
    Sonnet,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct QuotaRetry {
    pub at_secs: i64,
    pub backoff: bool,
    pub window: QuotaWindow,
    pub scope: QuotaScope,
    /// When the limit resets, before the wake-up buffer (`at_secs` with backoff).
    pub reset_secs: i64,
}

pub(crate) const BACKOFF_SECS: [i64; 4] = [120, 300, 900, 1800];

/// Added to a known reset: the agent wakes this long after it.
pub(crate) const RESET_BUFFER_SECS: i64 = 15;

pub(crate) fn quota_backoff(now_secs: i64, prior_retries: u32) -> QuotaRetry {
    let at_secs = now_secs + BACKOFF_SECS[(prior_retries as usize).min(BACKOFF_SECS.len() - 1)];
    QuotaRetry { at_secs, backoff: true, window: QuotaWindow::Unknown, scope: QuotaScope::Account, reset_secs: at_secs }
}

/// The window an account-quota label names ("5시간", "주간", "주간 · Opus").
fn window_of_label(label: &str) -> QuotaWindow {
    if label == window_label(300) {
        QuotaWindow::FiveHour
    } else if label.starts_with(&window_label(10080)) {
        QuotaWindow::Weekly
    } else {
        QuotaWindow::Unknown
    }
}

/// The model family a Claude window label limits, if only one.
fn scope_of_label(label: &str) -> QuotaScope {
    let lower = label.to_ascii_lowercase();
    if lower.contains("opus") {
        QuotaScope::Opus
    } else if lower.contains("sonnet") {
        QuotaScope::Sonnet
    } else {
        QuotaScope::Account
    }
}

/// What a failure's own words (and a Claude refusal) say about the window and the scope.
fn window_from_failure(
    runtime: crate::model::Runtime,
    text: &str,
    rejection: Option<&ClaudeRejection>,
) -> (QuotaWindow, QuotaScope) {
    let kind = rejection.and_then(|r| r.rate_limit_type.as_deref());
    let window = if five_hour_limit(runtime, text, rejection) {
        QuotaWindow::FiveHour
    } else if weekly_limit(text, rejection) {
        QuotaWindow::Weekly
    } else {
        QuotaWindow::Unknown
    };
    let scope = match (runtime, kind) {
        (crate::model::Runtime::ClaudeCli, Some(kind)) => scope_of_label(kind),
        (crate::model::Runtime::ClaudeCli, None) if window == QuotaWindow::Weekly => scope_of_label(text),
        _ => QuotaScope::Account,
    };
    (window, scope)
}

#[cfg(test)]
thread_local! {
    static TEST_CODEX_QUOTA: std::cell::RefCell<Option<AccountQuota>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_codex_quota<T>(quota: AccountQuota, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<AccountQuota>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_CODEX_QUOTA.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(TEST_CODEX_QUOTA.with(|slot| slot.replace(Some(quota))));
    run()
}

pub(crate) fn quota_retry_plan(
    runtime: crate::model::Runtime,
    error_text: &str,
    now_secs: i64,
    prior_retries: u32,
    rejection: Option<&ClaudeRejection>,
) -> QuotaRetry {
    quota_retry_plan_for(runtime, "", error_text, now_secs, prior_retries, rejection)
}

/// [`quota_retry_plan`] for an agent that runs `model` ("" when not known): Antigravity's limits
/// are per model group, and only the group of the model tells when it resets.
pub(crate) fn quota_retry_plan_for(
    runtime: crate::model::Runtime,
    model: &str,
    error_text: &str,
    now_secs: i64,
    prior_retries: u32,
    rejection: Option<&ClaudeRejection>,
) -> QuotaRetry {
    quota_retry_plan_with(runtime, error_text, now_secs, prior_retries, rejection, || match runtime {
        crate::model::Runtime::ClaudeCli => claude_quota_latest(),
        crate::model::Runtime::CodexCli => {
            #[cfg(test)]
            if let Some(quota) = TEST_CODEX_QUOTA.with(|slot| slot.borrow().clone()) {
                return Some(quota);
            }
            codex_home().and_then(|h| match read_codex_quota(&h) {
                QuotaInfo::Available(q) => Some(q),
                QuotaInfo::Missing(_) => None,
            })
        }
        // `agy usage` is too slow to ask here: the backend's latest reading, and a fresh one for
        // the next try (spec 8).
        crate::model::Runtime::Agy => {
            crate::quota_ahead::refresh_if_old();
            let (mut q, _) = crate::quota_ahead::reading(crate::model::Runtime::Agy)?;
            q.windows.retain(|w| crate::quota_ahead::agy_group_runs(&w.label, model));
            Some(q)
        }
    })
}

#[cfg(test)]
fn quota_retry_with(
    runtime: crate::model::Runtime,
    error_text: &str,
    now_secs: i64,
    prior_retries: u32,
    rejection: Option<&ClaudeRejection>,
    account: impl FnOnce() -> Option<AccountQuota>,
) -> i64 {
    quota_retry_plan_with(runtime, error_text, now_secs, prior_retries, rejection, account).at_secs
}

fn quota_retry_plan_with(
    runtime: crate::model::Runtime,
    error_text: &str,
    now_secs: i64,
    prior_retries: u32,
    rejection: Option<&ClaudeRejection>,
    account: impl FnOnce() -> Option<AccountQuota>,
) -> QuotaRetry {
    const BUFFER_SECS: i64 = RESET_BUFFER_SECS;
    const MAX_FIVE_HOUR_WAIT: i64 = 5 * 3600 + 15 * 60;
    let backoff = quota_backoff(now_secs, prior_retries);
    let (said_window, said_scope) = window_from_failure(runtime, error_text, rejection);
    let bounded = |reset_secs: i64, five_hour: bool, window: QuotaWindow, scope: QuotaScope| {
        let at_secs = reset_secs + BUFFER_SECS;
        if five_hour && at_secs - now_secs > MAX_FIVE_HOUR_WAIT {
            backoff
        } else {
            let window = if five_hour { QuotaWindow::FiveHour } else { window };
            QuotaRetry { at_secs, backoff: false, window, scope, reset_secs }
        }
    };
    // The account is read once at most, and only where it was read before.
    let mut read_account = Some(account);
    let mut cached: Option<Option<AccountQuota>> = None;
    let mut account = move || cached.get_or_insert_with(|| read_account.take().and_then(|read| read())).clone();
    let five_hour = five_hour_limit(runtime, error_text, rejection);
    if runtime == crate::model::Runtime::ClaudeCli
        && let Some(reset) = rejection.and_then(|info| info.resets_at).filter(|&reset| reset > now_secs)
    {
        return bounded(reset, five_hour, said_window, said_scope);
    }
    match parse_quota_reset(error_text, now_secs) {
        ResetTime::RecentlyPassed(_) => return backoff,
        ResetTime::Future(at) => {
            let from_codex_window = runtime == crate::model::Runtime::CodexCli
                && !five_hour
                && !error_text.to_ascii_lowercase().contains("weekly")
                && parse_reset_date(&error_text.to_ascii_lowercase()).is_none()
                && at + BUFFER_SECS - now_secs > MAX_FIVE_HOUR_WAIT
                && account().is_some_and(|quota| codex_five_hour_only(&quota, error_text, now_secs));
            // The text names no window: the account's exhausted window that resets then does.
            let window = if said_window == QuotaWindow::Unknown && runtime == crate::model::Runtime::CodexCli {
                account().map_or(QuotaWindow::Unknown, |quota| codex_window_resetting_at(&quota, at, now_secs))
            } else {
                said_window
            };
            return bounded(at, five_hour || from_codex_window, window, said_scope);
        }
        ResetTime::Unknown => {}
    }
    if let Some(q) = account() {
        if runtime == crate::model::Runtime::ClaudeCli {
            if let Some((reset, label)) = claude_reset_window(
                &q,
                error_text,
                rejection.and_then(|info| info.rate_limit_type.as_deref()),
                now_secs,
            ) {
                let scope = if rejection.and_then(|r| r.rate_limit_type.as_ref()).is_some() {
                    said_scope
                } else {
                    scope_of_label(&label)
                };
                return bounded(reset, five_hour, window_of_label(&label), scope);
            }
        } else {
            let exhausted = q
                .windows
                .iter()
                .filter(|w| w.used_percent >= 99.0)
                .filter(|w| w.resets_at.is_some_and(|at| at > now_secs))
                .min_by_key(|w| w.resets_at);
            if let Some(window) = exhausted {
                let from_window = runtime == crate::model::Runtime::CodexCli
                    && window.label == window_label(300)
                    && !error_text.to_ascii_lowercase().contains("weekly");
                let named =
                    if said_window == QuotaWindow::Unknown { window_of_label(&window.label) } else { said_window };
                return bounded(window.resets_at.unwrap(), five_hour || from_window, named, QuotaScope::Account);
            }
        }
    }
    backoff
}

/// The window of `quota` that ran out and resets at `at` (to the minute), else the only one that ran out.
fn codex_window_resetting_at(quota: &AccountQuota, at: i64, now_secs: i64) -> QuotaWindow {
    let exhausted: Vec<_> = quota
        .windows
        .iter()
        .filter(|w| w.used_percent >= 99.0 && w.resets_at.is_some_and(|reset| reset > now_secs))
        .collect();
    let same_time = exhausted.iter().find(|w| w.resets_at.is_some_and(|reset| (reset - at).abs() < 60));
    match (same_time, exhausted.as_slice()) {
        (Some(w), _) | (None, [w]) => window_of_label(&w.label),
        _ => QuotaWindow::Unknown,
    }
}

fn five_hour_limit(runtime: crate::model::Runtime, text: &str, rejection: Option<&ClaudeRejection>) -> bool {
    if runtime == crate::model::Runtime::Agy {
        return false;
    }
    if runtime == crate::model::Runtime::ClaudeCli
        && let Some(kind) = rejection.and_then(|r| r.rate_limit_type.as_deref())
    {
        if kind == "five_hour" {
            return true;
        }
        if kind.starts_with("seven_day") {
            return false;
        }
    }
    let lower = text.to_ascii_lowercase();
    !lower.contains("weekly")
        && !lower.contains("주간")
        && ["5-hour", "5 hour", "5h limit", "5시간", "session limit"].iter().any(|hint| lower.contains(hint))
}

fn codex_five_hour_only(quota: &AccountQuota, text: &str, now_secs: i64) -> bool {
    let exhausted: Vec<_> = quota
        .windows
        .iter()
        .filter(|window| window.used_percent >= 99.)
        .filter(|window| {
            window.label != window_label(300)
                || window.resets_at.is_some_and(|at| {
                    at > now_secs
                        || reset_clock_at_first_seen(text, at)
                            .is_some_and(|clock| clock.div_euclid(60) == at.div_euclid(60))
                })
        })
        .collect();
    !exhausted.is_empty() && exhausted.iter().all(|window| window.label == window_label(300))
}

#[cfg(test)]
fn claude_reset(quota: &AccountQuota, text: &str, kind: Option<&str>, now: i64) -> Option<i64> {
    claude_reset_window(quota, text, kind, now).map(|(at, _)| at)
}

/// When the Claude window the failure names resets, and that window's label.
fn claude_reset_window(quota: &AccountQuota, text: &str, kind: Option<&str>, now: i64) -> Option<(i64, String)> {
    let lower = text.to_ascii_lowercase();
    let label = kind.map(claude_window_label).or_else(|| {
        if lower.contains("5-hour") || lower.contains("session limit") {
            Some("5시간".into())
        } else if lower.contains("opus") {
            Some("주간 · Opus".into())
        } else if lower.contains("sonnet") {
            Some("주간 · Sonnet".into())
        } else if lower.contains("weekly") || lower.contains("주간") {
            Some("주간".into())
        } else {
            None
        }
    });
    let latest = |windows: &mut dyn Iterator<Item = &LimitWindow>| {
        windows
            .filter_map(|window| window.resets_at.filter(|&at| at > now).map(|at| (at, window.label.clone())))
            .max_by_key(|(at, _)| *at)
    };
    let matching =
        label.as_ref().and_then(|label| latest(&mut quota.windows.iter().filter(|window| &window.label == label)));
    matching.or_else(|| latest(&mut quota.windows.iter().filter(|window| window.used_percent >= 99.)))
}

/// "방금", "12분 전", "3시간 전", "2일 전".
#[cfg(any(feature = "gui", test))]
pub fn age_text(at: i64, now: i64) -> String {
    let ago = (now - at).max(0);
    match ago {
        0..60 => "방금".into(),
        60..3600 => format!("{}분 전", ago / 60),
        3600..86_400 => format!("{}시간 전", ago / 3600),
        _ => format!("{}일 전", ago / 86_400),
    }
}

// ---- Codex ----

/// Parses a Codex `rate_limits` object (`primary` / `secondary` windows).
pub fn parse_codex_rate_limits(rl: &Value) -> Option<AccountQuota> {
    let windows: Vec<LimitWindow> = ["primary", "secondary"]
        .iter()
        .filter_map(|k| {
            let w = &rl[*k];
            let used = w["used_percent"].as_f64()?;
            Some(LimitWindow {
                label: w["window_minutes"].as_u64().map_or_else(|| (*k).to_string(), window_label),
                used_percent: used,
                resets_at: w["resets_at"].as_i64(),
                minutes: w["window_minutes"].as_u64(),
            })
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    let credits = &rl["credits"];
    let balance = (credits["has_credits"] == true).then(|| credits["balance"].as_str().unwrap_or("?"));
    let used_up = codex_limits::used_up(&windows);
    // A session file doesn't say whether the account can be used.
    let note = codex_limits::status_note(None, used_up, &rl["rate_limit_reached_type"], balance);
    Some(AccountQuota { windows, plan: rl["plan_type"].as_str().map(String::from), note, ..Default::default() })
}

/// Parses the `account/rateLimits/read` result of `codex app-server` (camelCase fields).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn parse_codex_live_rate_limits(result: &Value) -> Option<AccountQuota> {
    let rl = &result["rateLimits"];
    let windows: Vec<LimitWindow> = ["primary", "secondary"]
        .iter()
        .filter_map(|k| {
            let w = &rl[*k];
            let used = w["usedPercent"].as_f64()?;
            Some(LimitWindow {
                label: w["windowDurationMins"].as_u64().map_or_else(|| (*k).to_string(), window_label),
                used_percent: used,
                resets_at: w["resetsAt"].as_i64(),
                minutes: w["windowDurationMins"].as_u64(),
            })
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    let credits = &rl["credits"];
    let balance = (credits["hasCredits"] == true).then(|| credits["balance"].as_str().unwrap_or("?"));
    let used_up = codex_limits::used_up(&windows);
    let allowed = result["ordinaryUsageAllowed"].as_bool();
    let now = now_secs();
    Some(AccountQuota {
        windows,
        plan: rl["planType"].as_str().map(String::from),
        note: codex_limits::status_note(allowed, used_up, &rl["rateLimitReachedType"], balance),
        resets: codex_limits::read_resets(&result["rateLimitResetCredits"], now),
        observed_at: Some(now),
        ..Default::default()
    })
}

/// Live Codex limits through `codex app-server` (`account/rateLimits/read`). Like `agy usage`
/// it is an account lookup that spends no model tokens; the session files only change while
/// Codex runs, so they go stale between runs. Blocking; `None` if Codex is silent. `codex`: the CLI.
pub fn fetch_codex_live(codex: PathBuf) -> Option<AccountQuota> {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Not while it is being installed or updated; the session files answer meanwhile.
    let _lock = crate::runtime::health::use_cli(crate::model::Runtime::CodexCli).ok()?;
    let mut cmd = Command::new(codex);
    cmd.arg("app-server").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        child.kill().ok();
        child.wait().ok();
        return None;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if v["id"] == 2 {
                tx.send(v).ok();
                break;
            }
        }
    });
    let version = env!("CARGO_PKG_VERSION");
    let messages = [
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"clientInfo": {"name": "ai-graph", "version": version}}}),
        serde_json::json!({"jsonrpc": "2.0", "method": "initialized"}),
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "account/rateLimits/read"}),
    ];
    let sent = messages.iter().all(|m| writeln!(stdin, "{m}").is_ok()) && stdin.flush().is_ok();
    let reply = if sent { rx.recv_timeout(Duration::from_secs(15)).ok() } else { None };
    // Closing stdin ends the server on its own (a .cmd shim's node child included); kill if not.
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(2);
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if matches!(child.try_wait(), Ok(None)) {
        child.kill().ok();
    }
    child.wait().ok();
    parse_codex_live_rate_limits(&reply?["result"])
}

/// The newest `rate_limits` in one rollout file, with the line's timestamp.
fn codex_quota_in_file(path: &Path) -> Option<AccountQuota> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().rev().filter(|l| l.contains("\"rate_limits\"")).find_map(|line| {
        let v: Value = serde_json::from_str(line).ok()?;
        let mut q = parse_codex_rate_limits(&v["payload"]["rate_limits"])?;
        q.observed_at =
            v["timestamp"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp());
        Some(q)
    })
}

/// Newest-first `.jsonl` files under `dir`, descending the YYYY/MM/DD tree by name.
fn newest_rollouts(dir: &Path, limit: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for p in entries {
        if out.len() >= limit {
            return;
        }
        if p.is_dir() {
            newest_rollouts(&p, limit, out);
        } else if p.extension().is_some_and(|e| e == "jsonl") {
            out.push(p);
        }
    }
}

pub fn read_codex_quota(codex_home: &Path) -> QuotaInfo {
    let mut files = Vec::new();
    newest_rollouts(&codex_home.join("sessions"), 5, &mut files);
    if files.is_empty() {
        return QuotaInfo::Missing(
            "Codex 세션 기록(~/.codex/sessions)이 없어요. Codex를 한 번 실행하면 표시돼요.".into(),
        );
    }
    files
        .iter()
        .find_map(|f| codex_quota_in_file(f))
        .map(QuotaInfo::Available)
        .unwrap_or_else(|| QuotaInfo::Missing("최근 Codex 세션에 한도 정보가 아직 없어요.".into()))
}

// ---- Claude ----

fn claude_window_label(key: &str) -> String {
    match key {
        "five_hour" => "5시간".into(),
        "seven_day" => "주간".into(),
        "seven_day_opus" => "주간 · Opus".into(),
        "seven_day_sonnet" => "주간 · Sonnet".into(),
        other => other.replace('_', " "),
    }
}

fn claude_window_minutes(key: &str) -> Option<u64> {
    match key {
        "five_hour" => Some(300),
        k if k.starts_with("seven_day") => Some(10080),
        _ => None,
    }
}

/// Parses the `rate_limit_info` of a Claude stream `rate_limit_event`.
pub fn parse_claude_rate_limit(info: &Value) -> Option<AccountQuota> {
    let mut windows: Vec<LimitWindow> = info["unifiedWindows"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, w)| {
            Some(LimitWindow {
                label: claude_window_label(k),
                used_percent: w["utilization"].as_f64()? * 100.,
                resets_at: w["resetsAt"].as_i64(),
                minutes: claude_window_minutes(k),
            })
        })
        .collect();
    if windows.is_empty()
        && let (Some(kind), Some(u)) = (info["rateLimitType"].as_str(), info["utilization"].as_f64())
    {
        windows.push(LimitWindow {
            label: claude_window_label(kind),
            used_percent: u * 100.,
            resets_at: info["resetsAt"].as_i64(),
            minutes: claude_window_minutes(kind),
        });
    }
    if windows.is_empty() {
        return None;
    }
    windows.sort_by_key(|w| (!w.label.starts_with('5'), w.label.clone()));
    let note = match info["status"].as_str() {
        Some("rejected") => Some("한도 도달 — 초기화까지 요청이 거절돼요".to_string()),
        Some("allowed_warning") => Some("한도 경고 구간".to_string()),
        _ => None,
    };
    Some(AccountQuota { windows, note, observed_at: Some(now_secs()), ..Default::default() })
}

fn claude_quota_file() -> std::path::PathBuf {
    crate::store::Store::open_default().root().join("claude-quota.json")
}

/// Called by the runtime (inside the daemon) for every Claude `rate_limit_event`.
pub fn record_claude_rate_limit(info: &Value) {
    if let Some(q) = parse_claude_rate_limit(info) {
        if let Ok(bytes) = serde_json::to_vec(&q) {
            let path = claude_quota_file();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::write(&path, bytes).ok();
        }
        if let Ok(mut slot) = CLAUDE_LATEST.lock() {
            *slot = Some(q);
        }
    }
}

/// Latest Claude quota observed by this process or persisted by the local daemon.
pub fn claude_quota_latest() -> Option<AccountQuota> {
    if let Ok(slot) = CLAUDE_LATEST.lock()
        && let Some(q) = slot.clone()
    {
        return Some(q);
    }
    let bytes = std::fs::read(claude_quota_file()).ok()?;
    serde_json::from_slice::<AccountQuota>(&bytes).ok()
}

/// The latest Claude reading this process has in memory, without reading the file.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn claude_quota_in_memory() -> Option<AccountQuota> {
    CLAUDE_LATEST.lock().ok().and_then(|slot| slot.clone())
}

/// Updates the in-process cache from a backend's `/api/quota/claude` response.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn set_claude_quota_cache(quota: Option<AccountQuota>) {
    if let Ok(mut slot) = CLAUDE_LATEST.lock() {
        *slot = quota;
    }
}

pub fn claude_quota() -> QuotaInfo {
    match claude_quota_latest() {
        Some(q) => QuotaInfo::Available(q),
        None => claude_unknown(),
    }
}

/// Shown while nothing is known of Claude's account.
pub fn claude_unknown() -> QuotaInfo {
    QuotaInfo::Missing("Claude 에이전트가 한 턴 돌면 표시돼요".into())
}

// ---- Antigravity ----

/// "Five Hour Limit Remaining" / window "5h" → "5시간"; "weekly" → "주간".
fn agy_window_label(name: &str) -> String {
    let n = name.to_ascii_lowercase();
    if n.contains("5h") || n.contains("five hour") {
        "5시간".into()
    } else if n.contains("week") {
        "주간".into()
    } else {
        name.trim_end_matches(" Remaining").to_string()
    }
}

fn agy_window(group: &str, window: &str, remaining_fraction: f64, reset: Option<&str>) -> LimitWindow {
    let label = agy_window_label(window);
    LimitWindow {
        minutes: window_minutes_of_label(&label),
        label: format!("{} · {}", group.trim(), label),
        used_percent: ((1. - remaining_fraction) * 100.).clamp(0., 100.),
        resets_at: agy_reset(reset),
    }
}

fn agy_reset(reset: Option<&str>) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(reset?.trim()).ok()?;
    Some(at.timestamp())
}

/// Parses `agy usage --json`: `command.data.groups[].buckets[]`, each with a `remaining_fraction`
/// or, on plans counted in requests, a `remaining_amount` (a 64-bit integer, which JSON made from
/// protobuf may write as text); one with neither isn't known to `agy` itself. Falls back to the tab-separated table in `response` when the structured data is missing.
pub fn parse_agy_usage_json(v: &Value) -> Option<AccountQuota> {
    let (mut windows, mut counts) = (Vec::new(), Vec::new());
    for g in v["command"]["data"]["groups"].as_array().into_iter().flatten() {
        let group = g["name"].as_str().unwrap_or("?");
        for b in g["buckets"].as_array().into_iter().flatten() {
            let Some(window) = b["window"].as_str().or(b["name"].as_str()) else { continue };
            let reset = b["reset_time"].as_str();
            let amount = &b["remaining_amount"];
            if let Some(fraction) = b["remaining_fraction"].as_f64() {
                windows.push(agy_window(group, window, fraction, reset));
            } else if let Some(left) = amount.as_i64().or_else(|| amount.as_str()?.trim().parse().ok()) {
                counts.push(LimitCount {
                    label: format!("{} · {}", group.trim(), agy_window_label(window)),
                    left: left.max(0) as u64,
                    resets_at: agy_reset(reset),
                });
            }
        }
    }
    if windows.is_empty() && counts.is_empty() {
        return v["response"].as_str().and_then(parse_agy_usage_text);
    }
    Some(AccountQuota { windows, counts, observed_at: Some(now_secs()), ..Default::default() })
}

/// Parses plain `agy usage`: "group<TAB>limit name<TAB>86%<TAB>reset time" per line.
pub fn parse_agy_usage_text(text: &str) -> Option<AccountQuota> {
    let windows: Vec<LimitWindow> = text
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
            let [group, name, pct, rest @ ..] = cols.as_slice() else { return None };
            let remaining: f64 = pct.strip_suffix('%')?.trim().parse().ok()?;
            Some(agy_window(group, name, remaining / 100., rest.first().copied()))
        })
        .collect();
    (!windows.is_empty()).then(|| AccountQuota { windows, observed_at: Some(now_secs()), ..Default::default() })
}

/// Runs `agy usage --json` (a quota lookup, not a model call) with the CLI at `agy` (`None`: not
/// installed). Blocking: call off the UI thread.
pub fn read_agy(agy: Option<PathBuf>) -> QuotaInfo {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let Some(agy) = agy else {
        return QuotaInfo::Missing("Antigravity CLI(agy)를 찾지 못했어요.".into());
    };
    let Ok(_lock) = crate::runtime::health::use_cli(crate::model::Runtime::Agy) else {
        return QuotaInfo::Missing("agy를 설치하거나 업데이트하는 중이에요. 끝난 뒤 새로고침해 보세요.".into());
    };
    let mut cmd = Command::new(agy);
    cmd.args(["usage", "--json"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(mut child) = cmd.spawn() else {
        return QuotaInfo::Missing("Antigravity CLI(agy)를 찾지 못했어요.".into());
    };
    // Drain stdout concurrently so a full pipe can never stall the child.
    let reader = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut out = String::new();
            s.read_to_string(&mut out).ok();
            out
        })
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                child.kill().ok();
                child.wait().ok();
                return QuotaInfo::Missing("agy usage가 응답하지 않았어요. 잠시 후 새로고침해 보세요.".into());
            }
        }
    }
    let out = reader.and_then(|r| r.join().ok()).unwrap_or_default();
    serde_json::from_str::<Value>(&out)
        .ok()
        .and_then(|v| parse_agy_usage_json(&v))
        .or_else(|| parse_agy_usage_text(&out))
        .map(QuotaInfo::Available)
        .unwrap_or_else(|| {
            QuotaInfo::Missing("agy usage 출력에서 한도 정보를 읽지 못했어요 (로그인 필요할 수 있어요).".into())
        })
}

/// `~/.codex` (or `$CODEX_HOME`).
pub fn codex_home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("CODEX_HOME") {
        return Some(PathBuf::from(h));
    }
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".codex"))
}

/// Blocking read of the Codex quota: asked live through the CLI at `codex`, else from its session
/// files (also when `codex` is `None`). Run it off the UI thread.
pub fn read_codex(codex: Option<PathBuf>) -> QuotaInfo {
    if let Some(live) = codex.and_then(fetch_codex_live) {
        return QuotaInfo::Available(live);
    }
    match codex_home() {
        Some(h) => read_codex_quota(&h),
        None => QuotaInfo::Missing("홈 폴더를 찾지 못했어요.".into()),
    }
}

/// The quotas that must be fetched (Codex files, `agy usage`); Claude's comes live from the runtime.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub codex: QuotaInfo,
    pub agy: QuotaInfo,
    pub checked_at: i64,
}

/// Blocking: reads Codex and queries agy in parallel. Run it off the UI thread.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn read_snapshot() -> Snapshot {
    read_snapshot_with(&crate::runtime::health::executable)
}

/// [`read_snapshot`] with the CLIs where `locate` finds them.
pub fn read_snapshot_with(locate: &dyn Fn(crate::model::Runtime) -> Option<PathBuf>) -> Snapshot {
    let agy_cli = locate(crate::model::Runtime::Agy);
    let codex_cli = locate(crate::model::Runtime::CodexCli);
    let agy = std::thread::spawn(move || read_agy(agy_cli));
    let codex = read_codex(codex_cli);
    let agy = agy.join().unwrap_or_else(|_| QuotaInfo::Missing("agy usage 조회 중 오류가 났어요.".into()));
    crate::quota_ahead::remember(crate::model::Runtime::CodexCli, &codex);
    crate::quota_ahead::remember(crate::model::Runtime::Agy, &agy);
    Snapshot { codex, agy, checked_at: now_secs() }
}

/// The three CLIs' usage limits as one backend reads them (`GET /api/quota`): each account
/// belongs to the machine the backend runs on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quotas {
    pub claude: QuotaInfo,
    pub codex: QuotaInfo,
    pub agy: QuotaInfo,
    /// Unix seconds.
    pub checked_at: i64,
}

/// Blocking: Claude's from its last turn, Codex and Antigravity asked now (CLIs where `locate`
/// finds them).
pub fn read_quotas(locate: &dyn Fn(crate::model::Runtime) -> Option<PathBuf>) -> Quotas {
    let Snapshot { codex, agy, checked_at } = read_snapshot_with(locate);
    Quotas { claude: claude_quota(), codex, agy, checked_at }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Needs a logged-in `codex`: `cargo test codex_live_lookup -- --ignored`.
    #[cfg(feature = "gui")]
    #[test]
    #[ignore]
    fn codex_live_lookup_answers_without_a_session() {
        let codex = crate::runtime::health::executable(crate::model::Runtime::CodexCli).expect("codex installed");
        let q = fetch_codex_live(codex).expect("codex app-server answered account/rateLimits/read");
        assert!(!q.windows.is_empty());
    }

    #[test]
    fn parses_codex_live_rate_limits() {
        let result = json!({"ordinaryUsageAllowed": true, "rateLimits": {
            "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 1797189525},
            "secondary": {"usedPercent": 12, "windowDurationMins": 10080, "resetsAt": 1797701060},
            "credits": {"hasCredits": false, "unlimited": false, "balance": "0"},
            "planType": "plus", "rateLimitReachedType": null}});
        let q = parse_codex_live_rate_limits(&result).unwrap();
        assert_eq!(q.windows.len(), 2);
        assert_eq!(q.windows[0].label, window_label(300));
        assert_eq!(q.windows[1].used_percent, 12.0);
        assert_eq!(q.windows[1].resets_at, Some(1797701060));
        assert_eq!(q.plan.as_deref(), Some("plus"));
        assert!(q.note.is_none());
        assert!(q.observed_at.is_some());
        let reached = json!({"rateLimits": {"primary": {"usedPercent": 100, "windowDurationMins": 300},
            "rateLimitReachedType": "rate_limit_reached"}});
        assert_eq!(parse_codex_live_rate_limits(&reached).unwrap().note, None, "the bar at 0% says it");
        assert!(parse_codex_live_rate_limits(&json!({"rateLimits": null})).is_none());
    }

    #[test]
    fn parses_codex_rate_limits() {
        let rl = json!({
            "limit_id": "codex",
            "primary": {"used_percent": 5.0, "window_minutes": 300, "resets_at": 1000},
            "secondary": {"used_percent": 1.0, "window_minutes": 10080, "resets_at": 2000},
            "credits": {"has_credits": false, "unlimited": false, "balance": "0"},
            "plan_type": "plus",
            "rate_limit_reached_type": null
        });
        let q = parse_codex_rate_limits(&rl).unwrap();
        assert_eq!(q.plan.as_deref(), Some("plus"));
        assert_eq!(q.note, None);
        assert_eq!(
            q.windows,
            vec![
                LimitWindow { label: "5시간".into(), used_percent: 5.0, resets_at: Some(1000), minutes: Some(300) },
                LimitWindow { label: "주간".into(), used_percent: 1.0, resets_at: Some(2000), minutes: Some(10080) },
            ]
        );
        assert!(parse_codex_rate_limits(&json!(null)).is_none());
        assert!(parse_codex_rate_limits(&json!({"primary": null})).is_none());
    }

    #[test]
    fn reads_newest_codex_rollout() {
        let dir = std::env::temp_dir().join(format!("ai-graph-quota-{}", std::process::id()));
        let day = dir.join("sessions").join("2026").join("12").join("09");
        std::fs::create_dir_all(&day).unwrap();
        let line = |pct: f64| {
            json!({"timestamp": "2026-12-09T14:20:48.774Z", "type": "event_msg", "payload": {
                "type": "token_count",
                "rate_limits": {"primary": {"used_percent": pct, "window_minutes": 300, "resets_at": 1}}
            }})
            .to_string()
        };
        std::fs::write(day.join("rollout-a.jsonl"), format!("{}\n", line(10.))).unwrap();
        std::fs::write(day.join("rollout-b.jsonl"), format!("{}\n{}\n{{}}\n", line(20.), line(30.))).unwrap();
        let QuotaInfo::Available(q) = read_codex_quota(&dir) else { panic!("expected quota") };
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(q.windows[0].used_percent, 30.);
        assert_eq!(q.observed_at, Some(1796826048));
        assert!(
            matches!(read_codex_quota(Path::new("Z:/no/such/dir")), QuotaInfo::Missing(message) if !message.is_empty())
        );
    }

    #[test]
    fn parses_claude_rate_limit_event() {
        let info = json!({
            "status": "allowed_warning", "resetsAt": 3000, "rateLimitType": "seven_day", "utilization": 0.79,
            "unifiedWindows": {
                "seven_day": {"utilization": 0.79, "resetsAt": 3000},
                "five_hour": {"utilization": 0.38, "resetsAt": 1000}
            }
        });
        let q = parse_claude_rate_limit(&info).unwrap();
        assert_eq!(q.windows.len(), 2);
        assert_eq!(q.windows[0].label, "5시간");
        assert!((q.windows[0].used_percent - 38.).abs() < 1e-9);
        assert_eq!(q.windows[1].label, "주간");
        assert_eq!(q.note.as_deref(), Some("한도 경고 구간"));
        // Older events carry only the top-level window.
        let q =
            parse_claude_rate_limit(&json!({"status": "allowed", "rateLimitType": "five_hour", "utilization": 0.1}))
                .unwrap();
        assert_eq!(q.windows.len(), 1);
        assert_eq!(q.note, None);
        assert!(parse_claude_rate_limit(&json!({"status": "allowed"})).is_none());
    }

    /// Trimmed real output of `agy usage --json`.
    const AGY_JSON: &str = r#"{"status":"SUCCESS","response":"Gemini Models\tWeekly Limit Remaining\t86%\t2026-12-16T13:33:59Z\n","command":{"name":"usage","data":{"groups":[
        {"name":"Gemini Models","buckets":[
            {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.86,"reset_time":"2026-12-16T13:33:59Z"},
            {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.48,"reset_time":"2026-12-09T18:33:59Z"}]},
        {"name":"Claude and GPT models","buckets":[
            {"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1}]}]}}}"#;

    /// Made up from the names and types in `agy` itself: no account at hand is counted this way.
    #[test]
    fn agy_limits_told_as_a_count_are_kept_beside_the_shares() {
        let usage = |buckets: Value| {
            parse_agy_usage_json(
                &json!({"command": {"data": {"groups": [{"name": "Gemini Models", "buckets": buckets}]}},
                "response": "Gemini Models\tWeekly Limit Remaining\tquota info unavailable\t\n"}),
            )
        };
        let q = usage(json!([
            {"window": "weekly", "remaining_amount": 1200, "reset_time": "2026-12-16T13:33:59Z"},
            {"window": "5h", "remaining_amount": "35"},
            {"window": "daily", "remaining_amount": 0},
            {"window": "weekly", "remaining_fraction": 0.25, "remaining_amount": 7},
            {"window": "5h"},
            {"window": "5h", "remaining_amount": "many"},
        ]))
        .unwrap();
        let count = |label: &str, left, resets_at| LimitCount { label: label.into(), left, resets_at };
        assert_eq!(
            q.counts,
            [
                count("Gemini Models · 주간", 1200, Some(1797428039)),
                count("Gemini Models · 5시간", 35, None),
                count("Gemini Models · daily", 0, None),
            ]
        );
        // The share is what is shown where there is one.
        assert_eq!(q.windows.iter().map(|w| w.used_percent).collect::<Vec<_>>(), [75.]);

        // Counts only: shown, but no share is made up for those who go by one.
        let q = usage(json!([{"window": "weekly", "remaining_amount": 0}])).unwrap();
        assert_eq!((q.windows.len(), q.counts.len()), (0, 1));
        assert_eq!(crate::quota_ahead::weekly_window(&q, 0), None);
        assert_eq!(serde_json::from_value::<AccountQuota>(serde_json::to_value(&q).unwrap()).unwrap(), q);
        assert_eq!(usage(json!([{"window": "weekly"}])), None, "agy doesn't know either");
        // As before for everyone else: no new field, and an older reading still reads.
        let plain = parse_agy_usage_json(&serde_json::from_str(AGY_JSON).unwrap()).unwrap();
        assert_eq!(serde_json::to_value(&plain).unwrap().get("counts"), None);
    }

    #[test]
    fn parses_agy_usage_json() {
        let q = parse_agy_usage_json(&serde_json::from_str(AGY_JSON).unwrap()).unwrap();
        assert_eq!(q.windows.len(), 3);
        assert_eq!(q.windows[0].label, "Gemini Models · 주간");
        assert!((q.windows[0].used_percent - 14.).abs() < 1e-6);
        assert_eq!(q.windows[0].resets_at, Some(1797428039));
        assert_eq!(q.windows[1].label, "Gemini Models · 5시간");
        assert!((q.windows[1].used_percent - 52.).abs() < 1e-6);
        assert_eq!(q.windows[2].label, "Claude and GPT models · 주간");
        assert_eq!(q.windows[2].used_percent, 0.);
        assert_eq!(q.windows[2].resets_at, None);
        // Without structured groups, the tab-separated `response` table is used.
        let q = parse_agy_usage_json(&json!({"response": "G\tFive Hour Limit Remaining\t25%\t\n"})).unwrap();
        assert_eq!(q.windows[0].label, "G · 5시간");
        assert_eq!(q.windows[0].used_percent, 75.);
        assert!(parse_agy_usage_json(&json!({"status": "ERROR"})).is_none());
    }

    #[test]
    fn parses_agy_usage_text() {
        let text = "Gemini Models\tWeekly Limit Remaining\t87%\t2026-12-16T13:33:59Z\n\
                    Claude and GPT models\tFive Hour Limit Remaining\t100%\t\n\
                    garbage line\n";
        let q = parse_agy_usage_text(text).unwrap();
        assert_eq!(q.windows.len(), 2);
        assert_eq!(q.windows[0].label, "Gemini Models · 주간");
        assert!((q.windows[0].used_percent - 13.).abs() < 1e-6);
        assert_eq!(q.windows[0].resets_at, Some(1797428039));
        assert_eq!(q.windows[1].label, "Claude and GPT models · 5시간");
        assert_eq!(q.windows[1].used_percent, 0.);
        assert_eq!(q.windows[1].resets_at, None);
        assert!(parse_agy_usage_text("not logged in").is_none());
    }

    /// Live smoke test against the installed agy: `cargo test agy_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn agy_live() {
        let info = read_agy(crate::runtime::health::executable(crate::model::Runtime::Agy));
        println!("{info:#?}");
        assert!(matches!(info, QuotaInfo::Available(_)));
    }

    #[test]
    fn formats_windows_and_times() {
        assert_eq!(window_label(300), "5시간");
        assert_eq!(window_label(10080), "주간");
        assert_eq!(window_label(1440), "1일");
        assert_eq!(window_label(120), "2시간");
        assert_eq!(window_label(45), "45분");
        assert_eq!(reset_text(100, 200), "초기화됨");
        assert_eq!(reset_text(100 + 2 * 3600 + 14 * 60, 100), "2시간 14분 후 초기화");
        assert_eq!(reset_text(100 + 3 * 86_400 + 4 * 3600, 100), "3일 4시간 후 초기화");
        assert_eq!(reset_text(130, 100), "1분 후 초기화");
        // Rounding up never produces "60분": 59m01s..59m59s is a full hour.
        assert_eq!(reset_text(59 * 60 + 1, 0), "1시간 후 초기화");
        assert_eq!(reset_text(59 * 60 + 59, 0), "1시간 후 초기화");
        assert_eq!(reset_text(3600 + 59 * 60 + 30, 0), "2시간 후 초기화");
        assert_eq!(reset_text(3600 + 60, 0), "1시간 1분 후 초기화");
        assert_eq!(reset_text(86_400 - 30, 0), "1일 후 초기화");
        assert_eq!(reset_text(59, 0), "1분 후 초기화");
        assert_eq!(age_text(100, 110), "방금");
        assert_eq!(age_text(0, 3 * 3600), "3시간 전");
    }

    #[test]
    fn parses_quota_reset_times_from_cli_errors() {
        let now = local_time(2026, 12, 15, 1, 0, 0);
        // Relative durations (English & Korean)
        assert_eq!(
            parse_quota_reset_secs("Rate limit exceeded. Try again in 2h 15m.", now),
            Some(now + 2 * 3600 + 15 * 60)
        );
        assert_eq!(parse_quota_reset_secs("Please retry in 45 minutes.", now), Some(now + 45 * 60));
        assert_eq!(parse_quota_reset_secs("한도 초과: 30분 후 다시 시도", now), Some(now + 30 * 60));
        // RFC3339
        assert!(parse_quota_reset_secs("resets at 2099-01-01T00:00:00Z", now).unwrap() > now);
        // Wall clock ("try again at 5:38 AM") always resolves to a future local timestamp within 24h
        let at = parse_quota_reset_secs("You've hit your usage limit. try again at 5:38 AM.", now).unwrap();
        assert!(at > now && at <= now + 86_400);
        // Backoff fallback when no reset time is present
        assert_eq!(quota_retry_at_secs(crate::model::Runtime::Agy, "quota exceeded", now, 0, None), now + 120);
        assert_eq!(quota_retry_at_secs(crate::model::Runtime::Agy, "quota exceeded", now, 1, None), now + 300);
        assert_eq!(quota_retry_at_secs(crate::model::Runtime::Agy, "quota exceeded", now, 9, None), now + 1800);
    }

    fn timestamp(text: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp()
    }

    #[test]
    fn claude_reset_clocks_accept_minuteless_and_dated_forms() {
        let now = timestamp("2026-12-15T01:35:00+09:00");
        for (text, expected) in [
            ("resets 3am (Asia/Seoul)", "2026-12-15T03:00:00+09:00"),
            ("resets 3pm (Asia/Seoul)", "2026-12-15T15:00:00+09:00"),
            ("resets 2:30am (Asia/Seoul)", "2026-12-15T02:30:00+09:00"),
            ("resets Dec 18 at 3am (Asia/Seoul)", "2026-12-18T03:00:00+09:00"),
            ("resets Dec 18, 2:30am (Asia/Seoul)", "2026-12-18T02:30:00+09:00"),
            ("resets Dec 18 at 3am (UTC)", "2026-12-18T03:00:00Z"),
        ] {
            assert_eq!(parse_quota_reset_secs(text, now), Some(timestamp(expected)), "{text}");
        }
    }

    #[test]
    fn claude_dated_resets_roll_over_the_year() {
        let now = timestamp("2026-12-31T23:00:00+09:00");
        assert_eq!(
            parse_quota_reset_secs("resets Jan 1 at 3am (Asia/Seoul)", now),
            Some(timestamp("2027-01-01T03:00:00+09:00"))
        );
        assert_eq!(
            parse_quota_reset_secs("resets Jan 1, 2:30am (Asia/Seoul)", now),
            Some(timestamp("2027-01-01T02:30:00+09:00"))
        );
        assert_eq!(
            parse_quota_reset_secs("resets 3am (Asia/Seoul)", now),
            Some(timestamp("2027-01-01T03:00:00+09:00"))
        );
    }

    #[test]
    fn claude_rejection_reset_precedes_text_and_past_reset_uses_text() {
        let now = timestamp("2026-12-15T01:35:00+09:00");
        let mut rejection = ClaudeRejection { rate_limit_type: Some("five_hour".into()), resets_at: Some(now + 3600) };
        let call = |rejection: &ClaudeRejection| {
            quota_retry_with(
                crate::model::Runtime::ClaudeCli,
                "resets 3am (Asia/Seoul)",
                now,
                0,
                Some(rejection),
                || panic!("explicit reset must not read a quota cache"),
            )
        };
        assert_eq!(call(&rejection), now + 3600 + 15);
        rejection.resets_at = Some(now - 1);
        assert_eq!(call(&rejection), timestamp("2026-12-15T03:00:00+09:00") + 15);
    }

    fn windows(now: i64) -> AccountQuota {
        AccountQuota {
            windows: [("5시간", 100), ("주간", 700), ("주간 · Opus", 900), ("주간 · Sonnet", 800)]
                .map(|(label, seconds)| LimitWindow {
                    label: label.into(),
                    used_percent: 100.,
                    resets_at: Some(now + seconds),
                    minutes: None,
                })
                .into(),
            ..Default::default()
        }
    }

    #[test]
    fn claude_reset_uses_the_named_window_and_latest_exhausted_fallback() {
        let now = 1000;
        let quota = windows(now);
        for (text, kind, seconds) in [
            ("weekly limit", None, 700),
            ("Opus limit", None, 900),
            ("Sonnet limit", None, 800),
            ("5-hour limit", None, 100),
            ("5-hour limit on Opus", None, 100),
            ("You've hit your limit", None, 900),
            ("unknown", Some("seven_day"), 700),
            ("unknown", Some("seven_day_opus"), 900),
            ("unknown", Some("seven_day_sonnet"), 800),
            ("weekly limit", Some("five_hour"), 100),
        ] {
            assert_eq!(claude_reset(&quota, text, kind, now), Some(now + seconds), "{text} {kind:?}");
            let rejection = kind.map(|kind| ClaudeRejection { rate_limit_type: Some(kind.into()), resets_at: None });
            assert_eq!(
                quota_retry_with(crate::model::Runtime::ClaudeCli, text, now, 0, rejection.as_ref(), || Some(
                    quota.clone()
                )),
                now + seconds + 15
            );
        }
        let mut unexhausted = quota;
        for window in &mut unexhausted.windows {
            window.used_percent = 50.;
        }
        assert_eq!(claude_reset(&unexhausted, "unknown", None, now), None);
    }

    #[test]
    fn other_runtimes_keep_their_earliest_window_and_backoff_policy() {
        let now = 1000;
        let mut quota = windows(now);
        let rejection = ClaudeRejection { rate_limit_type: Some("seven_day".into()), resets_at: Some(now + 9999) };
        let call = |quota: AccountQuota| {
            quota_retry_with(crate::model::Runtime::CodexCli, "quota exceeded", now, 0, Some(&rejection), || {
                Some(quota)
            })
        };
        assert_eq!(call(quota.clone()), now + 100 + 15);
        for window in &mut quota.windows {
            window.used_percent = 50.;
        }
        assert_eq!(call(quota), now + 120);
        assert_eq!(
            quota_retry_with(crate::model::Runtime::Agy, "quota exceeded", now, 0, Some(&rejection), || None),
            now + 120
        );
    }

    #[test]
    fn claude_past_dated_reset_uses_window_or_backoff() {
        let now = timestamp("2026-12-15T02:00:01+09:00");
        let text = "You've hit your weekly limit · resets Dec 15 at 1am (Asia/Seoul)";
        assert_eq!(parse_quota_reset_secs(text, now), None);
        let rejection = ClaudeRejection { rate_limit_type: Some("seven_day".into()), resets_at: Some(now - 30) };
        for signal in [None, Some(&rejection)] {
            assert_eq!(
                quota_retry_with(crate::model::Runtime::ClaudeCli, text, now, 0, signal, || Some(windows(now))),
                now + 700 + 15
            );
            assert_eq!(quota_retry_with(crate::model::Runtime::ClaudeCli, text, now, 0, signal, || None), now + 120);
        }
    }

    #[test]
    fn codex_past_explicit_dated_reset_uses_window_or_backoff() {
        use chrono::TimeZone;
        let now = chrono::Local.with_ymd_and_hms(2026, 12, 15, 2, 0, 1).earliest().unwrap().timestamp();
        let text = "Try again at Dec 15th, 2026 1:00 AM.";
        assert_eq!(parse_quota_reset_secs(text, now), None);
        assert_eq!(
            quota_retry_with(crate::model::Runtime::CodexCli, text, now, 0, None, || Some(windows(now))),
            now + 100 + 15
        );
        assert_eq!(quota_retry_with(crate::model::Runtime::CodexCli, text, now, 0, None, || None), now + 120);
    }

    #[test]
    fn dated_resets_respect_explicit_year_and_nearby_year_rollover() {
        let now = timestamp("2026-12-15T01:00:30+09:00");
        for (text, expected) in [
            ("resets Jan 2 at 3am (Asia/Seoul)", Some("2027-01-02T03:00:00+09:00")),
            ("resets Dec 18 at 3am (Asia/Seoul)", Some("2026-12-18T03:00:00+09:00")),
            ("resets Dec 18, 2028 at 3am (Asia/Seoul)", Some("2028-12-18T03:00:00+09:00")),
            ("resets Jan 2, 2026 at 3am (Asia/Seoul)", None),
            ("resets Mar 2 at 3am (Asia/Seoul)", None),
        ] {
            assert_eq!(parse_quota_reset_secs(text, now), expected.map(timestamp), "{text}");
        }
    }

    #[test]
    fn reset_date_skips_month_words_without_a_valid_day() {
        let now = timestamp("2026-12-15T01:00:30+09:00");
        for prefix in ["You may try again later.", "mar this", "may 0", "may 32"] {
            let text = format!("{prefix} resets Dec 18 at 3am (Asia/Seoul)");
            assert_eq!(parse_quota_reset_secs(&text, now), Some(timestamp("2026-12-18T03:00:00+09:00")), "{text}");
        }
    }

    fn local_time(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> i64 {
        use chrono::TimeZone;
        chrono::Local.with_ymd_and_hms(year, month, day, hour, min, sec).earliest().unwrap().timestamp()
    }

    #[test]
    fn recent_reset_clocks_use_backoff_without_reading_windows() {
        let now = local_time(2026, 12, 15, 20, 59, 19);
        for runtime in [crate::model::Runtime::ClaudeCli, crate::model::Runtime::CodexCli] {
            for (prior, delay) in [120, 300, 900, 1800, 1800].into_iter().enumerate() {
                let plan = quota_retry_plan_with(
                    runtime,
                    "usage limit · try again at 8:59 PM.",
                    now,
                    prior as u32,
                    None,
                    || panic!("recent resets must skip every account window"),
                );
                assert_eq!(plan.at_secs, now + delay);
                assert!(plan.backoff);
            }
        }
    }

    #[test]
    fn reset_clock_candidates_keep_future_times_and_detect_day_and_year_boundaries() {
        for (now, text, expected) in [
            (
                local_time(2026, 12, 15, 19, 17, 27),
                "try again at 8:59 PM.",
                ResetTime::Future(local_time(2026, 12, 15, 20, 59, 0)),
            ),
            (
                local_time(2026, 12, 15, 23, 30, 0),
                "resets 2:30am",
                ResetTime::Future(local_time(2026, 12, 16, 2, 30, 0)),
            ),
            (
                local_time(2026, 12, 16, 0, 0, 10),
                "resets 11:59pm",
                ResetTime::RecentlyPassed(local_time(2026, 12, 15, 23, 59, 0)),
            ),
            (
                local_time(2027, 1, 1, 0, 0, 10),
                "resets Dec 31 at 11:59pm",
                ResetTime::RecentlyPassed(local_time(2026, 12, 31, 23, 59, 0)),
            ),
            (
                local_time(2027, 1, 1, 0, 0, 10),
                "resets Dec 31, 2026 at 11:59pm",
                ResetTime::RecentlyPassed(local_time(2026, 12, 31, 23, 59, 0)),
            ),
            (
                local_time(2026, 12, 15, 2, 0, 0),
                "resets Dec 15 at 1am",
                ResetTime::RecentlyPassed(local_time(2026, 12, 15, 1, 0, 0)),
            ),
            (local_time(2026, 12, 15, 2, 0, 1), "resets Dec 15, 2026 at 1am", ResetTime::Unknown),
        ] {
            assert_eq!(parse_quota_reset(text, now), expected, "{text}");
        }
    }

    #[test]
    fn recent_dated_resets_skip_a_later_weekly_window() {
        let now = local_time(2026, 12, 15, 1, 0, 30);
        for runtime in [crate::model::Runtime::ClaudeCli, crate::model::Runtime::CodexCli] {
            assert_eq!(
                quota_retry_with(runtime, "usage limit · resets Dec 15 at 1am", now, 0, None, || panic!(
                    "do not select the weekly window after a recent reset"
                )),
                now + 120
            );
        }
    }

    #[test]
    fn five_hour_limits_have_a_315_minute_ceiling_and_weekly_limits_keep_long_waits() {
        use crate::model::Runtime;
        let now = local_time(2026, 12, 15, 12, 0, 0);
        for (kind, reset, expected) in [
            ("five_hour", now + 315 * 60 - 15, now + 315 * 60),
            ("five_hour", now + 315 * 60 - 14, now + 120),
            ("seven_day", now + 4 * 86_400, now + 4 * 86_400 + 15),
            ("seven_day_opus", now + 4 * 86_400, now + 4 * 86_400 + 15),
            ("seven_day_sonnet", now + 4 * 86_400, now + 4 * 86_400 + 15),
        ] {
            let signal = ClaudeRejection { rate_limit_type: Some(kind.into()), resets_at: Some(reset) };
            assert_eq!(
                quota_retry_with(Runtime::ClaudeCli, "unknown rejection", now, 0, Some(&signal), || None),
                expected
            );
        }
        for runtime in [Runtime::ClaudeCli, Runtime::CodexCli] {
            for text in ["5-hour limit · try again in 9 hours", "session limit · try again in 9 hours"] {
                assert_eq!(quota_retry_with(runtime, text, now, 0, None, || None), now + 120);
            }
            assert_eq!(
                quota_retry_with(runtime, "weekly limit · try again in 96 hours", now, 0, None, || None),
                now + 96 * 3600 + 15
            );
            let quota = AccountQuota {
                windows: vec![
                    LimitWindow {
                        label: window_label(300),
                        used_percent: 100.,
                        resets_at: Some(now - 1),
                        minutes: None,
                    },
                    LimitWindow {
                        label: window_label(10080),
                        used_percent: 100.,
                        resets_at: Some(now + 4 * 86400),
                        minutes: None,
                    },
                ],
                ..Default::default()
            };
            assert_eq!(quota_retry_with(runtime, "5-hour limit", now, 0, None, || Some(quota.clone())), now + 120);
            assert_eq!(quota_retry_with(runtime, "weekly limit", now, 0, None, || Some(quota)), now + 4 * 86400 + 15);
        }
    }

    #[test]
    fn codex_window_labels_confirm_five_hour_limits_without_capping_weekly_ones() {
        use crate::model::Runtime;
        let now = local_time(2026, 12, 15, 8, 0, 0);
        let quota = AccountQuota {
            windows: vec![LimitWindow {
                label: window_label(300),
                used_percent: 100.,
                resets_at: Some(now + 9 * 3600),
                minutes: None,
            }],
            ..Default::default()
        };
        for text in ["usage limit", "usage limit · try again at 11pm"] {
            assert_eq!(quota_retry_with(Runtime::CodexCli, text, now, 0, None, || Some(quota.clone())), now + 120);
        }
        assert_eq!(
            quota_retry_with(Runtime::CodexCli, "weekly limit · try again at 11pm", now, 0, None, || Some(quota)),
            local_time(2026, 12, 15, 23, 0, 0) + 15
        );
    }

    #[test]
    fn unknown_and_distant_past_resets_still_use_account_windows() {
        let now = local_time(2026, 12, 15, 3, 0, 0);
        for runtime in [crate::model::Runtime::ClaudeCli, crate::model::Runtime::CodexCli] {
            for text in ["usage limit", "usage limit · resets Dec 15, 2026 at 1am"] {
                assert_eq!(
                    quota_retry_with(runtime, text, now, 0, None, || Some(windows(now))),
                    now + if runtime == crate::model::Runtime::ClaudeCli { 900 } else { 100 } + 15
                );
            }
        }
    }

    #[test]
    fn expired_codex_windows_preserve_later_resets_and_matching_old_clocks() {
        use crate::model::Runtime;
        let now = local_time(2026, 12, 15, 9, 0, 0);
        let quota = AccountQuota {
            windows: vec![
                LimitWindow {
                    label: window_label(300),
                    used_percent: 100.,
                    resets_at: Some(now - 10 * 3600),
                    minutes: None,
                },
                LimitWindow {
                    label: window_label(10080),
                    used_percent: 96.,
                    resets_at: Some(now + 4 * 86400),
                    minutes: None,
                },
            ],
            ..Default::default()
        };
        for (text, expected) in [
            ("Try again at Dec 18th, 2026 8:59 PM.", local_time(2026, 12, 18, 20, 59, 0) + 15),
            ("Try again at 8:59 PM.", local_time(2026, 12, 15, 20, 59, 0) + 15),
            ("Try again at 11 PM.", now + 120),
        ] {
            assert_eq!(
                quota_retry_with(Runtime::CodexCli, text, now, 0, None, || Some(quota.clone())),
                expected,
                "{text}"
            );
        }
        let reset = local_time(2026, 12, 15, 20, 59, 0);
        let quota = AccountQuota {
            windows: vec![LimitWindow {
                label: window_label(300),
                used_percent: 100.,
                resets_at: Some(reset),
                minutes: None,
            }],
            ..Default::default()
        };
        for now in [reset + 19, reset + 2 * 3600] {
            assert_eq!(
                quota_retry_with(Runtime::CodexCli, "Try again at 8:59 PM.", now, 0, None, || Some(quota.clone())),
                now + 120
            );
        }
    }

    #[test]
    fn seven_day_signals_override_absent_or_conflicting_five_hour_text() {
        use crate::model::Runtime;
        let now = local_time(2026, 12, 15, 9, 0, 0);
        let reset = now + 4 * 86400;
        for text in ["unknown rejection", "5-hour limit", "weekly limit and 5-hour limit"] {
            for explicit in [true, false] {
                let rejection =
                    ClaudeRejection { rate_limit_type: Some("seven_day".into()), resets_at: explicit.then_some(reset) };
                let quota = AccountQuota {
                    windows: vec![LimitWindow {
                        label: window_label(10080),
                        used_percent: 100.,
                        resets_at: Some(reset),
                        minutes: None,
                    }],
                    ..Default::default()
                };
                assert_eq!(
                    quota_retry_with(Runtime::ClaudeCli, text, now, 0, Some(&rejection), || Some(quota)),
                    reset + 15,
                    "{text} {explicit}"
                );
            }
        }
    }

    #[test]
    fn weekly_limit_signals_override_conflicting_text() {
        for kind in ["seven_day", "seven_day_opus", "seven_day_sonnet"] {
            let signal = ClaudeRejection { rate_limit_type: Some(kind.into()), resets_at: None };
            assert!(weekly_limit("5-hour limit", Some(&signal)), "{kind}");
        }
        let signal = ClaudeRejection { rate_limit_type: Some("five_hour".into()), resets_at: None };
        for text in ["weekly limit", "Opus limit", "Sonnet limit", "주간 한도"] {
            assert!(!weekly_limit(text, Some(&signal)), "{text}");
        }
    }

    #[test]
    fn codex_without_an_exhausted_window_uses_backoff() {
        use crate::model::Runtime;
        let now = 1000;
        let quota = AccountQuota {
            windows: vec![LimitWindow {
                label: window_label(10080),
                used_percent: 50.,
                resets_at: Some(now + 96 * 3600),
                minutes: None,
            }],
            ..Default::default()
        };
        assert_eq!(quota_retry_with(Runtime::CodexCli, "usage limit", now, 0, None, || Some(quota)), now + 120);
    }

    #[test]
    fn plans_say_which_window_ran_out_and_whom_it_holds_back() {
        use crate::model::Runtime;
        let now = 1_797_000_000;
        let codex = AccountQuota {
            windows: vec![
                LimitWindow { label: window_label(300), used_percent: 20., resets_at: Some(now + 3600), minutes: None },
                LimitWindow {
                    label: window_label(10080),
                    used_percent: 100.,
                    resets_at: Some(now + 3 * 86400),
                    minutes: None,
                },
            ],
            ..Default::default()
        };
        // No "weekly" in the text: the account's exhausted window decides.
        let plan = quota_retry_plan_with(Runtime::CodexCli, "You've hit your usage limit.", now, 0, None, || {
            Some(codex.clone())
        });
        assert!(!plan.backoff);
        assert_eq!((plan.window, plan.scope), (QuotaWindow::Weekly, QuotaScope::Account));
        assert_eq!((plan.reset_secs, plan.at_secs), (now + 3 * 86400, now + 3 * 86400 + 15));
        // The text gives the time; the account still names the window.
        let at = chrono::DateTime::from_timestamp(now + 3 * 86400, 0).unwrap().to_rfc3339();
        let plan =
            quota_retry_plan_with(Runtime::CodexCli, &format!("usage limit · resets {at}"), now, 0, None, || {
                Some(codex.clone())
            });
        assert_eq!((plan.window, plan.reset_secs), (QuotaWindow::Weekly, now + 3 * 86400));
        let plan =
            quota_retry_plan_with(Runtime::CodexCli, "5-hour limit · try again in 2 hours", now, 0, None, || None);
        assert_eq!((plan.window, plan.backoff), (QuotaWindow::FiveHour, false));

        for (kind, window, scope) in [
            ("five_hour", QuotaWindow::FiveHour, QuotaScope::Account),
            ("seven_day", QuotaWindow::Weekly, QuotaScope::Account),
            ("seven_day_opus", QuotaWindow::Weekly, QuotaScope::Opus),
            ("seven_day_sonnet", QuotaWindow::Weekly, QuotaScope::Sonnet),
        ] {
            let rejection = ClaudeRejection { rate_limit_type: Some(kind.into()), resets_at: Some(now + 3600) };
            let plan = quota_retry_plan_with(Runtime::ClaudeCli, "limit", now, 0, Some(&rejection), || {
                panic!("the refusal has the time")
            });
            assert_eq!((plan.window, plan.scope, plan.reset_secs), (window, scope, now + 3600), "{kind}");
        }
        for (text, window, scope) in [
            ("Opus limit", QuotaWindow::Weekly, QuotaScope::Opus),
            ("Sonnet limit", QuotaWindow::Weekly, QuotaScope::Sonnet),
            ("weekly limit", QuotaWindow::Weekly, QuotaScope::Account),
            ("5-hour limit", QuotaWindow::FiveHour, QuotaScope::Account),
        ] {
            let plan = quota_retry_plan_with(Runtime::ClaudeCli, text, now, 0, None, || Some(windows(now)));
            assert_eq!((plan.window, plan.scope), (window, scope), "{text}");
        }
        let plan = quota_retry_plan_with(Runtime::CodexCli, "usage limit", now, 0, None, || None);
        assert!(plan.backoff);
        assert_eq!(plan.window, QuotaWindow::Unknown);
    }
}
