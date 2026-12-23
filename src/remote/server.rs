//! The HTTP/JSON server: listening, authentication, request parsing and responses, plus the
//! embedded web console.

use super::*;

// ───────────────────────────── server ─────────────────────────────

pub(super) struct Ctx {
    pub(super) token: String,
    pub(super) hub: Arc<Hub>,
}

pub struct RemoteServer {
    server: Mutex<Option<Arc<tiny_http::Server>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    shutdown: Arc<AtomicBool>,
    addr: SocketAddr,
    token: String,
}

impl RemoteServer {
    /// Binds `bind_addr` (e.g. `127.0.0.1:7878`, `0.0.0.0:7878`, or port 0 for any free port) and
    /// serves the API on a background thread. `token` defaults to 32 random bytes (64 hex chars).
    pub fn start(bind_addr: &str, token: Option<String>, hub: Arc<Hub>) -> anyhow::Result<Self> {
        let token = match token.map(|t| t.trim().to_string()) {
            Some(t) if t.is_empty() => bail!("the remote token must not be empty"),
            Some(t) => t,
            None => random_token(),
        };
        let server =
            Arc::new(tiny_http::Server::http(bind_addr).map_err(|e| anyhow::anyhow!("binding {bind_addr}: {e}"))?);
        let addr = server.server_addr().to_ip().context("the remote server has no IP address")?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let ctx = Arc::new(Ctx { token: token.clone(), hub });
        let thread = {
            let (server, shutdown) = (server.clone(), shutdown.clone());
            std::thread::spawn(move || serve(server, ctx, shutdown))
        };
        Ok(Self { server: Mutex::new(Some(server)), thread: Mutex::new(Some(thread)), shutdown, addr, token })
    }

    /// The bound address, e.g. `127.0.0.1:7878`.
    pub fn addr(&self) -> String {
        self.addr.to_string()
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    #[allow(dead_code)]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Whether the listener is still up (false after `stop`).
    #[allow(dead_code)]
    pub fn is_running(&self) -> bool {
        !self.shutdown.load(Ordering::Relaxed)
    }

    /// The port-forwarding command to run on the controlling machine.
    pub fn ssh_command(&self, user_host: &str) -> String {
        let p = self.port();
        format!("ssh -N -L {p}:127.0.0.1:{p} {user_host}")
    }

    /// The console URL as seen through the tunnel (or locally).
    #[allow(dead_code)]
    pub fn web_url(&self) -> String {
        format!("http://127.0.0.1:{}/?token={}", self.port(), self.token)
    }

    /// Stops accepting requests, joins the server thread and releases the port. Idempotent.
    pub fn stop(&self) {
        if self.shutdown.swap(true, Ordering::Relaxed) {
            return;
        }
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(server) = &server {
            server.unblock();
        }
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.join().ok();
        }
        // Last reference: tiny_http closes its listener on drop.
        drop(server);
        // tiny_http wakes its accept thread by connecting to the bound address; on Windows a
        // 0.0.0.0 bind can't be connected to, so nudge it through loopback as well.
        let nudge = SocketAddr::from(([127, 0, 0, 1], self.addr.port()));
        TcpStream::connect_timeout(&nudge, Duration::from_millis(200)).ok();
        // tiny_http's accept thread closes the listener after it wakes, on its own time: a server
        // started right after this on the same port (a restart) must find it free.
        let deadline = std::time::Instant::now() + PORT_RELEASE_WAIT;
        while std::net::TcpListener::bind(self.addr).is_err() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// How long [`RemoteServer::stop`] waits for its port to be free again.
const PORT_RELEASE_WAIT: Duration = Duration::from_secs(3);

impl Drop for RemoteServer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn serve(server: Arc<tiny_http::Server>, ctx: Arc<Ctx>, shutdown: Arc<AtomicBool>) {
    // `recv` fails once `unblock` is called.
    while let Ok(req) = server.recv() {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        let ctx = ctx.clone();
        std::thread::spawn(move || handle_http(req, &ctx));
    }
}

pub(super) fn handle_http(mut req: tiny_http::Request, ctx: &Ctx) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let query = parse_query(query);
    let method = req.method().clone();

    if path != "/api" && !path.starts_with("/api/") {
        match (&method, path) {
            (tiny_http::Method::Get, "/" | "/index.html") => respond_html(req),
            (tiny_http::Method::Get, "/favicon.ico") => respond_bytes(req, 204, Vec::new(), None),
            _ => respond_json(req, 404, &json!({ "error": "not found" })),
        }
        return;
    }
    if !authorized(&req, &ctx.token) {
        respond_json(req, 401, &json!({ "error": "unauthorized" }));
        return;
    }
    if method == tiny_http::Method::Get && path == "/api/attachments/raw" {
        match read_allowed_attachment_bytes(&ctx.hub, &query) {
            Ok((bytes, content_type)) => respond_bytes(req, 200, bytes, Some(content_type)),
            Err((code, msg)) => respond_json(req, code, &json!({ "error": msg })),
        }
        return;
    }
    // A file's bytes as they are, up to 20 MB: before the 5 MiB JSON body limit.
    if method == tiny_http::Method::Post && path == "/api/attachments/file" {
        match receive_attachment_file(&mut req, &query) {
            Ok(v) => respond_json(req, 200, &v),
            Err((code, msg)) => respond_json(req, code, &json!({ "error": msg })),
        }
        return;
    }
    let body = match method {
        tiny_http::Method::Post | tiny_http::Method::Delete | tiny_http::Method::Put => read_body(&mut req),
        _ => Ok(Value::Null),
    };
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // Until the answer is sent: the backend saves and stops only after that.
    let mut change = None;
    let result = body.and_then(|body| {
        if changes_state(&method, &segs) {
            change = Some(ctx.hub.gate.enter().ok_or_else(|| api_err(503, STOPPING))?);
        }
        let answer = route(|| ctx.hub.as_ref(), &method, &segs, &query, &body)?;
        match &change {
            Some(change) if !change.is_kept() => Err(api_err(503, STOPPED_MEANWHILE)),
            _ => Ok(answer),
        }
    });
    match result {
        Ok(v) => respond_json(req, 200, &v),
        Err((code, msg)) => respond_json(req, code, &json!({ "error": msg })),
    }
}

/// Only the header counts: a token in an API URL would end up in logs and browser history. (The
/// console page reads `?token=` from its own URL once, then sends the header too.)
pub(super) fn authorized(req: &tiny_http::Request, token: &str) -> bool {
    let header = req.headers().iter().find(|h| h.field.equiv("Authorization")).and_then(|h| {
        let v = h.value.as_str().trim();
        v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).map(str::trim)
    });
    header.is_some_and(|given| ct_eq(given.as_bytes(), token.as_bytes()))
}

/// Constant-time comparison: the time taken doesn't depend on where the inputs differ.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// 32 bytes as 64 hex chars, from SipHash keyed by the OS-seeded `RandomState`.
pub(crate) fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut out = String::with_capacity(64);
    for i in 0..4u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        h.write_u64(i);
        h.write_u32(std::process::id());
        h.write_usize(&out as *const String as usize);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// `POST /api/attachments/file?name=…` (attachments spec 4): keeps the body under the name rules
/// and answers `{ "path": … }`. Over 20 MB is 413.
pub(super) fn receive_attachment_file(req: &mut tiny_http::Request, query: &[(String, String)]) -> ApiResult {
    let limit = crate::attachments::MAX_FILE_BYTES;
    if req.body_length().is_some_and(|n| n as u64 > limit) {
        return Err(api_err(413, "the file is over 20 MB"));
    }
    let mut buf = Vec::new();
    if req.as_reader().take(limit + 1).read_to_end(&mut buf).is_err() {
        return Err(api_err(400, "could not read the request body"));
    }
    if buf.len() as u64 > limit {
        return Err(api_err(413, "the file is over 20 MB"));
    }
    // A cut upload (the connection closed early) is not kept as a shorter file.
    if req.body_length().is_some_and(|n| n != buf.len()) {
        return Err(api_err(400, "the file did not arrive whole"));
    }
    let name = query_get(query, "name").unwrap_or_default();
    let path = crate::attachments::save_named_bytes(name, &buf)
        .map_err(|e| api_err(500, format!("saving attachment: {e:#}")))?;
    Ok(json!({ "path": path.display().to_string() }))
}

pub(super) fn read_body(req: &mut tiny_http::Request) -> Result<Value, (u16, String)> {
    let mut buf = Vec::new();
    if req.as_reader().take(MAX_BODY_BYTES + 1).read_to_end(&mut buf).is_err() {
        return Err(api_err(400, "could not read the request body"));
    }
    if buf.len() as u64 > MAX_BODY_BYTES {
        return Err(api_err(413, "request too large"));
    }
    if buf.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&buf).map_err(|e| api_err(400, format!("invalid JSON: {e}")))
}

pub(super) fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

pub(super) fn query_get<'a>(q: &'a [(String, String)], key: &str) -> Option<&'a str> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub(super) fn percent_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => match (b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn header(s: &str) -> tiny_http::Header {
    s.parse().expect("static header")
}

pub(super) fn respond_bytes(req: tiny_http::Request, code: u16, body: Vec<u8>, content_type: Option<&str>) {
    let mut resp = tiny_http::Response::from_data(body)
        .with_status_code(code)
        .with_header(header("Cache-Control: no-store"))
        .with_header(header("X-Content-Type-Options: nosniff"))
        .with_header(header("Referrer-Policy: no-referrer"));
    if let Some(ct) = content_type {
        resp = resp.with_header(header(&format!("Content-Type: {ct}")));
    }
    if code == 401 {
        resp = resp.with_header(header("WWW-Authenticate: Bearer"));
    }
    req.respond(resp).ok();
}

pub(super) fn respond_json(req: tiny_http::Request, code: u16, v: &Value) {
    respond_bytes(req, code, v.to_string().into_bytes(), Some("application/json; charset=utf-8"));
}

pub(super) fn respond_html(req: tiny_http::Request) {
    req.respond(console_response()).ok();
}

fn console_response() -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let html = CONSOLE_HTML.replace("__UNLIMITED__", &crate::model::UNLIMITED.to_string());
    tiny_http::Response::from_data(html.into_bytes())
        .with_header(header("Content-Type: text/html; charset=utf-8"))
        .with_header(header("Cache-Control: no-store"))
        .with_header(header("X-Content-Type-Options: nosniff"))
        .with_header(header("Referrer-Policy: no-referrer"))
        .with_header(header("X-Frame-Options: DENY"))
        .with_header(header(
            "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ))
}

// ───────────────────────────── web console ─────────────────────────────

pub(super) const CONSOLE_HTML: &str = r###"<!doctype html>
<html lang="ko">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="referrer" content="no-referrer">
<title>Wovi 원격 콘솔</title>
<style>
:root{--bg:#1a1918;--panel:#201f1e;--card:#262624;--line:#363431;--text:#ebe7e1;--muted:#9b958c;--accent:#d97757;--ok:#7bc47f;--warn:#e0b252;--err:#e0685a;--blue:#7ea6f0}
*{box-sizing:border-box}
html,body{margin:0;height:100%;background:var(--bg);color:var(--text);font:14px/1.5 system-ui,-apple-system,"Segoe UI","Malgun Gothic",sans-serif}
button,select,input,textarea{font:inherit;color:inherit}
button{background:var(--card);border:1px solid var(--line);border-radius:7px;padding:5px 11px;cursor:pointer}
button:hover{border-color:var(--accent)}
button.primary{background:var(--accent);border-color:var(--accent);color:#1a1918;font-weight:600}
button.danger{background:#3a2420;border-color:#6b3a30;color:#f0a596}
button.danger:hover{border-color:var(--err)}
input,select,textarea{background:var(--card);border:1px solid var(--line);border-radius:7px;padding:6px 9px;outline:none}
input:focus,select:focus,textarea:focus{border-color:var(--accent)}
header{display:flex;align-items:center;gap:12px;height:52px;padding:0 16px;background:var(--panel);border-bottom:1px solid var(--line)}
header h1{font-size:15px;margin:0;font-weight:600}
header h1 span{color:var(--accent)}
.dot{width:9px;height:9px;border-radius:50%;background:var(--muted);flex:none}
.dot.on{background:var(--ok)}.dot.off{background:var(--err)}
.stat{color:var(--muted);font-size:12px}
.spacer{flex:1}
main{display:grid;grid-template-columns:290px 1fr;height:calc(100% - 52px)}
aside{background:var(--panel);border-right:1px solid var(--line);display:flex;flex-direction:column;min-height:0}
aside h2{font-size:12px;color:var(--muted);text-transform:uppercase;letter-spacing:.06em;margin:14px 14px 6px}
#agents{flex:1;overflow:auto;padding:0 8px 8px}
.agent{display:flex;align-items:center;gap:8px;padding:8px 10px;border-radius:8px;cursor:pointer;border:1px solid transparent}
.agent:hover{background:var(--card)}
.agent.sel{background:var(--card);border-color:var(--accent)}
.agent .nm{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.agent .rt{font-size:11px;color:var(--muted)}
.agent.archived .nm{color:var(--muted);text-decoration:line-through}
.badge{font-size:11px;padding:1px 8px;border-radius:99px;background:#34322f;color:var(--muted);white-space:nowrap}
.badge.running{background:var(--accent);color:#1a1918}
.badge.waiting{background:#2b3550;color:var(--blue)}
.badge.error{background:#43241f;color:var(--err)}
.badge.answered{background:#263a28;color:var(--ok)}
.badge.interrupted{background:#3d3420;color:var(--warn)}
.badge.open{background:#3a2a22;color:var(--accent)}
.newagent{border-top:1px solid var(--line);padding:10px;display:grid;grid-template-columns:1fr 1fr;gap:6px}
.newagent input{grid-column:1/3}
section{display:flex;flex-direction:column;min-height:0;min-width:0}
.tabs{display:flex;gap:2px;padding:8px 12px 0;border-bottom:1px solid var(--line);background:var(--panel)}
.tab{border:none;background:none;border-radius:7px 7px 0 0;padding:7px 14px;color:var(--muted)}
.tab.on{background:var(--bg);color:var(--text);box-shadow:inset 0 2px 0 var(--accent)}
.view{display:none;flex:1;flex-direction:column;min-height:0}
.view.on{display:flex}
.bar{display:flex;align-items:center;gap:8px;padding:10px 16px;border-bottom:1px solid var(--line);flex-wrap:wrap}
.bar .title{font-weight:600}
.scroll{flex:1;overflow:auto;padding:10px 16px;min-height:0}
.empty{color:var(--muted);padding:30px;text-align:center}
.e{padding:6px 10px;margin:4px 0;border-radius:8px;background:var(--panel);border-left:3px solid var(--line);white-space:pre-wrap;word-break:break-word}
.e .k{font-size:11px;color:var(--muted);margin-right:6px}
.e.UserIn{border-left-color:var(--accent);background:#2a2320}
.e.Assistant,.e.ReplyOut{border-left-color:var(--ok)}
.e.Thinking{color:var(--muted);font-style:italic}
.e.Tool,.e.ToolResult{font-family:ui-monospace,Consolas,monospace;font-size:12px;color:#c9c3ba}
.e.SendOut,.e.RequestIn,.e.ReplyIn{border-left-color:var(--blue)}
.e.System{color:var(--muted);background:transparent}
.e.Error{border-left-color:var(--err);color:#f0a596}
.e .fold{display:block;margin-top:6px;font-size:12px;color:var(--muted)}
.e details.fold summary{cursor:pointer}
.e details.fold .fold-text{margin-top:4px}
.composer{display:flex;gap:8px;padding:10px 16px;border-top:1px solid var(--line);background:var(--panel)}
.composer textarea{flex:1;resize:none;height:58px}
.req{background:var(--panel);border:1px solid var(--line);border-radius:9px;padding:9px 12px;margin:6px 0}
.req .hd{display:flex;gap:8px;align-items:center;font-size:12px;color:var(--muted);margin-bottom:4px}
.req .hd b{color:var(--text)}
.req .c{white-space:pre-wrap;word-break:break-word}
.req .a{white-space:pre-wrap;word-break:break-word;margin-top:4px;color:var(--muted)}
.req .r{white-space:pre-wrap;word-break:break-word;margin-top:6px;padding-top:6px;border-top:1px dashed var(--line);color:#cfd8c9}
#term{font-family:ui-monospace,Consolas,monospace;font-size:12.5px;white-space:pre-wrap;word-break:break-all}
#term .command{color:var(--accent)}#term .stderr{color:var(--err)}#term .system{color:var(--muted)}
.composer input{flex:1;font-family:ui-monospace,Consolas,monospace}
.modal{position:fixed;inset:0;background:rgba(0,0,0,.6);display:none;align-items:center;justify-content:center;z-index:10}
.modal.on{display:flex}
.modal .box{background:var(--panel);border:1px solid var(--line);border-radius:12px;padding:20px;width:min(420px,92vw);display:flex;flex-direction:column;gap:10px}
.modal .box p{margin:0;color:var(--muted);font-size:13px}
#toast{position:fixed;right:16px;bottom:16px;background:var(--card);border:1px solid var(--line);border-radius:9px;padding:9px 14px;display:none;max-width:60vw;z-index:20}
#toast.on{display:block}
.qsec{font-size:12px;color:var(--muted);margin:14px 0 4px}
.q{background:var(--panel);border:1px solid var(--line);border-radius:10px;padding:10px 12px;margin:8px 0}
.q .hd{display:flex;gap:8px;align-items:center;font-size:12px;color:var(--muted)}
.q .hd b{color:var(--text)}
.q .path{font-size:12px;color:var(--muted);margin-top:2px;white-space:pre-wrap;word-break:break-word}
.q .gone{font-size:12px;color:var(--muted);opacity:.8}
.q .quote{border:1px solid var(--line);border-radius:8px;padding:6px 10px;margin:8px 0}
.q .quote .lbl{font-size:11px;color:var(--muted)}
.q .quote .txt{white-space:pre-wrap;word-break:break-word}
.q .quote .ctx{white-space:pre-wrap;word-break:break-word;color:var(--muted);font-size:13px;margin-top:4px}
.q .opt{display:flex;gap:8px;align-items:flex-start;padding:4px 0;cursor:pointer}
.q .opt .d{color:var(--muted);font-size:12px}
.q .rec{font-size:11px;color:var(--warn);margin-left:4px}
.q textarea{width:100%;resize:vertical;min-height:52px;margin-top:6px}
.q .acts{display:flex;gap:8px;align-items:center;margin-top:6px}
.q .acts .spacer{flex:1}
.q .done{color:var(--ok)}
.q .fail{color:var(--err);font-size:12px;margin-top:4px}
.tab .n{font-size:11px;background:var(--warn);color:#1a1918;border-radius:99px;padding:0 6px;margin-left:4px}
.tab .n:empty{display:none}
@media(max-width:760px){main{grid-template-columns:1fr;grid-template-rows:auto 1fr}aside{max-height:36vh}}
</style>
</head>
<body>
<header>
  <div class="dot" id="conn"></div>
  <h1>Wovi <span>원격</span></h1>
  <span class="stat" id="stats"></span>
  <div class="spacer"></div>
  <button class="danger" id="stopAll">■ 모두 정지</button>
</header>
<main>
  <aside>
    <h2>에이전트</h2>
    <div id="agents"></div>
    <div class="newagent">
      <select id="newRt"><option value="claude">Claude</option><option value="codex">Codex</option><option value="agy">Antigravity</option></select>
      <button class="primary" id="addAgent">+ 추가</button>
      <input id="newName" placeholder="이름 (선택)">
    </div>
  </aside>
  <section>
    <div class="tabs">
      <button class="tab on" data-tab="log">로그 · 채팅</button>
      <button class="tab" data-tab="timeline">타임라인</button>
      <button class="tab" data-tab="term">터미널</button>
      <button class="tab" data-tab="ask">질문<span class="n" id="askCount"></span></button>
    </div>
    <div class="view on" id="v-log">
      <div class="bar" id="nodeBar"><span class="stat">왼쪽에서 에이전트를 선택하세요.</span></div>
      <div class="scroll" id="log"></div>
      <div class="composer">
        <textarea id="msg" placeholder="메시지 입력 — Enter 전송, Shift+Enter 줄바꿈"></textarea>
        <button class="primary" id="send">전송</button>
      </div>
    </div>
    <div class="view" id="v-timeline">
      <div class="scroll" id="timeline"></div>
    </div>
    <div class="view" id="v-ask">
      <div class="scroll" id="questions"></div>
    </div>
    <div class="view" id="v-term">
      <div class="bar"><span class="stat" id="termCwd"></span><span class="spacer"></span><span class="badge" id="termState">idle</span></div>
      <div class="scroll" id="term"></div>
      <div class="composer">
        <input id="cmd" placeholder="명령 입력 후 Enter">
        <button class="primary" id="run">실행</button>
        <button class="danger" id="termStop">중지</button>
      </div>
    </div>
  </section>
</main>
<div class="modal" id="tokModal"><div class="box">
  <b>접속 토큰</b>
  <p id="tokMsg">서버를 띄운 콘솔에 표시된 토큰을 입력하세요.</p>
  <input id="tokIn" type="password" placeholder="64자리 토큰" autocomplete="off">
  <button class="primary" id="tokOk">연결</button>
</div></div>
<div class="modal" id="setupModal"><div class="box">
  <b>아직 그래프가 없어요</b>
  <p>이 컴퓨터에서 에이전트가 작업할 폴더의 절대 경로를 입력하면 빈 그래프를 만들어요.</p>
  <input id="setupWs" placeholder="/home/me/project" autocomplete="off">
  <button class="primary" id="setupOk">그래프 만들기</button>
</div></div>
<div id="toast"></div>
<script>
"use strict";
const $=s=>document.getElementById(s);
let token=null,sel=null,tab="log",st=null,busy=false;
let logNode=null,logNext=0,termNext=0;
// The node's state when its log was last asked for, and the first line of the turn it was
// running then (`running_from`): those lines are asked for again when that turn is over.
let logRun=false,foldFrom=null;
const KIND={UserIn:"사용자",RequestIn:"요청 수신",ReplyIn:"답장 수신",Assistant:"응답",Thinking:"생각",Tool:"도구",ToolResult:"도구 결과",SendOut:"요청 전송",ReplyOut:"답장",System:"시스템",Error:"오류"};
const STATUS={idle:"대기",running:"실행 중",waiting:"답장 대기",error:"오류",archived:"보관됨"};
(function(){const u=new URL(location.href);const t=u.searchParams.get("token");if(t){token=t;u.searchParams.delete("token");history.replaceState(null,"",u.pathname+u.search+u.hash);}})();
function el(tag,cls,text){const e=document.createElement(tag);if(cls)e.className=cls;if(text!=null)e.textContent=text;return e;}
let toastT=null;
function toast(m){const t=$("toast");t.textContent=m;t.classList.add("on");clearTimeout(toastT);toastT=setTimeout(()=>t.classList.remove("on"),3500);}
function askToken(m){$("tokMsg").textContent=m||"서버를 띄운 콘솔에 표시된 토큰을 입력하세요.";$("tokModal").classList.add("on");$("tokIn").focus();}
$("tokOk").onclick=()=>{const v=$("tokIn").value.trim();if(!v)return;token=v;$("tokIn").value="";$("tokModal").classList.remove("on");poll();};
$("tokIn").onkeydown=e=>{if(e.key==="Enter")$("tokOk").click();};
async function api(method,path,body){
  const h={"Authorization":"Bearer "+token};
  if(body!==undefined)h["Content-Type"]="application/json";
  const r=await fetch(path,{method,headers:h,body:body!==undefined?JSON.stringify(body):undefined,cache:"no-store"});
  if(r.status===401){token=null;askToken("토큰이 올바르지 않아요. 다시 입력하세요.");throw new Error("401");}
  const j=await r.json().catch(()=>({}));
  if(!r.ok)throw new Error(j.error||("HTTP "+r.status));
  return j;
}
async function act(method,path,body,ok){try{await api(method,path,body);if(ok)toast(ok);poll();}catch(e){if(e.message!=="401")toast("실패: "+e.message);}}
function setConn(on){$("conn").className="dot "+(on?"on":"off");}
function node(id){return st&&st.nodes.find(n=>n.id===id);}
// An agent that waits for the user's answer to its question: `질문 대기` in amber (ask-user 4.1).
function statusBadge(n){return n.waiting_for_user?el("span","badge interrupted","질문 대기"):el("span","badge "+n.status,STATUS[n.status]||n.status);}
function renderHeader(){
  const run=st.nodes.filter(n=>n.status==="running").length;
  const turns=st.max_total_turns===__UNLIMITED__?`${st.total_turns}`:`${st.total_turns}/${st.max_total_turns}`;
  $("stats").textContent=`에이전트 ${st.nodes.length} · 실행 중 ${run} · 턴 ${turns} · v${st.version}`;
}
function renderAgents(){
  const box=$("agents");box.replaceChildren();
  if(!st.nodes.length){box.append(el("div","empty","에이전트가 없어요"));return;}
  for(const n of st.nodes){
    const a=el("div","agent"+(n.id===sel?" sel":"")+(n.archived?" archived":""));
    const t=el("div","nm");t.append(el("div",null,n.name));t.append(el("div","rt",n.runtime_label+(n.queued?` · 대기열 ${n.queued}`:"")+(n.turns?` · ${n.turns}턴`:"")));
    a.append(t,statusBadge(n));
    a.onclick=()=>{sel=n.id;setTab("log");renderAgents();poll();};
    box.append(a);
  }
}
function renderNodeBar(n){
  const bar=$("nodeBar");bar.replaceChildren();
  if(!n){bar.append(el("span","stat","왼쪽에서 에이전트를 선택하세요."));return;}
  bar.append(el("span","title",n.name),statusBadge(n));
  if(n.usage&&n.usage.has_usage)bar.append(el("span","stat",`토큰 ${n.usage.input_tokens}/${n.usage.output_tokens}`+(n.usage.has_cost?` · $${n.usage.cost_usd.toFixed(3)}`:"")));
  bar.append(el("span","spacer"));
  const b1=el("button","danger","■ 중지");b1.onclick=()=>act("POST",`/api/node/${n.id}/stop`,{},"중지했어요");
  const b2=el("button",null,"세션 초기화");b2.onclick=()=>{if(confirm(n.name+" 의 세션을 초기화할까요?"))act("POST",`/api/node/${n.id}/reset`,{},"세션을 초기화했어요");};
  const b3=el("button",null,n.archived?"복원":"보관");b3.onclick=()=>act("POST",`/api/node/${n.id}/archive`,{archived:!n.archived});
  bar.append(b1,b2,b3);
}
async function pollLog(){
  const n=sel!=null?node(sel):null;renderNodeBar(n);
  const box=$("log");
  if(!n){if(logNode!==null){box.replaceChildren();logNode=null;}if(!box.childNodes.length)box.append(el("div","empty","선택된 에이전트가 없어요"));return;}
  const running=n.status==="running";
  if(logNode!==sel){box.replaceChildren();logNode=sel;logNext=0;foldFrom=null;}
  // A turn seen running is over: its lines are judged now.
  const refold=foldFrom!==null&&!running;
  if(!refold&&running===logRun&&n.log_next_seq===logNext&&box.childNodes.length)return;
  logRun=running;
  let since=refold?Math.min(foldFrom,logNext):logNext;
  let j=await api("GET",`/api/node/${sel}/log?since=${since}`);
  if(logNode!==sel)return;
  // It ended between two looks (another may have begun): ask again from its first line.
  if(foldFrom!==null&&foldFrom<since&&j.running_from!==foldFrom){since=foldFrom;j=await api("GET",`/api/node/${sel}/log?since=${since}`);if(logNode!==sel)return;}
  if(j.reset||j.next_seq<logNext){box.replaceChildren();}
  else if(since<logNext){for(const o of [...box.querySelectorAll("[data-seq],[data-from]")])if(+(o.dataset.seq??o.dataset.from)>=since)o.remove();}
  foldFrom=j.running_from??null;
  const atBottom=box.scrollHeight-box.scrollTop-box.clientHeight<60;
  const empty=box.querySelector(".empty");if(empty&&j.entries.length)empty.remove();
  for(const e of j.entries){if(e.kind==="ToolResult"&&!e.text)continue;
    // Folded by the backend (reply-rules spec 5.2): under the line it goes with, if that is still
    // here; else shown as a line of its own, so nothing goes missing.
    const into=e.folded_into!=null?box.querySelector(`.e[data-seq="${e.folded_into}"]`):null;
    if(into&&e.fold_kind==="same")continue;
    if(into&&e.fold_kind==="closing"){let f=into.querySelector(":scope > details.fold");
      if(!f){f=el("details","fold");f.dataset.from=e.seq;f.append(el("summary",null,"마무리 글 보기"));into.append(f);}
      const t=el("div","fold-text",e.text);t.dataset.from=e.seq;f.append(t);continue;}
    if(into&&e.fold_kind==="delivered"){const f=el("span","fold",e.req_id!=null?`답장 보냄 · req ${e.req_id}`:"답장 보냄");f.dataset.from=e.seq;into.append(f);continue;}
    const d=el("div","e "+e.kind);d.dataset.seq=e.seq;
    // An edited waiting message comes again under its request: the old text was never delivered.
    if(e.kind==="UserIn"&&e.req_id){for(const o of box.querySelectorAll(`.UserIn[data-rid="${e.req_id}"]`))o.remove();d.dataset.rid=e.req_id;}
    d.append(el("span","k",`${e.time} ${KIND[e.kind]||e.kind}${e.joined?" (작업 중에 덧붙임)":""}`),document.createTextNode(e.text));box.append(d);}
  while(box.childNodes.length>2000)box.firstChild.remove();
  if(!box.childNodes.length)box.append(el("div","empty","로그가 없어요"));
  logNext=j.next_seq;
  if(atBottom||j.entries.length===box.childNodes.length)box.scrollTop=box.scrollHeight;
}
function short(s,n){s=s||"";return s.length>n?s.slice(0,n)+"…":s;}
function renderTimeline(){
  const box=$("timeline");box.replaceChildren();
  const reqs=st.requests.slice().reverse();
  if(!reqs.length){box.append(el("div","empty","요청이 아직 없어요"));return;}
  const LBL={Open:"진행 중",Answered:"응답함",Error:"오류",Interrupted:"중단"};
  for(const r of reqs){
    // A waiting message that joined a request shows inside that one.
    if(r.shown_in!=null)continue;
    const c=el("div","req");const hd=el("div","hd");
    const asking=r.status==="Open"&&r.ask&&r.ask.to_user;
    hd.append(el("b",null,`#${r.id}`),el("span",null,`${r.from_name} → ${r.to_name}`),asking?el("span","badge interrupted","답 기다림"):el("span","badge "+String(r.status).toLowerCase(),r.joined_into?`#${r.joined_into}에 덧붙임`:LBL[r.status]||r.status),el("span","spacer"),el("span",null,r.created_at+(r.finished_ms&&r.created_ms?` · ${((r.finished_ms-r.created_ms)/1000).toFixed(1)}s`:"")));
    c.append(hd,el("div","c",short(r.content,600)));
    (r.added||[]).forEach((t,i)=>{const from=(r.added_from||[])[i];c.append(el("div","a",`덧붙임${from!=null?` #${from}`:""} · ${short(t,600)}`));});
    if(r.reply)c.append(el("div","r",short(r.reply,800)));
    box.append(c);
  }
}
async function pollTerm(){
  const j=await api("GET",`/api/terminal?since=${termNext}`);
  $("termCwd").textContent=j.cwd;const s=$("termState");s.textContent=j.running?"실행 중":"대기";s.className="badge "+(j.running?"running":"idle");
  const box=$("term");
  if(j.next_seq<termNext){box.replaceChildren();termNext=0;return;}
  const atBottom=box.scrollHeight-box.scrollTop-box.clientHeight<60;
  for(const l of j.lines){box.append(el("div",l.kind,(l.kind==="command"?"> ":"")+l.text));}
  while(box.childNodes.length>3000)box.firstChild.remove();
  termNext=j.next_seq;
  if(atBottom)box.scrollTop=box.scrollHeight;
}
async function poll(){
  if(!token){askToken();return;}
  if(busy)return;busy=true;
  try{
    const s=await api("GET","/api/state");setConn(true);
    $("setupModal").classList.toggle("on",s.graph===null);
    if(s.graph===null){st=null;$("stats").textContent="그래프 없음";$("agents").replaceChildren(el("div","empty","그래프가 없어요"));return;}
    st=s;renderHeader();renderAgents();
    if(tab==="log")await pollLog();else if(tab==="timeline")renderTimeline();else if(tab==="term")await pollTerm();
  }catch(e){if(e.message!=="401")setConn(false);}
  finally{busy=false;}
}
function setTab(t){
  // Leaving the questions: what was answered or closed here has been seen.
  if(t!=="ask")for(const [k,c] of cards)if(c.dataset.answered||c.dataset.closed){c.remove();cards.delete(k);}
  tab=t;for(const b of document.querySelectorAll(".tab"))b.classList.toggle("on",b.dataset.tab===t);for(const v of ["log","timeline","term","ask"])$("v-"+v).classList.toggle("on",v===t);}
for(const b of document.querySelectorAll(".tab"))b.onclick=()=>{setTab(b.dataset.tab);poll();};
async function send(){
  const t=$("msg").value;if(!t.trim())return;
  if(sel==null){toast("먼저 에이전트를 선택하세요");return;}
  try{await api("POST",`/api/node/${sel}/message`,{content:t});$("msg").value="";poll();}catch(e){if(e.message!=="401")toast("전송 실패: "+e.message);}
}
$("send").onclick=send;
$("msg").onkeydown=e=>{if(e.key==="Enter"&&!e.shiftKey&&!e.isComposing){e.preventDefault();send();}};
$("stopAll").onclick=()=>{if(confirm("모든 에이전트와 터미널을 정지할까요?"))act("POST","/api/stop_all",{},"모두 정지했어요");};
$("addAgent").onclick=async()=>{
  const name=$("newName").value.trim();
  try{const j=await api("POST","/api/agent",{runtime:$("newRt").value,name:name||undefined});$("newName").value="";sel=j.id;toast(`${j.name} 을(를) 추가했어요`);poll();}catch(e){if(e.message!=="401")toast("추가 실패: "+e.message);}
};
async function runCmd(){const c=$("cmd").value;if(!c.trim())return;try{await api("POST","/api/terminal/run",{command:c});$("cmd").value="";poll();}catch(e){if(e.message!=="401")toast("실행 실패: "+e.message);}}
$("run").onclick=runCmd;
$("cmd").onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing){e.preventDefault();runCmd();}};
$("termStop").onclick=()=>act("POST","/api/terminal/stop",{},"터미널을 중지했어요");
$("setupOk").onclick=()=>{const w=$("setupWs").value.trim();if(!w){toast("작업 폴더를 입력하세요");return;}act("POST","/api/store/open_workspace",{workspace:w},"그래프를 만들었어요");};
$("setupWs").onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing)$("setupOk").click();};
// Questions agents ask the user (ask-user spec 3, stage 3): from `/api/inbox`, asked again only
// when `/api/graphs` says its `inbox_rev` (or the backend) changed. A card stays while its
// question is open, so what is being written survives every refresh. Every text goes in as text.
let inboxKey=null,inboxBusy=false;
const cards=new Map();
function ago(ms){const m=Math.max(0,Math.round((Date.now()-ms)/60000));return m<1?"방금":m<60?`${m}분 전`:m<1440?`${Math.floor(m/60)}시간 전`:`${Math.floor(m/1440)}일 전`;}
function qKey(q){return q.graph+"/"+q.id;}
function questionCard(q){
  const c=el("div","q");c.dataset.key=qKey(q);
  const hd=el("div","hd");hd.append(el("b",null,q.name),el("span",null,`${q.graph_name} · ${ago(q.created_ms)}`));
  c.append(hd);
  const p=q.path||{};const steps=[];if(p.first_line)steps.push(`"${p.first_line}"`);for(const a of p.agents||[])steps.push(a);
  if(steps.length>1)c.append(el("div","path",steps.join(" › ")));
  if(q.upstream_closed)c.append(el("div","gone","맡긴 요청은 이미 끝났어요. 답하면 이 에이전트만 이어서 일해요"));
  const quote=el("div","quote");quote.append(el("div","lbl","에이전트의 질문"),el("div","txt",q.ask.question));
  if(q.ask.context)quote.append(el("div","ctx",q.ask.context));
  c.append(quote);
  if(!q.blocking&&q.ask.default!=null)c.append(el("div","gone",`기본값으로 진행 중: ${q.ask.default}`));
  let choice=null;
  const opts=q.ask.options||[];
  const name="q-"+qKey(q);
  for(const o of opts){
    const row=el("label","opt");const r=el("input");r.type="radio";r.name=name;r.value=o.label;
    r.onchange=()=>{choice=o.label;sync();};
    const t=el("div");const l=el("span",null,o.label);t.append(l);
    if(q.ask.recommend===o.label)t.append(el("span","rec","추천"));
    if(o.detail)t.append(el("div","d",o.detail));
    row.append(r,t);c.append(row);
  }
  const ta=el("textarea");ta.placeholder="직접 쓰거나 덧붙이기 (비밀번호나 키는 적지 마세요)";
  ta.oninput=sync;c.append(ta);
  const acts=el("div","acts");
  const free=el("button",null,"알아서 해 주세요");
  const send=el("button","primary","보내기");send.title="답은 에이전트에게 글로만 전해져요. 앱의 권한은 바뀌지 않아요";
  const fail=el("div","fail");
  acts.append(free,el("span","spacer"),send);c.append(acts,fail);
  function sync(){send.disabled=!(choice||ta.value.trim());}
  sync();
  async function answer(body,shown){
    send.disabled=free.disabled=ta.disabled=true;send.textContent="보내는 중…";fail.textContent="";
    try{
      const j=await api("POST",`/api/g/${encodeURIComponent(q.graph)}/question/${q.id}/answer`,body);
      const done=el("div","done",j.paused?"✓ 답했어요. 그래프가 멈춰 있어서 이어서 진행하면 전해져요":`✓ 답했어요: ${shown}`);
      c.replaceChildren(hd,done);c.dataset.answered="1";inboxKey=null;
    }catch(e){
      send.textContent="보내기";free.disabled=ta.disabled=false;sync();
      if(e.message!=="401")fail.textContent=`보내지 못했어요. 다시 보내 주세요: ${e.message}`;
    }
  }
  send.onclick=()=>{const text=ta.value.trim();const body={};if(choice)body.choice=choice;if(text)body.text=text;answer(body,[choice,text].filter(Boolean).join(" · "));};
  free.onclick=()=>answer({delegate:true},"알아서 해 주세요");
  return c;
}
function renderQuestions(list){
  const box=$("questions");
  const open=new Set(list.map(qKey));
  // Answered here: kept, folded. Closed elsewhere: dropped unless something was written in it.
  for(const [k,c] of cards){if(open.has(k)||c.dataset.answered)continue;const ta=c.querySelector("textarea");
    if(ta&&ta.value.trim()){if(!c.dataset.closed){c.dataset.closed="1";for(const i of c.querySelectorAll("button,input,textarea"))i.disabled=true;c.append(el("div","gone","질문이 닫혔어요. 쓴 글은 복사해서 채팅으로 보낼 수 있어요"));}continue;}
    c.remove();cards.delete(k);}
  // New ones go below: nothing moves under what is being written (oldest first the first time).
  for(const q of list){const k=qKey(q);if(cards.has(k))continue;const c=questionCard(q);cards.set(k,c);box.append(c);}
  const blocking=list.filter(q=>q.blocking).length,defaults=list.length-blocking;
  for(const e of [...box.children])if(!e.classList.contains("q"))e.remove();
  if(!cards.size){box.append(el("div","empty","확인할 것이 없어요"),el("div","empty","에이전트가 물으면 여기에 모여요"));}
  else box.prepend(el("div","qsec",`질문 ${blocking}`+(defaults?` · 기본값으로 진행 중 ${defaults}`:"")));
  $("askCount").textContent=blocking?String(blocking):"";
}
async function pollInbox(){
  if(!token||inboxBusy)return;inboxBusy=true;
  try{
    const g=await api("GET","/api/graphs");
    const key=`${g.started_ms}:${g.inbox_rev}`;
    if(key!==inboxKey){const j=await api("GET","/api/inbox");inboxKey=key;renderQuestions(j.questions||[]);}
  }catch(e){}
  finally{inboxBusy=false;}
}
setInterval(poll,1000);
setInterval(pollInbox,2000);
poll();pollInbox();
</script>
</body>
</html>
"###;

#[cfg(test)]
mod tests {
    use super::{CONSOLE_HTML, console_response};
    use std::io::Read;

    #[test]
    fn console_html_has_no_rust_visibility_tokens() {
        assert!(!CONSOLE_HTML.contains("pub(super)"));
    }

    #[test]
    fn served_console_html_resolves_the_unlimited_marker_and_preserves_turn_labels() {
        let mut html = String::new();
        console_response().into_reader().read_to_string(&mut html).unwrap();
        assert!(!html.contains("__UNLIMITED__"));
        let header = html.split_once("function renderHeader(){").unwrap().1.split_once("\n}").unwrap().0;
        let unlimited = crate::model::UNLIMITED;
        assert!(header.contains(&format!(
            "const turns=st.max_total_turns==={unlimited}?`${{st.total_turns}}`:`${{st.total_turns}}/${{st.max_total_turns}}`;"
        )));
        assert!(header.contains(" · 턴 ${turns} · "));
    }

    /// Reply-rules spec test 30, the console's side: it draws what the backend folded under the
    /// line named, puts every line's seq on it, and asks again for a turn that is over.
    #[test]
    fn console_draws_folded_lines_under_their_line() {
        let poll = CONSOLE_HTML.split_once("async function pollLog(){").unwrap().1.split_once("\n}").unwrap().0;
        for part in [
            "d.dataset.seq=e.seq",
            r#"box.querySelector(`.e[data-seq="${e.folded_into}"]`)"#,
            r#"if(into&&e.fold_kind==="same")continue;"#,
            r#"el("summary",null,"마무리 글 보기")"#,
            "`답장 보냄 · req ${e.req_id}`",
            r#"const refold=foldFrom!==null&&!running;"#,
            "if(!refold&&running===logRun&&n.log_next_seq===logNext&&box.childNodes.length)return;",
            "foldFrom=j.running_from??null;",
            r#"d.dataset.rid=e.req_id;"#,
        ] {
            assert!(poll.contains(part), "{part}");
        }
        // Text only ever goes in as text.
        assert!(!poll.contains("innerHTML"));
    }

    /// Ask-user stage 3 test 1, the console's side: its questions come from the API the app uses,
    /// asked again only when `inbox_rev` moves, answers go to the question's route, and no text
    /// ever goes in as HTML.
    #[test]
    fn console_lists_questions_from_the_inbox_and_answers_them_as_text() {
        let script = CONSOLE_HTML.split_once("<script>").unwrap().1.split_once("</script>").unwrap().0;
        for part in [
            r#"const g=await api("GET","/api/graphs");"#,
            "const key=`${g.started_ms}:${g.inbox_rev}`;",
            r#"if(key!==inboxKey){const j=await api("GET","/api/inbox");"#,
            "`/api/g/${encodeURIComponent(q.graph)}/question/${q.id}/answer`",
            "answer({delegate:true},",
            r#"el("div","lbl","에이전트의 질문"),el("div","txt",q.ask.question)"#,
            r#"ta.placeholder="직접 쓰거나 덧붙이기 (비밀번호나 키는 적지 마세요)";"#,
            r#"send.title="답은 에이전트에게 글로만 전해져요. 앱의 권한은 바뀌지 않아요";"#,
            "j.paused?",
            r#"n.waiting_for_user?el("span","badge interrupted","질문 대기")"#,
            r#"asking?el("span","badge interrupted","답 기다림")"#,
            r#"if(t!=="ask")for(const [k,c] of cards)if(c.dataset.answered||c.dataset.closed){c.remove();cards.delete(k);}"#,
        ] {
            assert!(script.contains(part), "{part}");
        }
        for sink in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval(", "new Function"] {
            assert!(!script.contains(sink), "{sink}");
        }
        // Text goes in through `el` (textContent) or text nodes only.
        let el = script.split_once("function el(").unwrap().1.split_once('\n').unwrap().0;
        assert!(el.contains("e.textContent=text"));
    }

    /// Steer spec 4: a message that joined a request has no card; the request lists the words.
    #[test]
    fn console_timeline_shows_joined_messages_inside_their_request() {
        let timeline = CONSOLE_HTML.split_once("function renderTimeline(){").unwrap().1.split_once("\n}").unwrap().0;
        for part in
            ["if(r.shown_in!=null)continue;", r#"el("div","a",`덧붙임${from!=null?` #${from}`:""} · ${short(t,600)}`)"#]
        {
            assert!(timeline.contains(part), "{part}");
        }
        let at = |part: &str| timeline.find(part).unwrap();
        assert!(at("short(r.content") < at("r.added||[]") && at("r.added||[]") < at("short(r.reply"));
    }

    /// The console's script parses, where `node` is installed.
    #[test]
    fn console_script_parses() {
        if std::process::Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let script = CONSOLE_HTML.split_once("<script>").unwrap().1.split_once("</script>").unwrap().0;
        let script = script.replace("__UNLIMITED__", "0");
        let path = std::env::temp_dir().join(format!("ai-graph-console-{}.js", std::process::id()));
        std::fs::write(&path, script).unwrap();
        let out = std::process::Command::new("node").arg("--check").arg(&path).output().unwrap();
        std::fs::remove_file(&path).ok();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
