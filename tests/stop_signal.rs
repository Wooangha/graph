//! SPEC.md 6, "Stopping", for a stop by the system: the real backend process gets the signal right
//! after it took a message (SIGTERM, SIGINT, SIGHUP; on Windows the end of the session).
//!
//! Every backend here has its own HOME, store and working folder, a free port, and only a fake
//! `claude` on its PATH. Signals go to the processes these tests start and to nothing else.

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// For what takes well under a second on an idle machine.
const PATIENCE: Duration = Duration::from_secs(60);

fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Place {
    root: PathBuf,
}

impl Place {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("wovi-stop-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        for dir in ["home", "store", "work", "bin"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Self { root }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ai-graph"));
        cmd.args(["daemon", "127.0.0.1:0", "--workspace"]).arg(self.at("work")).current_dir(self.at("work"));
        for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            cmd.env(name, self.at("home"));
        }
        cmd.env("AI_GRAPH_STORE", self.at("store")).env("STOP_TEST_DIR", &self.root);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.env("PATH", format!("{}:/usr/bin:/bin", self.at("bin").display()));
            // A shell that runs these tests in the background ignores SIGINT, and so would the
            // backend.
            // SAFETY: signal() is async-signal-safe.
            unsafe {
                cmd.pre_exec(|| {
                    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                        libc::signal(signal, libc::SIG_DFL);
                    }
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        cmd.env("PATH", self.at("bin"));
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd
    }

    fn start(&self) -> Backend {
        self.start_as(self.command())
    }

    fn start_as(&self, mut cmd: Command) -> Backend {
        let child = cmd.spawn().unwrap();
        let file = self.at("store").join("daemon.json");
        let mut backend = Backend { child, addr: String::new(), token: String::new() };
        let info = until("the backend's address", || {
            let info: Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
            // One that was ended at once leaves its file.
            (info["pid"] == backend.child.id()).then_some(info)
        });
        backend.addr = info["addr"].as_str().unwrap().to_string();
        backend.token = info["token"].as_str().unwrap().to_string();
        backend
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).ok();
    }
}

struct Backend {
    child: Child,
    addr: String,
    token: String,
}

impl Backend {
    fn call(&self, method: &str, path: &str, body: &Value) -> (u16, Value) {
        let mut stream = std::net::TcpStream::connect(&self.addr).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let body = body.to_string();
        write!(
            stream,
            "{method} {path} HTTP/1.0\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.addr,
            self.token,
            body.len()
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let code = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    fn post(&self, path: &str, body: Value) -> Value {
        let (code, answer) = self.call("POST", path, &body);
        assert_eq!(code, 200, "{path}: {answer}");
        answer
    }

    fn add_agent(&self) -> u64 {
        self.post("/api/agent", json!({ "runtime": "claude", "name": "a" }))["id"].as_u64().unwrap()
    }

    fn say(&self, node: u64, text: &str) {
        self.post(&format!("/api/node/{node}/message"), json!({ "content": text, "new_request": true }));
    }

    /// The backend's whole state as the app gets it.
    fn state(&self) -> Value {
        self.post("/api/mirror", json!({}))
    }

    fn wait(&mut self) -> ExitStatus {
        until("the backend's end", || self.child.try_wait().unwrap())
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// For each of `stops`: a message, the stop at once, a restart, and the message is there.
fn a_message_outlives(place: &Place, stops: &[&dyn Fn(&Backend)]) {
    let mut backend = place.start();
    let node = backend.add_agent();
    for (i, stop) in stops.iter().enumerate() {
        let text = format!("remember this {i}");
        backend.say(node, &text);
        stop(&backend);
        let status = backend.wait();
        let address_left = place.at("store").join("daemon.json").exists();
        backend = place.start();
        let state = backend.state().to_string();
        assert!(state.contains(&text), "message {i} was taken, then lost: {state}");
        assert!(status.success() && !address_left, "it ended in order: {status:?}");
    }
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::ptr::null_mut;

    use super::*;

    fn signal(backend: &Backend, signal: i32) {
        // SAFETY: only sends a signal, to a child of this test that is not reaped yet.
        assert_eq!(unsafe { libc::kill(backend.child.id() as i32, signal) }, 0);
    }

    /// A `claude` that works until it is killed, with a child of its own. A turn writes both ids.
    fn put_claude(place: &Place) {
        let file = place.at("bin").join("claude");
        let script = "#!/bin/sh\ncase \" $* \" in *stream-json*) ;; *) echo 1.0.0; exit 0;; esac\n\
                      sleep 600 >/dev/null 2>&1 &\necho \"$$ $!\" >> \"$STOP_TEST_DIR/turns\"\nwait\n";
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn turns(place: &Place) -> Vec<Vec<i32>> {
        let text = std::fs::read_to_string(place.at("turns")).unwrap_or_default();
        text.lines().map(|l| l.split(' ').map(|n| n.parse().unwrap()).collect()).collect()
    }

    fn running_turn(place: &Place) -> Vec<i32> {
        until("the turn's CLI", || turns(place).pop())
    }

    fn assert_gone(pids: &[i32]) {
        for pid in pids {
            until("the end of the turn's processes", || {
                // SAFETY: signal 0 only asks whether the process is there.
                (unsafe { libc::kill(*pid, 0) } != 0).then_some(())
            });
        }
    }

    /// From now on a save of the graph never ends, as on a disk that hangs: the temporary file it
    /// writes first is there already, as a pipe that nobody reads.
    fn hang_saves(place: &Place, backend: &Backend) {
        let dir = place.at("store").join("graphs");
        let ids: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.unwrap().file_name().into_string().unwrap().strip_suffix(".json").map(String::from))
            .collect();
        for id in ids {
            for n in 0..300 {
                let pipe = dir.join(format!("{id}.json.{}-{n}.tmp", backend.child.id()));
                let pipe = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
                // SAFETY: a valid path; one that a save uses right now is there already.
                unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) };
            }
        }
    }

    #[test]
    fn what_was_said_right_before_a_signal_is_there_after_the_restart() {
        let place = Place::new("kept");
        a_message_outlives(
            &place,
            &[
                &|b| signal(b, libc::SIGTERM),
                &|b| signal(b, libc::SIGINT),
                &|b| signal(b, libc::SIGHUP),
                // What a logout sends: both at once are one stop.
                &|b| {
                    signal(b, libc::SIGTERM);
                    signal(b, libc::SIGHUP);
                },
            ],
        );
    }

    #[test]
    fn a_signal_ends_the_running_turn_and_the_restart_only_offers_to_go_on() {
        let place = Place::new("turn");
        put_claude(&place);
        let mut backend = place.start();
        let node = backend.add_agent();
        backend.say(node, "long work");
        let cli = running_turn(&place);
        signal(&backend, libc::SIGTERM);
        // A logout ends the CLI too.
        // SAFETY: only sends a signal, to the fake CLI started for this test.
        unsafe { libc::kill(cli[0], libc::SIGTERM) };
        assert!(backend.wait().success());
        assert_gone(&cli);

        let backend = place.start();
        let state = backend.state();
        assert_eq!(state["paused"], true, "{state}");
        assert!(state.to_string().contains("long work"));
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(turns(&place).len(), 1, "nothing goes on by itself");
        backend.post("/api/continue", json!({}));
        until("the turn to go on", || (turns(&place).len() == 2).then_some(()));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(turns(&place).len(), 2, "once");
        let again = turns(&place).pop().unwrap();
        signal(&backend, libc::SIGTERM);
        assert_gone(&again);
    }

    #[test]
    fn a_cli_that_a_logout_ends_first_goes_on_after_the_restart() {
        let place = Place::new("first");
        put_claude(&place);
        let mut backend = place.start();
        let node = backend.add_agent();
        backend.say(node, "long work");
        let cli = running_turn(&place);
        // SAFETY: only sends a signal, to the fake CLI started for this test.
        unsafe { libc::kill(cli[0], libc::SIGTERM) };
        std::thread::sleep(Duration::from_millis(50));
        signal(&backend, libc::SIGTERM);
        assert!(backend.wait().success());
        assert_gone(&cli);
        let backend = place.start();
        let state = backend.state();
        assert_eq!(state["paused"], true, "the turn waits to go on: {state}");
    }

    /// The terminal it runs in is closed: SIGHUP, and what it prints from then on fails. Here the
    /// saves fail too, which it logs.
    #[test]
    fn a_closed_terminal_ends_the_backend_in_order() {
        let place = Place::new("terminal");
        put_claude(&place);
        let (mut terminal, mut inside) = (-1, -1);
        // SAFETY: openpty fills in two descriptors that are this test's own.
        unsafe {
            assert_eq!(libc::openpty(&mut terminal, &mut inside, null_mut(), null_mut(), null_mut()), 0);
            for fd in [terminal, inside] {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        let mut cmd = place.command();
        // SAFETY: only async-signal-safe calls; the terminal becomes the new session's.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 || libc::ioctl(inside, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                for fd in 0..3 {
                    libc::dup2(inside, fd);
                }
                Ok(())
            });
        }
        let mut backend = place.start_as(cmd);
        // SAFETY: this test's own descriptor, closed once.
        unsafe { libc::close(inside) };
        let node = backend.add_agent();
        backend.say(node, "work");
        let cli = running_turn(&place);
        let graphs = place.at("store").join("graphs");
        let mode = |mode| std::fs::set_permissions(&graphs, std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o500);
        // SAFETY: as above.
        unsafe { libc::close(terminal) };
        let status = backend.wait();
        mode(0o700);
        assert!(status.success(), "{status:?}");
        assert_gone(&cli);
        let log = std::fs::read_to_string(place.at("store").join("daemon.log")).unwrap();
        assert!(log.contains("저장 실패") && !log.contains("panicked"), "{log}");
    }

    #[test]
    fn a_second_signal_ends_a_stop_that_hangs() {
        let place = Place::new("second");
        put_claude(&place);
        let mut backend = place.start();
        let node = backend.add_agent();
        backend.say(node, "work");
        let cli = running_turn(&place);
        hang_saves(&place, &backend);
        backend.say(node, "not saved");
        signal(&backend, libc::SIGTERM);
        signal(&backend, libc::SIGHUP);
        until("changes to be refused", || {
            let body = json!({ "content": "late", "new_request": true });
            (backend.call("POST", &format!("/api/node/{node}/message"), &body).0 == 503).then_some(())
        });
        std::thread::sleep(Duration::from_secs(1));
        signal(&backend, libc::SIGHUP);
        std::thread::sleep(Duration::from_millis(300));
        assert!(backend.child.try_wait().unwrap().is_none(), "still trying to save");
        let start = Instant::now();
        signal(&backend, libc::SIGTERM);
        let status = backend.wait();
        assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{status:?}");
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        assert_gone(&cli);
    }

    #[test]
    fn a_stop_that_hangs_ends_at_its_limit() {
        let place = Place::new("limit");
        put_claude(&place);
        let mut backend = place.start();
        let node = backend.add_agent();
        backend.say(node, "work");
        let cli = running_turn(&place);
        hang_saves(&place, &backend);
        backend.say(node, "not saved");
        let start = Instant::now();
        signal(&backend, libc::SIGTERM);
        let status = backend.wait();
        assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{status:?}");
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(7900) && took < Duration::from_secs(20), "{took:?}");
        assert_gone(&cli);
    }

    /// docs/mobile-spec.md 5.4: the phones' port is closed first of all, before daemon.json goes.
    /// Nobody waits for the port to be free: a connection it has not taken yet may last a moment
    /// longer, with no answer. So this doesn't look at one instant: it holds the stop at
    /// daemon.json until the phones are gone.
    #[test]
    fn a_signal_closes_the_phones_port_before_daemon_json_goes() {
        let place = Place::new("phones");
        // Never this computer's own Tailscale.
        let tailscale = place.at("bin").join("tailscale");
        std::fs::write(&tailscale, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&tailscale, std::fs::Permissions::from_mode(0o755)).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let settings = json!({ "enabled": true, "port": port }).to_string();
        std::fs::write(place.at("store").join("phone.json"), settings).unwrap();
        let mut backend = place.start();
        let node = backend.add_agent();
        let connect = || std::net::TcpStream::connect(("127.0.0.1", port)).ok();
        let mut phone = until("the phones' port", connect);
        phone.set_nonblocking(true).unwrap();
        backend.say(node, "remember this");
        // The backend reads the file before it removes it, and waits there for what is in the pipe.
        let file = place.at("store").join("daemon.json");
        let info = std::fs::read(&file).unwrap();
        let pipe = place.at("pipe");
        let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: a valid path.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        std::fs::rename(&pipe, &file).unwrap();
        signal(&backend, libc::SIGTERM);
        until("the phone to be cut off", || {
            let waits = matches!(phone.read(&mut [0]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
            (!waits).then_some(())
        });
        until("the phones' port to close", || connect().is_none().then_some(()));
        assert!(backend.child.try_wait().unwrap().is_none(), "its end cut the phone off, not the stop");
        // It opens once the backend is at the file.
        let mut pipe = until("the backend to read daemon.json", || {
            std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&file).ok()
        });
        pipe.write_all(&info).unwrap();
        drop(pipe);
        assert!(backend.wait().success());
        assert!(!file.exists());
        assert!(place.start().state().to_string().contains("remember this"));
    }

    #[test]
    fn a_backend_started_to_outlive_its_terminal_ignores_the_hang_up() {
        let place = Place::new("nohup");
        let mut cmd = place.command();
        // SAFETY: signal() is async-signal-safe; this is what `nohup` does.
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                Ok(())
            });
        }
        let mut backend = place.start_as(cmd);
        signal(&backend, libc::SIGHUP);
        std::thread::sleep(Duration::from_secs(1));
        assert!(backend.child.try_wait().unwrap().is_none());
        signal(&backend, libc::SIGTERM);
        let status = backend.wait();
        assert!(status.success() && status.signal().is_none(), "{status:?}");
    }
}

/// The window that `src/daemon/stop_signal.rs` keeps for this gets what a logoff sends.
#[cfg(windows)]
#[test]
fn what_was_said_right_before_a_logoff_is_there_after_the_restart() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, SMTO_NORMAL, SendMessageTimeoutW, WM_ENDSESSION,
        WM_QUERYENDSESSION,
    };
    let window = |backend: &Backend| {
        until("the hidden window", || {
            let mut found = std::ptr::null_mut();
            loop {
                let class = windows_sys::core::w!("WoviBackendStop");
                // SAFETY: plain Win32 calls with valid arguments.
                unsafe {
                    found = FindWindowExW(std::ptr::null_mut(), found, class, std::ptr::null());
                    if found.is_null() {
                        return None;
                    }
                    let mut pid = 0;
                    GetWindowThreadProcessId(found, &mut pid);
                    if pid == backend.child.id() {
                        return Some(found);
                    }
                }
            }
        })
    };
    let place = Place::new("logoff");
    a_message_outlives(
        &place,
        &[&|backend| {
            let window = window(backend);
            let mut answer = 0;
            // SAFETY: as above, to a window of this test's own backend.
            unsafe {
                let sent = SendMessageTimeoutW(window, WM_QUERYENDSESSION, 0, 0, SMTO_NORMAL, 10_000, &mut answer);
                assert!(sent != 0 && answer == 1, "it lets the session end");
                // Refused by another program: the backend goes on.
                SendMessageTimeoutW(window, WM_ENDSESSION, 0, 0, SMTO_NORMAL, 10_000, &mut answer);
                assert_eq!(backend.call("GET", "/api/ping", &Value::Null).0, 200);
                assert!(PostMessageW(window, WM_ENDSESSION, 1, 0) != 0);
            }
        }],
    );
}
