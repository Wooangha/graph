//! Claude's account limits asked with `claude -p "/usage"`, which calls no model (zero tokens).
//!
//! Turns tell some of them too (`rate_limit_event`, [`crate::quota::record_claude_rate_limit`]), but only
//! while agents work, and not the weekly limits of single models: this fills in. It is for showing
//! only. The reading stays here, apart from the turns' one, because that one decides how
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
use crate::quota_ahead::window_minutes;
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
    Got(Reading),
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
    reading: Option<Reading>,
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

    /// The account's limits to show at `now` (unix seconds), from what turns told and what
    /// `/usage` said.
    pub fn latest(&self, now: i64) -> Option<AccountQuota> {
        let asked = self.state().reading.clone();
        shown((self.turns)().as_ref(), asked.as_ref(), now)
    }

    /// An app shows the limits now (`now`: unix seconds). Asks for them on another thread if they
    /// are old and it is time; the answer is in [`Self::latest`] a few seconds later.
    pub fn watched(self: &Arc<Self>, now: i64) {
        let turns = (self.turns)();
        {
            let mut state = self.state();
            if state.asking || !due(turns.as_ref(), state.reading.as_ref(), state.next, now) {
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

    fn run(&self, cli: &Path, now: i64) -> Option<Reading> {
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
            Asked::Got(reading) => {
                state.reading = Some(reading);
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

/// A row of `/usage`.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    window: LimitWindow,
    /// The server calls it a warning, or worse.
    warns: bool,
    /// For one model only.
    of_model: bool,
}

/// What `/usage` said, and when (unix seconds).
#[derive(Clone, Debug, PartialEq)]
struct Reading {
    rows: Vec<Row>,
    at: i64,
}

/// Which limit a window is: how long, and for whom ("" for the whole account).
fn limit_of(w: &LimitWindow) -> (Option<u64>, String) {
    // A name of any other form is a limit this doesn't know: its own, not the account's.
    let whole = if matches!(w.label.as_str(), "5시간" | "주간") { "" } else { w.label.as_str() };
    let whom = w.label.split_once(" · ").map_or(whole, |(_, whom)| whom).to_lowercase();
    // The turns name these two themselves; `/usage` has the server's name of the model.
    let family = ["opus", "sonnet"].into_iter().find(|f| whom.contains(f));
    let length = window_minutes(w);
    match (length, family) {
        (None, _) => (None, w.label.clone()),
        (_, Some(family)) => (length, family.into()),
        _ => (length, whom),
    }
}

/// The turns' name for the weekly limit of the models that have one to themselves
/// (`seven_day_overage_included`), which doesn't say of which model.
const OF_SOME_MODEL: &str = "seven day overage included";

impl Reading {
    /// The row for the same limit as a turn's window.
    fn row_of(&self, turns: &LimitWindow) -> Option<usize> {
        if turns.label == OF_SOME_MODEL {
            // Not documented to be the same: only where nothing else is possible.
            let mut own = (0..self.rows.len()).filter(|&i| {
                let limit = limit_of(&self.rows[i].window).1;
                self.rows[i].of_model && limit != "opus" && limit != "sonnet"
            });
            let row = own.next().filter(|_| own.next().is_none())?;
            let (a, b) = (turns.resets_at?, self.rows[row].window.resets_at?);
            return ((a - b).abs() <= 60).then_some(row);
        }
        self.rows.iter().position(|row| limit_of(&row.window) == limit_of(turns))
    }

    /// Whether it has a limit the turns say nothing of.
    fn has_own_row(&self, turns: &AccountQuota) -> bool {
        let told: Vec<_> = turns.windows.iter().filter_map(|w| self.row_of(w)).collect();
        (0..self.rows.len()).any(|i| !told.contains(&i))
    }
}

/// Whether to ask: something shown is old or was never asked for, and the time to wait is over.
/// While turns keep their limits fresh, only for those that `/usage` alone tells.
fn due(turns: Option<&AccountQuota>, asked: Option<&Reading>, next: i64, now: i64) -> bool {
    // Longer than any wait: the clock was set back.
    let waiting = next > now && next - now <= FAILED_WAITS_SECS[FAILED_WAITS_SECS.len() - 1];
    let old = |at: i64| (now - at).abs() >= OLD_AFTER_SECS;
    let needed = asked.is_none_or(|asked| {
        old(asked.at) && turns.is_none_or(|t| t.observed_at.is_none_or(old) || asked.has_own_row(t))
    });
    needed && !waiting
}

/// The limits to show: each as the newer reading has it. A limit only `/usage` tells stays until
/// `/usage` leaves it out, one only a turn told until `/usage` is read again. One that has reset
/// since is left out: how much of it is used now, neither knows.
fn shown(turns: Option<&AccountQuota>, asked: Option<&Reading>, now: i64) -> Option<AccountQuota> {
    let running = |w: &LimitWindow| w.resets_at.is_none_or(|at| at > now);
    let turns_at = turns.and_then(|t| t.observed_at);
    let asked_is_newer = asked.is_some_and(|a| Some(a.at) > turns_at);
    let from_turns = turns.filter(|_| !asked_is_newer);

    let mut rows: Vec<Row> = asked.map(|a| a.rows.clone()).unwrap_or_default();
    let mut newer: Vec<LimitWindow> = Vec::new();
    let mut replaced = Vec::new();
    for w in from_turns.iter().flat_map(|t| &t.windows) {
        let row = asked.and_then(|a| a.row_of(w));
        // The name `/usage` has for it: it says the model.
        let label = row.map_or(&w.label, |i| &rows[i].window.label).clone();
        replaced.extend(row);
        newer.push(LimitWindow { label, ..w.clone() });
    }
    let mut index = 0..rows.len();
    rows.retain(|row| !index.next().is_some_and(|i| replaced.contains(&i)) && running(&row.window));
    // A turn's note doesn't say which limit it is about: gone when any of them has reset.
    let note = from_turns.filter(|t| t.windows.iter().all(running)).and_then(|t| t.note.clone());
    let note = note.or_else(|| rows.iter().any(|row| row.warns).then(|| "한도 경고 구간".to_string()));
    newer.retain(running);
    // As old as the oldest limit shown.
    let observed_at = [asked.filter(|_| !rows.is_empty()).map(|a| a.at), turns_at.filter(|_| !newer.is_empty())]
        .into_iter()
        .flatten()
        .min();

    let mut windows: Vec<_> = rows.into_iter().map(|row| row.window).chain(newer).collect();
    if windows.is_empty() {
        return None;
    }
    windows.sort_by_key(|w| (window_minutes(w).unwrap_or(u64::MAX), w.label.clone()));
    let plan = turns.and_then(|t| t.plan.clone());
    Some(AccountQuota { windows, plan, note, observed_at, ..Default::default() })
}

/// `version`: "2.1.355 (Claude Code)".
fn has_usage_report(version: &str) -> bool {
    version.split_whitespace().next().and_then(crate::release::parse_version).is_some_and(|v| v >= SINCE)
}

/// The limits in the output of `/usage`: `usage_report.rate_limits.limits[]` of its assistant
/// message. The report is documented as experimental: a row this can't read is left out, and
/// without any row there is no reading.
fn parse_usage(out: &str, now: i64) -> Option<Reading> {
    let report = out
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|v| v.get("usage_report").cloned())?;
    let rows: Vec<Row> = report["rate_limits"]["limits"].as_array()?.iter().filter_map(row).collect();
    (!rows.is_empty()).then_some(Reading { rows, at: now })
}

fn row(row: &Value) -> Option<Row> {
    let name = |what: &str| row["scope"][what]["display_name"].as_str().filter(|n| !n.trim().is_empty());
    let kind = row["kind"].as_str()?;
    let (label, minutes) = match kind {
        "session" => ("5시간".to_string(), 300),
        "weekly_all" => ("주간".to_string(), 10080),
        "weekly_scoped" => (format!("주간 · {}", name("model").or_else(|| name("surface"))?), 10080),
        _ => return None,
    };
    let window = LimitWindow {
        label,
        used_percent: row["percent"].as_f64()?.clamp(0., 100.),
        resets_at: row["resets_at"]
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.timestamp()),
        minutes: Some(minutes),
    };
    let warns = matches!(row["severity"].as_str(), Some("warning" | "critical"));
    Some(Row { window, warns, of_model: kind == "weekly_scoped" && name("model").is_some() })
}

#[cfg(test)]
#[path = "claude_usage_tests.rs"]
mod tests;
