//! A shared, polling-friendly terminal session and Windows external terminal launcher.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const MAX_LINES: usize = 2_000;
const LINE_DRAIN: usize = 200;
const MAX_HISTORY: usize = 200;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermLineKind {
    Command,
    Stdout,
    Stderr,
    System,
}

#[derive(Clone, Debug)]
pub struct TermLine {
    #[allow(dead_code)] // Stable line IDs for callers; the drawer rebuilds by runner version.
    pub seq: u64,
    pub kind: TermLineKind,
    pub text: String,
}

struct TermState {
    cwd: PathBuf,
    running: bool,
    process: Option<Arc<Mutex<Child>>>,
    stop_requested: bool,
    lines: Vec<TermLine>,
    next_seq: u64,
    history: Vec<String>,
}

impl TermState {
    fn push_line(&mut self, kind: TermLineKind, text: String) {
        self.lines.push(TermLine { seq: self.next_seq, kind, text });
        self.next_seq += 1;
        if self.lines.len() > MAX_LINES {
            self.lines.drain(..LINE_DRAIN);
        }
    }

    fn remember(&mut self, command: &str) {
        if self.history.last().is_none_or(|last| last != command) {
            self.history.push(command.to_owned());
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }
    }
}

/// Clones share the working directory, process, output, history, and UI version.
/// Commands have closed stdin; interactive programs belong in an external terminal.
#[derive(Clone)]
pub struct TerminalRunner {
    state: Arc<Mutex<TermState>>,
    version: Arc<AtomicU64>,
}

impl TerminalRunner {
    pub fn new(cwd: PathBuf) -> Self {
        let cwd = directory_path(&cwd).unwrap_or(cwd);
        Self {
            state: Arc::new(Mutex::new(TermState {
                cwd,
                running: false,
                process: None,
                stop_requested: false,
                lines: Vec::new(),
                next_seq: 0,
                history: Vec::new(),
            })),
            version: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    pub fn cwd(&self) -> PathBuf {
        self.lock().cwd.clone()
    }

    /// Accepts an existing directory while idle. Relative paths use the app's cwd.
    pub fn set_cwd(&self, dir: PathBuf) {
        let Some(dir) = directory_path(&dir) else { return };
        let mut state = self.lock();
        if !state.running {
            state.cwd = dir;
            self.bump();
        }
    }

    pub fn is_running(&self) -> bool {
        self.lock().running
    }

    /// Returns the most recent lines in chronological order, with stable sequence IDs.
    pub fn snapshot(&self, max_lines: usize) -> (PathBuf, bool, Vec<TermLine>) {
        let state = self.lock();
        let start = state.lines.len().saturating_sub(max_lines);
        (state.cwd.clone(), state.running, state.lines[start..].to_vec())
    }

    pub fn run_command(&self, raw: &str) -> Result<(), String> {
        let command = raw.trim();
        if command.is_empty() {
            return Ok(());
        }

        // Serialize launch with stop/set_cwd and other submissions so there is never
        // a running session whose child has not yet been registered.
        let mut state = self.lock();
        if state.running {
            return Err("이미 실행 중인 명령이 있어요. 먼저 중지해 주세요.".into());
        }
        state.remember(command);
        state.push_line(TermLineKind::Command, command.to_owned());

        if command.eq_ignore_ascii_case("clear") || command.eq_ignore_ascii_case("cls") {
            state.lines.clear();
            self.bump();
            return Ok(());
        }
        if let Some(argument) = cd_argument(command) {
            match resolve_directory(&state.cwd, &argument) {
                Ok(dir) => {
                    state.cwd = dir;
                    let text = state.cwd.display().to_string();
                    state.push_line(TermLineKind::System, text);
                }
                Err(error) => state.push_line(TermLineKind::Stderr, error),
            }
            self.bump();
            return Ok(());
        }

        let mut shell = shell_command(command);
        shell.current_dir(&state.cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match shell.spawn() {
            Ok(child) => child,
            Err(error) => {
                let message = format!("명령을 실행하지 못했어요: {error}");
                state.push_line(TermLineKind::Stderr, message.clone());
                self.bump();
                return Err(message);
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let process = Arc::new(Mutex::new(child));
        state.process = Some(process.clone());
        state.running = true;
        state.stop_requested = false;
        self.bump();
        drop(state);

        let stdout_thread = stdout.map(|pipe| self.spawn_reader(pipe, TermLineKind::Stdout));
        let stderr_thread = stderr.map(|pipe| self.spawn_reader(pipe, TermLineKind::Stderr));
        let runner = self.clone();
        thread::spawn(move || runner.supervise(process, stdout_thread, stderr_thread));
        Ok(())
    }

    /// Requests termination of the shell and, on Windows, all of its descendants.
    /// The supervisor keeps the session running until both output streams drain.
    pub fn stop(&self) {
        let process = {
            let mut state = self.lock();
            if state.stop_requested {
                return;
            }
            let Some(process) = state.process.clone() else { return };
            state.stop_requested = true;
            state.push_line(TermLineKind::System, "■ 중지됨".into());
            self.bump();
            process
        };

        let mut child = process.lock().unwrap_or_else(|error| error.into_inner());
        // Check under the child lock so a reaped PID can never be killed after reuse.
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill.exe")
                .args(["/F", "/T", "/PID"])
                .arg(child.id().to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        let _ = child.kill();
    }

    /// Clears output without changing the working directory, process, or history.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn clear(&self) {
        self.lock().lines.clear();
        self.bump();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn history_prev(&self, cursor: &mut Option<usize>) -> Option<String> {
        let state = self.lock();
        if state.history.is_empty() {
            *cursor = None;
            return None;
        }
        let index =
            cursor.map_or(state.history.len() - 1, |index| index.saturating_sub(1).min(state.history.len() - 1));
        *cursor = Some(index);
        Some(state.history[index].clone())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn history_next(&self, cursor: &mut Option<usize>) -> Option<String> {
        let state = self.lock();
        let index = (*cursor)?;
        if state.history.is_empty() {
            *cursor = None;
            return None;
        }
        let next = index.saturating_add(1);
        if next >= state.history.len() {
            *cursor = None;
            Some(String::new())
        } else {
            *cursor = Some(next);
            Some(state.history[next].clone())
        }
    }

    fn lock(&self) -> MutexGuard<'_, TermState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn bump(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    fn push_line(&self, kind: TermLineKind, text: String) {
        self.lock().push_line(kind, text);
        self.bump();
    }

    fn spawn_reader(&self, pipe: impl Read + Send + 'static, kind: TermLineKind) -> JoinHandle<()> {
        let runner = self.clone();
        thread::spawn(move || runner.read_output(pipe, kind))
    }

    fn read_output(&self, pipe: impl Read, kind: TermLineKind) {
        let mut reader = BufReader::new(pipe);
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            match reader.read_until(b'\n', &mut bytes) {
                Ok(0) => break,
                Ok(_) => {
                    if bytes.last() == Some(&b'\n') {
                        bytes.pop();
                    }
                    if bytes.last() == Some(&b'\r') {
                        bytes.pop();
                    }
                    self.push_line(kind, strip_ansi(&String::from_utf8_lossy(&bytes)));
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.push_line(TermLineKind::Stderr, format!("출력을 읽지 못했어요: {error}"));
                    break;
                }
            }
        }
    }

    fn supervise(
        &self,
        process: Arc<Mutex<Child>>,
        stdout_thread: Option<JoinHandle<()>>,
        stderr_thread: Option<JoinHandle<()>>,
    ) {
        let result = loop {
            // Never hold this mutex across wait(): stop() needs access to the child.
            let result = process.lock().unwrap_or_else(|error| error.into_inner()).try_wait();
            match result {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(error) => {
                    let _ = process.lock().unwrap_or_else(|error| error.into_inner()).kill();
                    break Err(error);
                }
            }
        };
        for reader in [stdout_thread, stderr_thread].into_iter().flatten() {
            if reader.join().is_err() {
                self.push_line(TermLineKind::Stderr, "출력 읽기 스레드가 종료됐어요.".into());
            }
        }

        let mut state = self.lock();
        if !state.process.as_ref().is_some_and(|current| Arc::ptr_eq(current, &process)) {
            return;
        }
        match result {
            Ok(status) if !status.success() => {
                let text = status
                    .code()
                    .map_or_else(|| "프로세스가 신호로 종료됐어요.".into(), |code| format!("종료 코드 {code}"));
                state.push_line(TermLineKind::System, text);
            }
            Err(error) => state.push_line(TermLineKind::Stderr, format!("프로세스 상태를 확인하지 못했어요: {error}")),
            _ => {}
        }
        state.running = false;
        state.process = None;
        self.bump();
    }
}

fn shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut shell = Command::new("powershell.exe");
        shell.args(["-NoLogo", "-NoProfile", "-Command", command]).creation_flags(CREATE_NO_WINDOW);
        shell
    }
    #[cfg(not(windows))]
    {
        let mut shell = Command::new("sh");
        shell.args(["-c", command]);
        shell
    }
}

/// Intercept only simple location changes. Shell expressions stay with PowerShell.
/// A bare `cd` goes home, as it does in PowerShell.
fn cd_argument(command: &str) -> Option<String> {
    if command.contains(['\r', '\n']) {
        return None;
    }
    let end = command.find(char::is_whitespace).unwrap_or(command.len());
    let verb = &command[..end];
    if !verb.eq_ignore_ascii_case("cd") && !verb.eq_ignore_ascii_case("Set-Location") {
        return None;
    }
    let argument = command[end..].trim();
    if argument.is_empty() {
        return Some("~".into());
    }
    if argument.starts_with('-') {
        return None;
    }

    let mut result = String::new();
    let mut quote = None;
    let mut chars = argument.chars().peekable();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some('\''), '\'') if chars.peek() == Some(&'\'') => {
                chars.next();
                result.push('\'');
            }
            (Some(current), ch) if current == ch => quote = None,
            (Some('"'), '$' | '`') => return None,
            (Some(_), ch) => result.push(ch),
            (None, '\'' | '"') => quote = Some(ch),
            (None, ';' | '|' | '&' | '<' | '>' | '\r' | '\n' | '$' | '`' | '#' | '(' | ')' | '{' | '}') => return None,
            (None, ch) => result.push(ch),
        }
    }
    if quote.is_some() || result.is_empty() { None } else { Some(result) }
}

fn home_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.filter(|home| !home.is_empty()).map(PathBuf::from)
}

fn resolve_directory(cwd: &Path, argument: &str) -> Result<PathBuf, String> {
    let path = if argument == "~" || argument.starts_with("~/") || argument.starts_with("~\\") {
        let home = home_directory().ok_or_else(|| "홈 폴더를 찾지 못했어요.".to_string())?;
        if argument == "~" { home } else { home.join(&argument[2..]) }
    } else {
        PathBuf::from(argument)
    };
    let path = if path.is_absolute() { path } else { cwd.join(path) };
    directory_path(&path).ok_or_else(|| format!("폴더가 없어요: {}", path.display()))
}

fn directory_path(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    // canonicalize() returns verbatim Windows paths. Use familiar drive/UNC paths
    // for the UI and shells, while keeping the path's original Unicode intact.
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut components = path.components();
        let normal = match components.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(drive) => Some(PathBuf::from(format!("{}:\\", drive as char))),
                Prefix::VerbatimUNC(server, share) => {
                    let mut root = PathBuf::from(r"\\");
                    root.push(server);
                    root.push(share);
                    Some(root)
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(mut normal) = normal {
            normal.extend(components.filter(|component| !matches!(component, Component::RootDir)));
            return Some(normal);
        }
    }
    Some(path)
}

/// Removes CSI, OSC, and ordinary ESC sequences without slicing UTF-8 characters.
pub fn strip_ansi(s: &str) -> String {
    let mut output = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            output.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(ch) = chars.next() {
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(ch) if (' '..='/').contains(&ch) => {
                for ch in chars.by_ref() {
                    if !(' '..='/').contains(&ch) {
                        if !('0'..='~').contains(&ch) {
                            output.push(ch);
                        }
                        break;
                    }
                }
            }
            Some(ch) if ('0'..='~').contains(&ch) => {}
            Some(ch) => output.push(ch),
            None => {}
        }
    }
    output
}

/// Connection details for an SSH terminal session (embedded drawer or external window).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshShell {
    pub label: String,
    pub target: String,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    pub initial_dir: Option<String>,
    pub remote_os: String,
}

/// Quotes a single POSIX shell argument using single quotes (`'` → `'\''`).
pub fn posix_shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Builds a POSIX remote command that `cd`s into `dir` (best-effort) before starting a login shell.
/// Returns `None` for empty/invalid paths or Windows remote hosts.
pub fn ssh_initial_dir_command(dir: Option<&str>, remote_os: &str) -> Option<String> {
    if remote_os.eq_ignore_ascii_case("windows") || remote_os.eq_ignore_ascii_case("windows_nt") {
        return None;
    }
    let raw = dir?;
    if raw.chars().any(char::is_control) {
        return None;
    }
    let dir = raw.trim();
    if dir.is_empty() {
        return None;
    }
    Some(format!("cd {} 2>/dev/null; exec \"${{SHELL:-/bin/sh}}\" -l", posix_shell_quote(dir)))
}

/// Validates SSH fields and builds the argument list for `ssh -t ...`.
pub fn build_external_ssh_args(shell: &SshShell) -> anyhow::Result<Vec<String>> {
    if shell.target.chars().any(char::is_control) {
        anyhow::bail!("올바르지 않은 SSH 대상이에요: {:?}", shell.target);
    }
    let target = shell.target.trim();
    if target.is_empty() || target.starts_with('-') || target.chars().any(char::is_whitespace) {
        anyhow::bail!("올바르지 않은 SSH 대상이에요: {target:?}");
    }
    if shell.port == Some(0) {
        anyhow::bail!("SSH 포트는 1~65535 사이여야 해요.");
    }
    let identity = match shell.identity_file.as_deref() {
        Some(raw) => {
            if raw.chars().any(char::is_control) {
                anyhow::bail!("올바르지 않은 SSH 키 경로예요: {raw:?}");
            }
            let path = raw.trim();
            if path.is_empty() {
                None
            } else if path.starts_with('-') {
                anyhow::bail!("올바르지 않은 SSH 키 경로예요: {path:?}");
            } else {
                Some(path)
            }
        }
        None => None,
    };

    let proxy_jump = match shell.proxy_jump.as_deref() {
        Some(raw) => {
            if raw.chars().any(char::is_control) {
                anyhow::bail!("올바르지 않은 ProxyJump 설정이에요: {raw:?}");
            }
            let jump = raw.trim();
            if jump.is_empty() {
                None
            } else if jump.starts_with('-') || jump.chars().any(char::is_whitespace) {
                anyhow::bail!("올바르지 않은 ProxyJump 설정이에요: {jump:?}");
            } else {
                Some(jump)
            }
        }
        None => None,
    };

    let mut args = vec!["-t".to_string()];
    if let Some(jump) = proxy_jump {
        args.push("-J".into());
        args.push(jump.to_string());
    }
    if let Some(port) = shell.port {
        args.push("-p".into());
        args.push(port.to_string());
    }
    if let Some(identity) = identity {
        args.push("-i".into());
        args.push(identity.to_string());
    }
    args.push("--".into());
    args.push(target.to_string());
    if let Some(cmd) = ssh_initial_dir_command(shell.initial_dir.as_deref(), &shell.remote_os) {
        args.push(cmd);
    }
    Ok(args)
}

fn sanitize_terminal_title(label: &str, fallback: &str) -> String {
    let clean: String = label.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    if clean.is_empty() || clean.starts_with('-') {
        let fb: String = fallback.chars().filter(|c| !c.is_control()).collect();
        let fb = fb.trim();
        if fb.is_empty() { "SSH".to_string() } else { fb.to_string() }
    } else {
        clean.to_string()
    }
}

#[cfg(any(windows, test))]
fn escape_wt_arg(arg: &str) -> String {
    // Windows Terminal (`wt.exe`) treats `;` as a subcommand delimiter unless escaped as `\;`.
    arg.replace(';', r"\;")
}

/// Opens a separate interactive SSH terminal window, preferring Windows Terminal on Windows.
pub fn open_external_ssh_terminal(shell: &SshShell) -> anyhow::Result<()> {
    let ssh_args = build_external_ssh_args(shell)?;
    let title = sanitize_terminal_title(&shell.label, &shell.target);
    #[cfg(windows)]
    {
        let mut wt = Command::new("wt.exe");
        wt.args(["new-tab", "--title", &escape_wt_arg(&title), "ssh"]);
        for arg in &ssh_args {
            wt.arg(escape_wt_arg(arg));
        }
        if wt.spawn().is_ok() {
            return Ok(());
        }
        // Spawn `ssh` directly in a fresh console window to avoid `cmd.exe` metacharacter hazards.
        if Command::new("ssh").args(&ssh_args).creation_flags(CREATE_NEW_CONSOLE).spawn().is_ok() {
            return Ok(());
        }
        Command::new("cmd.exe")
            .args(["/c", "start", "", "ssh"])
            .args(&ssh_args)
            .spawn()
            .map_err(|error| anyhow::anyhow!("외부 SSH 터미널을 열지 못했어요: {error}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (ssh_args, title);
        anyhow::bail!("외부 터미널 열기는 Windows에서만 지원해요.");
    }
}

/// Whether this system can show a terminal window of its own; its buttons hide where it can't.
pub const EXTERNAL_TERMINAL: bool = cfg!(windows);

/// Opens a separate interactive console, preferring Windows Terminal.
pub fn open_external_terminal(dir: &Path) -> anyhow::Result<()> {
    let dir = directory_path(dir).ok_or_else(|| anyhow::anyhow!("폴더가 없어요: {}", dir.display()))?;
    #[cfg(windows)]
    {
        if Command::new("wt.exe").arg("-d").arg(&dir).spawn().is_ok() {
            return Ok(());
        }
        let quoted = dir.to_string_lossy().replace('\'', "''");
        if Command::new("powershell.exe")
            .args(["-NoExit", "-Command"])
            .arg(format!("Set-Location -LiteralPath '{quoted}'"))
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
        // cmd expands this variable once, so %...% inside the actual path is not
        // expanded. Quoting and disabling delayed expansion protect &, ( and !.
        Command::new("cmd.exe")
            .args(["/D", "/V:OFF", "/K"])
            .raw_arg("cd /d \"%AI_GRAPH_TERMINAL_CWD%\"")
            .env("AI_GRAPH_TERMINAL_CWD", &dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map_err(|error| anyhow::anyhow!("외부 터미널을 열지 못했어요: {error}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        anyhow::bail!("외부 터미널 열기는 Windows에서만 지원해요.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Cursor;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ai-graph-terminal-{}-{stamp}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(directory_path(&path).unwrap())
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn wait_until(runner: &TerminalRunner, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !condition() {
            if Instant::now() >= deadline {
                runner.stop();
                panic!("terminal condition timed out: {:?}", runner.snapshot(20));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn strips_csi_colors_and_preserves_utf8() {
        assert_eq!(strip_ansi("\x1b[31m안녕하세요 🌏\x1b[0m!"), "안녕하세요 🌏!");
        assert_eq!(strip_ansi("a\x1b[2J\x1b[1;32mb\x1b[0mc"), "abc");
        assert_eq!(strip_ansi("한글 e\u{301} 🦀"), "한글 e\u{301} 🦀");
        assert_eq!(strip_ansi("끝\x1b[31"), "끝");
    }

    #[test]
    fn strips_osc_titles_with_both_terminators() {
        assert_eq!(strip_ansi("앞\x1b]0;한글 제목\x07뒤"), "앞뒤");
        assert_eq!(strip_ansi("a\x1b]2;title\x1b\\b"), "ab");
        assert_eq!(strip_ansi("\x1b]8;;https://example.com\x1b\\링크\x1b]8;;\x1b\\"), "링크");
        assert_eq!(strip_ansi("a\x1b7b\x1b8c"), "abc");
    }

    #[test]
    fn changes_directory_and_clears_only_output() {
        let root = TestDirectory::new();
        let child = root.0.join("하위 폴더's");
        fs::create_dir(&child).unwrap();
        let runner = TerminalRunner::new(root.0.clone());
        let shared = runner.clone();
        runner.run_command("cd \"하위 폴더's\"").unwrap();
        assert_eq!(shared.cwd(), child);
        runner.run_command("CD ..").unwrap();
        assert_eq!(runner.cwd(), root.0);
        let escaped = child.display().to_string().replace('\'', "''");
        runner.run_command(&format!("Set-Location '{escaped}'")).unwrap();
        assert_eq!(runner.cwd(), child);
        runner.run_command("cd missing-directory").unwrap();
        assert_eq!(runner.cwd(), child);
        let (_, running, lines) = runner.snapshot(20);
        assert!(!running);
        assert_eq!(lines.last().unwrap().kind, TermLineKind::Stderr);
        assert!(lines.last().unwrap().text.starts_with("폴더가 없어요:"));
        let version = runner.version();
        runner.clear();
        assert!(runner.version() > version);
        assert!(runner.snapshot(20).2.is_empty());
        assert_eq!(runner.cwd(), child);
        runner.run_command("cLs").unwrap();
        assert!(runner.snapshot(20).2.is_empty());
        assert_eq!(runner.history_prev(&mut None), Some("cLs".into()));
    }

    #[test]
    fn home_and_set_cwd_validate_directories() {
        let root = TestDirectory::new();
        let child = root.0.join("child");
        fs::create_dir(&child).unwrap();
        let runner = TerminalRunner::new(root.0.clone());
        runner.set_cwd(child.clone());
        assert_eq!(runner.cwd(), child);
        let version = runner.version();
        runner.set_cwd(root.0.join("missing"));
        let file = root.0.join("file.txt");
        fs::write(&file, "test").unwrap();
        runner.set_cwd(file);
        assert_eq!(runner.cwd(), child);
        assert_eq!(runner.version(), version);
        if let Some(home) = home_directory().and_then(|path| directory_path(&path)) {
            runner.run_command("cd ~").unwrap();
            assert_eq!(runner.cwd(), home);
            runner.set_cwd(child);
            runner.run_command("cd").unwrap();
            assert_eq!(runner.cwd(), home);
        }
    }

    #[test]
    fn cd_parser_leaves_shell_expressions_to_the_shell() {
        for command in [
            "cdfoo",
            "Set-LocationExtra x",
            "cd x; echo hi",
            "cd x | pwd",
            "cd x && pwd",
            "cd x\necho hi",
            "cd\nWrite-Output 'hello'",
            "Set-Location\r\nWrite-Output 'hello'",
            "cd $env:TEMP",
            "cd -LiteralPath x",
        ] {
            assert_eq!(cd_argument(command), None, "{command}");
        }
        assert_eq!(cd_argument("cd 'a; b & c'"), Some("a; b & c".into()));
        assert_eq!(cd_argument("cd 'a''b'"), Some("a'b".into()));
        assert_eq!(cd_argument("cd 'unterminated"), None);
    }

    #[test]
    fn history_navigation_handles_both_boundaries_and_duplicates() {
        let root = TestDirectory::new();
        let runner = TerminalRunner::new(root.0.clone());
        let mut cursor = None;
        assert_eq!(runner.history_prev(&mut cursor), None);
        assert_eq!(runner.history_next(&mut cursor), None);
        runner.run_command("   ").unwrap();
        assert_eq!(runner.version(), 0);
        for command in ["clear", "cls", "cls", "clear"] {
            runner.run_command(command).unwrap();
        }
        assert_eq!(runner.history_prev(&mut cursor).as_deref(), Some("clear"));
        assert_eq!(runner.history_prev(&mut cursor).as_deref(), Some("cls"));
        assert_eq!(runner.history_prev(&mut cursor).as_deref(), Some("clear"));
        assert_eq!(runner.history_prev(&mut cursor).as_deref(), Some("clear"));
        assert_eq!(cursor, Some(0));
        assert_eq!(runner.history_next(&mut cursor).as_deref(), Some("cls"));
        assert_eq!(runner.history_next(&mut cursor).as_deref(), Some("clear"));
        assert_eq!(runner.history_next(&mut cursor), Some(String::new()));
        assert_eq!(cursor, None);
        assert_eq!(runner.history_next(&mut cursor), None);
    }

    #[test]
    fn history_retains_only_two_hundred_commands() {
        let root = TestDirectory::new();
        let runner = TerminalRunner::new(root.0.clone());
        for index in 0..205 {
            runner.run_command(&format!("cd missing-{index}")).unwrap();
        }
        runner.run_command("cd missing-204").unwrap();
        let mut cursor = None;
        assert_eq!(runner.history_prev(&mut cursor).as_deref(), Some("cd missing-204"));
        for _ in 0..250 {
            runner.history_prev(&mut cursor);
        }
        assert_eq!(runner.history_prev(&mut cursor).as_deref(), Some("cd missing-5"));
    }

    #[test]
    fn output_accepts_invalid_utf8_and_unterminated_final_lines() {
        let root = TestDirectory::new();
        let runner = TerminalRunner::new(root.0.clone());
        let mut bytes = "\x1b[32m한글\x1b[0m\r\n".as_bytes().to_vec();
        bytes.extend_from_slice(b"bad-\xff\xfe\nlast");
        runner.read_output(Cursor::new(bytes), TermLineKind::Stdout);
        let lines = runner.snapshot(20).2;
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "한글");
        assert_eq!(lines[1].text, "bad-\u{fffd}\u{fffd}");
        assert_eq!(lines[2].text, "last");
    }

    #[test]
    fn output_is_bounded_and_snapshots_keep_recent_sequence_ids() {
        let root = TestDirectory::new();
        let runner = TerminalRunner::new(root.0.clone());
        let output: String = (0..2_205).map(|index| format!("line-{index}\n")).collect();
        runner.read_output(Cursor::new(output), TermLineKind::Stdout);
        let lines = runner.snapshot(usize::MAX).2;
        assert!(lines.len() <= MAX_LINES);
        assert_eq!(lines.last().unwrap().text, "line-2204");
        assert!(lines.windows(2).all(|pair| pair[1].seq == pair[0].seq + 1));
        assert_eq!(runner.snapshot(3).2[0].text, "line-2202");
        assert!(runner.snapshot(0).2.is_empty());
        let last_seq = lines.last().unwrap().seq;
        runner.clear();
        runner.read_output(Cursor::new("after clear"), TermLineKind::Stdout);
        assert!(runner.snapshot(1).2[0].seq > last_seq);
    }

    #[test]
    fn short_command_drains_stdout_stderr_and_reports_exit_code() {
        let root = TestDirectory::new();
        let runner = TerminalRunner::new(root.0.clone());
        #[cfg(windows)]
        let command = "Write-Output \"hello-term\"; [Console]::Error.WriteLine('error-term'); [Console]::Out.Write('tail-term'); exit 7";
        #[cfg(not(windows))]
        let command = "printf 'hello-term\\n'; printf 'error-term\\n' >&2; printf tail-term; exit 7";
        runner.run_command(command).unwrap();
        wait_until(&runner, || !runner.is_running());
        let (_, running, lines) = runner.snapshot(20);
        assert!(!running);
        assert!(lines.iter().any(|line| line.kind == TermLineKind::Stdout && line.text == "hello-term"));
        assert!(lines.iter().any(|line| line.kind == TermLineKind::Stdout && line.text == "tail-term"));
        assert!(lines.iter().any(|line| line.kind == TermLineKind::Stderr && line.text == "error-term"));
        assert_eq!(lines.last().unwrap().text, "종료 코드 7");
        assert_eq!(lines.last().unwrap().kind, TermLineKind::System);
    }

    #[test]
    fn streams_while_running_rejects_overlap_and_stops() {
        let root = TestDirectory::new();
        let runner = TerminalRunner::new(root.0.clone());
        #[cfg(windows)]
        let command = "Write-Output 'started-term'; Start-Sleep -Seconds 30; Write-Output 'should-not-print'";
        #[cfg(not(windows))]
        let command = "printf 'started-term\\n'; exec sleep 30";
        runner.run_command(command).unwrap();
        wait_until(&runner, || {
            runner.snapshot(20).2.iter().any(|line| line.kind == TermLineKind::Stdout && line.text == "started-term")
        });
        assert!(runner.is_running());
        assert_eq!(runner.run_command("clear"), Err("이미 실행 중인 명령이 있어요. 먼저 중지해 주세요.".into()));
        runner.set_cwd(root.0.parent().unwrap().to_path_buf());
        assert_eq!(runner.cwd(), root.0);
        runner.stop();
        runner.stop();
        wait_until(&runner, || !runner.is_running());
        let lines = runner.snapshot(20).2;
        assert_eq!(lines.iter().filter(|line| line.text == "■ 중지됨").count(), 1);
        assert!(!lines.iter().any(|line| line.kind == TermLineKind::Stdout && line.text == "should-not-print"));
        runner.run_command("clear").unwrap();
        assert!(runner.snapshot(20).2.is_empty());
    }

    #[test]
    fn external_terminal_rejects_a_missing_directory() {
        let root = TestDirectory::new();
        let error = open_external_terminal(&root.0.join("missing")).unwrap_err();
        assert!(error.to_string().starts_with("폴더가 없어요:"));
    }

    #[test]
    fn posix_shell_quote_escapes_single_quotes_and_preserves_special_chars() {
        assert_eq!(posix_shell_quote("/home/user/proj"), "'/home/user/proj'");
        assert_eq!(posix_shell_quote("/home/O'Brien/my proj"), r"'/home/O'\''Brien/my proj'");
        assert_eq!(posix_shell_quote("$(rm -rf /) `id` $HOME"), "'$(rm -rf /) `id` $HOME'");
        assert_eq!(posix_shell_quote("'''"), r"''\'''\'''\'''");
    }

    #[test]
    fn ssh_initial_dir_command_skips_windows_empty_and_control_chars() {
        assert_eq!(ssh_initial_dir_command(None, "linux"), None);
        assert_eq!(ssh_initial_dir_command(Some("   "), "linux"), None);
        assert_eq!(ssh_initial_dir_command(Some("/work/a\nb"), "linux"), None);
        assert_eq!(ssh_initial_dir_command(Some(r"C:\work"), "windows"), None);
        assert_eq!(ssh_initial_dir_command(Some(r"C:\work"), "Windows"), None);
        let cmd = ssh_initial_dir_command(Some("/srv/O'Brien/app"), "linux").unwrap();
        assert_eq!(cmd, r#"cd '/srv/O'\''Brien/app' 2>/dev/null; exec "${SHELL:-/bin/sh}" -l"#);
    }

    #[test]
    fn build_external_ssh_args_validates_inputs_and_builds_command() {
        let valid = SshShell {
            label: "prod".into(),
            target: "alice@example.com".into(),
            port: Some(2222),
            identity_file: Some(r"C:\Users\me\.ssh\id_ed25519".into()),
            proxy_jump: Some("bastion@jump.internal:2200".into()),
            initial_dir: Some("/srv/app".into()),
            remote_os: "linux".into(),
        };
        let args = build_external_ssh_args(&valid).unwrap();
        assert_eq!(
            args,
            vec![
                "-t",
                "-J",
                "bastion@jump.internal:2200",
                "-p",
                "2222",
                "-i",
                r"C:\Users\me\.ssh\id_ed25519",
                "--",
                "alice@example.com",
                r#"cd '/srv/app' 2>/dev/null; exec "${SHELL:-/bin/sh}" -l"#,
            ]
        );
        // Windows remote omits POSIX cd wrapper.
        let win = SshShell { remote_os: "windows".into(), proxy_jump: None, ..valid.clone() };
        assert_eq!(build_external_ssh_args(&win).unwrap().len(), 7);

        // Rejects option injection and control characters.
        for bad in [
            SshShell { target: "-oProxyCommand=calc".into(), ..valid.clone() },
            SshShell { target: "alice@host extra".into(), ..valid.clone() },
            SshShell { target: "alice@host\n".into(), ..valid.clone() },
            SshShell { target: "".into(), ..valid.clone() },
            SshShell { port: Some(0), ..valid.clone() },
            SshShell { identity_file: Some("-badkey".into()), ..valid.clone() },
            SshShell { identity_file: Some("key\x00path".into()), ..valid.clone() },
            SshShell { proxy_jump: Some("-oProxyCommand=calc".into()), ..valid.clone() },
            SshShell { proxy_jump: Some("hop1 hop2".into()), ..valid.clone() },
            SshShell { proxy_jump: Some("hop1\n".into()), ..valid.clone() },
        ] {
            assert!(build_external_ssh_args(&bad).is_err(), "{bad:?}");
        }

        assert_eq!(escape_wt_arg("cd '/a'; exec sh"), r"cd '/a'\; exec sh");
        assert_eq!(sanitize_terminal_title("-bad", "host"), "host");
        assert_eq!(sanitize_terminal_title("prod\nbox", "host"), "prodbox");
    }
}
