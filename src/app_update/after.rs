//! The restart (docs/app-update-spec.md 4.4 step 5, 4.5): the old app swaps and starts the new one
//! with `--after-update {pid}`, then waits for its mark or rolls back; the new app marks that it
//! started, waits for the old one to end and cleans up.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::download::{LockSeen, UpdateLock, lock_seen, updates_dir};
use super::error::{Reason, UpdateError};
use super::platform::{Os, Platform, tool, tool_command, update_target};
use super::state::{Applied, Staged, UpdateCheck};
use super::swap::{Layout, SwapPlan, execute, plan, remove_leftovers, runs_rolled_back, undo};
use crate::release::{self, APP_VERSION};

/// How long the new app waits for the old one to end before it opens anyway.
pub const OLD_APP_WAIT: Duration = Duration::from_secs(15);
/// How long the old app waits for the new one's mark before it rolls back.
pub const STARTED_WAIT: Duration = Duration::from_secs(20);

static AFTER_UPDATE: OnceLock<u32> = OnceLock::new();

/// Called by `main` when the app was started with `--after-update <pid>`.
pub fn set_after_update_pid(pid: u32) {
    AFTER_UPDATE.set(pid).ok();
}

/// The old app's pid when this app was started by an update (`--after-update <pid>`).
pub fn after_update_pid() -> Option<u32> {
    AFTER_UPDATE.get().copied()
}

/// What a new app that started after its roll back says before it ends (5).
pub const LATE_AFTER_ROLL_BACK: &str = "새 버전이 늦게 켜졌지만 이미 이전 버전으로 돌아왔어요. 새 버전은 닫을게요";

/// 4.3, 4.5: this is a new app that started only after the old one rolled back, so it runs from
/// the `.bad-{new}` name. `main` asks first thing and then ends, before touching anything.
pub fn started_after_roll_back() -> bool {
    let layout = match Platform::current().os {
        Os::Mac => Layout::Bundle,
        Os::Windows => Layout::File,
        Os::Other => return false,
    };
    running_exe().is_some_and(|exe| runs_rolled_back(layout, &exe))
}

/// Where the running executable is now. macOS: the system's path of it (`proc_pidpath`), which
/// follows the roll back's rename of its bundle; `current_exe` keeps the path it was started from.
fn running_exe() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is as long as said, and the call writes no more than that.
        let n = unsafe { libc::proc_pidpath(libc::getpid(), buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n > 0 {
            buf.truncate(n as usize);
            return Some(PathBuf::from(std::ffi::OsString::from_vec(buf)));
        }
    }
    std::env::current_exe().ok()
}

fn now_ms() -> i64 {
    chrono::Local::now().timestamp_millis()
}

/// Waits up to `timeout` for process `pid` to end. True when it did.
pub fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while crate::runtime::pid_alive(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// The new app's mark (4.5 step 1): `applied = {from, to: current, started_ms: now}`. `from` comes
/// from the note the old app left. Written without the lock, which the old app still holds.
pub fn mark_started(store: &Path, current: &str, now_ms: i64) -> anyhow::Result<()> {
    UpdateCheck::change(store, |s| {
        let from = s.applied.as_ref().filter(|a| a.to == current).map(|a| a.from.clone()).unwrap_or_default();
        s.applied = Some(Applied { from, to: current.to_string(), started_ms: now_ms });
    })
    .map(drop)
}

/// How often the mark is tried: the old app may be writing `update.json` at the same moment, or an
/// antivirus holding it.
pub const MARK_TRIES: u32 = 5;
pub const MARK_RETRY_DELAY: Duration = Duration::from_millis(200);

/// [`mark_started`], tried `tries` times `delay` apart: without the mark the old app rolls this
/// one back.
pub fn mark_started_retried(
    store: &Path,
    current: &str,
    now_ms: i64,
    tries: u32,
    delay: Duration,
) -> anyhow::Result<()> {
    let mut last = None;
    for i in 0..tries.max(1) {
        if i > 0 {
            std::thread::sleep(delay);
        }
        match mark_started(store, current, now_ms) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("not tried")))
}

/// `main`, before `client::connect_local()`: the mark, then up to 15 s for the old app to end.
pub fn begin_after_update(store: &Path, old_pid: u32) {
    if let Err(e) = mark_started_retried(store, APP_VERSION, now_ms(), MARK_TRIES, MARK_RETRY_DELAY) {
        eprintln!("업데이트: 켜짐 표시를 쓰지 못했어요: {e:#}");
    }
    if !wait_for_exit(old_pid, OLD_APP_WAIT) {
        eprintln!("업데이트: 이전 앱(pid {old_pid})이 15초 안에 끝나지 않았어요. 그대로 켜요.");
    }
}

/// Whether the new app (version `to`) marked that it started at or after `since_ms`.
pub fn started(store: &Path, to: &str, since_ms: i64) -> bool {
    UpdateCheck::load(store).applied.is_some_and(|a| a.to == to && a.started_ms > 0 && a.started_ms >= since_ms)
}

/// Polls [`started`] until `timeout`.
#[cfg_attr(not(test), allow(dead_code))] // The screen waits with `Swapped::wait_started`.
pub fn wait_for_started(store: &Path, to: &str, since_ms: i64, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if started(store, to, since_ms) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A swap that is done and a new app that was started. Keep it until the new app's mark is seen
/// (then quit) or [`Swapped::roll_back`].
#[derive(Debug)]
pub struct Swapped {
    pub plan: SwapPlan,
    /// The new version.
    pub to: String,
    /// When the new app was started (before spawning it).
    pub launched_ms: i64,
    child: Option<Child>,
    _lock: Option<UpdateLock>,
}

impl Swapped {
    /// Waits up to `timeout` (use [`STARTED_WAIT`]) for the new app's mark. False early when the
    /// new process already ended.
    pub fn wait_started(&mut self, store: &Path, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if started(store, &self.to, self.launched_ms) {
                return true;
            }
            let ended = self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
            if ended && !started(store, &self.to, self.launched_ms) {
                return false;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// 4.5's automatic roll back: ends the new process if it still runs, moves the new app to
    /// `.bad-{new}` and the old one back, and forgets `staged` and the marks. Returns what the card
    /// shows: [`Reason::NotStarted`], or [`Reason::Swap`] when even that failed.
    pub fn roll_back(mut self, store: &Path) -> UpdateError {
        if let Some(child) = self.child.as_mut()
            && matches!(child.try_wait(), Ok(None))
        {
            child.kill().ok();
            child.wait().ok();
        }
        let undone = undo(&self.plan);
        UpdateCheck::change(store, |s| {
            s.staged = None;
            s.applied = None;
        })
        .ok();
        match undone {
            Ok(()) => UpdateError::new(Reason::NotStarted, format!("v{} did not start in time", self.to)),
            Err(e) => e,
        }
    }
}

/// Starts the app at `exe` on its own, with `--after-update {old_pid}`. It outlives this one.
pub fn launch_detached(exe: &Path, old_pid: u32) -> std::io::Result<Child> {
    spawn_detached(exe, &["--after-update".to_string(), old_pid.to_string()])
}

/// This app's arguments for starting it again: its own, without `--after-update <pid>` (a plain
/// restart is not an update, and must not leave an "I started" mark).
pub fn relaunch_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--after-update" {
            args.next();
        } else {
            out.push(arg.clone());
        }
    }
    out
}

/// The 2.3 line's `앱 다시 시작`: starts this app again on its own with its arguments, without
/// swapping anything. The caller then ends this one (`save_and_stop_all()`, `cx.quit()`).
pub fn relaunch_self() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    // Linux names an executable replaced on disk (a rebuild) `… (deleted)`; the path is the new one.
    let exe = match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(path) if cfg!(target_os = "linux") => PathBuf::from(path),
        _ => exe,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    spawn_detached(&exe, &relaunch_args(&args)).map(drop)
}

/// Starts `exe` with `args` on its own: no console, its own process group, so it outlives this app.
pub fn spawn_detached(exe: &Path, args: &[String]) -> std::io::Result<Child> {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        if let Ok(child) = cmd.spawn() {
            return Ok(child);
        }
        // Not allowed to leave the job (some terminals and CI runners): stay in it.
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn()
}

/// `다시 시작` (4.3 on macOS, 4.4 on Windows): swaps the running app for the staged one and starts
/// it. Then wait with [`Swapped::wait_started`]; seen: `save_and_stop_all()` and `cx.quit()`; not
/// seen: [`Swapped::roll_back`]. macOS refusing the swap is [`Reason::MacBlocked`]. Other systems
/// get an error.
pub fn swap_and_launch(store: &Path, staged: &Staged) -> Result<Swapped, UpdateError> {
    let platform = Platform::current();
    let layout = match platform.os {
        Os::Windows => Layout::File,
        Os::Mac => Layout::Bundle,
        Os::Other => {
            return Err(UpdateError::new(
                Reason::Swap("이 시스템에서는 바꾸지 않아요".into()),
                format!("{platform:?}"),
            ));
        }
    };
    let exe = std::env::current_exe().map_err(|e| UpdateError::new(Reason::Swap(e.to_string()), "current_exe"))?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let exe = PathBuf::from(exe.display().to_string().trim_start_matches(r"\\?\"));
    let target = update_target(platform, &exe).unwrap_or(exe);
    swap_and_launch_with(
        store,
        staged,
        layout,
        &target,
        APP_VERSION,
        std::process::id(),
        &mut |app, pid| match layout {
            Layout::File => launch_detached(app, pid).map(Some),
            Layout::Bundle => launch_bundle(app, pid).map(|()| None),
        },
    )
}

/// macOS (4.3 steps 5–6): drops the quarantine mark from the swapped-in bundle, then
/// `/usr/bin/open -n {T} --args --after-update {pid}`. `open` hands the app to Launch Services and
/// ends: there is no child to watch, only the new app's mark.
pub fn launch_bundle(bundle: &Path, old_pid: u32) -> std::io::Result<()> {
    let mut xattr = tool_command(tool("xattr"));
    xattr.args(["-dr", "com.apple.quarantine"]).arg(bundle).stdout(Stdio::null()).stderr(Stdio::null());
    xattr.status().ok();
    run_open(&open_args(bundle, old_pid))
}

/// `open`'s arguments for starting the new bundle as a new instance, with the old app's pid.
fn open_args(bundle: &Path, old_pid: u32) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["-n".into(), bundle.as_os_str().to_owned(), "--args".into()];
    args.extend(["--after-update".into(), old_pid.to_string().into()]);
    args
}

/// 4.3 "막힐 때", `허락하고 다시 시도`: System Settings at 개인정보 보호 및 보안, where 앱 관리 is.
/// The pane's own address, without an anchor for the row: one macOS doesn't know would open
/// nothing on some versions.
pub const PRIVACY_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security";

/// Opens [`PRIVACY_SETTINGS`].
pub fn open_privacy_settings() -> std::io::Result<()> {
    run_open(&[PRIVACY_SETTINGS.into()])
}

/// 4.3 "막힐 때", `Finder에서 바꾸기`: a Finder window with the staged new bundle selected, and one
/// on the folder of the running app (`P`), for dragging it over.
pub fn show_swap_in_finder(store: &Path, staged: &Staged) -> std::io::Result<()> {
    let bundle = staged
        .full_path(store)
        .filter(|p| p.exists())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{:?} is gone", staged.path)))?;
    let exe = std::env::current_exe()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let folder = update_target(Platform::current(), &exe)
        .and_then(|t| t.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("/Applications"));
    let (reveal, open) = finder_args(&bundle, &folder);
    run_open(&reveal)?;
    run_open(&open)
}

/// `open -R {new bundle}` and `open {P}`.
fn finder_args(bundle: &Path, folder: &Path) -> ([std::ffi::OsString; 2], [std::ffi::OsString; 1]) {
    (["-R".into(), bundle.as_os_str().to_owned()], [folder.as_os_str().to_owned()])
}

/// `/usr/bin/open {args}`, with its complaint in the error.
pub(super) fn run_open(args: &[std::ffi::OsString]) -> std::io::Result<()> {
    let out = tool_command(tool("open")).args(args).stdout(Stdio::null()).stderr(Stdio::piped()).output()?;
    if out.status.success() {
        return Ok(());
    }
    Err(std::io::Error::other(format!("open: {}", String::from_utf8_lossy(&out.stderr).trim())))
}

/// [`swap_and_launch`] over given paths; `launch` starts the swapped-in app.
pub fn swap_and_launch_with(
    store: &Path,
    staged: &Staged,
    layout: Layout,
    target: &Path,
    current: &str,
    pid: u32,
    launch: &mut dyn FnMut(&Path, u32) -> std::io::Result<Option<Child>>,
) -> Result<Swapped, UpdateError> {
    if !release::is_newer(&staged.version, current) {
        return Err(UpdateError::new(Reason::BadRelease, format!("v{} is not newer than {current}", staged.version)));
    }
    let Some(from) = staged.full_path(store).filter(|p| p.exists()) else {
        return Err(UpdateError::new(Reason::Content, format!("{:?} is gone, or not below the store", staged.path)));
    };
    let lock = UpdateLock::acquire(store)?;
    let plan = plan(layout, target, &from, current, &staged.version, pid);
    // The note the new app turns into its mark (it learns `from` from it).
    let note = Applied { from: current.to_string(), to: staged.version.clone(), started_ms: 0 };
    UpdateCheck::change(store, |s| s.applied = Some(note))
        .map_err(|e| UpdateError::new(Reason::Swap(format!("{e:#}")), "writing update.json"))?;
    let forget = || {
        UpdateCheck::change(store, |s| s.applied = None).ok();
    };
    if let Err(e) = execute(&plan) {
        forget();
        return Err(e);
    }
    let launched_ms = now_ms();
    match launch(&plan.target, pid) {
        Ok(child) => Ok(Swapped { plan, to: staged.version.clone(), launched_ms, child, _lock: Some(lock) }),
        Err(e) => {
            let undone = undo(&plan);
            forget();
            Err(undone.err().unwrap_or_else(|| UpdateError::new(Reason::NotStarted, format!("starting it: {e}"))))
        }
    }
}

/// What the start-up step did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartupNote {
    /// Show `v{새}로 업데이트했어요.` (with `바뀐 점 보기`) once: this app is the new version of an
    /// update that just happened.
    pub updated_to: Option<String>,
    /// Leftovers that could not be removed (an old exe still running): tried at the next start.
    pub not_removed: Vec<PathBuf>,
}

/// The start-up step, after the window opened (4.5 steps 3–4 and the last bullet): reads and clears
/// the mark, drops a stale `staged` (6) and removes the update's leftovers. `after_update` is
/// [`after_update_pid`]. Touches the disk: off the UI thread is better, but it is quick.
pub fn on_startup(store: &Path, after_update: Option<u32>) -> StartupNote {
    let platform = Platform::current();
    let layout = if platform.os == Os::Mac { Layout::Bundle } else { Layout::File };
    let target = std::env::current_exe()
        .ok()
        .map(|exe| std::fs::canonicalize(&exe).unwrap_or(exe))
        .filter(|exe| !super::platform::built_from_source(platform, exe))
        .and_then(|exe| update_target(platform, &exe));
    on_startup_with(store, target.as_deref().map(|t| (t, layout)), APP_VERSION, after_update.is_some())
}

pub fn on_startup_with(
    store: &Path,
    target: Option<(&Path, Layout)>,
    current: &str,
    after_update: bool,
) -> StartupNote {
    let mut note = StartupNote::default();
    let mut state = UpdateCheck::load(store);
    let before = state.clone();
    if let Some(applied) = state.applied.take()
        && applied.to == current
        && applied.started_ms > 0
    {
        note.updated_to = Some(current.to_string());
    }
    if after_update {
        state.staged = None;
    }
    state.drop_stale_staged(store, current);
    // Another window is downloading or swapping: its files stay.
    let busy = match lock_seen(&updates_dir(store).join(".lock")) {
        LockSeen::Held(Some(pid)) => pid != std::process::id(),
        // Young and without its pid yet: someone's, on its way in.
        LockSeen::Held(None) => true,
        LockSeen::Gone | LockSeen::Stale(_) => false,
    };
    if state.staged.is_none() && !busy {
        if let Some((target, layout)) = target {
            note.not_removed.extend(remove_leftovers(target, layout));
        }
        let updates = updates_dir(store);
        if updates.exists() && std::fs::remove_dir_all(&updates).is_err() {
            note.not_removed.push(updates);
        }
    }
    if state != before {
        state.save(store).ok();
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wovi-after-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// A Windows-shaped app folder `D` with the running `ai-graph.exe` (0.3.1), and a staged 0.4.0.
    fn setup(name: &str) -> (PathBuf, PathBuf, Staged) {
        let root = temp(name);
        let store = root.join("store");
        let d = root.join("D");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("ai-graph.exe"), "0.3.1").unwrap();
        std::fs::create_dir_all(store.join("updates/v0.4.0/app")).unwrap();
        std::fs::write(store.join("updates/v0.4.0/app/wovi.exe"), "0.4.0").unwrap();
        let staged = Staged { version: "0.4.0".into(), path: "updates/v0.4.0/app/wovi.exe".into() };
        UpdateCheck::change(&store, |s| s.staged = Some(staged.clone())).unwrap();
        (root, store, staged)
    }

    /// 8.11a: no mark, rolled back with `.bad`; a mark, kept.
    #[test]
    fn a_new_app_that_does_not_mark_its_start_is_rolled_back() {
        let (root, store, staged) = setup("rollback");
        let d = root.join("D");
        let mut launched = Vec::new();
        let mut swapped = swap_and_launch_with(
            &store,
            &staged,
            Layout::File,
            &d.join("ai-graph.exe"),
            "0.3.1",
            42,
            &mut |exe, pid| {
                launched.push((exe.to_path_buf(), pid));
                Ok(None)
            },
        )
        .unwrap();
        assert_eq!(launched, [(d.join("ai-graph.exe"), 42)], "the new app keeps E's name");
        assert_eq!(std::fs::read_to_string(d.join("ai-graph.exe")).unwrap(), "0.4.0");
        assert_eq!(UpdateCheck::load(&store).applied.unwrap().started_ms, 0, "only the note so far");
        assert!(UpdateLock::acquire(&store).is_err(), "held until it ends");
        assert!(!swapped.wait_started(&store, Duration::from_millis(300)));
        let err = swapped.roll_back(&store);
        assert_eq!(err.text(), "새 버전이 켜지지 않아 이전 버전으로 돌아왔어요");
        assert_eq!(names(&d), ["ai-graph.exe", "ai-graph.exe.bad-0.4.0"]);
        assert_eq!(std::fs::read_to_string(d.join("ai-graph.exe")).unwrap(), "0.3.1");
        let state = UpdateCheck::load(&store);
        assert_eq!((state.staged, state.applied), (None, None));
        assert!(!store.join("updates/.lock").exists(), "let go");

        // The next start removes the `.bad` and `updates/`.
        let note = on_startup_with(&store, Some((&d.join("ai-graph.exe"), Layout::File)), "0.3.1", false);
        assert_eq!(note, StartupNote::default());
        assert_eq!(names(&d), ["ai-graph.exe"]);
        assert!(!store.join("updates").exists());
        std::fs::remove_dir_all(&root).ok();

        let (root, store, staged) = setup("marked");
        let d = root.join("D");
        let mut swapped =
            swap_and_launch_with(&store, &staged, Layout::File, &d.join("ai-graph.exe"), "0.3.1", 42, &mut |_, _| {
                Ok(None)
            })
            .unwrap();
        // What the new app does first.
        mark_started(&store, "0.4.0", swapped.launched_ms + 5).unwrap();
        assert_eq!(UpdateCheck::load(&store).applied.unwrap().from, "0.3.1");
        assert!(swapped.wait_started(&store, Duration::from_secs(2)));
        assert!(wait_for_started(&store, "0.4.0", swapped.launched_ms, Duration::ZERO));
        assert!(!wait_for_started(&store, "0.4.0", swapped.launched_ms + 10, Duration::ZERO), "an older mark");
        assert_eq!(names(&d), ["ai-graph.exe", "ai-graph.exe.old-0.3.1"]);
        drop(swapped);

        // The new app's start-up: one "업데이트했어요", the old exe and the download are removed.
        let note = on_startup_with(&store, Some((&d.join("ai-graph.exe"), Layout::File)), "0.4.0", true);
        assert_eq!(note.updated_to.as_deref(), Some("0.4.0"));
        assert_eq!(names(&d), ["ai-graph.exe"]);
        assert!(!store.join("updates").exists());
        let state = UpdateCheck::load(&store);
        assert_eq!((state.staged, state.applied), (None, None));
        let again = on_startup_with(&store, Some((&d.join("ai-graph.exe"), Layout::File)), "0.4.0", false);
        assert_eq!(again.updated_to, None, "only once");
        std::fs::remove_dir_all(&root).ok();
    }

    /// 8.1 at the last step, and a failed launch puts the old app back.
    #[test]
    fn a_swap_refuses_an_older_version_and_undoes_a_failed_launch() {
        let (root, store, staged) = setup("refuse");
        let d = root.join("D");
        let target = d.join("ai-graph.exe");
        for current in ["0.4.0", "0.5.0"] {
            let err = swap_and_launch_with(&store, &staged, Layout::File, &target, current, 42, &mut |_, _| Ok(None))
                .unwrap_err();
            assert_eq!(err.reason, Reason::BadRelease);
        }
        assert_eq!(names(&d), ["ai-graph.exe"]);
        let err = swap_and_launch_with(&store, &staged, Layout::File, &target, "0.3.1", 42, &mut |_, _| {
            Err(std::io::Error::other("bad exe"))
        })
        .unwrap_err();
        assert_eq!(err.reason, Reason::NotStarted);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "0.3.1");
        assert_eq!(names(&d), ["ai-graph.exe", "ai-graph.exe.bad-0.4.0"]);
        assert_eq!(UpdateCheck::load(&store).applied, None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// 4.3 over a temporary `P`: the running bundle is renamed aside, the new one takes its name,
    /// `open -n` gives no child, so only the mark tells; no mark, the old bundle is put back.
    #[test]
    fn a_mac_bundle_swap_waits_for_the_mark_and_rolls_back_without_it() {
        for marked in [false, true] {
            let root = temp(&format!("mac-{marked}"));
            let store = root.join("store");
            let p = root.join("P");
            std::fs::create_dir_all(p.join("Wovi.app/Contents/MacOS")).unwrap();
            std::fs::write(p.join("Wovi.app/Contents/MacOS/wovi"), "0.3.1").unwrap();
            std::fs::create_dir_all(store.join("updates/v0.4.0/app/Wovi.app/Contents/MacOS")).unwrap();
            std::fs::write(store.join("updates/v0.4.0/app/Wovi.app/Contents/MacOS/wovi"), "0.4.0").unwrap();
            let staged = Staged { version: "0.4.0".into(), path: "updates/v0.4.0/app/Wovi.app".into() };
            UpdateCheck::change(&store, |s| s.staged = Some(staged.clone())).unwrap();
            let target = p.join("Wovi.app");
            let mut launched = Vec::new();
            let mut swapped =
                swap_and_launch_with(&store, &staged, Layout::Bundle, &target, "0.3.1", 42, &mut |app, pid| {
                    launched.push(open_args(app, pid));
                    Ok(None)
                })
                .unwrap();
            let args: Vec<std::ffi::OsString> =
                vec!["-n".into(), target.clone().into(), "--args".into(), "--after-update".into(), "42".into()];
            assert_eq!(launched, [args], "open -n T --args --after-update {{pid}}");
            assert_eq!(names(&p), [".Wovi.app.old-0.3.1", "Wovi.app"]);
            assert_eq!(std::fs::read_to_string(target.join("Contents/MacOS/wovi")).unwrap(), "0.4.0");
            if marked {
                mark_started(&store, "0.4.0", swapped.launched_ms + 5).unwrap();
                assert!(swapped.wait_started(&store, Duration::from_secs(2)));
                drop(swapped);
                let note = on_startup_with(&store, Some((&target, Layout::Bundle)), "0.4.0", true);
                assert_eq!(note.updated_to.as_deref(), Some("0.4.0"));
                assert_eq!(names(&p), ["Wovi.app"], "the .old bundle is removed by the new app");
            } else {
                assert!(!swapped.wait_started(&store, Duration::from_millis(300)), "no child: waits for the mark");
                let err = swapped.roll_back(&store);
                assert_eq!(err.reason, Reason::NotStarted);
                assert_eq!(names(&p), [".Wovi.app.bad-0.4.0", "Wovi.app"]);
                assert_eq!(std::fs::read_to_string(target.join("Contents/MacOS/wovi")).unwrap(), "0.3.1");
            }
            std::fs::remove_dir_all(&root).ok();
        }
    }

    #[test]
    fn finder_shows_the_new_bundle_and_the_apps_folder() {
        let (reveal, open) = finder_args(Path::new("/s/updates/v0.4.0/app/Wovi.app"), Path::new("/Applications"));
        assert_eq!(reveal, ["-R", "/s/updates/v0.4.0/app/Wovi.app"].map(std::ffi::OsString::from));
        assert_eq!(open, ["/Applications"].map(std::ffi::OsString::from));
        assert!(PRIVACY_SETTINGS.starts_with("x-apple.systempreferences:com.apple.preference.security"));
    }

    /// 8.11: the start-up cleanup without `--after-update`, and only when nothing is staged.
    #[test]
    fn start_up_removes_leftovers_only_when_nothing_newer_waits() {
        let (root, store, _) = setup("startup");
        let d = root.join("D");
        for f in ["ai-graph.exe.old-0.3.1", "ai-graph.exe.new", "x.old", "notes.old", "other.exe.old-1"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let target = d.join("ai-graph.exe");
        // 0.4.0 is staged and newer than 0.3.1: kept, nothing removed.
        let note = on_startup_with(&store, Some((&target, Layout::File)), "0.3.1", false);
        assert_eq!(note, StartupNote::default());
        assert!(store.join("updates/v0.4.0/app/wovi.exe").exists());
        assert_eq!(names(&d).len(), 6);
        // Replaced by hand with 0.4.0: the same clean-up.
        on_startup_with(&store, Some((&target, Layout::File)), "0.4.0", false);
        assert_eq!(UpdateCheck::load(&store).staged, None);
        assert!(!store.join("updates").exists());
        assert_eq!(names(&d), ["ai-graph.exe", "notes.old", "other.exe.old-1", "x.old"]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// The mark is tried again when `update.json` can't be written for a moment, and gives up
    /// after the tries.
    #[test]
    fn the_start_mark_is_tried_again() {
        let store = temp("mark-retry");
        // `update.json` can't replace a folder of that name, until it goes.
        std::fs::create_dir_all(UpdateCheck::path(&store).join("x")).unwrap();
        let blocker = UpdateCheck::path(&store);
        let started = Instant::now();
        assert!(mark_started_retried(&store, "0.4.0", 7, 3, Duration::from_millis(20)).is_err());
        assert!(started.elapsed() >= Duration::from_millis(40), "waited between tries");
        let freed = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            std::fs::remove_dir_all(&blocker).unwrap();
        });
        mark_started_retried(&store, "0.4.0", 7, MARK_TRIES, MARK_RETRY_DELAY).unwrap();
        freed.join().unwrap();
        let applied = UpdateCheck::load(&store).applied.unwrap();
        assert_eq!((applied.to.as_str(), applied.started_ms), ("0.4.0", 7));
        std::fs::remove_dir_all(&store).ok();
    }

    /// 2.3: a plain restart keeps the folder and `--remote`, never `--after-update`.
    #[test]
    fn a_restart_keeps_the_arguments_but_not_the_update_mark() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(relaunch_args(&args(&[])), args(&[]));
        assert_eq!(
            relaunch_args(&args(&["--remote", "me@box", "--after-update", "42", "/work"])),
            args(&["--remote", "me@box", "/work"])
        );
        assert_eq!(relaunch_args(&args(&["/work", "--after-update"])), args(&["/work"]));
    }

    #[test]
    fn waits_for_an_old_process_to_end() {
        let mut child = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit"]).spawn().unwrap()
        } else {
            Command::new("true").spawn().unwrap()
        };
        let pid = child.id();
        child.wait().unwrap();
        assert!(wait_for_exit(pid, Duration::from_secs(1)));
        assert!(!wait_for_exit(std::process::id(), Duration::from_millis(150)));
    }
}
