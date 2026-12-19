//! Downloading the release file (docs/app-update-spec.md 4.1): the lock, `curl` into `.part` with
//! progress and cancel, then the size and SHA-256.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::error::{Reason, UpdateError};
use super::platform::{tool, tool_command};
use super::release_info::{Asset, curl_reason, parse_http_code};
use crate::release;

/// `<store>/updates`.
pub fn updates_dir(store: &Path) -> PathBuf {
    store.join("updates")
}

/// What [`super::prepare_update`] is doing, for the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Not started yet (taking the lock, asking for the release).
    Starting,
    /// `v{새} 받는 중… {받은} / {전체} MB`.
    Downloading,
    /// `받은 파일을 확인하는 중…`.
    Verifying,
}

/// Shared with the screen, which reads it every frame or on a timer while a download runs.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
    stage: AtomicU8,
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes downloaded so far (the `.part` file's size, read every 0.5 s).
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    /// The release file's size; 0 until known.
    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    pub fn stage(&self) -> Stage {
        match self.stage.load(Ordering::Relaxed) {
            1 => Stage::Downloading,
            2 => Stage::Verifying,
            _ => Stage::Starting,
        }
    }

    pub(crate) fn set_stage(&self, stage: Stage) {
        let n = match stage {
            Stage::Starting => 0,
            Stage::Downloading => 1,
            Stage::Verifying => 2,
        };
        self.stage.store(n, Ordering::Relaxed);
    }

    pub(crate) fn set(&self, done: u64, total: u64) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }
}

/// `<store>/updates/.lock`, held from the download to the swap. Holds this process's pid; one
/// whose pid is gone is stale and taken over. Removed when dropped.
#[derive(Debug)]
pub struct UpdateLock {
    path: PathBuf,
    pid: u32,
}

/// A lock without a pid in it (empty, unreadable, not a number) younger than this may be one on
/// its way in from an older build that wrote the pid after creating the file: it counts as held.
pub(crate) const LOCK_UNREAD_GRACE: Duration = Duration::from_secs(5);

/// What is in the lock file another window left.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LockSeen {
    /// Gone meanwhile: try again.
    Gone,
    /// Its process runs (`Some`), or it is too young to say (`None`).
    Held(Option<u32>),
    /// Its process is gone, or it never got a pid and is old: taken over if it still says this.
    Stale(Vec<u8>),
}

/// Reads the lock at `path` as [`UpdateLock::acquire`] judges it.
pub(crate) fn lock_seen(path: &Path) -> LockSeen {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LockSeen::Gone,
        Err(_) => None,
    };
    let pid = bytes.as_deref().and_then(|b| std::str::from_utf8(b).ok()).and_then(|s| s.trim().parse::<u32>().ok());
    match (pid, bytes) {
        (Some(pid), _) if crate::runtime::pid_alive(pid) => LockSeen::Held(Some(pid)),
        (Some(_), Some(bytes)) => LockSeen::Stale(bytes),
        (_, bytes) => {
            let age = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            match (bytes, age) {
                (Some(bytes), Some(age)) if age >= LOCK_UNREAD_GRACE => LockSeen::Stale(bytes),
                // Young, or its bytes or age can't be read: not taken over.
                _ => LockSeen::Held(None),
            }
        }
    }
}

impl UpdateLock {
    pub fn acquire(store: &Path) -> Result<Self, UpdateError> {
        Self::acquire_as(store, std::process::id())
    }

    /// The pid is written whole to a file of its own first, then that file gets the lock's name
    /// with `hard_link`, which fails when the name is taken: another window never sees a lock
    /// without its pid.
    pub(crate) fn acquire_as(store: &Path, pid: u32) -> Result<Self, UpdateError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = updates_dir(store);
        std::fs::create_dir_all(&dir).map_err(|e| UpdateError::io(Reason::Interrupted, "updates folder", &e))?;
        let path = dir.join(".lock");
        let tmp = dir.join(format!(".lock-{pid}-{}.tmp", NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&tmp, pid.to_string())
            .map_err(|e| UpdateError::io(Reason::Interrupted, "writing the lock", &e))?;
        let got = Self::link_lock(&tmp, &path, pid);
        std::fs::remove_file(&tmp).ok();
        got
    }

    fn link_lock(tmp: &Path, path: &Path, pid: u32) -> Result<Self, UpdateError> {
        for _ in 0..3 {
            match std::fs::hard_link(tmp, path) {
                Ok(()) => return Ok(Self { path: path.to_path_buf(), pid }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match lock_seen(path) {
                    LockSeen::Gone => {}
                    LockSeen::Held(holder) => {
                        let who = holder.map_or("a window".to_string(), |p| format!("pid {p}"));
                        return Err(UpdateError::new(Reason::Busy, format!("{who} holds {}", path.display())));
                    }
                    // Removed only if it still says the same: another window may have taken it over
                    // meanwhile, and its new lock stays.
                    LockSeen::Stale(stale) => {
                        if std::fs::read(path).is_ok_and(|now| now == stale) {
                            std::fs::remove_file(path).ok();
                        }
                    }
                },
                // A disk without hard links: the file is made with the name, the pid right after.
                Err(_) => return Self::create_lock(path, pid),
            }
        }
        Err(UpdateError::new(Reason::Busy, format!("{} keeps coming back", path.display())))
    }

    fn create_lock(path: &Path, pid: u32) -> Result<Self, UpdateError> {
        use std::io::Write as _;
        match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => {
                file.write_all(pid.to_string().as_bytes())
                    .map_err(|e| UpdateError::io(Reason::Interrupted, "writing the lock", &e))?;
                Ok(Self { path: path.to_path_buf(), pid })
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(UpdateError::new(Reason::Busy, format!("{} is there", path.display())))
            }
            Err(e) => Err(UpdateError::io(Reason::Interrupted, "taking the lock", &e)),
        }
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        // Only ours: a stale lock may have been taken over by another window meanwhile.
        if lock_holder(&self.path) == Some(self.pid) {
            std::fs::remove_file(&self.path).ok();
        }
    }
}

/// The pid written in a lock file.
pub(crate) fn lock_holder(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The `curl` arguments for one release file (4.1). `-s`, not a progress bar: the progress is the
/// `.part` file's size. `-w '%{http_code}'` splits the failures into table 5's reasons.
/// `--max-filesize {size}`: a server that says the file is bigger than the release's is not read
/// (one that doesn't say is stopped by [`over_size`]).
pub fn download_args(url: &str, part: &Path, size: u64) -> Vec<String> {
    let mut args: Vec<String> = ["-fsSL", "--connect-timeout", "8", "--max-time", "900", "-w", "%{http_code}"]
        .into_iter()
        .map(String::from)
        .collect();
    args.extend(["--max-filesize".to_string(), size.to_string(), "-o".to_string(), part.display().to_string()]);
    args.extend(["--".to_string(), url.to_string()]);
    args
}

/// curl's exit code for `--max-filesize`.
const CURL_TOO_LARGE: i32 = 63;

/// The download is stopped when the `.part` file holds more than the release's `size`.
pub fn over_size(done: u64, size: u64) -> bool {
    done > size
}

fn too_big(done: u64, size: u64) -> UpdateError {
    UpdateError::new(Reason::Mismatch, format!("more than {size} bytes ({done} so far), the release says {size}"))
}

/// Downloads `asset` into `dir/{name}`: first as `{name}.part`, kept only when its size and
/// SHA-256 match. Cancelling kills curl and removes the `.part`.
pub fn download(asset: &Asset, dir: &Path, progress: &Progress, cancel: &AtomicBool) -> Result<PathBuf, UpdateError> {
    let sha256 = asset.sha256().ok_or_else(|| UpdateError::new(Reason::BadRelease, "no SHA-256"))?;
    if asset.name.is_empty() || asset.name.contains(['/', '\\']) || asset.name.starts_with('.') {
        return Err(UpdateError::new(Reason::BadRelease, format!("file name {:?}", asset.name)));
    }
    let part = dir.join(format!("{}.part", asset.name));
    let done = dir.join(&asset.name);
    progress.set(0, asset.size);
    progress.set_stage(super::Stage::Downloading);
    let result = run_curl(&asset.url, &part, asset.size, progress, cancel)
        .and_then(|()| {
            progress.set_stage(super::Stage::Verifying);
            verify_file(&part, asset.size, &sha256)
        })
        .and_then(|()| std::fs::rename(&part, &done).map_err(|e| UpdateError::io(Reason::Interrupted, "renaming", &e)));
    if result.is_err() {
        std::fs::remove_file(&part).ok();
    }
    result.map(|()| done)
}

fn run_curl(url: &str, part: &Path, total: u64, progress: &Progress, cancel: &AtomicBool) -> Result<(), UpdateError> {
    let mut cmd = tool_command(tool("curl"));
    cmd.args(download_args(url, part, total)).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| UpdateError::new(Reason::Interrupted, format!("running curl: {e}")))?;
    let read = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = String::new();
            if let Some(mut p) = pipe {
                p.read_to_string(&mut out).ok();
            }
            out
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let mut last_size = Instant::now() - Duration::from_secs(1);
    let status = loop {
        let mut stop = cancel.load(Ordering::Relaxed).then(UpdateError::cancelled);
        if stop.is_none() && last_size.elapsed() >= Duration::from_millis(500) {
            last_size = Instant::now();
            let done = std::fs::metadata(part).map_or(0, |m| m.len());
            progress.set(done.min(total), total);
            // More than the release's file: not it, whatever comes next.
            stop = over_size(done, total).then(|| too_big(done, total));
        }
        if let Some(e) = stop {
            child.kill().ok();
            child.wait().ok();
            stdout.join().ok();
            stderr.join().ok();
            return Err(e);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                child.kill().ok();
                child.wait().ok();
                return Err(UpdateError::new(Reason::Interrupted, format!("waiting for curl: {e}")));
            }
        }
    };
    let http = parse_http_code(&stdout.join().unwrap_or_default());
    let detail = stderr.join().unwrap_or_default();
    let done = std::fs::metadata(part).map_or(0, |m| m.len());
    progress.set(done.min(total), total);
    if over_size(done, total) || status.code() == Some(CURL_TOO_LARGE) {
        return Err(too_big(done, total));
    }
    if status.success() && http.is_some_and(|c| (200..300).contains(&c)) {
        return Ok(());
    }
    let code = status.code().map_or("-".to_string(), |c| c.to_string());
    let http_text = http.map_or("-".to_string(), |c| c.to_string());
    Err(UpdateError::new(
        curl_reason(status.code(), http, true),
        format!("curl exit {code}, HTTP {http_text}: {} ({url})", detail.trim()),
    ))
}

/// 4.1's last step: the size and the SHA-256 must be the release's.
pub fn verify_file(path: &Path, size: u64, sha256: &str) -> Result<(), UpdateError> {
    let len = std::fs::metadata(path).map_err(|e| UpdateError::new(Reason::Mismatch, e.to_string()))?.len();
    if len != size {
        return Err(UpdateError::new(Reason::Mismatch, format!("{len} bytes, the release says {size}")));
    }
    let got = release::file_sha256(path).map_err(|e| UpdateError::new(Reason::Mismatch, format!("{e:#}")))?;
    if !got.eq_ignore_ascii_case(sha256) {
        return Err(UpdateError::new(Reason::Mismatch, format!("SHA-256 {got}, the release says {sha256}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wovi-dl-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 8.4.
    #[test]
    fn a_file_must_have_the_size_and_the_sha256_of_the_release() {
        let dir = temp("verify");
        let file = dir.join("f");
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(verify_file(&file, 4, ABC).unwrap_err().reason, Reason::Mismatch);
        let other = "0".repeat(64);
        assert_eq!(verify_file(&file, 3, &other).unwrap_err().reason, Reason::Mismatch);
        verify_file(&file, 3, ABC).unwrap();
        verify_file(&file, 3, &ABC.to_uppercase()).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 8.3a (the command half).
    #[test]
    fn curl_is_called_quietly_and_writes_the_http_status() {
        let args = download_args("https://x/y.zip", Path::new("y.zip.part"), 1234);
        let joined = args.join(" ");
        assert!(joined.starts_with("-fsSL --connect-timeout 8 --max-time 900 -w %{http_code}"), "{joined}");
        assert!(joined.contains(" --max-filesize 1234 -o y.zip.part "), "{joined}");
        assert!(joined.ends_with("-- https://x/y.zip"));
    }

    /// A file that grows past the release's size is stopped, whatever the server said first.
    #[test]
    fn a_download_bigger_than_the_release_is_stopped() {
        assert!(!over_size(0, 10));
        assert!(!over_size(10, 10), "exactly the release's size");
        assert!(over_size(11, 10));
        assert!(over_size(1, 0));
        let e = too_big(11, 10);
        assert_eq!(e.reason, Reason::Mismatch);
        assert_eq!(e.text(), "받은 파일이 릴리스와 달라요");
    }

    fn set_age(path: &Path, age: Duration) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() - age).unwrap();
    }

    /// The lock is made whole (pid first, then the name), an empty or unreadable one is someone's on
    /// its way in for a few seconds, and a stale one is removed only while it still says the same.
    #[test]
    fn a_lock_is_never_seen_without_its_pid_and_a_young_empty_one_is_held() {
        let store = temp("lock-race");
        let lock = store.join("updates/.lock");
        let held = UpdateLock::acquire_as(&store, std::process::id()).unwrap();
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), std::process::id().to_string());
        let left: Vec<String> = std::fs::read_dir(store.join("updates"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, [".lock"], "no temporary file left");
        drop(held);

        // Empty (an older build between creating and writing it): held while young, then stale.
        std::fs::write(&lock, "").unwrap();
        assert_eq!(lock_seen(&lock), LockSeen::Held(None));
        assert_eq!(UpdateLock::acquire(&store).unwrap_err().reason, Reason::Busy);
        assert_eq!(std::fs::read(&lock).unwrap(), b"", "not taken over");
        set_age(&lock, LOCK_UNREAD_GRACE + Duration::from_secs(1));
        assert_eq!(lock_seen(&lock), LockSeen::Stale(Vec::new()));
        drop(UpdateLock::acquire(&store).unwrap());

        // Garbage: the same.
        std::fs::write(&lock, "garbage").unwrap();
        assert_eq!(UpdateLock::acquire(&store).unwrap_err().reason, Reason::Busy);
        set_age(&lock, LOCK_UNREAD_GRACE * 2);
        drop(UpdateLock::acquire(&store).unwrap());

        // A dead pid is stale at once; a live one (this test) is held, whatever its age.
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd").args(["/C", "exit"]).spawn().unwrap()
        } else {
            std::process::Command::new("true").spawn().unwrap()
        };
        let dead = child.id();
        child.wait().unwrap();
        std::fs::write(&lock, dead.to_string()).unwrap();
        assert_eq!(lock_seen(&lock), LockSeen::Stale(dead.to_string().into_bytes()));
        std::fs::write(&lock, std::process::id().to_string()).unwrap();
        set_age(&lock, LOCK_UNREAD_GRACE * 2);
        assert_eq!(lock_seen(&lock), LockSeen::Held(Some(std::process::id())));
        std::fs::remove_file(&lock).unwrap();
        assert_eq!(lock_seen(&lock), LockSeen::Gone);
        std::fs::remove_dir_all(&store).ok();
    }

    /// Many takers at once: exactly one gets it each round, and never one without the pid in it.
    #[test]
    fn only_one_of_many_takers_gets_the_lock() {
        let store = temp("lock-many");
        for _ in 0..5 {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
            let takers: Vec<_> = (0..8)
                .map(|_| {
                    let (store, barrier) = (store.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        UpdateLock::acquire(&store).ok()
                    })
                })
                .collect();
            let got: Vec<UpdateLock> = takers.into_iter().filter_map(|t| t.join().unwrap()).collect();
            assert_eq!(got.len(), 1, "one taker");
            assert_eq!(lock_holder(&store.join("updates/.lock")), Some(std::process::id()));
            drop(got);
            assert!(!store.join("updates/.lock").exists());
        }
        std::fs::remove_dir_all(&store).ok();
    }

    /// 8.11b.
    #[test]
    fn a_lock_held_by_a_live_process_stops_and_a_dead_ones_is_taken_over() {
        let store = temp("lock");
        let held = UpdateLock::acquire(&store).unwrap();
        assert_eq!(lock_holder(&store.join("updates/.lock")), Some(std::process::id()));
        let busy = UpdateLock::acquire(&store).unwrap_err();
        assert_eq!(busy.reason, Reason::Busy);
        assert_eq!(busy.text(), "다른 Wovi 창이 업데이트하는 중이에요");
        drop(held);
        assert!(!store.join("updates/.lock").exists(), "let go");

        // A process that has ended.
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd").args(["/C", "exit"]).spawn().unwrap()
        } else {
            std::process::Command::new("true").spawn().unwrap()
        };
        let dead = child.id();
        child.wait().unwrap();
        std::fs::write(store.join("updates/.lock"), dead.to_string()).unwrap();
        let taken = UpdateLock::acquire(&store).unwrap();
        assert_eq!(lock_holder(&store.join("updates/.lock")), Some(std::process::id()));
        drop(taken);
        std::fs::remove_dir_all(&store).ok();
    }
}
