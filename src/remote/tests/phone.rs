//! The phones' port over real HTTP (mobile spec 4, stage 2a): who gets in, in what order requests
//! are refused, connecting and disconnecting. The routes are in `phone_routes.rs`; what the link
//! decides by itself is tested in `src/phone/link_tests.rs`, the time limits in `limits_tests.rs`.

use std::sync::atomic::AtomicU16;

use super::*;
use crate::phone::{Link, PhoneLink, PhoneStatus};
use crate::runtime::Status;

/// A request that waits for its body ends by itself after ten seconds: what takes less than this
/// didn't wait for it. A second, as the spec has it, is too short for a test machine's disk.
pub(super) const MOMENT: Duration = Duration::from_secs(5);

pub(super) const HOST: &str = "pc.tail1.ts.net";

/// What the PC's Tailscale is: the port its way leads to, and whether that is open to all.
#[derive(Default)]
pub(super) struct Tailscale {
    to: AtomicU16,
    public: AtomicBool,
    /// It takes as long as this is held.
    slow: Mutex<()>,
}

impl Tailscale {
    fn says(&self, what: &str) -> String {
        drop(self.slow.lock().unwrap());
        if what == "status" {
            let me = json!({ "DNSName": format!("{HOST}.") });
            return json!({ "BackendState": "Running", "Self": me, "CertDomains": [HOST] }).to_string();
        }
        let to = json!({ "Proxy": format!("http://127.0.0.1:{}", self.to.load(Ordering::Relaxed)) });
        let mut serve = json!({ "Web": { format!("{HOST}:443"): { "Handlers": { "/": to } } } });
        if self.public.load(Ordering::Relaxed) {
            serve["AllowFunnel"] = json!({ format!("{HOST}:443"): true });
        }
        serve.to_string()
    }
}

pub(super) struct Phones {
    pub f: Fixture,
    pub others: Vec<u64>,
    pub tailscale: Arc<Tailscale>,
    /// A graph nobody has opened.
    pub closed: String,
    /// The device's token and number.
    pub token: String,
    pub device: String,
}

pub(super) struct Reply {
    pub status: u16,
    pub head: String,
    pub body: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }

    /// The status and the word for it.
    pub fn no(&self) -> (u16, String) {
        (self.status, self.json()["code"].as_str().unwrap_or_default().to_string())
    }
}

/// A free port other than the real one, which this PC may use.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

pub(super) fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + TEST_TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn open_phones(store: crate::store::Store, tailscale: &Arc<Tailscale>) -> Arc<Hub> {
    let says = tailscale.clone();
    let link = PhoneLink::with_tailscale(store.root(), move |what| Some(says.says(what)));
    Hub::open_with_phone(store, Default::default(), link).unwrap()
}

/// The phone link is off, and nothing is connected.
pub(super) fn off_phones() -> Phones {
    let tailscale = Arc::<Tailscale>::default();
    let mut closed = String::new();
    let (f, others) = fixture_opened(1, |store| {
        let mut index = store.load_index().unwrap();
        closed = store.create_graph(&mut index, "", "closed one", &Default::default()).unwrap().id;
        std::fs::write(store.root().join("phone.json"), json!({ "port": free_port() }).to_string()).unwrap();
        open_phones(store, &tailscale)
    });
    f.hub.phone.start(&f.hub);
    Phones { f, others, tailscale, closed, token: String::new(), device: String::new() }
}

/// On and ready, with one phone connected.
pub(super) fn phones() -> Phones {
    let mut p = off_phones();
    p.turn(true);
    p.ready();
    (p.device, p.token) = p.connect("iPhone · Safari");
    p
}

impl Phones {
    /// What the app's card asks.
    pub fn app(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        client(&self.f).call(method, path, body.as_ref()).unwrap()
    }

    fn status(&self) -> PhoneStatus {
        serde_json::from_value(self.app("GET", "/api/phone", None)).unwrap()
    }

    pub fn turn(&self, on: bool) -> PhoneStatus {
        serde_json::from_value(self.app("PUT", "/api/phone", Some(json!({ "enabled": on })))).unwrap()
    }

    fn port(&self) -> u16 {
        self.f.hub.phone.number().expect("the port is open")
    }

    /// Tailscale leads to the port as soon as it is open.
    pub fn ready(&self) {
        wait_until("the port", || self.f.hub.phone.number().is_some());
        self.tailscale.to.store(self.port(), Ordering::Relaxed);
        self.app("GET", "/api/phone?card=1&again=1", None);
        wait_until("ready", || {
            self.app("GET", "/api/phone?again=1", None);
            self.status().link == Link::Ready && self.f.hub.phone.link().check().is_ok()
        });
    }

    /// The device's number and its token.
    pub fn connect(&self, name: &str) -> (String, String) {
        let code = self.app("POST", "/api/phone/code", None);
        let new = self.pair(code["code"].as_str().unwrap(), name);
        assert_eq!(new.status, 200, "{}", new.body);
        let text = |key: &str| new.json()[key].as_str().unwrap().to_string();
        (text("device"), text("token"))
    }

    fn pair(&self, code: &str, name: &str) -> Reply {
        self.json("", "POST", "/api/pair", &json!({ "code": code, "name": name }))
    }

    /// As it goes over the wire; `heads` in place of the usual ones.
    pub fn raw(&self, method: &str, path: &str, heads: &str, body: &str) -> Reply {
        let mut wire = self.wire();
        let length = if body.is_empty() { String::new() } else { format!("Content-Length: {}\r\n", body.len()) };
        write!(wire, "{method} {path} HTTP/1.1\r\n{heads}{length}Connection: close\r\n\r\n{body}").ok();
        read_reply(wire)
    }

    pub fn wire(&self) -> TcpStream {
        let wire = TcpStream::connect(("127.0.0.1", self.port())).unwrap();
        wire.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        wire
    }

    pub fn json(&self, token: &str, method: &str, path: &str, body: &Value) -> Reply {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        self.raw(method, path, &heads(token), &body)
    }

    /// As the connected phone.
    pub fn ask(&self, method: &str, path: &str, body: Value) -> Reply {
        self.json(&self.token, method, path, &body)
    }

    pub fn graph(&self, rest: &str) -> String {
        format!("/api/g/{}/{rest}", self.f.hub.active().unwrap().id)
    }

    pub fn message(&self) -> String {
        self.graph(&format!("node/{}/message", self.f.node))
    }

    /// A request whose head is in and whose body isn't: past the token and the list, and not
    /// carried out yet.
    pub fn halfway(&self, path: &str, body: &Value) -> Halfway {
        let body = body.to_string();
        // A short body is read with the head.
        assert!(body.len() > 1024);
        let mut wire = self.wire();
        let heads = heads(&self.token);
        let length = body.len();
        write!(wire, "POST {path} HTTP/1.1\r\n{heads}Content-Length: {length}\r\nConnection: close\r\n\r\n").unwrap();
        let (start, rest) = body.split_at(10);
        wire.write_all(start.as_bytes()).unwrap();
        Halfway { wire, rest: rest.to_string() }
    }

    pub fn requests(&self) -> usize {
        self.f.rt.lock().requests.len()
    }
}

pub(super) struct Halfway {
    wire: TcpStream,
    rest: String,
}

impl Halfway {
    pub fn finish(mut self) -> Reply {
        self.wire.write_all(self.rest.as_bytes()).unwrap();
        read_reply(self.wire)
    }
}

pub(super) fn heads(token: &str) -> String {
    let token = if token.is_empty() { String::new() } else { format!("Authorization: Bearer {token}\r\n") };
    format!("Host: {HOST}\r\nContent-Type: application/json\r\n{token}")
}

pub(super) fn read_reply(mut wire: TcpStream) -> Reply {
    let mut bytes = Vec::new();
    // Whatever came before a reset counts: the answer has to be in it.
    wire.read_to_end(&mut bytes).ok();
    let split = bytes.windows(4).position(|w| w == b"\r\n\r\n");
    let split = split.unwrap_or_else(|| panic!("no answer: {:?}", String::from_utf8_lossy(&bytes)));
    let head = String::from_utf8(bytes[..split].to_vec()).unwrap();
    let mut body = bytes[split + 4..].to_vec();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    // As bytes: a chunk may end inside a letter.
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let (mut rest, mut whole) = (&body[..], Vec::new());
        while let Some(end) = rest.windows(2).position(|w| w == b"\r\n") {
            let size = usize::from_str_radix(std::str::from_utf8(&rest[..end]).unwrap(), 16).unwrap();
            whole.extend_from_slice(&rest[end + 2..end + 2 + size]);
            rest = &rest[(end + 4 + size).min(rest.len())..];
        }
        body = whole;
    }
    // A picture's as far as it goes.
    let body = String::from_utf8_lossy(&body).into_owned();
    Reply { status, head, body }
}

fn long(content: &str) -> Value {
    json!({ "content": format!("{content}{}", " ".repeat(2000)), "new_request": true })
}

// ───── 2a.1: who gets in ─────

#[test]
fn only_a_devices_token_opens_the_phones_port_and_only_the_master_token_the_other() {
    let p = phones();
    let master = p.f.server.token().to_string();
    let wrong = "0".repeat(64);
    for token in ["", " ", "x", &master, &wrong, &p.token[..63], &format!("{}0", p.token)] {
        let no = p.json(token, "GET", "/api/ping", &Value::Null);
        assert_eq!(no.no(), (401, "disconnected".into()), "{token:?}");
        // The same without a way in: nobody learns what there is.
        assert_eq!(p.json(token, "GET", "/api/state", &Value::Null).no().0, 401);
    }
    assert_eq!(p.raw("GET", &format!("/api/ping?token={}", p.token), &heads(""), "").status, 401);
    let ping = p.ask("GET", "/api/ping", Value::Null);
    assert_eq!(ping.status, 200);
    assert_eq!(ping.json()["access"], "phone");
    assert_eq!(p.app("GET", "/api/ping", None)["access"], "full");
    let here = test_client(p.f.server.port(), p.token.clone());
    for (method, path) in [("GET", "/api/ping"), ("GET", "/api/phone"), ("DELETE", "/api/phone/me")] {
        assert_eq!(here.request_raw(method, path, None).unwrap().0, 401, "{path}");
    }
    assert!(!ping.head.to_ascii_lowercase().contains("access-control"), "{}", ping.head);
}

#[test]
fn there_is_a_port_only_while_it_is_on() {
    let p = off_phones();
    assert_eq!(p.f.hub.phone.number(), None);
    p.turn(true);
    p.ready();
    let port = p.port();
    // A connection that stays, as Serve keeps them.
    let mut kept = p.wire();
    write!(kept, "GET / HTTP/1.1\r\nHost: {HOST}\r\n\r\n").unwrap();
    let mut some = [0; 12];
    kept.read_exact(&mut some).unwrap();
    assert_eq!(&some, b"HTTP/1.1 200");
    assert!(!p.turn(false).enabled);
    let mut rest = Vec::new();
    kept.read_to_end(&mut rest).ok();
    wait_until("closed", || TcpStream::connect(("127.0.0.1", port)).is_err());
    // And again on the same port.
    p.turn(true);
    p.ready();
    assert_eq!(p.port(), port);
}

// ───── 2a.3: connecting ─────

#[test]
fn a_code_connects_one_phone_and_every_refusal_is_the_same() {
    let p = phones();
    let code = p.app("POST", "/api/phone/code", None)["code"].as_str().unwrap().to_string();
    let (once, twice) = std::thread::scope(|s| {
        let [a, b] = [(); 2].map(|()| s.spawn(|| p.pair(&code, "x")));
        (a.join().unwrap(), b.join().unwrap())
    });
    let (new, no) = if once.status == 200 { (once, twice) } else { (twice, once) };
    assert_eq!((new.status, no.status), (200, 403), "{} {}", new.body, no.body);
    let old = p.app("POST", "/api/phone/code", None)["code"].as_str().unwrap().to_string();
    let newer = p.app("POST", "/api/phone/code", None);
    let refused = [
        p.pair(&old, "x"),
        p.pair("AAAA-AAAA", "x"),
        p.pair("", ""),
        p.json("", "POST", "/api/pair", &json!({ "code": 7 })),
        {
            p.app("DELETE", "/api/phone/code", None);
            p.pair(newer["code"].as_str().unwrap(), "x")
        },
    ];
    for r in refused {
        assert_eq!((r.status, &r.body), (403, &no.body));
    }
    assert!(no.json()["error"].as_str().unwrap().contains("PC에서 새 코드를"));
}

/// 2a.4, what the HTTP side adds: the token is told once, to the phone alone.
#[test]
fn no_answer_and_no_file_has_a_token_or_a_code() {
    let p = phones();
    let code = p.app("POST", "/api/phone/code", None);
    let code = code["code"].as_str().unwrap();
    let file = std::fs::read_to_string(p.f.dir.join("phone.json")).unwrap();
    let status = p.app("GET", "/api/phone", None).to_string();
    let wrong = p.pair(&format!("{}X", &code[..8]), "x");
    for text in [&file, &status, &wrong.body, &p.ask("GET", "/api/none", Value::Null).body] {
        assert!(!text.contains(&p.token) && !text.contains(code) && !text.contains(&code.replace('-', "")), "{text}");
    }
    let hash = serde_json::from_str::<Value>(&file).unwrap()["devices"][0]["token_sha256"].clone();
    assert!(!status.contains(hash.as_str().expect("a hash in the file")));
}

// ───── 2a.6: what is refused, in what order, and how ─────

#[test]
fn a_request_is_refused_before_its_body_is_looked_at() {
    let p = phones();
    let with = |body: &str, heads: &str, path: &str| p.raw("POST", path, heads, body);
    // Not JSON: another site's form. It doesn't count as a wrong try.
    let code = p.app("POST", "/api/phone/code", None);
    for kind in ["", "Content-Type: text/plain\r\n", "Content-Type: application/x-www-form-urlencoded\r\n"] {
        for _ in 0..8 {
            let r = with(r#"{"code":"x"}"#, &format!("Host: {HOST}\r\n{kind}"), "/api/pair");
            assert_eq!(r.no(), (415, "not_json".into()));
        }
    }
    assert_eq!(p.pair(code["code"].as_str().unwrap(), "x").status, 200, "24 of them, and it still works");
    // Another name, none, or two.
    for host in ["evil.example", "127.0.0.1", "localhost:7879", ""] {
        assert_eq!(p.raw("GET", "/", &format!("Host: {host}\r\n"), "").status, 421, "{host:?}");
    }
    assert_eq!(p.raw("GET", "/", "", "").status, 421);
    assert_eq!(p.raw("GET", "/", &format!("Host: {HOST}\r\nHost: evil\r\n"), "").status, 421);
    // Too long, said before anything of it is read and also when it doesn't say how long it is.
    let too_long = json!({ "content": "가".repeat(30_000) }).to_string();
    assert_eq!(with(&too_long, &heads(&p.token), &p.message()).no(), (413, "too_long".into()));
    assert_eq!(with(&json!({ "code": "x".repeat(1100) }).to_string(), &heads(""), "/api/pair").status, 413);
    let chunk = "x".repeat(70_000);
    let mut wire = p.wire();
    let head = format!("POST {} HTTP/1.1\r\n{}Transfer-Encoding: chunked\r\n\r\n", p.message(), heads(&p.token));
    write!(wire, "{head}{:x}\r\n{chunk}\r\n0\r\n\r\n", chunk.len()).unwrap();
    assert_eq!(read_reply(wire).status, 413);
    assert_eq!(p.raw("GET", "/", &format!("Host: {HOST}\r\nX: {}\r\n", "x".repeat(33_000)), "").status, 431);
    // Not JSON inside.
    assert_eq!(with("{", &heads(&p.token), &p.message()).no(), (400, "unreadable".into()));
    // A body of up to 64 KB with a refusal: the answer arrives, and then the connection ends
    // (`read_reply` reads to its end, although nothing asked for that).
    let body = "x".repeat(60_000);
    let mut wire = p.wire();
    let length = body.len();
    write!(wire, "POST /api/state HTTP/1.1\r\n{}Content-Length: {length}\r\n\r\n{body}", heads("")).unwrap();
    assert_eq!(read_reply(wire).no(), (401, "disconnected".into()));
    assert_eq!(p.requests(), 0);
}

/// Funnel, stopped, getting ready, the name, the token, the list, and only then the kind of body:
/// each refusal comes before the next one, whatever else is wrong too.
#[test]
fn a_request_with_everything_wrong_hears_the_first_reason() {
    let p = off_phones();
    let slow = p.tailscale.slow.lock().unwrap();
    p.turn(true);
    wait_until("the port", || p.f.hub.phone.number().is_some());
    // Nothing right: another host, no token, a path that isn't on the list, a form.
    let heads = |host: &str, token: &str| {
        let token = if token.is_empty() { String::new() } else { format!("Authorization: Bearer {token}\r\n") };
        format!("Host: {host}\r\n{token}Content-Type: text/plain\r\n")
    };
    let ask = |path: &str, heads: &str| p.raw("POST", path, heads, "x").no();
    assert_eq!(ask("/api/state", &heads("evil", "")), (503, "preparing".into()));
    drop(slow);
    p.ready();
    let (_, token) = p.connect("x");
    assert_eq!(ask("/api/state", &heads("evil", "")), (421, "host".into()));
    assert_eq!(ask("/api/state", &heads("evil", &token)), (421, "host".into()));
    assert_eq!(ask("/api/state", &heads(HOST, "")), (401, "disconnected".into()));
    assert_eq!(ask("/api/state", &heads(HOST, &token)), (403, "not_allowed".into()));
    assert_eq!(ask(&p.message(), &heads(HOST, "")), (401, "disconnected".into()));
    assert_eq!(ask(&p.message(), &heads(HOST, &token)), (415, "not_json".into()));
    // `authorize` alone would still know the phone: that all is stopped is asked before it.
    p.tailscale.public.store(true, Ordering::Relaxed);
    let outside = format!("{}Tailscale-Funnel-Request: ?1\r\n", heads("evil", ""));
    assert_eq!(ask("/api/state", &outside), (403, "stopped".into()));
    assert_eq!(ask("/api/state", &heads("evil", "")), (403, "stopped".into()));
    assert_eq!(ask(&p.message(), &heads(HOST, &token)), (403, "stopped".into()));
    assert!(p.f.hub.phone.link().authorize(&token).is_some());
}

/// From the internet while nothing is known yet: that says enough, and it isn't "getting ready".
#[test]
fn a_request_from_the_internet_isnt_told_to_wait() {
    let p = off_phones();
    let slow = p.tailscale.slow.lock().unwrap();
    p.turn(true);
    wait_until("the port", || p.f.hub.phone.number().is_some());
    let outside = p.raw("GET", "/", "Host: evil\r\nTailscale-Funnel-Request: ?1\r\n", "");
    assert_eq!(outside.status, 403);
    drop(slow);
}

#[test]
fn the_server_check_tells_a_bad_question_from_an_unknown_phone() {
    let p = phones();
    let hello = |device: &str, nonce: &str| {
        p.json("", "POST", "/api/phone/hello", &json!({ "device": device, "nonce": nonce }))
    };
    let nonce = "ab".repeat(32);
    let proof = hello(&p.device, &nonce);
    assert_eq!(proof.status, 200);
    // What it is made of has values made elsewhere in `link_tests.rs`.
    assert_eq!(proof.json(), json!({ "proof": p.f.hub.phone.link().hello(&p.device, &nonce).unwrap() }));
    assert_ne!(proof.body, hello(&p.device, &"cd".repeat(32)).body);
    for bad in ["", "short", &"x".repeat(129), "with space in the middle", "가가가가가가가가가가가가가가가가"]
    {
        assert_eq!(hello(&p.device, bad).status, 400, "{bad:?}");
    }
    assert_eq!(hello("0123456789abcdef", &nonce).no(), (401, "disconnected".into()));
    assert!(!proof.body.contains(&p.token));
}

#[test]
fn the_page_says_nothing_about_this_pc() {
    let p = phones();
    let page = p.raw("GET", "/", &format!("Host: {HOST}\r\n"), "");
    assert_eq!(page.status, 200);
    assert!(page.head.contains("script-src 'sha256-"), "{}", page.head);
    assert!(!page.head.contains("script-src 'unsafe-inline'"), "{}", page.head);
    for told in [env!("CARGO_PKG_VERSION"), &crate::client::build_id(), HOST, "closed one", p.f.server.token()] {
        assert!(!page.body.contains(told) && !page.head.contains(told), "{told}");
    }
    // Nothing else is there without a token.
    for path in ["/index.html", "//", "/favicon.ico", "/api", "/api/pair", "/api/phone/hello"] {
        assert_eq!(p.json("", "GET", path, &Value::Null).status, 401, "{path}");
    }
}

// ───── 11.6: the home screen ─────

const HOME_FILES: [(&str, &str, &[u8]); 4] = [
    ("/manifest.webmanifest", "application/manifest+json", include_bytes!("../console/home/manifest.webmanifest")),
    ("/icon-192.png", "image/png", include_bytes!("../console/home/icon-192.png")),
    ("/icon-512.png", "image/png", include_bytes!("../console/home/icon-512.png")),
    ("/apple-touch-icon.png", "image/png", include_bytes!("../console/home/apple-touch-icon.png")),
];

#[test]
fn the_files_of_the_home_screen_need_no_token_and_say_nothing_about_this_pc() {
    let p = phones();
    for (path, kind, body) in HOME_FILES {
        let got = p.raw("GET", path, &format!("Host: {HOST}\r\n"), "");
        assert_eq!((got.status, got.body), (200, String::from_utf8_lossy(body).into_owned()), "{path}");
        assert!(got.head.contains(&format!("Content-Type: {kind}\r\n")), "{}", got.head);
        assert!(got.head.contains("X-Content-Type-Options: nosniff"), "{}", got.head);
        for told in [env!("CARGO_PKG_VERSION"), &crate::client::build_id(), HOST, "closed one", p.f.server.token()] {
            assert!(!got.head.contains(told), "{told}");
            assert!(!body.windows(told.len()).any(|part| part == told.as_bytes()), "{path}: {told}");
        }
    }
    let manifest: Value = serde_json::from_slice(HOME_FILES[0].2).unwrap();
    for (key, value) in [
        ("name", "Wovi"),
        ("short_name", "Wovi"),
        ("start_url", "/"),
        ("id", "/"),
        ("display", "standalone"),
        ("background_color", "#1a1918"),
        ("theme_color", "#1a1918"),
    ] {
        assert_eq!(manifest[key], value, "{key}");
    }
    let icons = manifest["icons"].as_array().unwrap();
    assert_eq!(icons.len(), 2);
    let side = |png: &[u8]| u32::from_be_bytes(png[16..20].try_into().unwrap());
    for icon in icons {
        let (_, kind, png) = HOME_FILES.into_iter().find(|(path, ..)| icon["src"] == *path).unwrap();
        assert_eq!((&icon["type"], &icon["sizes"]), (&json!(kind), &json!(format!("{0}x{0}", side(png)))));
    }
    assert_eq!(side(HOME_FILES[3].2), 180);
    // The page says where they are, and lets the browser have them; the other port has neither.
    let page = p.raw("GET", "/", &heads(""), "");
    assert!(page.head.contains("; img-src 'self' data:; manifest-src 'self'; "), "{}", page.head);
    assert!(page.body.contains("<link rel=\"manifest\" href=\"/manifest.webmanifest\">"));
    assert!(page.body.contains("<link rel=\"apple-touch-icon\" href=\"/apple-touch-icon.png\">"));
    // Nothing that is only like them, whoever asks.
    for path in [
        "/icon-192.png/",
        "//icon-192.png",
        "/icon-192.PNG",
        "/icon-192.png%00",
        "/icon-180.png",
        "/home/icon-192.png",
        "/icons/../phone.json",
        "/icon-192.png/../phone.json",
        "/phone.json",
        "/manifest.json",
    ] {
        assert_eq!(p.json("", "GET", path, &Value::Null).status, 401, "{path}");
        assert_eq!(p.ask("GET", path, Value::Null).status, 403, "{path}");
    }
    for method in ["POST", "HEAD", "PUT", "OPTIONS"] {
        assert_eq!(p.json("", method, "/icon-192.png", &Value::Null).status, 401, "{method}");
    }
}

/// From the internet, from another host, stopped or not ready yet: what the page says, in one line.
#[test]
fn the_files_of_the_home_screen_are_refused_as_the_page_is() {
    let p = off_phones();
    let slow = p.tailscale.slow.lock().unwrap();
    p.turn(true);
    wait_until("the port", || p.f.hub.phone.number().is_some());
    let all = |heads: &str| {
        let page = p.raw("GET", "/", heads, "").status;
        for (path, ..) in HOME_FILES {
            let no = p.raw("GET", path, heads, "");
            assert_eq!(no.status, page, "{path}");
            assert!(no.json()["error"].is_string() && !no.body.contains('\n'), "{}", no.body);
        }
        page
    };
    assert_eq!(all(&heads("")), 503);
    drop(slow);
    p.ready();
    assert_eq!(all("Host: evil\r\n"), 421);
    assert_eq!(all(""), 421);
    p.tailscale.public.store(true, Ordering::Relaxed);
    assert_eq!(all(&format!("{}Tailscale-Funnel-Request: ?1\r\n", heads(""))), 403);
    assert_eq!(all(&heads("")), 403);
}

// ───── 2a.12, 4.2: stopped, preparing ─────

#[test]
fn a_request_from_the_internet_gets_a_403_whatever_it_asks_for_and_so_does_everyone_after() {
    let p = phones();
    let from_outside = |method: &str, path: &str| {
        p.raw(method, path, &format!("{}tailscale-funnel-request: ?1\r\n", heads(&p.token)), "")
    };
    p.tailscale.public.store(true, Ordering::Relaxed);
    assert_eq!(from_outside("GET", "/").status, 403);
    let page = p.raw("GET", "/", &heads(""), "");
    assert_eq!(page.status, 403);
    assert!(page.head.contains("text/html") && !page.head.contains("Refresh"), "{}", page.head);
    assert!(page.body.contains("PC에서 휴대폰 연결을 멈췄어요") && !page.body.contains("<script"), "{}", page.body);
    // JSON, also for another host and without a token: 403 comes before 421 and 401.
    let stopped = (403, "stopped".to_string());
    assert_eq!(p.ask("GET", "/api/ping", Value::Null).no(), stopped);
    assert_eq!(p.raw("GET", "/api/ping", "Host: evil\r\n", "").no(), stopped);
    assert_eq!(p.pair("AAAA-AAAA", "x").no(), stopped);
    assert_eq!(from_outside("POST", "/api/pair").no(), stopped);
    wait_until("read", || p.status().link == Link::Public);
    // Private again: twice in a row, and the phone is still connected.
    p.tailscale.public.store(false, Ordering::Relaxed);
    p.ready();
    assert_eq!(p.ask("GET", "/api/ping", Value::Null).status, 200);
}

#[test]
fn until_tailscale_was_read_once_everything_waits() {
    let p = off_phones();
    let slow = p.tailscale.slow.lock().unwrap();
    p.turn(true);
    wait_until("the port", || p.f.hub.phone.number().is_some());
    let page = p.raw("GET", "/", "Host: evil\r\n", "");
    assert_eq!(page.status, 503);
    assert!(page.head.contains("Refresh: 3") && page.body.contains("준비하는 중이에요"), "{}", page.head);
    assert_eq!(p.json("x", "GET", "/api/ping", &Value::Null).no(), (503, "preparing".into()));
    // The app hears at once how far it is.
    assert_eq!(p.status().link, Link::Checking);
    drop(slow);
    p.ready();
    assert_eq!(p.raw("GET", "/", &heads(""), "").status, 200);
}

// ───── 2a.5: disconnecting ─────

#[test]
fn a_disconnected_phone_gets_a_401_and_what_it_had_under_way_is_not_done() {
    let p = phones();
    let (other, token) = p.connect("iPad");
    let before = p.requests();
    let message = p.halfway(&p.message(), &long("late"));
    let stop = p.halfway(&p.graph("stop_all"), &long(""));
    // Its body is all that is missing: it is in.
    std::thread::sleep(Duration::from_millis(100));
    let status = p.app("DELETE", &format!("/api/phone/device/{}", p.device), None);
    assert_eq!(status["devices"].as_array().unwrap().len(), 1);
    assert_eq!(p.ask("GET", "/api/ping", Value::Null).no(), (401, "disconnected".into()));
    for halfway in [message, stop] {
        let no = halfway.finish();
        assert_eq!(no.no(), (401, "disconnected".into()));
    }
    assert_eq!(p.requests(), before);
    // The other one goes on, and ends by itself, alone.
    let (third, _) = p.connect("third");
    assert_eq!(p.json(&token, "GET", "/api/ping", &Value::Null).status, 200);
    assert_eq!(p.json(&token, "DELETE", "/api/phone/me", &Value::Null).json(), json!({ "ok": true }));
    assert_eq!(p.json(&token, "GET", "/api/ping", &Value::Null).status, 401);
    let left: Vec<String> = p.status().devices.into_iter().map(|d| d.id).collect();
    assert_eq!(left, [third]);
    assert!(!left.contains(&other));
}

#[test]
fn after_a_stop_or_turning_off_nothing_is_done_and_the_answer_is_no_401() {
    let p = phones();
    let before = p.requests();
    let message = p.halfway(&p.message(), &long("late"));
    std::thread::sleep(Duration::from_millis(100));
    p.raw("GET", "/", &format!("{}Tailscale-Funnel-Request: ?1\r\n", heads("")), "");
    assert_eq!(message.finish().no(), (403, "stopped".into()));
    p.ready();
    // Off, before the connections are closed.
    let message = p.halfway(&p.message(), &long("late"));
    std::thread::sleep(Duration::from_millis(100));
    p.f.hub.phone.link().set_enabled(false).unwrap();
    assert_eq!(message.finish().no(), (403, "stopped".into()));
    assert_eq!(p.requests(), before);
}

/// Two of one `client_id` and `[끊기]` at once: it is done in a moment, neither is carried out,
/// and the id isn't remembered.
#[test]
fn a_disconnect_waits_for_no_client_id() {
    let p = phones();
    p.f.rt.lock().nodes.get_mut(&p.f.node).unwrap().status = Status::Running;
    let before = p.requests();
    let mut body = long("twice");
    body["client_id"] = json!("one-and-the-same");
    let both = [p.halfway(&p.message(), &body), p.halfway(&p.message(), &body)];
    std::thread::sleep(Duration::from_millis(100));
    let began = Instant::now();
    p.app("DELETE", &format!("/api/phone/device/{}", p.device), None);
    assert!(began.elapsed() < MOMENT, "{:?}", began.elapsed());
    std::thread::scope(|s| {
        for one in both.map(|one| s.spawn(|| one.finish().no())) {
            assert_eq!(one.join().unwrap(), (401, "disconnected".into()));
        }
    });
    assert_eq!(p.requests(), before);
    let (_, token) = p.connect("again");
    let [a, b] = [(); 2].map(|()| p.json(&token, "POST", &p.message(), &body));
    assert_eq!((a.status, &a.body), (200, &b.body));
    assert_eq!(p.requests(), before + 1);
}

/// Opening a graph can take long. `[끊기]` doesn't wait for it, and it goes on to its end.
#[cfg(unix)]
#[test]
fn a_disconnect_waits_for_no_graph_to_open() {
    use std::os::unix::ffi::OsStrExt as _;
    let p = phones();
    let path = p.f.hub.store.graph_path(&p.closed);
    let state = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    // A file that isn't read to its end before somebody writes it.
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    std::thread::scope(|s| {
        let open = s.spawn(|| p.ask("POST", &format!("/api/g/{}/open", p.closed), Value::Null));
        // This waits until the graph is being read.
        let mut slow = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        // Comes back at all: the graph isn't read to its end before the next lines.
        p.app("DELETE", &format!("/api/phone/device/{}", p.device), None);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, &state).unwrap();
        slow.write_all(&state).unwrap();
        drop(slow);
        assert_eq!(open.join().unwrap().no(), (401, "disconnected".into()));
    });
    assert!(p.f.hub.loaded(&p.closed).is_some(), "opened all the same");
}

/// The phone's messages go the same way as the app's: the same id is one request, and a stopping
/// backend takes none.
#[test]
fn a_message_is_sent_once_and_not_to_a_backend_that_stops() {
    let p = phones();
    p.f.rt.lock().nodes.get_mut(&p.f.node).unwrap().status = Status::Running;
    let before = p.requests();
    let body = json!({ "content": "hello", "client_id": "m1" });
    let sent = p.ask("POST", &p.message(), body.clone());
    assert_eq!(sent.status, 200, "{}", sent.body);
    assert_eq!(p.ask("POST", &p.message(), body).body, sent.body);
    assert_eq!(p.requests(), before + 1);
    let id = sent.json()["request_id"].as_u64().unwrap();
    assert_eq!(p.ask("POST", &p.graph(&format!("request/{id}/cancel")), json!({})).status, 200);
    let again = p.ask("POST", &p.graph(&format!("request/{id}/cancel")), json!({}));
    assert_eq!(again.no(), (409, "conflict".into()));
    assert!(again.json()["error"].as_str().unwrap().contains("대기 중인"), "{}", again.body);
    let empty = p.ask("POST", &p.message(), json!({ "content": " " }));
    assert_eq!((empty.status, empty.json()["error"].as_str()), (400, Some("메시지를 입력해 주세요")));
    p.f.hub.gate.close(Duration::ZERO);
    let late = p.ask("POST", &p.message(), json!({ "content": "late" }));
    assert_eq!(late.no(), (503, "stopping".into()));
    assert_eq!(p.requests(), before + 1);
}

// ───── 2a.10, 2a.11: the port ─────

/// The backend of before still has the port: the other port answers meanwhile, and then it is the
/// same one again. (That it goes to another after 15 s: `src/phone/timing.rs`.)
#[test]
fn a_port_that_is_held_a_while_is_waited_for() {
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let tailscale = Arc::<Tailscale>::default();
    let (f, others) = fixture_opened(0, |store| {
        let saved = json!({ "enabled": true, "port": port, "served_port": port });
        std::fs::write(store.root().join("phone.json"), saved.to_string()).unwrap();
        open_phones(store, &tailscale)
    });
    let p = Phones { f, others, tailscale, closed: String::new(), token: String::new(), device: String::new() };
    p.f.hub.phone.start(&p.f.hub);
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(p.app("GET", "/api/ping", None)["ok"], true);
    assert_eq!(p.status().link, Link::OpeningPort);
    assert_eq!(p.f.hub.phone.number(), None);
    drop(held);
    p.ready();
    assert_eq!(p.port(), port);
    // The end: closed at once, and it stays closed whatever the app asks.
    p.f.hub.phone.end();
    wait_until("closed", || TcpStream::connect(("127.0.0.1", port)).is_err());
    p.turn(false);
    p.turn(true);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(p.f.hub.phone.number(), None);
}

#[test]
fn sixteen_requests_at_once_and_the_other_port_answers_all_the_while() {
    let p = phones();
    let mut many: Vec<Halfway> = (0..16).map(|_| p.halfway(&p.message(), &long(""))).collect();
    // One of them may have come while a question of this had the last place.
    while p.ask("GET", "/api/ping", Value::Null).status != 503 {
        assert!(many.len() < 50, "never too many");
        many.push(p.halfway(&p.message(), &long("")));
    }
    assert_eq!(p.ask("GET", "/api/ping", Value::Null).no(), (503, "busy".into()));
    let page = p.raw("GET", "/", &heads(""), "");
    assert!(page.status == 503 && page.head.contains("text/html"), "{}", page.head);
    let began = Instant::now();
    assert_eq!(p.app("GET", "/api/ping", None)["ok"], true);
    assert!(began.elapsed() < MOMENT);
    drop(many);
    wait_until("free again", || p.ask("GET", "/api/ping", Value::Null).status == 200);
}

/// 2a.11 over the whole port, with shorter limits: connections that drip hold all the room, and then
/// sixteen answers that nobody reads all the places. Both end by themselves, and the other port
/// answers all the while.
#[test]
fn who_drips_or_never_reads_holds_the_port_up_for_a_while_only() {
    let p = off_phones();
    let short = Duration::from_secs(2);
    p.f.hub.phone.set_limits(tiny_http::Limits { head: short, write: short, ..crate::phone::limits() });
    p.turn(true);
    p.ready();
    let (_, token) = p.connect("x");
    // One that finds no room is only closed.
    let status = || {
        let mut wire = TcpStream::connect(("127.0.0.1", p.port())).ok()?;
        wire.set_read_timeout(Some(TEST_TIMEOUT)).ok()?;
        write!(wire, "GET /api/ping HTTP/1.1\r\n{}Connection: close\r\n\r\n", heads(&token)).ok()?;
        let mut answer = String::new();
        wire.read_to_string(&mut answer).ok();
        answer.split(' ').nth(1)?.parse::<u16>().ok()
    };
    let other_port = || {
        let began = Instant::now();
        assert_eq!(p.app("GET", "/api/ping", None)["ok"], true);
        assert!(began.elapsed() < MOMENT);
    };

    let mut dripping: Vec<TcpStream> = (0..64).map(|_| p.wire()).collect();
    for wire in &mut dripping {
        wire.write_all(b"G").ok();
    }
    wait_until("no room", || status().is_none());
    let since = Instant::now();
    while status() != Some(200) {
        other_port();
        for wire in &mut dripping {
            wire.write_all(b"E").ok();
        }
        assert!(since.elapsed() < TEST_TIMEOUT, "they still hold the room");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(dripping);

    // More than the computer keeps on the way.
    let text = "x".repeat(8 << 20);
    let line = crate::runtime::LogEntry { seq: 1, text, ..Default::default() };
    p.f.rt.lock().nodes.get_mut(&p.f.node).unwrap().log.push(line);
    let path = p.graph(&format!("node/{}/log", p.f.node));
    let mut unread = Vec::new();
    let began = Instant::now();
    while status() != Some(503) {
        assert!(began.elapsed() < TEST_TIMEOUT, "the places are never taken");
        for _ in 0..16 {
            let mut wire = p.wire();
            write!(wire, "GET {path} HTTP/1.1\r\n{}\r\n", heads(&token)).ok();
            unread.push(wire);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    other_port();
    wait_until("free again", || status() == Some(200));
    drop(unread);
}

/// Without a token nobody can take the sixteen places: not with a body that doesn't come, whether
/// it was refused or is waited for.
#[test]
fn who_has_no_token_takes_nobodys_place() {
    let p = phones();
    let refused = format!("POST /api/state HTTP/1.1\r\n{}Content-Length: 60000\r\n\r\nx", heads(""));
    let mut waiting = Vec::new();
    for path in ["/api/pair", "/api/phone/hello"] {
        waiting.push(format!("POST {path} HTTP/1.1\r\n{}Transfer-Encoding: chunked\r\n\r\n5\r\n", heads("")));
        let expects = format!("{}Expect: 100-continue\r\nContent-Length: 500\r\n\r\n", heads(""));
        waiting.push(format!("POST {path} HTTP/1.1\r\n{expects}"));
    }
    // Asked for with a body that doesn't come, and never read.
    let page = format!("GET / HTTP/1.1\r\n{}Content-Length: 60000\r\n\r\nx", heads(""));
    for slow in waiting.iter().chain([&refused, &page]) {
        let held: Vec<TcpStream> = (0..20)
            .map(|_| {
                let mut wire = p.wire();
                wire.write_all(slow.as_bytes()).unwrap();
                wire
            })
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        for _ in 0..5 {
            assert_eq!(p.ask("GET", "/api/ping", Value::Null).status, 200, "{slow}");
        }
        drop(held);
    }
}

// ───── 2a.16 ─────

#[test]
fn a_new_master_token_leaves_the_phones_connected() {
    let p = phones();
    let root = p.f.dir.clone();
    let first = crate::daemon::persistent_token(&root).unwrap();
    assert_eq!(first.len(), 64);
    assert_eq!(crate::daemon::persistent_token(&root).unwrap(), first, "it stays");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(root.join("daemon-token")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // The backend ends, the file is deleted, and it starts again.
    p.f.hub.phone.end();
    std::fs::remove_file(root.join("daemon-token")).unwrap();
    let hub = open_phones(crate::store::Store::in_dir(root.clone()), &p.tailscale);
    let second = crate::daemon::persistent_token(&root).unwrap();
    assert_ne!(second, first);
    let server = RemoteServer::start("127.0.0.1:0", Some(second.clone()), hub.clone()).unwrap();
    assert_eq!(test_client(server.port(), first).request_raw("GET", "/api/ping", None).unwrap().0, 401);
    assert_eq!(test_client(server.port(), second).request_raw("GET", "/api/ping", None).unwrap().0, 200);
    hub.phone.start(&hub);
    wait_until("the port", || hub.phone.number().is_some());
    p.tailscale.to.store(hub.phone.number().unwrap(), Ordering::Relaxed);
    wait_until("ready", || {
        hub.phone.link().refresh();
        hub.phone.link().check().is_ok()
    });
    let mut wire = TcpStream::connect(("127.0.0.1", hub.phone.number().unwrap())).unwrap();
    write!(wire, "GET /api/ping HTTP/1.1\r\n{}Connection: close\r\n\r\n", heads(&p.token)).unwrap();
    assert_eq!(read_reply(wire).status, 200);
    server.stop();
    hub.shutdown();
}

#[test]
fn turning_it_on_needs_the_file_and_the_words_are_told() {
    let p = off_phones();
    // A folder in its place: nothing can be written there.
    std::fs::remove_file(p.f.dir.join("phone.json")).unwrap();
    std::fs::create_dir(p.f.dir.join("phone.json")).unwrap();
    let call = |method: &str, path: &str, body: Value| {
        let e = client(&p.f).call(method, path, Some(&body)).unwrap_err().downcast::<RemoteApiError>().unwrap();
        (e.status, e.message)
    };
    let no = call("PUT", "/api/phone", json!({ "enabled": true }));
    assert!(no.0 == 500 && no.1.contains("켜지 못했어요"), "{no:?}");
    assert_eq!(p.f.hub.phone.number(), None);
    assert_eq!(call("PUT", "/api/phone", json!({ "enabled": "yes" })).0, 400);
    p.app("PUT", "/api/phone", Some(json!({})));
    assert!(!p.status().enabled, "saving again turns nothing on");
    let no = call("POST", "/api/phone/code", Value::Null);
    assert!(no.0 == 409 && no.1.contains("준비가 되지 않았어요"), "{no:?}");
    for (method, path) in [("DELETE", "/api/phone/devices"), ("GET", "/api/phone/code"), ("DELETE", "/api/phone/me")] {
        assert_eq!(call(method, path, Value::Null).0, 404, "{path}");
    }
}

/// `[다시 시도]` saves what couldn't be saved, and leaves on or off as it is.
#[test]
fn what_could_not_be_saved_is_saved_again() {
    let p = phones();
    let file = p.f.dir.join("phone.json");
    let again = || -> PhoneStatus { serde_json::from_value(p.app("PUT", "/api/phone", Some(json!({})))).unwrap() };
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    p.app("DELETE", &format!("/api/phone/device/{}", p.device), None);
    let off = p.turn(false);
    assert!(off.unsaved.is_some() && !off.enabled && off.devices.is_empty(), "{off:?}");
    assert_eq!(p.f.hub.phone.number(), None, "off all the same");
    assert!(again().unsaved.is_some(), "still no file");
    std::fs::remove_dir(&file).unwrap();
    let now = again();
    assert!(now.unsaved.is_none() && !now.enabled, "{now:?}");
    assert!(off.stamp.before(now.stamp));
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!((&saved["enabled"], &saved["devices"]), (&json!(false), &json!([])));
}
