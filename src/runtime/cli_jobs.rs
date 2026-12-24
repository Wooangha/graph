//! Installing and updating the agent CLIs from the app. The backend runs it, so this PC and SSH
//! machines work the same, and every command is fixed here: a client only names the CLI.
//!
//! A job holds new turns of its CLI in every graph, lets the running ones finish, then runs the
//! vendor's installer or the CLI's own `update`. It is done when the CLI answers `--version`,
//! whatever the exit code was. The job's process is deliberately not tied to this one: killing
//! an installer halfway can leave a broken CLI.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::cli::{TurnFile, write_private};
use super::health::{self, Busy};
use super::scheduler::configure_no_window;
use super::slots::{Hold, RuntimeSlots};
use crate::model::Runtime;

/// What this backend can do, for `HealthReport::actions`.
pub const ACTIONS: [&str; 2] = ["install", "update"];

/// Longest an installer or updater may run.
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
/// Longest wait for a version or usage lookup of this app that is already running the CLI.
const LOCK_TIMEOUT: Duration = Duration::from_secs(60);
/// How much of the job's output is kept (its end), in characters.
const OUTPUT_MAX: usize = 4000;
/// A job that ended well is shown this long.
const SHOW_DONE: Duration = Duration::from_secs(600);
/// Starts the error of a program that isn't there.
const NOT_STARTED: &str = "실행하지 못했어요";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobKind {
    Install,
    Update,
}

impl JobKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "설치",
            Self::Update => "업데이트",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobState {
    /// Running turns of this CLI have to finish first. The only state that can be cancelled.
    Waiting,
    Running,
    Done,
    /// The update ended well and the version is the same.
    Unchanged,
    Failed,
    /// The backend went away while it ran.
    Interrupted,
    /// From a newer backend.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CliJob {
    pub kind: JobKind,
    #[serde(default)]
    pub state: JobState,
    /// The version before and after.
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    /// The end of what the installer or updater printed.
    #[serde(default)]
    pub output: String,
    /// The agents whose turns have to finish first.
    #[serde(default)]
    pub waiting_for: Vec<String>,
    #[serde(skip)]
    ended: Option<Instant>,
}

impl CliJob {
    fn new(kind: JobKind, state: JobState) -> Self {
        Self {
            kind,
            state,
            from: None,
            to: None,
            error: None,
            output: String::new(),
            waiting_for: Vec::new(),
            ended: None,
        }
    }

    pub fn active(&self) -> bool {
        matches!(self.state, JobState::Waiting | JobState::Running)
    }
}

/// Where the CLIs and their installers are; tests point it at fake ones.
pub struct Sources {
    pub locate: Box<dyn Fn(Runtime) -> Option<PathBuf> + Send + Sync>,
    pub script_url: Box<dyn Fn(Runtime) -> String + Send + Sync>,
    /// The CLI in the folder its vendor's installer uses, whatever else is on PATH.
    pub installed: Box<dyn Fn(Runtime) -> Option<PathBuf> + Send + Sync>,
    /// Where the lock files are that keep a job and this app's lookups apart.
    pub locks: PathBuf,
    pub timeout: Duration,
}

impl Default for Sources {
    fn default() -> Self {
        // A test that forgets its fakes must not touch the real CLIs of whoever runs it.
        if cfg!(test) {
            return Self {
                locate: Box::new(|_| None),
                installed: Box::new(|_| None),
                script_url: Box::new(|_| "http://127.0.0.1:9/none".into()),
                locks: std::env::temp_dir().join("aig-test-no-locks"),
                timeout: Duration::from_secs(5),
            };
        }
        Self {
            locate: Box::new(health::executable),
            installed: Box::new(health::installed_executable),
            script_url: Box::new(|rt| installer(rt, cfg!(windows)).0.to_string()),
            locks: health::locks_dir(),
            timeout: JOB_TIMEOUT,
        }
    }
}

/// The vendor's install script and the program that runs it.
fn installer(runtime: Runtime, windows: bool) -> (&'static str, &'static str) {
    match (runtime, windows) {
        (Runtime::ClaudeCli, false) => ("https://claude.ai/install.sh", "bash"),
        (Runtime::CodexCli, false) => ("https://chatgpt.com/codex/install.sh", "sh"),
        (Runtime::Agy, false) => ("https://antigravity.google/cli/install.sh", "bash"),
        (Runtime::ClaudeCli, true) => ("https://claude.ai/install.ps1", "powershell"),
        (Runtime::CodexCli, true) => ("https://chatgpt.com/codex/install.ps1", "powershell"),
        (Runtime::Agy, true) => ("https://antigravity.google/cli/install.ps1", "powershell"),
    }
}

/// The install as the vendor writes it, to show and to copy. The job downloads the same script
/// to a file first, so a broken download never runs.
pub fn install_command(runtime: Runtime, windows: bool) -> String {
    let (url, shell) = installer(runtime, windows);
    if windows { format!("irm {url} | iex") } else { format!("curl -fsSL {url} | {shell}") }
}

#[derive(Default)]
struct Inner {
    jobs: HashMap<Runtime, CliJob>,
    cancelled: Vec<Runtime>,
    /// The process of each running job and when the job began (Unix ms).
    processes: HashMap<Runtime, (Option<u32>, i64)>,
    /// The backend is stopping: nothing may start any more.
    closing: bool,
}

/// A running job on disk, for a backend that starts after a crash.
#[derive(Serialize, Deserialize)]
struct Record {
    job: CliJob,
    pid: Option<u32>,
    started_ms: i64,
}

pub struct CliJobs {
    root: PathBuf,
    slots: Arc<RuntimeSlots>,
    sources: Sources,
    inner: Mutex<Inner>,
}

fn interrupted(inner: &mut Inner, runtime: Runtime) {
    if let Some(job) = inner.jobs.get_mut(&runtime) {
        job.state = JobState::Interrupted;
        job.error = Some(format!("백엔드가 꺼져서 {}가 중단됐어요", job.kind.label()));
    }
}

/// The card shows the new version and login state, without the usual wait between scans. A scan
/// that can't start must not keep a job from ending.
fn rescan() {
    if !cfg!(test) {
        std::panic::catch_unwind(health::rescan_now).ok();
    }
}

impl CliJobs {
    /// The file that runs `runtime` on this machine, as this backend finds it (tests: their fakes).
    pub fn locate(&self, runtime: Runtime) -> Option<PathBuf> {
        (self.sources.locate)(runtime)
    }

    /// [`health::use_cli`] with this backend's lock files.
    pub fn use_cli(&self, runtime: Runtime) -> Result<health::CliLock, health::Busy> {
        health::use_cli_in(&self.sources.locks, runtime)
    }

    /// Held as by an install or update.
    #[cfg(test)]
    pub fn lock_cli_for_test(&self, runtime: Runtime) -> health::CliLock {
        health::lock_cli(&self.sources.locks, runtime).unwrap()
    }

    pub fn new(root: &Path, slots: Arc<RuntimeSlots>, sources: Sources) -> Arc<Self> {
        let jobs = Arc::new(Self { root: root.to_path_buf(), slots, sources, inner: Mutex::default() });
        // Written while a job runs and removed when it ends: what is still there was cut off.
        let left: HashMap<Runtime, Record> =
            std::fs::read(jobs.record()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut inner = jobs.inner();
        let mut orphans = false;
        for (rt, Record { job, pid, started_ms }) in left {
            // The installer outlives a crashed backend: turns wait for it here too. Not for longer
            // than a job may take, as its process id may belong to something else by now.
            let limit = jobs.sources.timeout.as_millis() as i64;
            let left_ms = (started_ms + limit - chrono::Utc::now().timestamp_millis()).clamp(0, limit);
            let alive = pid.filter(|pid| left_ms > 0 && super::proc::pid_alive(*pid));
            inner.jobs.insert(rt, CliJob { state: JobState::Running, ..job });
            let Some(pid) = alive else {
                interrupted(&mut inner, rt);
                continue;
            };
            orphans = true;
            inner.processes.insert(rt, (Some(pid), started_ms));
            let hold = jobs.slots.hold(rt);
            let (jobs, until) = (jobs.clone(), Instant::now() + Duration::from_millis(left_ms as u64));
            std::thread::spawn(move || jobs.wait_for_orphan(rt, pid, until, hold));
        }
        jobs.write_record(&inner);
        if !orphans {
            std::fs::remove_dir_all(jobs.files()).ok();
        }
        drop(inner);
        jobs
    }

    /// Keeps `runtime` held until the installer that a crashed backend left behind is gone.
    fn wait_for_orphan(&self, runtime: Runtime, pid: u32, until: Instant, hold: Hold) {
        let mut lock = None;
        while super::proc::pid_alive(pid) && Instant::now() < until {
            // The first health scan of this backend may have the CLI for a moment.
            lock = lock.or_else(|| health::lock_cli(&self.sources.locks, runtime).ok());
            std::thread::sleep(Duration::from_millis(200));
        }
        drop(lock);
        rescan();
        let mut inner = self.inner();
        interrupted(&mut inner, runtime);
        inner.processes.remove(&runtime);
        self.write_record(&inner);
        drop(hold);
    }

    fn record(&self) -> PathBuf {
        self.root.join("cli-jobs.json")
    }

    /// The downloaded script and the output of a running job.
    fn files(&self) -> PathBuf {
        self.root.join("cli-install")
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The running job, or how the last one ended.
    pub fn get(&self, runtime: Runtime) -> Option<CliJob> {
        let job = self.inner().jobs.get(&runtime).cloned()?;
        let well = matches!(job.state, JobState::Done | JobState::Unchanged);
        (!well || job.ended.is_none_or(|t| t.elapsed() < SHOW_DONE)).then_some(job)
    }

    /// Starts a job; one at a time per CLI.
    pub fn start(self: &Arc<Self>, runtime: Runtime, kind: JobKind) -> Result<(), String> {
        let mut inner = self.inner();
        if inner.closing {
            return Err("백엔드가 종료되는 중이에요".into());
        }
        if inner.jobs.get(&runtime).is_some_and(CliJob::active) {
            return Err(format!("{}는 이미 설치하거나 업데이트하는 중이에요", runtime.label()));
        }
        let exe = (self.sources.locate)(runtime);
        if kind == JobKind::Update && exe.is_none() {
            return Err(format!("{} CLI가 설치되어 있지 않아요", runtime.label()));
        }
        inner.cancelled.retain(|r| *r != runtime);
        inner.jobs.insert(runtime, CliJob::new(kind, JobState::Waiting));
        // Held before this call returns, so no turn slips in after the click. Released with the
        // thread, whatever happens to it.
        let hold = self.slots.hold(runtime);
        let jobs = self.clone();
        let started = std::thread::Builder::new().spawn(move || jobs.run(runtime, kind, exe, hold));
        if let Err(e) = started {
            inner.jobs.remove(&runtime);
            return Err(format!("작업을 시작하지 못했어요: {e}"));
        }
        Ok(())
    }

    /// Gives up a job that is still waiting for turns. A running one is never killed by hand.
    pub fn cancel(&self, runtime: Runtime) -> Result<(), String> {
        let mut inner = self.inner();
        match inner.jobs.get(&runtime).map(|j| j.state) {
            Some(JobState::Waiting) => {
                inner.cancelled.push(runtime);
                Ok(())
            }
            Some(JobState::Running) => Err("이미 실행 중이라 취소할 수 없어요. 끝날 때까지 기다려 주세요".into()),
            _ => Err("취소할 작업이 없어요".into()),
        }
    }

    /// Called before the backend stops: refused while an installer or updater runs. Afterwards no
    /// job can start, and waiting ones are dropped.
    pub fn close(&self) -> Result<(), String> {
        let mut inner = self.inner();
        let busy = inner.jobs.iter().find(|(_, j)| j.state == JobState::Running);
        if let Some((rt, job)) = busy {
            let (cli, what) = (rt.label(), job.kind.label());
            return Err(format!(
                "{cli} CLI {what}가 진행 중이라 지금은 백엔드를 끄거나 업데이트할 수 없어요. 끝난 뒤 다시 시도해 주세요"
            ));
        }
        inner.closing = true;
        Ok(())
    }

    fn run(&self, runtime: Runtime, kind: JobKind, exe: Option<PathBuf>, hold: Hold) {
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.work(runtime, kind, exe.as_deref())))
            .unwrap_or_else(|_| Some(Err("예상하지 못한 오류가 났어요".into())));
        if end.is_some() {
            rescan();
        }
        let mut inner = self.inner();
        inner.processes.remove(&runtime);
        match end {
            // Cancelled, or the backend is stopping: as if it was never asked for.
            None => {
                inner.jobs.remove(&runtime);
            }
            Some(end) => {
                if let Some(job) = inner.jobs.get_mut(&runtime) {
                    match end {
                        Ok((state, to)) => (job.state, job.to) = (state, Some(to)),
                        Err(e) => (job.state, job.error) = (JobState::Failed, Some(e)),
                    }
                    job.ended = Some(Instant::now());
                }
                self.write_record(&inner);
            }
        }
        // Released under the same lock, so the hold of a job started right after isn't undone.
        drop(hold);
    }

    /// `None` if the job was given up before it ran.
    #[allow(clippy::type_complexity)]
    fn work(&self, runtime: Runtime, kind: JobKind, exe: Option<&Path>) -> Option<Result<(JobState, String), String>> {
        let given_up = || {
            let inner = self.inner();
            inner.closing || inner.cancelled.contains(&runtime)
        };
        while self.slots.running(runtime) > 0 {
            if given_up() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let deadline = Instant::now() + LOCK_TIMEOUT;
        let _alone = loop {
            if given_up() {
                return None;
            }
            match health::lock_cli(&self.sources.locks, runtime) {
                Ok(lock) => break lock,
                Err(Busy) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                Err(Busy) => {
                    return Some(Err(
                        "다른 확인 작업이나 로그인이 이 CLI를 쓰고 있어요. 잠시 후 다시 시도해 주세요".into()
                    ));
                }
            }
        };
        let before = exe.and_then(|exe| health::version_after_install(exe).ok());
        // It was only slow to answer when it was checked: a second copy would not help.
        if kind == JobKind::Install
            && let Some(v) = before
        {
            return Some(Ok((JobState::Unchanged, v)));
        }
        {
            let mut inner = self.inner();
            if inner.closing || inner.cancelled.contains(&runtime) {
                return None;
            }
            if let Some(job) = inner.jobs.get_mut(&runtime) {
                (job.state, job.from) = (JobState::Running, before.clone());
            }
            inner.processes.insert(runtime, (None, chrono::Utc::now().timestamp_millis()));
            self.write_record(&inner);
        }
        let ran = match (kind, exe) {
            (JobKind::Update, Some(exe)) => {
                let mut cmd = Command::new(exe);
                cmd.arg("update");
                self.run_command(runtime, cmd)
            }
            (JobKind::Update, None) => Err("CLI를 찾지 못했어요".into()),
            (JobKind::Install, _) => self.install(runtime),
        };
        // An update changes the file it was given; an install may put it somewhere new.
        let now = match kind {
            JobKind::Update => exe.map(Path::to_path_buf),
            JobKind::Install => (self.sources.locate)(runtime),
        };
        let after = match now {
            Some(exe) => health::version_after_install(&exe).map_err(|e| {
                // Turns run the first one on PATH, so a good copy behind a broken one is no use yet.
                let good = (self.sources.installed)(runtime).filter(|new| kind == JobKind::Install && *new != exe);
                match good.filter(|new| health::version_after_install(new).is_ok()) {
                    Some(new) => format!(
                        "{}에 설치했지만, PATH에서 먼저 찾는 {}가 실행되지 않아요. 그 파일을 지우고 다시 점검해 주세요",
                        new.display(),
                        exe.display()
                    ),
                    None => format!("CLI가 실행되지 않아요: {e}"),
                }
            }),
            None => Err("설치한 CLI를 찾지 못했어요".into()),
        };
        Some(match (ran, after) {
            (Ok(()), Ok(v)) if kind == JobKind::Update && before.as_ref() == Some(&v) => Ok((JobState::Unchanged, v)),
            (Ok(()), Ok(v)) => Ok((JobState::Done, v)),
            // The version is what counts: it moved, or there was no CLI before. An update without a
            // version to compare with has only the exit code to go by.
            (Err(_), Ok(v)) if kind == JobKind::Install || before.as_ref().is_some_and(|b| *b != v) => {
                Ok((JobState::Done, v))
            }
            (Err(e), _) | (Ok(()), Err(e)) => Err(e),
        })
    }

    fn install(&self, runtime: Runtime) -> Result<(), String> {
        let url = (self.sources.script_url)(runtime);
        let ext = if cfg!(windows) { "ps1" } else { "sh" };
        let script = self.private_file(runtime, ext)?;
        self.download(runtime, &url, &script.0)?;
        check_script(&std::fs::read(&script.0).map_err(|e| format!("설치 스크립트를 읽지 못했어요: {e}"))?)?;
        self.run_command(runtime, script_command(&script.0, installer(runtime, cfg!(windows)).1))
    }

    fn download(&self, runtime: Runtime, url: &str, to: &Path) -> Result<(), String> {
        // HTTPS only, redirects included (tests serve their script on this PC).
        let proto = if cfg!(test) { "=http,https" } else { "=https" };
        let mut curl = Command::new("curl");
        curl.args(["-fsSL", "--proto", proto, "--connect-timeout", "15", "--max-time", "120", "-o"]);
        curl.arg(to).arg("--").arg(url);
        let got = match self.run_command(runtime, curl) {
            // Not found: this machine has no curl.
            Err(e) if e.starts_with(NOT_STARTED) => self.run_command(runtime, download_without_curl(url, to)),
            got => got,
        };
        got.map_err(|e| format!("설치 스크립트를 내려받지 못했어요: {e}"))
    }

    /// An empty file only this user can read, deleted when dropped.
    fn private_file(&self, runtime: Runtime, ext: &str) -> Result<TurnFile, String> {
        let dir = self.files();
        let path = dir.join(format!("{}-{}.{ext}", health::program(runtime), super::new_token()));
        write_private(&dir, &path, "").map_err(|e| format!("임시 파일을 만들지 못했어요: {e}"))?;
        Ok(TurnFile(path))
    }

    /// Runs `cmd` to its end and keeps the end of what it printed in the job. It prints to a
    /// file: a pipe would break under it if this process went away.
    fn run_command(&self, runtime: Runtime, mut cmd: Command) -> Result<(), String> {
        let log = self.private_file(runtime, "log")?;
        let open = || std::fs::OpenOptions::new().append(true).open(&log.0);
        let (out, err) = open().and_then(|f| Ok((f.try_clone()?, f))).map_err(|e| format!("임시 파일 오류: {e}"))?;
        cmd.current_dir(&self.root).env("CODEX_NON_INTERACTIVE", "1");
        cmd.stdin(Stdio::null()).stdout(out).stderr(err);
        // A PowerShell 7 parent leaves its own modules here. Windows PowerShell can't load them, and
        // `codex update` starts one.
        #[cfg(windows)]
        cmd.env_remove("PSModulePath");
        configure_no_window(&mut cmd);
        super::proc::tree_command(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("{NOT_STARTED}: {e}"))?;
        {
            let mut inner = self.inner();
            if let Some(process) = inner.processes.get_mut(&runtime) {
                process.0 = Some(child.id());
            }
            self.write_record(&inner);
        }
        let deadline = Instant::now() + self.sources.timeout;
        let result = loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break Ok(()),
                Ok(Some(status)) => break Err(format!("오류로 끝났어요 ({status})")),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                other => {
                    health::terminate(&mut child, Duration::from_secs(10));
                    break Err(match other {
                        Err(e) => e.to_string(),
                        _ => format!("{}분 안에 끝나지 않아서 멈췄어요", self.sources.timeout.as_secs().div_ceil(60)),
                    });
                }
            }
        };
        if let Some(job) = self.inner().jobs.get_mut(&runtime) {
            job.output = output_tail(&log.0);
        }
        result
    }

    /// Keeps running jobs on disk, so a crash shows as one.
    fn write_record(&self, inner: &Inner) {
        let record = |(rt, job): (&Runtime, &CliJob)| {
            let (pid, started_ms) = inner.processes.get(rt).copied().unwrap_or_default();
            (job.state == JobState::Running).then(|| (*rt, Record { job: job.clone(), pid, started_ms }))
        };
        let running: HashMap<_, _> = inner.jobs.iter().filter_map(record).collect();
        if running.is_empty() {
            std::fs::remove_file(self.record()).ok();
        } else if let Ok(bytes) = serde_json::to_vec(&running) {
            std::fs::write(self.record(), bytes).ok();
        }
    }
}

/// The end of a job's output as plain text: no terminal codes, and a progress bar that redraws
/// its line becomes separate lines.
fn output_tail(path: &Path) -> String {
    let mut bytes = Vec::new();
    let read = std::fs::File::open(path).and_then(|mut f| {
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(4 * OUTPUT_MAX as u64)))?;
        f.read_to_end(&mut bytes)
    });
    if read.is_err() {
        return String::new();
    }
    let text = plain_text(&String::from_utf8_lossy(&bytes));
    let skip = text.chars().count().saturating_sub(OUTPUT_MAX);
    text.chars().skip(skip).collect::<String>().trim().to_string()
}

fn plain_text(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // CSI (`ESC [ … letter`) and OSC (`ESC ] … BEL` or `ESC \`); others are one more character.
            '\u{1b}' => match chars.next() {
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' | '\n' => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// A proxy's error page or a cut-off answer must not be run.
fn check_script(bytes: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Err("내려받은 설치 스크립트가 비어 있어요".into());
    }
    if text.starts_with('<') || (cfg!(not(windows)) && !text.starts_with("#!")) {
        return Err("내려받은 파일이 설치 스크립트가 아니에요. 네트워크나 프록시를 확인해 주세요".into());
    }
    Ok(())
}

/// A PowerShell string.
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn powershell(script: &str) -> Command {
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"]);
    cmd.arg(format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; {script}"));
    cmd
}

fn script_command(path: &Path, shell: &str) -> Command {
    if cfg!(windows) {
        powershell(&format!("& {}; exit $LASTEXITCODE", ps_quote(&path.display().to_string())))
    } else {
        let mut cmd = Command::new(shell);
        cmd.arg(path);
        cmd
    }
}

fn download_without_curl(url: &str, to: &Path) -> Command {
    if cfg!(windows) {
        let (url, to) = (ps_quote(url), ps_quote(&to.display().to_string()));
        powershell(&format!(
            "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; \
             [Net.ServicePointManager]::SecurityProtocol = 'Tls12'; \
             Invoke-WebRequest -UseBasicParsing -TimeoutSec 120 -Uri {url} -OutFile {to}"
        ))
    } else {
        let mut cmd = Command::new("wget");
        cmd.args(["-q", "--timeout=30", "--tries=2", "-O"]).arg(to).arg("--").arg(url);
        cmd
    }
}

/// A CLI that only exists in a temp folder, steered by files next to it: `version` is what it
/// prints, `update` copies `new` over it, waits while `gate` exists and fails if `fail` does.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    #[cfg(windows)]
    const SCRIPT: &str = "@echo off\r\ncd /d \"%~dp0\"\r\nif \"%1\"==\"--version\" goto version\r\necho ran %*\r\n:wait\r\n\
        if exist gate (\r\n  ping -n 2 127.0.0.1 >nul\r\n  goto wait\r\n)\r\nif exist new copy /y new version >nul\r\n\
        if exist fail exit /b 3\r\nexit /b 0\r\n:version\r\nif not exist version exit /b 1\r\ntype version\r\n";
    #[cfg(not(windows))]
    const SCRIPT: &str = "#!/bin/sh\ncd \"$(dirname \"$0\")\"\nif [ \"$1\" = --version ]; then cat version; exit $?; fi\n\
        echo \"ran $*\"\nwhile [ -e gate ]; do sleep 0.1; done\nif [ -e new ]; then cp new version; fi\n\
        if [ -e fail ]; then exit 3; fi\n";

    pub(crate) struct FakeCli {
        pub dir: PathBuf,
    }

    impl FakeCli {
        /// Installed if it has a `version`.
        pub fn new(version: Option<&str>) -> Self {
            let dir = std::env::temp_dir().join(format!("aig fake cli's {}", crate::runtime::new_token()));
            std::fs::create_dir_all(dir.join("store")).unwrap();
            let cli = Self { dir };
            cli.put("parts", SCRIPT);
            if let Some(v) = version {
                cli.put("version", v);
                std::fs::copy(cli.dir.join("parts"), cli.exe()).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(cli.exe(), std::fs::Permissions::from_mode(0o700)).unwrap();
                }
            }
            cli
        }

        pub fn exe(&self) -> PathBuf {
            self.dir.join(if cfg!(windows) { "cli.cmd" } else { "cli" })
        }

        pub fn put(&self, name: &str, contents: &str) {
            std::fs::write(self.dir.join(name), contents).unwrap();
        }

        pub fn remove(&self, name: &str) {
            std::fs::remove_file(self.dir.join(name)).unwrap();
        }

        pub fn sources(&self, script_url: String) -> Sources {
            let exe = self.exe();
            Sources {
                locate: Box::new(move |_| exe.is_file().then(|| exe.clone())),
                script_url: Box::new(move |_| script_url.clone()),
                installed: Box::new(|_| None),
                locks: self.dir.join("locks"),
                timeout: Duration::from_secs(60),
            }
        }

        /// A script that installs this CLI, for the OS the test runs on.
        pub fn install_script(&self, version: &str) -> String {
            let dir = self.dir.display().to_string();
            if cfg!(windows) {
                let dir = ps_quote(&dir);
                format!(
                    "Set-Location -LiteralPath {dir}\nCopy-Item parts cli.cmd\n\
                     Set-Content version '{version}'\nWrite-Output \"installed $env:CODEX_NON_INTERACTIVE\"\n"
                )
            } else {
                let dir = dir.replace('\'', "'\\''");
                format!(
                    "#!/bin/sh\ncd '{dir}'\ncp parts cli\nchmod 700 cli\necho '{version}' > version\n\
                     echo \"installed $CODEX_NON_INTERACTIVE\"\n"
                )
            }
        }
    }

    /// `claude` for `/usage`: prints the file `report`, waits while `gate` exists and fails if
    /// `fail` does. It notes the folder it runs in (`cwd`) and what it was asked (`calls`).
    #[cfg(windows)]
    const USAGE: &str = "@echo off\r\nif \"%1\"==\"--version\" goto version\r\ncd > \"%~dp0cwd\"\r\n\
        cd /d \"%~dp0\"\r\necho %*>> calls\r\n:wait\r\nif exist gate (\r\n  ping -n 2 127.0.0.1 >nul\r\n  goto wait\r\n)\r\n\
        type report\r\nif exist fail exit /b 3\r\nexit /b 0\r\n:version\r\ntype \"%~dp0version\"\r\n";
    #[cfg(not(windows))]
    const USAGE: &str = "#!/bin/sh\nhere=$(dirname \"$0\")\nif [ \"$1\" = --version ]; then cat \"$here/version\"; exit; fi\n\
        pwd > \"$here/cwd\"\ncd \"$here\"\necho \"$*\" >> calls\nwhile [ -e gate ]; do sleep 0.1; done\ncat report\n\
        if [ -e fail ]; then exit 3; fi\n";

    pub(crate) fn usage_cli(version: &str, report: &str) -> FakeCli {
        let cli = FakeCli::new(Some(version));
        std::fs::write(cli.exe(), USAGE).unwrap();
        cli.put("report", report);
        cli
    }

    impl Drop for FakeCli {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeCli;
    use super::*;

    const RT: Runtime = Runtime::CodexCli;

    fn jobs_with(cli: &FakeCli, sources: Sources) -> (Arc<CliJobs>, Arc<RuntimeSlots>) {
        let slots = Arc::<RuntimeSlots>::default();
        (CliJobs::new(&cli.dir.join("store"), slots.clone(), sources), slots)
    }

    fn jobs(cli: &FakeCli) -> (Arc<CliJobs>, Arc<RuntimeSlots>) {
        jobs_with(cli, cli.sources("http://127.0.0.1:9/none".into()))
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits for the job to end and checks that turns may start again and nothing is left behind.
    fn end(jobs: &CliJobs, slots: &Arc<RuntimeSlots>) -> CliJob {
        wait_until("the job ends", || jobs.get(RT).is_some_and(|j| !j.active()));
        wait_until("the hold is released", || slots.try_acquire(RT).is_some());
        assert!(!jobs.record().exists());
        let files = std::fs::read_dir(jobs.files()).map_or(0, |d| d.count());
        assert_eq!(files, 0, "temp files are deleted");
        jobs.get(RT).unwrap()
    }

    #[test]
    fn an_update_is_judged_by_the_version_not_by_the_exit_code() {
        let cli = FakeCli::new(Some("1.0"));
        let (jobs, slots) = jobs(&cli);
        let update = || {
            jobs.start(RT, JobKind::Update).unwrap();
            end(&jobs, &slots)
        };
        let job = update();
        assert_eq!((job.state, job.to.as_deref()), (JobState::Unchanged, Some("1.0")), "{job:?}");
        cli.put("new", "1.1");
        let job = update();
        assert_eq!((job.state, job.from.as_deref(), job.to.as_deref()), (JobState::Done, Some("1.0"), Some("1.1")));
        assert_eq!(job.output, "ran update");
        // Failed, and nothing moved.
        cli.put("fail", "");
        let job = update();
        assert_eq!(job.state, JobState::Failed);
        assert!(job.error.is_some() && job.output == "ran update", "{job:?}");
        // A nonzero exit after the new version is in.
        cli.put("new", "1.2");
        assert_eq!(update().state, JobState::Done);
        // A CLI that doesn't start afterwards is a failure even with exit code 0.
        cli.remove("fail");
        cli.remove("new");
        cli.remove("version");
        assert_eq!(update().state, JobState::Failed);
    }

    #[test]
    fn an_update_waits_for_running_turns_and_can_be_cancelled_meanwhile() {
        let cli = FakeCli::new(Some("1.0"));
        cli.put("new", "2.0");
        let (jobs, slots) = jobs(&cli);
        let turn = slots.try_acquire(RT).unwrap();
        jobs.start(RT, JobKind::Update).unwrap();
        assert!(slots.try_acquire(RT).is_none(), "held as soon as it is asked for");
        assert!(slots.try_acquire(Runtime::ClaudeCli).is_some());
        assert!(jobs.start(RT, JobKind::Update).is_err(), "one job per CLI");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(jobs.get(RT).unwrap().state, JobState::Waiting);
        jobs.cancel(RT).unwrap();
        wait_until("cancelled", || jobs.get(RT).is_none());
        assert!(slots.try_acquire(RT).is_some(), "released together with the job");
        assert_eq!(std::fs::read_to_string(cli.dir.join("version")).unwrap(), "1.0");
        // Asked again, it runs once the turn is over.
        jobs.start(RT, JobKind::Update).unwrap();
        drop(turn);
        assert_eq!(end(&jobs, &slots).to.as_deref(), Some("2.0"));
        assert!(jobs.cancel(RT).is_err(), "nothing to cancel");
    }

    #[test]
    fn a_running_job_keeps_the_backend_up_and_a_waiting_one_does_not() {
        let cli = FakeCli::new(Some("1.0"));
        cli.put("gate", "");
        let (jobs, slots) = jobs(&cli);
        jobs.start(RT, JobKind::Update).unwrap();
        wait_until("it runs", || jobs.get(RT).unwrap().state == JobState::Running);
        wait_until("its process is on record", || {
            let records = std::fs::read(jobs.record()).ok();
            let records = records.and_then(|b| serde_json::from_slice::<HashMap<Runtime, Record>>(&b).ok());
            records.is_some_and(|r| r[&RT].pid.is_some())
        });
        assert!(jobs.cancel(RT).is_err());
        assert!(jobs.close().unwrap_err().contains("Codex"));
        assert!(health::use_cli_in(&jobs.sources.locks, RT).is_err(), "our own lookups keep away");
        // Another backend that starts now (after a crash) keeps turns away while the updater runs.
        let store = cli.dir.join("crashed");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::copy(jobs.record(), store.join("cli-jobs.json")).unwrap();
        let after_crash = || {
            let slots = Arc::<RuntimeSlots>::default();
            (CliJobs::new(&store, slots.clone(), cli.sources(String::new())), slots)
        };
        let (other, other_slots) = after_crash();
        assert_eq!(other.get(RT).unwrap().state, JobState::Running);
        assert!(other_slots.try_acquire(RT).is_none() && other.close().is_err());
        assert!(other.start(RT, JobKind::Update).is_err());
        let record = std::fs::read(other.record()).unwrap();
        cli.remove("gate");
        assert_eq!(end(&jobs, &slots).state, JobState::Unchanged);
        let job = end(&other, &other_slots);
        assert_eq!((job.state, job.kind), (JobState::Interrupted, JobKind::Update));
        assert!(job.error.unwrap().contains("중단"));
        // One that is already gone holds nothing.
        std::fs::write(other.record(), record).unwrap();
        let (gone, gone_slots) = after_crash();
        assert_eq!(gone.get(RT).unwrap().state, JobState::Interrupted);
        assert!(gone_slots.try_acquire(RT).is_some() && !gone.record().exists());

        let turn = slots.try_acquire(RT);
        jobs.start(RT, JobKind::Update).unwrap();
        jobs.close().unwrap();
        wait_until("dropped", || jobs.get(RT).is_none());
        assert!(jobs.start(RT, JobKind::Update).is_err());
        drop(turn);
    }

    #[test]
    fn a_job_that_hangs_is_stopped_and_releases_the_hold() {
        let cli = FakeCli::new(Some("1.0"));
        cli.put("gate", "");
        let (jobs, slots) = jobs_with(&cli, Sources { timeout: Duration::from_secs(2), ..cli.sources(String::new()) });
        jobs.start(RT, JobKind::Update).unwrap();
        let job = end(&jobs, &slots);
        assert_eq!(job.state, JobState::Failed);
        assert!(job.error.unwrap().contains("멈췄어요"));
    }

    #[test]
    fn a_job_waits_for_our_own_lookups() {
        let cli = FakeCli::new(Some("1.0"));
        let (jobs, slots) = jobs(&cli);
        let lookup = health::use_cli_in(&jobs.sources.locks, RT).unwrap();
        jobs.start(RT, JobKind::Update).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(jobs.get(RT).unwrap().state, JobState::Waiting);
        drop(lookup);
        assert_eq!(end(&jobs, &slots).state, JobState::Unchanged);
    }

    /// Serves `body` on this PC until dropped; returns its address.
    fn serve(status: u16, body: String) -> (Arc<tiny_http::Server>, String) {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}/install", server.server_addr());
        let s = server.clone();
        std::thread::spawn(move || {
            for request in s.incoming_requests() {
                request.respond(tiny_http::Response::from_string(body.clone()).with_status_code(status)).ok();
            }
        });
        (server, url)
    }

    fn install(status: u16, body: impl FnOnce(&FakeCli) -> String) -> CliJob {
        let cli = FakeCli::new(None);
        let (server, url) = serve(status, body(&cli));
        let (jobs, slots) = jobs_with(&cli, cli.sources(url));
        assert!(jobs.start(RT, JobKind::Update).is_err(), "nothing to update yet");
        jobs.start(RT, JobKind::Install).unwrap();
        let job = end(&jobs, &slots);
        server.unblock();
        assert_eq!(cli.exe().exists(), job.state == JobState::Done);
        job
    }

    #[test]
    fn an_install_downloads_the_script_and_runs_it_without_questions() {
        let job = install(200, |cli| cli.install_script("3.0"));
        assert_eq!((job.state, job.to.as_deref()), (JobState::Done, Some("3.0")), "{job:?}");
        assert_eq!(job.output, "installed 1");
    }

    #[test]
    fn a_working_cli_is_not_installed_again_and_a_broken_one_in_the_way_is_named() {
        // It was too slow for the check: nothing is downloaded.
        let cli = FakeCli::new(Some("1.0"));
        let (jobs1, slots1) = jobs(&cli);
        jobs1.start(RT, JobKind::Install).unwrap();
        let job = end(&jobs1, &slots1);
        assert_eq!((job.state, job.to.as_deref()), (JobState::Unchanged, Some("1.0")), "{job:?}");

        let (broken, good) = (FakeCli::new(Some("x")), FakeCli::new(Some("2.0")));
        broken.remove("version");
        let script = if cfg!(windows) { "Write-Output hello" } else { "#!/bin/sh\necho hello\n" };
        let (server, url) = serve(200, script.to_string());
        let new = good.exe();
        let (jobs2, slots2) =
            jobs_with(&broken, Sources { installed: Box::new(move |_| Some(new.clone())), ..broken.sources(url) });
        jobs2.start(RT, JobKind::Install).unwrap();
        let job = end(&jobs2, &slots2);
        server.unblock();
        assert_eq!(job.state, JobState::Failed);
        assert!(job.error.unwrap().contains(&broken.exe().display().to_string()));
    }

    #[test]
    fn a_failed_download_never_runs() {
        let job = install(500, |cli| cli.install_script("3.0"));
        assert_eq!(job.state, JobState::Failed);
        assert!(job.error.as_ref().unwrap().contains("내려받지") && job.output.contains("500"), "{job:?}");
        let job = install(200, |cli| format!("<!doctype html>\n{}", cli.install_script("3.0")));
        assert!(job.error.unwrap().contains("설치 스크립트가 아니"));
        let job = install(200, |_| String::new());
        assert!(job.error.unwrap().contains("비어"));
    }

    #[test]
    fn an_installer_that_puts_nothing_there_failed() {
        let ok = if cfg!(windows) { "Write-Output hello" } else { "#!/bin/sh\necho hello\n" };
        let job = install(200, |_| ok.to_string());
        assert_eq!((job.state, job.output.as_str()), (JobState::Failed, "hello"));
        assert!(job.error.unwrap().contains("찾지 못"));
    }

    #[test]
    fn installers_come_over_https_from_the_vendors() {
        for rt in Runtime::ALL {
            for windows in [false, true] {
                let (url, _) = installer(rt, windows);
                assert!(url.starts_with("https://") && url.ends_with(if windows { ".ps1" } else { ".sh" }));
                assert!(install_command(rt, windows).contains(url));
            }
        }
    }

    #[test]
    fn output_is_kept_as_plain_text_from_its_end() {
        assert_eq!(
            plain_text("\u{1b}[32mok\u{1b}[0m\r10%\r20%\r\n\u{1b}]0;title\u{7}끝\u{1b}]8;;x\u{1b}\\!"),
            "ok\n10%\n20%\n끝!"
        );
        let path = std::env::temp_dir().join(format!("aig-tail-{}", super::super::new_token()));
        std::fs::write(&path, format!("{}끝", "가".repeat(3 * OUTPUT_MAX))).unwrap();
        let tail = output_tail(&path);
        assert!(tail.chars().count() == OUTPUT_MAX && tail.ends_with("가끝"));
        std::fs::remove_file(&path).ok();
    }
}
