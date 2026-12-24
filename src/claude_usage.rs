//! Claude's account limits asked with `claude -p "/usage"`, which calls no model (zero tokens).
//!
//! Turns tell them too (`rate_limit_event`, [`crate::quota::record_claude_rate_limit`]), but only
//! while agents work: this fills in before the first turn and after a long rest. It is for
//! showing only. The reading stays here, apart from the turns' one, because that one decides how
//! long a turn that hit a limit waits.
//!
//! The backend asks, and only while an app looks ([`ClaudeUsage::watched`]): one lookup at a time
//! for all apps and graphs, when what is known is old. A lookup that fails shows nothing and makes
//! the next one wait longer.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::Value;

use crate::model::Runtime;
use crate::quota::{AccountQuota, LimitWindow};
use crate::runtime::cli_jobs::CliJobs;
use crate::runtime::health::stdout_within;

/// How old the known limits get before they are asked for again.
const OLD_AFTER_SECS: i64 = 10 * 60;
/// The wait after the first, second… failure in a row; the last one repeats.
const FAILED_WAITS_SECS: [i64; 3] = [30 * 60, 60 * 60, 120 * 60];
/// When there is no CLI to ask, or it is being installed or updated.
const NOT_NOW_SECS: i64 = 60;
/// It takes 2 to 5 seconds.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The stream's first line lists every tool, skill and command of the user.
const MAX_OUTPUT: usize = 8 * 1024 * 1024;
/// The first version whose `/usage` carries a `usage_report`. An older one isn't asked: it could
/// take the text for a prompt and spend tokens on it.
const SINCE: [u64; 3] = [2, 1, 273];

enum Asked {
    Got(AccountQuota),
    /// Nothing wrong with the CLI, there is just none to ask at the moment.
    NotNow,
    Failed,
}

#[derive(Default)]
struct State {
    asking: bool,
    /// Unix seconds.
    next: i64,
    failures: usize,
    reading: Option<AccountQuota>,
}

pub struct ClaudeUsage {
    /// Where the CLI runs: a folder of the app's own, never an agent's.
    dir: PathBuf,
    jobs: Arc<CliJobs>,
    /// The turns' latest reading.
    turns: Box<dyn Fn() -> Option<AccountQuota> + Send + Sync>,
    timeout: Duration,
    state: Mutex<State>,
}

impl ClaudeUsage {
    pub fn new(store: &Path, jobs: Arc<CliJobs>) -> Arc<Self> {
        // The turns' reading is one for the process: tests running beside each other would mix.
        let turns: fn() -> Option<AccountQuota> = if cfg!(test) { || None } else { crate::quota::claude_quota_latest };
        Self::with(store, jobs, Box::new(turns), TIMEOUT)
    }

    fn with(
        store: &Path,
        jobs: Arc<CliJobs>,
        turns: Box<dyn Fn() -> Option<AccountQuota> + Send + Sync>,
        timeout: Duration,
    ) -> Arc<Self> {
        Arc::new(Self { dir: store.join("claude-usage"), jobs, turns, timeout, state: Mutex::default() })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The account's limits to show: the newer of what turns told and what `/usage` said.
    pub fn latest(&self) -> Option<AccountQuota> {
        let asked = self.state().reading.clone();
        newer((self.turns)(), asked)
    }

    /// An app shows the limits now (`now`: unix seconds). Asks for them on another thread if they
    /// are old and it is time; the answer is in [`Self::latest`] a few seconds later.
    pub fn watched(self: &Arc<Self>, now: i64) {
        let known = self.latest().and_then(|q| q.observed_at);
        {
            let mut state = self.state();
            if state.asking || !due(known, state.next, now) {
                return;
            }
            state.asking = true;
        }
        let lookup = Lookup { of: self.clone(), now, asked: Asked::Failed };
        // Not started: the lookup is dropped and counts as failed.
        std::thread::Builder::new().name("claude-usage".into()).spawn(move || lookup.run()).ok();
    }

    fn ask(&self, now: i64) -> Asked {
        let Some(cli) = self.jobs.locate(Runtime::ClaudeCli) else { return Asked::NotNow };
        let Ok(_lock) = self.jobs.use_cli(Runtime::ClaudeCli) else { return Asked::NotNow };
        self.run(&cli, now).map_or(Asked::Failed, Asked::Got)
    }

    fn run(&self, cli: &Path, now: i64) -> Option<AccountQuota> {
        let mut version = Command::new(cli);
        version.arg("--version");
        if !has_usage_report(&stdout_within(version, self.timeout, 4096)?) {
            return None;
        }
        std::fs::create_dir_all(&self.dir).ok()?;
        // The user's hooks are for their sessions, and this is none.
        let settings = self.dir.join("settings.json");
        std::fs::write(&settings, r#"{"disableAllHooks":true}"#).ok()?;
        let mut cmd = Command::new(cli);
        cmd.args(["-p", "/usage", "--output-format", "stream-json", "--verbose", "--no-session-persistence"])
            .args(["--strict-mcp-config", "--settings"])
            .arg(settings)
            .current_dir(&self.dir);
        parse_usage(&stdout_within(cmd, self.timeout, MAX_OUTPUT)?, now)
    }
}

/// A lookup under way. However it ends, also by a panic, the next one can start.
struct Lookup {
    of: Arc<ClaudeUsage>,
    now: i64,
    asked: Asked,
}

impl Lookup {
    fn run(mut self) {
        self.asked = self.of.ask(self.now);
        drop(self);
    }
}

impl Drop for Lookup {
    fn drop(&mut self) {
        let mut state = self.of.state();
        state.asking = false;
        let wait = match std::mem::replace(&mut self.asked, Asked::Failed) {
            Asked::Got(q) => {
                state.reading = Some(q);
                state.failures = 0;
                OLD_AFTER_SECS
            }
            Asked::NotNow => NOT_NOW_SECS,
            Asked::Failed => {
                state.failures += 1;
                FAILED_WAITS_SECS[state.failures.min(FAILED_WAITS_SECS.len()) - 1]
            }
        };
        state.next = self.now + wait;
    }
}

/// Whether to ask: what is known (`known`: when it was read) is old, and the time to wait is over.
fn due(known: Option<i64>, next: i64, now: i64) -> bool {
    let old = known.is_none_or(|at| (now - at).abs() >= OLD_AFTER_SECS);
    // Longer than any wait: the clock was set back.
    let waiting = next > now && next - now <= FAILED_WAITS_SECS[FAILED_WAITS_SECS.len() - 1];
    old && !waiting
}

fn newer(turns: Option<AccountQuota>, asked: Option<AccountQuota>) -> Option<AccountQuota> {
    match (turns, asked) {
        (Some(t), Some(a)) => Some(if a.observed_at > t.observed_at { a } else { t }),
        (t, a) => t.or(a),
    }
}

/// `version`: "2.1.355 (Claude Code)".
fn has_usage_report(version: &str) -> bool {
    version.split_whitespace().next().and_then(crate::release::parse_version).is_some_and(|v| v >= SINCE)
}

/// The limits in the output of `/usage`: `usage_report.rate_limits.limits[]` of its assistant
/// message. The report is documented as experimental: a row this can't read is left out, and
/// without any row there is no reading.
fn parse_usage(out: &str, now: i64) -> Option<AccountQuota> {
    let report = out
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|v| v.get("usage_report").cloned())?;
    let rows = report["rate_limits"]["limits"].as_array()?;
    let mut windows: Vec<LimitWindow> = rows.iter().filter_map(window).collect();
    if windows.is_empty() {
        return None;
    }
    // As the turns' reading is.
    windows.sort_by_key(|w| (w.minutes, w.label.clone()));
    // What a turn's `allowed_warning` says.
    let warns = |row: &Value| matches!(row["severity"].as_str(), Some("warning" | "critical"));
    let note = rows.iter().any(warns).then(|| "한도 경고 구간".to_string());
    Some(AccountQuota { windows, note, observed_at: Some(now), ..Default::default() })
}

fn window(row: &Value) -> Option<LimitWindow> {
    let (label, minutes) = match row["kind"].as_str()? {
        "session" => ("5시간".to_string(), 300),
        "weekly_all" => ("주간".to_string(), 10080),
        "weekly_scoped" => {
            let of = |what: &str| row["scope"][what]["display_name"].as_str().filter(|n| !n.trim().is_empty());
            (format!("주간 · {}", of("model").or_else(|| of("surface"))?), 10080)
        }
        _ => return None,
    };
    Some(LimitWindow {
        label,
        used_percent: row["percent"].as_f64()?.clamp(0., 100.),
        resets_at: row["resets_at"]
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.timestamp()),
        minutes: Some(minutes),
    })
}

#[cfg(test)]
#[path = "claude_usage_tests.rs"]
mod tests;
