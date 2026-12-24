//! Saved machines and SSH bootstrap, independent of the desktop UI.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::client::{Backend, connect_remote};
use crate::release;
use crate::remote::{RemoteApiError, SshTunnel};

mod askpass;
// The desktop app runs these rules; the headless build only has the tests.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub mod conn;
pub mod login_path;
mod ssh_input;
mod ssh_support;
#[allow(unused_imports)]
pub use askpass::{
    AskpassEnv, AskpassKind, AskpassPrompt, AskpassRequest, AskpassServer, apply_askpass_env, run_askpass_if_invoked,
};
#[cfg(test)]
use ssh_input::parse_ssh_config_hosts;
#[allow(unused_imports)]
pub use ssh_input::{ParsedSshInput, SshConfigEntry, local_ssh_keys, parse_ssh_input, ssh_config_entries};
#[allow(unused_imports)]
pub use ssh_support::{
    ConnectStep, DiagnosisKind, SshAgentStatus, SshDiagnosis, check_ssh_agent, diagnose_ssh_error,
    ensure_local_ssh_key, is_encrypted_ssh_key, key_setup_remote_command, remove_known_host,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub enum MachineId {
    Local,
    Remote(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManualEndpoint {
    pub port: u16,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineCfg {
    pub id: String,
    pub label: String,
    pub target: String,
    pub ssh_port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    pub remote_cmd: Option<String>,
    pub manual: Option<ManualEndpoint>,
    pub auto_connect: bool,
    pub collapsed: bool,
}

impl Default for MachineCfg {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            target: String::new(),
            ssh_port: None,
            identity_file: None,
            proxy_jump: None,
            remote_cmd: None,
            manual: None,
            auto_connect: true,
            collapsed: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnState {
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    Off,
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    Connecting,
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    Installing,
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    Connected {
        proto_mismatch: bool,
        remote_os: String,
    },
    AuthErr(String),
    NotInstalled(String),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePlatform {
    pub os: String,
    pub arch: String,
}

impl RemotePlatform {
    pub fn artifact_name(&self) -> String {
        let os = normalized_os(&self.os).unwrap_or_else(|| self.os.to_ascii_lowercase());
        let arch = normalized_arch(&os, &self.arch);
        let extension = if os == "windows" { ".exe" } else { "" };
        format!("ai-graph-{os}-{arch}{extension}")
    }

    pub fn is_posix(&self) -> bool {
        matches!(normalized_os(&self.os).as_deref(), Some("linux" | "macos"))
    }
}

fn normalized_os(os: &str) -> Option<String> {
    let os = os.to_ascii_lowercase();
    match os.as_str() {
        "linux" => Some("linux".into()),
        "darwin" | "macos" => Some("macos".into()),
        "windows" | "windows_nt" => Some("windows".into()),
        _ if os.starts_with("mingw") || os.starts_with("msys") || os.starts_with("cygwin") => Some("windows".into()),
        _ => None,
    }
}

fn normalized_arch(os: &str, arch: &str) -> String {
    match arch.to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" | "x64" => "x86_64".into(),
        "aarch64" | "arm64" if os == "macos" => "arm64".into(),
        "aarch64" | "arm64" => "aarch64".into(),
        "i386" | "i486" | "i586" | "i686" | "x86" => "x86".into(),
        other => other.to_string(),
    }
}

/// Parses `uname -sm`, or the Windows fallback's OS and architecture, after login banners.
pub fn parse_uname_sm(stdout: &str) -> Result<RemotePlatform> {
    for line in stdout.lines().rev() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 2 {
            continue;
        }
        if let Some(os) = normalized_os(fields[0]) {
            let arch = normalized_arch(&os, fields[1]);
            if !arch.is_empty() && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Ok(RemotePlatform { os, arch });
            }
        }
    }
    bail!("원격 운영체제와 아키텍처를 확인하지 못했어요: {}", stdout.trim())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectInfo {
    pub ok: bool,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub build_id: String,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub proto: u32,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub store_root: String,
    #[serde(default)]
    pub home: String,
    #[serde(default)]
    pub error: Option<String>,
}

impl ConnectInfo {
    /// Older daemons do not advertise a version, so only a nonzero mismatch is incompatible.
    pub fn proto_mismatch(&self) -> bool {
        self.proto != 0 && self.proto != crate::daemon::PROTOCOL_VERSION
    }
}

/// Splits an optional port off a hostname or bracketed IPv6 address. Bare IPv6 is preserved.
/// Invalid ports are preserved too, so callers can report the original invalid target.
pub fn parse_ssh_target(raw: &str) -> (String, Option<u16>) {
    let raw = raw.trim();
    let host = raw.rsplit_once('@').map_or(raw, |(_, host)| host);
    let port_separator = if host.starts_with('[') {
        host.rfind(']').and_then(|end| (host.as_bytes().get(end + 1) == Some(&b':')).then_some(end + 1))
    } else if host.bytes().filter(|&b| b == b':').count() == 1 {
        host.rfind(':')
    } else {
        None
    };
    if let Some(separator) = port_separator {
        let suffix = &host[separator + 1..];
        if !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
            && let Ok(port) = suffix.parse::<u16>()
            && port != 0
        {
            let target_len = raw.len() - suffix.len() - 1;
            if !host[..separator].is_empty() {
                return (raw[..target_len].to_string(), Some(port));
            }
        }
    }
    (raw.to_string(), None)
}

/// Produces a stable, filename-safe slug, suffixing collisions with `-2`, `-3`, etc.
pub fn slug_for(label_or_target: &str, existing: &[MachineCfg]) -> String {
    let mut base = String::new();
    for ch in label_or_target.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = base.trim_end_matches('-');
    let base = if base.is_empty() { "machine" } else { base };
    if !existing.iter().any(|m| m.id == base) {
        return base.to_string();
    }
    for suffix in 2u64.. {
        let id = format!("{base}-{suffix}");
        if !existing.iter().any(|m| m.id == id) {
            return id;
        }
    }
    unreachable!("machine slug suffixes exhausted")
}

pub fn load_machines(root: &Path) -> Vec<MachineCfg> {
    std::fs::read(root.join("machines.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

static SAVE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Writes a sibling temporary file and atomically replaces `machines.json` with a rename.
/// A failed replacement leaves the previous configuration intact.
pub fn save_machines(root: &Path, list: &[MachineCfg]) -> Result<()> {
    std::fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    let path = root.join("machines.json");
    let tmp = root.join(format!(
        "machines.json.{}-{}.tmp",
        std::process::id(),
        SAVE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let bytes = serde_json::to_vec_pretty(list).context("serializing machines")?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    let result = (|| -> Result<()> {
        file.write_all(&bytes).with_context(|| format!("writing {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("flushing {}", tmp.display()))?;
        drop(file);
        std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Prefix emitted by newer `connect-info --json` so rc/MOTD JSON lines cannot confuse parsing.
pub const CONNECT_INFO_PREFIX: &str = "__AIG_INFO__=";

/// Login banners may precede the single-line JSON result from `connect-info --json`.
pub fn parse_connect_info_stdout(stdout: &str) -> Result<ConnectInfo> {
    if let Some(marked) = stdout
        .lines()
        .rev()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .find_map(|line| line.strip_prefix(CONNECT_INFO_PREFIX))
    {
        return serde_json::from_str(marked).context("invalid marked connect-info JSON from SSH");
    }
    let line = stdout
        .lines()
        .rev()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .find(|line| line.starts_with('{'))
        .context("SSH did not return a connect-info JSON line")?;
    serde_json::from_str(line).context("invalid connect-info JSON from SSH")
}

pub fn classify_ssh_error(exit_code: Option<i32>, stderr: &str) -> ConnState {
    let message = if stderr.trim().is_empty() {
        exit_code.map_or_else(
            || "SSH failed without an exit code".to_string(),
            |code| format!("SSH exited with status {code}"),
        )
    } else {
        stderr.trim().to_string()
    };
    let lowercase = message.to_ascii_lowercase();
    if [
        "permission denied",
        "host key verification failed",
        "remote host identification has changed",
        "authentication failed",
        "no more authentication methods",
        "too many authentication failures",
        "unprotected private key file",
        "bad permissions",
        "bad owner or permissions",
        "could not open a connection to your authentication agent",
        "agent refused operation",
    ]
    .iter()
    .any(|needle| lowercase.contains(needle))
    {
        ConnState::AuthErr(message)
    } else if exit_code == Some(127)
        || ["not recognized", "command not found", "실행할 수 있는 프로그램"]
            .iter()
            .any(|needle| lowercase.contains(needle))
    {
        ConnState::NotInstalled(message)
    } else {
        ConnState::Error(message)
    }
}

fn ssh_args_with_options(cfg: &MachineCfg, target: &str, ssh_port: Option<u16>, batch_mode: bool) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if batch_mode {
        args.extend(["-o".to_string(), "BatchMode=yes".to_string()]);
    }
    let timeout = if cfg.proxy_jump.as_deref().is_some_and(|s| !s.trim().is_empty()) { "15" } else { "8" };
    args.extend([
        "-o".to_string(),
        format!("ConnectTimeout={timeout}"),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
    ]);
    if let Some(jump) = cfg.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.extend(["-J".to_string(), jump.to_string()]);
    }
    if let Some(port) = ssh_port {
        args.extend(["-p".to_string(), port.to_string()]);
    }
    if let Some(identity) = cfg.identity_file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.extend(["-o".to_string(), "IdentitiesOnly=yes".to_string(), "-i".to_string(), identity.to_string()]);
    }
    args.extend(["--".to_string(), target.to_string()]);
    args
}

#[cfg(test)]
fn bootstrap_args(cfg: &MachineCfg, target: &str, ssh_port: Option<u16>) -> Vec<String> {
    bootstrap_args_with_options(cfg, target, ssh_port, true)
}

fn bootstrap_args_with_options(cfg: &MachineCfg, target: &str, ssh_port: Option<u16>, batch_mode: bool) -> Vec<String> {
    let mut args = ssh_args_with_options(cfg, target, ssh_port, batch_mode);
    args.extend([remote_command(cfg.remote_cmd.as_deref()), "connect-info".to_string(), "--json".to_string()]);
    args
}

fn remote_command(configured: Option<&str>) -> String {
    let command = configured.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("ai-graph");
    // Absolute POSIX paths are returned by the installer and must remain literal, including
    // apostrophes, dollars and backticks that may appear in the remote home directory.
    if command.starts_with('/') {
        return posix_shell_quote(command);
    }
    // SSH joins the remote arguments into a shell command. Double quotes protect common
    // Windows executable paths with spaces for the default cmd.exe.
    // An already quoted path remains available for callers that need explicit shell syntax.
    if command.chars().any(char::is_whitespace) && !(command.starts_with('"') && command.ends_with('"')) {
        format!("\"{command}\"")
    } else {
        command.to_string()
    }
}

fn validate_target(target: &str, ssh_port: Option<u16>) -> Result<()> {
    if target.is_empty() || target.starts_with('-') || target.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        bail!("invalid SSH target {target:?}");
    }
    if ssh_port == Some(0) {
        bail!("the SSH port must be greater than zero");
    }
    let host = if let Some((user, host)) = target.rsplit_once('@') {
        if user.is_empty() {
            bail!("the SSH username is empty");
        }
        host
    } else {
        target
    };
    if host.is_empty() {
        bail!("the SSH hostname is empty");
    }
    if host.contains([':', '[', ']']) {
        let address = if host.starts_with('[') && host.ends_with(']') { &host[1..host.len() - 1] } else { host };
        let (address, scope) =
            address.split_once('%').map_or((address, None), |(address, scope)| (address, Some(scope)));
        if address.parse::<std::net::Ipv6Addr>().is_err() || scope.is_some_and(str::is_empty) {
            bail!("invalid SSH hostname or port {host:?}");
        }
    }
    Ok(())
}

#[cfg(test)]
fn ssh_command(cfg: &MachineCfg, command: &str) -> Result<Command> {
    ssh_command_with_options(cfg, command, None)
}

fn ssh_command_with_options(cfg: &MachineCfg, command: &str, askpass: Option<&AskpassEnv>) -> Result<Command> {
    let (target, parsed_port) = parse_ssh_target(&cfg.target);
    let ssh_port = cfg.ssh_port.or(parsed_port);
    validate_target(&target, ssh_port)?;
    let mut ssh = Command::new("ssh");
    ssh.args(ssh_args_with_options(cfg, &target, ssh_port, askpass.is_none())).arg(command).stdin(Stdio::null());
    if let Some(env) = askpass {
        apply_askpass_env(&mut ssh, env);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        ssh.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Ok(ssh)
}

fn output_diagnostics(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    match (stdout.trim(), stderr.trim()) {
        ("", "") => format!("SSH exited with status {:?}", output.status.code()),
        ("", stderr) => stderr.to_string(),
        (stdout, "") => stdout.to_string(),
        (stdout, stderr) => format!("{stderr}\n{stdout}"),
    }
}

#[allow(dead_code)]
pub fn detect_remote_platform(cfg: &MachineCfg) -> Result<RemotePlatform> {
    detect_remote_platform_with_options(cfg, None, None)
}

pub fn detect_remote_platform_with_options(
    cfg: &MachineCfg,
    askpass: Option<&AskpassEnv>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<RemotePlatform> {
    let first_cmd = ssh_command_with_options(cfg, "uname -sm", askpass)?;
    let first = run_cancellable_command(first_cmd, cancel).map_err(|state| match state {
        ConnState::Off => anyhow::anyhow!("원격 플랫폼 확인이 취소되었어요"),
        ConnState::Error(msg) | ConnState::AuthErr(msg) | ConnState::NotInstalled(msg) => {
            anyhow::anyhow!("운영체제 확인을 위한 SSH를 실행하지 못했어요: {msg}")
        }
        _ => anyhow::anyhow!("운영체제 확인을 위한 SSH를 실행하지 못했어요"),
    })?;
    if first.status.success()
        && let Ok(platform) = parse_uname_sm(&String::from_utf8_lossy(&first.stdout))
    {
        return Ok(platform);
    }
    if matches!(classify_ssh_error(first.status.code(), &String::from_utf8_lossy(&first.stderr)), ConnState::AuthErr(_))
    {
        bail!("SSH 인증에 실패했어요: {}", output_diagnostics(&first));
    }
    let fallback_cmd = ssh_command_with_options(cfg, "cmd /c echo %OS% %PROCESSOR_ARCHITECTURE%", askpass)?;
    let fallback = run_cancellable_command(fallback_cmd, cancel).map_err(|state| match state {
        ConnState::Off => anyhow::anyhow!("원격 플랫폼 확인이 취소되었어요"),
        ConnState::Error(msg) | ConnState::AuthErr(msg) | ConnState::NotInstalled(msg) => {
            anyhow::anyhow!("Windows 운영체제 확인을 위한 SSH를 실행하지 못했어요: {msg}")
        }
        _ => anyhow::anyhow!("Windows 운영체제 확인을 위한 SSH를 실행하지 못했어요"),
    })?;
    if fallback.status.success()
        && let Ok(platform) = parse_uname_sm(&String::from_utf8_lossy(&fallback.stdout))
    {
        return Ok(platform);
    }
    bail!(
        "원격 플랫폼 확인에 실패했어요. uname: {}; Windows 확인: {}",
        output_diagnostics(&first),
        output_diagnostics(&fallback)
    )
}

/// Finds a platform binary next to this app, in the store, or the matching current executable.
pub fn find_local_prebuilt(platform: &RemotePlatform, store_root: &Path) -> Option<PathBuf> {
    let executable = std::env::current_exe().ok();
    let os = normalized_os(std::env::consts::OS).unwrap_or_else(|| std::env::consts::OS.into());
    let current_platform = RemotePlatform { arch: normalized_arch(&os, std::env::consts::ARCH), os };
    find_local_prebuilt_at(platform, store_root, executable.as_deref(), &current_platform)
}

fn find_local_prebuilt_at(
    platform: &RemotePlatform,
    store_root: &Path,
    executable: Option<&Path>,
    current_platform: &RemotePlatform,
) -> Option<PathBuf> {
    let artifact = platform.artifact_name();
    if let Some(path) = executable.and_then(Path::parent).map(|dir| dir.join("remote-bins").join(&artifact))
        && path.is_file()
    {
        return Some(path);
    }
    let stored = cached_prebuilt(platform, store_root);
    if cache_is_intact(&stored) {
        return Some(stored);
    }
    if platform.artifact_name() == current_platform.artifact_name() {
        return executable.filter(|path| path.is_file()).map(Path::to_path_buf);
    }
    None
}

/// `<store>/remote-bins/<app version>/<artifact>`: a binary for another app version is never sent.
fn cached_prebuilt(platform: &RemotePlatform, store_root: &Path) -> PathBuf {
    store_root.join("remote-bins").join(release::APP_VERSION).join(platform.artifact_name())
}

/// The checksum recorded next to a cached download.
fn checksum_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".sha256");
    PathBuf::from(name)
}

/// Whether the cached `file` is there and still what was downloaded; a damaged one is removed. A
/// file without a checksum was put there by hand and is taken as it is.
fn cache_is_intact(file: &Path) -> bool {
    if !file.is_file() {
        return false;
    }
    let Ok(recorded) = std::fs::read_to_string(checksum_path(file)) else { return true };
    if release::file_sha256(file).is_ok_and(|got| got == recorded.trim()) {
        return true;
    }
    let _ = std::fs::remove_file(file);
    let _ = std::fs::remove_file(checksum_path(file));
    false
}

pub fn release_base_url(store_root: &Path) -> Option<String> {
    let environment = std::env::var("AI_GRAPH_RELEASE_URL").ok();
    let file = std::fs::read_to_string(store_root.join("release-url.txt")).ok();
    release_base_from_sources(environment.as_deref(), file.as_deref()).or_else(|| Some(release::download_base()))
}

fn release_base_from_sources(environment: Option<&str>, file: Option<&str>) -> Option<String> {
    environment
        .into_iter()
        .chain(file.and_then(|contents| contents.lines().next()))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(|value| value.trim_end_matches('/').to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InstallSource {
    Url(String),
    File(PathBuf),
}

fn validate_download_url(url: &str) -> Result<()> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .context("설치 URL은 http:// 또는 https://로 시작해야 해요")?;
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || !url.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~:/%+=,@".contains(&b)) {
        bail!("설치 URL에 허용되지 않는 문자나 빈 호스트가 있어요");
    }
    Ok(())
}

fn select_install_source(
    platform: &RemotePlatform,
    store_root: &Path,
    source_override: Option<&str>,
    prebuilt: Option<PathBuf>,
    release_base: Option<&str>,
) -> Result<InstallSource> {
    if let Some(source) = source_override {
        if source.starts_with("https://") || source.starts_with("http://") || source.contains("://") {
            validate_download_url(source)?;
            return Ok(InstallSource::Url(source.to_string()));
        }
        let file = PathBuf::from(source);
        if !file.is_file() {
            bail!("설치 파일을 찾지 못했어요: {}", file.display());
        }
        return Ok(InstallSource::File(file));
    }
    if let Some(file) = prebuilt {
        return Ok(InstallSource::File(file));
    }
    if let Some(base) = release_base {
        let url = format!("{}/{}", base.trim_end_matches('/'), platform.artifact_name());
        validate_download_url(&url)?;
        return Ok(InstallSource::Url(url));
    }
    bail!(
        "원격 설치에 필요한 {} 파일을 찾지 못했어요. {}에 파일을 넣거나 AI_GRAPH_RELEASE_URL을 설정해주세요. 또는 `ai-graph machine install <라벨> --from <경로 또는 URL>`을 실행해주세요.",
        platform.artifact_name(),
        cached_prebuilt(platform, store_root).display()
    )
}

fn posix_shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The script that installs stdin (a file) or a URL as `~/.ai-graph/bin/ai-graph`. With `sha256`
/// the old executable is replaced only if what arrived has that checksum.
fn remote_install_script(source: &InstallSource, sha256: Option<&str>) -> String {
    let transfer = match source {
        InstallSource::File(_) => "cat > \"$tmp\"\n".to_string(),
        InstallSource::Url(url) => format!(
            "if command -v curl >/dev/null 2>&1; then\n  curl -fsSL --connect-timeout 8 --max-time 120 -- {} > \"$tmp\"\nelif command -v wget >/dev/null 2>&1; then\n  wget -qO- -T 15 -- {} > \"$tmp\"\nelse\n  printf '%s\\n' 'curl or wget is required for remote installation' >&2\n  exit 1\nfi\n",
            posix_shell_quote(url),
            posix_shell_quote(url)
        ),
    };
    let prefix = r#"set -eu
case "$HOME" in /*) ;; *) printf '%s\n' 'HOME must be an absolute path' >&2; exit 1 ;; esac
install_dir="$HOME/.ai-graph/bin"
mkdir -p "$install_dir"
install_dir=$(cd "$install_dir" && pwd -P)
tmp=$(mktemp "$install_dir/.ai-graph.XXXXXX")
trap 'rm -f "$tmp"' 0
trap 'exit 1' HUP INT TERM
"#;
    let verify = sha256.map_or_else(String::new, |expected| {
        format!(
            r#"actual=$(sha256sum < "$tmp" 2>/dev/null || shasum -a 256 < "$tmp" 2>/dev/null || true)
actual=${{actual%% *}}
if [ -z "$actual" ]; then printf '%s\n' 'sha256sum or shasum is required to verify the download' >&2; exit 1; fi
if [ "$actual" != {} ]; then printf '%s\n' "the download does not match its published SHA-256 (got $actual)" >&2; exit 1; fi
"#,
            posix_shell_quote(expected)
        )
    });
    let size_check = r#"if [ ! -s "$tmp" ]; then printf '%s\n' 'the installation file is empty' >&2; exit 1; fi
"#;
    let suffix = r#"chmod 755 "$tmp"
mv -f "$tmp" "$install_dir/ai-graph"
trap - 0 HUP INT TERM
printf '%s\n' "$install_dir/ai-graph"
"#;
    format!("{prefix}{transfer}{size_check}{verify}{suffix}")
}

fn parse_installed_path(stdout: &str) -> Result<String> {
    let path = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .context("원격 설치가 실행 파일 경로를 반환하지 않았어요")?;
    if !path.starts_with('/') || !path.ends_with("/ai-graph") || path.chars().any(char::is_control) {
        bail!("원격 설치가 올바른 절대 경로를 반환하지 않았어요: {path}");
    }
    Ok(path.to_string())
}

/// The SHA-256 GitHub lists for this app version's `artifact`.
fn published_sha256(artifact: &str, cancel: Option<&Arc<AtomicBool>>) -> Result<String> {
    let mut cmd = Command::new("curl");
    cmd.args(release::curl_args(&release::own_release_api())).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let problem = match run_cancellable_command(cmd, cancel) {
        Ok(out) if out.status.success() => {
            if let Some(sha) = release::sha256_of_asset(&String::from_utf8_lossy(&out.stdout), artifact) {
                return Ok(sha);
            }
            "릴리스에 이 파일이나 체크섬이 없어요".to_string()
        }
        Ok(out) => output_diagnostics(&out),
        Err(ConnState::Off) => bail!("원격 설치가 취소되었어요"),
        Err(ConnState::Error(msg)) => msg,
        Err(_) => "알 수 없는 오류".to_string(),
    };
    bail!(
        "v{} 릴리스에서 {artifact}의 SHA-256을 확인하지 못해 설치하지 않았어요: {problem}. 직접 받은 파일이 있으면 `ai-graph machine install <라벨> --from <경로>`로 설치할 수 있어요.",
        release::APP_VERSION
    )
}

/// Downloads `url` to `dest` with this PC's `curl`, so remotes without internet can receive the
/// binary over SSH. With `sha256` the file is kept only if it matches, and its checksum is
/// recorded next to it.
fn download_url_locally(
    url: &str,
    dest: &Path,
    sha256: Option<&str>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<PathBuf> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!("download-{}.tmp", std::process::id()));
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--connect-timeout", "10", "--max-time", "180", "-o"])
        .arg(&tmp)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = run_cancellable_command(cmd, cancel).map_err(|state| {
        let _ = std::fs::remove_file(&tmp);
        match state {
            ConnState::Off => anyhow::anyhow!("설치 파일 다운로드가 취소되었어요"),
            ConnState::Error(msg) => anyhow::anyhow!("로컬 다운로드에 실패했어요: {msg}"),
            _ => anyhow::anyhow!("로컬 다운로드에 실패했어요"),
        }
    })?;
    if !output.status.success() || !tmp.is_file() || std::fs::metadata(&tmp).is_ok_and(|m| m.len() == 0) {
        let _ = std::fs::remove_file(&tmp);
        bail!("로컬 다운로드에 실패했어요: {}", output_diagnostics(&output));
    }
    if let Some(expected) = sha256 {
        let got = release::file_sha256(&tmp).unwrap_or_default();
        if got != expected {
            let _ = std::fs::remove_file(&tmp);
            bail!("받은 파일의 SHA-256이 릴리스와 달라서 버렸어요 (받은 값: {got})");
        }
        std::fs::write(checksum_path(dest), expected)?;
    }
    if let Err(error) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("saving downloaded binary to {}", dest.display()));
    }
    Ok(dest.to_path_buf())
}

fn run_install_source(
    cfg: &MachineCfg,
    source: &InstallSource,
    sha256: Option<&str>,
    askpass: Option<&AskpassEnv>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<std::process::Output> {
    let script = remote_install_script(source, sha256);
    let mut command = ssh_command_with_options(cfg, &format!("sh -c {}", posix_shell_quote(&script)), askpass)?;
    if let InstallSource::File(path) = source {
        let file =
            std::fs::File::open(path).with_context(|| format!("설치 파일을 열지 못했어요: {}", path.display()))?;
        // Let SSH stream directly from the file while `run_cancellable_command` drains stdout/stderr.
        command.stdin(Stdio::from(file));
    }
    run_cancellable_command(command, cancel).map_err(|state| match state {
        ConnState::Off => anyhow::anyhow!("원격 설치가 취소되었어요"),
        ConnState::Error(msg) | ConnState::AuthErr(msg) | ConnState::NotInstalled(msg) => {
            anyhow::anyhow!("원격 설치를 위한 SSH를 실행하지 못했어요: {msg}")
        }
        _ => anyhow::anyhow!("원격 설치를 위한 SSH를 실행하지 못했어요"),
    })
}

/// Installs a matching prebuilt executable without SCP, returning its absolute remote path.
pub fn install_remote(cfg: &MachineCfg, store_root: &Path, source_override: Option<&str>) -> Result<String> {
    install_remote_with_options(cfg, store_root, source_override, None, None)
}

/// Installs a matching prebuilt executable over SSH with optional `askpass`, cancellation, and
/// automatic local-download → SSH-stdin fallback for air-gapped or curl-less remotes.
pub fn install_remote_with_options(
    cfg: &MachineCfg,
    store_root: &Path,
    source_override: Option<&str>,
    askpass: Option<&AskpassEnv>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<String> {
    // Reject invalid explicit sources before contacting the remote machine.
    if let Some(source) = source_override {
        if source.starts_with("https://") || source.starts_with("http://") || source.contains("://") {
            validate_download_url(source)?;
        } else if !Path::new(source).is_file() {
            bail!("설치 파일을 찾지 못했어요: {source}");
        }
    }
    let platform = detect_remote_platform_with_options(cfg, askpass, cancel)?;
    if !platform.is_posix() {
        bail!(
            "Windows 원격 자동 설치는 아직 지원하지 않아요. {} 파일을 원격 PC에 복사하고 머신의 --cmd 옵션에 ai-graph.exe의 전체 경로를 지정해주세요.",
            platform.artifact_name()
        );
    }
    let prebuilt = find_local_prebuilt(&platform, store_root);
    let release_base = release_base_url(store_root);
    let source = select_install_source(&platform, store_root, source_override, prebuilt, release_base.as_deref())?;
    // The project's own releases have published checksums; other addresses are the user's choice.
    let own_release = format!("{}/{}", release::download_base(), platform.artifact_name());
    let sha256 = match &source {
        InstallSource::Url(url) if *url == own_release => Some(published_sha256(&platform.artifact_name(), cancel)?),
        _ => None,
    };
    let output = run_install_source(cfg, &source, sha256.as_deref(), askpass, cancel)?;
    if output.status.success() {
        return parse_installed_path(&String::from_utf8_lossy(&output.stdout));
    }
    let first_err = output_diagnostics(&output);
    let is_auth_err = matches!(classify_ssh_error(output.status.code(), &first_err), ConnState::AuthErr(_));
    // Air-gapped / curl-less remote fallback: download on this PC, cache it, and stream via SSH stdin.
    if let InstallSource::Url(url) = &source
        && !is_auth_err
        && !cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    {
        // Only a verified download is kept for the next machine.
        let cached = cached_prebuilt(&platform, store_root);
        let dest =
            if sha256.is_some() { cached } else { cached.with_extension(format!("once-{}", std::process::id())) };
        match download_url_locally(url, &dest, sha256.as_deref(), cancel) {
            Ok(local_file) => {
                let sent = run_install_source(cfg, &InstallSource::File(local_file), None, askpass, cancel);
                if sha256.is_none() {
                    let _ = std::fs::remove_file(&dest);
                }
                let sent = sent?;
                if sent.status.success() {
                    return parse_installed_path(&String::from_utf8_lossy(&sent.stdout));
                }
                bail!("원격 설치에 실패했어요 (로컬 다운로드 전송 포함): {}", output_diagnostics(&sent));
            }
            Err(e) => bail!("원격 설치에 실패했어요: {first_err}\n이 PC에서 받아 보내는 것도 실패했어요: {e:#}"),
        }
    }
    bail!("원격 설치에 실패했어요: {first_err}")
}

fn parse_bootstrap_output(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> std::result::Result<ConnectInfo, ConnState> {
    let parsed = parse_connect_info_stdout(stdout);
    // connect-info reports startup failures as JSON on stdout and exits with status 1.
    // Keep that error even when SSH itself did not write any diagnostics.
    if let Ok(info) = &parsed
        && !info.ok
    {
        let message =
            info.error.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("the remote daemon could not start");
        let detail =
            if stderr.trim().is_empty() { message.to_string() } else { format!("{message}\n{}", stderr.trim()) };
        return Err(classify_ssh_error(exit_code, &detail));
    }
    if exit_code != Some(0) {
        let detail = if stderr.trim().is_empty() && parsed.is_err() { stdout } else { stderr };
        return Err(classify_ssh_error(exit_code, detail));
    }
    let info = parsed.map_err(|e| {
        let detail = if stderr.trim().is_empty() { format!("{e:#}") } else { format!("{e:#}: {}", stderr.trim()) };
        classify_ssh_error(exit_code, &detail)
    })?;
    if info.port == 0 || info.token.trim().is_empty() {
        return Err(ConnState::Error("connect-info returned an empty port or token".into()));
    }
    Ok(info)
}

/// Starts or discovers a remote daemon, establishes its SSH tunnel, and connects the backend.
/// The caller must keep the returned `Arc<SshTunnel>` alive for the connection's lifetime.
pub fn bootstrap(cfg: &MachineCfg) -> std::result::Result<(Backend, Arc<SshTunnel>, ConnectInfo), ConnState> {
    bootstrap_with_progress(cfg, |_| {}).map(|(backend, tunnel, info, _)| (backend, tunnel, info))
}

/// Connects with progress notifications and reports an automatically discovered executable.
fn run_cancellable_command(
    mut command: Command,
    cancel: Option<&Arc<AtomicBool>>,
) -> std::result::Result<std::process::Output, ConnState> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ConnState::Off);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| ConnState::Error(format!("SSH를 실행하지 못했어요: {e}")))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = stdout_pipe {
            let _ = std::io::Read::read_to_end(&mut p, &mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = stderr_pipe {
            let _ = std::io::Read::read_to_end(&mut p, &mut buf);
        }
        buf
    });
    let status = loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err(ConnState::Off);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ConnState::Error(format!("SSH 상태 확인 실패: {e}")));
            }
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(std::process::Output { status, stdout, stderr })
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn bootstrap_with_progress<F: FnMut(ConnectStep)>(
    cfg: &MachineCfg,
    on_step: F,
) -> std::result::Result<(Backend, Arc<SshTunnel>, ConnectInfo, Option<String>), ConnState> {
    bootstrap_with_options(cfg, on_step, None, None)
}

/// Starts or discovers a remote daemon, establishes its SSH tunnel, and connects the backend,
/// optionally routing interactive prompts through `askpass` and supporting cooperative cancellation.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn bootstrap_with_options<F: FnMut(ConnectStep)>(
    cfg: &MachineCfg,
    mut on_step: F,
    askpass: Option<&AskpassEnv>,
    cancel: Option<&Arc<AtomicBool>>,
) -> std::result::Result<(Backend, Arc<SshTunnel>, ConnectInfo, Option<String>), ConnState> {
    let (target, parsed_port) = parse_ssh_target(&cfg.target);
    let ssh_port = cfg.ssh_port.or(parsed_port);
    validate_target(&target, ssh_port).map_err(|e| ConnState::Error(e.to_string()))?;
    let manual = cfg.manual.is_some();
    let mut discovered_command = None;
    on_step(ConnectStep::SshProbe);
    let mut info = if let Some(endpoint) = &cfg.manual {
        if endpoint.port == 0 || endpoint.token.trim().is_empty() {
            return Err(ConnState::Error("the manual endpoint needs a nonzero port and a token".into()));
        }
        ConnectInfo {
            ok: true,
            port: endpoint.port,
            token: endpoint.token.clone(),
            pid: 0,
            build_id: String::new(),
            app_version: String::new(),
            proto: 0,
            os: String::new(),
            store_root: String::new(),
            home: String::new(),
            error: None,
        }
    } else {
        on_step(ConnectStep::RemoteDaemon);
        let mut command = Command::new("ssh");
        command.args(bootstrap_args_with_options(cfg, &target, ssh_port, askpass.is_none())).stdin(Stdio::null());
        if let Some(env) = askpass {
            apply_askpass_env(&mut command, env);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let output = run_cancellable_command(command, cancel)?;
        let (info, discovered) = daemon_info_with_fallback(cfg, &output, || {
            let mut fallback = Command::new("ssh");
            fallback
                .args(ssh_args_with_options(cfg, &target, ssh_port, askpass.is_none()))
                .arg(discover_daemon_command())
                .stdin(Stdio::null());
            if let Some(env) = askpass {
                apply_askpass_env(&mut fallback, env);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                fallback.creation_flags(0x0800_0000);
            }
            run_cancellable_command(fallback, cancel)
        })?;
        discovered_command = discovered;
        info
    };
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ConnState::Off);
    }
    on_step(ConnectStep::Tunnel);
    let tunnel = Arc::new(
        SshTunnel::start_with_options(
            &target,
            info.port,
            None,
            ssh_port,
            cfg.identity_file.as_deref(),
            cfg.proxy_jump.as_deref(),
            askpass,
        )
        .map_err(|e| classify_ssh_error(None, &format!("{e:#}")))?,
    );
    let tunnel_timeout = if cfg.proxy_jump.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        Duration::from_secs(20)
    } else {
        Duration::from_secs(12)
    };
    // Pause the tunnel timeout while an askpass prompt is waiting on user input (#2).
    let mut elapsed = Duration::ZERO;
    let mut last_tick = Instant::now();
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            tunnel.stop();
            return Err(ConnState::Off);
        }
        let dt = last_tick.elapsed();
        last_tick = Instant::now();
        if !askpass::has_inflight_askpass() {
            elapsed += dt;
        }
        match tunnel.wait_ready(Duration::from_millis(250)) {
            Ok(()) => break,
            Err(_) if tunnel.is_alive() && (elapsed < tunnel_timeout || askpass::has_inflight_askpass()) => continue,
            Err(e) => {
                tunnel.stop();
                return Err(classify_ssh_error(None, &format!("{e:#}")));
            }
        }
    }
    on_step(ConnectStep::Verify);
    let label = if cfg.label.trim().is_empty() { target } else { cfg.label.clone() };
    let backend = connect_remote(tunnel.local_port(), info.token.clone(), label).map_err(|e| no_backend(&e))?;
    if manual {
        info.pid = backend.info.pid;
        info.build_id = backend.info.version.clone();
        info.app_version = backend.info.app_version.clone();
        info.proto = backend.info.proto;
        if let Ok(ping) = backend.client.call("GET", "/api/ping", None) {
            info.os = ping["os"].as_str().unwrap_or_default().to_string();
        }
    }
    prefer_running_version(&mut info, &backend.info);
    Ok((backend, tunnel, info, discovered_command))
}

/// The version the remote card compares is the running backend's (`/api/ping`), not the installed
/// file's that `connect-info` reports: after an install the old backend may still run
/// (docs/app-update-spec.md 7). An older backend that does not tell keeps `connect-info`'s.
fn prefer_running_version(info: &mut ConnectInfo, running: &crate::daemon::DaemonInfo) {
    if !running.app_version.trim().is_empty() {
        info.app_version = running.app_version.clone();
    }
}

/// What `ai-graph --version` over SSH told.
#[derive(Debug, PartialEq, Eq)]
pub enum VersionProbe {
    Version(String),
    /// No version line: an old remote, or something else answered. Ask `connect-info` instead.
    Fallback,
}

/// Reads `--version`'s result: it counts only when it exited 0 and printed one `x.y.z` line (our
/// build prints just `APP_VERSION`). Usage text, an empty output or a line like `ai-graph 0.4.0`
/// is `Fallback`.
pub fn parse_version_probe(success: bool, stdout: &str) -> VersionProbe {
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    match (success, lines.next(), lines.next()) {
        (true, Some(line), None) if release::parse_version(line).is_some() => {
            VersionProbe::Version(line.trim_start_matches('v').to_string())
        }
        _ => VersionProbe::Fallback,
    }
}

/// How long the `--version` try may take before it is given up (the fallback then runs).
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

fn version_probe_command() -> String {
    let script = r#"if [ -x "$HOME/.ai-graph/bin/ai-graph" ]; then
exec "$HOME/.ai-graph/bin/ai-graph" --version
else exit 127; fi"#;
    format!("sh -c {}", posix_shell_quote(script))
}

/// Runs `--version` on the remote; killed after `VERSION_PROBE_TIMEOUT` so an old build that opens
/// something can't hang the install.
fn probe_remote_version(cfg: &MachineCfg) -> VersionProbe {
    let Ok(command) = ssh_command_with_options(cfg, &version_probe_command(), None) else {
        return VersionProbe::Fallback;
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let (done, waiting) = std::sync::mpsc::channel::<()>();
    let timer = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            if waiting.recv_timeout(VERSION_PROBE_TIMEOUT) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
    };
    let output = run_cancellable_command(command, Some(&cancel));
    drop(done);
    let _ = timer.join();
    match output {
        Ok(o) => parse_version_probe(o.status.success(), &String::from_utf8_lossy(&o.stdout)),
        Err(_) => VersionProbe::Fallback,
    }
}

/// The version installed at `~/.ai-graph/bin/ai-graph` on `cfg`'s machine: `--version` first, which
/// starts nothing, and `connect-info --json` only when that gave no version (an old remote). `None`
/// when there is none or it can't be read (`machine install` then installs as before,
/// docs/app-update-spec.md 7).
pub fn installed_app_version(cfg: &MachineCfg) -> Option<String> {
    if let VersionProbe::Version(v) = probe_remote_version(cfg) {
        return Some(v);
    }
    let command = ssh_command_with_options(cfg, &discover_daemon_command(), None).ok()?;
    let output = run_cancellable_command(command, None).ok()?;
    let info = parse_connect_info_stdout(&String::from_utf8_lossy(&output.stdout)).ok()?;
    Some(info.app_version).filter(|v| !v.trim().is_empty())
}

fn discover_daemon_command() -> String {
    let script = r#"if [ -x "$HOME/.ai-graph/bin/ai-graph" ]; then
printf '__AIG_CMD__=%s\n' "$HOME/.ai-graph/bin/ai-graph"
exec "$HOME/.ai-graph/bin/ai-graph" connect-info --json
else exit 127; fi"#;
    format!("sh -c {}", posix_shell_quote(script))
}

fn daemon_info_with_fallback<F: FnOnce() -> std::result::Result<std::process::Output, ConnState>>(
    cfg: &MachineCfg,
    first: &std::process::Output,
    discover: F,
) -> std::result::Result<(ConnectInfo, Option<String>), ConnState> {
    let stdout = String::from_utf8_lossy(&first.stdout);
    let stderr = String::from_utf8_lossy(&first.stderr);
    match parse_bootstrap_output(first.status.code(), &stdout, &stderr) {
        Err(ConnState::NotInstalled(_))
            if cfg.remote_cmd.as_deref().is_none_or(|command| command.trim().is_empty()) =>
        {
            let output = discover()?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let info = parse_bootstrap_output(output.status.code(), &stdout, &stderr)?;
            Ok((info, discovered_daemon_path(&stdout)))
        }
        result => result.map(|info| (info, None)),
    }
}

fn discovered_daemon_path(stdout: &str) -> Option<String> {
    stdout.lines().rev().find_map(|line| {
        let path = line.strip_prefix("__AIG_CMD__=")?;
        (path.starts_with('/') && path.ends_with("/.ai-graph/bin/ai-graph") && !path.chars().any(char::is_control))
            .then(|| path.to_string())
    })
}

/// The state after the tunnel is up but the backend behind it couldn't be asked.
fn no_backend(e: &anyhow::Error) -> ConnState {
    if e.downcast_ref::<RemoteApiError>().is_some_and(|e| e.status == 401 || e.status == 403) {
        crate::remote::log_original(e);
        return ConnState::AuthErr("원격 백엔드가 접속 토큰을 받아들이지 않았어요. 다시 연결해 주세요".into());
    }
    ConnState::Error(format!("원격 백엔드에 연결하지 못했어요: {}", crate::remote::plain_error(e)))
}

#[cfg(test)]
mod tests {
    /// Request 597: the machine's row has no system error and no address.
    #[test]
    fn a_backend_that_cannot_be_asked_is_told_in_plain_words() {
        use super::{ConnState, no_backend};
        // A port nobody listens on any more.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let e = crate::client::connect_remote(port, "t".into(), "box".into()).unwrap_err();
        assert!(format!("{e:#}").contains("/api/ping"), "{e:#}");
        let ConnState::Error(said) = no_backend(&e) else { panic!("tried again on its own") };
        assert!(said.starts_with("원격 백엔드에 연결하지 못했어요: 백엔드"), "{said}");
        assert!(!said.contains("os error") && !said.contains("/api") && !said.contains("127.0.0.1"), "{said}");
        let refused = crate::remote::RemoteApiError::refused(401, "unauthorized");
        assert!(matches!(no_backend(&refused.into()), ConnState::AuthErr(said) if !said.contains("unauthorized")));
    }

    /// 8.12: `machine install` reads `--version` first; only a clean version line counts.
    #[test]
    fn the_version_probe_takes_only_one_version_line() {
        use super::VersionProbe::{Fallback, Version};
        let v = |s: &str| Version(s.to_string());
        assert_eq!(super::parse_version_probe(true, "0.3.1\n"), v("0.3.1"));
        assert_eq!(super::parse_version_probe(true, "0.3.1\r\n"), v("0.3.1"));
        assert_eq!(super::parse_version_probe(true, "0.3.1"), v("0.3.1"));
        assert_eq!(super::parse_version_probe(true, "\n v0.3.1 \n\n"), v("0.3.1"));
        assert_eq!(super::parse_version_probe(true, ""), Fallback);
        assert_eq!(super::parse_version_probe(true, " \n"), Fallback);
        assert_eq!(super::parse_version_probe(false, "0.3.1\n"), Fallback, "non-zero exit");
        assert_eq!(super::parse_version_probe(true, "ai-graph 0.4.0\n"), Fallback);
        assert_eq!(super::parse_version_probe(true, "0.3\n"), Fallback);
        assert_eq!(super::parse_version_probe(true, "0.4.0-rc1\n"), Fallback);
        assert_eq!(super::parse_version_probe(true, "0.3.1\n0.3.2\n"), Fallback, "two lines");
        let usage =
            "이 바이너리는 서버용 헤드리스 빌드예요. daemon, connect-info, status, stop, machine 명령을 사용하세요.\n";
        assert_eq!(super::parse_version_probe(true, usage), Fallback);
        assert_eq!(super::parse_version_probe(false, usage), Fallback);
    }

    /// 8.12: the running backend's version comes first.
    #[test]
    fn the_running_backends_version_is_compared() {
        let mut info = super::ConnectInfo {
            ok: true,
            port: 1,
            token: "t".into(),
            pid: 1,
            build_id: String::new(),
            app_version: "0.4.0".into(),
            proto: 0,
            os: String::new(),
            store_root: String::new(),
            home: String::new(),
            error: None,
        };
        let running = |v: &str| crate::daemon::DaemonInfo {
            pid: 1,
            addr: String::new(),
            port: 1,
            token: String::new(),
            started_ms: 0,
            version: String::new(),
            app_version: v.into(),
            proto: 0,
        };
        super::prefer_running_version(&mut info, &running("0.3.1"));
        assert_eq!(info.app_version, "0.3.1", "installed 0.4.0, still running 0.3.1");
        super::prefer_running_version(&mut info, &running(""));
        assert_eq!(info.app_version, "0.3.1", "an older backend that does not tell");
    }

    use super::*;

    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new() -> Self {
            let seq = SAVE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("aig-machines-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn ssh_output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt as _;
            std::process::ExitStatus::from_raw(code << 8)
        };
        #[cfg(windows)]
        let status = {
            use std::os::windows::process::ExitStatusExt as _;
            std::process::ExitStatus::from_raw(code as u32)
        };
        std::process::Output { status, stdout: stdout.as_bytes().to_vec(), stderr: stderr.as_bytes().to_vec() }
    }

    #[test]
    fn daemon_discovery_retries_only_unconfigured_missing_commands() {
        let missing = ssh_output(127, "", "ai-graph: command not found");
        let success = "{\"ok\":true,\"port\":7878,\"token\":\"secret\"}";
        for remote_cmd in [None, Some("  ".into())] {
            let cfg = MachineCfg { remote_cmd, ..Default::default() };
            let mut attempts = 0;
            let (info, found) = daemon_info_with_fallback(&cfg, &missing, || {
                attempts += 1;
                Ok(ssh_output(
                    0,
                    &format!("banner\n__AIG_CMD__=/home/O'Brien $work/.ai-graph/bin/ai-graph\n{success}\n"),
                    "",
                ))
            })
            .unwrap();
            assert_eq!(attempts, 1);
            assert_eq!(info.port, 7878);
            assert_eq!(found.as_deref(), Some("/home/O'Brien $work/.ai-graph/bin/ai-graph"));
        }
        let configured = MachineCfg { remote_cmd: Some("/opt/custom/ai-graph".into()), ..Default::default() };
        assert!(matches!(
            daemon_info_with_fallback(&configured, &missing, || panic!("explicit command must not fall back")),
            Err(ConnState::NotInstalled(_))
        ));
        for stderr in ["Permission denied (publickey)", "Connection timed out"] {
            assert!(
                daemon_info_with_fallback(&MachineCfg::default(), &ssh_output(255, "", stderr), || panic!(
                    "SSH failure must not retry a command"
                ))
                .is_err()
            );
        }
        let (_, found) = daemon_info_with_fallback(&MachineCfg::default(), &ssh_output(0, success, ""), || {
            panic!("working default must not fall back")
        })
        .unwrap();
        assert!(found.is_none());
        assert!(matches!(
            daemon_info_with_fallback(&MachineCfg::default(), &missing, || Ok(ssh_output(127, "", ""))),
            Err(ConnState::NotInstalled(_))
        ));
        for bad in [
            "__AIG_CMD__=relative/.ai-graph/bin/ai-graph",
            "__AIG_CMD__=/tmp/other",
            "banner /home/me/.ai-graph/bin/ai-graph",
        ] {
            assert!(discovered_daemon_path(bad).is_none());
        }
    }

    #[test]
    fn progress_stops_at_validation_and_manual_connections_skip_daemon_startup() {
        let mut steps = Vec::new();
        assert!(bootstrap_with_progress(&MachineCfg::default(), |step| steps.push(step)).is_err());
        assert!(steps.is_empty());
        let cfg = MachineCfg {
            target: "workbox".into(),
            manual: Some(ManualEndpoint { port: 0, token: "secret".into() }),
            ..Default::default()
        };
        assert!(bootstrap_with_progress(&cfg, |step| steps.push(step)).is_err());
        assert_eq!(steps, [ConnectStep::SshProbe]);
    }

    #[test]
    fn targets_preserve_ipv6_and_invalid_ports() {
        for (raw, target, port) in [
            ("workbox", "workbox", None),
            (" user@host:2222 ", "user@host", Some(2222)),
            ("host:65535", "host", Some(65535)),
            ("host:0", "host:0", None),
            ("host:65536", "host:65536", None),
            ("host:ssh", "host:ssh", None),
            ("host:", "host:", None),
            ("::1", "::1", None),
            ("user@2001:db8::2222", "user@2001:db8::2222", None),
            ("user@[2001:db8::1]:2222", "user@[2001:db8::1]", Some(2222)),
            ("user@[::1]", "user@[::1]", None),
        ] {
            assert_eq!(parse_ssh_target(raw), (target.to_string(), port), "{raw}");
        }
    }

    #[test]
    fn slugs_are_safe_and_collision_free() {
        let mut machines = Vec::new();
        for expected in ["user-work-box-2222", "user-work-box-2222-2", "user-work-box-2222-3"] {
            let id = slug_for(" User@Work_Box:2222! ", &machines);
            assert_eq!(id, expected);
            machines.push(MachineCfg { id, ..Default::default() });
        }
        assert_eq!(slug_for("한글 !!!", &[]), "machine");
        assert_eq!(slug_for("one---two", &[]), "one-two");
    }

    #[test]
    fn defaults_enable_auto_connect_and_preserve_explicit_false() {
        let minimal: MachineCfg = serde_json::from_str(r#"{"target":"workbox"}"#).unwrap();
        assert!(minimal.auto_connect);
        assert!(MachineCfg::default().auto_connect);
        assert!(!minimal.collapsed);
        let off: MachineCfg = serde_json::from_str(r#"{"auto_connect":false}"#).unwrap();
        assert!(!off.auto_connect);
        let manual: ManualEndpoint = serde_json::from_str("{}").unwrap();
        assert_eq!(manual, ManualEndpoint::default());
    }

    #[test]
    fn save_roundtrips_and_replaces_existing_configuration() {
        let dir = TestDir::new();
        assert!(load_machines(&dir.0).is_empty());
        let machines = vec![MachineCfg {
            id: "work".into(),
            label: "Work".into(),
            target: "me@host".into(),
            ssh_port: Some(2222),
            identity_file: Some("C:\\my keys\\id".into()),
            proxy_jump: Some("bastion".into()),
            remote_cmd: Some("custom-ai-graph".into()),
            manual: Some(ManualEndpoint { port: 7878, token: "secret".into() }),
            auto_connect: false,
            collapsed: true,
        }];
        save_machines(&dir.0, &machines).unwrap();
        assert_eq!(load_machines(&dir.0), machines);
        save_machines(&dir.0, &[]).unwrap();
        assert!(load_machines(&dir.0).is_empty());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1, "temporary files are removed");
        std::fs::write(dir.0.join("machines.json"), b"invalid JSON").unwrap();
        assert!(load_machines(&dir.0).is_empty());
    }

    #[test]
    fn failed_save_keeps_the_existing_target() {
        let dir = TestDir::new();
        // A directory at the destination forces rename to fail without removing it.
        let destination = dir.0.join("machines.json");
        std::fs::create_dir(&destination).unwrap();
        assert!(save_machines(&dir.0, &[]).is_err());
        assert!(destination.is_dir());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn ssh_hosts_exclude_patterns_comments_and_duplicates() {
        let config = "# Host ignored\nHost work home *.corp !private dev?\n  HostName actual.example\nHost work backup # comment\nhOsT=\"quoted\" 'another'\nHost *\nMatch host other\nHost \"invalid alias\"\n";
        assert_eq!(parse_ssh_config_hosts(config), vec!["work", "home", "backup", "quoted", "another"]);
    }

    #[test]
    fn connect_info_uses_last_json_line_after_banners() {
        let stdout = "Welcome to the machine\r\n{\"ok\":false,\"error\":\"old\"}\r\n  {\"ok\":true,\"port\":7878,\"token\":\"secret\",\"proto\":1}\r\nbye\r\n";
        let info = parse_connect_info_stdout(stdout).unwrap();
        assert!(info.ok);
        assert_eq!(info.port, 7878);
        assert_eq!(info.token, "secret");
        assert!(info.build_id.is_empty());
        assert!(!info.proto_mismatch());
        assert!(!parse_connect_info_stdout(r#"{"ok":true}"#).unwrap().proto_mismatch());
        let mismatch = ConnectInfo { proto: crate::daemon::PROTOCOL_VERSION + 1, ..info };
        assert!(mismatch.proto_mismatch());
        assert!(parse_connect_info_stdout("banner only").is_err());
        assert!(parse_connect_info_stdout("{\"ok\":true}\n{broken").is_err());
        assert!(parse_connect_info_stdout("{\"port\":7878}").is_err());
        assert!(!parse_connect_info_stdout(r#"{"ok":false,"error":"failure"}"#).unwrap().ok);
    }

    #[test]
    fn ssh_errors_are_classified_with_original_diagnostics() {
        for text in ["Permission denied (publickey).", "Host key verification failed.", "AUTHENTICATION FAILED"] {
            assert_eq!(classify_ssh_error(Some(255), text), ConnState::AuthErr(text.to_string()));
        }
        for text in ["ai-graph: command not found", "'ai-graph' is not recognized as a command"] {
            assert_eq!(classify_ssh_error(Some(1), text), ConnState::NotInstalled(text.to_string()));
        }
        assert!(matches!(classify_ssh_error(Some(127), ""), ConnState::NotInstalled(_)));
        assert_eq!(
            classify_ssh_error(Some(255), " Connection refused \n"),
            ConnState::Error("Connection refused".into())
        );
        assert_eq!(classify_ssh_error(None, ""), ConnState::Error("SSH failed without an exit code".into()));
    }

    #[test]
    fn bootstrap_output_preserves_json_failures_and_ssh_diagnostics() {
        let success = "Welcome\n{\"ok\":true,\"port\":7878,\"token\":\"secret\"}\n";
        assert_eq!(parse_bootstrap_output(Some(0), success, "").unwrap().port, 7878);
        let failed = r#"{"ok":false,"error":"cannot create daemon.log: disk full"}"#;
        assert_eq!(
            parse_bootstrap_output(Some(1), failed, "").unwrap_err(),
            ConnState::Error("cannot create daemon.log: disk full".into())
        );
        assert_eq!(
            parse_bootstrap_output(Some(0), failed, "").unwrap_err(),
            ConnState::Error("cannot create daemon.log: disk full".into())
        );
        assert!(
            matches!(parse_bootstrap_output(Some(255), failed, "Permission denied (publickey)."), Err(ConnState::AuthErr(message)) if message.contains("disk full") && message.contains("Permission denied"))
        );
        assert_eq!(
            parse_bootstrap_output(Some(255), "", "Permission denied (publickey).").unwrap_err(),
            ConnState::AuthErr("Permission denied (publickey).".into())
        );
        assert!(
            matches!(parse_bootstrap_output(Some(0), "banner only", ""), Err(ConnState::Error(message)) if message.contains("JSON line"))
        );
        assert_eq!(
            parse_bootstrap_output(Some(127), "ai-graph: command not found", "").unwrap_err(),
            ConnState::NotInstalled("ai-graph: command not found".into())
        );
        assert_eq!(
            parse_bootstrap_output(Some(1), success, "").unwrap_err(),
            ConnState::Error("SSH exited with status 1".into())
        );
        assert!(parse_bootstrap_output(Some(0), r#"{"ok":true,"port":0,"token":"secret"}"#, "").is_err());
        assert!(parse_bootstrap_output(Some(0), r#"{"ok":true,"port":7878,"token":" "}"#, "").is_err());
        // Marked connect-info survives unrelated rc/MOTD JSON lines.
        let noisy = format!(
            "{CONNECT_INFO_PREFIX}{{\"ok\":true,\"port\":7878,\"token\":\"tok\",\"home\":\"/home/me\"}}\n{{\"unrelated\":true}}\n"
        );
        let parsed = parse_connect_info_stdout(&noisy).unwrap();
        assert_eq!(parsed.port, 7878);
        assert_eq!(parsed.home, "/home/me");
        // Extra OpenSSH and Korean Windows errors classify accurately.
        assert!(matches!(classify_ssh_error(Some(255), "Too many authentication failures"), ConnState::AuthErr(_)));
        assert!(matches!(
            classify_ssh_error(Some(255), "WARNING: UNPROTECTED PRIVATE KEY FILE!"),
            ConnState::AuthErr(_)
        ));
        assert!(matches!(
            classify_ssh_error(Some(1), "'ai-graph'은(는) 내부 또는 외부 명령, 실행할 수 있는 프로그램이 아닙니다."),
            ConnState::NotInstalled(_)
        ));
    }

    #[test]
    fn bootstrap_command_uses_noninteractive_options_and_explicit_arguments() {
        let cfg = MachineCfg {
            identity_file: Some("C:\\my keys\\id".into()),
            remote_cmd: Some("custom-ai-graph".into()),
            ..Default::default()
        };
        assert_eq!(
            bootstrap_args(&cfg, "me@box", Some(2222)),
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=8",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-p",
                "2222",
                "-o",
                "IdentitiesOnly=yes",
                "-i",
                "C:\\my keys\\id",
                "--",
                "me@box",
                "custom-ai-graph",
                "connect-info",
                "--json",
            ]
        );
        let jumped = MachineCfg { proxy_jump: Some("bastion".into()), ..cfg };
        assert_eq!(
            bootstrap_args(&jumped, "me@box", Some(2222)),
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=15",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-J",
                "bastion",
                "-p",
                "2222",
                "-o",
                "IdentitiesOnly=yes",
                "-i",
                "C:\\my keys\\id",
                "--",
                "me@box",
                "custom-ai-graph",
                "connect-info",
                "--json",
            ]
        );
        assert_eq!(
            &bootstrap_args(&MachineCfg::default(), "box", None)[6..],
            ["--", "box", "ai-graph", "connect-info", "--json"]
        );
        assert_eq!(remote_command(Some("/opt/my apps/ai-graph")), "'/opt/my apps/ai-graph'");
        assert_eq!(remote_command(Some("/usr/local/bin/ai-graph")), "'/usr/local/bin/ai-graph'");
        assert_eq!(
            remote_command(Some("/Users/O'Brien/.ai-graph/bin/ai-graph")),
            "'/Users/O'\\''Brien/.ai-graph/bin/ai-graph'"
        );
        assert_eq!(
            remote_command(Some("/home/alice$work/.ai-graph/bin/ai-graph")),
            "'/home/alice$work/.ai-graph/bin/ai-graph'"
        );
        assert_eq!(
            remote_command(Some("/home/alice`work`/.ai-graph/bin/ai-graph")),
            "'/home/alice`work`/.ai-graph/bin/ai-graph'"
        );
        assert_eq!(remote_command(Some("C:\\Program Files\\ai-graph.exe")), "\"C:\\Program Files\\ai-graph.exe\"");
        assert_eq!(remote_command(Some("\"C:\\Program Files\\ai-graph.exe\"")), "\"C:\\Program Files\\ai-graph.exe\"");
    }

    #[test]
    fn bootstrap_rejects_invalid_inputs_without_launching_ssh() {
        for target in [
            "",
            "-oProxyCommand=bad",
            "user@box bad",
            "user@bo\nx",
            "user@",
            "@box",
            "host:0",
            "host:65536",
            "host:ssh",
            "[::1",
        ] {
            let result = bootstrap(&MachineCfg { target: target.into(), ..Default::default() });
            assert!(matches!(result, Err(ConnState::Error(_))), "{target:?}");
        }
        for manual in
            [ManualEndpoint { port: 0, token: "token".into() }, ManualEndpoint { port: 7878, token: " ".into() }]
        {
            assert!(matches!(
                bootstrap(&MachineCfg { target: "box".into(), manual: Some(manual), ..Default::default() }),
                Err(ConnState::Error(_))
            ));
        }
        assert!(matches!(
            bootstrap(&MachineCfg { target: "box".into(), ssh_port: Some(0), ..Default::default() }),
            Err(ConnState::Error(_))
        ));
        for target in ["user@host", "::1", "user@[::1]", "fe80::1%eth0", "user@[fe80::1%eth0]"] {
            assert!(validate_target(target, None).is_ok(), "{target}");
        }
    }

    #[test]
    fn platform_detection_normalizes_linux_macos_and_windows_architectures() {
        for (output, os, arch, artifact) in [
            ("Linux x86_64", "linux", "x86_64", "ai-graph-linux-x86_64"),
            ("Linux arm64", "linux", "aarch64", "ai-graph-linux-aarch64"),
            ("Linux aarch64", "linux", "aarch64", "ai-graph-linux-aarch64"),
            ("Darwin arm64", "macos", "arm64", "ai-graph-macos-arm64"),
            ("Darwin aarch64", "macos", "arm64", "ai-graph-macos-arm64"),
            ("Darwin x86_64", "macos", "x86_64", "ai-graph-macos-x86_64"),
            ("Windows_NT AMD64", "windows", "x86_64", "ai-graph-windows-x86_64.exe"),
            ("Windows_NT ARM64", "windows", "aarch64", "ai-graph-windows-aarch64.exe"),
            ("MINGW64_NT-10.0 x86_64", "windows", "x86_64", "ai-graph-windows-x86_64.exe"),
        ] {
            let platform = parse_uname_sm(&format!("Login banner\r\n{output}\r\n")).unwrap();
            assert_eq!(platform, RemotePlatform { os: os.into(), arch: arch.into() });
            assert_eq!(platform.artifact_name(), artifact);
            assert_eq!(platform.is_posix(), os != "windows");
        }
        assert_eq!(
            RemotePlatform { os: "macos".into(), arch: "aarch64".into() }.artifact_name(),
            "ai-graph-macos-arm64"
        );
        for output in [
            "",
            "unrelated banner",
            "FreeBSD amd64",
            "Linux",
            "Linux ../../binary",
            "Linux $(id)",
            "Windows_NT %PROCESSOR_ARCHITECTURE%",
        ] {
            assert!(parse_uname_sm(output).is_err(), "{output}");
        }
    }

    #[test]
    fn prebuilt_search_prefers_app_then_store_then_matching_current_executable() {
        let dir = TestDir::new();
        let app_dir = dir.0.join("app");
        let store_dir = dir.0.join("store");
        std::fs::create_dir_all(app_dir.join("remote-bins")).unwrap();
        std::fs::create_dir_all(store_dir.join("remote-bins").join(release::APP_VERSION)).unwrap();
        let executable = app_dir.join("ai-graph.exe");
        std::fs::write(&executable, b"current executable").unwrap();
        let linux = RemotePlatform { os: "linux".into(), arch: "x86_64".into() };
        let windows = RemotePlatform { os: "windows".into(), arch: "x86_64".into() };
        let bundled = app_dir.join("remote-bins").join(linux.artifact_name());
        let stored = cached_prebuilt(&linux, &store_dir);
        assert!(stored.ends_with(Path::new(release::APP_VERSION).join("ai-graph-linux-x86_64")), "kept per version");
        let unversioned = store_dir.join("remote-bins").join(linux.artifact_name());
        std::fs::write(unversioned, b"from an unknown version").unwrap();
        std::fs::write(&bundled, b"bundled").unwrap();
        std::fs::write(&stored, b"stored").unwrap();
        assert_eq!(find_local_prebuilt_at(&linux, &store_dir, Some(&executable), &linux), Some(bundled.clone()));
        std::fs::remove_file(&bundled).unwrap();
        assert_eq!(find_local_prebuilt_at(&linux, &store_dir, Some(&executable), &linux), Some(stored.clone()));
        assert_eq!(find_local_prebuilt_at(&linux, &store_dir, None, &windows), Some(stored.clone()));
        std::fs::remove_file(&stored).unwrap();
        assert_eq!(find_local_prebuilt_at(&linux, &store_dir, Some(&executable), &linux), Some(executable.clone()));
        assert!(
            find_local_prebuilt_at(&linux, &store_dir, Some(&executable), &windows).is_none(),
            "never send a Windows exe to Linux"
        );
        let mac_arm = RemotePlatform { os: "macos".into(), arch: "arm64".into() };
        let mac_rust_arch = RemotePlatform { os: "macos".into(), arch: "aarch64".into() };
        assert_eq!(find_local_prebuilt_at(&mac_arm, &store_dir, Some(&executable), &mac_rust_arch), Some(executable));
    }

    #[test]
    fn release_configuration_prefers_nonempty_environment_and_trims_slashes() {
        assert_eq!(
            release_base_from_sources(Some(" https://env.example/releases/// \n"), Some("https://file.example/")),
            Some("https://env.example/releases".into())
        );
        assert_eq!(
            release_base_from_sources(Some(" \n"), Some(" https://file.example/releases/\r\n")),
            Some("https://file.example/releases".into())
        );
        assert_eq!(release_base_from_sources(None, Some("\n")), None);
        assert_eq!(
            release_base_from_sources(None, Some("https://file.example/releases/\n# a second-line comment\n")),
            Some("https://file.example/releases".into())
        );
        assert_eq!(release_base_from_sources(None, Some("\nhttps://ignored.example/releases\n")), None);
        assert_eq!(release_base_from_sources(Some(" \n"), Some("  \nhttps://ignored.example/releases\n")), None);
        assert_eq!(release_base_from_sources(None, None), None);
    }

    #[test]
    fn install_source_selection_obeys_explicit_prebuilt_and_release_priority() {
        let dir = TestDir::new();
        let platform = RemotePlatform { os: "linux".into(), arch: "aarch64".into() };
        let prebuilt = dir.0.join("prebuilt");
        let explicit = dir.0.join("explicit path with spaces");
        std::fs::write(&prebuilt, b"binary").unwrap();
        std::fs::write(&explicit, b"binary").unwrap();
        let explicit_string = explicit.to_str().unwrap();
        assert_eq!(
            select_install_source(
                &platform,
                &dir.0,
                Some("https://override.example/ai-graph"),
                Some(prebuilt.clone()),
                Some("https://release.example")
            )
            .unwrap(),
            InstallSource::Url("https://override.example/ai-graph".into())
        );
        assert_eq!(
            select_install_source(
                &platform,
                &dir.0,
                Some(explicit_string),
                Some(prebuilt.clone()),
                Some("https://release.example")
            )
            .unwrap(),
            InstallSource::File(explicit)
        );
        assert_eq!(
            select_install_source(&platform, &dir.0, None, Some(prebuilt.clone()), Some("https://release.example"))
                .unwrap(),
            InstallSource::File(prebuilt)
        );
        assert_eq!(
            select_install_source(&platform, &dir.0, None, None, Some("https://release.example///")).unwrap(),
            InstallSource::Url("https://release.example/ai-graph-linux-aarch64".into())
        );
        assert!(
            select_install_source(&platform, &dir.0, Some("missing-file"), None, Some("https://release.example"))
                .is_err()
        );
        let missing = select_install_source(&platform, &dir.0, None, None, None).unwrap_err().to_string();
        for expected in
            ["ai-graph-linux-aarch64", "AI_GRAPH_RELEASE_URL", "ai-graph machine install <라벨> --from <경로 또는 URL>"]
        {
            assert!(missing.contains(expected), "{missing}");
        }
        assert!(missing.contains(cached_prebuilt(&platform, &dir.0).to_str().unwrap()));
    }

    #[test]
    fn download_urls_reject_shell_injection_and_unsupported_schemes_before_ssh() {
        for url in [
            "https://example.com/releases/ai-graph-linux-x86_64",
            "http://127.0.0.1:8080/releases/v1.2/ai-graph",
            "https://example.com/a%20b",
        ] {
            assert!(validate_download_url(url).is_ok(), "{url}");
        }
        for url in [
            "ftp://example.com/binary",
            "https:///binary",
            "https://example.com/a b",
            "https://example.com/a\nb",
            "https://example.com/a\rb",
            "https://example.com/a\0b",
            "https://example.com/a'b",
            "https://example.com/a\"b",
            "https://example.com/a;b",
            "https://example.com/$(id)",
            "https://example.com/`id`",
            "https://example.com/a&b",
            "https://example.com/a|b",
            "https://example.com/a>b",
            "https://example.com/a<b",
            "https://example.com/a\\b",
            "https://example.com/{a,b}",
            "https://example.com/a*b",
            "https://example.com/a?b",
            "https://example.com/a!b",
        ] {
            assert!(validate_download_url(url).is_err(), "{url:?}");
        }
        let cfg = MachineCfg { target: "invalid target".into(), ..Default::default() };
        let error = install_remote(&cfg, Path::new("."), Some("https://example.com/$(id)")).unwrap_err().to_string();
        assert!(error.contains("URL"), "source validation must happen before SSH target validation: {error}");
    }

    #[test]
    fn remote_install_scripts_keep_local_paths_out_of_shell_and_replace_atomically() {
        let local = InstallSource::File(PathBuf::from("local path;$(touch bad)"));
        let script = remote_install_script(&local, None);
        assert!(script.contains("cat > \"$tmp\""));
        assert!(!script.contains("local path"));
        for expected in [
            "mktemp",
            "trap 'rm -f \"$tmp\"' 0",
            "chmod 755 \"$tmp\"",
            "mv -f \"$tmp\" \"$install_dir/ai-graph\"",
            "printf '%s\\n' \"$install_dir/ai-graph\"",
        ] {
            assert!(script.contains(expected), "{expected}");
        }
        let download = remote_install_script(&InstallSource::Url("https://example.com/ai-graph".into()), None);
        assert!(download.contains("curl -fsSL"));
        assert!(download.contains("wget -qO-"));
        assert!(!download.contains("cat >"));
        assert_eq!(posix_shell_quote("a'b"), "'a'\\''b'");
    }

    #[cfg(unix)]
    #[test]
    fn install_script_streams_binary_and_preserves_existing_target_on_empty_input() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TestDir::new();
        let incoming = dir.0.join("incoming-binary");
        let bytes = b"\x7fELF\0binary\xffpayload\n";
        std::fs::write(&incoming, bytes).unwrap();
        let script = remote_install_script(&InstallSource::File(incoming.clone()), None);
        let installed = Command::new("sh")
            .arg("-c")
            .arg(&script)
            .env("HOME", &dir.0)
            .stdin(Stdio::from(std::fs::File::open(&incoming).unwrap()))
            .output()
            .unwrap();
        assert!(installed.status.success(), "{}", output_diagnostics(&installed));
        let installed_path = PathBuf::from(parse_installed_path(&String::from_utf8_lossy(&installed.stdout)).unwrap());
        assert_eq!(std::fs::read(&installed_path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&installed_path).unwrap().permissions().mode() & 0o777, 0o755);
        let failed =
            Command::new("sh").arg("-c").arg(&script).env("HOME", &dir.0).stdin(Stdio::null()).output().unwrap();
        assert!(!failed.status.success());
        assert_eq!(
            std::fs::read(&installed_path).unwrap(),
            bytes,
            "failed installation must retain the old executable"
        );
        assert_eq!(
            std::fs::read_dir(installed_path.parent().unwrap()).unwrap().count(),
            1,
            "failed temporary file is removed"
        );
    }

    #[test]
    fn a_damaged_cached_download_is_thrown_away_and_a_hand_placed_file_is_kept() {
        let dir = TestDir::new();
        let file = dir.0.join("ai-graph-linux-x86_64");
        assert!(!cache_is_intact(&file));
        std::fs::write(&file, b"abc").unwrap();
        assert!(cache_is_intact(&file), "no checksum: the user put it there");
        std::fs::write(checksum_path(&file), release::file_sha256(&file).unwrap()).unwrap();
        assert!(cache_is_intact(&file));
        std::fs::write(&file, b"abd").unwrap();
        assert!(!cache_is_intact(&file));
        assert!(!file.exists() && !checksum_path(&file).exists());
    }

    #[test]
    fn the_install_script_checks_the_published_checksum_before_replacing() {
        let sha = "a".repeat(64);
        let script = remote_install_script(&InstallSource::Url("https://example.com/x".into()), Some(&sha));
        let check = script.find(&format!("!= '{sha}'")).expect("compares with the published value");
        assert!(check < script.find("mv -f").unwrap());
        assert!(!remote_install_script(&InstallSource::File("x".into()), None).contains("sha256sum"));
    }

    #[cfg(unix)]
    #[test]
    fn a_wrong_checksum_keeps_the_installed_executable() {
        let dir = TestDir::new();
        let incoming = dir.0.join("incoming");
        std::fs::write(&incoming, b"new").unwrap();
        let run = |sha: &str| {
            Command::new("sh")
                .arg("-c")
                .arg(remote_install_script(&InstallSource::File(incoming.clone()), Some(sha)))
                .env("HOME", &dir.0)
                .stdin(Stdio::from(std::fs::File::open(&incoming).unwrap()))
                .output()
                .unwrap()
        };
        let installed = dir.0.join(".ai-graph/bin/ai-graph");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, b"old").unwrap();
        let bad = run(&"0".repeat(64));
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("SHA-256"));
        assert_eq!(std::fs::read(&installed).unwrap(), b"old");
        let good = run(&release::file_sha256(&incoming).unwrap());
        assert!(good.status.success(), "{}", output_diagnostics(&good));
        assert_eq!(std::fs::read(&installed).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn quoted_posix_command_executes_literal_path_with_shell_metacharacters() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TestDir::new();
        let executable_dir = dir.0.join("O'Brien $work `literal` path");
        std::fs::create_dir(&executable_dir).unwrap();
        let executable = executable_dir.join("ai-graph");
        std::fs::write(&executable, b"#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let quoted = remote_command(Some(executable.to_str().unwrap()));
        let output = Command::new("sh").arg("-c").arg(format!("{quoted} connect-info --json")).output().unwrap();
        assert!(output.status.success(), "{}", output_diagnostics(&output));
        assert_eq!(output.stdout, b"connect-info\n--json\n");
    }

    #[test]
    fn installed_path_parser_ignores_banners_and_requires_final_absolute_executable() {
        assert_eq!(
            parse_installed_path("Welcome\r\n/home/me/.ai-graph/bin/ai-graph\r\n\n").unwrap(),
            "/home/me/.ai-graph/bin/ai-graph"
        );
        assert_eq!(
            parse_installed_path("banner\n/Users/My User/.ai-graph/bin/ai-graph\n").unwrap(),
            "/Users/My User/.ai-graph/bin/ai-graph"
        );
        for output in [
            "",
            "banner",
            "relative/ai-graph",
            "/tmp/other-binary",
            "error: /home/me/.ai-graph/bin/ai-graph",
            "/home/me/.ai-graph/bin/ai-graph\nfailed",
            "/home/\0me/ai-graph",
        ] {
            assert!(parse_installed_path(output).is_err(), "{output:?}");
        }
    }

    #[test]
    fn installer_ssh_command_keeps_transport_options_and_port_override() {
        let cfg = MachineCfg {
            target: "me@box:2222".into(),
            identity_file: Some("C:\\keys with spaces\\id".into()),
            ..Default::default()
        };
        let command = ssh_command(&cfg, "uname -sm").unwrap();
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=8",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-p",
                "2222",
                "-o",
                "IdentitiesOnly=yes",
                "-i",
                "C:\\keys with spaces\\id",
                "--",
                "me@box",
                "uname -sm"
            ]
        );
        let cfg = MachineCfg { ssh_port: Some(2200), ..cfg };
        assert!(ssh_command(&cfg, "uname -sm").unwrap().get_args().any(|arg| arg == "2200"));
    }
}
