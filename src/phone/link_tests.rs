use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};

use serde_json::{Value, json};

use super::super::CodeState;
use super::tailscale::Ran;
use super::*;

const NAME: &str = "pc.tail1.ts.net";
const START_MS: i64 = 1_800_000_000_000;
const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

type FakeRun = Box<dyn FnMut(&[&str]) -> Ran + Send>;
type FakeRandom = Box<dyn FnMut(&mut [u8]) -> bool + Send>;

/// The world of a test: its clock only moves when told to.
struct Fake {
    now: Mutex<Now>,
    run: Mutex<FakeRun>,
    random: Mutex<FakeRandom>,
}

struct Rig {
    dir: PathBuf,
    fake: Arc<Fake>,
    link: Arc<PhoneLink>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn done(v: &Value) -> Ran {
    Ran::Done { out: v.to_string().into_bytes(), cli: Default::default() }
}

/// `/` on each HTTPS port, and where it leads.
fn ways(ways: &[(u16, u16)]) -> Value {
    let web = ways.iter().map(|(https, to)| {
        let to = json!({ "Proxy": format!("http://127.0.0.1:{to}") });
        (format!("{NAME}:{https}"), json!({ "Handlers": { "/": to } }))
    });
    json!({ "Web": web.collect::<serde_json::Map<_, _>>() })
}

fn public(https: u16, to: u16) -> Value {
    let mut serve = ways(&[(https, to)]);
    serve["AllowFunnel"] = json!({ format!("{NAME}:{https}"): true });
    serve
}

impl PhoneLink {
    fn accepting(&self) -> bool {
        self.check().is_ok()
    }
}

impl Rig {
    /// Nothing saved yet, and no Tailscale.
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wovi-phone-{}", new_token().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = Arc::new(Fake {
            now: Mutex::new(Now { wall_ms: START_MS, steady: Instant::now() }),
            run: Mutex::new(Box::new(|_| Ran::Missing)),
            random: Mutex::new(Box::new(|bytes| getrandom::fill(bytes).is_ok())),
        });
        let link = Self::start(&dir, &fake);
        Self { dir, fake, link }
    }

    /// On, with the port open and the way there.
    fn ready() -> Self {
        let rig = Self::new();
        rig.serve(ways(&[(443, 7879)]));
        rig.link.set_enabled(true).unwrap();
        assert!(rig.link.port_opened(7879));
        rig.link.refresh();
        assert_eq!(rig.link.status().link, Link::Ready);
        rig
    }

    fn start(dir: &Path, fake: &Arc<Fake>) -> Arc<PhoneLink> {
        let (clock, run, random) = (fake.clone(), fake.clone(), fake.clone());
        let world = World {
            now: Box::new(move || *clock.now.lock().unwrap()),
            random: Box::new(move |bytes| (random.random.lock().unwrap())(bytes)),
            tailscale: Box::new(move |args: &[&str]| (run.run.lock().unwrap())(args)),
        };
        Arc::new(PhoneLink::with(dir, world))
    }

    /// The backend ends and starts.
    fn restart(&mut self) {
        self.link = Self::start(&self.dir, &self.fake);
    }

    fn runs(&self, run: impl FnMut(&[&str]) -> Ran + Send + 'static) {
        *self.fake.run.lock().unwrap() = Box::new(run);
    }

    /// What Tailscale says from now on, running and with this Serve configuration.
    fn serve(&self, serve: Value) {
        self.serve_as(NAME, serve);
    }

    fn serve_as(&self, name: &str, serve: Value) {
        let status = json!({ "BackendState": "Running", "Self": { "DNSName": name }, "CertDomains": [name] });
        self.runs(move |args| done(if args[0] == "status" { &status } else { &serve }));
    }

    fn state(&self, state: &'static str) {
        self.runs(move |_| done(&json!({ "BackendState": state })));
    }

    fn read(&self) -> Link {
        self.link.refresh();
        self.link.status().link
    }

    fn pass(&self, time: Duration) {
        let mut now = self.fake.now.lock().unwrap();
        now.wall_ms += time.as_millis() as i64;
        now.steady += time;
    }

    fn set_wall(&self, ms: i64) {
        self.fake.now.lock().unwrap().wall_ms = ms;
    }

    fn connect(&self, name: &str) -> Paired {
        let code = self.link.new_code().unwrap();
        self.link.pair(&code.code, name).ok().unwrap()
    }

    fn file(&self) -> PathBuf {
        self.dir.join("phone.json")
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.file()).unwrap()).unwrap()
    }

    /// From here on nothing can be saved, not even by root: a folder is where the file was. Gives
    /// what the file had, for [`Self::mend`].
    fn break_saves(&self) -> Vec<u8> {
        let bytes = std::fs::read(self.file()).unwrap();
        std::fs::remove_file(self.file()).unwrap();
        std::fs::create_dir_all(self.file().join("x")).unwrap();
        bytes
    }

    fn mend(&self, bytes: &[u8]) {
        std::fs::remove_dir_all(self.file()).unwrap();
        std::fs::write(self.file(), bytes).unwrap();
    }
}

fn error<T>(r: Result<T, PairError>) -> PairError {
    r.err().unwrap()
}

// ---- Connecting ----

#[test]
fn a_phone_connects_with_the_code_and_comes_back_after_a_restart() {
    let mut rig = Rig::ready();
    let new = rig.link.new_code().unwrap();
    let letters = new.code.replace('-', "");
    assert_eq!((new.code.len(), new.code.find('-')), (9, Some(4)));
    assert_eq!(new.url, format!("https://{NAME}/#pair={letters}"));
    assert_eq!(new.expires_in_ms, 300_000);
    assert_eq!(rig.link.status().code, CodeState::Waiting);

    let paired = rig.link.pair(&new.code.to_lowercase(), " iPhone\u{202e} ·\n Safari ").ok().unwrap();
    assert_eq!(paired.name, "iPhone · Safari");
    assert_eq!((paired.device.len(), paired.token.len()), (16, 64));
    assert_eq!(rig.link.status().code, CodeState::None);
    assert_eq!(error(rig.link.pair(&new.code, "x")), PairError::Refused, "once");

    assert_eq!(rig.link.authorize(&paired.token), Some(paired.device.clone()));
    rig.restart();
    assert_eq!(rig.link.authorize(&paired.token), Some(paired.device.clone()));
    let longer = paired.token.clone() + "0";
    for wrong in ["", &paired.token[1..], &longer, &"0".repeat(64), &paired.device] {
        assert_eq!(rig.link.authorize(wrong), None);
    }

    assert!(rig.link.port_opened(7879));
    assert_eq!(rig.connect("").name, "휴대폰");
    assert_eq!(rig.connect(&"가".repeat(50)).name, "가".repeat(40));
    let names: Vec<_> = rig.link.status().devices.into_iter().map(|d| d.name).collect();
    assert_eq!(names, ["가".repeat(40), "휴대폰".into(), "iPhone · Safari".into()], "the newest first");
}

/// 2a.3: every refusal looks the same, and only one of two gets in.
#[test]
fn refusals_are_all_alike_and_two_at_once_are_one_device() {
    let rig = Rig::ready();
    let refused = |code: &str| assert_eq!(error(rig.link.pair(code, "x")), PairError::Refused);
    refused("K7QM-3XWD");
    let old = rig.link.new_code().unwrap().code;
    let new = rig.link.new_code().unwrap().code;
    refused(&old);
    rig.pass(Duration::from_secs(301));
    refused(&new);
    let cancelled = rig.link.new_code().unwrap().code;
    rig.link.cancel_code();
    refused(&cancelled);
    let guessed = rig.link.new_code().unwrap().code;
    (0..20).for_each(|_| refused("nonsense"));
    assert_eq!(rig.link.status().code, CodeState::TooManyTries);
    refused(&guessed);

    for _ in 0..20 {
        let code = rig.link.new_code().unwrap().code;
        let together = std::sync::Barrier::new(2);
        let connected = std::thread::scope(|scope| {
            let pair = || {
                together.wait();
                rig.link.pair(&code, "x").ok()
            };
            let both = [scope.spawn(pair), scope.spawn(pair)];
            both.into_iter().filter_map(|t| t.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(connected.len(), 1);
        assert_eq!(rig.link.status().devices.len(), 1);
        rig.link.disconnect(&connected[0].device).unwrap();
    }
}

/// 2a.4: where a secret could show.
#[test]
fn no_secret_is_in_the_file_the_status_or_a_message() {
    let rig = Rig::ready();
    let new = rig.link.new_code().unwrap();
    let letters = new.code.replace('-', "");
    let with_code = std::fs::read_to_string(rig.file()).unwrap() + &format!("{:?}{:?}", rig.link.status(), new);
    assert!(!with_code.contains(&letters) && !with_code.contains(&new.code));
    let paired = rig.link.pair(&new.code, "x").ok().unwrap();
    let text = std::fs::read_to_string(rig.file()).unwrap();
    assert!(!text.contains(&paired.token) && !text.contains(&letters));
    let hash = rig.saved()["devices"][0]["token_sha256"].as_str().unwrap().to_string();
    assert_eq!(hash, store::hex(&store::token_hash(&paired.token).unwrap()));
    let status = serde_json::to_string(&rig.link.status()).unwrap();
    assert!(!status.contains(&hash) && !status.contains(&paired.token));
    for e in [PairError::Refused.text(), PairError::Failed.text(), CodeError::NotReady.text(), CodeError::Full.text()] {
        assert!(!e.contains(&letters));
    }

    // What is said about a file that can't be read, where a parser quotes what it choked on.
    let spoiled = text.replace(&hash, &format!("{}Z", &hash[1..]));
    std::fs::write(rig.file(), spoiled).unwrap();
    let Loaded::Unreadable(why) = store::load(&rig.file()) else { panic!("read") };
    assert!(!why.contains(&hash[1..9]), "{why}");
}

#[cfg(unix)]
#[test]
fn the_file_is_private_whatever_it_was() {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let mut rig = Rig::ready();
    assert_eq!(mode(&rig.file()), 0o600);
    std::fs::write(rig.file(), "{").unwrap();
    std::fs::set_permissions(rig.file(), std::fs::Permissions::from_mode(0o644)).unwrap();
    rig.restart();
    assert_eq!(mode(&rig.dir.join("phone.json.bad")), 0o600);
    rig.link.set_enabled(true).unwrap();
    assert_eq!(mode(&rig.file()), 0o600);
}

#[test]
fn the_token_and_the_server_check_match_values_made_elsewhere() {
    // RFC 4231, test cases 1, 2 and 6 (a key longer than a block).
    let hi = hmac_hex(&[0x0b; 20], b"Hi There");
    assert_eq!(hi, "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
    let jefe = hmac_hex(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(jefe, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    let long = hmac_hex(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First");
    assert_eq!(long, "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");

    // From Python's hashlib and hmac.
    let token = "0123456789abcdef".repeat(4);
    let hash = "a8ae6e6ee929abea3afcfc5258c8ccd6f85273e0d4626d26c7279f3250f77c8e";
    let answer = "68ec5ba64a99a7d91762f71a533230783aae12c567fb59a59fbb3839f66c984f";
    let mut rig = Rig::ready();
    rig.connect("x");
    let mut file = rig.saved();
    file["devices"][0]["token_sha256"] = json!(hash);
    std::fs::write(rig.file(), file.to_string()).unwrap();
    rig.restart();
    let id = rig.link.authorize(&token).unwrap();
    assert_eq!(rig.link.hello(&id, "abcdefghijklmnop").as_deref(), Ok(answer));

    assert_ne!(rig.link.hello(&id, "abcdefghijklmnoq").as_deref(), Ok(answer));
    assert_eq!(rig.link.hello("0000000000000000", "abcdefghijklmnop"), Err(HelloError::Unknown));
    for nonce in ["", "abcdefghijklmno", &"a".repeat(129), "abcdefghijklmno ", "abcdefghijklmn한"] {
        assert_eq!(rig.link.hello(&id, nonce), Err(HelloError::BadNonce), "{nonce:?}");
    }
    // It isn't a use: anybody can ask.
    rig.pass(DAY * 30);
    assert_eq!(rig.link.hello(&id, "abcdefghijklmnop"), Err(HelloError::Unknown));
}

// ---- The list and the file ----

/// 2a.4: no devices and off, with the original kept.
#[test]
fn a_file_that_cannot_be_trusted_starts_over() {
    let mut rig = Rig::ready();
    rig.connect("a");
    rig.connect("b");
    let good = rig.saved();
    rig.restart();
    assert!(!rig.link.status().list_lost && rig.link.enabled());
    let with = |change: &dyn Fn(&mut Value)| {
        let mut file = good.clone();
        change(&mut file);
        file.to_string()
    };
    let hash = good["devices"][0]["token_sha256"].as_str().unwrap().to_string();
    let bad = [
        String::new(),
        "{".into(),
        "null".into(),
        "[]".into(),
        good.to_string()[..good.to_string().len() / 2].into(),
        with(&|f| f["devices"][0]["token_sha256"] = json!(hash[2..])),
        with(&|f| f["devices"][0]["token_sha256"] = json!(hash.clone() + "00")),
        with(&|f| f["devices"][0]["token_sha256"] = json!("x".repeat(64))),
        with(&|f| f["devices"][0]["token_sha256"] = json!("가".repeat(21) + "a")),
        with(&|f| f["devices"][0]["token_sha256"] = Value::Null),
        with(&|f| f["devices"][1]["id"] = f["devices"][0]["id"].clone()),
        with(&|f| f["devices"][0]["id"] = json!("../x")),
        with(&|f| drop(f["devices"][0].as_object_mut().unwrap().remove("last_used_ms"))),
        with(&|f| f["devices"] = json!({})),
        with(&|f| f["port"] = json!(0)),
        with(&|f| f["port"] = json!(70000)),
        with(&|f| f["https_port"] = json!(22)),
        with(&|f| f["public_stop"] = json!("no")),
        with(&|f| f["url"] = json!("https://pc.ts.net/#x")),
        with(&|f| f["url"] = json!("http://pc.ts.net")),
    ];
    for text in bad {
        std::fs::write(rig.file(), &text).unwrap();
        rig.restart();
        let status = rig.link.status();
        assert!(status.list_lost && !status.enabled && status.devices.is_empty(), "{text}");
        assert!(!rig.link.accepting());
        assert_eq!(std::fs::read_to_string(rig.dir.join("phone.json.bad")).unwrap(), text);
        assert!(!rig.file().exists());
    }
    // Connecting again is what the card asks for.
    rig.link.set_enabled(true).unwrap();
    assert!(rig.link.port_opened(7879));
    assert!(rig.link.status().list_lost);
    rig.connect("c");
    assert!(!rig.link.status().list_lost);

    let newer = with(&|f| {
        f["new"] = json!({ "x": 1 });
        f["devices"][0]["new"] = json!(true);
    });
    std::fs::write(rig.file(), newer).unwrap();
    rig.restart();
    assert_eq!(rig.link.status().devices.len(), 2, "what a newer version adds is no harm");
    std::fs::write(rig.file(), "{}").unwrap();
    rig.restart();
    assert_eq!((rig.link.status().list_lost, rig.link.enabled()), (false, false));
}

/// Not even reading it works, and it can't be moved out of the way at first.
#[test]
fn an_unreadable_original_is_never_written_over() {
    let mut rig = Rig::new();
    let bad = rig.dir.join("phone.json.bad");
    std::fs::create_dir_all(rig.file().join("inner")).unwrap();
    std::fs::create_dir_all(bad.join("x")).unwrap();
    rig.restart();
    assert!(rig.link.status().list_lost);
    assert_eq!(rig.link.set_enabled(true), Err(NotSaved));
    assert!(rig.file().join("inner").is_dir() && !rig.link.enabled());
    std::fs::remove_dir_all(&bad).unwrap();
    rig.link.set_enabled(true).unwrap();
    assert!(bad.join("inner").is_dir() && rig.file().is_file());

    let mut rig = Rig::new();
    std::fs::write(rig.file(), "broken").unwrap();
    std::fs::create_dir_all(rig.dir.join("phone.json.bad").join("x")).unwrap();
    rig.restart();
    assert_eq!(rig.link.set_enabled(true), Err(NotSaved));
    assert_eq!(std::fs::read_to_string(rig.file()).unwrap(), "broken");
}

/// 2a.5: thirty days without use.
#[test]
fn a_device_not_used_for_thirty_days_is_gone() {
    let mut rig = Rig::ready();
    let a = rig.connect("a");
    rig.pass(DAY * 29);
    assert!(rig.link.authorize(&a.token).is_some());
    rig.pass(DAY * 29);
    assert!(rig.link.authorize(&a.token).is_some(), "using it makes it last");
    assert!(rig.link.is_connected(&a.device));
    rig.pass(DAY * 30);
    assert_eq!(rig.link.while_connected(&a.device, || panic!("run")), Err(Refusal::Disconnected));
    assert!(!rig.link.is_connected(&a.device));
    assert_eq!(rig.link.authorize(&a.token), None);
    assert!(rig.link.status().devices.is_empty());
    rig.restart();
    assert_eq!(rig.link.authorize(&a.token), None);
}

#[test]
fn the_last_use_is_written_every_ten_minutes() {
    let rig = Rig::ready();
    let a = rig.connect("a");
    let written = || rig.saved()["devices"][0]["last_used_ms"].as_i64().unwrap() - START_MS;
    let shown = || rig.link.status().devices[0].last_used_ms - START_MS;
    rig.pass(MINUTE * 9);
    rig.link.authorize(&a.token).unwrap();
    assert_eq!((shown(), written()), (9 * 60_000, 0));
    rig.pass(MINUTE);
    rig.link.authorize(&a.token).unwrap();
    assert_eq!(written(), 10 * 60_000);
    rig.pass(MINUTE * 9);
    rig.link.authorize(&a.token).unwrap();
    assert_eq!(written(), 10 * 60_000);

    // It can't be written: the request goes on all the same, and a later reading writes it.
    let file = rig.break_saves();
    rig.pass(MINUTE * 10);
    assert!(rig.link.authorize(&a.token).is_some());
    assert_eq!(rig.link.status().unsaved, None);
    rig.mend(&file);
    rig.link.refresh();
    assert_eq!(written(), 29 * 60_000);
}

#[test]
fn a_wrong_clock_neither_keeps_a_device_forever_nor_ends_it() {
    let last_used = |rig: &Rig, ms: i64| {
        let mut file = rig.saved();
        file["devices"][0]["last_used_ms"] = json!(ms);
        std::fs::write(rig.file(), file.to_string()).unwrap();
    };
    // Used while the clock was far ahead: thirty days from when that is noticed, also over restarts.
    let mut rig = Rig::ready();
    let a = rig.connect("a");
    for future in [START_MS + 400 * DAY.as_millis() as i64, i64::MAX] {
        rig.set_wall(START_MS);
        last_used(&rig, future);
        rig.restart();
        assert!(rig.link.is_connected(&a.device));
        rig.link.refresh();
        rig.restart();
        rig.pass(DAY * 30);
        assert!(!rig.link.is_connected(&a.device), "{future}");
        assert_eq!(rig.link.authorize(&a.token), None);
    }
    last_used(&rig, i64::MIN);
    rig.restart();
    assert_eq!(rig.link.authorize(&a.token), None);

    // Set back while running.
    let mut rig = Rig::ready();
    let a = rig.connect("a");
    rig.set_wall(START_MS - 5 * DAY.as_millis() as i64);
    assert!(rig.link.authorize(&a.token).is_some());
    rig.set_wall(START_MS);
    assert!(rig.link.authorize(&a.token).is_some());

    // Started in 1970 until the network sets the clock.
    rig.set_wall(5_000);
    rig.restart();
    assert!(rig.link.authorize(&a.token).is_some());
    rig.link.refresh();
    rig.set_wall(START_MS + 1000);
    assert!(rig.link.is_connected(&a.device), "1970 was not written down as its last use");
    rig.restart();
    assert!(rig.link.authorize(&a.token).is_some());
}

/// 2a.5: ten devices, the expired ones not counted.
#[test]
fn ten_devices_are_all() {
    let rig = Rig::ready();
    let first = rig.connect("0");
    rig.pass(DAY * 20);
    (1..9).for_each(|i| drop(rig.connect(&i.to_string())));
    let late = rig.link.new_code().unwrap().code;
    // The tenth comes in while a code waits.
    let tenth = {
        let mut s = rig.link.lock();
        let mut d = s.saved.devices[0].clone();
        d.id = "00000000000000aa".into();
        s.saved.devices.push(d);
        s.saved.devices.len()
    };
    assert_eq!(tenth, 10);
    assert_eq!(error(rig.link.pair(&late, "x")), PairError::Refused);
    assert_eq!(rig.link.status().code, CodeState::None, "used up all the same");
    assert_eq!(rig.link.new_code().err(), Some(CodeError::Full));
    assert_eq!(rig.link.status().devices.len(), 10);

    rig.pass(DAY * 10);
    assert_eq!(rig.link.authorize(&first.token), None);
    rig.connect("new");
    let file = rig.saved();
    assert_eq!(file["devices"].as_array().unwrap().len(), 9, "the two that ran out are cleared away");
}

#[test]
fn without_random_numbers_nothing_is_made() {
    let rig = Rig::ready();
    let code = rig.link.new_code().unwrap().code;
    *rig.fake.random.lock().unwrap() = Box::new(|_| false);
    assert_eq!(rig.link.new_code().err(), Some(CodeError::Failed));
    assert_eq!(error(rig.link.pair(&code, "x")), PairError::Failed);
    assert!(rig.link.status().devices.is_empty());

    // The same number twice: another is taken.
    let n = Arc::new(AtomicU32::new(0));
    *rig.fake.random.lock().unwrap() = Box::new(move |bytes| {
        let n = n.fetch_add(1, Ordering::Relaxed);
        bytes.fill(if bytes.len() == 8 && n < 8 { 7 } else { n as u8 });
        true
    });
    let (a, b) = (rig.connect("a"), rig.connect("b"));
    assert_eq!(a.device, "0707070707070707");
    assert_ne!(a.device, b.device);
}

// ---- What can't be saved ----

#[test]
fn a_device_that_cannot_be_saved_is_not_connected() {
    let mut rig = Rig::ready();
    let code = rig.link.new_code().unwrap().code;
    let file = rig.break_saves();
    assert_eq!(error(rig.link.pair(&code, "x")), PairError::Failed);
    let status = rig.link.status();
    assert!(status.devices.is_empty() && status.unsaved.is_none());
    assert_eq!(status.code, CodeState::None);
    rig.mend(&file);
    rig.restart();
    assert!(rig.link.status().devices.is_empty());
}

/// 2a.5: gone from memory, said to be unsaved, and written by the same call or any other save.
#[test]
fn disconnecting_holds_even_if_it_cannot_be_saved() {
    let mut rig = Rig::ready();
    let (a, b) = (rig.connect("a"), rig.connect("b"));
    let file = rig.break_saves();
    assert_eq!(rig.link.disconnect(&a.device), Err(NotSaved));
    assert_eq!(rig.link.authorize(&a.token), None);
    assert!(rig.link.authorize(&b.token).is_some(), "only that one");
    assert_eq!(rig.link.status().unsaved, Some(Unsaved::Disconnected));
    assert_eq!(rig.link.disconnect(&a.device), Err(NotSaved), "again, and still not");
    assert_eq!(rig.link.status().unsaved, Some(Unsaved::Disconnected));
    rig.mend(&file);
    assert_eq!(rig.link.disconnect(&a.device), Ok(()));
    assert_eq!(rig.link.status().unsaved, None);
    rig.restart();
    assert_eq!(rig.link.authorize(&a.token), None);
    assert!(rig.link.authorize(&b.token).is_some());

    // Any other save will do.
    let file = rig.break_saves();
    rig.link.disconnect(&b.device).unwrap_err();
    rig.mend(&file);
    rig.link.refresh();
    assert_eq!(rig.link.status().unsaved, None);
    rig.restart();
    assert_eq!(rig.link.authorize(&b.token), None);
    assert_eq!(rig.link.disconnect("nobody"), Ok(()));
}

#[test]
fn turning_off_holds_even_if_it_cannot_be_saved_and_turning_on_does_not() {
    let mut rig = Rig::ready();
    let a = rig.connect("a");
    let code = rig.link.new_code().unwrap().code;
    let file = rig.break_saves();
    assert_eq!(rig.link.set_enabled(false), Err(NotSaved));
    let status = rig.link.status();
    assert_eq!((status.enabled, status.unsaved), (false, Some(Unsaved::TurnedOff)));
    assert!(!rig.link.accepting());
    assert_eq!(error(rig.link.pair(&code, "x")), PairError::Refused, "the code goes too");
    assert_eq!(rig.link.set_enabled(true), Err(NotSaved));
    let status = rig.link.status();
    assert_eq!((status.enabled, status.unsaved), (false, Some(Unsaved::TurnedOff)));
    assert_eq!(rig.link.save_again(), Err(NotSaved));
    rig.mend(&file);
    assert_eq!(rig.link.save_again(), Ok(()));
    assert_eq!(rig.link.status().unsaved, None);
    assert!(!rig.link.enabled(), "saving never turns it on");
    rig.restart();
    assert!(!rig.link.enabled());
    assert!(rig.link.is_connected(&a.device), "the list stays");
}

/// The card can tell which answer is newer, and an old one from a new code.
#[test]
fn answers_are_numbered_in_the_order_they_were_true() {
    let mut rig = Rig::ready();
    let (a, code, b) = (rig.link.status(), rig.link.new_code().unwrap(), rig.link.status());
    assert!(a.stamp.before(code.stamp) && code.stamp.before(b.stamp) && !b.stamp.before(a.stamp));
    rig.pass(Duration::from_millis(1));
    rig.restart();
    assert!(!rig.link.status().stamp.before(b.stamp), "another start isn't older");
}

// ---- Disconnecting while something runs ----

/// 2a.5: what is running ends first, and nothing runs once it has returned.
#[test]
fn nothing_of_a_device_runs_once_disconnecting_has_returned() {
    let rig = Rig::ready();
    let a = rig.connect("a");
    let (in_f, f_began) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let (link, id) = (rig.link.clone(), a.device.clone());
    let request = std::thread::spawn(move || {
        link.while_connected(&id, || {
            in_f.send(()).unwrap();
            wait.recv().unwrap();
        })
    });
    f_began.recv().unwrap();
    let (link, id) = (rig.link.clone(), a.device.clone());
    let (returned, has_returned) = mpsc::channel();
    let disconnect = std::thread::spawn(move || {
        link.disconnect(&id).unwrap();
        returned.send(()).unwrap();
    });
    let early = has_returned.recv_timeout(Duration::from_millis(100));
    assert!(early.is_err(), "it waits for what is running");
    go_on.send(()).unwrap();
    assert_eq!(request.join().unwrap(), Ok(()));
    disconnect.join().unwrap();
    assert_eq!(rig.link.while_connected(&a.device, || panic!("run")), Err(Refusal::Disconnected));
    assert!(!rig.link.is_connected(&a.device));
}

/// 2a.5: a phone that was lost can be stopped with [끄기] too. Stopped isn't disconnected: a 401
/// would have it forget its token.
#[test]
fn nothing_runs_once_it_was_turned_off_or_stopped() {
    let rig = Rig::ready();
    let a = rig.connect("a");
    assert_eq!(rig.link.authorize(&a.token), Some(a.device.clone()), "the request got this far");
    let run = || rig.link.while_connected(&a.device, || panic!("run"));
    rig.link.funnel_request();
    assert_eq!(run(), Err(Refusal::Stopped));
    rig.link.set_enabled(false).unwrap();
    assert_eq!(run(), Err(Refusal::Stopped));
    assert!(rig.link.is_connected(&a.device), "what ran before is still answered");

    rig.link.set_enabled(true).unwrap();
    assert!(rig.link.port_opened(7879));
    assert_eq!(run(), Err(Refusal::Stopped), "public before it was turned off");
    rig.read();
    assert_eq!(rig.link.while_connected(&a.device, || 5), Ok(5));
    rig.link.set_enabled(false).unwrap();
    rig.link.set_enabled(true).unwrap();
    assert!(rig.link.port_opened(7879));
    assert_eq!(run(), Err(Refusal::Preparing));
    rig.link.disconnect(&a.device).unwrap();
    rig.read();
    assert_eq!(run(), Err(Refusal::Disconnected));
}

/// Like [끊기], [끄기] waits for what is running and lets nothing in after it.
#[test]
fn turning_off_waits_for_what_is_running() {
    let rig = Rig::ready();
    let a = rig.connect("a");
    let (in_f, f_began) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let (link, id) = (rig.link.clone(), a.device.clone());
    let request = std::thread::spawn(move || {
        link.while_connected(&id, || {
            in_f.send(()).unwrap();
            wait.recv().unwrap();
        })
    });
    f_began.recv().unwrap();
    let link = rig.link.clone();
    let (returned, has_returned) = mpsc::channel();
    let off = std::thread::spawn(move || {
        link.set_enabled(false).unwrap();
        returned.send(()).unwrap();
    });
    assert!(has_returned.recv_timeout(Duration::from_millis(100)).is_err());
    go_on.send(()).unwrap();
    assert_eq!(request.join().unwrap(), Ok(()));
    off.join().unwrap();
    assert_eq!(rig.link.while_connected(&a.device, || panic!("run")), Err(Refusal::Stopped));
}

#[test]
fn a_panic_in_a_request_leaves_the_link_working() {
    let rig = Rig::ready();
    let a = rig.connect("a");
    let link = rig.link.clone();
    let id = a.device.clone();
    let panicked = std::thread::spawn(move || link.while_connected(&id, || panic!("on purpose"))).join();
    assert!(panicked.is_err());
    assert_eq!(rig.link.while_connected(&a.device, || 5), Ok(5));
    rig.link.disconnect(&a.device).unwrap();
    assert_eq!(rig.link.authorize(&a.token), None);
}

/// 2a.5: "last used" being written by many requests at once can't bring a device back.
#[test]
fn a_disconnected_device_is_not_written_back() {
    let mut rig = Rig::ready();
    for _ in 0..15 {
        let (a, b) = (rig.connect("a"), rig.connect("b"));
        let together = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for token in [&a.token, &b.token] {
                scope.spawn(|| {
                    together.wait();
                    for _ in 0..5 {
                        rig.pass(MINUTE * 11);
                        rig.link.authorize(token);
                    }
                });
            }
            together.wait();
            rig.link.disconnect(&a.device).unwrap();
        });
        rig.restart();
        assert_eq!(rig.link.authorize(&a.token), None);
        assert!(rig.link.authorize(&b.token).is_some());
        assert!(rig.link.port_opened(7879));
        rig.link.disconnect(&b.device).unwrap();
    }
}

/// A slow `tailscale` holds up nothing but who waits for it.
#[test]
fn a_slow_reading_holds_up_no_request() {
    let rig = Rig::ready();
    let a = rig.connect("a");
    let (began, has_begun) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    rig.runs(move |_| {
        began.send(()).unwrap();
        wait.recv().ok();
        Ran::Missing
    });
    let link = rig.link.clone();
    let reading = std::thread::spawn(move || link.refresh());
    has_begun.recv().unwrap();
    let link = rig.link.clone();
    let (finished, all_done) = mpsc::channel();
    std::thread::spawn(move || {
        link.authorize(&a.token).unwrap();
        link.while_connected(&a.device, || ()).unwrap();
        link.status();
        link.funnel_request();
        link.disconnect(&a.device).unwrap();
        link.set_enabled(false).unwrap();
        finished.send(()).unwrap();
    });
    all_done.recv_timeout(Duration::from_secs(10)).expect("they don't wait for Tailscale");
    drop(go_on);
    reading.join().unwrap();
}

// ---- The way in ----

#[test]
fn a_code_is_only_made_while_the_way_is_ready() {
    let rig = Rig::new();
    assert_eq!(rig.link.new_code().err(), Some(CodeError::NotReady), "off");
    rig.serve(ways(&[(443, 7879)]));
    rig.link.set_enabled(true).unwrap();
    assert_eq!(rig.link.new_code().err(), Some(CodeError::NotReady), "no port yet");
    assert!(rig.link.port_opened(7879));
    // Looked at right before: what it was last time doesn't count.
    rig.state("Stopped");
    assert_eq!(rig.link.new_code().err(), Some(CodeError::NotReady));
    rig.serve(ways(&[(443, 7879)]));
    rig.link.new_code().unwrap();
    rig.serve(json!({}));
    assert_eq!(rig.link.new_code().err(), Some(CodeError::NotReady));
    rig.serve(public(443, 7879));
    assert_eq!(rig.link.new_code().err(), Some(CodeError::NotReady));
}

/// 2a.10: pushed to another port, the way of before is `PortMoved`; the next start goes back.
#[test]
fn a_moved_port_is_told_and_comes_back_with_the_next_start() {
    let mut rig = Rig::ready();
    assert_eq!(rig.saved()["served_port"], 7879);
    rig.restart();
    let ms = Duration::from_millis;
    assert_eq!(rig.link.port_step(ms(0), None), PortStep::Try(7879));
    assert_eq!(rig.link.port_step(ms(14_000), Some(7879)), PortStep::Try(7879));
    assert_eq!(rig.link.port_step(ms(15_000), Some(7879)), PortStep::Free);
    assert_eq!(rig.link.status().link, Link::OpeningPort);
    assert!(rig.link.port_opened(50001));
    assert_eq!(rig.read(), Link::PortMoved);
    let command = "tailscale serve --bg --https=443 http://127.0.0.1:50001";
    assert_eq!(rig.link.status().command.as_deref(), Some(command));
    assert_eq!((rig.saved()["port"].clone(), rig.saved()["served_port"].clone()), (json!(50001), json!(7879)));

    rig.state("Stopped");
    rig.read();
    rig.runs(|_| Ran::Unusable("x"));
    rig.read();
    assert_eq!(rig.saved()["served_port"], 7879, "not read: not forgotten");

    // Free again at the next start.
    rig.serve(ways(&[(443, 7879)]));
    rig.restart();
    assert_eq!(rig.link.port_step(ms(0), None), PortStep::Try(7879));
    assert!(rig.link.port_opened(7879));
    assert_eq!(rig.read(), Link::Ready);

    // Or the user runs the command.
    rig.restart();
    assert!(rig.link.port_opened(50001));
    rig.serve(ways(&[(443, 50001)]));
    assert_eq!(rig.read(), Link::Ready);
    assert_eq!(rig.saved()["served_port"], 50001);
}

/// 2a.10: closed, then another app's on the very port we had.
#[test]
fn a_way_that_was_closed_is_not_ours_when_it_comes_back() {
    let rig = Rig::ready();
    rig.link.set_enabled(false).unwrap();
    rig.link.refresh();
    let status = rig.link.status();
    assert_eq!(status.close_command.as_deref(), Some("tailscale serve --https=443 --set-path=/ off"));
    assert_eq!(status.command, None);
    rig.serve(json!({}));
    rig.link.refresh();
    assert_eq!(rig.link.status().close_command, None);
    assert_eq!(rig.saved()["served_port"], Value::Null);
    assert_eq!(rig.link.wait_to_read(true), None);

    rig.serve(ways(&[(443, 7879)]));
    rig.link.refresh();
    assert_eq!(rig.link.status().close_command, None, "somebody else's");
    rig.link.set_enabled(true).unwrap();
    assert_eq!(rig.link.port_step(Duration::ZERO, None), PortStep::Try(7879));
    rig.link.refresh(); // while the port is being tried
    assert_eq!(rig.link.port_step(Duration::from_secs(15), Some(7879)), PortStep::Free);
    assert!(rig.link.port_opened(50001));
    assert_eq!(rig.read(), Link::NoRoute);
    let command = "tailscale serve --bg --https=8443 http://127.0.0.1:50001";
    assert_eq!(rig.link.status().command.as_deref(), Some(command));
}

#[test]
fn turning_on_goes_back_to_the_port_the_way_led_to() {
    let mut rig = Rig::ready();
    rig.restart();
    assert!(rig.link.port_opened(50001));
    rig.link.refresh();
    rig.link.set_enabled(false).unwrap();
    rig.link.set_enabled(true).unwrap();
    assert_eq!((rig.saved()["port"].clone(), rig.saved()["served_port"].clone()), (json!(7879), Value::Null));
    assert_eq!(rig.link.port_step(Duration::ZERO, None), PortStep::Try(7879));

    // Turned off again while another program had the port: the way to it is that one's.
    let other = Rig::new();
    other.serve(ways(&[(443, 7879)]));
    other.link.set_enabled(true).unwrap();
    other.link.set_enabled(false).unwrap();
    other.link.refresh();
    assert_eq!(other.link.status().close_command, None);

    // Turned off before the way was ever seen: the first look after it still finds it.
    let rig = Rig::new();
    rig.link.set_enabled(true).unwrap();
    assert!(rig.link.port_opened(7879));
    rig.link.set_enabled(false).unwrap();
    assert!(!rig.link.port_opened(7879), "opened too late");
    rig.serve(ways(&[(8443, 7879)]));
    assert_eq!(rig.link.wait_to_read(false), Some(Duration::ZERO));
    rig.link.refresh();
    let close = "tailscale serve --https=8443 --set-path=/ off";
    assert_eq!(rig.link.status().close_command.as_deref(), Some(close));
    assert_eq!(rig.saved()["served_port"], 7879);
}

#[test]
fn a_new_address_is_told_until_a_phone_uses_it() {
    let mut rig = Rig::ready();
    rig.serve_as("other.tail1.ts.net", json!({}));
    rig.read();
    assert!(!rig.link.status().address_changed);
    let renamed =
        json!({ "Web": { "new.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:7879" } } } } });
    rig.serve_as("new.tail1.ts.net", renamed);
    assert_eq!(rig.read(), Link::Ready);
    assert!(!rig.link.status().address_changed, "nobody was connected");
    assert_eq!(rig.link.status().url.as_deref(), Some("https://new.tail1.ts.net"));

    let a = rig.connect("a");
    rig.serve(ways(&[(8443, 7879)]));
    rig.read();
    let status = rig.link.status();
    assert_eq!((status.url.as_deref(), status.address_changed), (Some("https://pc.tail1.ts.net:8443"), true));
    rig.restart();
    assert!(rig.link.status().address_changed);
    rig.link.authorize(&a.token).unwrap();
    assert!(!rig.link.status().address_changed);

    rig.serve(ways(&[(443, 7879)]));
    assert!(rig.link.port_opened(7879));
    rig.read();
    assert!(rig.link.status().address_changed);
    rig.pass(DAY * 30);
    assert!(!rig.link.status().address_changed, "nobody is left who would have to connect again");
}

#[test]
fn another_host_has_tailscale_read_once_in_thirty_seconds() {
    let rig = Rig::ready();
    let runs = Arc::new(AtomicU32::new(0));
    let count = |name: &'static str| {
        let runs = runs.clone();
        let web =
            json!({ "Web": { format!("{name}:443"): { "Handlers": { "/": { "Proxy": "http://127.0.0.1:7879" } } } } });
        rig.runs(move |args| match args[0] {
            "status" => {
                runs.fetch_add(1, Ordering::Relaxed);
                done(&json!({ "BackendState": "Running", "Self": { "DNSName": name } }))
            }
            _ => done(&web),
        });
    };
    count(NAME);
    for host in [NAME, "PC.tail1.ts.net", "pc.tail1.ts.net:443"] {
        assert!(rig.link.host_allowed(host), "{host}");
    }
    assert_eq!(runs.load(Ordering::Relaxed), 0);
    for host in ["evil.example", "", "127.0.0.1:7879", "pc.tail1.ts.net:8443", "pc.tail1.ts.net.evil.example"] {
        assert!(!rig.link.host_allowed(host), "{host}");
    }
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    count("new.tail1.ts.net");
    rig.pass(Duration::from_secs(29));
    assert!(!rig.link.host_allowed("new.tail1.ts.net"));
    rig.pass(Duration::from_secs(1));
    assert!(rig.link.host_allowed("new.tail1.ts.net"));
    assert!(!rig.link.host_allowed(NAME));
    assert_eq!(runs.load(Ordering::Relaxed), 2);
}

#[test]
fn the_next_reading_is_due_as_spec_5_says() {
    let mut rig = Rig::ready();
    let due = |rig: &Rig, card| rig.link.wait_to_read(card).map(|d| d.as_secs());
    assert_eq!((due(&rig, true), due(&rig, false)), (Some(30), Some(600)));
    rig.pass(Duration::from_secs(20));
    assert_eq!((due(&rig, true), due(&rig, false)), (Some(10), Some(580)));
    rig.pass(DAY);
    assert_eq!(due(&rig, false), Some(0));
    rig.serve(json!({}));
    rig.read();
    assert_eq!((due(&rig, true), due(&rig, false)), (Some(3), Some(600)));
    rig.restart();
    assert_eq!(due(&rig, false), Some(0), "at the start");
    rig.link.refresh();
    assert!(rig.link.port_opened(7879));
    assert_eq!(due(&rig, false), Some(0), "a port was opened");
    rig.link.refresh();
    rig.link.funnel_request();
    assert_eq!(due(&rig, false), Some(0));
    rig.link.refresh();
    rig.link.funnel_request();
    assert_eq!(due(&rig, false), Some(60), "the next ones don't have it read at once");

    // Never read since the start: a way that is public wouldn't be known.
    let mut rig = Rig::ready();
    rig.runs(|_| Ran::Failed(Default::default()));
    rig.read();
    assert_eq!(due(&rig, false), Some(600), "it was read before");
    rig.restart();
    assert!(rig.link.port_opened(7879));
    for _ in 0..2 {
        rig.link.refresh();
        assert!(rig.link.accepting());
        assert_eq!(due(&rig, false), Some(60));
    }
    rig.serve(ways(&[(443, 7879)]));
    rig.read();
    assert_eq!(due(&rig, false), Some(600));
}

// ---- Public ----

/// 2a.12: stopped until it was private twice in a row, over restarts and what can't be read.
#[test]
fn a_public_way_stops_everything_until_it_is_private_again() {
    let mut rig = Rig::ready();
    let a = rig.connect("a");
    let code = rig.link.new_code().unwrap().code;
    assert!(rig.link.accepting());
    rig.runs(|_| Ran::Failed(Default::default()));
    rig.read();
    assert!(rig.link.accepting(), "not read is not public");

    rig.serve(public(443, 7879));
    assert_eq!(rig.read(), Link::Public);
    assert!(!rig.link.accepting());
    let command = "tailscale serve --bg --https=443 http://127.0.0.1:7879";
    assert_eq!(rig.link.status().command.as_deref(), Some(command));
    assert_eq!(error(rig.link.pair(&code, "x")), PairError::Refused);
    assert!(rig.link.is_connected(&a.device), "stopped, not disconnected");
    assert_eq!(rig.saved()["public_stop"], true);

    rig.restart();
    assert!(rig.link.port_opened(7879));
    for ran in [|| Ran::Missing, || Ran::Failed(Default::default()), || Ran::Unusable("x")] {
        rig.runs(move |_| ran());
        for _ in 0..3 {
            assert_eq!(rig.read(), Link::Public);
            assert!(!rig.link.accepting());
            let status = rig.link.status();
            assert_eq!((status.command, status.look_command), (None, None), "it isn't known to be public now");
        }
    }
    rig.serve(ways(&[(443, 7879)]));
    assert_eq!(rig.read(), Link::Public);
    assert!(!rig.link.accepting(), "once is not enough");
    let nothing_to_do = |rig: &Rig| (rig.link.status().command, rig.link.status().look_command) == (None, None);
    assert!(nothing_to_do(&rig), "it is private already");
    rig.runs(|_| Ran::Failed(Default::default()));
    rig.read();
    rig.serve(ways(&[(443, 7879)]));
    assert_eq!(rig.read(), Link::Public, "not in a row");
    assert_eq!(rig.read(), Link::Ready);
    assert!(rig.link.accepting());
    assert_eq!(rig.saved()["public_stop"], false);

    // Public on another port as well: not ours to change, so only where to look.
    let mut both = public(443, 7879);
    both["TCP"] = json!({ "10000": { "TCPForward": "127.0.0.1:7879" } });
    both["AllowFunnel"][format!("{NAME}:10000")] = json!(true);
    rig.serve(both);
    assert_eq!(rig.read(), Link::Public);
    let status = rig.link.status();
    assert_eq!((status.command, status.look_command.as_deref()), (None, Some("tailscale serve status")));
}

#[test]
fn a_request_from_the_internet_stops_everything() {
    let rig = Rig::ready();
    rig.link.funnel_request();
    assert!(!rig.link.accepting());
    assert_eq!((rig.link.status().link, rig.saved()["public_stop"].clone()), (Link::Public, json!(true)));
    rig.read();
    rig.link.funnel_request();
    rig.read();
    assert!(!rig.link.accepting(), "one came in between");
    rig.read();
    assert!(rig.link.accepting());

    rig.link.set_enabled(false).unwrap();
    rig.link.funnel_request();
    assert_eq!(rig.saved()["public_stop"], false, "off: nothing to stop");
}

/// 2a.12 and spec 5.5: off and on is the way out, but only after a look.
#[test]
fn turning_it_off_and_on_ends_a_stop_after_one_look() {
    let mut rig = Rig::ready();
    rig.serve(public(443, 7879));
    rig.read();
    let again = |rig: &Rig| {
        rig.link.set_enabled(false).unwrap();
        rig.link.set_enabled(true).unwrap();
        assert!(rig.link.port_opened(7879));
        assert!(!rig.link.accepting());
        assert_eq!(rig.link.status().link, Link::Checking);
    };
    again(&rig);
    rig.state("Stopped");
    assert_eq!(rig.read(), Link::Stopped, "it says what is in the way");
    assert!(!rig.link.accepting());
    assert_eq!(rig.link.wait_to_read(false), Some(MINUTE));
    rig.serve(public(443, 7879));
    assert_eq!(rig.read(), Link::Public);
    again(&rig);
    assert_eq!(rig.link.check(), Err(Refusal::Stopped));
    // Ended before the look: still stopped.
    rig.restart();
    assert!(rig.link.port_opened(7879));
    rig.runs(|_| Ran::Failed(Default::default()));
    rig.read();
    assert!(!rig.link.accepting());
    again(&rig);
    rig.serve(ways(&[(443, 7879)]));
    assert_eq!(rig.read(), Link::Ready);
    assert!(rig.link.accepting());
}

/// The way can have been made public while the backend was off.
#[test]
fn nothing_is_answered_before_the_first_look_has_ended() {
    let mut rig = Rig::ready();
    for (serve, open) in [(ways(&[(443, 7879)]), true), (public(443, 7879), false)] {
        rig.restart();
        assert!(!rig.link.accepting(), "no port");
        assert!(rig.link.port_opened(7879));
        assert!(!rig.link.accepting());
        rig.serve(serve);
        rig.link.refresh();
        assert_eq!(rig.link.accepting(), open);
    }
    // Soon over, so it is said to be: but only until that first look has ended.
    let mut rig = Rig::ready();
    rig.restart();
    assert_eq!(rig.link.check(), Err(Refusal::Preparing));
    assert!(rig.link.port_opened(7879));
    assert_eq!(rig.link.check(), Err(Refusal::Preparing));
    rig.runs(|_| Ran::Failed(Default::default()));
    rig.read();
    assert_eq!(rig.link.check(), Ok(()), "not read is not public");
    rig.link.set_enabled(false).unwrap();
    assert_eq!(rig.link.check(), Err(Refusal::Stopped));
    rig.link.set_enabled(true).unwrap();
    assert!(rig.link.port_opened(7879));
    assert_eq!(rig.link.check(), Err(Refusal::Preparing));
    rig.read();
    assert_eq!(rig.link.check(), Err(Refusal::Stopped), "it could go on like this for days");
    // Known from before the port was opened.
    let mut rig = Rig::ready();
    rig.restart();
    rig.serve(public(443, 50001));
    rig.link.refresh();
    assert!(rig.link.port_opened(50001));
    assert!(!rig.link.accepting());
}

/// A reading that began before something that matters doesn't undo it.
#[test]
fn a_reading_that_began_too_early_does_not_count() {
    let rig = Rig::ready();
    let reading = |serve: Value| {
        let status = json!({ "BackendState": "Running", "Self": { "DNSName": NAME }, "CertDomains": [NAME] });
        tailscale::read(
            &(Box::new(move |args: &[&str]| done(if args[0] == "status" { &status } else { &serve }))
                as tailscale::Run),
        )
    };
    let private = || reading(ways(&[(443, 7879)]));
    let begin = || rig.link.lock().begin();

    let early = begin();
    rig.link.funnel_request();
    rig.link.apply(early, private());
    let after = begin();
    rig.link.apply(after, private());
    assert!(!rig.link.accepting(), "one, not two");
    rig.link.apply(begin(), private());
    assert!(rig.link.accepting());

    // Turned off and on meanwhile.
    let early = begin();
    rig.link.set_enabled(false).unwrap();
    rig.link.set_enabled(true).unwrap();
    assert!(rig.link.port_opened(7879));
    rig.link.apply(early, private());
    assert!(!rig.link.accepting());
    assert_eq!(rig.link.wait_to_read(false), Some(Duration::ZERO), "still to be read");

    // An older one that ends after a newer one.
    let (older, newer) = (begin(), begin());
    rig.link.apply(newer, reading(public(443, 7879)));
    rig.link.apply(older, private());
    assert_eq!(rig.link.status().link, Link::Public);
}

/// Who asks while another reading is under way gets the next one, and all of them the same.
#[test]
fn readings_asked_for_at_the_same_time_are_one() {
    let rig = Rig::ready();
    let runs = Arc::new(AtomicU32::new(0));
    let (began, has_begun) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let counted = runs.clone();
    rig.runs(move |_| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            began.send(()).unwrap();
            wait.recv().ok();
        }
        Ran::Missing
    });
    std::thread::scope(|scope| {
        scope.spawn(|| rig.link.refresh());
        has_begun.recv().unwrap();
        for _ in 0..5 {
            scope.spawn(|| rig.link.refresh());
        }
        std::thread::sleep(Duration::from_millis(100));
        drop(go_on);
    });
    let runs = runs.load(Ordering::SeqCst);
    // Two, unless a thread was so slow that it asked after the second.
    assert!((2..6).contains(&runs), "{runs}");
}

/// With nothing replaced: the clock, the random numbers and the command.
#[test]
fn it_opens_in_the_real_world() {
    let rig = Rig::new();
    let link = PhoneLink::open(&rig.dir);
    let status = link.status();
    assert_eq!(status, PhoneStatus { stamp: status.stamp, ..Default::default() });
    assert_eq!(link.wait_to_read(true), None);
    assert!(link.port_step(Duration::ZERO, None) == PortStep::Try(7879) && !rig.file().exists());
    let (a, b) = (new_token().unwrap(), new_token().unwrap());
    assert!(a.len() == 64 && a != b && store::token_hash(&a).is_some());
    let mut bytes = [0; 32];
    assert!((link.world.random)(&mut bytes) && bytes != [0; 32]);
    let said = [Refusal::Stopped, Refusal::Preparing, Refusal::Disconnected].map(|r| (r.status(), r.text()));
    assert_eq!(said[0], (403, "PC에서 휴대폰 연결을 멈췄어요. PC의 Wovi를 확인해 주세요"));
    assert_eq!(said[1], (503, "PC의 Wovi가 준비하는 중이에요"));
    assert_eq!(said[2].0, 401);
}
