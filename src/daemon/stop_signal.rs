//! A backend told to end by the system: SIGTERM, SIGINT and SIGHUP, and on Windows the end of the
//! session or a closed console. It stops as for `/api/shutdown`, within [`LIMIT`].
//!
//! The handler itself only passes the signal on. The main loop learns of it from [`StopSignal`]
//! and saves; [`supervise`] runs beside it and never touches the disk or the runtimes' locks, so
//! the time limit and a second signal work even while a save hangs.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::runtime::change_gate::ChangeGate;

/// The most a stop takes. Service managers and containers kill about 10 s after SIGTERM; Windows
/// ends a process 5 s after telling it that the session ends.
const LIMIT: Duration = Duration::from_secs(if cfg!(windows) { 4 } else { 8 });

/// One stop may arrive as several signals at once (a wrapper passes Ctrl+C on that the terminal
/// already sent): only a signal after this is a second one.
const SAME_STOP: Duration = Duration::from_millis(500);

/// A signal that asks the backend to end.
#[derive(Clone, Copy, Debug)]
struct Signal {
    /// What a forced end exits with.
    exit_code: i32,
    /// Whether it ends the backend at once when a stop is under way. Not a hang-up: a logout
    /// sends SIGTERM and SIGHUP together, and nobody asks again with it.
    insists: bool,
}

/// The main loop's side.
pub struct StopSignal {
    told: Receiver<()>,
    stopping: Cell<bool>,
}

impl StopSignal {
    /// Waits up to `time` and says whether the backend was told to end.
    pub fn wait(&self, time: Duration) -> bool {
        if !self.stopping.get() {
            match self.told.recv_timeout(time) {
                Ok(()) => self.stopping.set(true),
                Err(RecvTimeoutError::Timeout) => {}
                // Nothing listens (see `listen`): only wait.
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(time),
            }
        }
        self.stopping.get()
    }
}

/// Listens from now on. At the first signal `gate` lets no new change in.
pub fn listen(gate: Arc<ChangeGate>) -> StopSignal {
    let (signals, got) = channel();
    let (tell, told) = channel();
    match os::listen(signals) {
        Ok(()) => {
            std::thread::spawn(move || {
                if let Some((why, code)) = supervise(&got, &gate, &tell, LIMIT) {
                    force_end(why, code);
                }
            });
        }
        Err(e) => crate::daemon_log::line(&format!("종료 신호를 받을 수 없어요: {e}")),
    }
    StopSignal { told, stopping: Cell::new(false) }
}

/// Passes the first signal on and returns when the backend must end at once: why, and its exit
/// code. `None`: no signal can come any more.
fn supervise(
    signals: &Receiver<Signal>,
    gate: &ChangeGate,
    tell: &Sender<()>,
    limit: Duration,
) -> Option<(&'static str, i32)> {
    let first = signals.recv().ok()?;
    let since = Instant::now();
    gate.refuse_new();
    tell.send(()).ok();
    loop {
        match signals.recv_timeout(limit.saturating_sub(since.elapsed())) {
            Ok(next) if next.insists && since.elapsed() >= SAME_STOP => {
                return Some(("종료 신호가 또 와서 저장을 기다리지 않고 끝내요", next.exit_code));
            }
            Ok(_) if since.elapsed() < limit => {}
            Err(RecvTimeoutError::Disconnected) if since.elapsed() < limit => {
                std::thread::sleep(limit.saturating_sub(since.elapsed()));
            }
            _ => return Some(("제때 저장을 마치지 못하고 끝내요", first.exit_code)),
        }
    }
}

/// Ends the process now, and the agents' CLIs with it: left alone they would go on working, and
/// once more after the restart.
fn force_end(why: &'static str, code: i32) -> ! {
    crate::runtime::kill_all_turns();
    // The log is a file too: a disk that hangs must not hold this up.
    let (done, logged) = channel();
    std::thread::spawn(move || {
        crate::daemon_log::line(why);
        done.send(()).ok();
    });
    logged.recv_timeout(Duration::from_millis(200)).ok();
    os::exit_now(code)
}

#[cfg(unix)]
mod os {
    use std::io::Read as _;
    use std::os::fd::IntoRawFd as _;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::mpsc::Sender;

    use super::Signal;

    /// Where the handler writes the signal's number, and the process that listens.
    static WRITE_TO: AtomicI32 = AtomicI32::new(-1);
    static LISTENER: AtomicI32 = AtomicI32::new(0);

    /// Runs inside a signal: only async-signal-safe calls, no locks, no memory.
    extern "C" fn on_signal(signal: libc::c_int) {
        // SAFETY: getpid, write and _exit are async-signal-safe; the descriptor is never closed.
        unsafe {
            if libc::getpid() != LISTENER.load(Ordering::Relaxed) {
                // A child between fork and exec still has this handler: the signal was for it.
                libc::_exit(128 + signal);
            }
            let errno = errno();
            let saved = *errno;
            let byte = signal as u8;
            libc::write(WRITE_TO.load(Ordering::Relaxed), (&raw const byte).cast(), 1);
            *errno = saved;
        }
    }

    /// The interrupted code's `errno`, which the handler must leave as it was.
    unsafe fn errno() -> *mut libc::c_int {
        // SAFETY: always this thread's valid address.
        unsafe {
            #[cfg(target_vendor = "apple")]
            return libc::__error();
            #[cfg(not(target_vendor = "apple"))]
            return libc::__errno_location();
        }
    }

    pub(super) fn listen(signals: Sender<Signal>) -> std::io::Result<()> {
        // Both ends are closed in the CLIs the backend starts.
        let (mut read, write) = UnixStream::pair()?;
        // A full pipe must not block the handler.
        write.set_nonblocking(true)?;
        LISTENER.store(std::process::id() as i32, Ordering::Relaxed);
        WRITE_TO.store(write.into_raw_fd(), Ordering::Relaxed);
        std::thread::spawn(move || {
            let mut byte = [0u8];
            while read.read_exact(&mut byte).is_ok() {
                let signal = i32::from(byte[0]);
                if signals.send(Signal { exit_code: 128 + signal, insists: signal != libc::SIGHUP }).is_err() {
                    return;
                }
            }
        });
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: plain sigaction calls with valid, zeroed structs.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut old) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Ignored from the start (`nohup`, a background job): it stays so.
                if old.sa_sigaction == libc::SIG_IGN {
                    continue;
                }
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                new.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut new.sa_mask);
                if libc::sigaction(signal, &new, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
        }
        Ok(())
    }

    pub(super) fn exit_now(code: i32) -> ! {
        // SAFETY: ends the process without exit handlers, which could wait for a stuck thread.
        unsafe { libc::_exit(code) }
    }
}

/// The app starts the backend without a console, and Windows tells such a process about the end
/// of the session only through a window: a hidden one listens. A console's own events (Ctrl+C, a
/// closed window) come to the handler.
#[cfg(windows)]
mod os {
    use std::sync::OnceLock;
    use std::sync::mpsc::Sender;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessShutdownParameters, TerminateProcess};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW, WM_ENDSESSION,
        WM_QUERYENDSESSION, WNDCLASSW, WS_EX_TOOLWINDOW,
    };
    use windows_sys::core::{BOOL, w};

    use super::{LIMIT, Signal};

    static SIGNALS: OnceLock<Sender<Signal>> = OnceLock::new();

    fn pass_on(insists: bool) {
        if let Some(signals) = SIGNALS.get() {
            signals.send(Signal { exit_code: 1, insists }).ok();
        }
    }

    /// Windows ends the process as soon as it is answered: answer only when the stop had its time.
    /// Before that the main loop, or `supervise`, ends the process.
    fn hold() {
        std::thread::sleep(LIMIT + Duration::from_secs(1));
    }

    /// Windows calls it on a thread of its own, so it may do anything.
    unsafe extern "system" fn on_console(event: u32) -> BOOL {
        let again = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT);
        pass_on(again);
        if !again {
            hold();
        }
        1
    }

    unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match message {
            // Another program may still refuse: nothing stops yet.
            WM_QUERYENDSESSION => 1,
            WM_ENDSESSION => {
                if w != 0 {
                    pass_on(false);
                    hold();
                }
                0
            }
            // SAFETY: the arguments as Windows gave them.
            _ => unsafe { DefWindowProcW(window, message, w, l) },
        }
    }

    pub(super) fn listen(signals: Sender<Signal>) -> std::io::Result<()> {
        SIGNALS.set(signals).ok();
        // SAFETY: plain Win32 calls with valid arguments; the class name is static.
        unsafe {
            // Told before other programs, so before the agents' CLIs are ended.
            SetProcessShutdownParameters(0x300, 0);
            if SetConsoleCtrlHandler(Some(on_console), 1) == 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        // A window's messages come to the thread that made it.
        std::thread::spawn(|| {
            // SAFETY: as above; the window lives as long as this thread, which runs to the end.
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class = w!("WoviBackendStop");
                let mut c: WNDCLASSW = std::mem::zeroed();
                c.lpfnWndProc = Some(on_message);
                c.hInstance = instance;
                c.lpszClassName = class;
                RegisterClassW(&c);
                // Not a message-only window: those are not told about the session.
                let none = std::ptr::null_mut();
                let window =
                    CreateWindowExW(WS_EX_TOOLWINDOW, class, w!("Wovi"), 0, 0, 0, 0, 0, none, none, instance, none);
                if window.is_null() {
                    let e = std::io::Error::last_os_error();
                    crate::daemon_log::line(&format!("로그오프를 알 수 없어요: {e}"));
                    return;
                }
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&message);
                }
            }
        });
        Ok(())
    }

    pub(super) fn exit_now(code: i32) -> ! {
        // SAFETY: ends this process at once; the CLIs' job objects close with it and end them.
        unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
        std::process::exit(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TERM: Signal = Signal { exit_code: 143, insists: true };
    const HANG_UP: Signal = Signal { exit_code: 129, insists: false };

    #[test]
    fn a_stop_ends_at_its_limit_and_signals_that_come_with_the_first_do_not_hurry_it() {
        let gate = Arc::new(ChangeGate::default());
        let (signals, got) = channel();
        let (tell, told) = channel();
        let stop = StopSignal { told, stopping: Cell::new(false) };
        assert!(!stop.wait(Duration::from_millis(1)));
        for s in [TERM, HANG_UP, TERM] {
            signals.send(s).unwrap();
        }
        let start = Instant::now();
        let limit = Duration::from_millis(300);
        assert_eq!(supervise(&got, &gate, &tell, limit).unwrap().1, 143);
        assert!(start.elapsed() >= limit);
        assert!(gate.enter().is_none(), "no new change after the first signal");
        assert!(stop.wait(Duration::ZERO) && stop.wait(Duration::ZERO), "it stays told");
    }

    #[test]
    fn a_later_signal_ends_a_stop_at_once_but_a_hang_up_does_not() {
        let gate = ChangeGate::default();
        let (signals, got) = channel();
        let (tell, _told) = channel();
        let sender = std::thread::spawn(move || {
            signals.send(HANG_UP).unwrap();
            std::thread::sleep(SAME_STOP + Duration::from_millis(50));
            signals.send(HANG_UP).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            signals.send(TERM).unwrap();
        });
        let start = Instant::now();
        assert_eq!(supervise(&got, &gate, &tell, Duration::from_secs(60)).unwrap().1, 143);
        assert!(start.elapsed() >= SAME_STOP + Duration::from_millis(150) && start.elapsed() < Duration::from_secs(30));
        sender.join().unwrap();
    }
}
