//! `SSH_ASKPASS` loopback bridge so OpenSSH password, passphrase, 2FA/OTP and host-key prompts
//! are answered in a GUI modal without writing secrets to disk or spawning a console window.
// The server side only runs in the desktop app; the headless build keeps the askpass client.
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

use std::collections::{HashMap, VecDeque};
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

pub const ENV_ASKPASS_MODE: &str = "AI_GRAPH_ASKPASS_MODE";
pub const ENV_ASKPASS_PORT: &str = "AI_GRAPH_ASKPASS_PORT";
pub const ENV_ASKPASS_NONCE: &str = "AI_GRAPH_ASKPASS_NONCE";
pub const ENV_ASKPASS_MACHINE: &str = "AI_GRAPH_ASKPASS_MACHINE";
const NONCE_HEADER: &str = "X-Askpass-Nonce";
const PROMPT_WAIT_TIMEOUT: Duration = Duration::from_secs(180);
const CACHE_TTL: Duration = Duration::from_secs(60);

/// Global count of askpass prompts currently waiting for a user response, so tunnel
/// startup deadlines pause while the user types a password or OTP.
static INFLIGHT_ASKPASS: AtomicUsize = AtomicUsize::new(0);

/// Returns true while any askpass prompt is waiting on user input.
pub fn has_inflight_askpass() -> bool {
    INFLIGHT_ASKPASS.load(Ordering::Relaxed) > 0
}

struct InflightGuard;

impl InflightGuard {
    fn new() -> Self {
        INFLIGHT_ASKPASS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        INFLIGHT_ASKPASS.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskpassEnv {
    pub port: u16,
    pub nonce: String,
    pub machine: Option<String>,
}

impl AskpassEnv {
    pub fn with_machine(mut self, machine: impl Into<String>) -> Self {
        let label = machine.into();
        let trimmed = label.trim();
        self.machine = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AskpassKind {
    Password,
    Passphrase,
    HostKeyConfirm,
    Otp,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskpassPrompt {
    pub kind: AskpassKind,
    pub raw: String,
    pub title: String,
    pub is_secret: bool,
    pub machine: Option<String>,
}

/// Classifies an OpenSSH askpass prompt string for the GUI dialog.
pub fn classify_askpass_prompt(raw: &str) -> AskpassPrompt {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (kind, title, is_secret) = if lower.contains("yes/no") || lower.contains("continue connecting") {
        (AskpassKind::HostKeyConfirm, "호스트 키 지문 확인", false)
    } else if lower.contains("passphrase") {
        (AskpassKind::Passphrase, "SSH 키 암호(패스프레이즈) 입력", true)
    } else if lower.contains("verification code")
        || lower.contains("one-time")
        || lower.contains("otp")
        || lower.contains("authenticator")
        || lower.contains("2fa")
        || lower.contains("token")
    {
        (AskpassKind::Otp, "2단계 인증 코드(OTP) 입력", false)
    } else if lower.contains("password") {
        (AskpassKind::Password, "SSH 비밀번호 입력", true)
    } else {
        (AskpassKind::Other, "SSH 인증 입력", true)
    };
    AskpassPrompt { kind, raw: trimmed.to_string(), title: title.to_string(), is_secret, machine: None }
}

/// A pending askpass prompt waiting for the user's answer (or cancellation).
pub struct AskpassRequest {
    pub prompt: AskpassPrompt,
    reply: Mutex<Option<mpsc::Sender<Option<String>>>>,
    expired: AtomicBool,
}

impl AskpassRequest {
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn respond(&self, answer: Option<String>) {
        if let Some(tx) = self.reply.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(answer);
        }
    }

    /// True once the 180 s prompt wait timed out or the server stopped.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn is_expired(&self) -> bool {
        self.expired.load(Ordering::Acquire)
    }

    fn mark_expired(&self) {
        self.expired.store(true, Ordering::Release);
        self.respond(None);
    }
}

type CacheKey = (Option<String>, AskpassKind, String);
type AnswerCache = Arc<Mutex<HashMap<CacheKey, (String, Instant)>>>;

fn is_cacheable_kind(kind: AskpassKind) -> bool {
    matches!(kind, AskpassKind::Password | AskpassKind::Passphrase | AskpassKind::HostKeyConfirm)
}

/// Loopback HTTP server that receives prompts from child `ai-graph` askpass invocations.
pub struct AskpassServer {
    env: AskpassEnv,
    pending: Arc<Mutex<VecDeque<Arc<AskpassRequest>>>>,
    inflight: Arc<Mutex<Vec<Weak<AskpassRequest>>>>,
    cache: AnswerCache,
    server: Mutex<Option<Arc<tiny_http::Server>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    shutdown: Arc<AtomicBool>,
}

impl AskpassServer {
    pub fn start() -> Result<Self> {
        let server = Arc::new(
            tiny_http::Server::http("127.0.0.1:0").map_err(|e| anyhow::anyhow!("binding askpass server: {e}"))?,
        );
        let port = server.server_addr().to_ip().context("askpass server has no IP address")?.port();
        let nonce = crate::remote::random_token();
        let pending = Arc::new(Mutex::new(VecDeque::new()));
        let inflight = Arc::new(Mutex::new(Vec::new()));
        let cache: AnswerCache = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread = {
            let (server, pending, inflight, cache, shutdown, nonce) = (
                server.clone(),
                pending.clone(),
                inflight.clone(),
                cache.clone(),
                shutdown.clone(),
                nonce.clone(),
            );
            std::thread::spawn(move || serve_askpass(server, pending, inflight, cache, shutdown, nonce))
        };
        Ok(Self {
            env: AskpassEnv { port, nonce, machine: None },
            pending,
            inflight,
            cache,
            server: Mutex::new(Some(server)),
            thread: Mutex::new(Some(thread)),
            shutdown,
        })
    }

    pub fn env(&self) -> AskpassEnv {
        self.env.clone()
    }

    /// Pops the next non-expired queued askpass request for the GUI to display, if any.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn next_request(&self) -> Option<Arc<AskpassRequest>> {
        let mut queue = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(req) = queue.pop_front() {
            if !req.is_expired() {
                return Some(req);
            }
        }
        None
    }

    pub fn stop(&self) {
        if self.shutdown.swap(true, Ordering::Relaxed) {
            return;
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
        // Cancel both queued prompts and prompts already popped by the UI.
        let queued: Vec<_> = self.pending.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        for req in queued {
            req.mark_expired();
        }
        let active: Vec<_> = self.inflight.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        for weak in active {
            if let Some(req) = weak.upgrade() {
                req.mark_expired();
            }
        }
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(s) = &server {
            s.unblock();
        }
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.join().ok();
        }
        drop(server);
        let nudge = SocketAddr::from(([127, 0, 0, 1], self.env.port));
        TcpStream::connect_timeout(&nudge, Duration::from_millis(150)).ok();
    }
}

impl Drop for AskpassServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

fn serve_askpass(
    server: Arc<tiny_http::Server>,
    pending: Arc<Mutex<VecDeque<Arc<AskpassRequest>>>>,
    inflight: Arc<Mutex<Vec<Weak<AskpassRequest>>>>,
    cache: AnswerCache,
    shutdown: Arc<AtomicBool>,
    nonce: String,
) {
    while let Ok(req) = server.recv() {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        let (pending, inflight, cache, nonce) = (pending.clone(), inflight.clone(), cache.clone(), nonce.clone());
        std::thread::spawn(move || handle_askpass_http(req, &pending, &inflight, &cache, &nonce, PROMPT_WAIT_TIMEOUT));
    }
}

fn handle_askpass_http(
    mut req: tiny_http::Request,
    pending: &Arc<Mutex<VecDeque<Arc<AskpassRequest>>>>,
    inflight: &Arc<Mutex<Vec<Weak<AskpassRequest>>>>,
    cache: &AnswerCache,
    nonce: &str,
    wait_timeout: Duration,
) {
    let valid_nonce = req
        .headers()
        .iter()
        .any(|h| h.field.equiv(NONCE_HEADER) && ct_eq(h.value.as_str().trim().as_bytes(), nonce.as_bytes()));
    if !valid_nonce || req.url() != "/askpass" || *req.method() != tiny_http::Method::Post {
        let resp = tiny_http::Response::from_string(r#"{"ok":false}"#).with_status_code(401);
        req.respond(resp).ok();
        return;
    }
    let mut body = String::new();
    let _ = req.as_reader().take(16 * 1024).read_to_string(&mut body);
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let raw_prompt = parsed["prompt"].as_str().unwrap_or_default();
    let machine = parsed["machine"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut prompt = classify_askpass_prompt(raw_prompt);
    prompt.machine = machine.clone();

    let cache_key: CacheKey = (machine, prompt.kind, prompt.raw.clone());
    if is_cacheable_kind(prompt.kind) {
        let now = Instant::now();
        let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (_, ts)| now.duration_since(*ts) < CACHE_TTL);
        if let Some((cached_answer, _)) = map.remove(&cache_key) {
            let payload = json!({ "ok": true, "answer": cached_answer });
            let resp = tiny_http::Response::from_string(payload.to_string()).with_status_code(200);
            req.respond(resp).ok();
            return;
        }
    }

    let (tx, rx) = mpsc::channel();
    let item = Arc::new(AskpassRequest {
        prompt: prompt.clone(),
        reply: Mutex::new(Some(tx)),
        expired: AtomicBool::new(false),
    });
    {
        let mut active = inflight.lock().unwrap_or_else(|e| e.into_inner());
        active.retain(|w| w.strong_count() > 0);
        active.push(Arc::downgrade(&item));
    }
    pending.lock().unwrap_or_else(|e| e.into_inner()).push_back(item.clone());
    let _guard = InflightGuard::new();
    let answer = match rx.recv_timeout(wait_timeout) {
        Ok(ans) => ans,
        Err(_) => {
            item.mark_expired();
            let mut queue = pending.lock().unwrap_or_else(|e| e.into_inner());
            queue.retain(|queued| !Arc::ptr_eq(queued, &item));
            None
        }
    };
    if let Some(ref value) = answer
        && !value.is_empty()
        && is_cacheable_kind(prompt.kind)
    {
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(cache_key, (value.clone(), Instant::now()));
    }
    let payload = match answer {
        Some(value) => json!({ "ok": true, "answer": value }),
        None => json!({ "ok": false, "cancelled": true }),
    };
    let resp = tiny_http::Response::from_string(payload.to_string()).with_status_code(200);
    req.respond(resp).ok();
}

/// Configures a child `ssh` command to route interactive authentication prompts through `AskpassServer`.
pub fn apply_askpass_env(cmd: &mut Command, env: &AskpassEnv) {
    if let Ok(exe) = std::env::current_exe() {
        cmd.env("SSH_ASKPASS", exe);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", ":0");
        cmd.env(ENV_ASKPASS_MODE, "1");
        cmd.env(ENV_ASKPASS_PORT, env.port.to_string());
        cmd.env(ENV_ASKPASS_NONCE, &env.nonce);
        match env.machine.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(label) => {
                cmd.env(ENV_ASKPASS_MACHINE, label);
            }
            None => {
                cmd.env_remove(ENV_ASKPASS_MACHINE);
            }
        }
    }
}

/// Runs in askpass helper mode when OpenSSH invokes this executable with `AI_GRAPH_ASKPASS_*` env vars.
/// Returns `Some(exit_code)` if invoked as askpass, or `None` for normal app startup.
pub fn run_askpass_if_invoked(args: &[String]) -> Option<i32> {
    if std::env::var(ENV_ASKPASS_MODE).ok().as_deref().map(str::trim) != Some("1") {
        return None;
    }
    let port: u16 = std::env::var(ENV_ASKPASS_PORT).ok()?.trim().parse().ok()?;
    let nonce = std::env::var(ENV_ASKPASS_NONCE).ok()?;
    if port == 0 || nonce.trim().is_empty() {
        return None;
    }
    let machine = std::env::var(ENV_ASKPASS_MACHINE)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let prompt = args.join(" ");
    match query_parent_askpass(port, nonce.trim(), &prompt, machine.as_deref()) {
        Ok(Some(answer)) => {
            println!("{answer}");
            Some(0)
        }
        Ok(None) | Err(_) => Some(1),
    }
}

fn query_parent_askpass(port: u16, nonce: &str, prompt: &str, machine: Option<&str>) -> Result<Option<String>> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    stream.set_read_timeout(Some(PROMPT_WAIT_TIMEOUT + Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let body = json!({ "prompt": prompt, "machine": machine }).to_string();
    let req = format!(
        "POST /askpass HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{NONCE_HEADER}: {nonce}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").context("malformed askpass HTTP response")?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .context("malformed askpass HTTP status line")?;
    if status != 200 {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(body)?;
    if v["ok"].as_bool() == Some(true) {
        Ok(v["answer"].as_str().map(String::from))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_openssh_prompts() {
        let p = classify_askpass_prompt("ubuntu@10.0.0.5's password: ");
        assert_eq!(p.kind, AskpassKind::Password);
        assert!(p.is_secret);

        let k = classify_askpass_prompt("Enter passphrase for key '/Users/me/.ssh/id_ed25519': ");
        assert_eq!(k.kind, AskpassKind::Passphrase);
        assert!(k.is_secret);

        let h = classify_askpass_prompt("Are you sure you want to continue connecting (yes/no/[fingerprint])? ");
        assert_eq!(h.kind, AskpassKind::HostKeyConfirm);
        assert!(!h.is_secret);

        let o = classify_askpass_prompt("Verification code: ");
        assert_eq!(o.kind, AskpassKind::Otp);
        assert!(!o.is_secret);
    }

    #[test]
    fn askpass_server_roundtrips_caches_once_skips_otp_and_rejects_bad_nonce() {
        let srv = AskpassServer::start().unwrap();
        let env = srv.env().with_machine("prod-box");
        let env1 = env.clone();
        let handle = std::thread::spawn(move || {
            query_parent_askpass(env1.port, &env1.nonce, "user@host's password:", env1.machine.as_deref())
        });
        let mut req = None;
        for _ in 0..50 {
            if let Some(r) = srv.next_request() {
                req = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let req = req.expect("askpass request arrived");
        assert_eq!(req.prompt.kind, AskpassKind::Password);
        assert_eq!(req.prompt.machine.as_deref(), Some("prod-box"));
        assert!(!req.is_expired());
        req.respond(Some("s3cr3t".into()));
        assert_eq!(handle.join().unwrap().unwrap(), Some("s3cr3t".into()));

        // Same machine+kind+prompt is auto-answered once from the 60 s memory cache, then evicted.
        let cached = query_parent_askpass(env.port, &env.nonce, "user@host's password:", env.machine.as_deref()).unwrap();
        assert_eq!(cached, Some("s3cr3t".into()));
        assert!(srv.next_request().is_none());

        // OTP prompts are never cached.
        let env_otp = env.clone();
        let otp_handle = std::thread::spawn(move || {
            query_parent_askpass(env_otp.port, &env_otp.nonce, "Verification code:", env_otp.machine.as_deref())
        });
        let mut otp_req = None;
        for _ in 0..50 {
            if let Some(r) = srv.next_request() {
                otp_req = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let otp_req = otp_req.expect("otp prompt arrived");
        assert_eq!(otp_req.prompt.kind, AskpassKind::Otp);
        otp_req.respond(Some("123456".into()));
        assert_eq!(otp_handle.join().unwrap().unwrap(), Some("123456".into()));
        assert!(srv.cache.lock().unwrap().is_empty());

        // Wrong nonce is rejected immediately with 401 -> None.
        let bad = query_parent_askpass(env.port, "wrong-nonce", "password:", Some("prod-box"));
        assert!(bad.is_err() || bad.unwrap().is_none());
        srv.stop();
    }

    #[test]
    fn askpass_stop_expires_already_popped_request() {
        let srv = AskpassServer::start().unwrap();
        let env = srv.env();
        let env1 = env.clone();
        let handle = std::thread::spawn(move || {
            query_parent_askpass(env1.port, &env1.nonce, "user@host's password:", Some("m1"))
        });
        let mut req = None;
        for _ in 0..50 {
            if let Some(r) = srv.next_request() {
                req = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let req = req.expect("request popped by UI");
        assert!(!req.is_expired());
        srv.stop();
        assert!(req.is_expired());
        assert_eq!(handle.join().unwrap().unwrap(), None);
    }
}
