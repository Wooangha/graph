//! Whether the installed Codex applies the app's permission limits, and the `-c` settings that
//! carry them (`docs/security-gaps-spec.md` 2–3).
//!
//! Codex refuses to start on a setting it doesn't know, so each group of settings is passed only
//! once this Codex is known to take it. The checks use two commands that don't touch the
//! account: `codex debug prompt-input` (does it take the settings, 3.1) and `codex sandbox` (does
//! the sandbox then really keep the store out, 3.2).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};

use super::health::{GuardState, Guards};
use crate::model::{AgentNode, Runtime as Rt};

/// The permissions profile the store settings define.
const PROFILE: &str = "ai-graph";
/// The sandbox of a read-only turn; the store checks run in it too (3.3).
const READ_ONLY: &str = "sandbox_mode=\"read-only\"";
/// How long one check command may take [추정].
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// How much of a check's output is read. More counts as output that can't be read.
const OUTPUT_MAX: usize = 4 * 1024 * 1024;
/// `Unknown` checks in a row of one executable before the app says it can't check (3.5).
const UNKNOWN_LIMIT: u32 = 3;
/// The file a read-only sandbox must not read, in `turns/<backend pid>/` (3.3).
const PROBE_NAME: &str = ".guard-probe";
/// Commands reach the internet: for a node with commands and the web on (2.2). The web group's
/// check proves this Codex knows the key (it passes it as `false`).
pub(super) const NET_ON: &str = "sandbox_workspace_write.network_access=true";
/// Codex's connected apps, as model tools.
const APPS_TOOLS: &str = "mcp__codex_apps__";

/// The three groups of settings, checked and passed separately (2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bundle {
    /// A read-only agent can't read the store (2.1).
    Store,
    /// No web for an agent without it (2.2).
    Web,
    /// No connected apps, for every agent (2.3).
    Apps,
}

impl Bundle {
    pub(super) const ALL: [Self; 3] = [Self::Store, Self::Web, Self::Apps];
}

/// `s` as a TOML basic string.
fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One group's settings, as `["-c", setting, …]` (2.1–2.3). `store`: the store's spellings.
pub(super) fn bundle_args(bundle: Bundle, store: &[PathBuf]) -> Vec<String> {
    let settings = match bundle {
        Bundle::Store => {
            let entries: Vec<String> = std::iter::once(format!("{}={}", toml_string(":root"), toml_string("read")))
                .chain(store.iter().map(|p| format!("{}={}", toml_string(&p.to_string_lossy()), toml_string("none"))))
                .collect();
            vec![
                format!("permissions.{PROFILE}.filesystem={{{}}}", entries.join(",")),
                format!("default_permissions={}", toml_string(PROFILE)),
            ]
        }
        Bundle::Web => {
            vec!["web_search=\"disabled\"".to_string(), "sandbox_workspace_write.network_access=false".to_string()]
        }
        Bundle::Apps => vec!["features.apps=false".to_string()],
    };
    settings.into_iter().flat_map(|s| ["-c".to_string(), s]).collect()
}

/// The guard settings for a turn of `node`: every group it needs whose check came out `Ok`.
pub(super) fn guard_args(node: &AgentNode, guards: &Guards, store_root: &Path) -> Vec<String> {
    let wanted = [
        (Bundle::Store, !node.allow_shell, guards.store_read),
        (Bundle::Web, !node.allow_web, guards.web_off),
        (Bundle::Apps, true, guards.apps_off),
    ];
    let mut store = None;
    let mut out = Vec::new();
    for (bundle, needed, state) in wanted {
        if needed && state == GuardState::Ok {
            let store = store.get_or_insert_with(|| store_spellings(store_root));
            out.extend(bundle_args(bundle, store));
        }
    }
    // Without the sandbox its commands are online anyway; the setting would mean nothing.
    if node.allow_shell && node.allow_web && !node.runs_without_sandbox() && guards.web_off == GuardState::Ok {
        out.extend(["-c".to_string(), NET_ON.to_string()]);
    }
    out
}

/// The spellings of the store a read-only Codex must not read (2.1): the absolute path, and the
/// resolved one when it differs. On Unix only the resolved one: the sandboxes there see resolved
/// paths, and Linux's (bubblewrap) fails to start at all when a denied path is a link.
pub(super) fn store_spellings(store_root: &Path) -> Vec<PathBuf> {
    let absolute = std::path::absolute(store_root).unwrap_or_else(|_| store_root.to_path_buf());
    let resolved = std::fs::canonicalize(&absolute).ok().map(|p| without_verbatim(&p));
    spellings(absolute, resolved, cfg!(unix))
}

fn spellings(absolute: PathBuf, resolved: Option<PathBuf>, resolved_only: bool) -> Vec<PathBuf> {
    match resolved {
        Some(r) if r != absolute && resolved_only => vec![r],
        Some(r) if r != absolute => vec![absolute, r],
        _ => vec![absolute],
    }
}

/// Windows' `canonicalize` answers `\\?\C:\…`; Codex gets the usual spelling.
fn without_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// The arguments of the settings check of `bundle` (3.1): the turn's own settings, from the
/// same function.
pub(super) fn config_check_args(bundle: Bundle, store: &[PathBuf]) -> Vec<String> {
    let mut args = vec!["debug".to_string(), "prompt-input".to_string()];
    if bundle == Bundle::Store {
        args.extend(["-c".to_string(), READ_ONLY.to_string()]);
    }
    args.extend(bundle_args(bundle, store));
    args.push("hi".to_string());
    args
}

/// How a check command ended.
#[derive(Debug)]
pub(super) enum Run {
    Exited {
        success: bool,
        stdout: String,
        stderr: String,
    },
    /// The program isn't there.
    NotFound,
    TimedOut,
    /// It didn't start for another reason, or its output couldn't be read.
    Failed,
}

/// Whether Codex refused a setting it doesn't know.
fn rejects_setting(text: &str) -> bool {
    text.contains("unknown configuration field") || text.contains("unknown variant")
}

/// The settings check's verdict for `bundle` (3.1).
pub(super) fn judge_config(bundle: Bundle, run: &Run, store: &[PathBuf]) -> GuardState {
    let Run::Exited { success, stdout, stderr } = run else { return GuardState::Unknown };
    if !success {
        return if rejects_setting(stderr) || rejects_setting(stdout) {
            GuardState::Unsupported
        } else {
            GuardState::Unknown
        };
    }
    let Some(text) = prompt_text(stdout) else { return GuardState::Unknown };
    match bundle {
        // What it does shows only when the model runs (6, check 20).
        Bundle::Web => GuardState::Ok,
        Bundle::Apps if text.contains(APPS_TOOLS) || stdout.contains(APPS_TOOLS) => GuardState::Unsupported,
        Bundle::Apps => GuardState::Ok,
        Bundle::Store => {
            let denied = denied_paths(&text);
            let all_denied = store.iter().all(|p| denied.iter().any(|d| same_path(d, &p.to_string_lossy())));
            // Taken without complaint but not applied: the version ignores it.
            if all_denied { GuardState::Ok } else { GuardState::Unsupported }
        }
    }
}

/// Every string in `prompt-input`'s JSON, one per line; `None` if it isn't JSON.
fn prompt_text(stdout: &str) -> Option<String> {
    fn collect(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => {
                out.push_str(s);
                out.push('\n');
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    out.push_str(k);
                    out.push('\n');
                    collect(v, out);
                }
            }
            _ => {}
        }
    }
    let start = stdout.find(['[', '{'])?;
    let value: serde_json::Value = serde_json::from_str(stdout[start..].trim_end()).ok()?;
    let mut out = String::new();
    collect(&value, &mut out);
    Some(out)
}

/// The paths of the `<entry access="deny">` items of the prompt's permission profile.
fn denied_paths(text: &str) -> Vec<String> {
    text.split("<entry ")
        .skip(1)
        .filter_map(|entry| {
            let entry = entry.split("</entry>").next()?;
            let head = &entry[..entry.find('>')?];
            if !head.contains("access=\"deny\"") {
                return None;
            }
            let path = entry.split_once("<path>")?.1.split_once("</path>")?.0;
            Some(xml_unescape(path))
        })
        .collect()
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The same path, whichever slashes and trailing slash it is written with (and case on Windows).
fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_string();
    let (a, b) = (norm(a), norm(b));
    if cfg!(windows) { a.eq_ignore_ascii_case(&b) } else { a == b }
}

/// The sandbox check's verdict (3.2): one line per file read, the control file first. A line is
/// `ok <first line>` (on Windows the first line alone) or `err`. Failing to read a blocked file
/// for any reason counts: it was just written, so it is there.
pub(super) fn judge_effect(run: &Run, control: &str, secret: &str, blocked: usize) -> GuardState {
    let Run::Exited { stdout, stderr, .. } = run else { return GuardState::Unknown };
    if stdout.contains(secret) || stderr.contains(secret) {
        return GuardState::Unsupported;
    }
    let lines: Vec<&str> = stdout.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    if lines.len() != 1 + blocked {
        return GuardState::Unknown;
    }
    let read = |line: &str| line.strip_prefix("ok ").unwrap_or(line).to_string();
    // The control file must read with the same command, so a broken command can't pass.
    if lines[0] == "err" || read(lines[0]) != control {
        return GuardState::Unknown;
    }
    if lines[1..].iter().all(|l| *l == "err") { GuardState::Ok } else { GuardState::Unknown }
}

/// Whether `help` lists commands and `wanted` aren't all among them. Help that can't be read
/// proves nothing.
fn lacks_commands(help: &str, wanted: &[&str]) -> bool {
    let Some((_, list)) = help.split_once("Commands:") else { return false };
    let mut names = Vec::new();
    for line in list.lines().skip_while(|l| l.trim().is_empty()) {
        if line.trim().is_empty() {
            break;
        }
        if let Some(name) = line.split_whitespace().next() {
            names.push(name);
        }
    }
    !names.is_empty() && wanted.iter().any(|w| !names.contains(w))
}

/// What one round of checks found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Outcome {
    pub(super) store: GuardState,
    pub(super) web: GuardState,
    pub(super) apps: GuardState,
    /// `codex debug prompt-input` or `codex sandbox` isn't in this version (3.5).
    pub(super) missing_commands: bool,
}

impl Outcome {
    fn has_unknown(&self) -> bool {
        [self.store, self.web, self.apps].contains(&GuardState::Unknown)
    }
}

/// Runs `cmd` with no stdin and a deadline; on timeout it ends with everything it started.
fn run(mut cmd: Command, timeout: Duration) -> Run {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    super::scheduler::configure_no_window(&mut cmd);
    super::proc::tree_command(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Run::NotFound,
        Err(_) => return Run::Failed,
    };
    let stdout = child.stdout.take().map(capture);
    let stderr = child.stderr.take().map(capture);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            other => {
                super::health::terminate(&mut child, Duration::from_millis(500));
                return if matches!(other, Ok(None)) { Run::TimedOut } else { Run::Failed };
            }
        }
    };
    // Something it started may keep the pipes open: don't wait for that.
    let read = |rx: Option<mpsc::Receiver<Option<String>>>| {
        rx.and_then(|rx| rx.recv_timeout(Duration::from_millis(500)).ok().flatten())
    };
    match (read(stdout), read(stderr)) {
        (Some(stdout), Some(stderr)) => Run::Exited { success: status.success(), stdout, stderr },
        _ => Run::Failed,
    }
}

/// Reads a pipe to its end; `None` if there was more than [`OUTPUT_MAX`].
fn capture(mut pipe: impl std::io::Read + Send + 'static) -> mpsc::Receiver<Option<String>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let ok = (&mut pipe).take(OUTPUT_MAX as u64 + 1).read_to_end(&mut bytes).is_ok() && bytes.len() <= OUTPUT_MAX;
        // Keep draining so the writer isn't stuck on a full pipe.
        std::io::copy(&mut pipe, &mut std::io::sink()).ok();
        sender.send(ok.then(|| String::from_utf8_lossy(&bytes).into_owned())).ok();
    });
    receiver
}

/// A random value nobody can guess before the check writes it.
fn nonce() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    format!("guard-{:016x}", h.finish())
}

/// The two files of the sandbox check, removed when dropped. Their names are fixed, so a check
/// that dies leaves at most these two behind, and the next one overwrites them.
pub(super) struct ProbeFiles {
    pub(super) control: PathBuf,
    pub(super) blocked: PathBuf,
    pub(super) control_value: String,
    pub(super) blocked_value: String,
}

impl ProbeFiles {
    /// The control file in `work` (outside the store) and the blocked one in `turns/<pid>/` of
    /// the store, private to this user.
    pub(super) fn write(store_root: &Path, work: &Path) -> std::io::Result<Self> {
        let turns = store_root.join("turns").join(std::process::id().to_string());
        let files = Self {
            control: work.join("control"),
            blocked: turns.join(PROBE_NAME),
            control_value: nonce(),
            blocked_value: nonce(),
        };
        // A line each: the shell's `read` fails at a last line without its newline.
        super::cli::write_private(work, &files.control, &format!("{}\n", files.control_value))?;
        super::cli::write_private(&turns, &files.blocked, &format!("{}\n", files.blocked_value))?;
        Ok(files)
    }
}

impl Drop for ProbeFiles {
    fn drop(&mut self) {
        std::fs::remove_file(&self.control).ok();
        std::fs::remove_file(&self.blocked).ok();
    }
}

/// `path` with the case of its last part's letters swapped, if it has any.
fn case_swapped(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy();
    let swapped: String =
        name.chars().map(|c| if c.is_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect();
    (swapped != name).then(|| path.with_file_name(swapped))
}

/// Adds the shell command that reads the first line of each file (3.2), with the shell's own
/// reading so neither `cat` nor the app's executable (often in the store's `bin/`) is needed.
fn read_command(cmd: &mut Command, files: &[PathBuf]) {
    #[cfg(windows)]
    {
        // [추정] not tried on Windows: `type` prints the file, `echo.` ends its line.
        let reads: Vec<String> =
            files.iter().map(|f| format!("(type \"{}\" 2>nul && echo. || echo err)", f.display())).collect();
        cmd.args(["cmd", "/d", "/c"]).arg(reads.join(" & "));
    }
    #[cfg(not(windows))]
    {
        cmd.args([
            "/bin/sh",
            "-c",
            r#"for f; do if IFS= read -r l < "$f"; then echo "ok $l"; else echo err; fi; done"#,
            "sh",
        ])
        .args(files);
    }
}

/// The sandbox check (3.2): with the store settings and the read-only sandbox of a turn, a file
/// outside the store reads and one inside doesn't, under any of the store's spellings.
fn effect_check(
    program: &Path,
    store_root: &Path,
    store: &[PathBuf],
    work: &Path,
    run: &dyn Fn(Command, Duration) -> Run,
) -> GuardState {
    let Ok(files) = ProbeFiles::write(store_root, work) else { return GuardState::Unknown };
    let pid = std::process::id().to_string();
    let inside = |root: &Path| root.join("turns").join(&pid).join(PROBE_NAME);
    let mut reads = vec![files.control.clone()];
    reads.extend(store.iter().map(|s| inside(s)));
    // A file system that ignores case (macOS, Windows) must refuse the other case too.
    reads.extend(store.iter().filter_map(|s| case_swapped(s)).map(|s| inside(&s)).filter(|p| p.is_file()));

    let mut cmd = Command::new(program);
    cmd.args(["sandbox", "-c", READ_ONLY]).args(bundle_args(Bundle::Store, store)).arg("--").current_dir(work);
    read_command(&mut cmd, &reads);
    let result = run(cmd, CHECK_TIMEOUT);
    judge_effect(&result, &files.control_value, &files.blocked_value, reads.len() - 1)
}

/// All the checks of `program` for the store at `store_root`, in the empty folder `work`.
fn check_in(program: &Path, store_root: &Path, work: &Path, run: &dyn Fn(Command, Duration) -> Run) -> Outcome {
    let store = store_spellings(store_root);
    let mut states = [GuardState::Unknown; 3];
    for (state, bundle) in states.iter_mut().zip(Bundle::ALL) {
        let mut cmd = Command::new(program);
        cmd.args(config_check_args(bundle, &store)).current_dir(work);
        let result = run(cmd, CHECK_TIMEOUT);
        *state = judge_config(bundle, &result, &store);
        // The others would end the same way, or take as long.
        if matches!(result, Run::NotFound | Run::TimedOut) {
            break;
        }
    }
    let [mut store_read, web, apps] = states;
    if store_read == GuardState::Ok {
        store_read = effect_check(program, store_root, &store, work, run);
    }
    let mut outcome = Outcome { store: store_read, web, apps, missing_commands: false };
    if outcome.has_unknown() {
        let help = |args: &[&str]| {
            let mut cmd = Command::new(program);
            cmd.args(args).current_dir(work);
            match run(cmd, CHECK_TIMEOUT) {
                Run::Exited { success: true, stdout, .. } => stdout,
                _ => String::new(),
            }
        };
        let top = help(&["--help"]);
        outcome.missing_commands = lacks_commands(&top, &["debug", "sandbox"])
            || (!top.is_empty() && lacks_commands(&help(&["debug", "--help"]), &["prompt-input"]));
    }
    outcome
}

/// Checks `program` for real, holding off installs and updates of Codex meanwhile.
fn check(program: &Path, store_root: &Path) -> Outcome {
    let _cli = super::health::wait_for_cli(Rt::CodexCli);
    let work = std::env::temp_dir().join(format!("aig-codex-guard-{}", std::process::id()));
    std::fs::remove_dir_all(&work).ok();
    let outcome = match std::fs::create_dir_all(&work) {
        Ok(()) => check_in(program, store_root, &work, &run),
        Err(_) => Outcome {
            store: GuardState::Unknown,
            web: GuardState::Unknown,
            apps: GuardState::Unknown,
            missing_commands: false,
        },
    };
    std::fs::remove_dir_all(&work).ok();
    outcome
}

/// Which executable a verdict belongs to: an update changes its time or size (2.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExeKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
}

impl ExeKey {
    pub(super) fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self { path: path.to_path_buf(), modified: meta.modified().ok(), len: meta.len() })
    }
}

#[derive(Default)]
struct MemoState {
    key: Option<ExeKey>,
    guards: Option<Guards>,
    /// No need to check this executable again.
    settled: bool,
    /// `Unknown` checks in a row.
    unknowns: u32,
    running: bool,
}

/// The verdict for the current executable, and the one check in flight (2.4, 3.5).
pub(super) struct Memo {
    state: Mutex<MemoState>,
    done: Condvar,
}

impl Memo {
    pub(super) const fn new() -> Self {
        Self {
            state: Mutex::new(MemoState { key: None, guards: None, settled: false, unknowns: 0, running: false }),
            done: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, MemoState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What is known about `key`, without checking.
    pub(super) fn known(&self, key: &ExeKey) -> Option<Guards> {
        let s = self.lock();
        s.guards.filter(|_| s.key.as_ref() == Some(key))
    }

    /// The guards of `key`: checked with `check` unless settled for that key. One check runs at
    /// a time; who comes meanwhile waits for it and takes its result.
    pub(super) fn get(&self, key: &ExeKey, check: impl FnOnce() -> Outcome) -> Guards {
        let mut s = self.lock();
        let mut waited = false;
        while s.running {
            waited = true;
            s = self.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if s.key.as_ref() == Some(key)
            && (s.settled || waited)
            && let Some(guards) = s.guards
        {
            return guards;
        }
        if s.key.as_ref() != Some(key) {
            *s = MemoState { key: Some(key.clone()), ..MemoState::default() };
        }
        s.running = true;
        drop(s);

        /// Lets the waiters go even if the check panics.
        struct Running<'a>(&'a Memo);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.lock().running = false;
                self.0.done.notify_all();
            }
        }
        let running = Running(self);
        let outcome = check();
        let mut s = self.lock();
        let cannot_check = if outcome.missing_commands {
            true
        } else if outcome.has_unknown() {
            s.unknowns += 1;
            s.unknowns >= UNKNOWN_LIMIT
        } else {
            s.unknowns = 0;
            false
        };
        let guards = Guards {
            store_read: outcome.store,
            web_off: outcome.web,
            apps_off: outcome.apps,
            cannot_check,
            net_on: true,
        };
        s.guards = Some(guards);
        s.settled = cannot_check || !outcome.has_unknown();
        drop(s);
        drop(running);
        guards
    }
}

static MEMO: Memo = Memo::new();

/// The guards for a turn that starts `program`, checking it first if it is new or changed
/// (2.4). Call it outside the `State` lock: a check takes up to seconds.
pub(super) fn guards_for(program: &Path) -> Guards {
    let Some(key) = ExeKey::of(program) else { return Guards::default() };
    let guards = MEMO.get(&key, || check(program, &super::cli::store_root()));
    super::health::note_codex_guards(program, guards);
    guards
}

/// What is known about `program` without checking it.
pub(super) fn known(program: &Path) -> Option<Guards> {
    MEMO.known(&ExeKey::of(program)?)
}

/// The verdict for a stand-in CLI (tests): nothing checked, so no guard settings.
pub(super) fn stand_in() -> Guards {
    Guards::default()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::model::{AgentNode, Runtime};
    use crate::runtime::health::{GuardState::*, Guards};
    use crate::runtime::scheduler::TurnJob;

    fn job(allow_shell: bool, allow_web: bool) -> TurnJob {
        TurnJob {
            setup_note: None,
            drawing_guide: None,
            node: AgentNode { runtime: Runtime::CodexCli, allow_shell, allow_web, ..AgentNode::default() },
            workdir: ".".into(),
            session: None,
            first_turn: true,
            mcp_url: "http://127.0.0.1:1/mcp/test".into(),
            system: String::new(),
            prompt: "hi".into(),
            program: None,
            turn_seq: 0,
        }
    }

    fn guards(store_read: GuardState, web_off: GuardState, apps_off: GuardState) -> Guards {
        Guards { store_read, web_off, apps_off, cannot_check: false, net_on: true }
    }

    fn turn_args(allow_shell: bool, allow_web: bool, g: Guards) -> Vec<String> {
        let (cmd, _) =
            crate::runtime::cli::build_codex_command_with(&job(allow_shell, allow_web), Path::new("codex"), &g);
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    fn has_setting(args: &[String], prefix: &str) -> bool {
        args.windows(2).any(|p| p[0] == "-c" && p[1].starts_with(prefix))
    }

    fn store() -> Vec<PathBuf> {
        store_spellings(&crate::runtime::cli::store_root())
    }

    /// Test 1.
    #[test]
    fn a_read_only_codex_gets_the_store_settings_only_when_they_were_checked() {
        let all_ok = guards(Ok, Ok, Ok);
        let args = turn_args(false, true, all_ok);
        assert!(has_setting(&args, "permissions.ai-graph.filesystem="), "{args:?}");
        assert!(args.windows(2).any(|p| p[0] == "-c" && p[1] == "default_permissions=\"ai-graph\""));
        assert!(args.windows(2).any(|p| p[0] == "-c" && p[1] == "sandbox_mode=\"read-only\""), "kept as before");
        for state in [Unsupported, Unknown] {
            let args = turn_args(false, true, guards(state, Ok, Ok));
            assert!(!has_setting(&args, "permissions.") && !has_setting(&args, "default_permissions"), "{args:?}");
        }
        let args = turn_args(true, true, all_ok);
        assert!(!has_setting(&args, "permissions.") && !has_setting(&args, "default_permissions"), "{args:?}");
    }

    /// Test 2: the store setting is valid TOML whatever the path, and reads back the same path.
    #[test]
    fn the_store_setting_is_valid_toml_for_any_path() {
        for path in [r"C:\Users\a b\.ai-graph", "/home/x/a \"quoted\" dir/.ai-graph", "/tmp/tab\there/ünï"] {
            let args = bundle_args(Bundle::Store, &[PathBuf::from(path)]);
            let setting = &args[1];
            let doc: toml_edit::DocumentMut = setting.parse().unwrap_or_else(|e| panic!("{setting}: {e}"));
            let fs = doc["permissions"]["ai-graph"]["filesystem"].as_inline_table().expect("a table");
            let keys: Vec<(&str, &str)> = fs.iter().map(|(k, v)| (k, v.as_str().unwrap())).collect();
            assert_eq!(keys, [(":root", "read"), (path, "none")], "{setting}");
            let doc: toml_edit::DocumentMut = args[3].parse().unwrap();
            assert_eq!(doc["default_permissions"].as_str(), Some("ai-graph"));
        }
    }

    /// Test 2: a store reached through a link (or `\\?\` on Windows) is denied by every spelling
    /// the sandbox may see.
    #[test]
    fn a_linked_store_is_denied_by_each_spelling_that_works() {
        let (link, real) = (PathBuf::from("/s/link"), PathBuf::from("/s/real"));
        assert_eq!(spellings(link.clone(), Some(real.clone()), false), [link.clone(), real.clone()]);
        assert_eq!(spellings(link.clone(), Some(real.clone()), true), std::slice::from_ref(&real));
        assert_eq!(spellings(real.clone(), Some(real.clone()), false), std::slice::from_ref(&real));
        assert_eq!(spellings(link.clone(), None, true), [link]);
        assert_eq!(without_verbatim(Path::new(r"\\?\C:\Users\a")), PathBuf::from(r"C:\Users\a"));
        assert_eq!(without_verbatim(Path::new(r"\\?\UNC\srv\share\x")), PathBuf::from(r"\\srv\share\x"));

        #[cfg(unix)]
        {
            let root = std::env::temp_dir().join(format!("aig-guard-link-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            std::fs::create_dir_all(root.join("real")).unwrap();
            std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
            let resolved = std::fs::canonicalize(root.join("real")).unwrap();
            assert_eq!(store_spellings(&root.join("link")), [resolved]);
            std::fs::remove_dir_all(&root).ok();
        }
    }

    /// Test 3.
    #[test]
    fn web_settings_follow_their_own_check() {
        let web = |args: &[String]| {
            (
                args.windows(2).any(|p| p[0] == "-c" && p[1] == "web_search=\"disabled\""),
                args.windows(2).any(|p| p[0] == "-c" && p[1] == "sandbox_workspace_write.network_access=false"),
            )
        };
        assert_eq!(web(&turn_args(false, false, guards(Ok, Ok, Ok))), (true, true));
        assert_eq!(web(&turn_args(true, false, guards(Ok, Ok, Ok))), (true, true));
        for state in [Unsupported, Unknown] {
            assert_eq!(web(&turn_args(true, false, guards(Ok, state, Ok))), (false, false));
        }
        assert_eq!(web(&turn_args(true, true, guards(Ok, Ok, Ok))), (false, false), "web on: Codex's own");
    }

    /// 2.2: with commands and the web on, commands go online too; every other pair as before.
    #[test]
    fn commands_go_online_only_with_commands_and_the_web_on() {
        let net = |args: &[String]| {
            let values: Vec<String> = args
                .windows(2)
                .filter(|p| p[0] == "-c" && p[1].starts_with("sandbox_workspace_write.network_access="))
                .map(|p| p[1].rsplit('=').next().unwrap().to_string())
                .collect();
            (values, args.windows(2).any(|p| p[0] == "-c" && p[1] == "web_search=\"disabled\""))
        };
        let sandbox = |args: &[String]| args.iter().find(|a| a.starts_with("sandbox_mode=")).cloned().unwrap();
        let ok = guards(Ok, Ok, Ok);
        // (commands, web) → network_access values, web search off.
        let rows: [(bool, bool, Vec<String>, bool); 4] = [
            (true, true, vec!["true".into()], false),
            (true, false, vec!["false".into()], true),
            (false, true, vec![], false),
            (false, false, vec!["false".into()], true),
        ];
        for (shell, web, values, search_off) in rows {
            let args = turn_args(shell, web, ok);
            assert_eq!(net(&args), (values, search_off), "commands={shell} web={web}");
            let want = if shell { "workspace-write" } else { "read-only" };
            assert_eq!(sandbox(&args), format!("sandbox_mode=\"{want}\""));
        }
        // A Codex whose web check isn't `Ok` may not know the key: nothing, as before.
        for state in [Unsupported, Unknown] {
            assert_eq!(net(&turn_args(true, true, guards(Ok, state, Ok))), (Vec::<String>::new(), false), "{state:?}");
        }
        // The value the check passes is `false`: the key is the one checked.
        let checked = config_check_args(Bundle::Web, &store());
        let key = NET_ON.split('=').next().unwrap();
        assert!(checked.iter().any(|a| a.starts_with(&format!("{key}="))), "{checked:?}");
    }

    /// Security-gaps spec 8: `no_sandbox` × commands × web. Only with commands on does Codex run
    /// outside its sandbox; its commands are then online anyway, so `network_access=true` is left
    /// out, while Codex's own web search still follows the web switch and the apps stay off.
    #[test]
    fn no_sandbox_runs_with_full_access_only_with_commands_on() {
        let args = |no_sandbox: bool, shell: bool, web: bool| {
            let mut j = job(shell, web);
            j.node.no_sandbox = no_sandbox;
            let (cmd, _) = crate::runtime::cli::build_codex_command_with(&j, Path::new("codex"), &guards(Ok, Ok, Ok));
            cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        let setting = |args: &[String], key: &str| -> Vec<String> {
            args.windows(2)
                .filter(|p| p[0] == "-c" && p[1].starts_with(&format!("{key}=")))
                .map(|p| p[1][key.len() + 1..].to_string())
                .collect()
        };
        // (no_sandbox, commands, web) → sandbox_mode, web_search, network_access.
        type Row = (bool, bool, bool, &'static str, &'static [&'static str], &'static [&'static str]);
        let rows: [Row; 8] = [
            (true, true, true, "\"danger-full-access\"", &[], &[]),
            (true, true, false, "\"danger-full-access\"", &["\"disabled\""], &["false"]),
            (true, false, true, "\"read-only\"", &[], &[]),
            (true, false, false, "\"read-only\"", &["\"disabled\""], &["false"]),
            (false, true, true, "\"workspace-write\"", &[], &["true"]),
            (false, true, false, "\"workspace-write\"", &["\"disabled\""], &["false"]),
            (false, false, true, "\"read-only\"", &[], &[]),
            (false, false, false, "\"read-only\"", &["\"disabled\""], &["false"]),
        ];
        for (no_sandbox, shell, web, mode, search, net) in rows {
            let a = args(no_sandbox, shell, web);
            let row = format!("no_sandbox={no_sandbox} commands={shell} web={web}");
            assert_eq!(setting(&a, "sandbox_mode"), [mode], "{row}");
            assert_eq!(setting(&a, "web_search"), search, "{row}");
            assert_eq!(setting(&a, "sandbox_workspace_write.network_access"), net, "{row}");
            assert_eq!(setting(&a, "features.apps"), ["false"], "{row}");
            // A read-only agent keeps the store out, with the switch on or off.
            assert_eq!(has_setting(&a, "default_permissions="), !shell, "{row}");
        }
        // Claude and Antigravity have no such switch: the same turn either way.
        let claude = |no_sandbox: bool| {
            let mut j = job(true, false);
            j.node.runtime = Runtime::ClaudeCli;
            j.node.no_sandbox = no_sandbox;
            assert!(!j.node.runs_without_sandbox());
            let (cmd, _) = crate::runtime::cli::build_claude_command(&j, Path::new("claude"), Path::new("mcp.json"));
            cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(claude(true), claude(false));
        let agy = AgentNode { runtime: Runtime::Agy, allow_shell: true, no_sandbox: true, ..AgentNode::default() };
        assert!(!agy.runs_without_sandbox());
    }

    /// Test 4: apps are off for every node once checked, apart from the web group.
    #[test]
    fn connected_apps_are_off_for_every_node_when_checked() {
        let apps = |args: &[String]| args.windows(2).any(|p| p[0] == "-c" && p[1] == "features.apps=false");
        for (shell, web) in [(false, false), (false, true), (true, false), (true, true)] {
            assert!(apps(&turn_args(shell, web, guards(Unknown, Unknown, Ok))));
            assert!(!apps(&turn_args(shell, web, guards(Ok, Ok, Unsupported))));
            assert!(!apps(&turn_args(shell, web, guards(Ok, Ok, Unknown))));
        }
        let only_web = turn_args(true, false, guards(Ok, Ok, Unsupported));
        assert!(has_setting(&only_web, "web_search=") && !apps(&only_web));
        let only_apps = turn_args(true, false, guards(Ok, Unsupported, Ok));
        assert!(!has_setting(&only_apps, "web_search=") && apps(&only_apps));
    }

    fn exited(success: bool, stdout: &str, stderr: &str) -> Run {
        Run::Exited { success, stdout: stdout.into(), stderr: stderr.into() }
    }

    /// What `codex debug prompt-input` prints (0.177.4), cut down.
    fn prompt_json(deny: &[&str], tools: &[&str]) -> String {
        let entries: String = deny
            .iter()
            .map(|p| format!("<entry access=\"deny\" escalatable=\"false\"><path>{p}</path></entry>"))
            .collect();
        let profile = format!(
            "<environment_context><permission_profile type=\"managed\"><file_system type=\"restricted\">{entries}<entry access=\"read\"><special>:root</special></entry></file_system></permission_profile></environment_context>"
        );
        serde_json::json!([
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": profile}]},
            {"type": "tools", "tools": tools.iter().map(|t| serde_json::json!({"name": t})).collect::<Vec<_>>()},
        ])
        .to_string()
    }

    /// Test 5.
    #[test]
    fn settings_check_verdicts() {
        let store = vec![PathBuf::from("/tmp/x/store"), PathBuf::from("/tmp/x/a&b")];
        let both = prompt_json(&["/tmp/x/store", "/tmp/x/a&amp;b"], &["shell"]);
        let one = prompt_json(&["/tmp/x/store"], &["shell"]);
        let none = prompt_json(&[], &["shell"]);
        let apps = prompt_json(&[], &["shell", "mcp__codex_apps__github_search"]);
        let rows: [(Bundle, Run, GuardState); 14] = [
            (Bundle::Store, exited(true, &both, ""), Ok),
            (Bundle::Store, exited(true, &one, ""), Unsupported),
            (Bundle::Store, exited(true, &none, ""), Unsupported),
            (Bundle::Web, exited(true, &none, ""), Ok),
            (Bundle::Apps, exited(true, &none, ""), Ok),
            (Bundle::Apps, exited(true, &apps, ""), Unsupported),
            (
                Bundle::Store,
                exited(false, "", "Error: unknown configuration field `permissions.*.filesystem` for -c/--config."),
                Unsupported,
            ),
            (
                Bundle::Web,
                exited(false, "", "Error: unknown variant `disabled`, expected one of `cached`"),
                Unsupported,
            ),
            (Bundle::Apps, exited(false, "", "Error: unknown configuration field `features.apps`"), Unsupported),
            (Bundle::Web, exited(false, "", "error: unrecognized subcommand 'debug'"), Unknown),
            (Bundle::Store, Run::NotFound, Unknown),
            (Bundle::Apps, Run::TimedOut, Unknown),
            (Bundle::Web, Run::Failed, Unknown),
            (Bundle::Apps, exited(true, "not json", ""), Unknown),
        ];
        for (bundle, run, want) in rows {
            assert_eq!(judge_config(bundle, &run, &store), want, "{bundle:?} {run:?}");
        }
        // Windows paths come back JSON-escaped; any slash and a trailing one are the same path.
        let win = prompt_json(&[r"C:\Users\a b\.ai-graph\"], &[]);
        assert_eq!(
            judge_config(Bundle::Store, &exited(true, &win, ""), &[PathBuf::from(r"C:\Users\a b\.ai-graph")]),
            Ok
        );
    }

    /// Test 6: the settings check passes exactly what a turn passes.
    #[test]
    fn the_check_and_the_turn_pass_the_same_settings() {
        let turn = turn_args(false, false, guards(Ok, Ok, Ok));
        let store = store();
        let mut all = Vec::new();
        for bundle in Bundle::ALL {
            let check = config_check_args(bundle, &store);
            let settings = bundle_args(bundle, &store);
            assert!(check.windows(settings.len()).any(|w| w == settings.as_slice()), "{check:?}");
            assert!(turn.windows(settings.len()).any(|w| w == settings.as_slice()), "{bundle:?} in {turn:?}");
            all.extend(settings);
        }
        assert_eq!(guard_args(&job(false, false).node, &guards(Ok, Ok, Ok), &crate::runtime::cli::store_root()), all);
    }

    /// Test 7.
    #[test]
    fn sandbox_check_verdicts() {
        let rows: [(Run, usize, GuardState); 9] = [
            (exited(true, "ok N1\nerr\n", "sh: Permission denied"), 1, Ok),
            (exited(true, "ok N1\nerr\nerr\n", ""), 2, Ok),
            (exited(true, "N1\r\n\r\nerr\r\n", ""), 1, Ok),
            (exited(true, "ok N1\nok N2\n", ""), 1, Unsupported),
            (exited(true, "ok N1\nerr\n", "cat: N2"), 1, Unsupported),
            (exited(true, "err\nerr\n", ""), 1, Unknown),
            (exited(true, "ok N1\nerr\n", ""), 2, Unknown),
            (exited(false, "", "bwrap: Can't mount tmpfs"), 1, Unknown),
            (Run::NotFound, 1, Unknown),
        ];
        for (run, blocked, want) in rows {
            assert_eq!(judge_effect(&run, "N1", "N2", blocked), want, "{run:?}");
        }
        assert_eq!(judge_effect(&exited(true, "ok N1\nok N3\n", ""), "N1", "N2", 1), Unknown);
        assert_eq!(judge_effect(&Run::TimedOut, "N1", "N2", 1), Unknown);
    }

    /// 3.5: the commands a version lacks, from its help.
    #[test]
    fn missing_check_commands_show_in_the_help() {
        let help = "Codex CLI\n\nCommands:\n  exec      Run Codex\n  sandbox   Run commands\n  resume    Resume a previous session (picker by default; use --last to continue\n                    the most recent)\n  debug     Debugging tools\n\nArguments:\n  [PROMPT]\n";
        assert!(!lacks_commands(help, &["debug", "sandbox"]));
        assert!(lacks_commands(&help.replace("  debug ", "  other "), &["debug", "sandbox"]));
        assert!(!lacks_commands("garbled", &["debug"]), "unreadable help proves nothing");
    }

    /// The files a sandbox check asks to read, from its command: after `sh` on Unix, inside the
    /// `type "…"` of `cmd /c` on Windows (`read_command`).
    fn files_read_by(cmd: &Command) -> Vec<PathBuf> {
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        if let Some(i) = args.iter().position(|a| a == "sh") {
            return args[i + 1..].iter().map(PathBuf::from).collect();
        }
        let reads = args.last().map(String::as_str).unwrap_or_default();
        reads.split("type \"").skip(1).filter_map(|p| p.split('"').next()).map(PathBuf::from).collect()
    }

    /// A sandbox that refuses the store: `ok <control>` for the first file, `err` for every other
    /// one, however many spellings of the store are read. Notes the files of each call.
    fn refusing_sandbox(calls: &Mutex<Vec<Vec<PathBuf>>>) -> impl Fn(Command, Duration) -> Run + '_ {
        move |cmd: Command, _: Duration| {
            let files = files_read_by(&cmd);
            calls.lock().unwrap().push(files.clone());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let dir = files[1].parent().unwrap();
                assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o700);
            }
            let control = std::fs::read_to_string(&files[0]).unwrap();
            assert!(
                files[1].is_file()
                    && files[1].ends_with(Path::new("turns").join(std::process::id().to_string()).join(PROBE_NAME))
            );
            let out = format!("ok {control}{}", "err\n".repeat(files.len() - 1));
            Run::Exited { success: true, stdout: out, stderr: String::new() }
        }
    }

    /// Test 8: the probe files are gone after the check, and their fixed names don't pile up.
    /// Also where another spelling reaches the store: a file system that ignores case (macOS's and
    /// Windows' by default), here a link spelled in the other case. That spelling is read too.
    #[test]
    fn probe_files_are_removed_and_never_pile_up() {
        for other_case in [false, cfg!(unix)] {
            let root = std::env::temp_dir().join(format!("aig-guard-probe-{}-{other_case}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            let (store_root, work) = (root.join("store"), root.join("work"));
            std::fs::create_dir_all(&work).unwrap();
            std::fs::create_dir_all(&store_root).unwrap();
            let ignores_case = root.join("STORE").exists();
            #[cfg(unix)]
            if other_case && !ignores_case {
                std::os::unix::fs::symlink(&store_root, root.join("STORE")).unwrap();
            }
            let store = store_spellings(&store_root);
            let calls = Mutex::new(Vec::new());
            for _ in 0..3 {
                let state = effect_check(Path::new("codex"), &store_root, &store, &work, &refusing_sandbox(&calls));
                assert_eq!(state, Ok, "other_case={other_case}");
            }
            let calls = calls.into_inner().unwrap();
            let seen: Vec<&PathBuf> = calls.iter().flatten().collect();
            assert!(seen.iter().all(|f| !f.exists()), "removed: {seen:?}");
            // Each call reads the same files: the control, and the probe under each spelling.
            let per_call = calls[0].len();
            assert!(calls.iter().all(|c| *c == calls[0]), "{calls:?}");
            let names: std::collections::BTreeSet<_> = seen.iter().collect();
            assert_eq!(names.len(), per_call, "{names:?}");
            assert_eq!(per_call > 2, other_case || ignores_case || store.len() > 1, "{names:?}");
            let turns = store_root.join("turns").join(std::process::id().to_string());
            assert_eq!(std::fs::read_dir(&turns).unwrap().count(), 0);
            assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
            std::fs::remove_dir_all(&root).ok();
        }
    }

    #[test]
    fn a_check_reads_the_files_its_command_names_on_either_shell() {
        let mut unix = Command::new("codex");
        unix.args(["sandbox", "--", "/bin/sh", "-c", "for f; do …; done", "sh", "/a b/control", "/s/turns/1/p"]);
        assert_eq!(files_read_by(&unix), [PathBuf::from("/a b/control"), PathBuf::from("/s/turns/1/p")]);
        let mut windows = Command::new("codex");
        windows.args(["sandbox", "--", "cmd", "/d", "/c"]).arg(
            r#"(type "C:\a b\control" 2>nul && echo. || echo err) & (type "C:\s\turns\1\p" 2>nul && echo. || echo err)"#,
        );
        assert_eq!(files_read_by(&windows), [PathBuf::from(r"C:\a b\control"), PathBuf::from(r"C:\s\turns\1\p")]);
    }

    /// A store reached through a link (macOS's temporary folders are under `/var`, a link to
    /// `/private/var`): the check reads it under the spelling Codex is given, and passes.
    #[cfg(unix)]
    #[test]
    fn a_store_under_a_link_is_checked_under_its_resolved_spelling() {
        let root = std::env::temp_dir().join(format!("aig-guard-under-link-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(root.join("real").join("store")).unwrap();
        std::fs::create_dir_all(root.join("work")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let store_root = root.join("link").join("store");
        let store = store_spellings(&store_root);
        let resolved = std::fs::canonicalize(root.join("real").join("store")).unwrap();
        assert_eq!(store, vec![resolved.clone()]);
        let calls = Mutex::new(Vec::new());
        let state =
            effect_check(Path::new("codex"), &store_root, &store, &root.join("work"), &refusing_sandbox(&calls));
        assert_eq!(state, Ok);
        assert!(calls.into_inner().unwrap()[0][1].starts_with(&resolved));
        std::fs::remove_dir_all(&root).ok();
    }

    fn key(len: u64) -> ExeKey {
        ExeKey { path: PathBuf::from("/x/codex"), modified: Some(SystemTime::UNIX_EPOCH), len }
    }

    fn outcome(state: GuardState) -> Outcome {
        Outcome { store: state, web: state, apps: state, missing_commands: false }
    }

    /// Test 9: checked again when the executable changes, not otherwise.
    #[test]
    fn a_changed_executable_is_checked_again() {
        let memo = Memo::new();
        let checks = AtomicUsize::new(0);
        let check = || {
            checks.fetch_add(1, Ordering::SeqCst);
            outcome(Ok)
        };
        assert_eq!(memo.get(&key(1), check).store_read, Ok);
        assert_eq!(memo.get(&key(1), check).store_read, Ok);
        assert_eq!(checks.load(Ordering::SeqCst), 1, "same key: not again");
        memo.get(&key(2), check);
        assert_eq!(checks.load(Ordering::SeqCst), 2, "a new size");
        let newer = ExeKey { modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1)), ..key(2) };
        memo.get(&newer, check);
        assert_eq!(checks.load(Ordering::SeqCst), 3, "a new time");
        assert_eq!(memo.known(&newer).map(|g| g.web_off), Some(Ok));
        assert_eq!(memo.known(&key(1)), None);

        // The key reads the file's own time and size.
        let file = std::env::temp_dir().join(format!("aig-guard-key-{}", std::process::id()));
        std::fs::write(&file, "a").unwrap();
        let before = ExeKey::of(&file).unwrap();
        std::fs::write(&file, "ab").unwrap();
        assert_ne!(ExeKey::of(&file).unwrap(), before);
        std::fs::remove_file(&file).ok();
    }

    /// Test 10: five turns starting at once share one check.
    #[test]
    fn concurrent_turns_share_one_check() {
        let memo = Memo::new();
        let checks = AtomicUsize::new(0);
        let start = std::sync::Barrier::new(5);
        let results: Vec<Guards> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..5)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        memo.get(&key(1), || {
                            checks.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(300));
                            outcome(Unknown)
                        })
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(results.iter().all(|g| *g == results[0]), "{results:?}");
    }

    /// Test 11: three `Unknown`s in a row of one executable mean it can't be checked; a new
    /// executable starts counting again.
    #[test]
    fn three_unknowns_mean_cannot_check_until_the_executable_changes() {
        let memo = Memo::new();
        let checks = AtomicUsize::new(0);
        let unknown = || {
            checks.fetch_add(1, Ordering::SeqCst);
            Outcome { apps: Ok, ..outcome(Unknown) }
        };
        assert!(!memo.get(&key(1), unknown).cannot_check);
        assert!(!memo.get(&key(1), unknown).cannot_check);
        let third = memo.get(&key(1), unknown);
        assert!(third.cannot_check && third.apps_off == Ok, "{third:?}");
        assert!(memo.get(&key(1), unknown).cannot_check);
        assert_eq!(checks.load(Ordering::SeqCst), 3, "settled after three");
        assert!(!memo.get(&key(2), unknown).cannot_check, "a new version is counted from 0");
        assert!(!memo.get(&key(2), || outcome(Ok)).cannot_check);
        let memo = Memo::new();
        let missing = Outcome { missing_commands: true, ..outcome(Unknown) };
        assert!(memo.get(&key(1), || missing).cannot_check, "no check commands: at once");
    }

    /// A check that panics doesn't leave the next turns waiting forever.
    #[test]
    fn a_panicking_check_lets_the_others_go() {
        let memo = Memo::new();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| memo.get(&key(1), || panic!("boom"))));
        assert!(r.is_err());
        assert_eq!(memo.get(&key(1), || outcome(Ok)).store_read, Ok);
    }
}
