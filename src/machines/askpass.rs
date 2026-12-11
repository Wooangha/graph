//! `SSH_ASKPASS` loopback bridge so OpenSSH password, passphrase, 2FA/OTP and host-key prompts
//! are answered in a GUI modal without writing secrets to disk or spawning a console window.
// The server side only runs in the desktop app; the headless build keeps the askpass client.
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

pub const ENV_ASKPASS_PORT: &str = "AI_GRAPH_ASKPASS_PORT";
pub const ENV_ASKPASS_NONCE: &str = "AI_GRAPH_ASKPASS_NONCE";
const NONCE_HEADER: &str = "X-Askpass-Nonce";
const PROMPT_WAIT_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskpassEnv {
    pub port: u16,
    pub nonce: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    AskpassPrompt { kind, raw: trimmed.to_string(), title: title.to_string(), is_secret }
}

/// A pending askpass prompt waiting for the user's answer (or cancellation).
pub struct AskpassRequest {
    pub prompt: AskpassPrompt,
    reply: Mutex<Option<mpsc::Sender<Option<String>>>>,
}

impl AskpassRequest {
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn respond(&self, answer: Option<String>) {
        if let Some(tx) = self.reply.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(answer);
        }
    }
}

/// Loopback HTTP server that receives prompts from child `ai-graph` askpass invocations.
pub struct AskpassServer {
    env: AskpassEnv,
    pending: Arc<Mutex<VecDeque<Arc<AskpassRequest>>>>,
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
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread = {
            let (server, pending, shutdown, nonce) = (server.clone(), pending.clone(), shutdown.clone(), nonce.clone());
            std::thread::spawn(move || serve_askpass(server, pending, shutdown, nonce))
        };
        Ok(Self {
            env: AskpassEnv { port, nonce },
            pending,
            server: Mutex::new(Some(server)),
            thread: Mutex::new(Some(thread)),
            shutdown,
        })
    }

    pub fn env(&self) -> AskpassEnv {
        self.env.clone()
    }

    /// Pops the next queued askpass request for the GUI to display, if any.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn next_request(&self) -> Option<Arc<AskpassRequest>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
    }

    pub fn stop(&self) {
        if self.shutdown.swap(true, Ordering::Relaxed) {
            return;
        }
        // Cancel any still-queued prompts so waiting SSH processes exit promptly.
        let queued: Vec<_> = self.pending.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        for req in queued {
            req.respond(None);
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

fn serve_askpass(
    server: Arc<tiny_http::Server>,
    pending: Arc<Mutex<VecDeque<Arc<AskpassRequest>>>>,
    shutdown: Arc<AtomicBool>,
    nonce: String,
) {
    while let Ok(req) = server.recv() {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        let (pending, nonce) = (pending.clone(), nonce.clone());
        std::thread::spawn(move || handle_askpass_http(req, &pending, &nonce));
    }
}

fn handle_askpass_http(
    mut req: tiny_http::Request,
    pending: &Arc<Mutex<VecDeque<Arc<AskpassRequest>>>>,
    nonce: &str,
) {
    let valid_nonce = req
        .headers()
        .iter()
        .any(|h| h.field.equiv(NONCE_HEADER) && h.value.as_str().trim() == nonce);
    if !valid_nonce || req.url() != "/askpass" || *req.method() != tiny_http::Method::Post {
        let resp = tiny_http::Response::from_string(r#"{"ok":false}"#).with_status_code(401);
        req.respond(resp).ok();
        return;
    }
    let mut body = String::new();
    let _ = req.as_reader().take(16 * 1024).read_to_string(&mut body);
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let raw_prompt = parsed["prompt"].as_str().unwrap_or_default();
    let prompt = classify_askpass_prompt(raw_prompt);
    let (tx, rx) = mpsc::channel();
    let item = Arc::new(AskpassRequest { prompt, reply: Mutex::new(Some(tx)) });
    pending.lock().unwrap_or_else(|e| e.into_inner()).push_back(item);
    let answer = rx.recv_timeout(PROMPT_WAIT_TIMEOUT).ok().flatten();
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
        cmd.env(ENV_ASKPASS_PORT, env.port.to_string());
        cmd.env(ENV_ASKPASS_NONCE, &env.nonce);
    }
}

/// Runs in askpass helper mode when OpenSSH invokes this executable with `AI_GRAPH_ASKPASS_*` env vars.
/// Returns `Some(exit_code)` if invoked as askpass, or `None` for normal app startup.
pub fn run_askpass_if_invoked(args: &[String]) -> Option<i32> {
    let port: u16 = std::env::var(ENV_ASKPASS_PORT).ok()?.trim().parse().ok()?;
    let nonce = std::env::var(ENV_ASKPASS_NONCE).ok()?;
    if port == 0 || nonce.trim().is_empty() {
        return None;
    }
    let prompt = args.join(" ");
    match query_parent_askpass(port, nonce.trim(), &prompt) {
        Ok(Some(answer)) => {
            println!("{answer}");
            Some(0)
        }
        Ok(None) | Err(_) => Some(1),
    }
}

fn query_parent_askpass(port: u16, nonce: &str, prompt: &str) -> Result<Option<String>> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    stream.set_read_timeout(Some(PROMPT_WAIT_TIMEOUT + Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let body = json!({ "prompt": prompt }).to_string();
    let req = format!(
        "POST /askpass HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{NONCE_HEADER}: {nonce}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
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
    fn askpass_server_roundtrips_answer_and_rejects_bad_nonce() {
        let srv = AskpassServer::start().unwrap();
        let env = srv.env();
        let handle = std::thread::spawn(move || query_parent_askpass(env.port, &env.nonce, "user@host's password:"));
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
        req.respond(Some("s3cr3t".into()));
        assert_eq!(handle.join().unwrap().unwrap(), Some("s3cr3t".into()));

        // Wrong nonce is rejected immediately.
        let bad = query_parent_askpass(srv.env().port, "wrong-nonce", "password:");
        assert!(bad.is_err() || bad.unwrap().is_none());
        srv.stop();
    }
}
