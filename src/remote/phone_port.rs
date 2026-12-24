//! The phones' port (docs/mobile-spec.md 4): a server of its own on 127.0.0.1, with nothing of the
//! other port in it. Only a connected device's token counts here, and only what
//! [`Asked::of`] names can be asked for. Tailscale Serve leads to it.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Condvar, MutexGuard, PoisonError, Weak};

use super::drawing::{self, Drawing, Drawings};
use super::server::{PHONE_CONSOLE, console_response, response};
use super::uploads::{MAX_CHUNK, Sending, Uploads};
use super::*;
use crate::daemon::Loaded;
use crate::phone::{HelloError, PairError, PhoneLink, PortStep, Refusal};

/// Requests handled at once; more get a 503.
const AT_ONCE: usize = 16;
/// The longest body, and the longest that is read of someone who has no token yet.
const MAX_BODY: u64 = 64 * 1024;
const MAX_PAIR_BODY: u64 = 1024;
/// Between two tries to open the port.
const TRY_AGAIN: Duration = Duration::from_millis(250);
/// The app's card asks every three seconds while it is on screen.
const CARD_SEEN: Duration = Duration::from_secs(10);
/// How long the two threads wait at most before they look again.
const LOOK_AGAIN: Duration = Duration::from_secs(60);

type Reply = tiny_http::Response<std::io::Cursor<Vec<u8>>>;

/// The phone link of a backend with its port: there also while it is off, when no port is open.
pub struct PhonePort {
    link: PhoneLink,
    pub(super) uploads: Uploads,
    pub(super) drawings: Drawings,
    /// Taken before anything `link` locks.
    port: Mutex<Port>,
    changed: Condvar,
    running: Arc<AtomicUsize>,
    /// Shorter ones, so that a test needn't wait a minute.
    #[cfg(test)]
    limits: std::sync::OnceLock<tiny_http::Limits>,
}

#[derive(Default)]
struct Port {
    server: Option<Arc<tiny_http::Server>>,
    /// The app shows the phone card, as far as is known.
    card_until: Option<Instant>,
    /// The backend is stopping: nothing is opened any more.
    ended: bool,
    /// Goes up when one of the two threads may have something to do.
    news: u64,
}

impl PhonePort {
    /// `store`: the folder of the backend's store.
    pub fn new(link: PhoneLink, store: &Path) -> Arc<Self> {
        Arc::new(Self {
            link,
            uploads: Uploads::new(store),
            drawings: Drawings::default(),
            port: Mutex::default(),
            changed: Condvar::new(),
            running: Arc::default(),
            #[cfg(test)]
            limits: Default::default(),
        })
    }

    fn limits(&self) -> tiny_http::Limits {
        #[cfg(test)]
        if let Some(limits) = self.limits.get() {
            return limits.clone();
        }
        crate::phone::limits()
    }

    /// Before the port is opened.
    #[cfg(test)]
    pub fn set_limits(&self, limits: tiny_http::Limits) {
        assert!(self.limits.set(limits).is_ok());
    }

    fn port(&self) -> MutexGuard<'_, Port> {
        self.port.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn news(&self) {
        self.port().news += 1;
        self.changed.notify_all();
    }

    /// Waits until there is news after `seen`, but no longer than `limit`. `None`: it is over.
    fn wait(&self, seen: u64, limit: Duration) -> Option<u64> {
        let port = self.port();
        let nothing = |p: &mut Port| !p.ended && p.news == seen;
        let (port, _) = self.changed.wait_timeout_while(port, limit, nothing).unwrap_or_else(PoisonError::into_inner);
        (!port.ended).then_some(port.news)
    }

    /// Opens the port whenever the phone link is on, and reads Tailscale when it is due, each on
    /// a thread of its own: neither holds up the start of the backend (spec 5.4).
    pub fn start(self: &Arc<Self>, hub: &Arc<Hub>) {
        let (me, weak) = (self.clone(), Arc::downgrade(hub));
        std::thread::spawn(move || me.keep_open(&weak));
        let (me, weak) = (self.clone(), Arc::downgrade(hub));
        std::thread::spawn(move || me.keep_reading(&weak));
    }

    fn keep_open(self: &Arc<Self>, hub: &Weak<Hub>) {
        // Also while the phone link is off; no port is open yet, so no phone waits for this.
        self.uploads.sweep();
        let (mut seen, mut tidied) = (0, Instant::now());
        // Since when, and the port that failed last.
        let mut tries: Option<(Instant, Option<u16>)> = None;
        while hub.strong_count() > 0 {
            if self.link.enabled() && self.port().server.is_none() {
                let (since, failed) = tries.get_or_insert_with(|| (Instant::now(), None));
                let port = match self.link.port_step(since.elapsed(), *failed) {
                    PortStep::Try(port) => port,
                    PortStep::Free => 0,
                };
                match tiny_http::Server::http_with_limits(("127.0.0.1", port), self.limits()) {
                    Ok(server) => {
                        self.opened(server, hub);
                        tries = None;
                    }
                    Err(_) => *failed = Some(port),
                }
            } else {
                tries = None;
            }
            let Some(news) = self.wait(seen, if tries.is_some() { TRY_AGAIN } else { LOOK_AGAIN }) else { return };
            seen = news;
            if tidied.elapsed() >= LOOK_AGAIN {
                tidied = Instant::now();
                self.tidy();
            }
        }
    }

    /// Deletes the uploads that nobody will send any more.
    pub(super) fn tidy(&self) {
        self.uploads.tidy(|device| self.link.is_connected(device));
    }

    fn opened(self: &Arc<Self>, server: tiny_http::Server, hub: &Weak<Hub>) {
        let server = Arc::new(server);
        let number = server.server_addr().to_ip().map_or(0, |addr| addr.port());
        let mut port = self.port();
        // Under the lock: whoever turns it off, or ends the backend, closes this one too.
        if port.ended || !self.link.port_opened(number) {
            drop(port);
            server.close();
            return;
        }
        port.server = Some(server.clone());
        drop(port);
        crate::daemon_log::line(&format!("휴대폰 포트를 열었어요: 127.0.0.1:{number}"));
        let (me, hub) = (self.clone(), hub.clone());
        std::thread::spawn(move || me.serve(&server, &hub));
        self.news();
    }

    /// Closes the port and every connection there is, and doesn't wait for the port to be free.
    fn close(&self) {
        let server = self.port().server.take();
        if let Some(server) = server {
            server.close();
        }
        self.news();
    }

    /// The backend is stopping. First of all, so that the next backend finds the port free, and
    /// before anything that takes time (spec 5.4).
    pub fn end(&self) {
        self.port().ended = true;
        self.close();
    }

    fn keep_reading(&self, hub: &Weak<Hub>) {
        let mut seen = 0;
        while hub.strong_count() > 0 {
            let card = self.port().card_until.is_some_and(|until| Instant::now() < until);
            let due = self.link.wait_to_read(card);
            if due == Some(Duration::ZERO) {
                self.link.refresh();
                if self.port().ended {
                    return;
                }
                continue;
            }
            let Some(news) = self.wait(seen, due.map_or(LOOK_AGAIN, |due| due.min(LOOK_AGAIN))) else { return };
            seen = news;
        }
    }

    // ───── what the app asks (spec 4.7) ─────

    /// `/api/phone…` on the other port, which takes the master token only.
    pub(super) fn app_api(
        &self,
        method: &tiny_http::Method,
        rest: &[&str],
        query: &[(String, String)],
        body: &Value,
    ) -> ApiResult {
        use tiny_http::Method::{Delete, Get, Post, Put};
        match (method, rest) {
            (Get, []) => {
                if query_get(query, "card") == Some("1") {
                    let now = Instant::now();
                    let before = self.port().card_until.replace(now + CARD_SEEN);
                    // It just came on screen: what was read for no card may be old.
                    if before.is_none_or(|until| until < now) {
                        self.news();
                    }
                }
                if query_get(query, "again") == Some("1") {
                    self.link.refresh();
                }
            }
            (Put, []) => match body.get("enabled") {
                // `다시 시도`: only saves once more what is so already.
                None => {
                    self.link.save_again().ok();
                }
                Some(Value::Bool(true)) => {
                    self.link
                        .set_enabled(true)
                        .map_err(|_| api_err(500, "휴대폰 연결을 켜지 못했어요. 설정을 저장하지 못했어요"))?;
                    self.news();
                }
                Some(Value::Bool(false)) => {
                    // If it couldn't be saved it is off all the same, and the status says so.
                    self.link.set_enabled(false).ok();
                    self.close();
                    self.uploads.clear();
                }
                Some(_) => return Err(api_err(400, "`enabled` must be true or false")),
            },
            (Post, ["code"]) => {
                let code = self.link.new_code().map_err(|e| {
                    let status = if e == crate::phone::CodeError::Failed { 500 } else { 409 };
                    api_err(status, e.text())
                })?;
                return serde_json::to_value(code).map_err(|e| api_err(500, e.to_string()));
            }
            (Delete, ["code"]) => self.link.cancel_code(),
            (Delete, ["device", id]) => self.disconnect(id),
            _ => return Err(api_err(404, "not found")),
        }
        serde_json::to_value(self.link.status()).map_err(|e| api_err(500, e.to_string()))
    }

    /// One that couldn't be saved is disconnected all the same, and the status says so.
    fn disconnect(&self, id: &str) {
        let known = self.link.is_connected(id);
        self.link.disconnect(id).ok();
        self.uploads.forget(id);
        if known {
            crate::daemon_log::line(&format!("휴대폰 연결을 끊었어요: {id}"));
        }
    }

    /// The port that is open now.
    #[cfg(test)]
    pub fn number(&self) -> Option<u16> {
        self.port().server.as_ref().and_then(|server| server.server_addr().to_ip()).map(|addr| addr.port())
    }

    #[cfg(test)]
    pub fn link(&self) -> &PhoneLink {
        &self.link
    }

    // ───── requests from phones ─────

    fn serve(self: &Arc<Self>, server: &tiny_http::Server, hub: &Weak<Hub>) {
        // `recv` fails once the server is closed.
        while let Ok(req) = server.recv() {
            let Some(hub) = hub.upgrade() else { return };
            let (me, turn) = (self.clone(), Turn::take(&self.running));
            std::thread::spawn(move || match turn {
                Some(turn) => me.handle(req, &hub, turn),
                None => {
                    let page = Fixed::of(req.method(), path_of(&req)) == Some(Fixed::Page);
                    req.reject(refusal(&No::BUSY, page)).ok();
                }
            });
        }
    }

    fn handle(&self, mut req: tiny_http::Request, hub: &Hub, turn: Turn) {
        let url = req.url().to_string();
        let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
        let (method, query) = (req.method().clone(), parse_query(query));
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let fixed = Fixed::of(&method, path);
        let page = fixed == Some(Fixed::Page);
        let mut turn = Some(turn);
        // Every refusal here comes before the body, or in place of it, and ends the connection.
        let admitted = self.admit(&req, &method, path, &segs).and_then(|(asked, device)| {
            if fixed.is_some() {
                return Ok((asked, device, Body::Json(Value::Null)));
            }
            // Whoever has no token and is slow with the body takes nobody's place meanwhile.
            if device.is_none() {
                turn = None;
            }
            let body = match (asked, &device) {
                (Asked::Chunk(_), Some(device)) => {
                    // Before the body: a phone's slow pieces don't take every place.
                    let sending = self.uploads.begin_chunk(device).ok_or(No::BUSY)?;
                    Body::Chunk(read_chunk(&mut req)?, sending)
                }
                (Asked::Drawing, Some(device)) => {
                    let place = self.drawings.begin(device).ok_or(No::BUSY)?;
                    Body::Drawing(read_json(&mut req, &asked)?, place)
                }
                _ => Body::Json(read_json(&mut req, &asked)?),
            };
            turn = turn.take().or_else(|| Turn::take(&self.running));
            if turn.is_none() { Err(No::BUSY) } else { Ok((asked, device, body)) }
        });
        let (asked, device, body) = match admitted {
            Ok(admitted) => admitted,
            Err(no) => {
                // What is left of the body is read away for up to ten seconds: not in a place that
                // others need.
                drop(turn);
                return drop(req.reject(refusal(&no, page)));
            }
        };
        if let Some(fixed) = fixed {
            // Anybody may have it, however slowly: it is there already, and needs no place.
            drop(turn);
            return drop(req.respond(fixed.reply()));
        }
        // Until the answer is sent: the backend saves and stops only after that.
        let change = if asked.changes() { hub.gate.enter() } else { None };
        let answer = if asked.changes() && change.is_none() {
            Err(No::new(503, "stopping", STOPPING))
        } else {
            self.answer(hub, &asked, device.as_deref(), &query, &body)
        };
        let answer = match &change {
            Some(change) if answer.is_ok() && !change.is_kept() => Err(No::new(503, "stopping", STOPPED_MEANWHILE)),
            _ => answer,
        };
        // Asked again as the last thing: nothing more goes to a phone that was disconnected.
        let answer = match &device {
            Some(id) if !matches!(asked, Asked::Me) && !self.link.is_connected(id) => {
                Err(No::from(Refusal::Disconnected))
            }
            _ => answer,
        };
        req.respond(match &answer {
            Ok(v) => json_reply(200, v),
            Err(no) => refusal(no, false),
        })
        .ok();
    }

    /// Everything before the body, in the order of spec 4.2: what is asked for, and by which
    /// device (`None`: it needs none).
    fn admit<'a>(
        &self,
        req: &tiny_http::Request,
        method: &tiny_http::Method,
        path: &str,
        segs: &[&'a str],
    ) -> Result<(Asked<'a>, Option<String>), No> {
        if values(req, "Tailscale-Funnel-Request").next().is_some() {
            self.link.funnel_request();
            self.news();
            return Err(Refusal::Stopped.into());
        }
        self.link.check()?;
        let mut hosts = values(req, "Host");
        let host = hosts.next().filter(|_| hosts.next().is_none());
        if !host.is_some_and(|host| self.link.host_allowed(host)) {
            return Err(No::new(421, "host", "이 주소로는 열 수 없어요. PC의 Wovi에 보이는 주소로 열어 주세요"));
        }
        if Fixed::of(method, path).is_some() {
            return Ok((Asked::Fixed, None));
        }
        let open = match (method, segs) {
            (tiny_http::Method::Post, ["api", "pair"]) => Some(Asked::Pair),
            (tiny_http::Method::Post, ["api", "phone", "hello"]) => Some(Asked::Hello),
            _ => None,
        };
        if let Some(asked) = open {
            return Ok((asked, None));
        }
        let device = bearer(req).and_then(|token| self.link.authorize(token));
        let device = device.ok_or(No::from(Refusal::Disconnected))?;
        let asked = Asked::of(method, segs).ok_or(No::new(403, "not_allowed", "휴대폰에서는 할 수 없어요"))?;
        Ok((asked, Some(device)))
    }

    fn answer(
        &self,
        hub: &Hub,
        asked: &Asked,
        device: Option<&str>,
        query: &[(String, String)],
        body: &Body,
    ) -> Result<Value, No> {
        let (body, chunk) = match body {
            Body::Json(body) | Body::Drawing(body, _) => (body, None),
            Body::Chunk(bytes, _) => (&Value::Null, Some(bytes)),
        };
        let text = |key: &str| body[key].as_str().unwrap_or_default();
        let device = match (asked, device) {
            (Asked::Pair, _) => return self.pair(text("code"), text("name")),
            (Asked::Hello, _) => {
                let proof = self.link.hello(text("device"), text("nonce")).map_err(|e| match e {
                    HelloError::BadNonce => No::unreadable(),
                    HelloError::Unknown => No::from(Refusal::Disconnected),
                })?;
                return Ok(json!({ "proof": proof }));
            }
            (_, Some(device)) => device,
            // `admit` lets nothing else through without one.
            (_, None) => return Err(Refusal::Disconnected.into()),
        };
        match *asked {
            Asked::Fixed | Asked::Pair | Asked::Hello => Err(No::missing()),
            Asked::Ping => Ok(json!({
                "ok": true,
                "started_ms": hub.started_ms,
                "build_id": crate::client::build_id(),
                "app_version": env!("CARGO_PKG_VERSION"),
                "access": "phone",
            })),
            Asked::Graphs => Ok(graphs(hub)),
            Asked::Inbox => {
                let inbox = serde_json::to_value(hub.inbox()).map_err(|e| No::failed(&e))?;
                Ok(json!({
                    "questions": each(&inbox["questions"], question),
                    "replies": replies(&inbox["replies"]),
                }))
            }
            Asked::Me => {
                self.disconnect(device);
                Ok(json!({ "ok": true }))
            }
            // Before it opens, and without the lock while it does: that can take long, and
            // `[끊기]` waits for nobody (spec 4.6).
            Asked::Open(graph) => {
                self.link.while_connected(device, || ())?;
                if hub.index().graph(graph).is_none() {
                    return Err(No::missing());
                }
                hub.graph(graph).map_err(|e| No::failed(&format!("{e:#}")))?;
                Ok(json!({ "ok": true }))
            }
            Asked::Brief(graph) => Ok(brief_of(&brief(hub, graph, query)?)),
            Asked::Map(graph) => Ok(map_of(&map(&loaded(hub, graph)?.rt.lock()))),
            Asked::Requests(graph) => {
                let page = requests_page(&loaded(hub, graph)?.rt, query)?;
                Ok(json!({ "requests": each(&page["requests"], card), "older": page["older"] }))
            }
            Asked::Request(graph, id) => {
                loaded(hub, graph)?;
                let whole = hub.request_text(graph, number(id)?).ok_or_else(No::missing)?;
                Ok(whole_request(&serde_json::to_value(whole).map_err(|e| No::failed(&e))?))
            }
            Asked::Flow(graph, id) => {
                let id = number(id)?;
                let flow = flow(&loaded(hub, graph)?.rt.lock(), id);
                Ok(flow_of(&flow.ok_or_else(No::missing)?))
            }
            Asked::Log(graph, node) => {
                let asked = LogQuery::parse(query)?.without_details();
                Ok(log(&node_log(&loaded(hub, graph)?.rt, number(node)?, &asked)?))
            }
            Asked::Drawing => Ok(drawing::flow(body)?),
            Asked::Do(graph, act) => self.change(&*loaded(hub, graph)?, device, act, body),
            Asked::NewUpload => self.uploads.create(
                device,
                body,
                || self.link.new_number(),
                |put| self.link.while_connected(device, put),
            ),
            Asked::Chunk(id) => {
                let at = query_get(query, "at").and_then(|at| at.parse().ok()).ok_or_else(No::unreadable)?;
                let bytes = chunk.ok_or_else(No::unreadable)?;
                self.uploads.chunk(device, id, at, bytes, || self.link.while_connected(device, || ()))
            }
            Asked::DropUpload(id) => {
                if self.uploads.delete(device, id) {
                    Ok(json!({ "ok": true }))
                } else {
                    Err(No::missing())
                }
            }
        }
    }

    /// Makes a change with the device checked right before, under the lock that a disconnect
    /// takes: once `[끊기]` has returned, nothing of that phone goes in. The `client_id` comes
    /// first, so nobody waits for another request while holding that lock.
    fn change(&self, graph: &Loaded, device: &str, act: Act, body: &Value) -> Result<Value, No> {
        // Not carried out, and a failure for `Once`, which then forgets the `client_id`.
        let refused = Cell::new(None);
        let refuse = |why: No| {
            let failure = api_err(why.status, "");
            refused.set(Some(why));
            Err(failure)
        };
        let checked = |change: &dyn Fn() -> ApiResult| {
            self.link.while_connected(device, change).unwrap_or_else(|why| refuse(why.into()))
        };
        let rt = &graph.rt;
        // The user's words in `key`, with what the phone uploaded for them (spec 4.8).
        let send = |node: u64, action: &str, key: &str, body: &Value| {
            let ids = attached(body)?;
            if ids.is_empty() {
                return checked(&|| node_action(rt, node, action, body));
            }
            let composed = (|| {
                self.link.while_connected(device, || ())?;
                let taken = self.uploads.take(device, ids)?;
                let text = taken.compose(body[key].as_str().unwrap_or_default())?;
                Ok((taken, text))
            })();
            // Given back when this is over, however it ends, and not before the device list is free.
            let (taken, text) = match composed {
                Ok(composed) => composed,
                Err(why) => return refuse(why),
            };
            let mut body = body.clone();
            body[key] = text.into();
            checked(&|| {
                if let Err(why) = taken.still_wanted() {
                    return refuse(why);
                }
                let done = node_action(rt, node, action, &body)?;
                taken.sent();
                Ok(done)
            })
        };
        let done = match act {
            Act::Message(node) => {
                let node = number(node)?;
                let path = format!("api/node/{node}/message");
                graph.once.run(&path, body, |body| send(node, "message", "content", body))
            }
            Act::Steer(node) => {
                let node = number(node)?;
                // The runtime would let the words join whatever it works on by now, and drop them
                // without a word if a waiting message is to join.
                let words = !body["text"].as_str().unwrap_or_default().is_empty() || !attached(body)?.is_empty();
                if body["working_on"].as_u64().is_none() || (words && !body["request"].is_null()) {
                    return Err(No::unreadable());
                }
                let path = format!("api/node/{node}/steer");
                graph.once.run(&path, body, |body| send(node, "steer", "text", body))
            }
            Act::Answer(id) => {
                let id = number(id)?;
                let path = format!("api/question/{id}/answer");
                graph.once.run(&path, body, |body| checked(&|| answer_question(rt, id, body)))
            }
            Act::Retry(id) => {
                let id = number(id)?;
                let path = format!("api/request/{id}/retry");
                graph.once.run(&path, body, |_| checked(&|| retry_request(rt, id)))
            }
            Act::Stop(node) => {
                let node = number(node)?;
                checked(&|| node_action(rt, node, "stop", &Value::Null))
            }
            Act::Cancel(id) => {
                let id = number(id)?;
                checked(&|| cancel_request(rt, id))
            }
            Act::StopAll => checked(&|| {
                rt.stop_all();
                Ok(json!({ "ok": true }))
            }),
            Act::Continue => checked(&|| {
                rt.continue_paused();
                Ok(json!({ "ok": true }))
            }),
        };
        let done = done.map_err(|e| refused.take().unwrap_or_else(|| No::from(e)))?;
        Ok(pick(&done, &["ok", "request_id", "queued", "answered", "question_id", "paused", "joined"]))
    }

    fn pair(&self, code: &str, name: &str) -> Result<Value, No> {
        let new = self.link.pair(code, name).map_err(|e| match e {
            PairError::Refused => No::new(403, "code", e.text()),
            PairError::Failed => No::new(500, "failed", e.text()),
        })?;
        crate::daemon_log::line(&format!("휴대폰을 연결했어요: {} ({})", new.name, new.device));
        Ok(json!({ "device": new.device, "name": new.name, "token": new.token }))
    }
}

/// One of the [`AT_ONCE`] places, given back when it is dropped.
struct Turn(Arc<AtomicUsize>);

impl Turn {
    fn take(running: &Arc<AtomicUsize>) -> Option<Self> {
        let turn = Self(running.clone());
        (running.fetch_add(1, Ordering::AcqRel) < AT_ONCE).then_some(turn)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// All that a phone can ask for (spec 4.4). Whatever isn't named here is a 403, a new route too.
#[derive(Clone, Copy)]
enum Asked<'a> {
    /// [`Fixed`], which needs no token.
    Fixed,
    Pair,
    Hello,
    Ping,
    Graphs,
    Inbox,
    Me,
    Open(&'a str),
    Brief(&'a str),
    Map(&'a str),
    Requests(&'a str),
    Request(&'a str, &'a str),
    Flow(&'a str, &'a str),
    Log(&'a str, &'a str),
    Do(&'a str, Act<'a>),
    Drawing,
    NewUpload,
    Chunk(&'a str),
    DropUpload(&'a str),
}

/// A change in a graph.
#[derive(Clone, Copy)]
enum Act<'a> {
    Message(&'a str),
    Steer(&'a str),
    Stop(&'a str),
    Answer(&'a str),
    Cancel(&'a str),
    Retry(&'a str),
    StopAll,
    Continue,
}

impl<'a> Asked<'a> {
    /// What a device's token opens, with the path in the pieces `route` goes by.
    fn of(method: &tiny_http::Method, segs: &[&'a str]) -> Option<Self> {
        use tiny_http::Method::{Delete, Get, Post, Put};
        Some(match (method, segs) {
            (Get, ["api", "ping"]) => Self::Ping,
            (Get, ["api", "graphs"]) => Self::Graphs,
            (Get, ["api", "inbox"]) => Self::Inbox,
            (Delete, ["api", "phone", "me"]) => Self::Me,
            (Post, ["api", "g", graph, "open"]) => Self::Open(graph),
            (Get, ["api", "g", graph, "brief"]) => Self::Brief(graph),
            (Get, ["api", "g", graph, "map"]) => Self::Map(graph),
            (Get, ["api", "g", graph, "requests"]) => Self::Requests(graph),
            (Get, ["api", "g", graph, "request", id]) => Self::Request(graph, id),
            (Get, ["api", "g", graph, "request", id, "flow"]) => Self::Flow(graph, id),
            (Get, ["api", "g", graph, "node", id, "log"]) => Self::Log(graph, id),
            (Post, ["api", "g", graph, "node", id, "message"]) => Self::Do(graph, Act::Message(id)),
            (Post, ["api", "g", graph, "node", id, "steer"]) => Self::Do(graph, Act::Steer(id)),
            (Post, ["api", "g", graph, "node", id, "stop"]) => Self::Do(graph, Act::Stop(id)),
            (Post, ["api", "g", graph, "question", id, "answer"]) => Self::Do(graph, Act::Answer(id)),
            (Post, ["api", "g", graph, "request", id, "cancel"]) => Self::Do(graph, Act::Cancel(id)),
            (Post, ["api", "g", graph, "request", id, "retry"]) => Self::Do(graph, Act::Retry(id)),
            (Post, ["api", "g", graph, "stop_all"]) => Self::Do(graph, Act::StopAll),
            (Post, ["api", "g", graph, "continue"]) => Self::Do(graph, Act::Continue),
            (Post, ["api", "drawing", "flow"]) => Self::Drawing,
            (Post, ["api", "uploads"]) => Self::NewUpload,
            (Put, ["api", "uploads", id]) => Self::Chunk(id),
            (Delete, ["api", "uploads", id]) => Self::DropUpload(id),
            _ => return None,
        })
    }

    /// Whether it changes what the backend saves: such a request passes the gate of the stop.
    /// Uploads don't: the next backend forgets them anyhow.
    fn changes(&self) -> bool {
        matches!(self, Self::Pair | Self::Me | Self::Open(_) | Self::Do(..))
    }
}

/// What came with a request.
enum Body<'a> {
    Json(Value),
    /// A piece of a file, and its place among those of its device.
    Chunk(Vec<u8>, #[expect(dead_code, reason = "held until the answer is there")] Sending<'a>),
    /// A flowchart, and its place among those of its device.
    Drawing(Value, #[expect(dead_code, reason = "held until the answer is there")] Drawing<'a>),
}

/// A refusal, for the person (`text`) and for the page (`code`).
pub(super) struct No {
    status: u16,
    code: &'static str,
    text: Cow<'static, str>,
    /// The uploads it is about ([`Uploads::take`]).
    uploads: Vec<String>,
}

impl No {
    const BUSY: Self = Self::new(503, "busy", "PC의 Wovi가 바빠요. 잠시 뒤에 다시 시도해 주세요");

    pub(super) const fn new(status: u16, code: &'static str, text: &'static str) -> Self {
        Self { status, code, text: Cow::Borrowed(text), uploads: Vec::new() }
    }

    pub(super) fn about(self, uploads: Vec<String>) -> Self {
        Self { uploads, ..self }
    }

    pub(super) fn missing() -> Self {
        Self::new(404, "missing", "찾을 수 없어요")
    }

    pub(super) fn unreadable() -> Self {
        Self::new(400, "unreadable", "요청을 읽지 못했어요")
    }

    /// What went wrong is for the log only: it can name folders of this PC.
    pub(super) fn failed(why: &dyn std::fmt::Display) -> Self {
        crate::daemon_log::line(&format!("휴대폰의 요청을 처리하지 못했어요: {why}"));
        Self::new(500, "failed", "백엔드에서 오류가 났어요")
    }
}

impl From<Refusal> for No {
    fn from(why: Refusal) -> Self {
        let code = match why {
            Refusal::Stopped => "stopped",
            Refusal::Preparing => "preparing",
            Refusal::Disconnected => "disconnected",
        };
        Self::new(why.status(), code, why.text())
    }
}

/// A refusal of what both ports do. Its words stay here if they are for the user, which is what
/// the Korean ones are; those for developers are English.
impl From<(u16, String)> for No {
    fn from((status, text): (u16, String)) -> Self {
        let for_user = text.chars().any(|c| ('가'..='힣').contains(&c));
        match status {
            404 => Self::missing(),
            400 | 409 | 422 if for_user => {
                let code = match status {
                    400 => "unreadable",
                    409 => "conflict",
                    _ => "not_drawn",
                };
                Self { status, code, text: text.into(), uploads: Vec::new() }
            }
            400 => Self::unreadable(),
            _ => Self::failed(&text),
        }
    }
}

/// What anybody gets who is let in, without a token: always the same, and nothing about this PC.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fixed {
    Page,
    /// What a browser needs to put the page on the home screen (spec 11.6).
    Home(&'static str, &'static [u8]),
}

impl Fixed {
    /// Letter by letter: `//`, `/index.html` or `/icon-192.png/` are none of them.
    fn of(method: &tiny_http::Method, path: &str) -> Option<Self> {
        const PNG: &str = "image/png";
        if *method != tiny_http::Method::Get {
            return None;
        }
        Some(match path {
            "/" => Self::Page,
            "/manifest.webmanifest" => {
                Self::Home("application/manifest+json", include_bytes!("console/home/manifest.webmanifest"))
            }
            "/icon-192.png" => Self::Home(PNG, include_bytes!("console/home/icon-192.png")),
            "/icon-512.png" => Self::Home(PNG, include_bytes!("console/home/icon-512.png")),
            "/apple-touch-icon.png" => Self::Home(PNG, include_bytes!("console/home/apple-touch-icon.png")),
            _ => return None,
        })
    }

    fn reply(self) -> Reply {
        match self {
            Self::Page => console_response(&PHONE_CONSOLE),
            Self::Home(kind, body) => response(200, body.to_vec(), Some(kind)),
        }
    }
}

fn path_of(req: &tiny_http::Request) -> &str {
    req.url().split('?').next().unwrap_or_default()
}

fn values<'a>(req: &'a tiny_http::Request, name: &'static str) -> impl Iterator<Item = &'a str> {
    req.headers().iter().filter(move |h| h.field.equiv(name)).map(|h| h.value.as_str().trim())
}

/// The body as JSON, within the limit of what is asked for. Anything but JSON is refused unread:
/// another site's page can send a form here, but not `application/json` (spec 4.3).
fn read_json(req: &mut tiny_http::Request, asked: &Asked) -> Result<Value, No> {
    let nobody = matches!(asked, Asked::Pair | Asked::Hello);
    let has_body = match req.body_length() {
        Some(length) => length > 0,
        None => values(req, "Transfer-Encoding").next().is_some(),
    };
    let is_json = values(req, "Content-Type").next().is_some_and(|kind| {
        kind.split(';').next().is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
    });
    if !is_json && (has_body || nobody) {
        return Err(No::new(415, "not_json", "요청을 읽지 못했어요"));
    }
    let max = if nobody { MAX_PAIR_BODY } else { MAX_BODY };
    let too_long = || No::new(413, "too_long", "글이 너무 길어요. 나눠서 보내 주세요");
    if req.body_length().is_some_and(|length| length as u64 > max) {
        return Err(too_long());
    }
    let body = read_all(req, max)?;
    if body.len() as u64 > max {
        return Err(too_long());
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&body).map_err(|_| No::unreadable())
}

/// The bytes of a piece of a file: all of them, or none.
fn read_chunk(req: &mut tiny_http::Request) -> Result<Vec<u8>, No> {
    let mut kinds = values(req, "Content-Type");
    if !kinds.next().is_some_and(|kind| kind.eq_ignore_ascii_case("application/octet-stream")) {
        return Err(No::new(415, "not_json", "요청을 읽지 못했어요"));
    }
    drop(kinds);
    let length = req.body_length().ok_or_else(No::unreadable)? as u64;
    if length > MAX_CHUNK {
        return Err(No::new(413, "too_long", "요청을 읽지 못했어요"));
    }
    let bytes = read_all(req, length)?;
    if bytes.len() as u64 == length { Ok(bytes) } else { Err(No::unreadable()) }
}

/// The body, and one byte more than `max` if it is longer.
fn read_all(req: &mut tiny_http::Request, max: u64) -> Result<Vec<u8>, No> {
    let mut body = Vec::new();
    match req.as_reader().take(max + 1).read_to_end(&mut body) {
        Ok(_) => Ok(body),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
            Err(No::new(408, "late", "요청을 읽지 못했어요"))
        }
        Err(_) => Err(No::unreadable()),
    }
}

/// The uploads that go with a message.
fn attached(body: &Value) -> Result<Vec<String>, (u16, String)> {
    let not_texts = || api_err(400, "`attachments` is a list of texts");
    match &body["attachments"] {
        Value::Null => Ok(Vec::new()),
        Value::Array(ids) => ids.iter().map(|id| id.as_str().map(str::to_string).ok_or_else(not_texts)).collect(),
        _ => Err(not_texts()),
    }
}

fn json_reply(status: u16, v: &Value) -> Reply {
    response(status, v.to_string().into_bytes(), Some("application/json; charset=utf-8"))
}

/// JSON, or for the page a page with nothing but the words. A 503 passes by itself, so that page
/// loads itself again (without a script).
fn refusal(no: &No, page: bool) -> Reply {
    if !page {
        let mut told = json!({ "error": no.text, "code": no.code });
        if !no.uploads.is_empty() {
            told["uploads"] = json!(no.uploads);
        }
        return json_reply(no.status, &told);
    }
    // The words are this file's and `Refusal`'s own: nothing in them needs escaping.
    let html = format!(
        "<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Wovi</title>\
         <p>{}</p></html>",
        no.text
    );
    let reply = response(no.status, html.into_bytes(), Some("text/html; charset=utf-8"))
        .with_header(header("Content-Security-Policy: default-src 'none'; frame-ancestors 'none'"));
    if no.status == 503 { reply.with_header(header("Refresh: 3")) } else { reply }
}

fn number(id: &str) -> Result<u64, No> {
    id.parse().map_err(|_| No::unreadable())
}

/// An open graph. One that isn't is never opened on the way: that can start its agents.
fn loaded(hub: &Hub, graph: &str) -> Result<Arc<Loaded>, No> {
    hub.loaded(graph).ok_or_else(|| match hub.index().graph(graph) {
        Some(_) => No::new(409, "graph_closed", "아직 열지 않은 그래프예요"),
        None => No::missing(),
    })
}

// ───── what a phone gets to see (spec 4.4) ─────
//
// Every field is named: one that is new in the backend's answers stays here until it is added.

/// These fields of `v`, as far as they are there.
fn pick(v: &Value, fields: &[&str]) -> Value {
    fields.iter().filter_map(|key| v.get(*key).map(|field| (key.to_string(), field.clone()))).collect()
}

fn each(list: &Value, of: impl Fn(&Value) -> Value) -> Value {
    list.as_array().into_iter().flatten().map(of).collect()
}

/// Puts `of` of the field in place of it, if it is there and isn't `null`.
fn within(v: &mut Value, from: &Value, key: &str, of: impl Fn(&Value) -> Value) {
    if let Some(field) = from.get(key) {
        v[key] = if field.is_null() { Value::Null } else { of(field) };
    }
}

fn graphs(hub: &Hub) -> Value {
    let list: Vec<Value> = hub.index().graphs.iter().map(|g| json!({ "id": g.id, "name": g.name })).collect();
    let status = hub.graphs_status();
    let counts = ["running", "questions", "errors", "retrying", "limited", "paused"];
    let status: serde_json::Map<String, Value> =
        status.as_object().into_iter().flatten().map(|(id, s)| (id.clone(), pick(s, &counts))).collect();
    json!({
        "index": { "graphs": list },
        "status": status,
        "inbox_rev": hub.inbox_rev(),
        "started_ms": hub.started_ms,
    })
}

fn question(q: &Value) -> Value {
    let fields = ["graph", "graph_name", "id", "node", "name", "created_ms", "blocking", "upstream_closed", "paused"];
    let mut out = pick(q, &fields);
    within(&mut out, q, "ask", ask);
    within(&mut out, q, "path", |path| pick(path, &["first_line", "agents"]));
    out
}

fn ask(ask: &Value) -> Value {
    let mut out = pick(ask, &["question", "context", "recommend", "default"]);
    within(&mut out, ask, "options", |options| each(options, |o| pick(o, &["label", "detail"])));
    out
}

/// The newest of each graph, with no more of an answer than its first line: also of a graph that
/// isn't open (phone-screens spec 2.5).
fn replies(list: &Value) -> Value {
    const OF_A_GRAPH: usize = 10;
    let fields = [
        "graph",
        "graph_name",
        "id",
        "node",
        "name",
        "kind",
        "finished_ms",
        "created_ms",
        "title",
        "first",
        "jobs",
        "agents",
        "who",
    ];
    let mut given: HashMap<&str, usize> = HashMap::new();
    let list = list.as_array().into_iter().flatten().filter(|r| {
        let of = given.entry(r["graph"].as_str().unwrap_or_default()).or_default();
        *of += 1;
        *of <= OF_A_GRAPH
    });
    list.map(|r| pick(r, &fields)).collect()
}

/// A request as the home screen and its flow show it (phone-screens spec 2.3).
fn job(j: &Value) -> Value {
    pick(j, &["id", "root", "up", "from", "to", "title", "ms", "state", "end", "done"])
}

fn flow_of(v: &Value) -> Value {
    let mut out = pick(v, &["id", "more"]);
    within(&mut out, v, "jobs", |jobs| each(jobs, job));
    out
}

fn brief_of(v: &Value) -> Value {
    let mut out = pick(
        v,
        &[
            "same",
            "tag",
            "open",
            "build",
            "started_ms",
            "name",
            "paused",
            "auto_resume",
            "total_turns",
            "max_total_turns",
            "questions",
            "inbox_rev",
            "map",
            "live",
            "talk",
            "more_jobs",
        ],
    );
    within(&mut out, v, "jobs", |jobs| each(jobs, job));
    let row = [
        "id",
        "name",
        "runtime_label",
        "status",
        "waiting_for_user",
        "archived",
        "queued",
        "failure_kind",
        "limited",
        "retry_at_ms",
        "retry_request",
        "turns",
        "does",
        "says",
        "asks",
        "last",
        "line_ms",
    ];
    within(&mut out, v, "nodes", |nodes| each(nodes, |n| pick(n, &row)));
    within(&mut out, v, "node", |n| {
        let mut chat = pick(
            n,
            &[
                "id",
                "log_next_seq",
                "running_from",
                "draft",
                "retry_request",
                "steer",
                "working_on",
                "working_for",
                "steering",
            ],
        );
        let usage = ["input_tokens", "output_tokens", "cost_usd", "has_usage", "has_cost"];
        within(&mut chat, n, "usage", |u| pick(u, &usage));
        for list in ["waiting", "questions"] {
            within(&mut chat, n, list, |items| each(items, |i| pick(i, &["id", "text"])));
        }
        chat
    });
    out
}

/// How the graph is laid out: nothing of an agent but its number, and of a group its name and
/// members (spec 11.2).
fn map_of(v: &Value) -> Value {
    let mut out = pick(v, &["rev", "edges", "places"]);
    within(&mut out, v, "groups", |groups| each(groups, |g| pick(g, &["id", "name", "members"])));
    out
}

/// A card of the timeline.
fn card(r: &Value) -> Value {
    pick(
        r,
        &[
            "id",
            "from_id",
            "from_name",
            "to",
            "to_name",
            "status",
            "created_at",
            "created_ms",
            "finished_ms",
            "joined_into",
            "title",
            "parent",
            "content",
            "content_cut",
            "reply",
            "reply_cut",
            "added",
            "added_from",
            "added_cut",
            "ask_user",
        ],
    )
}

fn whole_request(r: &Value) -> Value {
    let mut out = pick(r, &["id", "title", "content", "reply", "added"]);
    within(&mut out, r, "ask", ask);
    out
}

/// Never a line's `details`, which can hold an agent's instructions.
fn log(v: &Value) -> Value {
    let mut out = pick(v, &["node", "first_seq", "next_seq", "reset", "dropped_entries", "older", "running_from"]);
    let line = [
        "seq",
        "time",
        "ms",
        "kind",
        "text",
        "req_id",
        "peer",
        "tool_name",
        "call_id",
        "note",
        "folded_into",
        "fold_kind",
        "cut",
        "joined",
        "turn_id",
        "turn_req",
    ];
    within(&mut out, v, "entries", |entries| each(entries, |e| pick(e, &line)));
    out
}
