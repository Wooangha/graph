//! Tailscale Serve, the way from a phone to the phone port (docs/mobile-spec.md 5.2-5.4): asking
//! the `tailscale` command, and what its answers mean.

use std::ffi::OsStr;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{Link, public};
use crate::runtime::{ProcessTree, tree_command};

/// The ports the way may use, the best first.
pub(super) const HTTPS_PORTS: [u16; 3] = [443, 8443, 10443];
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 1024 * 1024;
const MAC_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

// ---- Running it ----

/// How the user types `tailscale` on this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Cli {
    #[default]
    Plain,
    /// Where there may be no app to turn it on in, as on Linux. It lets everybody read, but only
    /// root change anything (or an operator, whom root names).
    Unix { root: bool },
    /// It is the one inside the macOS app, not on PATH.
    MacApp,
}

impl Cli {
    /// For the one on PATH. `ipn/ipnauth` of Tailscale: on macOS administrators may change it too,
    /// and on Windows whoever is logged in.
    fn on_path(os: &str, root: bool) -> Self {
        if matches!(os, "macos" | "windows") { Self::Plain } else { Self::Unix { root } }
    }
}

fn is_root() -> bool {
    #[cfg(unix)]
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

/// How a run of `tailscale` ended.
pub(super) enum Ran {
    /// There is no `tailscale` here.
    Missing,
    /// It ended with an error.
    Failed(Cli),
    /// It gave nothing to go by, for this reason.
    Unusable(&'static str),
    Done {
        out: Vec<u8>,
        cli: Cli,
    },
}

/// Runs `tailscale` with these arguments. Another one in tests.
pub(super) type Run = Box<dyn Fn(&[&str]) -> Ran + Send + Sync>;

pub(super) fn run(args: &[&str]) -> Ran {
    match find(&std::env::var_os("PATH").unwrap_or_default()) {
        Some(found) => run_found(&found, args, TIMEOUT),
        None => Ran::Missing,
    }
}

struct Found {
    path: PathBuf,
    cli: Cli,
}

fn find(path_var: &OsStr) -> Option<Found> {
    let ext = if cfg!(windows) { ".exe" } else { "" };
    // An empty or relative folder on PATH means the current one, where anybody's file can lie.
    let dirs = std::env::split_paths(path_var).filter(|dir| dir.is_absolute());
    if let Some(path) = crate::runtime::health::find_in("tailscale", dirs, &[ext.into()]) {
        return Some(Found { path, cli: Cli::on_path(std::env::consts::OS, is_root()) });
    }
    let (path, cli) = if cfg!(target_os = "macos") {
        (MAC_APP, Cli::MacApp)
    } else if cfg!(windows) {
        (r"C:\Program Files\Tailscale\tailscale.exe", Cli::Plain)
    } else {
        return None;
    };
    Some(Found { path: path.into(), cli }).filter(|found| found.path.is_file())
}

fn run_found(found: &Found, args: &[&str], limit: Duration) -> Ran {
    let deadline = Instant::now() + limit;
    let mut cmd = Command::new(&found.path);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if cfg!(target_os = "macos") {
        cmd.env("TAILSCALE_BE_CLI", "1");
    }
    tree_command(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ran::Missing,
        Err(_) => return Ran::Unusable("Tailscale을 실행하지 못했어요"),
    };
    let stdout = child.stdout.take();
    let mut tree = ProcessTree::new(child);
    let (tx, rx) = std::sync::mpsc::channel();
    // On its own thread: whatever the command started can hold the pipe open after it ended.
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.map(|pipe| pipe.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut out));
        tx.send(matches!(read, Some(Ok(_))).then_some(out)).ok();
    });
    let why = match rx.recv_timeout(limit) {
        Ok(Some(out)) if out.len() <= MAX_OUTPUT => loop {
            match tree.try_wait() {
                Ok(Some(status)) if status.success() => return Ran::Done { out, cli: found.cli },
                Ok(Some(_)) => return Ran::Failed(found.cli),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                _ => break TOO_SLOW,
            }
        },
        Ok(Some(_)) => "Tailscale의 답이 너무 길어요",
        Ok(None) => "Tailscale의 답을 읽지 못했어요",
        Err(_) => TOO_SLOW,
    };
    tree.kill().ok();
    // Reaped without waiting for it here: a process stuck in the system doesn't end at once.
    std::thread::spawn(move || tree.wait().ok());
    Ran::Unusable(why)
}

const TOO_SLOW: &str = "Tailscale이 제때 답하지 않았어요";

// ---- What it said ----

/// One look at Tailscale. Not yet what it means for us: that also depends on our port, which can
/// change after it.
pub(super) enum Reading {
    /// Missing, stopped and the like: there is no way in now.
    NoWay(Link, Cli),
    /// Why it says nothing.
    Unread(&'static str),
    Running(Running),
}

pub(super) struct Running {
    /// `pc.tail1234.ts.net`.
    name: String,
    /// No certificate for that name, as far as can be told.
    https_off: bool,
    serve: Value,
    cli: Cli,
}

/// Takes up to twice the time limit of one command.
pub(super) fn read(run: &Run) -> Reading {
    let (out, cli) = match run(&["status", "--json", "--peers=false"]) {
        Ran::Done { out, cli } => (out, cli),
        Ran::Missing => return Reading::NoWay(Link::Missing, Cli::Plain),
        // Its service isn't there to answer.
        Ran::Failed(cli) => return Reading::NoWay(Link::Stopped, cli),
        Ran::Unusable(why) => return Reading::Unread(why),
    };
    let (name, https_off) = match read_status(&out, cli) {
        Ok(status) => status,
        Err(reading) => return reading,
    };
    match run(&["serve", "status", "--json"]) {
        Ran::Done { out, .. } => match serde_json::from_slice(&out) {
            Ok(serve) if public::readable(&serve) => Reading::Running(Running { name, https_off, serve, cli }),
            _ => Reading::Unread("Tailscale의 Serve 설정을 알아보지 못했어요"),
        },
        Ran::Missing => Reading::NoWay(Link::Missing, Cli::Plain),
        Ran::Failed(_) => Reading::Unread("Tailscale의 Serve 설정을 읽지 못했어요"),
        Ran::Unusable(why) => Reading::Unread(why),
    }
}

/// This computer's name, and whether HTTPS looks off.
fn read_status(out: &[u8], cli: Cli) -> Result<(String, bool), Reading> {
    let status: Value =
        serde_json::from_slice(out).map_err(|_| Reading::Unread("Tailscale의 답을 알아보지 못했어요"))?;
    match status["BackendState"].as_str() {
        Some("Running") => {}
        Some("Stopped") => return Err(Reading::NoWay(Link::Stopped, cli)),
        Some("NeedsLogin" | "NoState") => return Err(Reading::NoWay(Link::LoggedOut, cli)),
        Some("NeedsMachineAuth") => return Err(Reading::NoWay(Link::NeedsApproval, cli)),
        Some("Starting") => return Err(Reading::NoWay(Link::Starting, cli)),
        _ => return Err(Reading::Unread("Tailscale이 모르는 상태를 알려줬어요")),
    }
    let name = status["Self"]["DNSName"].as_str().unwrap_or_default().trim_end_matches('.').to_ascii_lowercase();
    if !sound_name(&name) {
        return Err(Reading::Unread("Tailscale에서 이 컴퓨터의 이름을 읽지 못했어요"));
    }
    // Not there at all is another version's answer, and says nothing.
    let https_off = match status.get("CertDomains") {
        Some(Value::Array(domains)) => domains.is_empty(),
        Some(Value::Null) => true,
        _ => false,
    };
    Ok((name, https_off))
}

/// A name that may go into an address and a QR code as it is.
pub(super) fn sound_name(name: &str) -> bool {
    let sound = |c: u8| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-');
    name.len() <= 253 && name.split('.').all(|part| !part.is_empty() && part.bytes().all(sound))
}

/// `Pc.tail1.ts.net.:443` as its host, plainly written, and port.
pub(super) fn host_port(at: &str) -> Option<(String, u16)> {
    let (host, port) = at.rsplit_once(':')?;
    Some((host.trim_end_matches('.').to_ascii_lowercase(), port.parse().ok()?))
}

// ---- What it means for us ----

/// Which local ports are ours.
pub(super) struct Ours {
    /// The phone port, once it is open.
    pub port: Option<u16>,
    /// Those it had before: a way to one of them is an old one of ours.
    pub before: [Option<u16>; 2],
    /// Where the way was last.
    pub https_port: u16,
}

/// `/` on an HTTPS port, leading to a port of ours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Way {
    pub https_port: u16,
    pub to: u16,
}

#[derive(Default)]
pub(super) struct Verdict {
    pub link: Link,
    pub reason: Option<&'static str>,
    /// The ways and what is public could be told: the rest is only filled in then.
    pub read: bool,
    pub public: bool,
    /// Whether the command to open `way` again makes everything private.
    pub ours_to_close: bool,
    pub way: Option<Way>,
    pub name: Option<String>,
    /// The address `way` gives.
    pub url: Option<String>,
    pub command: Option<String>,
    pub other_paths: Vec<String>,
    pub cli: Cli,
}

pub(super) fn judge(reading: &Reading, ours: &Ours) -> Verdict {
    let running = match reading {
        Reading::NoWay(link, cli) => {
            let off = matches!(link, Link::Stopped | Link::LoggedOut);
            let command = up_command(*cli).filter(|_| off);
            return Verdict { link: *link, command, cli: *cli, ..Default::default() };
        }
        Reading::Unread(why) => return Verdict { link: Link::Unknown, reason: Some(*why), ..Default::default() },
        Reading::Running(running) => running,
    };
    let before = |port: u16| ours.before.contains(&Some(port));
    let ports = ours.port.map_or_else(|| ours.before.into_iter().flatten().collect(), |port| vec![port]);
    let exposed = public::exposed(&running.serve, &ports);

    // The port it had first, so that two ways don't make the address jump.
    let https_ports = std::iter::once(ours.https_port).chain(HTTPS_PORTS);
    let mut ways = https_ports.filter_map(|https_port| Some(Way { https_port, to: running.way(https_port)? }));
    let here = ways.clone().find(|way| Some(way.to) == ours.port);
    let way = here.or_else(|| ways.find(|way| before(way.to)));
    let free = HTTPS_PORTS.into_iter().find(|p| !running.taken(*p, |to| Some(to) == ours.port || before(to)));

    // Public goes first, whatever else is true. A way that is there beats `HttpsOff`, a guess.
    let (link, https_port) = match (way, free) {
        _ if !exposed.is_empty() => (Link::Public, here.map(|way| way.https_port)),
        (Some(_), _) if here.is_some() => (Link::Ready, None),
        (Some(way), _) => (Link::PortMoved, Some(way.https_port)),
        (None, None) => (Link::NoRoom, None),
        (None, free) if running.https_off => (Link::HttpsOff, free),
        (None, free) => (Link::NoRoute, free),
    };
    let ours_to_close = here.is_some_and(|way| exposed.iter().all(|port| *port == way.https_port));
    let https_port = https_port.filter(|_| link != Link::Public || ours_to_close);
    Verdict {
        link,
        reason: None,
        read: true,
        public: !exposed.is_empty(),
        ours_to_close,
        way,
        name: running.name.split('.').next().map(String::from),
        url: way.map(|way| address(&running.name, way.https_port)),
        command: https_port.zip(ours.port).map(|(https_port, to)| open_command(running.cli, Way { https_port, to })),
        other_paths: way.map(|way| running.other_paths(way.https_port)).unwrap_or_default(),
        cli: running.cli,
    }
}

impl Running {
    /// Where `/` of our name leads on this port, if to a port here. Only what `--bg` left: a
    /// foreground one goes when its terminal is closed.
    fn way(&self, https_port: u16) -> Option<u16> {
        let tcp = &self.serve["TCP"][https_port.to_string()];
        if !tcp.is_null() && tcp["HTTPS"] != Value::Bool(true) {
            return None;
        }
        let (_, web) = web_on(&self.serve, https_port).find(|(host, _)| *host == self.name)?;
        proxied_port(&web["Handlers"]["/"])
    }

    /// Whether anything but a `/` of ours is on the port, foreground sessions included. Services
    /// have addresses of their own.
    fn taken(&self, https_port: u16, ours: impl Fn(u16) -> bool) -> bool {
        self.configs().any(|config| {
            let tcp = match &config["TCP"][https_port.to_string()] {
                Value::Null => false,
                // HTTPS is what the handlers below are behind.
                Value::Object(entry) => entry
                    .iter()
                    .any(|(key, v)| key != "HTTPS" && !matches!(v, Value::Null | Value::Bool(false)) && *v != ""),
                _ => true,
            };
            tcp || web_on(config, https_port).any(|(_, web)| match &web["Handlers"] {
                Value::Null => false,
                Value::Object(handlers) => {
                    handlers.iter().any(|(path, h)| path != "/" || !proxied_port(h).is_some_and(&ours))
                }
                _ => true,
            })
        })
    }

    /// The other paths on the port, whose pages can read what ours keeps in the browser.
    fn other_paths(&self, https_port: u16) -> Vec<String> {
        let handlers = self.configs().flat_map(|config| web_on(config, https_port));
        let paths = handlers.filter_map(|(_, web)| web["Handlers"].as_object()).flat_map(|h| h.keys());
        let mut paths: Vec<String> =
            paths.filter(|path| *path != "/").map(|path| crate::inbox::clean_name(path, 80)).collect();
        paths.sort();
        paths.dedup();
        paths.truncate(20);
        paths
    }

    fn configs(&self) -> impl Iterator<Item = &Value> {
        let foreground = self.serve["Foreground"].as_object().into_iter().flat_map(|sessions| sessions.values());
        std::iter::once(&self.serve).chain(foreground)
    }
}

fn web_on(config: &Value, https_port: u16) -> impl Iterator<Item = (String, &Value)> {
    let web = config["Web"].as_object().into_iter().flatten();
    web.filter_map(move |(at, entry)| {
        let (host, port) = host_port(at)?;
        (port == https_port).then_some((host, entry))
    })
}

/// The port here a handler passes everything on to. Stricter than what counts as public: this is
/// what is shown as working.
fn proxied_port(handler: &Value) -> Option<u16> {
    let target = handler["Proxy"].as_str()?;
    let target = target.strip_prefix("http://").unwrap_or(target);
    let (host, port) = target.strip_suffix('/').unwrap_or(target).split_once(':')?;
    matches!(host, "127.0.0.1" | "localhost").then(|| port.parse().ok())?
}

fn address(name: &str, https_port: u16) -> String {
    match https_port {
        443 => format!("https://{name}"),
        port => format!("https://{name}:{port}"),
    }
}

// The commands are only fixed text and numbers: the user pastes them into a terminal.

/// As it can be typed: the one inside the macOS app isn't on PATH, and opens the app unless told
/// otherwise. `changes`: something, which may take root.
fn typed(cli: Cli, changes: bool) -> String {
    match cli {
        Cli::MacApp => format!("TAILSCALE_BE_CLI=1 {MAC_APP}"),
        Cli::Unix { root: false } if changes => "sudo tailscale".into(),
        Cli::Plain | Cli::Unix { .. } => "tailscale".into(),
    }
}

/// Opens the way, and makes its HTTPS port private.
pub(super) fn open_command(cli: Cli, way: Way) -> String {
    format!("{} serve --bg --https={} http://127.0.0.1:{}", typed(cli, true), way.https_port, way.to)
}

/// Closes the way. Without `--set-path=/` it would close every path on the port.
pub(super) fn close_command(cli: Cli, https_port: u16) -> String {
    format!("{} serve --https={https_port} --set-path=/ off", typed(cli, true))
}

/// Turns Tailscale on, and logs in first if need be: only where the user may have nothing else to
/// do it with.
fn up_command(cli: Cli) -> Option<String> {
    matches!(cli, Cli::Unix { .. }).then(|| format!("{} up", typed(cli, true)))
}

/// Shows every way there is.
pub(super) fn look_command(cli: Cli) -> String {
    format!("{} serve status", typed(cli, false))
}

#[cfg(test)]
#[path = "tailscale_tests.rs"]
mod tests;
