//! The PATH a POSIX user's login shell sets up (O1). A daemon started by a non-interactive SSH
//! command gets a bare PATH and misses CLIs installed with npm, cargo or nvm, so it is captured
//! from the login shell before the daemon starts. Windows keeps its PATH as it is.
#![cfg_attr(not(unix), allow(dead_code))]

use std::path::{Path, PathBuf};

/// Printed right before the PATH so login banners and rc-file output can be skipped.
pub const MARKER: &str = "__AIG_PATH__";

/// How long the login shell may take (an rc file can be slow, or wait on something).
pub const LOGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The PATH on the line right after `MARKER` in a login shell's output; anything else the shell
/// printed (banners, greetings, rc-file noise) is ignored.
pub fn parse_marked_path(stdout: &str) -> Option<String> {
    let mut lines = stdout.lines().map(|l| l.trim_end_matches('\r'));
    lines.by_ref().find(|l| l.trim() == MARKER)?;
    let path = lines.next()?.trim();
    // A real PATH holds absolute folders, some with a space in the name (`VMware Fusion.app`).
    // fish's own `$PATH` list is space-separated instead.
    let fish_list = !path.contains(':') && path.contains(" /");
    (path.starts_with('/') && !fish_list).then(|| path.to_string())
}

/// `base` with every folder of `extra` that it doesn't list yet appended.
pub fn with_extra_dirs(base: &str, extra: &[PathBuf]) -> String {
    let mut parts: Vec<String> = base.split(':').filter(|p| !p.is_empty()).map(str::to_string).collect();
    for dir in extra {
        let dir = dir.display().to_string();
        if !parts.contains(&dir) {
            parts.push(dir);
        }
    }
    parts.join(":")
}

/// Where user-level CLIs usually live under `home`, if those folders exist.
pub fn user_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        [".local/bin", ".npm-global/bin", ".cargo/bin"].iter().map(|d| home.join(d)).filter(|d| d.is_dir()).collect();
    if let Ok(versions) = std::fs::read_dir(home.join(".nvm/versions/node")) {
        let mut nvm: Vec<PathBuf> = versions.flatten().map(|v| v.path().join("bin")).filter(|d| d.is_dir()).collect();
        nvm.sort();
        dirs.extend(nvm);
    }
    dirs
}

/// Runs `cmd` with stdin closed and returns its stdout, or `None` if it fails or takes longer than
/// `timeout` (then it is killed).
#[cfg(unix)]
fn output_within(mut cmd: std::process::Command, timeout: std::time::Duration) -> Option<String> {
    use std::io::Read as _;
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        let _ = tx.send(out);
    });
    match rx.recv_timeout(timeout) {
        Ok(out) => {
            let ok = child.wait().is_ok_and(|s| s.success());
            ok.then_some(out)
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

/// The login shell's PATH (`$SHELL -lic`), else `sh`'s PATH plus the usual CLI folders. Asked once:
/// a slow rc file holds up the first caller only.
#[cfg(unix)]
pub fn login_path() -> Option<String> {
    static PATH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PATH.get_or_init(ask_login_path).clone()
}

#[cfg(unix)]
fn ask_login_path() -> Option<String> {
    use std::process::Command;
    let shell = std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "/bin/sh".into());
    let mut login = Command::new(&shell);
    login.arg("-lic").arg(format!("echo {MARKER}; printenv PATH"));
    if let Some(path) = output_within(login, LOGIN_TIMEOUT).as_deref().and_then(parse_marked_path) {
        return Some(path);
    }
    let mut plain = Command::new("sh");
    plain.arg("-c").arg("printenv PATH");
    let base = output_within(plain, LOGIN_TIMEOUT)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("PATH").ok())?;
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let mut dirs = user_bin_dirs(&home);
    // Homebrew's (Apple silicon, then Intel), which macOS leaves to the shell's startup files.
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from).into_iter().filter(|d| d.is_dir()));
    Some(with_extra_dirs(&base, &dirs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_path_after_the_marker_past_banners() {
        let out = "Welcome to Ubuntu 24.04 LTS\n * Documentation: https://help.ubuntu.com\nnvm: loaded\n__AIG_PATH__\n/home/me/.npm-global/bin:/usr/local/bin:/usr/bin:/bin\n";
        assert_eq!(parse_marked_path(out).as_deref(), Some("/home/me/.npm-global/bin:/usr/local/bin:/usr/bin:/bin"));
        // CRLF from a chatty rc file still parses.
        assert_eq!(parse_marked_path("motd\r\n__AIG_PATH__\r\n/usr/bin:/bin\r\n").as_deref(), Some("/usr/bin:/bin"));
    }

    #[test]
    fn fish_output_parses_and_its_space_list_is_refused() {
        let fish = "Welcome to fish, the friendly interactive shell\nType help for instructions on how to use fish\n__AIG_PATH__\n/home/me/.cargo/bin:/opt/homebrew/bin:/usr/bin:/bin\n";
        assert_eq!(parse_marked_path(fish).as_deref(), Some("/home/me/.cargo/bin:/opt/homebrew/bin:/usr/bin:/bin"));
        // `echo $PATH` in fish prints a space-separated list: not a PATH value.
        assert_eq!(parse_marked_path("__AIG_PATH__\n/usr/bin /bin\n"), None);
        // A folder may have a space in its name.
        let vmware = "/usr/bin:/Applications/VMware Fusion.app/Contents/Public:/bin";
        assert_eq!(parse_marked_path(&format!("__AIG_PATH__\n{vmware}\n")).as_deref(), Some(vmware));
    }

    #[test]
    fn no_marker_or_nothing_after_it_gives_none() {
        assert_eq!(parse_marked_path("/usr/bin:/bin\n"), None);
        assert_eq!(parse_marked_path("banner\n__AIG_PATH__\n"), None);
        assert_eq!(parse_marked_path("__AIG_PATH__\n\n"), None);
        // The marker must be a whole line, not part of an echoed command.
        assert_eq!(parse_marked_path("+ echo __AIG_PATH__; printenv PATH\n/usr/bin\n"), None);
    }

    #[test]
    fn fallback_appends_only_missing_folders() {
        let extra = [PathBuf::from("/home/me/.local/bin"), PathBuf::from("/usr/bin")];
        assert_eq!(with_extra_dirs("/usr/bin:/bin", &extra), "/usr/bin:/bin:/home/me/.local/bin");
        assert_eq!(with_extra_dirs("", &extra), "/home/me/.local/bin:/usr/bin");
    }

    #[test]
    fn user_bin_dirs_lists_existing_folders_including_nvm_versions() {
        let home = std::env::temp_dir().join(format!("aig-login-path-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        for d in [".cargo/bin", ".nvm/versions/node/v22.1.0/bin", ".nvm/versions/node/v20.0.0/bin"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        let dirs = user_bin_dirs(&home);
        assert_eq!(
            dirs,
            vec![
                home.join(".cargo/bin"),
                home.join(".nvm/versions/node/v20.0.0/bin"),
                home.join(".nvm/versions/node/v22.1.0/bin"),
            ]
        );
        std::fs::remove_dir_all(&home).ok();
    }
}
