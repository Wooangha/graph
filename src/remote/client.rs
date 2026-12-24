//! A tiny HTTP/1.1 client for another machine's API.

use super::*;

// ───────────────────────────── client ─────────────────────────────

/// Structured backend rejection, separate from transport/protocol failures.
#[derive(Debug)]
pub struct RemoteApiError {
    pub status: u16,
    pub message: String,
    method: String,
    path: String,
}

impl std::fmt::Display for RemoteApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: HTTP {}: {}", self.method, self.path, self.status, self.message)
    }
}

impl std::error::Error for RemoteApiError {}

#[cfg(test)]
impl RemoteApiError {
    /// A backend refusal, for tests of how callers treat one.
    pub(crate) fn refused(status: u16, message: &str) -> Self {
        Self { status, message: message.into(), method: "POST".into(), path: "/test".into() }
    }
}

/// On top of what went wrong when no whole answer came: the request, for the log only. What the
/// user reads is [`plain_error`].
#[derive(Debug)]
struct Unanswered(String);

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An answer that kept coming, but for longer than [`WHOLE_ANSWER_MAX`].
#[derive(Debug)]
struct TookTooLong(Duration);

impl std::fmt::Display for TookTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the answer took longer than {:?}", self.0)
    }
}

impl std::error::Error for TookTooLong {}

/// Nothing came for as long as the client waits: the connection, the answer's start, or more of it.
/// The system says so in two ways: `TimedOut`, or `WouldBlock` (EAGAIN) from a read on Unix.
pub fn timed_out(e: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|io| matches!(io.kind(), TimedOut | WouldBlock)))
}

/// Why a backend gave no answer, in the user's words.
pub fn no_answer_reason(e: &anyhow::Error) -> &'static str {
    if timed_out(e) || e.is::<TookTooLong>() {
        "백엔드의 응답이 너무 늦어요"
    } else if e.chain().any(|c| c.is::<std::io::Error>()) {
        "백엔드에 연결할 수 없어요"
    } else {
        "백엔드의 답을 읽지 못했어요"
    }
}

/// What the user reads of a failed backend call: the backend's own words when it refused; why none
/// came, without the system's error or the address, which go to the log; any other error as it is.
pub fn plain_error(e: &anyhow::Error) -> String {
    if let Some(api) = e.downcast_ref::<RemoteApiError>() {
        // How a backend answers a call it doesn't know. A missing graph, node or request is named.
        if api.status == 404 && api.message == "not found" {
            return "연결된 백엔드가 오래된 버전이라 이 기능을 지원하지 않아요. 백엔드를 업데이트해 주세요".into();
        }
        return api.message.clone();
    }
    if !e.is::<Unanswered>() {
        return format!("{e:#}");
    }
    log_original(e);
    format!("{}. 잠시 뒤 다시 시도해 주세요", no_answer_reason(e))
}

/// Writes down an error the user reads in other words; one that repeats, once.
pub fn log_original(e: &anyhow::Error) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    let text = format!("{e:#}");
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != text {
        crate::daemon_log::line(&text);
        *last = text;
    }
}

/// The longest one whole answer may take, however steadily it comes.
const WHOLE_ANSWER_MAX: Duration = Duration::from_secs(120);

/// A dependency-free HTTP/1.1 JSON client for a [`RemoteServer`] on `127.0.0.1:<port>`
/// (usually the local end of an [`SshTunnel`]).
#[derive(Clone, Debug)]
pub struct RemoteClient {
    host: String,
    port: u16,
    token: String,
    /// The longest silence: from sending the request, or from the last byte that came.
    timeout: Duration,
    whole: Duration,
    /// When a byte last came, to this client or a clone of it.
    heard: Arc<Mutex<Option<Instant>>>,
}

impl RemoteClient {
    pub fn new(base_port: u16, token: String) -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: base_port,
            token: token.trim().to_string(),
            timeout: Duration::from_secs(5),
            whole: WHOLE_ANSWER_MAX,
            heard: Arc::default(),
        }
    }

    /// The same client waiting this long in silence (long polls need more than 5 s). An answer that
    /// keeps coming is read on, up to [`WHOLE_ANSWER_MAX`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[cfg(test)]
    pub fn with_whole_limit(mut self, whole: Duration) -> Self {
        self.whole = whole;
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Whether a request sent at `since` failed with `e` only as it waited behind another, larger
    /// answer: it timed out, and bytes came meanwhile. The way to the backend works then.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn held_up(&self, e: &anyhow::Error, since: Instant) -> bool {
        timed_out(e) && self.heard_since(since)
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    fn heard_since(&self, since: Instant) -> bool {
        self.heard.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|at| at > since)
    }

    #[allow(dead_code)]
    pub fn port(&self) -> u16 {
        self.port
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn fetch_state(&self) -> anyhow::Result<Value> {
        self.call("GET", "/api/state", None)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn fetch_node_log(&self, node_id: u64, since: u64) -> anyhow::Result<Value> {
        self.call("GET", &format!("/api/node/{node_id}/log?since={since}"), None)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn send_message(&self, node_id: u64, content: &str) -> anyhow::Result<crate::runtime::MessageReceipt> {
        let v = self.call("POST", &format!("/api/node/{node_id}/message"), Some(&json!({ "content": content })))?;
        Ok(serde_json::from_value(v)?)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn stop_node(&self, node_id: u64) -> anyhow::Result<()> {
        self.call("POST", &format!("/api/node/{node_id}/stop"), Some(&json!({}))).map(drop)
    }

    #[allow(dead_code)]
    pub fn reset_node(&self, node_id: u64) -> anyhow::Result<()> {
        self.call("POST", &format!("/api/node/{node_id}/reset"), Some(&json!({}))).map(drop)
    }

    #[allow(dead_code)]
    pub fn set_archived(&self, node_id: u64, archived: bool) -> anyhow::Result<()> {
        self.call("POST", &format!("/api/node/{node_id}/archive"), Some(&json!({ "archived": archived }))).map(drop)
    }

    #[allow(dead_code)] // Exercised by the API tests.
    pub fn stop_all(&self) -> anyhow::Result<()> {
        self.call("POST", "/api/stop_all", Some(&json!({}))).map(drop)
    }

    /// Adds an agent; returns `{id, name, runtime}`.
    #[allow(dead_code)]
    pub fn add_agent(&self, runtime: &str, name: Option<&str>, description: Option<&str>) -> anyhow::Result<Value> {
        self.call("POST", "/api/agent", Some(&json!({ "runtime": runtime, "name": name, "description": description })))
    }

    #[allow(dead_code)]
    pub fn add_edge(&self, from: u64, to: u64) -> anyhow::Result<()> {
        self.call("POST", "/api/edge", Some(&json!({ "from": from, "to": to }))).map(drop)
    }

    #[allow(dead_code)]
    pub fn remove_edge(&self, from: u64, to: u64) -> anyhow::Result<()> {
        self.call("DELETE", "/api/edge", Some(&json!({ "from": from, "to": to }))).map(drop)
    }

    #[allow(dead_code)]
    pub fn run_terminal(&self, command: &str) -> anyhow::Result<()> {
        self.call("POST", "/api/terminal/run", Some(&json!({ "command": command }))).map(drop)
    }

    #[allow(dead_code)]
    pub fn stop_terminal(&self) -> anyhow::Result<()> {
        self.call("POST", "/api/terminal/stop", Some(&json!({}))).map(drop)
    }

    #[allow(dead_code)]
    pub fn fetch_terminal(&self) -> anyhow::Result<Value> {
        self.call("GET", "/api/terminal", None)
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn web_url(&self) -> String {
        format!("http://{}:{}/?token={}", self.host, self.port, self.token)
    }

    /// A JSON call; non-2xx statuses become errors carrying the server's `error` message.
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<Value> {
        let (code, text) = self.request_raw(method, path, body)?;
        let value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)
                .context("invalid JSON response")
                .context(Unanswered(format!("{method} {path}")))?
        };
        if !(200..300).contains(&code) {
            let msg = value["error"].as_str().unwrap_or("request failed");
            return Err(
                RemoteApiError { status: code, message: msg.into(), method: method.into(), path: path.into() }.into()
            );
        }
        Ok(value)
    }

    /// Sends one request (`Connection: close`) and returns the status code and body text.
    pub fn request_raw(&self, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<(u16, String)> {
        let (code, bytes) = self.request_raw_bytes(method, path, body)?;
        Ok((code, String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Sends one request with a 16 MiB response cap, returning raw bytes.
    pub fn request_raw_bytes(&self, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<(u16, Vec<u8>)> {
        let payload = body.map(Value::to_string);
        self.send(method, path, payload.as_deref().map(|p| ("application/json", p.as_bytes())))
    }

    /// Sends `bytes` as the body as they are (`content_type`), returning the status and body.
    #[allow(dead_code)] // The app's file uploads and the API tests.
    pub fn request_bytes(
        &self,
        method: &str,
        path: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> anyhow::Result<(u16, Vec<u8>)> {
        self.send(method, path, Some((content_type, bytes)))
    }

    fn send(&self, method: &str, path: &str, body: Option<(&str, &[u8])>) -> anyhow::Result<(u16, Vec<u8>)> {
        self.exchange(method, path, body).map_err(|e| e.context(Unanswered(format!("{method} {path}"))))
    }

    fn exchange(&self, method: &str, path: &str, body: Option<(&str, &[u8])>) -> anyhow::Result<(u16, Vec<u8>)> {
        let addr: SocketAddr = format!("{}:{}", self.host, self.port).parse().context("invalid remote address")?;
        let mut stream =
            TcpStream::connect_timeout(&addr, self.timeout).with_context(|| format!("connecting to {addr}"))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let payload: &[u8] = body.map(|(_, b)| b).unwrap_or_default();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nAccept: application/json\r\nConnection: close\r\n",
            self.host, self.port
        );
        if !self.token.is_empty() {
            head.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        if let Some((content_type, _)) = body {
            head.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", payload.len()));
        stream.write_all(head.as_bytes())?;
        stream.write_all(payload)?;
        stream.flush()?;

        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        // Each read waits for the next byte only, so a slow line is no failure.
        stream.set_read_timeout(Some(self.timeout))?;
        let asked = Instant::now();
        loop {
            if asked.elapsed() > self.whole.max(self.timeout) {
                return Err(TookTooLong(self.whole).into());
            }
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if raw.len() + n > MAX_RESPONSE_BYTES {
                        bail!("response exceeded {MAX_RESPONSE_BYTES} bytes");
                    }
                    *self.heard.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                    raw.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e).with_context(|| format!("reading the response ({} bytes so far)", raw.len())),
            }
        }
        parse_http_response_bytes(&raw)
    }
}

pub(super) fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
pub(super) fn parse_http_response(raw: &[u8]) -> anyhow::Result<(u16, String)> {
    let (code, bytes) = parse_http_response_bytes(raw)?;
    Ok((code, String::from_utf8_lossy(&bytes).into_owned()))
}

pub(super) fn parse_http_response_bytes(raw: &[u8]) -> anyhow::Result<(u16, Vec<u8>)> {
    let split = find(raw, b"\r\n\r\n").context("malformed HTTP response (no header end)")?;
    let head = std::str::from_utf8(&raw[..split]).context("non-UTF-8 HTTP headers")?;
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    let code: u16 =
        status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).context("malformed HTTP status line")?;
    let (mut chunked, mut length) = (false, None);
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if k == "content-length" {
            length = v.parse::<usize>().ok();
        }
    }
    let body = &raw[split + 4..];
    if chunked {
        Ok((code, decode_chunked(body)?))
    } else if let Some(n) = length {
        // Never a part of it as if it were the whole.
        let whole = body.get(..n).ok_or_else(|| {
            let got = format!("the answer was cut off at {} of {n} bytes", body.len());
            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, got)
        })?;
        Ok((code, whole.to_vec()))
    } else {
        Ok((code, body.to_vec()))
    }
}

pub(super) fn decode_chunked(mut b: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let pos = find(b, b"\r\n").context("malformed chunk header")?;
        let line = std::str::from_utf8(&b[..pos])?;
        let size =
            usize::from_str_radix(line.split(';').next().unwrap_or_default().trim(), 16).context("bad chunk size")?;
        b = &b[pos + 2..];
        if size == 0 {
            return Ok(out);
        }
        if b.len() < size {
            bail!("truncated chunk");
        }
        out.extend_from_slice(&b[..size]);
        b = b[size..].strip_prefix(b"\r\n").unwrap_or(&b[size..]);
    }
}
