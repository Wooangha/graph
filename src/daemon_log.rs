//! The backend's log, `<store root>/daemon.log`, and the run before it, `daemon.log.1`.
//!
//! A daemon the app starts has its stdout and stderr redirected to the file. One started by hand
//! in a terminal prints there and appends to the file itself (see [`attach`]).

use std::io::{IsTerminal as _, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FILE: &str = "daemon.log";
const PREVIOUS: &str = "daemon.log.1";
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const APP_FILE: &str = "app.log";
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const APP_PREVIOUS: &str = "app.log.1";
/// The previous log keeps at most this much of its end.
const MAX_BYTES: u64 = 1024 * 1024;
/// How far back [`tail`] looks in each file.
const MAX_TAIL_BYTES: u64 = 128 * 1024;

/// Set when this process writes the file itself.
static APPEND_TO: OnceLock<PathBuf> = OnceLock::new();

pub fn path(root: &Path) -> PathBuf {
    root.join(FILE)
}

/// Moves the log out of the way before a new daemon starts one, so a crash can still be read.
pub fn rotate(root: &Path) {
    rotate_capped(root, MAX_BYTES);
}

fn rotate_capped(root: &Path, max: u64) {
    let (log, previous) = (path(root), root.join(PREVIOUS));
    match std::fs::metadata(&log).map(|m| m.len()) {
        Ok(0) | Err(_) => {}
        Ok(len) if len <= max && std::fs::rename(&log, &previous).is_ok() => {}
        // Too long, or still open somewhere: keep a copy of its end.
        Ok(_) => {
            if std::fs::write(&previous, read_tail(&log, max)).is_ok() {
                std::fs::remove_file(&log).ok();
            }
        }
    }
}

/// Makes [`line`] also write to the file, but only when stderr is a terminal: a redirected one
/// already goes to the file (or where the user wants it).
pub fn attach(root: &Path) {
    if !std::io::stderr().is_terminal() {
        return;
    }
    rotate(root);
    APPEND_TO.set(path(root)).ok();
    // A panic message goes to the terminal only.
    let show = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        show(info);
        append(&with_newline(&stamped(&info.to_string())));
    }));
}

/// Makes [`line`] also write to `app.log`: the desktop app's own messages, as an app started from a
/// menu or the Dock has no stderr anyone sees. Kept over runs; a long one becomes `app.log.1`.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn attach_app(root: &Path) {
    let log = root.join(APP_FILE);
    if std::fs::metadata(&log).is_ok_and(|m| m.len() > MAX_BYTES) {
        std::fs::rename(&log, root.join(APP_PREVIOUS)).ok();
    }
    APPEND_TO.set(log).ok();
}

/// Logs one message of the daemon, or of the app after [`attach_app`].
pub fn line(message: &str) {
    let text = stamped(message);
    // Not `eprintln!`: it panics once the terminal is closed, which is one way to be stopped.
    writeln!(std::io::stderr(), "{text}").ok();
    append(&with_newline(&text));
}

/// Shows `text` to whoever started the daemon in a terminal, if that is still there.
pub fn show(text: &str) {
    writeln!(std::io::stdout(), "{text}").ok();
}

fn with_newline(text: &str) -> String {
    format!("{text}\n")
}

fn append(text: &str) {
    if let Some(path) = APPEND_TO.get() {
        append_to(path, text);
    }
}

fn append_to(path: &Path, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        f.write_all(text.as_bytes()).ok();
    }
}

/// Every line gets the time, also those of a message with several.
fn stamped(message: &str) -> String {
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    message.trim_end().lines().map(|l| format!("{now} {l}")).collect::<Vec<_>>().join("\n")
}

/// The last `lines` lines without secrets. When the current run has fewer, the end of the run
/// before it comes first: after a crash that is where the reason is.
pub fn tail(root: &Path, lines: usize) -> String {
    let current = read_tail(&path(root), MAX_TAIL_BYTES);
    let mut out: Vec<&str> = current.lines().rev().take(lines).collect();
    let previous = if out.len() < lines { read_tail(&root.join(PREVIOUS), MAX_TAIL_BYTES) } else { String::new() };
    if out.len() + 1 < lines && !previous.trim().is_empty() {
        out.push("── 여기부터 지금 실행 (위는 이전 실행) ──");
        let left = lines - out.len();
        out.extend(previous.lines().rev().take(left));
    }
    out.reverse();
    crate::remote::redact_log_secrets(&out.join("\n"))
}

fn read_tail(path: &Path, max_bytes: u64) -> String {
    let Ok(mut file) = std::fs::File::open(path) else { return String::new() };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max_bytes {
        let _ = file.seek(SeekFrom::End(-(max_bytes as i64)));
    }
    let mut buf = Vec::new();
    let _ = file.take(max_bytes).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).into_owned();
    // If we seeked mid-line, drop the partial first line unless it was the only line.
    if len > max_bytes
        && let Some((_, rest)) = text.split_once('\n')
        && !rest.is_empty()
    {
        return rest.to_string();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aig-log-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_new_run_keeps_the_log_of_the_one_before() {
        let root = dir("rotate");
        rotate(&root); // nothing there yet
        std::fs::write(path(&root), "crashed here\n").unwrap();
        rotate(&root);
        assert!(!path(&root).exists());
        std::fs::write(path(&root), "new run\n").unwrap();
        assert_eq!(tail(&root, 10), "crashed here\n── 여기부터 지금 실행 (위는 이전 실행) ──\nnew run");
        assert_eq!(tail(&root, 1), "new run");
        // An empty log (a start that wrote nothing) doesn't push the useful one out.
        std::fs::write(path(&root), "").unwrap();
        rotate(&root);
        assert!(tail(&root, 10).starts_with("crashed here"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_long_log_is_cut_to_its_end_when_rotated() {
        let root = dir("cap");
        std::fs::write(path(&root), format!("{}last\n", "old line\n".repeat(100))).unwrap();
        rotate_capped(&root, 50);
        let kept = std::fs::read_to_string(root.join(PREVIOUS)).unwrap();
        assert!(kept.len() <= 50 && kept.ends_with("old line\nlast\n"));
        assert!(kept.starts_with("old line\n"), "whole lines only: {kept:?}");
        assert!(!path(&root).exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn lines_carry_the_time_and_tails_hide_tokens() {
        let root = dir("stamp");
        let text = stamped("저장 실패\n  Bearer secret123\n");
        assert_eq!(text.lines().count(), 2);
        for l in text.lines() {
            assert!(chrono::NaiveDateTime::parse_from_str(&l[..19], "%Y-%m-%d %H:%M:%S").is_ok(), "{l}");
        }
        append_to(&path(&root), &with_newline(&text));
        append_to(&path(&root), &with_newline(&text));
        let got = tail(&root, 10);
        assert_eq!(got.lines().count(), 4);
        assert!(!got.contains("secret123") && got.contains("저장 실패"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_tail_reads_only_the_end_of_a_big_file() {
        let root = dir("tail");
        std::fs::write(path(&root), format!("{}final-line\n", "log-entry-line\n".repeat(15_000))).unwrap();
        let text = read_tail(&path(&root), 4096);
        assert!(text.ends_with("final-line\n") && text.len() <= 4096 && text.starts_with("log-entry-line\n"));
        std::fs::remove_dir_all(&root).ok();
    }
}
