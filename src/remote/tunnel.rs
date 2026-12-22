//! SSH port forwarding to a remote machine's API.

use super::*;

// ───────────────────────────── SSH tunnel ─────────────────────────────

/// An `ssh -N -L` child process forwarding a local port to the remote machine's API port.
/// The process is killed on `stop` or drop.
pub struct SshTunnel {
    target: String,
    local_port: u16,
    child: Mutex<Option<Child>>,
    stderr: Arc<Mutex<String>>,
}

impl SshTunnel {
    /// A tunnel with no `ssh` behind it, for tests of what holds one.
    #[cfg(all(test, feature = "gui"))]
    pub fn idle() -> Self {
        Self { target: "test".into(), local_port: 0, child: Mutex::default(), stderr: Arc::default() }
    }

    /// Starts `ssh` forwarding `127.0.0.1:<local_port>` → the target's `127.0.0.1:<remote_port>`.
    /// `local_port: None` picks a free port. Fails right away if `ssh` can't start or exits at once
    /// (bad host, auth, or the forward can't be set up); use [`SshTunnel::wait_ready`] to wait until
    /// the forward accepts connections.
    #[cfg(test)]
    pub fn start(
        ssh_target: &str,
        remote_port: u16,
        local_port: Option<u16>,
        ssh_port: Option<u16>,
        identity_file: Option<&str>,
    ) -> anyhow::Result<Self> {
        Self::start_with_options(ssh_target, remote_port, local_port, ssh_port, identity_file, None, None)
    }

    pub fn start_with_options(
        ssh_target: &str,
        remote_port: u16,
        local_port: Option<u16>,
        ssh_port: Option<u16>,
        identity_file: Option<&str>,
        proxy_jump: Option<&str>,
        askpass: Option<&crate::machines::AskpassEnv>,
    ) -> anyhow::Result<Self> {
        let target = ssh_target.trim();
        validate_ssh_target(target)?;
        let local_port = match local_port {
            Some(p) if p != 0 => p,
            _ => free_local_port()?,
        };
        let args = ssh_args(
            target,
            remote_port,
            local_port,
            ssh_port,
            identity_file.map(str::trim).filter(|s| !s.is_empty()),
            proxy_jump.map(str::trim).filter(|s| !s.is_empty()),
            askpass.is_none(),
        );
        let mut cmd = Command::new("ssh");
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        if let Some(env) = askpass {
            crate::machines::apply_askpass_env(&mut cmd, env);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().context("could not start `ssh` (is OpenSSH installed and on PATH?)")?;
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(pipe) = child.stderr.take() {
            let sink = stderr.clone();
            std::thread::spawn(move || drain_stderr(pipe, sink));
        }
        let tunnel = Self { target: target.to_string(), local_port, child: Mutex::new(Some(child)), stderr };
        // Catch immediate failures (unknown host, refused auth, port in use) before reporting success.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(400) {
            if !tunnel.is_alive() {
                std::thread::sleep(Duration::from_millis(100));
                bail!("ssh exited: {}", tunnel.last_error().unwrap_or_else(|| "no output".into()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(tunnel)
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn is_alive(&self) -> bool {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// What `ssh` last wrote to stderr (trimmed), if anything.
    pub fn last_error(&self) -> Option<String> {
        let s = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    }

    /// Blocks until the local end accepts connections, ssh dies, or `timeout` passes.
    pub fn wait_ready(&self, timeout: Duration) -> anyhow::Result<()> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.local_port));
        let start = Instant::now();
        loop {
            if !self.is_alive() {
                bail!("ssh exited: {}", self.last_error().unwrap_or_else(|| "no output".into()));
            }
            if TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                bail!("the tunnel to {} did not come up within {:?}", self.target, timeout);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Kills the ssh process. Idempotent.
    pub fn stop(&self) {
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            c.kill().ok();
            c.wait().ok();
        }
    }
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Rejects targets that ssh would parse as options (e.g. `-oProxyCommand=…`) or split.
pub(super) fn validate_ssh_target(target: &str) -> anyhow::Result<()> {
    if target.is_empty() {
        bail!("the SSH target is empty");
    }
    if target.starts_with('-') || target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("invalid SSH target {target:?}");
    }
    Ok(())
}

pub(super) fn ssh_args(
    target: &str,
    remote_port: u16,
    local_port: u16,
    ssh_port: Option<u16>,
    identity: Option<&str>,
    proxy_jump: Option<&str>,
    batch_mode: bool,
) -> Vec<String> {
    let mut args: Vec<String> = ["-N", "-T", "-C"].map(String::from).to_vec();
    let mut opts = vec![
        "ExitOnForwardFailure=yes",
        "ServerAliveInterval=5",
        "ServerAliveCountMax=3",
        "TCPKeepAlive=yes",
        "ConnectTimeout=10",
        "StrictHostKeyChecking=accept-new",
    ];
    if batch_mode {
        opts.push("BatchMode=yes");
    }
    for opt in opts {
        args.push("-o".into());
        args.push(opt.into());
    }
    if let Some(jump) = proxy_jump {
        args.push("-J".into());
        args.push(jump.to_string());
    }
    if let Some(p) = ssh_port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    if let Some(i) = identity {
        args.push("-o".into());
        args.push("IdentitiesOnly=yes".into());
        args.push("-i".into());
        args.push(i.to_string());
    }
    args.push("-L".into());
    args.push(format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"));
    // `--` ends option parsing so the target is never read as a flag.
    args.push("--".into());
    args.push(target.to_string());
    args
}

pub(super) fn free_local_port() -> anyhow::Result<u16> {
    let l = TcpListener::bind("127.0.0.1:0").context("finding a free local port")?;
    Ok(l.local_addr()?.port())
}

pub(super) fn drain_stderr(mut pipe: impl std::io::Read, sink: Arc<Mutex<String>>) {
    const KEEP: usize = 4096;
    let mut buf = [0u8; 1024];
    while let Ok(n) = pipe.read(&mut buf) {
        if n == 0 {
            break;
        }
        let mut s = sink.lock().unwrap_or_else(|e| e.into_inner());
        s.push_str(&String::from_utf8_lossy(&buf[..n]));
        if s.len() > KEEP {
            let mut cut = s.len() - KEEP;
            while !s.is_char_boundary(cut) {
                cut += 1;
            }
            s.drain(..cut);
        }
    }
}
