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

/// A dependency-free HTTP/1.1 JSON client for a [`RemoteServer`] on `127.0.0.1:<port>`
/// (usually the local end of an [`SshTunnel`]).
#[derive(Clone, Debug)]
pub struct RemoteClient {
    host: String,
    port: u16,
    token: String,
    timeout: Duration,
}

impl RemoteClient {
    pub fn new(base_port: u16, token: String) -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: base_port,
            token: token.trim().to_string(),
            timeout: Duration::from_secs(5),
        }
    }

    /// The same client with another read/write timeout (long polls need more than 5 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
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
            serde_json::from_str(&text).with_context(|| format!("{method} {path}: invalid JSON response"))?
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

    /// Sends one request with a single overall deadline and 16 MiB response cap, returning raw bytes.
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
        let deadline = Instant::now() + self.timeout;
        let remaining = || -> anyhow::Result<Duration> {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| anyhow::anyhow!("{method} {path}: request timed out after {:?}", self.timeout))
        };
        let addr: SocketAddr = format!("{}:{}", self.host, self.port).parse().context("invalid remote address")?;
        let mut stream =
            TcpStream::connect_timeout(&addr, remaining()?).with_context(|| format!("connecting to {addr}"))?;
        stream.set_write_timeout(Some(remaining()?))?;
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
        loop {
            stream.set_read_timeout(Some(remaining()?))?;
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if raw.len() + n > MAX_RESPONSE_BYTES {
                        bail!("{method} {path}: response exceeded {MAX_RESPONSE_BYTES} bytes");
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e).with_context(|| format!("reading the response to {method} {path}")),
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
        Ok((code, body[..n.min(body.len())].to_vec()))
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
