//! Cached CLI availability and actionable turn failure diagnostics.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::cli_jobs::CliJob;
use super::scheduler::configure_no_window;
use crate::model::Runtime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    NotInstalled,
    Auth,
    Quota,
    Network,
    MissingFolder,
    Other,
}

impl FailureKind {
    pub fn hint(self) -> &'static str {
        match self {
            Self::NotInstalled => "CLI를 설치하고 PATH를 확인해 주세요",
            Self::Auth => "터미널에서 해당 CLI에 로그인해 주세요",
            Self::Quota => "사용량 한도와 요금제를 확인하고 잠시 후 다시 시도해 주세요",
            Self::Network => "네트워크 연결과 프록시 설정을 확인해 주세요",
            Self::MissingFolder => "존재하는 작업 폴더를 선택해 주세요",
            Self::Other => "진단 내용을 확인하고 다시 시도해 주세요",
        }
    }
}

/// A turn of a node whose graph has no work folder yet (it never falls back to the current folder).
pub const NO_FOLDER: &str = "작업 폴더를 선택해 주세요";

/// Whether `needle` occurs in `text` as a whole word: an ASCII letter or digit at either end of
/// the needle must not continue into the text around it (`401` is not in `54012`, `dns` is not in
/// `dnsmasq`). `_`, quotes and punctuation are boundaries, so JSON fields such as
/// `"type":"rate_limit_error"` or `insufficient_quota` still match. Korean needles match anywhere.
fn has_word(text: &str, needle: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric();
    let (starts_word, ends_word) =
        (needle.chars().next().is_some_and(word), needle.chars().next_back().is_some_and(word));
    text.match_indices(needle).any(|(i, m)| {
        let before = text[..i].chars().next_back();
        let after = text[i + m.len()..].chars().next();
        (!starts_word || before.is_none_or(|c| !word(c))) && (!ends_word || after.is_none_or(|c| !word(c)))
    })
}

pub fn classify_failure(text: &str) -> FailureKind {
    let text = text.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|s| has_word(&text, s));
    if has(&[NO_FOLDER, "작업 폴더가 없", "working directory", "workdir does not exist"]) {
        FailureKind::MissingFolder
    } else if has(&[
        "os error 2",
        "os error 3",
        "program not found",
        "command not found",
        "is not recognized",
        "cannot find the file",
        "지정된 파일을 찾을",
    ]) {
        FailureKind::NotInstalled
    } else if has(&[
        "unauthorized",
        "unauthenticated",
        "authentication",
        "authentication_error",
        "not logged in",
        "login required",
        "please log in",
        "invalid api key",
        "invalid_api_key",
        "401",
        "로그인",
    ]) {
        FailureKind::Auth
    } else if nonrenewing_limit(&text) {
        FailureKind::Other
    } else if has(&[
        "quota",
        "rate limit",
        "rate limited",
        "rate_limit",
        "429",
        "usage limit",
        "session limit",
        "5-hour limit",
        "weekly limit",
        "opus limit",
        "sonnet limit",
        "fable limit",
        "hit your limit",
        "fast limit",
        "credit balance",
        "billing",
        "한도",
    ]) {
        FailureKind::Quota
    } else if has(&[
        "connection",
        "connection refused",
        "connection reset",
        "network",
        "dns",
        "timed out",
        "timeout",
        "econnrefused",
        "econnreset",
        "econnaborted",
        "etimedout",
        "enotfound",
        "eai_again",
        "socket hang up",
        "overloaded",
        "overloaded_error",
        "503",
        "529",
        "proxy",
        "fetch failed",
        "네트워크",
    ]) {
        FailureKind::Network
    } else {
        FailureKind::Other
    }
}

pub(super) fn nonrenewing_limit(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "monthly spend limit",
        "out of usage credits",
        "out of credits",
        "out of extra usage",
        "credits exhausted",
        "credits depleted",
        "크레딧 소진",
    ]
    .iter()
    .any(|needle| has_word(&lower, needle))
}

/// Whether a CLI is signed in to its account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginState {
    Ready,
    /// The CLI said clearly that nobody is signed in.
    Needed,
    /// No clear answer, or a backend that doesn't check.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeHealth {
    pub runtime: Runtime,
    pub path: Option<String>,
    pub version: Option<String>,
    /// `checking`, `available`, or `unavailable`. Version does not prove authentication.
    pub status: String,
    pub failure_kind: Option<FailureKind>,
    pub hint: Option<String>,
    pub diagnostic: Option<String>,
    #[serde(default)]
    pub login: LoginState,
    /// The running or last install or update.
    #[serde(default)]
    pub job: Option<CliJob>,
    /// The vendor's install command for the backend's OS.
    #[serde(default)]
    pub install: String,
    /// Whether the CLI applies the app's permission limits (`docs/security-gaps-spec.md` 3.4).
    /// Codex only; `None` for the others and from an older backend.
    #[serde(default)]
    pub guards: Option<Guards>,
    /// The CLI's own model and effort on this machine (`docs/runtime-defaults-spec.md` 2.1);
    /// `None` from an older backend.
    #[serde(default)]
    pub defaults: Option<super::defaults::CliDefaults>,
}

/// What the backend found out about one group of Codex settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuardState {
    /// The installed CLI takes the settings and they work.
    Ok,
    /// The installed CLI rejects or ignores them: the limit is not applied.
    Unsupported,
    /// Not checked yet, or the check failed.
    #[default]
    #[serde(other)]
    Unknown,
}

/// The Codex permission limits and whether each is applied (`docs/security-gaps-spec.md` 3.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guards {
    /// A read-only agent can't read the store folder.
    #[serde(default)]
    pub store_read: GuardState,
    /// Web search off for an agent without the web.
    #[serde(default)]
    pub web_off: GuardState,
    /// Connected apps (Gmail, GitHub, …) off.
    #[serde(default)]
    pub apps_off: GuardState,
    /// The checks can't run on this machine (3.5).
    #[serde(default)]
    pub cannot_check: bool,
    /// This backend lets the commands of an agent with commands and the web on reach the internet
    /// (2.2, when `web_off` is `Ok`). Older backends don't send it: their Codex commands stay
    /// offline, and the web toggle says so.
    #[serde(default)]
    pub net_on: bool,
}

impl RuntimeHealth {
    /// The entry of a CLI that is still being checked.
    pub fn checking(runtime: Runtime) -> Self {
        Self {
            runtime,
            path: None,
            version: None,
            status: "checking".into(),
            failure_kind: None,
            hint: None,
            diagnostic: None,
            login: LoginState::Unknown,
            job: None,
            install: super::cli_jobs::install_command(runtime, cfg!(windows)),
            guards: None,
            defaults: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkdirHealth {
    pub graph_id: String,
    pub node_id: u64,
    pub path: String,
    pub exists: bool,
    /// The node's CLI defaults in its folder; `None` from an older backend.
    #[serde(default)]
    pub defaults: Option<super::defaults::CliDefaults>,
    /// The runtime `defaults` were read for: the node's in the backend's graph when it answered,
    /// which can still be the old one while an edit is on its way. `None` from an older backend.
    #[serde(default)]
    pub runtime: Option<Runtime>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HealthReport {
    pub checked_ms: i64,
    pub runtimes: Vec<RuntimeHealth>,
    pub workdirs: Vec<WorkdirHealth>,
    /// What this backend can do about its CLIs (`install`, `update`); empty on an older one.
    #[serde(default)]
    pub actions: Vec<String>,
}

impl RuntimeHealth {
    /// Not there, or it doesn't run: installing it helps. One that only took too long to answer is
    /// installed already.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn needs_install(&self) -> bool {
        self.status == "unavailable" && self.diagnostic.as_deref() != Some(VERSION_TIMED_OUT)
    }
}

impl HealthReport {
    /// The CLI being installed or updated right now, and which of the two: the backend can't be
    /// stopped meanwhile.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn running_job(&self) -> Option<(&'static str, &'static str)> {
        let running =
            |h: &&RuntimeHealth| h.job.as_ref().is_some_and(|j| j.state == super::cli_jobs::JobState::Running);
        self.runtimes.iter().find(running).and_then(|h| Some((h.runtime.label(), h.job.as_ref()?.kind.label())))
    }
}

pub fn program(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCli => "claude",
        Runtime::CodexCli => "codex",
        Runtime::Agy => "agy",
    }
}

/// The first of `paths` with `name`, its extensions tried in order.
pub(crate) fn find_in(name: &str, paths: impl Iterator<Item = PathBuf>, extensions: &[String]) -> Option<PathBuf> {
    for dir in paths {
        for ext in extensions {
            let path = dir.join(format!("{name}{ext}"));
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// The file that runs `runtime`: on PATH, else where the vendor's installer puts it (the PATH of
/// a running backend doesn't change when something is installed, and SSH sessions often lack it).
pub fn executable(runtime: Runtime) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // No bare name: an extensionless sh shim (npm installs one next to the .cmd) must not win.
    #[cfg(windows)]
    let extensions: Vec<String> = vec![".exe".into(), ".cmd".into(), ".bat".into(), ".com".into()];
    #[cfg(not(windows))]
    let extensions = vec![String::new()];
    find_in(program(runtime), std::env::split_paths(&path).chain(vendor_dirs(runtime)), &extensions)
}

/// The CLI in the folders the vendor's installer uses, without looking at PATH.
pub(super) fn installed_executable(runtime: Runtime) -> Option<PathBuf> {
    let ext = if cfg!(windows) { ".exe" } else { "" };
    find_in(program(runtime), vendor_dirs(runtime).into_iter(), &[ext.into()])
}

fn vendor_dirs(runtime: Runtime) -> Vec<PathBuf> {
    let dir = |name: &str| std::env::var_os(name).filter(|d| !d.is_empty()).map(PathBuf::from);
    let home = if cfg!(windows) { dir("USERPROFILE") } else { dir("HOME") };
    installed_dirs(runtime, home, dir("LOCALAPPDATA").filter(|_| cfg!(windows)))
}

/// The folders the vendors' installers use.
fn installed_dirs(runtime: Runtime, home: Option<PathBuf>, local_app_data: Option<PathBuf>) -> Vec<PathBuf> {
    let own = match runtime {
        Runtime::ClaudeCli => None,
        Runtime::CodexCli => Some("Programs/OpenAI/Codex/bin"),
        Runtime::Agy => Some("agy/bin"),
    };
    // Joined piece by piece, so the path shows with one kind of slash.
    let join = |base: PathBuf, rest: &str| rest.split('/').fold(base, |p, part| p.join(part));
    let own = own.zip(local_app_data).map(|(rest, base)| join(base, rest));
    own.into_iter().chain(home.map(|h| join(h, ".local/bin"))).collect()
}

/// An installer or updater is running this CLI, or (for the installer) some lookup of ours.
#[derive(Debug)]
pub struct Busy;

/// Keeps this app's own lookups (version, login, usage, models) and an install or update of the
/// same CLI apart, also across processes: the app window looks things up itself. Released when
/// dropped, and by the OS if the process dies.
pub struct CliLock(#[allow(dead_code)] Option<std::fs::File>);

impl Drop for CliLock {
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            // A concurrent fork can keep a descriptor alive until exec even after this File closes.
            let _ = file.unlock();
        }
    }
}

/// One folder per user, whatever store a backend uses: the CLIs belong to the user.
pub(super) fn locks_dir() -> PathBuf {
    let root =
        if cfg!(test) { super::cli::store_root() } else { crate::store::Store::user_default().root().to_path_buf() };
    root.join("cli-locks")
}

/// `None` if the lock file can't be opened: then nothing is kept apart, rather than nothing works.
fn lock_file(dir: &Path, runtime: Runtime) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{}.lock", program(runtime)));
    std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).ok()
}

/// For an install or update: fails while a lookup runs.
pub(super) fn lock_cli(dir: &Path, runtime: Runtime) -> Result<CliLock, Busy> {
    let file = lock_file(dir, runtime);
    match file.as_ref().map(|f| f.try_lock()) {
        Some(Err(std::fs::TryLockError::WouldBlock)) => Err(Busy),
        _ => Ok(CliLock(file)),
    }
}

/// For a lookup that runs the CLI: fails while it is being installed or updated.
pub fn use_cli(runtime: Runtime) -> Result<CliLock, Busy> {
    use_cli_in(&locks_dir(), runtime)
}

pub(super) fn use_cli_in(dir: &Path, runtime: Runtime) -> Result<CliLock, Busy> {
    let file = lock_file(dir, runtime);
    match file.as_ref().map(|f| f.try_lock_shared()) {
        Some(Err(std::fs::TryLockError::WouldBlock)) => Err(Busy),
        _ => Ok(CliLock(file)),
    }
}

/// Like [`use_cli`], but waits until the install or update is over.
pub fn wait_for_cli(runtime: Runtime) -> CliLock {
    let file = lock_file(&locks_dir(), runtime);
    if let Some(f) = &file {
        f.lock_shared().ok();
    }
    CliLock(file)
}

#[derive(Debug, PartialEq, Eq)]
enum VersionError {
    TimedOut,
    Other(String),
}

struct VersionFailure {
    kind: FailureKind,
    hint: String,
    diagnostic: String,
}

const VERSION_TIMED_OUT: &str = "CLI --version timed out";

fn version_failure(error: VersionError) -> VersionFailure {
    match error {
        VersionError::TimedOut => VersionFailure {
            kind: FailureKind::Other,
            hint: "버전 확인이 시간 초과됐어요".into(),
            diagnostic: VERSION_TIMED_OUT.into(),
        },
        VersionError::Other(diagnostic) => {
            let kind = classify_failure(&diagnostic);
            VersionFailure { kind, hint: kind.hint().into(), diagnostic }
        }
    }
}

fn version(path: &Path, timeout: Duration) -> Result<String, VersionError> {
    let mut cmd = Command::new(path);
    cmd.arg("--version");
    run_version(cmd, timeout)
}

/// How much of each stream of a lookup is kept.
const CAPTURE_MAX: usize = 32 * 1024;

/// Drains the entire pipe while retaining a bounded prefix, even if the child is still running.
fn capture_output<R: Read + Send + 'static>(mut reader: R) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(size) => {
                    let keep = size.min(CAPTURE_MAX.saturating_sub(output.len()));
                    output.extend_from_slice(&buffer[..keep]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        sender.send(output).ok();
    });
    receiver
}

/// Kills `child` and what it started, waiting at most `grace` for Windows' `taskkill`.
pub(super) fn terminate(child: &mut Child, grace: Duration) {
    #[cfg(unix)]
    // SAFETY: only sends a signal. Nothing happens unless `child` leads its own process group
    // (`tree_command`): no other group can have its id while it isn't reaped.
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
    #[cfg(not(windows))]
    let _ = grace;
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill.exe");
        cmd.args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_no_window(&mut cmd);
        if let Ok(mut killer) = cmd.spawn() {
            let deadline = Instant::now() + grace;
            loop {
                match killer.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                    _ => {
                        killer.kill().ok();
                        killer.wait().ok();
                        break;
                    }
                }
            }
        }
    }
    // Also handles a missing/failed taskkill and non-Windows platforms.
    child.kill().ok();
    // Not `wait`: a process stuck in the kernel (a dead network drive) only ends when that returns,
    // and a job would hold its CLI until then.
    let deadline = Instant::now() + Duration::from_secs(5);
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn collect_output(receivers: Vec<mpsc::Receiver<Vec<u8>>>, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut output = String::new();
    for receiver in receivers {
        if let Ok(bytes) = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            output.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    output
}

fn run_version(cmd: Command, timeout: Duration) -> Result<String, VersionError> {
    let (status, output) = run_probe(cmd, timeout)?;
    if !status.success() {
        return Err(VersionError::Other(format!("{status}: {}", output.trim())));
    }
    Ok(output.lines().next().unwrap_or("").trim().to_string())
}

/// The version `path` reports, for a file that was just installed: the first start can be slow.
pub(super) fn version_after_install(path: &Path) -> Result<String, String> {
    version(path, Duration::from_secs(15)).map_err(|e| version_failure(e).diagnostic)
}

/// What `cmd` prints, or `None` if it doesn't start or end in time.
#[allow(dead_code)] // Kept for lookups that need combined stdout and stderr.
pub fn output_within(cmd: Command, timeout: Duration) -> Option<String> {
    run_probe(cmd, timeout).ok().map(|(_, output)| output)
}

/// Captures a successful command's complete stdout, separately from stderr. Oversized output,
/// inherited pipe handles and a command that misses its deadline all fail instead of truncating.
pub fn stdout_within(mut cmd: Command, timeout: Duration, max_bytes: usize) -> Option<String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    configure_no_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let result = stdout.take(max_bytes.saturating_add(1) as u64).read_to_end(&mut output);
        sender.send(result.ok().filter(|_| output.len() <= max_bytes).map(|_| output)).ok();
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                terminate(&mut child, Duration::from_millis(500));
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let remaining = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
    String::from_utf8(receiver.recv_timeout(remaining).ok()??).ok()
}

/// Runs a short lookup and returns its exit status and what it printed.
fn run_probe(mut cmd: Command, timeout: Duration) -> Result<(ExitStatus, String), VersionError> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    // Its own process group, so a timeout ends what it started too (`terminate`).
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| VersionError::Other(e.to_string()))?;
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(capture_output(stdout));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(capture_output(stderr));
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            other => {
                terminate(&mut child, Duration::from_millis(500));
                return Err(match other {
                    Err(e) => VersionError::Other(e.to_string()),
                    _ => VersionError::TimedOut,
                });
            }
        }
    };
    // Descendants may retain pipe handles after the direct child exits. Never join indefinitely.
    let output = collect_output(readers, Duration::from_millis(200));
    Ok((status, output))
}

fn probe(runtime: Runtime) -> RuntimeHealth {
    let mut health = RuntimeHealth { status: "unavailable".into(), ..RuntimeHealth::checking(runtime) };
    let result = match executable(runtime) {
        Some(path) => {
            health.path = Some(path.display().to_string());
            version(&path, Duration::from_secs(10)).map_err(version_failure)
        }
        None => Err(VersionFailure {
            kind: FailureKind::NotInstalled,
            hint: FailureKind::NotInstalled.hint().into(),
            diagnostic: format!("{}: program not found", program(runtime)),
        }),
    };
    match result {
        Ok(version) => {
            health.status = "available".into();
            health.version = Some(version);
            // Tests don't ask about the real accounts of whoever runs them.
            if let Some(path) = health.path.as_ref().filter(|_| !cfg!(test)) {
                health.login = login_state(runtime, Path::new(path));
            }
        }
        Err(failure) => {
            health.failure_kind = Some(failure.kind);
            health.hint = Some(failure.hint);
            health.diagnostic = Some(failure.diagnostic);
        }
    }
    health
}

/// Asks the CLI whether it is signed in. What it answers can name the account: it is neither
/// kept nor logged.
fn login_state(runtime: Runtime, path: &Path) -> LoginState {
    let mut cmd = Command::new(path);
    cmd.args(match runtime {
        Runtime::ClaudeCli => ["auth", "status"],
        Runtime::CodexCli => ["login", "status"],
        Runtime::Agy => ["login", "--status"],
    });
    let Ok((status, output)) = run_probe(cmd, Duration::from_secs(8)) else { return LoginState::Unknown };
    classify_login(runtime, status.code(), &output, has_other_credentials(runtime))
}

/// Whether `runtime` is set up to work without an account, with an API key or another provider.
fn has_other_credentials(runtime: Runtime) -> bool {
    let (vars, settings, keys): (&[&str], _, &[&str]) = match runtime {
        // `claude auth status` counts those itself.
        Runtime::ClaudeCli => return false,
        Runtime::CodexCli => (
            &["OPENAI_API_KEY", "CODEX_API_KEY"],
            crate::quota::codex_home().map(|h| h.join("config.toml")),
            &["model_provider"],
        ),
        Runtime::Agy => (
            &["GEMINI_API_KEY", "AGY_ADC_AUTH"],
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|h| PathBuf::from(h).join(".gemini").join("antigravity-cli").join("settings.json")),
            &["modelProvider", "enableAdc"],
        ),
    };
    vars.iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
        || settings
            .and_then(|path| std::fs::read_to_string(path).ok())
            .is_some_and(|text| keys.iter().any(|k| text.contains(k)))
}

/// "Needed" only when both the exit code and the text say so: an error while looking exits with
/// the same code, and sending someone who is signed in to log in again is worse than not knowing.
fn classify_login(runtime: Runtime, code: Option<i32>, output: &str, other_way_in: bool) -> LoginState {
    let text = output.to_lowercase();
    let says = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    let (ready, needed) = match runtime {
        Runtime::ClaudeCli => {
            let json = output.find('{').zip(output.rfind('}')).and_then(|(a, b)| output.get(a..=b));
            let logged_in = json
                .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
                .and_then(|v| v["loggedIn"].as_bool());
            (code == Some(0) && logged_in != Some(false), logged_in == Some(false))
        }
        Runtime::CodexCli => (code == Some(0), says(&["not logged in"])),
        Runtime::Agy => (code == Some(0), says(&["not signed in", "not logged in"])),
    };
    match (ready, needed) {
        (true, _) => LoginState::Ready,
        (_, true) if code == Some(1) && !other_way_in => LoginState::Needed,
        _ => LoginState::Unknown,
    }
}

static CACHE: OnceLock<Arc<Mutex<HealthReport>>> = OnceLock::new();

/// Starts one bounded background scan per backend process; reads never spawn a CLI.
pub fn cached() -> Arc<Mutex<HealthReport>> {
    CACHE
        .get_or_init(|| {
            let report = Arc::new(Mutex::new(HealthReport {
                checked_ms: 0,
                runtimes: Runtime::ALL.into_iter().map(RuntimeHealth::checking).collect(),
                workdirs: Vec::new(),
                actions: super::cli_jobs::ACTIONS.map(String::from).to_vec(),
            }));
            start_scan(report.clone());
            report
        })
        .clone()
}

/// Puts what the checks found about the Codex at `path` into `report`, if that is the Codex it
/// shows.
fn set_guards(report: &mut HealthReport, path: &Path, guards: Guards) {
    let shown =
        |h: &&mut RuntimeHealth| h.runtime == Runtime::CodexCli && h.path.as_deref().map(Path::new) == Some(path);
    if let Some(h) = report.runtimes.iter_mut().find(shown) {
        h.guards = Some(guards);
    }
}

/// A turn checked Codex again (it changed): the health report shows that, without a rescan.
pub(super) fn note_codex_guards(path: &Path, guards: Guards) {
    if let Some(report) = CACHE.get() {
        set_guards(&mut report.lock().unwrap_or_else(|e| e.into_inner()), path, guards);
    }
}

/// Counts scans, so a slow older one can't overwrite what a newer one found.
static SCAN: AtomicU64 = AtomicU64::new(0);

/// Probes every CLI on background threads; each result goes into `report` as it comes in.
fn start_scan(report: Arc<Mutex<HealthReport>>) {
    *LAST_SCAN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    let scan = SCAN.fetch_add(1, Ordering::Relaxed) + 1;
    for runtime in Runtime::ALL {
        let report = report.clone();
        std::thread::spawn(move || {
            let lock = wait_for_cli(runtime);
            if SCAN.load(Ordering::Relaxed) != scan {
                return;
            }
            let mut new = probe(runtime);
            drop(lock);
            // Whether this Codex applies the permission limits (docs/security-gaps-spec.md 3):
            // what is known shows at once, a check runs after the version is in.
            let guarded = new
                .path
                .clone()
                .filter(|_| runtime == Runtime::CodexCli && new.status == "available" && !cfg!(test))
                .map(PathBuf::from);
            if let Some(path) = &guarded {
                new.guards = super::codex_guard::known(path);
            }
            {
                let mut report = report.lock().unwrap_or_else(|e| e.into_inner());
                if SCAN.load(Ordering::Relaxed) != scan {
                    return;
                }
                report.checked_ms = chrono::Utc::now().timestamp_millis();
                if let Some(h) = report.runtimes.iter_mut().find(|h| h.runtime == runtime) {
                    let changed = (&h.version, h.login) != (&new.version, new.login);
                    if changed && !cfg!(test) {
                        crate::model::refresh_models_in_background(runtime);
                    }
                    *h = new;
                }
            }
            if let Some(path) = guarded {
                let guards = super::codex_guard::guards_for(&path);
                set_guards(&mut report.lock().unwrap_or_else(|e| e.into_inner()), &path, guards);
            }
        });
    }
}

static LAST_SCAN: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Rescans can't come more often than this ("다시 확인" pressed repeatedly).
pub const RESCAN_MIN_INTERVAL: Duration = Duration::from_secs(5);

/// Whether a rescan may start now, given when the last one started.
fn rescan_allowed(last: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    last.is_none_or(|t| now.duration_since(t) >= RESCAN_MIN_INTERVAL)
}

/// "다시 확인": probes every CLI again (after installing one or logging in), unless a scan
/// started less than [`RESCAN_MIN_INTERVAL`] ago. Returns whether a new scan started; until it
/// finishes the runtimes read "checking".
pub fn rescan() -> bool {
    cached();
    let last = *LAST_SCAN.lock().unwrap_or_else(|e| e.into_inner());
    if !rescan_allowed(last, std::time::Instant::now()) {
        return false;
    }
    rescan_now();
    true
}

/// Probes every CLI again right away: something is known to have changed (an install, a login).
pub fn rescan_now() {
    let report = cached();
    for h in &mut report.lock().unwrap_or_else(|e| e.into_inner()).runtimes {
        h.status = "checking".into();
    }
    start_scan(report);
}

/// How to sign in to a runtime's CLI, as the arguments after the CLI's own path. `headless`: a
/// machine reached over SSH, where no browser can open.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn login_args(runtime: Runtime, headless: bool) -> &'static [&'static str] {
    match (runtime, headless) {
        (Runtime::ClaudeCli, _) => &["auth", "login"],
        (Runtime::CodexCli, false) => &["login"],
        (Runtime::CodexCli, true) => &["login", "--device-auth"],
        (Runtime::Agy, false) => &["login"],
        (Runtime::Agy, true) => &["login", "--no-browser"],
    }
}

/// The login command to show and copy.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn login_command(runtime: Runtime, headless: bool) -> String {
    format!("{} {}", program(runtime), login_args(runtime, headless).join(" "))
}

/// The vendor's own setup page.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn docs_url(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCli => "https://code.claude.com/docs/en/setup",
        Runtime::CodexCli => "https://github.com/openai/codex",
        Runtime::Agy => "https://antigravity.google/",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_have_actionable_categories() {
        for (text, kind) in [
            ("program not found", FailureKind::NotInstalled),
            ("작업 폴더가 없어요", FailureKind::MissingFolder),
            (NO_FOLDER, FailureKind::MissingFolder),
            ("401 Unauthorized", FailureKind::Auth),
            ("429 rate_limit exceeded", FailureKind::Quota),
            ("fetch failed: network connection", FailureKind::Network),
            ("unexpected response", FailureKind::Other),
        ] {
            assert_eq!(classify_failure(text), kind);
            assert!(!kind.hint().is_empty());
        }
    }

    #[test]
    fn classification_matches_whole_words_and_json_fields_not_substrings() {
        for (text, kind) in [
            // Numbers and words inside longer tokens are not failure codes.
            ("listening on port 54012", FailureKind::Other),
            ("session 1429ab finished", FailureKind::Other),
            ("dnsmasq restarted", FailureKind::Other),
            ("disconnectionless", FailureKind::Other),
            // Error payloads still classify through their JSON fields.
            (r#"{"type":"error","error":{"type":"rate_limit_error"}}"#, FailureKind::Quota),
            (r#"{"error":{"code":"insufficient_quota"}}"#, FailureKind::Quota),
            (r#"{"error":{"type":"authentication_error"}}"#, FailureKind::Auth),
            (r#"{"error":{"type":"overloaded_error"}}"#, FailureKind::Network),
            ("Error: connect ECONNREFUSED 127.0.0.1:443", FailureKind::Network),
            ("HTTP 401: Unauthorized", FailureKind::Auth),
            ("status=429", FailureKind::Quota),
            ("사용량 한도에 도달했어요", FailureKind::Quota),
        ] {
            assert_eq!(classify_failure(text), kind, "{text}");
        }
    }

    #[test]
    fn version_timeouts_are_not_classified_as_network_failures() {
        let failure = version_failure(VersionError::TimedOut);
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(failure.hint, "버전 확인이 시간 초과됐어요");
        assert_eq!(version_failure(VersionError::Other("network connection failed".into())).kind, FailureKind::Network);
    }

    #[test]
    fn inherited_pipe_handles_cannot_block_output_collection() {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let (complete, completed) = mpsc::channel();
        std::thread::spawn(move || {
            complete.send(collect_output(vec![receiver], Duration::from_millis(25))).ok();
        });
        assert_eq!(completed.recv_timeout(Duration::from_secs(1)).unwrap(), "");
        drop(sender);
    }

    #[test]
    fn version_output_is_drained_while_the_child_runs() {
        #[cfg(windows)]
        let mut noisy = Command::new("powershell.exe");
        #[cfg(windows)]
        noisy.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Out.Write('x' * 262144); [Console]::Error.Write('y' * 262144)",
        ]);
        #[cfg(not(windows))]
        let mut noisy = Command::new("sh");
        #[cfg(not(windows))]
        noisy.args(["-c", "head -c 262144 /dev/zero; head -c 262144 /dev/zero >&2"]);
        let output = run_version(noisy, Duration::from_secs(5)).unwrap();
        assert_eq!(output.len(), 2 * CAPTURE_MAX);
    }

    fn stdout_fixture(bytes: usize, exit_code: u8) -> Command {
        #[cfg(windows)]
        {
            let mut cmd = Command::new("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("[Console]::Out.Write('x' * {bytes}); [Console]::Error.Write('warning'); exit {exit_code}"),
            ]);
            cmd
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &format!("head -c {bytes} /dev/zero; printf warning >&2; exit {exit_code}")]);
            cmd
        }
    }

    #[test]
    fn stdout_lookup_preserves_large_output_and_excludes_stderr() {
        let bytes = 1024 * 1024;
        let output = stdout_within(stdout_fixture(bytes, 0), Duration::from_secs(5), 2 * bytes).unwrap();
        assert_eq!(output.len(), bytes);
        assert!(!output.contains("warning"));
    }

    #[test]
    fn stdout_lookup_rejects_failure_and_oversized_output() {
        assert!(stdout_within(stdout_fixture(128, 7), Duration::from_secs(5), 1024).is_none());
        assert!(stdout_within(stdout_fixture(128 * 1024, 0), Duration::from_secs(5), 1024).is_none());
    }

    #[test]
    fn stdout_lookup_enforces_deadline() {
        #[cfg(windows)]
        let mut cmd = Command::new("powershell.exe");
        #[cfg(windows)]
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 5"]);
        #[cfg(not(windows))]
        let mut cmd = Command::new("sleep");
        #[cfg(not(windows))]
        cmd.arg("5");
        let started = Instant::now();
        assert!(stdout_within(cmd, Duration::from_millis(50), 1024).is_none());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn version_probe_captures_output_and_enforces_its_deadline() {
        #[cfg(windows)]
        let mut echo = Command::new("cmd.exe");
        #[cfg(windows)]
        echo.args(["/D", "/C", "echo local-version"]);
        #[cfg(not(windows))]
        let mut echo = Command::new("sh");
        #[cfg(not(windows))]
        echo.args(["-c", "echo local-version"]);
        assert_eq!(run_version(echo, Duration::from_secs(2)).unwrap(), "local-version");
        #[cfg(windows)]
        let mut slow = Command::new("powershell.exe");
        #[cfg(windows)]
        slow.args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 5"]);
        #[cfg(not(windows))]
        let mut slow = Command::new("sleep");
        #[cfg(not(windows))]
        slow.arg("5");
        let started = Instant::now();
        assert_eq!(run_version(slow, Duration::from_millis(50)).unwrap_err(), VersionError::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn path_search_requires_a_real_file_and_respects_directory_order() {
        let dir = std::env::temp_dir().join(format!("ai-graph-health-{}", super::super::new_token()));
        std::fs::create_dir_all(dir.join("first")).unwrap();
        std::fs::create_dir_all(dir.join("second")).unwrap();
        let expected = dir.join("second").join("test-cli.cmd");
        std::fs::write(&expected, "version").unwrap();
        let paths = || [dir.join("first"), dir.join("second")].into_iter();
        assert_eq!(find_in("test-cli", paths(), &[".exe".into(), ".cmd".into()]), Some(expected));
        assert!(find_in("missing", paths(), &[".exe".into()]).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn installers_folders_are_searched_after_the_path() {
        let dirs = |rt| installed_dirs(rt, Some("/home/me".into()), None);
        for rt in Runtime::ALL {
            assert_eq!(dirs(rt), vec![PathBuf::from("/home/me").join(".local").join("bin")]);
        }
        let windows = |rt| installed_dirs(rt, Some("home".into()), Some("local".into()));
        let bin = |parts: &[&str]| parts.iter().collect::<PathBuf>();
        assert_eq!(windows(Runtime::ClaudeCli), vec![bin(&["home", ".local", "bin"])]);
        assert_eq!(windows(Runtime::CodexCli)[0], bin(&["local", "Programs", "OpenAI", "Codex", "bin"]));
        assert_eq!(windows(Runtime::Agy)[0], bin(&["local", "agy", "bin"]));
        assert!(installed_dirs(Runtime::Agy, None, None).is_empty());
    }

    #[test]
    fn a_login_is_needed_only_when_the_cli_says_so_clearly() {
        use LoginState::{Needed, Ready, Unknown};
        let (claude, codex, agy) = (Runtime::ClaudeCli, Runtime::CodexCli, Runtime::Agy);
        for (rt, code, output, want) in [
            (claude, 0, "{\n  \"loggedIn\": true,\n  \"authMethod\": \"claude.ai\"\n}\n", Ready),
            (claude, 1, "{\"loggedIn\": false}", Needed),
            (claude, 1, "Error: config is not readable", Unknown),
            // An older version without the command.
            (claude, 1, "error: unknown command 'auth'", Unknown),
            (claude, 0, "{\"loggedIn\": false}", Unknown),
            (codex, 0, "Logged in using ChatGPT", Ready),
            (codex, 1, "Not logged in", Needed),
            (codex, 1, "Error checking login status: permission denied", Unknown),
            (agy, 0, "Signed in as someone", Ready),
            (agy, 1, "You are not signed in", Needed),
            (agy, 1, "dial tcp: no such host", Unknown),
            (agy, 2, "not signed in", Unknown),
        ] {
            assert_eq!(classify_login(rt, Some(code), output, false), want, "{rt:?} {code} {output}");
        }
        assert_eq!(classify_login(codex, None, "Not logged in", false), Unknown, "killed");
        assert_eq!(classify_login(codex, Some(1), "Not logged in", true), Unknown, "an API key works too");
        assert_eq!(classify_login(agy, Some(1), "not signed in", true), Unknown);
    }

    #[test]
    fn lookups_share_a_cli_and_an_install_has_it_alone() {
        let dir = std::env::temp_dir().join(format!("ai-graph-locks-{}", super::super::new_token()));
        let rt = Runtime::CodexCli;
        let lookups = (use_cli_in(&dir, rt).unwrap(), use_cli_in(&dir, rt).unwrap());
        assert!(lock_cli(&dir, rt).is_err());
        assert!(lock_cli(&dir, Runtime::Agy).is_ok(), "another CLI is free");
        drop(lookups);
        let install = lock_cli(&dir, rt).unwrap_or_else(|error| {
            #[cfg(target_os = "linux")]
            let details = {
                use std::os::unix::fs::MetadataExt;
                let path = dir.join(format!("{}.lock", program(rt)));
                let inode = std::fs::metadata(&path).unwrap().ino();
                let suffix = format!(":{inode}");
                let locks = std::fs::read_to_string("/proc/locks").unwrap_or_default();
                let owners: Vec<_> =
                    locks.lines().filter(|line| line.split_whitespace().any(|part| part.ends_with(&suffix))).collect();
                format!("path={path:?}, inode={inode}, owners={owners:?}")
            };
            #[cfg(not(target_os = "linux"))]
            let details = format!("path={dir:?}");
            panic!("install lock remained busy after both lookups dropped: {error:?}; {details}");
        });
        assert!(use_cli_in(&dir, rt).is_err());
        drop(install);
        assert!(use_cli_in(&dir, rt).is_ok());
        std::fs::remove_dir_all(&dir).ok();
        // A folder that can't be made blocks nothing.
        let file = std::env::temp_dir().join(format!("ai-graph-locks-{}", super::super::new_token()));
        std::fs::write(&file, "").unwrap();
        assert!(lock_cli(&file, rt).is_ok());
        std::fs::remove_file(&file).ok();
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_cli_lock_releases_it_while_a_forked_child_keeps_its_descriptor() {
        let dir = std::env::temp_dir().join(format!("wovi-fork-lock-{}", super::super::new_token()));
        let rt = Runtime::CodexCli;
        let lookups = (use_cli_in(&dir, rt).unwrap(), use_cli_in(&dir, rt).unwrap());
        let mut pipe = [0; 2];
        assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            // Only async-signal-safe libc calls run in the child before _exit.
            unsafe {
                libc::close(pipe[1]);
                let mut byte = 0u8;
                libc::read(pipe[0], std::ptr::addr_of_mut!(byte).cast(), 1);
                libc::_exit(0);
            }
        }
        unsafe {
            libc::close(pipe[0]);
        }
        drop(lookups);
        let install = lock_cli(&dir, rt);
        unsafe {
            libc::write(pipe[1], b"x".as_ptr().cast(), 1);
            libc::close(pipe[1]);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert!(install.is_ok(), "a child descriptor must not retain a finished lookup's lock");
        drop(install);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_report_of_an_older_backend_offers_nothing() {
        let old = r#"{"checked_ms":1,"workdirs":[],"runtimes":[{"runtime":"CodexCli","path":null,"version":"1",
            "status":"available","failure_kind":null,"hint":null,"diagnostic":null}]}"#;
        let report: HealthReport = serde_json::from_str(old).unwrap();
        assert!(report.actions.is_empty());
        let h = &report.runtimes[0];
        assert!(h.login == LoginState::Unknown && h.job.is_none() && h.install.is_empty());
        let newer = r#"{"kind":"update","state":"something-new"}"#;
        assert_eq!(serde_json::from_str::<CliJob>(newer).unwrap().state, crate::runtime::cli_jobs::JobState::Unknown);
    }

    /// docs/security-gaps-spec.md test 16: an older backend sends no guards, a newer one may
    /// send states and fields this app doesn't know.
    #[test]
    fn guards_from_an_older_or_newer_backend_still_read() {
        let old = r#"{"runtime":"CodexCli","path":null,"version":"1","status":"available","failure_kind":null,
            "hint":null,"diagnostic":null}"#;
        assert_eq!(serde_json::from_str::<RuntimeHealth>(old).unwrap().guards, None);
        let newer = r#"{"runtime":"CodexCli","path":null,"version":"1","status":"available","failure_kind":null,
            "hint":null,"diagnostic":null,"guards":{"store_read":"ok","web_off":"half-way","later":1}}"#;
        let guards = serde_json::from_str::<RuntimeHealth>(newer).unwrap().guards.unwrap();
        assert_eq!(
            guards,
            Guards {
                store_read: GuardState::Ok,
                web_off: GuardState::Unknown,
                apps_off: GuardState::Unknown,
                cannot_check: false,
                net_on: false,
            }
        );
        let sent = serde_json::to_value(Guards { store_read: GuardState::Unsupported, ..Guards::default() }).unwrap();
        assert_eq!(sent["store_read"], "unsupported");
        assert_eq!(sent["cannot_check"], false);
    }

    /// A lookup that times out ends what it started too, not only the program (3.3).
    #[cfg(unix)]
    #[test]
    fn a_timed_out_lookup_ends_what_it_started() {
        let dir = std::env::temp_dir().join(format!("aig-probe-group-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("sleep 30 & echo $! > \"$1\"; wait").arg("sh").arg(&pid_file);
        // Long enough for the shell to write the pid file in a loaded test run.
        assert_eq!(run_probe(cmd, Duration::from_secs(2)).unwrap_err(), VersionError::TimedOut);
        let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while super::super::proc::pid_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let alive = super::super::proc::pid_alive(pid);
        if alive {
            // SAFETY: only sends a signal to the process this test started.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        std::fs::remove_dir_all(&dir).ok();
        assert!(!alive, "the child's child ended with it");
    }
}
