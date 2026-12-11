//! Connection diagnostics and SSH account setup, shared by the desktop and headless clients.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};

use super::{ConnState, MachineCfg, SshConfigEntry, parse_ssh_input, posix_shell_quote};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectStep {
    SshProbe,
    RemoteDaemon,
    Tunnel,
    Verify,
}

impl ConnectStep {
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn label(&self) -> &'static str {
        match self {
            Self::SshProbe => "SSH 접속 중…",
            Self::RemoteDaemon => "원격 데몬 확인·기동 중…",
            Self::Tunnel => "SSH 터널 여는 중…",
            Self::Verify => "백엔드 응답 확인 중…",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosisKind {
    Auth,
    HostKeyChanged,
    NotInstalled,
    Unreachable,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshDiagnosis {
    pub kind: DiagnosisKind,
    pub title: String,
    pub hint: String,
    pub raw: String,
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn diagnose_ssh_error(state: &ConnState) -> Option<SshDiagnosis> {
    let raw = match state {
        ConnState::AuthErr(raw) | ConnState::NotInstalled(raw) | ConnState::Error(raw) => raw,
        _ => return None,
    };
    let error = raw.to_ascii_lowercase();
    let (kind, title, hint) = if ["host key verification failed", "remote host identification has changed"]
        .iter()
        .any(|needle| error.contains(needle))
    {
        (
            DiagnosisKind::HostKeyChanged,
            "호스트 키가 변경되었어요",
            "서버가 재설치되었거나 IP가 바뀌었을 수 있어요. known_hosts에서 기존 키를 초기화한 뒤 다시 연결하세요.",
        )
    } else if ["unprotected private key file", "bad permissions", "bad owner or permissions"]
        .iter()
        .any(|needle| error.contains(needle))
    {
        (
            DiagnosisKind::Auth,
            "SSH 키 파일 권한이 너무 열려 있어요",
            "개인키 파일은 본인만 읽을 수 있어야 해요. Windows에서는 키 파일 속성 → 보안(또는 icacls)에서 다른 사용자 권한을 제거하세요.",
        )
    } else if error.contains("too many authentication failures") {
        (
            DiagnosisKind::Auth,
            "인증 시도 횟수가 초과되었어요",
            "기본 키가 너무 많이 시도됐어요. 머신 설정에서 이 서버용 키 파일을 직접 지정해 주세요.",
        )
    } else if error.contains("could not open a connection to your authentication agent")
        || error.contains("agent refused operation")
    {
        (
            DiagnosisKind::Auth,
            "SSH 에이전트에 연결하지 못했어요",
            "Windows ssh-agent 서비스가 실행 중인지 확인하고 `ssh-add`로 키를 등록해 주세요.",
        )
    } else if ["permission denied", "authentication failed", "no more authentication methods"]
        .iter()
        .any(|needle| error.contains(needle))
        || matches!(state, ConnState::AuthErr(_))
    {
        (
            DiagnosisKind::Auth,
            "SSH 인증이 필요해요",
            "비밀번호 1회 입력으로 SSH 키를 등록하거나, 올바른 키 파일을 선택하세요.",
        )
    } else if error.contains("could not resolve hostname") || error.contains("name or service not known") {
        (
            DiagnosisKind::Unreachable,
            "서버 주소를 찾지 못했어요",
            "서버 주소나 SSH 별칭이 맞는지 확인하세요. 사내 서버라면 VPN에 연결한 뒤 다시 시도하세요.",
        )
    } else if error.contains("connection refused") {
        (
            DiagnosisKind::Unreachable,
            "SSH 포트에 연결할 수 없어요",
            "서버에서 SSH 서비스가 실행 중인지, SSH 포트 번호와 방화벽 설정이 맞는지 확인하세요.",
        )
    } else if ["kex_exchange_identification", "connection reset by peer", "connection closed by remote host"]
        .iter()
        .any(|needle| error.contains(needle))
    {
        (
            DiagnosisKind::Unreachable,
            "서버가 SSH 연결을 즉시 끊었어요",
            "방화벽, Fail2ban 차단 또는 잘못된 포트(비-SSH 서비스)일 수 있어요. 서버 설정과 포트를 확인하세요.",
        )
    } else if error.contains("no route to host") || error.contains("network is unreachable") {
        (
            DiagnosisKind::Unreachable,
            "서버로 가는 네트워크 경로가 없어요",
            "인터넷·VPN 연결과 서버의 네트워크 상태를 확인한 뒤 다시 연결하세요.",
        )
    } else if error.contains("connection timed out") || error.contains("operation timed out") {
        (
            DiagnosisKind::Unreachable,
            "SSH 접속 시간이 초과되었어요",
            "서버가 켜져 있는지, 주소·포트가 맞는지 확인하세요. 방화벽이나 VPN이 SSH 접속을 막고 있을 수 있어요.",
        )
    } else if matches!(state, ConnState::NotInstalled(_)) {
        (
            DiagnosisKind::NotInstalled,
            "원격 서버에 ai-graph가 설치되어 있지 않아요",
            "'원격에 자동 설치'를 누르면 서버 OS에 맞는 바이너리를 자동으로 설치하고 연결해요.",
        )
    } else {
        (
            DiagnosisKind::Other,
            "SSH 연결에 실패했어요",
            "연결 대상과 SSH 설정을 확인하세요. 아래의 원본 오류 메시지에서 자세한 원인을 확인할 수 있어요.",
        )
    };
    Some(SshDiagnosis { kind, title: title.into(), hint: hint.into(), raw: raw.clone() })
}

fn ssh_directory() -> Result<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    Ok(PathBuf::from(home.filter(|value| !value.is_empty()).context("사용자 홈 디렉터리를 찾지 못했어요")?)
        .join(".ssh"))
}

fn quiet_command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn public_key_line(raw: &str) -> Result<String> {
    let key = raw.trim();
    if key.chars().any(char::is_control) {
        bail!("SSH 공개키는 한 줄이어야 해요");
    }
    let mut fields = key.split_whitespace();
    let kind = fields.next().unwrap_or_default();
    let data = fields.next().unwrap_or_default();
    if !matches!(
        kind,
        "ssh-ed25519"
            | "ssh-rsa"
            | "ecdsa-sha2-nistp256"
            | "ecdsa-sha2-nistp384"
            | "ecdsa-sha2-nistp521"
            | "sk-ssh-ed25519@openssh.com"
            | "sk-ecdsa-sha2-nistp256@openssh.com"
    ) || data.is_empty()
        || !data.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
    {
        bail!("올바른 SSH 공개키를 읽지 못했어요");
    }
    Ok(key.to_string())
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn ensure_local_ssh_key() -> Result<(PathBuf, String)> {
    ensure_ssh_key_in(&ssh_directory()?)
}

fn ensure_ssh_key_in(directory: &Path) -> Result<(PathBuf, String)> {
    for name in ["id_ed25519", "id_rsa", "id_ecdsa"] {
        let private = directory.join(name);
        let public = directory.join(format!("{name}.pub"));
        if private.is_file()
            && let Ok(raw) = std::fs::read_to_string(&public)
            && let Ok(key) = public_key_line(&raw)
        {
            return Ok((private, key));
        }
    }
    std::fs::create_dir_all(directory).context("SSH 키 디렉터리를 만들지 못했어요")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }
    let private = directory.join("id_ed25519");
    let public = directory.join("id_ed25519.pub");
    if private.exists() {
        // Recover an unencrypted key's missing public half, never replace a private key.
        let output = quiet_command("ssh-keygen")
            .args(["-y", "-P", "", "-f"])
            .arg(&private)
            .output()
            .context("기존 SSH 개인키의 공개키를 읽지 못했어요")?;
        if !output.status.success() {
            bail!(
                "기존 {} 키를 덮어쓰지 않았어요. 암호가 필요한 키라면 SSH 터미널에서 `ssh-keygen -y -f`로 공개키를 복구하거나 다른 키를 선택하세요. {}",
                private.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let key = public_key_line(&String::from_utf8_lossy(&output.stdout))?;
        // A concurrently created public half wins; do not overwrite it.
        use std::io::Write as _;
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&public) {
            Ok(mut file) => writeln!(file, "{key}")?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = public_key_line(&std::fs::read_to_string(&public)?)?;
                if existing.split_whitespace().take(2).ne(key.split_whitespace().take(2)) {
                    bail!(
                        "기존 개인키와 {}의 공개키가 달라요. 기존 파일을 확인한 뒤 다시 시도하세요",
                        public.display()
                    );
                }
            }
            Err(error) => return Err(error.into()),
        }
        return Ok((private, key));
    }
    let output = quiet_command("ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-f"])
        .arg(&private)
        .output()
        .context("SSH 키를 생성하지 못했어요. OpenSSH의 ssh-keygen 설치를 확인하세요")?;
    if !output.status.success() {
        bail!("SSH 키 생성에 실패했어요: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let key = public_key_line(&std::fs::read_to_string(&public).context("생성한 SSH 공개키를 읽지 못했어요")?)?;
    Ok((private, key))
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn key_setup_remote_command(pubkey_line: &str) -> String {
    let Ok(key) = public_key_line(pubkey_line) else {
        return format!("sh -c {}", posix_shell_quote("printf '%s\\n' '올바른 SSH 공개키를 선택하세요.' >&2; exit 1"));
    };
    let mut fields = key.split_whitespace();
    let kind = fields.next().unwrap();
    let data = fields.next().unwrap();
    // authorized_keys has either `type data comment` or `options type data comment`.
    // Options can contain quoted spaces; comments are never authentication keys.
    let matches_key = r#"function field_end(s, i, c, quoted, escaped) {
    quoted = escaped = 0
    for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (escaped) { escaped = 0; continue }
        if (c == "\\") { escaped = 1; continue }
        if (c == "\"") { quoted = !quoted; continue }
        if (!quoted && c ~ /[ \t]/) return i
    }
    return length(s) + 1
}
/^[ \t]*#/ { next }
{
    line = $0
    sub(/^[ \t]+/, "", line)
    end = field_end(line)
    first = substr(line, 1, end - 1)
    rest = substr(line, end)
    sub(/^[ \t]+/, "", rest)
    split(rest, parts, /[ \t]+/)
    if (first ~ /^(ssh-|ecdsa-|sk-)/) {
        if (first == key_type && parts[1] == key_data) found = 1
    } else if (parts[1] == key_type && parts[2] == key_data) found = 1
}
END { exit !found }"#;
    let script = format!(
        "set -eu\numask 077\nmkdir -p \"$HOME/.ssh\"\nchmod 700 \"$HOME/.ssh\"\nauthorized=\"$HOME/.ssh/authorized_keys\"\ntouch \"$authorized\"\nchmod 600 \"$authorized\"\nkey={}\nmatch_status=0\nawk -v key_type={} -v key_data={} {} \"$authorized\" || match_status=$?\nif [ \"$match_status\" -gt 1 ]; then exit \"$match_status\"; fi\nif [ \"$match_status\" -eq 1 ]; then\n  printf '\\n%s\\n' \"$key\" >> \"$authorized\"\nfi\nprintf '%s\\n' \"SSH 키 등록 완료! 이제 창에서 '다시 연결'을 눌러주세요.\"\n",
        posix_shell_quote(&key),
        posix_shell_quote(kind),
        posix_shell_quote(data),
        posix_shell_quote(matches_key)
    );
    format!("sh -c {}", posix_shell_quote(&script))
}

fn push_known_host_entries(names: &mut Vec<String>, host: &str, port: Option<u16>, entries: &[SshConfigEntry]) {
    let entry = entries.iter().find(|entry| entry.alias.eq_ignore_ascii_case(host));
    let hostname = entry.and_then(|entry| entry.hostname.as_deref()).unwrap_or(host);
    let port = port.or(entry.and_then(|entry| entry.port)).unwrap_or(22);
    for name in [host, hostname] {
        if !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
        if port != 22 {
            let bracketed = format!("[{name}]:{port}");
            if !names.contains(&bracketed) {
                names.push(bracketed);
            }
        }
    }
}

fn known_host_names(cfg: &MachineCfg, entries: &[SshConfigEntry]) -> Result<Vec<String>> {
    let parsed = parse_ssh_input(&cfg.target);
    let port = cfg.ssh_port.or(parsed.ssh_port);
    super::validate_target(&parsed.target, port)?;
    let host = parsed
        .target
        .rsplit_once('@')
        .map_or(parsed.target.as_str(), |(_, host)| host)
        .trim_start_matches('[')
        .trim_end_matches(']');
    let mut names = Vec::new();
    push_known_host_entries(&mut names, host, port, entries);
    if let Some(jumps) = cfg.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        for hop in jumps.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (hop_target, hop_port) = super::parse_ssh_target(hop);
            if super::validate_target(&hop_target, hop_port).is_ok() {
                let hop_host = hop_target
                    .rsplit_once('@')
                    .map_or(hop_target.as_str(), |(_, h)| h)
                    .trim_start_matches('[')
                    .trim_end_matches(']');
                push_known_host_entries(&mut names, hop_host, hop_port, entries);
            }
        }
    }
    Ok(names)
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub enum SshAgentStatus {
    Running { key_count: usize },
    Stopped,
    Unavailable(String),
}

/// Checks whether the local OpenSSH agent (`ssh-agent`) is running and how many keys are loaded.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn check_ssh_agent() -> SshAgentStatus {
    let output = match quiet_command("ssh-add").arg("-L").output() {
        Ok(o) => o,
        Err(e) => return SshAgentStatus::Unavailable(format!("{e}")),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    classify_ssh_agent_output(output.status.code(), &stdout, &stderr)
}

fn classify_ssh_agent_output(code: Option<i32>, stdout: &str, stderr: &str) -> SshAgentStatus {
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    if combined.contains("error connecting to agent")
        || combined.contains("could not open a connection")
        || combined.contains("unable to start ssh-agent")
        || combined.contains("service cannot be started")
    {
        return SshAgentStatus::Stopped;
    }
    if combined.contains("the agent has no identities") {
        return SshAgentStatus::Running { key_count: 0 };
    }
    if code == Some(0) {
        let count = stdout.lines().filter(|l| !l.trim().is_empty()).count();
        return SshAgentStatus::Running { key_count: count };
    }
    SshAgentStatus::Unavailable(stderr.trim().to_string())
}

/// Returns true if an SSH private key file appears to be protected by a passphrase.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn is_encrypted_ssh_key(path: &Path) -> bool {
    let expanded = path.to_str().map(super::ssh_input::expand_tilde).unwrap_or_else(|| path.to_path_buf());
    let Ok(raw) = std::fs::read_to_string(&expanded) else { return false };
    is_encrypted_ssh_key_content(&raw)
}

fn is_encrypted_ssh_key_content(raw: &str) -> bool {
    // Legacy PEM keys include `ENCRYPTED` in the header.
    if raw.lines().take(5).any(|l| l.contains("ENCRYPTED")) {
        return true;
    }
    // OpenSSH format (`-----BEGIN OPENSSH PRIVATE KEY-----`): base64-encoded binary header
    // starts with `openssh-key-v1\0` followed by u32 ciphername length + ciphername string.
    // Unencrypted keys have ciphername "none"; encrypted keys use e.g. "aes256-ctr" / "bcrypt".
    let mut lines = raw.lines().skip_while(|l| !l.contains("BEGIN OPENSSH PRIVATE KEY"));
    if lines.next().is_none() {
        return false;
    }
    let b64: String = lines.take_while(|l| !l.contains("END OPENSSH PRIVATE KEY")).map(str::trim).collect();
    if b64.is_empty() {
        return false;
    }
    let decoded = decode_base64_prefix(&b64, 64);
    const MAGIC: &[u8] = b"openssh-key-v1\0";
    if decoded.len() < MAGIC.len() + 8 || !decoded.starts_with(MAGIC) {
        return false;
    }
    let len = u32::from_be_bytes([
        decoded[MAGIC.len()],
        decoded[MAGIC.len() + 1],
        decoded[MAGIC.len() + 2],
        decoded[MAGIC.len() + 3],
    ]) as usize;
    let start = MAGIC.len() + 4;
    if decoded.len() < start + len {
        return false;
    }
    &decoded[start..start + len] != b"none"
}

fn decode_base64_prefix(input: &str, max_bytes: usize) -> Vec<u8> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(max_bytes);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in input.as_bytes() {
        if b == b'=' {
            break;
        }
        let Some(v) = val(b) else { continue };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
            if out.len() >= max_bytes {
                break;
            }
        }
    }
    out
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn remove_known_host(cfg: &MachineCfg) -> Result<()> {
    let names = known_host_names(cfg, &super::ssh_config_entries())?;
    if !ssh_directory()?.join("known_hosts").exists() {
        return Ok(());
    }
    for name in names {
        let output = quiet_command("ssh-keygen")
            .arg("-R")
            .arg(&name)
            .output()
            .context("저장된 SSH 호스트 키를 초기화하지 못했어요")?;
        if !output.status.success() {
            bail!("{name}의 SSH 호스트 키 초기화에 실패했어요: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let seq = super::super::SAVE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("aig-ssh-support-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn diagnoses_preserve_raw_errors_and_distinguish_causes() {
        for (raw, kind) in [
            ("Host key verification failed", DiagnosisKind::HostKeyChanged),
            ("WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!", DiagnosisKind::HostKeyChanged),
            ("Permission denied (publickey)", DiagnosisKind::Auth),
            ("Authentication failed", DiagnosisKind::Auth),
            ("no more authentication methods available", DiagnosisKind::Auth),
            ("Connection timed out", DiagnosisKind::Unreachable),
            ("Operation timed out", DiagnosisKind::Unreachable),
            ("Could not resolve hostname badhost", DiagnosisKind::Unreachable),
            ("Connection refused", DiagnosisKind::Unreachable),
            ("No route to host", DiagnosisKind::Unreachable),
            ("unexpected EOF", DiagnosisKind::Other),
        ] {
            let diagnosis = diagnose_ssh_error(&ConnState::Error(raw.into())).unwrap();
            assert_eq!(diagnosis.kind, kind, "{raw}");
            assert_eq!(diagnosis.raw, raw);
            assert!(!diagnosis.title.is_empty() && !diagnosis.hint.is_empty());
        }
        assert_eq!(
            diagnose_ssh_error(&ConnState::NotInstalled("command not found".into())).unwrap().kind,
            DiagnosisKind::NotInstalled
        );
        assert_eq!(
            diagnose_ssh_error(&ConnState::AuthErr("Host key verification failed".into())).unwrap().kind,
            DiagnosisKind::HostKeyChanged
        );
        for state in [
            ConnState::Off,
            ConnState::Connecting,
            ConnState::Installing,
            ConnState::Connected { proto_mismatch: false, remote_os: "linux".into() },
        ] {
            assert!(diagnose_ssh_error(&state).is_none());
        }
        for step in [ConnectStep::SshProbe, ConnectStep::RemoteDaemon, ConnectStep::Tunnel, ConnectStep::Verify] {
            assert!(step.label().ends_with('…'));
        }
    }

    #[test]
    fn existing_key_pairs_are_preferred_without_generating_or_overwriting() {
        let dir = TestDir::new();
        std::fs::write(dir.0.join("id_rsa"), "private").unwrap();
        std::fs::write(dir.0.join("id_rsa.pub"), "ssh-rsa AAAABBBB rsa-comment\n").unwrap();
        assert_eq!(ensure_ssh_key_in(&dir.0).unwrap().0, dir.0.join("id_rsa"));
        std::fs::write(dir.0.join("id_ed25519"), "keep this private key").unwrap();
        std::fs::write(dir.0.join("id_ed25519.pub"), "ssh-ed25519 AAAACCCC ed-comment\n").unwrap();
        assert_eq!(
            ensure_ssh_key_in(&dir.0).unwrap(),
            (dir.0.join("id_ed25519"), "ssh-ed25519 AAAACCCC ed-comment".into())
        );
        assert_eq!(std::fs::read_to_string(dir.0.join("id_ed25519")).unwrap(), "keep this private key");
        assert!(public_key_line("ssh-ed25519 AAAA\nssh-rsa BBBB").is_err());
        assert!(public_key_line("not a key").is_err());
    }

    #[test]
    fn known_hosts_reset_removes_ipv6_and_resolved_alias_nonstandard_ports() {
        let cfg = MachineCfg { target: "user@[::1]:2222".into(), ..Default::default() };
        assert_eq!(known_host_names(&cfg, &[]).unwrap(), vec!["::1", "[::1]:2222"]);
        let cfg = MachineCfg { target: "workbox".into(), ..Default::default() };
        let entries = vec![SshConfigEntry {
            alias: "workbox".into(),
            hostname: Some("server.example".into()),
            port: Some(2200),
            user: None,
            identity_file: None,
            proxy_jump: None,
        }];
        assert_eq!(
            known_host_names(&cfg, &entries).unwrap(),
            vec!["workbox", "[workbox]:2200", "server.example", "[server.example]:2200"]
        );
        assert!(known_host_names(&MachineCfg { target: "bad target".into(), ..cfg }, &[]).is_err());
    }

    #[test]
    fn setup_command_quotes_public_key_comments_and_rejects_multiline_keys() {
        let command = key_setup_remote_command("ssh-ed25519 AAAABBBB O'Brien $(touch injected) `cmd`");
        assert!(command.starts_with("sh -c '"));
        assert!(command.contains("authorized_keys"));
        assert!(command.contains("awk -v"));
        assert!(command.contains("chmod 600"));
        assert!(key_setup_remote_command("ssh-ed25519 AAAA\nssh-rsa BBBB").contains("exit 1"));
    }

    #[test]
    fn diagnoses_extra_openssh_errors_and_known_hosts_includes_proxy_jump() {
        for (raw, kind) in [
            ("WARNING: UNPROTECTED PRIVATE KEY FILE!", DiagnosisKind::Auth),
            ("Received disconnect: Too many authentication failures", DiagnosisKind::Auth),
            ("Could not open a connection to your authentication agent.", DiagnosisKind::Auth),
            ("kex_exchange_identification: read: Connection reset by peer", DiagnosisKind::Unreachable),
        ] {
            let d = diagnose_ssh_error(&ConnState::Error(raw.into())).unwrap();
            assert_eq!(d.kind, kind, "{raw}");
        }
        let cfg = MachineCfg {
            target: "alice@internal".into(),
            proxy_jump: Some("bob@bastion:2222,hop2".into()),
            ..Default::default()
        };
        let names = known_host_names(&cfg, &[]).unwrap();
        assert!(names.contains(&"internal".to_string()));
        assert!(names.contains(&"bastion".to_string()));
        assert!(names.contains(&"[bastion]:2222".to_string()));
        assert!(names.contains(&"hop2".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn setup_command_is_idempotent_and_preserves_literal_comments_and_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TestDir::new();
        let key = "ssh-ed25519 AAAABBBB O'Brien $(touch injected) `cmd`";
        let command = key_setup_remote_command(key);
        std::fs::create_dir(dir.0.join(".ssh")).unwrap();
        let authorized = dir.0.join(".ssh/authorized_keys");
        let prior = "# ssh-ed25519 AAAABBBB disabled key\nssh-rsa CCCCDDDD a comment mentions ssh-ed25519 AAAABBBB";
        std::fs::write(&authorized, prior).unwrap();
        for _ in 0..2 {
            let output =
                Command::new("sh").arg("-c").arg(&command).current_dir(&dir.0).env("HOME", &dir.0).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        assert_eq!(std::fs::read_to_string(&authorized).unwrap(), format!("{prior}\n{key}\n"));
        assert!(!dir.0.join("injected").exists());
        assert_eq!(std::fs::metadata(&authorized).unwrap().permissions().mode() & 0o777, 0o600);
        // An existing key with restrictions must not gain an unrestricted duplicate.
        let restricted = "command=\"printf 'spaces ssh-rsa FAKE'\",no-pty ssh-ed25519 AAAABBBB old-comment\n";
        std::fs::write(&authorized, restricted).unwrap();
        let output = Command::new("sh").arg("-c").arg(&command).env("HOME", &dir.0).output().unwrap();
        assert!(output.status.success());
        assert_eq!(std::fs::read_to_string(&authorized).unwrap(), restricted);
    }
}
