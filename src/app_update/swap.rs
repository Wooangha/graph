//! Putting the new app in the old one's place (docs/app-update-spec.md 4.4, and the names of 4.3),
//! over plain paths so the tests run it in a temporary folder.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::error::{Reason, UpdateError};

/// What is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Windows: the executable `E`; names `E.new`, `E.old-{cur}`, `E.bad-{new}` beside it.
    File,
    /// macOS: the bundle `T`; hidden names `.T.new-{new}`, `.T.old-{cur}`, `.T.bad-{new}`.
    Bundle,
}

/// The names one restart uses. `target` keeps its name whatever the new file is called
/// (`ai-graph.exe` stays, so shortcuts and pins keep working).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapPlan {
    pub layout: Layout,
    /// `E` or `T`.
    pub target: PathBuf,
    /// The checked new app under `<store>/updates/`.
    pub staged: PathBuf,
    /// The copy next to the target, renamed into its place.
    pub new: PathBuf,
    /// Where the running app is moved.
    pub old: PathBuf,
    /// Where a new app that did not start is moved when the old one is put back.
    pub bad: PathBuf,
}

/// The names for replacing `target` (running version `current`) with `staged` (version `new`).
/// An `.old` name already taken (a locked one from an earlier update) gets `-{pid}`.
pub fn plan(layout: Layout, target: &Path, staged: &Path, current: &str, new: &str, pid: u32) -> SwapPlan {
    let dir = target.parent().unwrap_or(Path::new("")).to_path_buf();
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (new_name, old_name, bad_name) = match layout {
        Layout::File => (format!("{name}.new"), format!("{name}.old-{current}"), format!("{name}.bad-{new}")),
        Layout::Bundle => {
            (format!(".{name}.new-{new}"), format!(".{name}.old-{current}"), format!(".{name}.bad-{new}"))
        }
    };
    let free = |n: String| {
        let path = dir.join(&n);
        if std::fs::symlink_metadata(&path).is_ok() { dir.join(format!("{n}-{pid}")) } else { path }
    };
    SwapPlan {
        layout,
        target: target.to_path_buf(),
        staged: staged.to_path_buf(),
        new: dir.join(new_name),
        old: free(old_name),
        bad: free(bad_name),
    }
}

/// How often a rename is tried: an antivirus may hold a just-downloaded exe for a moment (4.4).
#[derive(Clone, Copy, Debug)]
pub struct Retry {
    pub tries: u32,
    pub delay: Duration,
}

impl Default for Retry {
    /// The first try and five more, 200 ms apart.
    fn default() -> Self {
        Self { tries: 6, delay: Duration::from_millis(200) }
    }
}

/// A rename, so the tests can make one step fail.
pub type Rename<'a> = dyn FnMut(&Path, &Path) -> io::Result<()> + 'a;

fn retried(rename: &mut Rename<'_>, from: &Path, to: &Path, retry: Retry) -> io::Result<()> {
    let mut last = None;
    for i in 0..retry.tries.max(1) {
        if i > 0 {
            std::thread::sleep(retry.delay);
        }
        match rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("rename")))
}

fn remove_any(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Copies a file, or a folder with its links as links.
pub fn copy_any(from: &Path, to: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(std::fs::read_link(from)?, to);
        #[cfg(not(unix))]
        return Err(io::Error::other(format!("a link in the new app: {}", from.display())));
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for item in std::fs::read_dir(from)? {
            let item = item?;
            copy_any(&item.path(), &to.join(item.file_name()))?;
        }
        return Ok(());
    }
    std::fs::copy(from, to).map(drop)
}

/// `앱을 바꾸지 못했어요: {OS 오류}`, or a full disk as such.
fn swap_error(e: &io::Error, what: &str) -> UpdateError {
    UpdateError::io(Reason::Swap(e.to_string()), what, e)
}

/// 4.4 steps 1–4: copy the new app next to the target, move the target to `.old`, the copy into
/// its place. When a rename fails after the retries, everything is put back and the copy removed.
pub fn execute(plan: &SwapPlan) -> Result<(), UpdateError> {
    execute_with(plan, &mut |from, to| std::fs::rename(from, to), Retry::default())
}

pub fn execute_with(plan: &SwapPlan, rename: &mut Rename<'_>, retry: Retry) -> Result<(), UpdateError> {
    remove_any(&plan.new).map_err(|e| swap_error(&e, "removing an earlier copy"))?;
    if let Err(e) = copy_any(&plan.staged, &plan.new) {
        remove_any(&plan.new).ok();
        return Err(swap_error(&e, "copying the new app"));
    }
    if let Err(e) = retried(rename, &plan.target, &plan.old, retry) {
        remove_any(&plan.new).ok();
        return Err(swap_error(&e, "moving the running app aside"));
    }
    if let Err(e) = retried(rename, &plan.new, &plan.target, retry) {
        if let Err(back) = retried(rename, &plan.old, &plan.target, retry) {
            // Neither app has the target's name now: `.new` stays (it may be all that runs), and
            // the card says where the old one is.
            return Err(stuck_error(&e, &back, &plan.old));
        }
        remove_any(&plan.new).ok();
        return Err(swap_error(&e, "putting the new app in place"));
    }
    Ok(())
}

/// Step 3 and putting the old app back both failed: `앱을 바꾸지 못했어요: {OS 오류} 이전 앱은
/// {경로}에 있어요.`, never said as a full disk (the path must show).
fn stuck_error(e: &io::Error, back: &io::Error, old: &Path) -> UpdateError {
    UpdateError::new(
        Reason::Swap(format!("{e} 이전 앱은 {}에 있어요.", old.display())),
        format!("putting the new app in place: {e}; putting the old one back: {back}"),
    )
}

/// 4.5's automatic roll back: the new app to `.bad`, the old one back to its name.
pub fn undo(plan: &SwapPlan) -> Result<(), UpdateError> {
    undo_with(plan, &mut |from, to| std::fs::rename(from, to), Retry::default())
}

pub fn undo_with(plan: &SwapPlan, rename: &mut Rename<'_>, retry: Retry) -> Result<(), UpdateError> {
    retried(rename, &plan.target, &plan.bad, retry).map_err(|e| swap_error(&e, "moving the new app aside"))?;
    if let Err(e) = retried(rename, &plan.old, &plan.target, retry) {
        // Without the old one, the new one is better than nothing.
        retried(rename, &plan.bad, &plan.target, retry).ok();
        return Err(swap_error(&e, "putting the old app back"));
    }
    Ok(())
}

/// The suffix [`plan`] puts after `.old-`, `.new-` and `.bad-`: a version `x.y.z`, with `-{pid}`
/// when that name was taken.
fn is_update_suffix(s: &str) -> bool {
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let (version, pid) = match s.split_once('-') {
        Some((v, pid)) => (v, Some(pid)),
        None => (s, None),
    };
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| digits(p)) && pid.is_none_or(digits)
}

/// Whether `entry` (a name in the target's folder) is one of the names only an update makes
/// (4.5 step 3): Windows `E.new`, `E.old-{x.y.z}`, `E.bad-{x.y.z}`; macOS `.T.old-{x.y.z}`,
/// `.T.new-{x.y.z}`, `.T.bad-{x.y.z}`, folders only (`is_dir`). A taken name's `-{pid}` too.
/// Anything else that looks alike (`E.old-backup-mine`) is someone's own and stays.
pub fn is_leftover(entry: &str, target_name: &str, layout: Layout, is_dir: bool) -> bool {
    match layout {
        Layout::File => entry.strip_prefix(target_name).is_some_and(|rest| {
            rest == ".new"
                || rest.strip_prefix(".old-").or_else(|| rest.strip_prefix(".bad-")).is_some_and(is_update_suffix)
        }),
        Layout::Bundle => {
            is_dir
                && entry.strip_prefix('.').and_then(|e| e.strip_prefix(target_name)).is_some_and(|rest| {
                    [".old-", ".new-", ".bad-"].iter().any(|p| rest.strip_prefix(p).is_some_and(is_update_suffix))
                })
        }
    }
}

/// Removes the update's leftovers next to `target`. Returns what could not be removed (an `.old`
/// still running or held by an antivirus): tried again at the next start.
pub fn remove_leftovers(target: &Path, layout: Layout) -> Vec<PathBuf> {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let Ok(items) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut left = Vec::new();
    for item in items.flatten() {
        let entry = item.file_name().to_string_lossy().into_owned();
        // Not following a link: a link named like a bundle is not one.
        let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
        if is_leftover(&entry, name, layout, is_dir) && remove_any(&item.path()).is_err() {
            left.push(item.path());
        }
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wovi-swap-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const QUICK: Retry = Retry { tries: 2, delay: Duration::from_millis(1) };

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// Windows shape: the target keeps its name, the old exe is kept as `.old-{cur}`.
    fn windows(name: &str) -> (PathBuf, SwapPlan) {
        let root = temp(name);
        let d = root.join("D");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("ai-graph.exe"), "old").unwrap();
        std::fs::create_dir_all(root.join("store")).unwrap();
        std::fs::write(root.join("store/wovi.exe"), "new").unwrap();
        let plan = plan(Layout::File, &d.join("ai-graph.exe"), &root.join("store/wovi.exe"), "0.3.1", "0.4.0", 77);
        (root, plan)
    }

    fn bundle(name: &str) -> (PathBuf, SwapPlan) {
        let root = temp(name);
        let p = root.join("P");
        std::fs::create_dir_all(p.join("Wovi.app/Contents")).unwrap();
        std::fs::write(p.join("Wovi.app/Contents/v"), "old").unwrap();
        std::fs::create_dir_all(root.join("store/Wovi.app/Contents")).unwrap();
        std::fs::write(root.join("store/Wovi.app/Contents/v"), "new").unwrap();
        let plan = plan(Layout::Bundle, &p.join("Wovi.app"), &root.join("store/Wovi.app"), "0.3.1", "0.4.0", 77);
        (root, plan)
    }

    /// 8.7.
    #[test]
    fn a_windows_swap_keeps_the_name_and_is_undone_when_the_last_rename_fails() {
        let (root, p) = windows("win");
        let d = root.join("D");
        assert_eq!(p.new, d.join("ai-graph.exe.new"));
        assert_eq!(p.old, d.join("ai-graph.exe.old-0.3.1"));
        assert_eq!(p.bad, d.join("ai-graph.exe.bad-0.4.0"));
        execute_with(&p, &mut |a, b| std::fs::rename(a, b), QUICK).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("ai-graph.exe")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&p.old).unwrap(), "old");
        assert_eq!(names(&d), ["ai-graph.exe", "ai-graph.exe.old-0.3.1"]);
        std::fs::remove_dir_all(&root).ok();

        let (root, p) = windows("win-fail");
        let d = root.join("D");
        let mut tries = 0;
        let new = p.new.clone();
        let err = execute_with(
            &p,
            &mut |a, b| {
                if a == new {
                    tries += 1;
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "held by an antivirus"));
                }
                std::fs::rename(a, b)
            },
            QUICK,
        )
        .unwrap_err();
        assert_eq!(tries, QUICK.tries, "tried again");
        assert!(matches!(&err.reason, Reason::Swap(os) if os.contains("held by an antivirus")), "{err:?}");
        assert!(err.text().starts_with("앱을 바꾸지 못했어요: "));
        assert_eq!(names(&d), ["ai-graph.exe"], "back as it was, no .new left");
        assert_eq!(std::fs::read_to_string(d.join("ai-graph.exe")).unwrap(), "old");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Step 3 fails, and so does putting the old app back: the copy stays (nothing else may be
    /// there to start) and the card says where the old app is.
    #[test]
    fn a_swap_that_cannot_go_back_keeps_the_copy_and_says_where_the_old_app_is() {
        let (root, p) = windows("win-stuck");
        let d = root.join("D");
        let (new, old) = (p.new.clone(), p.old.clone());
        let err = execute_with(
            &p,
            &mut |a, b| {
                if a == new || a == old {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "held by an antivirus"));
                }
                std::fs::rename(a, b)
            },
            QUICK,
        )
        .unwrap_err();
        assert_eq!(
            err.text(),
            format!("앱을 바꾸지 못했어요: held by an antivirus 이전 앱은 {}에 있어요.", p.old.display())
        );
        assert_eq!(names(&d), ["ai-graph.exe.new", "ai-graph.exe.old-0.3.1"], "the copy is not removed");
        assert_eq!(std::fs::read_to_string(&p.new).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&p.old).unwrap(), "old");
        // A full disk is still said with the path.
        let full = io::Error::from(io::ErrorKind::StorageFull);
        assert!(matches!(stuck_error(&full, &full, &p.old).reason, Reason::Swap(_)));
        std::fs::remove_dir_all(&root).ok();
    }

    /// 8.7, the macOS shape (names of 4.3; the swap itself is not used on macOS yet).
    #[test]
    fn a_bundle_swap_uses_hidden_names_and_is_undone_when_the_last_rename_fails() {
        let (root, p) = bundle("mac");
        let dir = root.join("P");
        assert_eq!(p.new, dir.join(".Wovi.app.new-0.4.0"));
        assert_eq!(p.old, dir.join(".Wovi.app.old-0.3.1"));
        execute_with(&p, &mut |a, b| std::fs::rename(a, b), QUICK).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("Wovi.app/Contents/v")).unwrap(), "new");
        assert_eq!(names(&dir), [".Wovi.app.old-0.3.1", "Wovi.app"]);
        std::fs::remove_dir_all(&root).ok();

        let (root, p) = bundle("mac-fail");
        let dir = root.join("P");
        let new = p.new.clone();
        let mut failing = |a: &Path, b: &Path| {
            if a == new { Err(io::Error::from(io::ErrorKind::PermissionDenied)) } else { std::fs::rename(a, b) }
        };
        execute_with(&p, &mut failing, QUICK).unwrap_err();
        assert_eq!(names(&dir), ["Wovi.app"]);
        assert_eq!(std::fs::read_to_string(dir.join("Wovi.app/Contents/v")).unwrap(), "old");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_taken_old_name_gets_the_pid() {
        let (root, _) = windows("taken");
        let d = root.join("D");
        std::fs::write(d.join("ai-graph.exe.old-0.3.1"), "locked by an antivirus").unwrap();
        let p = plan(Layout::File, &d.join("ai-graph.exe"), &root.join("store/wovi.exe"), "0.3.1", "0.4.0", 77);
        assert_eq!(p.old, d.join("ai-graph.exe.old-0.3.1-77"));
        execute(&p).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("ai-graph.exe.old-0.3.1-77")).unwrap(), "old");
        std::fs::remove_dir_all(&root).ok();
    }

    /// 8.11 (the names; the store's `updates/` is in `after`'s test).
    #[test]
    fn only_our_leftovers_are_removed() {
        let root = temp("leftovers");
        for f in [
            "ai-graph.exe",
            "ai-graph.exe.old-0.3.1",
            "ai-graph.exe.old-0.3.1-77",
            "ai-graph.exe.new",
            "ai-graph.exe.bad-0.4.0",
            "x.old",
            "notes.old",
            "other.exe.old-1",
            "ai-graph.exe.old-",
            "ai-graph.exe.newer",
            ".ai-graph.exe.old-1",
            // Someone's own copies, named alike but not with a version.
            "ai-graph.exe.old-backup-mine",
            "ai-graph.exe.old-1",
            "ai-graph.exe.old-0.3",
            "ai-graph.exe.bad-0.4.0-x",
            "ai-graph.exe.new-0.4.0",
            // A file named like a bundle's leftover.
            ".Wovi.app.old-0.2.0",
        ] {
            std::fs::write(root.join(f), "").unwrap();
        }
        for d in [
            ".Wovi.app.old-0.3.1/Contents",
            ".Wovi.app.old-0.3.1-77",
            ".Wovi.app.new-0.4.0",
            ".Wovi.app.bad-0.4.0",
            ".Wovi.app.old-mine",
            ".Other.app.old-1",
            "Wovi.app",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        assert!(remove_leftovers(&root.join("ai-graph.exe"), Layout::File).is_empty());
        assert!(remove_leftovers(&root.join("Wovi.app"), Layout::Bundle).is_empty());
        assert_eq!(
            names(&root),
            [
                ".Other.app.old-1",
                ".Wovi.app.old-0.2.0",
                ".Wovi.app.old-mine",
                ".ai-graph.exe.old-1",
                "Wovi.app",
                "ai-graph.exe",
                "ai-graph.exe.bad-0.4.0-x",
                "ai-graph.exe.new-0.4.0",
                "ai-graph.exe.newer",
                "ai-graph.exe.old-",
                "ai-graph.exe.old-0.3",
                "ai-graph.exe.old-1",
                "ai-graph.exe.old-backup-mine",
                "notes.old",
                "other.exe.old-1",
                "x.old"
            ]
        );
        assert!(is_leftover("ai-graph.exe.old-10.20.30-4567", "ai-graph.exe", Layout::File, false));
        assert!(!is_leftover("ai-graph.exe.old-1.2.3-", "ai-graph.exe", Layout::File, false));
        assert!(!is_leftover("ai-graph.exe.old-1.2.3.4", "ai-graph.exe", Layout::File, false));
        assert!(!is_leftover(".Wovi.app.new-0.4.0", "Wovi.app", Layout::Bundle, false), "not a folder");
        std::fs::remove_dir_all(&root).ok();
    }
}
