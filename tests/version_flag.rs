//! docs/app-update-spec.md 8.13: `--version` prints `APP_VERSION` and ends, before anything else
//! runs: no store folder, so no backend either.

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `--version` ends long before this; a build that hangs fails the test instead of the run.
const LIMIT: Duration = Duration::from_secs(20);

fn run_version(cwd: &Path, home: Option<&Path>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ai-graph"));
    cmd.arg("--version").current_dir(cwd);
    for name in ["AI_GRAPH_STORE", "WOVI_STORE", "APPDATA", "TERM"] {
        cmd.env_remove(name);
    }
    match home {
        // Where the store would be made: `$HOME/.ai-graph` (`%APPDATA%\ai-graph` on Windows).
        Some(home) => cmd.env("HOME", home).env("USERPROFILE", home).env("APPDATA", home),
        // No home at all: it would be `.ai-graph` in the current folder.
        None => cmd.env("HOME", "").env("USERPROFILE", ""),
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("running the app");
    // Read off the pipes while waiting, so a full pipe can't stall it.
    let pipe = |p: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut p) = p {
                p.read_to_end(&mut out).ok();
            }
            out
        })
    };
    let stdout = pipe(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let stderr = pipe(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("waiting for the app") {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().ok();
            child.wait().ok();
            panic!("`--version` did not end in {} s", LIMIT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    std::process::Output { status, stdout: stdout.join().unwrap(), stderr: stderr.join().unwrap() }
}

#[test]
fn version_prints_one_line_and_creates_no_store() {
    let root = std::env::temp_dir().join(format!("wovi-version-flag-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let (home, cwd) = (root.join("home"), root.join("cwd"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    for out in [run_version(&cwd, Some(&home)), run_version(&cwd, None)] {
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{}\n", env!("CARGO_PKG_VERSION")));
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0, "nothing in HOME");
        assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0, "nothing in the current folder");
    }
    std::fs::remove_dir_all(&root).ok();
}
