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
    bearer(req).is_some_and(|given| ct_eq(given.as_bytes(), token.as_bytes()))
}

/// The token in the header.
pub(super) fn bearer(req: &tiny_http::Request) -> Option<&str> {
    let v = req.headers().iter().find(|h| h.field.equiv("Authorization"))?.value.as_str().trim();
    v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).map(str::trim)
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
    req.respond(response(code, body, content_type)).ok();
}

pub(super) fn response(
    code: u16,
    body: Vec<u8>,
    content_type: Option<&str>,
) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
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
    resp
}

pub(super) fn respond_json(req: tiny_http::Request, code: u16, v: &Value) {
    respond_bytes(req, code, v.to_string().into_bytes(), Some("application/json; charset=utf-8"));
}

pub(super) fn respond_html(req: tiny_http::Request) {
    req.respond(console_response(&CONSOLE)).ok();
}

pub(super) fn console_response(page: &Page) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    tiny_http::Response::from_data(page.html.clone().into_bytes())
        .with_header(header("Content-Type: text/html; charset=utf-8"))
        .with_header(header("Cache-Control: no-store"))
        .with_header(header("X-Content-Type-Options: nosniff"))
        .with_header(header("Referrer-Policy: no-referrer"))
        .with_header(header("X-Frame-Options: DENY"))
        .with_header(header(&page.policy))
}

// ───────────────────────────── web console ─────────────────────────────

/// The web console, one page: `console/page.html` with its style and script put in. They are
/// files of their own so that `node` can test the script's functions (`console/test.mjs`).
pub(super) struct Page {
    html: String,
    /// The header that lets this very script run and no other (mobile spec 4.5).
    policy: String,
}

/// What the port of the app and of the wide console serves, and what the phones' port does.
pub(super) static CONSOLE: LazyLock<Page> = LazyLock::new(|| Page::new(false));
pub(super) static PHONE_CONSOLE: LazyLock<Page> = LazyLock::new(|| Page::new(true));

impl Page {
    fn new(phone: bool) -> Self {
        // The page says so when the backend it talks to is of another build (mobile spec 2.10).
        // The phones' port gives it to anybody who asks, so there it tells no version (4.2).
        let build = if phone { String::new() } else { crate::client::build_id() };
        let script = format!("\n{}", CONSOLE_SCRIPT.concat())
            .replace("__UNLIMITED__", &crate::model::UNLIMITED.to_string())
            .replace("__PHONE_PORT__", if phone { "true" } else { "false" })
            .replace("__BUILD__", &build);
        let html = include_str!("console/page.html")
            .replace("/*STYLE*/\n", concat!(include_str!("console/style.css"), include_str!("console/phone.css")))
            .replace("<!--HOME-->\n", if phone { HOME_LINKS } else { "" })
            .replace("\n/*SCRIPT*/\n", &script);
        let hash = encode_base64(&<sha2::Sha256 as sha2::Digest>::digest(script.as_bytes()));
        let policy = format!(
            "Content-Security-Policy: default-src 'none'; script-src 'sha256-{hash}'; style-src 'unsafe-inline'; \
             connect-src 'self'; img-src 'self' data:; {}base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            if phone { "manifest-src 'self'; " } else { "" }
        );
        Self { html, policy }
    }
}

/// Only the phones' port has these files (mobile spec 11.6).
const HOME_LINKS: &str = "<link rel=\"manifest\" href=\"/manifest.webmanifest\">\n\
     <link rel=\"apple-touch-icon\" href=\"/apple-touch-icon.png\">\n";

/// The console's script, in the order it runs.
const CONSOLE_SCRIPT: [&str; 16] = [
    include_str!("console/lib.js"),
    include_str!("console/work.js"),
    include_str!("console/places.js"),
    include_str!("console/net.js"),
    include_str!("console/md.js"),
    include_str!("console/drawing.js"),
    include_str!("console/parts.js"),
    include_str!("console/lists.js"),
    include_str!("console/map.js"),
    include_str!("console/flow.js"),
    include_str!("console/attach.js"),
    include_str!("console/thumbs.js"),
    include_str!("console/chat.js"),
    include_str!("console/talk.js"),
    include_str!("console/home.js"),
    include_str!("console/app.js"),
];

#[cfg(test)]
mod tests {
    use super::{CONSOLE, CONSOLE_SCRIPT, PHONE_CONSOLE, Page, encode_base64};

    fn script_of(page: &Page) -> &str {
        page.html.split_once("<script>").unwrap().1.split_once("</script>").unwrap().0
    }

    fn script() -> &'static str {
        script_of(&CONSOLE)
    }

    #[test]
    fn the_console_page_has_its_style_and_whole_script() {
        for page in [&*CONSOLE, &*PHONE_CONSOLE] {
            for marker in ["/*STYLE*/", "/*SCRIPT*/", "<!--HOME-->", "__UNLIMITED__", "__BUILD__", "__PHONE_PORT__"] {
                assert!(!page.html.contains(marker), "{marker}");
            }
            assert!(page.html.contains("<style>\n:root{"));
            // Up to the page's own `</script>`: no part of the script ends it early.
            assert!(script_of(page).starts_with("\n") && script_of(page).ends_with(last_lines()));
            assert_eq!(page.html.matches("<script").count(), 1);
        }
    }

    /// The end of the last file, which has no marker in it.
    fn last_lines() -> &'static str {
        let last = CONSOLE_SCRIPT.last().unwrap();
        &last[last.trim_end().rfind('\n').unwrap()..]
    }

    #[test]
    fn served_console_html_resolves_its_markers_and_preserves_turn_labels() {
        let unlimited = crate::model::UNLIMITED;
        assert!(script().contains(&format!(
            "S.brief.max_total_turns==={unlimited}?S.brief.total_turns:`${{S.brief.total_turns}}/${{S.brief.max_total_turns}}`"
        )));
        assert!(script().contains(&format!("const BUILD=\"{}\";", crate::client::build_id())));
        assert!(script().contains("const PHONE_PORT=false;"));
        assert!(script_of(&PHONE_CONSOLE).contains("const PHONE_PORT=true;"));
        let (html, build) = (&PHONE_CONSOLE.html, crate::client::build_id());
        assert!(!html.contains(&build) && !html.contains(env!("CARGO_PKG_VERSION")), "no version for anybody");
    }

    /// 2a.7: the policy lets the script in the page run, and nothing else.
    #[test]
    fn the_policy_names_the_script_that_is_served() {
        for page in [&*CONSOLE, &*PHONE_CONSOLE] {
            let hash = encode_base64(&<sha2::Sha256 as sha2::Digest>::digest(script_of(page).as_bytes()));
            let scripts = page.policy.split("script-src ").nth(1).unwrap().split(';').next().unwrap();
            assert_eq!(scripts, format!("'sha256-{hash}'"));
            assert!(!script_of(page).contains('\r'), "a browser hashes it with other line ends");
            // Handlers in the page's tags wouldn't run.
            let tags = page.html.split_once("<body").unwrap().1.split_once("<script>").unwrap().0;
            assert!(!tags.split_whitespace().any(|word| word.starts_with("on") && word.contains('=')));
        }
    }

    /// What an agent writes becomes a link in one place, which checks where it leads (mobile spec 11.5).
    #[test]
    fn links_are_made_in_one_place() {
        let set = |script: &str| {
            let after = script.split(".href").skip(1).map(str::trim_start);
            after.filter(|rest| rest.starts_with('=') && !rest.starts_with("==")).count()
        };
        assert_eq!(set("a.href=x;a.href = y;a.href===z;b=a.href"), 2);
        assert_eq!(set(script()), 1);
        let link = script().split_once("function mdLink(").unwrap().1.split_once("\n}\n").unwrap().0;
        assert_eq!(set(link), 1);
        assert!(link.starts_with("text,url){\n  const u=mdAddress(url);if(!u)return text;"), "{link}");
        assert!(link.contains(r#"a.target="_blank";a.rel="noopener noreferrer""#));
        for other in
            ["\"href\"", "'href'", "href:", "xlink", "window.open", "location.assign", "location.replace", ".action="]
        {
            assert!(!script().contains(other), "{other}");
        }
    }

    /// No text ever goes in as HTML, anywhere in the script; and the master token is kept for the
    /// tab only (mobile spec 2.4, 2.9).
    #[test]
    fn console_text_only_goes_in_as_text() {
        let sinks = [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
            "new Function",
            "DOMParser",
            "createContextualFragment",
            "setHTML",
            "srcdoc",
            "javascript:",
        ];
        for sink in sinks {
            assert!(!script().contains(sink), "{sink}");
        }
        // Text goes in through `el` (textContent) or as text nodes only.
        let el = script().split_once("function el(").unwrap().1.split_once('\n').unwrap().0;
        assert!(el.contains("e.textContent=text"));
        // `localStorage` gets the last place, what is being written, which answers were read, and
        // what `POST /api/pair` gave: a device's own token.
        for line in script().lines().filter(|l| l.contains("localStorage") && l.contains("setItem")) {
            let place = line.contains(r#"localStorage.setItem("wovi.last",JSON.stringify(v))"#);
            let device = line.contains(r#"localStorage.setItem("wovi.device",JSON.stringify(d))"#);
            let read = line.contains(r#"localStorage.setItem("wovi.read",JSON.stringify(opened.by))"#);
            // On the phones' port only, under no other name (mobile spec 11.3).
            let draft = line.contains(r#"localStorage.setItem("wovi.draft."+of,"#);
            assert!(place || device || read || draft, "{line}");
        }
        assert_eq!(script().matches("localStorage.setItem").count(), 4);
        assert_eq!(script().matches("keepDevice(").count(), 2, "its definition and `pair`");
        assert!(script().contains("keepDevice({id:j.device,token:j.token})"));
        // No other way in: `localStorage.x=…`, or under another name.
        assert!(!script().contains("localStorage[") && !script().contains("=localStorage"));
    }

    /// Every request goes through `call`, and `api` asks the phones' port who it is before the
    /// token goes along (mobile spec 4.5).
    #[test]
    fn the_token_goes_out_in_one_place() {
        assert_eq!(script().matches("fetch(").count(), 1);
        assert_eq!(script().matches("\"Authorization\"").count(), 1);
        for other in ["XMLHttpRequest", "sendBeacon", "WebSocket", "EventSource"] {
            assert!(!script().contains(other), "{other}");
        }
        let api = script().split_once("async function api(").unwrap().1.split_once("\n}\n").unwrap().0;
        let (check, send) = (api.find("await knownServer()").unwrap(), api.find("await call(").unwrap());
        assert!(check < send);
    }

    /// One place makes a picture, of a photo this page made small itself. What was kept in the
    /// browser is looked at again before it is one (phone screens spec 9.5).
    #[test]
    fn console_pictures_are_photos_it_made() {
        assert!(script().contains(r#"return isThumb(p.data)&&h("img",{src:p.data,"#));
        assert!(script().contains(r"/^data:image\/jpeg;base64,[A-Za-z0-9+/]+={0,2}$/.test(data)"));
        for once in ["src:", "\"img\",{", "data:image"] {
            assert_eq!(script().matches(once).count(), 1, "{once}");
        }
        for never in [".src", "\"src\"", "createObjectURL"] {
            assert!(!script().contains(never), "{never}");
        }
    }

    /// The console never asks for `/api/state`, whose answer holds everything (mobile spec 3).
    #[test]
    fn console_reads_the_light_answers_only() {
        assert!(!script().contains("/api/state") && script().contains("brief?tag="));
    }

    /// What the console decides, tested by `console/test.mjs`, where `node` is installed.
    #[test]
    fn console_script_tests() {
        if std::process::Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let test = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/remote/console/test.mjs");
        let out = std::process::Command::new("node").arg(test).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
        assert!(text.contains("criterion 10"), "{text}");
    }
}
