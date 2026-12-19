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

impl UpdateLock {
    pub fn acquire(store: &Path) -> Result<Self, UpdateError> {
        Self::acquire_as(store, std::process::id())
    }

    pub(crate) fn acquire_as(store: &Path, pid: u32) -> Result<Self, UpdateError> {
        let dir = updates_dir(store);
        std::fs::create_dir_all(&dir).map_err(|e| UpdateError::io(Reason::Interrupted, "updates folder", &e))?;
        let path = dir.join(".lock");
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    use std::io::Write as _;
                    file.write_all(pid.to_string().as_bytes())
                        .map_err(|e| UpdateError::io(Reason::Interrupted, "writing the lock", &e))?;
                    return Ok(Self { path, pid });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Some(holder) = lock_holder(&path).filter(|p| crate::runtime::pid_alive(*p)) {
                        return Err(UpdateError::new(Reason::Busy, format!("pid {holder} holds {}", path.display())));
                    }
                    // Stale: its process is gone (or it never got its pid written).
                    std::fs::remove_file(&path).ok();
                }
                Err(e) => return Err(UpdateError::io(Reason::Interrupted, "taking the lock", &e)),
            }
        }
        Err(UpdateError::new(Reason::Busy, format!("{} keeps coming back", path.display())))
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
pub fn download_args(url: &str, part: &Path) -> Vec<String> {
    let mut args: Vec<String> = ["-fsSL", "--connect-timeout", "8", "--max-time", "900", "-w", "%{http_code}", "-o"]
        .into_iter()
        .map(String::from)
        .collect();
    args.push(part.display().to_string());
    args.extend(["--".to_string(), url.to_string()]);
    args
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
    cmd.args(download_args(url, part)).stdout(Stdio::piped()).stderr(Stdio::piped());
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
        if cancel.load(Ordering::Relaxed) {
            child.kill().ok();
            child.wait().ok();
            stdout.join().ok();
            stderr.join().ok();
            return Err(UpdateError::cancelled());
        }
        if last_size.elapsed() >= Duration::from_millis(500) {
            last_size = Instant::now();
            progress.set(std::fs::metadata(part).map_or(0, |m| m.len()), total);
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
    progress.set(std::fs::metadata(part).map_or(0, |m| m.len()), total);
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
        let args = download_args("https://x/y.zip", Path::new("y.zip.part"));
        let joined = args.join(" ");
        assert!(joined.starts_with("-fsSL --connect-timeout 8 --max-time 900 -w %{http_code} -o y.zip.part"));
        assert!(joined.ends_with("-- https://x/y.zip"));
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
        std::fs::write(store.join("updates/.lock"), "garbage").unwrap();
        drop(UpdateLock::acquire(&store).unwrap());
        std::fs::remove_dir_all(&store).ok();
    }
}
