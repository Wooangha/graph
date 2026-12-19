//! docs/app-update-spec.md 8.13: `--version` prints `APP_VERSION` and ends, before anything else
//! runs: no store folder, so no backend either.

use std::path::Path;
use std::process::Command;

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
    cmd.output().expect("running the app")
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
