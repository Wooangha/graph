//! Cached CLI availability and actionable turn failure diagnostics.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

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
    } else if has(&[
        "quota",
        "rate limit",
        "rate limited",
        "rate_limit",
        "429",
        "usage limit",
        "session limit",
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkdirHealth {
    pub graph_id: String,
    pub node_id: u64,
    pub path: String,
    pub exists: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HealthReport {
    pub checked_ms: i64,
    pub runtimes: Vec<RuntimeHealth>,
    pub workdirs: Vec<WorkdirHealth>,
}

pub(super) fn program(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCli => "claude",
        Runtime::CodexCli => "codex",
        Runtime::Agy => "agy",
    }
}

fn find_in(name: &str, paths: impl Iterator<Item = PathBuf>, extensions: &[String]) -> Option<PathBuf> {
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

pub fn executable(runtime: Runtime) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // No bare name: an extensionless sh shim (npm installs one next to the .cmd) must not win.
    #[cfg(windows)]
    let extensions: Vec<String> = vec![".exe".into(), ".cmd".into(), ".bat".into(), ".com".into()];
    #[cfg(not(windows))]
    let extensions = vec![String::new()];
    find_in(program(runtime), std::env::split_paths(&path), &extensions).or_else(|| {
        if runtime != Runtime::Agy {
            return None;
        }
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("agy").join("bin");
        find_in("agy", std::iter::once(dir), &extensions)
    })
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

fn version_failure(error: VersionError) -> VersionFailure {
    match error {
        VersionError::TimedOut => VersionFailure {
            kind: FailureKind::Other,
            hint: "버전 확인이 시간 초과됐어요".into(),
            diagnostic: "CLI --version timed out".into(),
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
                    let keep = size.min(8192usize.saturating_sub(output.len()));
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

fn terminate_version(child: &mut Child) {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill.exe");
        cmd.args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_no_window(&mut cmd);
        if let Ok(mut killer) = cmd.spawn() {
            let deadline = Instant::now() + Duration::from_millis(500);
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
    child.wait().ok();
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

fn run_version(mut cmd: Command, timeout: Duration) -> Result<String, VersionError> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_no_window(&mut cmd);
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
                terminate_version(&mut child);
                return Err(match other {
                    Err(e) => VersionError::Other(e.to_string()),
                    _ => VersionError::TimedOut,
                });
            }
        }
    };
    // Descendants may retain pipe handles after the direct child exits. Never join indefinitely.
    let output = collect_output(readers, Duration::from_millis(200));
    if !status.success() {
        return Err(VersionError::Other(format!("{status}: {}", output.trim())));
    }
    Ok(output.lines().next().unwrap_or("").trim().to_string())
}

fn probe(runtime: Runtime) -> RuntimeHealth {
    let mut health = RuntimeHealth {
        runtime,
        path: None,
        version: None,
        status: "unavailable".into(),
        failure_kind: None,
        hint: None,
        diagnostic: None,
    };
    let result = match executable(runtime) {
        Some(path) => {
            health.path = Some(path.display().to_string());
            version(&path, Duration::from_secs(2)).map_err(version_failure)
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
        }
        Err(failure) => {
            health.failure_kind = Some(failure.kind);
            health.hint = Some(failure.hint);
            health.diagnostic = Some(failure.diagnostic);
        }
    }
    health
}

/// Starts one bounded background scan per backend process; reads never spawn a CLI.
pub fn cached() -> Arc<Mutex<HealthReport>> {
    static CACHE: OnceLock<Arc<Mutex<HealthReport>>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let report = Arc::new(Mutex::new(HealthReport {
                checked_ms: 0,
                runtimes: Runtime::ALL
                    .into_iter()
                    .map(|runtime| RuntimeHealth {
                        runtime,
                        path: None,
                        version: None,
                        status: "checking".into(),
                        failure_kind: None,
                        hint: None,
                        diagnostic: None,
                    })
                    .collect(),
                workdirs: Vec::new(),
            }));
            start_scan(report.clone());
            report
        })
        .clone()
}

/// Probes every CLI on background threads and stores the result in `report`.
fn start_scan(report: Arc<Mutex<HealthReport>>) {
    *LAST_SCAN.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    std::thread::spawn(move || {
        let runtimes = Runtime::ALL
            .into_iter()
            .map(|runtime| std::thread::spawn(move || probe(runtime)))
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|thread| thread.join().ok())
            .collect();
        let mut report = report.lock().unwrap_or_else(|e| e.into_inner());
        report.runtimes = runtimes;
        report.checked_ms = chrono::Utc::now().timestamp_millis();
    });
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
    let report = cached();
    let last = *LAST_SCAN.lock().unwrap_or_else(|e| e.into_inner());
    if !rescan_allowed(last, std::time::Instant::now()) {
        return false;
    }
    {
        let mut r = report.lock().unwrap_or_else(|e| e.into_inner());
        for h in &mut r.runtimes {
            *h = RuntimeHealth {
                runtime: h.runtime,
                path: None,
                version: None,
                status: "checking".into(),
                failure_kind: None,
                hint: None,
                diagnostic: None,
            };
        }
    }
    start_scan(report);
    true
}

/// How to get a runtime's CLI working: `(install command, login command, official docs)`. The
/// one source for the setup screen, the health card and the copied diagnostics. Commands are
/// the ones in each vendor's own docs; where the docs give none (agy), the command is empty and
/// only the official page is linked rather than guessing.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn install_help(runtime: Runtime) -> (&'static str, &'static str, &'static str) {
    match runtime {
        // Claude Code: npm package; running `claude` once starts the browser login.
        Runtime::ClaudeCli => (
            "npm install -g @anthropic-ai/claude-code",
            "claude",
            "https://docs.anthropic.com/en/docs/claude-code/setup",
        ),
        // Codex CLI: npm package with an explicit `codex login`.
        Runtime::CodexCli => ("npm install -g @openai/codex", "codex login", "https://github.com/openai/codex"),
        // Antigravity: installed from its own site; no command line is documented to copy.
        Runtime::Agy => ("", "", "https://antigravity.google/"),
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
        assert_eq!(output.len(), 16384);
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
}
