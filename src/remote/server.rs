//! The HTTP/JSON server: listening, authentication, request parsing and responses, plus the
//! embedded web console.

use std::sync::LazyLock;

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

/// The web console, one page: `console/page.html` with its style and script put in. They are
/// files of their own so that `node` can test the script's functions.
pub(super) static CONSOLE_HTML: LazyLock<String> = LazyLock::new(|| {
    include_str!("console/page.html")
        .replace("/*STYLE*/\n", include_str!("console/style.css"))
        .replace("/*SCRIPT*/\n", include_str!("console/console.js"))
});

#[cfg(test)]
mod tests {
    use super::{CONSOLE_HTML, console_response};
    use std::io::Read;

    #[test]
    fn the_console_page_has_its_style_and_script() {
        for marker in ["/*STYLE*/", "/*SCRIPT*/"] {
            assert!(!CONSOLE_HTML.contains(marker), "{marker}");
        }
        assert!(CONSOLE_HTML.contains("<style>\n:root{") && CONSOLE_HTML.contains("<script>\n\"use strict\";"));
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
