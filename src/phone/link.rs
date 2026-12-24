//! The phone link as a whole: the devices, the code and the way in behind one lock, so that what
//! was just disconnected can't come back with a list written late (docs/mobile-spec.md 4.5).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;

use super::code::{self, Codes};
use super::public::{Seen, Stop};
use super::store::{self, Device, Loaded, Saved};
use super::tailscale::{self, Ours, Reading, Verdict, Way};
use super::timing::{self, PortStep};
use super::{Link, NewCode, PhoneDevice, PhoneStatus, Stamp, Unsaved};

/// The time by two clocks: the wall clock for what is kept in the file, and one that is never set
/// back for waiting.
#[derive(Clone, Copy)]
pub(super) struct Now {
    pub wall_ms: i64,
    pub steady: Instant,
}

/// Fills it with random bytes, or says it can't.
type Random = Box<dyn Fn(&mut [u8]) -> bool + Send + Sync>;

/// What comes from outside, for tests to replace.
pub(super) struct World {
    pub now: Box<dyn Fn() -> Now + Send + Sync>,
    pub random: Random,
    pub tailscale: tailscale::Run,
}

impl World {
    fn real() -> Self {
        Self {
            now: Box::new(|| Now { wall_ms: chrono::Utc::now().timestamp_millis(), steady: Instant::now() }),
            random: Box::new(|bytes| getrandom::fill(bytes).is_ok()),
            tailscale: Box::new(tailscale::run),
        }
    }
}

/// A new secret of 32 random bytes, as 64 hex digits. An error if the system gives none: nothing
/// weaker takes its place.
pub fn new_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(store::hex(&bytes))
}

/// Why there is no new code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeError {
    /// Ten devices are connected (409).
    Full,
    /// Off, or the way in isn't ready (409): the status says why.
    NotReady,
    /// No random numbers (500).
    Failed,
}

impl CodeError {
    pub fn text(self) -> &'static str {
        match self {
            Self::Full => "기기를 10개까지 연결할 수 있어요. 쓰지 않는 기기를 끊어 주세요",
            Self::NotReady => "아직 휴대폰을 연결할 준비가 되지 않았어요",
            Self::Failed => "코드를 만들지 못했어요. 다시 시도해 주세요",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairError {
    /// Wrong, too late, used, none there, or ten devices meanwhile: all the same to who asks (403).
    Refused,
    /// The device couldn't be saved, or no random numbers (500). The code is used up.
    Failed,
}

impl PairError {
    pub fn text(self) -> &'static str {
        match self {
            Self::Refused => "코드가 맞지 않거나 시간이 지났어요. PC에서 새 코드를 만들어 주세요",
            Self::Failed => "연결하지 못했어요. PC에서 새 코드를 만들어 다시 시도해 주세요",
        }
    }
}

/// `phone.json` couldn't be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotSaved;

/// A device just connected. The token is given this once, and no `Debug` shows it.
pub struct Paired {
    /// The device's number.
    pub device: String,
    pub name: String,
    pub token: String,
}

/// Why a request isn't carried out, whatever it asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Off, or it is or may be open to the internet (403). Never a 401: that would have the phone
    /// forget its token.
    Stopped,
    /// Just started or turned on, and the first look at Tailscale isn't over yet (503).
    Preparing,
    /// The device isn't connected any more (401).
    Disconnected,
}

impl Refusal {
    pub fn status(self) -> u16 {
        match self {
            Self::Stopped => 403,
            Self::Preparing => 503,
            Self::Disconnected => 401,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Stopped => "PC에서 휴대폰 연결을 멈췄어요. PC의 Wovi를 확인해 주세요",
            Self::Preparing => "PC의 Wovi가 준비하는 중이에요",
            Self::Disconnected => "이 기기의 연결이 끊겼어요. PC의 Wovi에서 새 코드를 만들어 다시 연결해 주세요",
        }
    }
}

/// Why [`PhoneLink::hello`] has no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelloError {
    /// The nonce isn't one (400): not a 401, which says that the device was disconnected.
    BadNonce,
    /// No such device (401).
    Unknown,
}

pub struct PhoneLink {
    path: PathBuf,
    world: World,
    /// One look at Tailscale at a time. Taken before `state`, and never while that is held: a slow
    /// command must not hold up a request, let alone `[끊기]`.
    reading: Mutex<()>,
    state: Mutex<State>,
}

struct State {
    saved: Saved,
    /// Of the last answer that says how things are.
    stamp: Stamp,
    /// The file has something else than `saved`: the next reading tries again.
    dirty: bool,
    unsaved: Option<Unsaved>,
    list_lost: bool,
    /// The unreadable file is still in its place, and has to go before anything is written there.
    original_there: bool,
    codes: Codes,
    /// The phone port, while it is open.
    open_port: Option<u16>,
    seen: Option<Reading>,
    stop: Stop,
    /// Turned off while the port was open, and not read since: the way can have been opened too late
    /// to be known.
    just_off: bool,
    /// The number of the next reading.
    next: u64,
    /// Readings before this one began before something that matters more, and don't count.
    oldest_ok: u64,
    applied: u64,
    read_at: Option<Instant>,
    read_now: bool,
    /// Tailscale couldn't be read since the start or since it was turned on: whether the way is
    /// public isn't known.
    never_read: bool,
    host_read_at: Option<Instant>,
}

impl PhoneLink {
    /// Reads `phone.json` in the store folder. Tailscale isn't asked yet: see [`Self::refresh`].
    pub fn open(root: &Path) -> Self {
        Self::with(root, World::real())
    }

    /// With a Tailscale that answers `status` and `serve` with this JSON; `None`: it isn't there.
    #[cfg(test)]
    pub fn with_tailscale(root: &Path, says: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        let run = move |args: &[&str]| match says(args[0]) {
            Some(json) => tailscale::Ran::Done { out: json.into_bytes(), cli: Default::default() },
            None => tailscale::Ran::Missing,
        };
        Self::with(root, World { tailscale: Box::new(run), ..World::real() })
    }

    pub(super) fn with(root: &Path, world: World) -> Self {
        let path = root.join(store::FILE);
        let (mut list_lost, mut original_there) = (false, false);
        let mut saved = match store::load(&path) {
            Loaded::Fresh => Saved::default(),
            Loaded::Read(saved) => *saved,
            Loaded::Unreadable(why) => {
                crate::daemon_log::line(&format!("{} 을 읽지 못해서 기기 없이 시작해요: {why}", store::FILE));
                list_lost = true;
                original_there = store::set_aside(&path).is_err();
                Saved::default()
            }
        };
        let before = saved.clone();
        let now = (world.now)().wall_ms;
        saved.mend_clock(now);
        let state = State {
            stamp: Stamp { boot: now.unsigned_abs(), at: 0 },
            dirty: saved != before,
            saved,
            unsaved: None,
            list_lost,
            original_there,
            codes: Codes::default(),
            open_port: None,
            seen: None,
            stop: Stop::starting(),
            just_off: false,
            next: 1,
            oldest_ok: 0,
            applied: 0,
            read_at: None,
            read_now: true,
            never_read: true,
            host_read_at: None,
        };
        Self { path, world, reading: Mutex::new(()), state: Mutex::new(state) }
    }

    /// Whatever panicked while it was held left the state whole: nothing in here panics halfway,
    /// and [`Self::while_connected`]'s caller can't reach it.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Now {
        (self.world.now)()
    }

    // ---- The switch and the port ----

    pub fn enabled(&self) -> bool {
        self.lock().saved.enabled
    }

    /// Turns the phone link on or off. The caller opens or closes the port.
    ///
    /// Off always happens, and [`PhoneStatus::unsaved`] says if it isn't in the file; the same call
    /// again writes it. On fails if it can't be saved, and stays off.
    pub fn set_enabled(&self, on: bool) -> Result<(), NotSaved> {
        let mut s = self.lock();
        if s.saved.enabled == on {
            let kept = if s.dirty { self.keep(&mut s) } else { Ok(()) };
            // On is only ever on once it is in the file.
            return if on { Ok(()) } else { kept };
        }
        let before = s.saved.clone();
        s.saved.enabled = on;
        if on {
            // The way may be gone by now, and the port another program's: then that isn't ours.
            // `public_stop` stays until a reading has judged it.
            if let Some(port) = s.saved.served_port.take() {
                s.saved.port = port;
            }
            s.saved.served_by_app = false;
            if !self.save(&mut s) {
                s.saved = before;
                return Err(NotSaved);
            }
            s.stop = Stop::turned_on();
            s.never_read = true;
            s.just_off = false;
        } else {
            // Without our port open, a way to it is as likely that of the program that has it.
            s.just_off = s.open_port.is_some();
        }
        s.codes.drop_code();
        s.open_port = None;
        s.seen = None;
        s.oldest_ok = s.next;
        s.read_now = true;
        if !on {
            let kept = self.keep(&mut s);
            if kept.is_err() {
                s.unsaved = Some(Unsaved::TurnedOff);
            }
            return kept;
        }
        Ok(())
    }

    /// Writes what is there once more, if the last time failed. Never turns anything on or off, so it
    /// can't undo what was pressed since.
    pub fn save_again(&self) -> Result<(), NotSaved> {
        let mut s = self.lock();
        if s.dirty { self.keep(&mut s) } else { Ok(()) }
    }

    /// Which port to try to open now, `waited` after the first try. `failed`: the port of the last
    /// try. Between tries of the same port the caller waits a little.
    pub fn port_step(&self, waited: Duration, failed: Option<u16>) -> PortStep {
        let s = self.lock();
        timing::port_step(s.saved.served_port, s.saved.port, waited, failed)
    }

    /// The phone port is open. `false`: the phone link was turned off meanwhile, so close it.
    /// Tailscale is to be read next ([`Self::wait_to_read`] says so).
    #[must_use]
    pub fn port_opened(&self, port: u16) -> bool {
        let mut s = self.lock();
        if !s.saved.enabled {
            return false;
        }
        let before = s.saved.clone();
        s.open_port = Some(port);
        s.saved.port = port;
        s.read_now = true;
        s.settle(false);
        if s.saved != before {
            self.keep(&mut s).ok();
        }
        true
    }

    // ---- Requests from phones ----

    /// Whether the phone port answers requests at all: asked first, before `Host` and the token.
    /// Never [`Refusal::Disconnected`].
    pub fn check(&self) -> Result<(), Refusal> {
        self.lock().check()
    }

    /// A request came with `Tailscale-Funnel-Request`: from the internet, so everything stops.
    pub fn funnel_request(&self) {
        let mut s = self.lock();
        if !s.saved.enabled {
            return;
        }
        // A reading under way may have looked before the way was made public.
        s.oldest_ok = s.next;
        s.stop.after(true, Seen::Public);
        // Only once, or anybody could have this PC write and read as often as they like.
        if !s.saved.public_stop {
            s.saved.public_stop = true;
            s.codes.drop_code();
            s.read_now = true;
            self.keep(&mut s).ok();
        }
    }

    /// Whether `Host` is the address phones open; 421 if not. For another one Tailscale is read
    /// first, once in 30 seconds, as this PC may have a new name: that can take ten seconds.
    pub fn host_allowed(&self, host: &str) -> bool {
        let now = self.now();
        {
            let mut s = self.lock();
            if s.host_known(host) {
                return true;
            }
            let recent = |at: Instant| now.steady.saturating_duration_since(at) < timing::HOST_READ_EVERY;
            if !s.saved.enabled || s.host_read_at.is_some_and(recent) {
                return false;
            }
            s.host_read_at = Some(now.steady);
        }
        self.refresh();
        self.lock().host_known(host)
    }

    /// The number of the device this token belongs to, and counts as its use. `None`: 401.
    ///
    /// It doesn't look at [`Self::check`]: a 401 has the phone forget its token, so what is
    /// only stopped must not get one.
    pub fn authorize(&self, token: &str) -> Option<String> {
        let hash = store::token_hash(token)?;
        let now = self.now().wall_ms;
        let mut s = self.lock();
        let mut found = None;
        for (i, d) in s.saved.devices.iter().enumerate() {
            // Every one is compared: the time says nothing about which it was.
            if crate::remote::ct_eq(&d.hash, &hash) {
                found = Some(i);
            }
        }
        let device = &mut s.saved.devices[found?];
        if !device.alive(now) {
            return None;
        }
        let write = device.used(now);
        let id = device.id.clone();
        if write {
            // Whether it worked or not, not again with the next request.
            device.written_ms = now;
        }
        // It came through the new address.
        if std::mem::take(&mut s.saved.address_changed) || write {
            self.keep(&mut s).ok();
        }
        Some(id)
    }

    /// Whether the device is still connected: asked again right before an answer is sent (401 if
    /// not). What was carried out before it all stopped is still answered.
    pub fn is_connected(&self, id: &str) -> bool {
        let now = self.now().wall_ms;
        self.lock().device(id, now).is_some()
    }

    /// Runs `f` if the device is still connected and requests are still answered, and keeps both so
    /// meanwhile: once [`Self::disconnect`] has returned no `f` of that device runs any more, and
    /// once [`Self::set_enabled`] has turned it all off, none at all.
    ///
    /// `f` runs with the device list locked, so it only does something short, like putting a
    /// message in the queue, and never calls this `PhoneLink`. Opening a graph takes long: check
    /// with [`Self::is_connected`], then open it without the lock. The order of locks is the one
    /// of a `client_id` (spec 3.4) first, then this; waiting for another request with the same
    /// `client_id` is done before this, never inside `f`.
    pub fn while_connected<T>(&self, id: &str, f: impl FnOnce() -> T) -> Result<T, Refusal> {
        let now = self.now().wall_ms;
        let s = self.lock();
        s.check()?;
        s.device(id, now).ok_or(Refusal::Disconnected)?;
        let done = f();
        drop(s);
        Ok(done)
    }

    /// Proves to a page that this is the server its token came from: `HMAC-SHA256` of
    /// `wovi-hello:<nonce>` in hex, with the 32 bytes of the SHA-256 of the token's 64 characters
    /// as the key. A nonce is 16 to 128 of `A-Z a-z 0-9 - _`. Asked without a token, so it doesn't
    /// count as a use.
    pub fn hello(&self, device: &str, nonce: &str) -> Result<String, HelloError> {
        let sound = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
        if !(16..=128).contains(&nonce.len()) || !nonce.bytes().all(sound) {
            return Err(HelloError::BadNonce);
        }
        let now = self.now().wall_ms;
        let key = self.lock().device(device, now).ok_or(HelloError::Unknown)?.hash;
        Ok(hmac_hex(&key, format!("wovi-hello:{nonce}").as_bytes()))
    }

    // ---- Connecting and disconnecting ----

    /// A new code, in place of the one before. Reads Tailscale first, so it can take ten seconds.
    pub fn new_code(&self) -> Result<NewCode, CodeError> {
        {
            let s = self.lock();
            if !s.saved.enabled {
                return Err(CodeError::NotReady);
            }
            if s.saved.full(self.now().wall_ms) {
                return Err(CodeError::Full);
            }
        }
        self.refresh();
        let mut random = [0; 5];
        let filled = (self.world.random)(&mut random);
        let now = self.now();
        let mut s = self.lock();
        if s.saved.full(now.wall_ms) {
            return Err(CodeError::Full);
        }
        let ready = s.check().is_ok() && s.verdict().link == Link::Ready;
        let Some(url) = s.saved.url.clone().filter(|_| ready) else { return Err(CodeError::NotReady) };
        if !filled {
            return Err(CodeError::Failed);
        }
        let code = s.codes.make(random, now);
        Ok(NewCode {
            stamp: s.next_stamp(),
            code: format!("{}-{}", &code[..4], &code[4..]),
            url: format!("{url}/#pair={code}"),
            expires_in_ms: code::LIFE.as_millis() as u64,
        })
    }

    /// The card was closed.
    pub fn cancel_code(&self) {
        self.lock().codes.drop_code();
    }

    /// Connects the phone that knows the code.
    pub fn pair(&self, code: &str, name: &str) -> Result<Paired, PairError> {
        let now = self.now();
        let mut s = self.lock();
        // Used up before anything else, whatever becomes of it.
        if !s.codes.take(code, now) || s.saved.full(now.wall_ms) {
            return Err(PairError::Refused);
        }
        let token: String = self.random_hex::<32>().ok_or(PairError::Failed)?;
        let hash = store::token_hash(&token).ok_or(PairError::Failed)?;
        let id = (0..8).find_map(|_| self.random_hex::<8>().filter(|id| s.saved.devices.iter().all(|d| d.id != *id)));
        let id = id.ok_or(PairError::Failed)?;
        let name = store::device_name(name);
        let before = s.saved.clone();
        s.saved.devices.retain(|d| d.alive(now.wall_ms));
        s.saved.devices.push(Device {
            id: id.clone(),
            name: name.clone(),
            created_ms: now.wall_ms,
            last_used_ms: now.wall_ms,
            hash,
            written_ms: now.wall_ms,
        });
        s.saved.address_changed = false;
        if !self.save(&mut s) {
            s.saved = before;
            return Err(PairError::Failed);
        }
        s.list_lost = false;
        Ok(Paired { device: id, name, token })
    }

    /// Disconnects a device, from the PC or by itself: it is gone when this returns, and no
    /// [`Self::while_connected`] of it is still running. An error means a restart would bring it
    /// back; the same call again writes the list again. One that isn't there is no error.
    pub fn disconnect(&self, id: &str) -> Result<(), NotSaved> {
        let mut s = self.lock();
        let count = s.saved.devices.len();
        s.saved.devices.retain(|d| d.id != id);
        if s.saved.devices.is_empty() {
            s.saved.address_changed = false;
        }
        if s.saved.devices.len() == count && !s.dirty {
            return Ok(());
        }
        let kept = self.keep(&mut s);
        if kept.is_err() {
            s.unsaved = Some(Unsaved::Disconnected);
        }
        kept
    }

    /// A number for something of a phone's that nobody can guess: 32 hex digits.
    pub fn new_number(&self) -> Option<String> {
        self.random_hex::<16>()
    }

    fn random_hex<const N: usize>(&self) -> Option<String> {
        let mut bytes = [0; N];
        (self.world.random)(&mut bytes).then(|| store::hex(&bytes))
    }

    // ---- Tailscale ----

    /// How long until Tailscale is to be read again; zero: now. `None`: not until something here
    /// changes. `card`: the app is showing the phone card.
    pub fn wait_to_read(&self, card: bool) -> Option<Duration> {
        let now = self.now().steady;
        let s = self.lock();
        let way_left = s.saved.served_port.is_some() || s.just_off;
        // Requests that wait for a reading are as good as stopped, and one that never worked says
        // nothing about a way that may be public.
        let link = if s.stop.holds() || s.never_read { Link::Public } else { s.link() };
        let every = timing::read_every(s.saved.enabled, way_left, link, card)?;
        match s.read_at {
            Some(at) if !s.read_now => Some(every.saturating_sub(now.saturating_duration_since(at))),
            _ => Some(Duration::ZERO),
        }
    }

    /// Reads Tailscale and acts on it. Takes up to ten seconds, and as long again if another
    /// reading is under way; nothing else waits for it.
    pub fn refresh(&self) {
        let asked = self.lock().next;
        let _one = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        let ticket = {
            let mut s = self.lock();
            if s.applied >= asked {
                return; // one that began after this was asked for is in already
            }
            s.begin()
        };
        let reading = tailscale::read(&self.world.tailscale);
        self.apply(ticket, reading);
    }

    fn apply(&self, ticket: u64, reading: Reading) {
        let now = self.now();
        let mut s = self.lock();
        s.read_at = Some(now.steady);
        if ticket < s.oldest_ok.max(s.applied) {
            return;
        }
        s.applied = ticket;
        s.seen = Some(reading);
        let before = s.saved.clone();
        s.saved.mend_clock(now.wall_ms);
        s.settle(true);
        if s.saved != before || s.dirty {
            self.keep(&mut s).ok();
        }
    }

    /// Everything the app's card shows.
    pub fn status(&self) -> PhoneStatus {
        let now = self.now();
        let mut s = self.lock();
        let stamp = s.next_stamp();
        let saved = &s.saved;
        let mut status = PhoneStatus {
            stamp,
            enabled: saved.enabled,
            link: s.link(),
            devices: saved.devices.iter().rev().filter(|d| d.alive(now.wall_ms)).map(shown).collect(),
            list_lost: s.list_lost,
            code: s.codes.state(now),
            unsaved: s.unsaved,
            ..Default::default()
        };
        let verdict = s.verdict();
        status.name = verdict.name;
        if !saved.enabled {
            status.close_command = verdict.way.map(|way| tailscale::close_command(verdict.cli, way.https_port));
            return status;
        }
        status.url = saved.url.clone();
        // Nobody has to connect again if all have expired.
        status.address_changed = saved.address_changed && !status.devices.is_empty();
        status.other_paths = verdict.other_paths;
        if verdict.public && !verdict.ours_to_close {
            status.look_command = Some(tailscale::look_command(verdict.cli));
        }
        status.command = match status.link {
            // It can be private already, and wait for the second reading that says so.
            Link::Public if verdict.public && verdict.ours_to_close => {
                let to = s.open_port;
                let way = verdict.way.zip(to).map(|(way, to)| Way { to, ..way });
                way.map(|way| tailscale::open_command(verdict.cli, way))
            }
            Link::Public | Link::OpeningPort => None,
            _ => verdict.command,
        };
        status.reason = verdict.reason.filter(|_| status.link == Link::Unknown).map(String::from);
        status
    }

    // ---- The file ----

    /// Writes the file. Everything in it is right then, whatever failed before.
    fn save(&self, s: &mut State) -> bool {
        let written = (|| -> anyhow::Result<()> {
            if s.original_there {
                store::set_aside(&self.path)?;
                s.original_there = false;
            }
            crate::store::write_atomic_private(&self.path, &serde_json::to_vec_pretty(&s.saved)?)
        })();
        if let Err(e) = written {
            if !s.dirty {
                crate::daemon_log::line(&format!("{} 을 저장하지 못했어요: {e:#}", store::FILE));
            }
            return false;
        }
        for d in &mut s.saved.devices {
            d.written_ms = d.last_used_ms;
        }
        s.dirty = false;
        s.unsaved = None;
        true
    }

    /// [`Self::save`] for what stays as it is even if it can't be written.
    fn keep(&self, s: &mut State) -> Result<(), NotSaved> {
        let saved = self.save(s);
        s.dirty = !saved;
        if saved { Ok(()) } else { Err(NotSaved) }
    }
}

fn shown(d: &Device) -> PhoneDevice {
    PhoneDevice { id: d.id.clone(), name: d.name.clone(), created_ms: d.created_ms, last_used_ms: d.last_used_ms }
}

fn hmac_hex(key: &[u8], message: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length will do");
    mac.update(message);
    store::hex(&mac.finalize().into_bytes())
}

impl State {
    fn next_stamp(&mut self) -> Stamp {
        self.stamp.at += 1;
        self.stamp
    }

    fn device(&self, id: &str, now_ms: i64) -> Option<&Device> {
        self.saved.devices.iter().find(|d| d.id == id && d.alive(now_ms))
    }

    fn check(&self) -> Result<(), Refusal> {
        if !self.saved.enabled || self.saved.public_stop {
            Err(Refusal::Stopped)
        } else if self.open_port.is_none() || self.stop.first_look() {
            Err(Refusal::Preparing)
        } else if self.stop.holds() {
            Err(Refusal::Stopped)
        } else {
            Ok(())
        }
    }

    fn host_known(&self, host: &str) -> bool {
        let Some(ours) = self.saved.url.as_deref().and_then(|url| url.strip_prefix("https://")) else { return false };
        // A browser leaves 443 out, others may not.
        let host = host.strip_suffix(":443").unwrap_or(host);
        self.saved.enabled && host.eq_ignore_ascii_case(ours)
    }

    /// The number of a reading that begins now.
    fn begin(&mut self) -> u64 {
        self.read_now = false;
        self.next += 1;
        self.next - 1
    }

    /// What the last reading means, with the ports as they are now.
    fn verdict(&self) -> Verdict {
        let Some(reading) = &self.seen else { return Verdict::default() };
        let port = (self.saved.enabled || self.just_off).then_some(self.saved.port);
        let ours =
            Ours { port: self.open_port, before: [self.saved.served_port, port], https_port: self.saved.https_port };
        tailscale::judge(reading, &ours)
    }

    fn link(&self) -> Link {
        if !self.saved.enabled {
            return Link::Checking;
        }
        // Turned off and on after a stop: not called public before it is judged.
        if self.saved.public_stop && !self.stop.awaits_verdict() {
            return Link::Public;
        }
        if self.open_port.is_none() {
            return Link::OpeningPort;
        }
        self.verdict().link
    }

    /// Takes over what the last reading says: whether to stop, and where the way is. `fresh`: it
    /// just came in; otherwise only our port changed, and it can't vouch for being private.
    fn settle(&mut self, fresh: bool) {
        let verdict = self.verdict();
        let saved = &mut self.saved;
        if saved.enabled && (fresh || verdict.public) {
            let seen = match (verdict.read, verdict.public) {
                (true, true) => Seen::Public,
                (true, false) => Seen::Private,
                (false, _) => Seen::Unread,
            };
            saved.public_stop = self.stop.after(saved.public_stop, seen);
            if saved.public_stop {
                self.codes.drop_code();
            }
        }
        if verdict.link == Link::Missing {
            self.just_off = false; // no way without it
        }
        if !verdict.read {
            return;
        }
        if fresh {
            self.never_read = false;
        }
        match verdict.way {
            // Seen to be gone: whatever leads to that port from now on is somebody else's.
            None => {
                saved.served_port = None;
                saved.served_by_app = false;
            }
            Some(way) if self.open_port == Some(way.to) => {
                saved.served_port = Some(way.to);
                saved.https_port = way.https_port;
                if saved.url != verdict.url {
                    saved.address_changed |= saved.url.is_some() && !saved.devices.is_empty();
                    saved.url = verdict.url;
                }
            }
            Some(way) if !saved.enabled => {
                saved.served_port = Some(way.to);
                saved.https_port = way.https_port;
            }
            // While the port is being opened, or moved: nothing new is known about it.
            Some(_) => {}
        }
        self.just_off = false;
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
