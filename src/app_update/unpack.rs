//! Unpacking and checking the downloaded zip (docs/app-update-spec.md 4.2).
//!
//! Tools: macOS `/usr/bin/zipinfo -1` and `/usr/bin/ditto -x -k` (as the release job), Windows
//! `%SystemRoot%\System32\tar.exe -tf` / `-xf` (bsdtar, which reads zip; Git Bash's GNU tar does
//! not). Linux has no app file to update, so there it only runs in tests: `unzip -Z1` and
//! `unzip -q`, which GitHub's Ubuntu images and most desktops have (GNU tar can't read zip, and
//! bsdtar is usually missing).

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::error::{Reason, UpdateError};
use super::platform::{Os, Platform, tool, tool_command};

/// 11c: an entry is refused before anything is unpacked when it is absolute, has a `..`, a
/// backslash or a drive letter. Checking after unpacking could not see files written outside.
pub fn check_listing(names: &[String]) -> Result<(), UpdateError> {
    for name in names.iter().map(|n| n.trim_end_matches(['\r', '\n'])).filter(|n| !n.is_empty()) {
        let bytes = name.as_bytes();
        let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        if name.starts_with('/') || name.contains('\\') || drive || name.split('/').any(|part| part == "..") {
            return Err(UpdateError::new(Reason::Content, format!("zip entry {name:?}")));
        }
    }
    Ok(())
}

fn run(mut cmd: Command, what: &str) -> Result<String, UpdateError> {
    let out = cmd.output().map_err(|e| UpdateError::new(Reason::Unpack, format!("{what}: {e}")))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(UpdateError::new(Reason::Unpack, format!("{what}: {:?} {detail}", out.status.code())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The zip's entry names, with this PC's tool.
pub fn list_zip(zip: &Path) -> Result<Vec<String>, UpdateError> {
    let mut cmd = match Platform::current().os {
        Os::Mac => tool_command(tool("zipinfo")),
        Os::Windows => tool_command(tool("tar")),
        Os::Other => tool_command("unzip"),
    };
    match Platform::current().os {
        Os::Mac => cmd.arg("-1").arg(zip),
        Os::Windows => cmd.arg("-tf").arg(zip),
        Os::Other => cmd.arg("-Z1").arg(zip),
    };
    Ok(run(cmd, "listing the zip")?.lines().map(str::to_string).filter(|l| !l.is_empty()).collect())
}

/// Unpacks `zip` into the empty folder `dest`, with this PC's tool.
pub fn extract_zip(zip: &Path, dest: &Path) -> Result<(), UpdateError> {
    std::fs::create_dir_all(dest).map_err(|e| UpdateError::io(Reason::Unpack, "creating the folder", &e))?;
    let mut cmd = match Platform::current().os {
        Os::Mac => {
            let mut c = tool_command(tool("ditto"));
            c.args(["-x", "-k"]).arg(zip).arg(dest);
            c
        }
        Os::Windows => {
            let mut c = tool_command(tool("tar"));
            c.arg("-xf").arg(zip).arg("-C").arg(dest);
            c
        }
        Os::Other => {
            let mut c = tool_command("unzip");
            c.args(["-q", "-o"]).arg(zip).arg("-d").arg(dest);
            c
        }
    };
    cmd.stdout(Stdio::null());
    run(cmd, "unpacking the zip").map(drop)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// With the link's target as written.
    Symlink(PathBuf),
}

/// One unpacked item: its path below the folder, with `/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
}

impl Entry {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(path: &str, kind: EntryKind) -> Self {
        Self { path: path.to_string(), kind }
    }
}

/// Everything below `root`, links not followed.
pub fn read_tree(root: &Path) -> std::io::Result<Vec<Entry>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<Entry>) -> std::io::Result<()> {
        for item in std::fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                out.push(Entry { path: rel, kind: EntryKind::Symlink(std::fs::read_link(&path)?) });
            } else if meta.is_dir() {
                out.push(Entry { path: rel, kind: EntryKind::Dir });
                walk(root, &path, out)?;
            } else {
                out.push(Entry { path: rel, kind: EntryKind::File });
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Whether a link at `link` (relative to the unpacked folder) pointing to `target` leaves it.
/// Absolute targets always count as leaving.
pub fn link_escapes(link: &str, target: &Path) -> bool {
    let mut depth: Vec<&str> = link.split('/').filter(|p| !p.is_empty()).collect();
    depth.pop(); // the link itself
    let mut depth = depth.len();
    for part in target.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return true,
        }
    }
    // A target written with `\` on Unix is one odd name, not a way out; still not ours.
    target.to_string_lossy().contains('\\')
}

/// How many links one path may pass through before it counts as a loop (Linux allows 40).
const MAX_LINK_HOPS: usize = 40;

/// Whether the link at `link` (below `root`, with `/`) leads outside `root` when the system
/// follows it: every link on the way is read from the disk, so chains (`d -> ..`, then
/// `x -> d/..`) count, and `..` goes up from where the links led. A part that isn't there is
/// followed by its text, so a dangling link pointing outside leaves too. An absolute target, a
/// `\` in one, a loop or a link that can't be read count as leaving.
pub fn link_leaves(root: &Path, link: &str) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else { return true };
    // `Some(name)` or `None` for `..`, still to walk; `at` the real folders walked, below `root`.
    let mut todo: std::collections::VecDeque<Option<std::ffi::OsString>> =
        link.split('/').filter(|p| !p.is_empty()).map(|p| Some(p.into())).collect();
    let mut at = root.clone();
    let mut depth = 0usize;
    let mut hops = 0;
    while let Some(part) = todo.pop_front() {
        let Some(name) = part else {
            if depth == 0 {
                return true;
            }
            at.pop();
            depth -= 1;
            continue;
        };
        let here = at.join(&name);
        let is_link = std::fs::symlink_metadata(&here).is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            // A folder, a file, or nothing there: its name as written.
            at = here;
            depth += 1;
            continue;
        }
        hops += 1;
        let Ok(target) = std::fs::read_link(&here) else { return true };
        if hops > MAX_LINK_HOPS || target.to_string_lossy().contains('\\') {
            return true;
        }
        let mut parts = Vec::new();
        for c in target.components() {
            match c {
                Component::Normal(n) => parts.push(Some(n.to_os_string())),
                Component::ParentDir => parts.push(None),
                Component::CurDir => {}
                Component::RootDir | Component::Prefix(_) => return true,
            }
        }
        for p in parts.into_iter().rev() {
            todo.push_front(p);
        }
    }
    // What the system makes of it, where it can: inside too.
    std::fs::canonicalize(root.join(link)).is_ok_and(|real| !real.starts_with(&root))
}

/// 11c on the disk: no link in the unpacked folder `root` leads outside it ([`link_leaves`]).
pub fn check_links(root: &Path, entries: &[Entry]) -> Result<(), UpdateError> {
    match entries.iter().find(|e| matches!(e.kind, EntryKind::Symlink(_)) && link_leaves(root, &e.path)) {
        Some(link) => Err(UpdateError::new(Reason::Content, format!("{} leads outside", link.path))),
        None => Ok(()),
    }
}

/// The app inside the unpacked folder, from its listing: macOS one `*.app` folder and nothing
/// else at the top; Windows one `wovi.exe` or `ai-graph.exe` and at most a `README.md`, no
/// folders. No link may point outside. Returns the app's top-level name.
pub fn check_content(os: Os, entries: &[Entry]) -> Result<String, UpdateError> {
    let bad = |what: String| UpdateError::new(Reason::Content, what);
    if let Some(link) =
        entries.iter().find(|e| matches!(&e.kind, EntryKind::Symlink(target) if link_escapes(&e.path, target)))
    {
        return Err(bad(format!("{} points outside", link.path)));
    }
    let top: Vec<&Entry> = entries.iter().filter(|e| !e.path.contains('/')).collect();
    match os {
        Os::Mac => match top.as_slice() {
            [app] if app.kind == EntryKind::Dir && app.path.ends_with(".app") && app.path.len() > 4 => {
                Ok(app.path.clone())
            }
            _ => Err(bad(format!("top level: {:?}", top.iter().map(|e| &e.path).collect::<Vec<_>>()))),
        },
        Os::Windows => {
            let mut exe = None;
            for e in &top {
                match (e.path.as_str(), &e.kind) {
                    ("wovi.exe" | "ai-graph.exe", EntryKind::File) if exe.is_none() => exe = Some(e.path.clone()),
                    ("README.md", EntryKind::File) => {}
                    _ => return Err(bad(format!("unexpected {}", e.path))),
                }
            }
            exe.ok_or_else(|| bad("no wovi.exe or ai-graph.exe".into()))
        }
        Os::Other => Err(bad("no app for this system".into())),
    }
}

/// What the update reads from `Contents/Info.plist`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlistInfo {
    pub short_version: String,
    pub executable: String,
}

/// Reads `CFBundleShortVersionString` and `CFBundleExecutable` from the XML `bundle.sh` writes:
/// `<key>…</key>` followed by `<string>…</string>`. A binary plist, or anything without a
/// `<plist>` and a `<dict>`, is refused. No `plist` crate or `plutil`, so Linux tests it.
pub fn read_info_plist(bytes: &[u8]) -> Result<PlistInfo, String> {
    if bytes.starts_with(b"bplist") {
        return Err("a binary plist".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8".to_string())?;
    let text = strip_comments(text);
    if !text.contains("<plist") || !text.contains("<dict>") {
        return Err("not an XML plist".into());
    }
    let mut short_version = None;
    let mut executable = None;
    let mut rest = text.as_str();
    while let Some(start) = rest.find("<key>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</key>") else { break };
        let key = after[..end].trim();
        rest = &after[end + 6..];
        let value = rest.trim_start().strip_prefix("<string>").and_then(|v| v.find("</string>").map(|e| &v[..e]));
        let slot = match key {
            "CFBundleShortVersionString" => &mut short_version,
            "CFBundleExecutable" => &mut executable,
            _ => continue,
        };
        if slot.is_none() {
            *slot = value.map(unescape);
        }
    }
    let need = |v: Option<String>, key: &str| v.filter(|v| !v.trim().is_empty()).ok_or(format!("no {key}"));
    Ok(PlistInfo {
        short_version: need(short_version, "CFBundleShortVersionString")?.trim().to_string(),
        executable: need(executable, "CFBundleExecutable")?.trim().to_string(),
    })
}

fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        rest = rest[start..].find("-->").map_or("", |end| &rest[start + end + 3..]);
    }
    out.push_str(rest);
    out
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// macOS: the bundle's version must be `version`; returns its executable. Pure but for reading the
/// file.
pub fn check_bundle(bundle: &Path, version: &str) -> Result<PathBuf, UpdateError> {
    let bad = |what: String| UpdateError::new(Reason::Content, what);
    let bytes = std::fs::read(bundle.join("Contents/Info.plist")).map_err(|e| bad(format!("Info.plist: {e}")))?;
    let info = read_info_plist(&bytes).map_err(|e| bad(format!("Info.plist: {e}")))?;
    if info.short_version != version {
        return Err(bad(format!("Info.plist says {}, the release {version}", info.short_version)));
    }
    if info.executable.contains(['/', '\\']) || info.executable.starts_with('.') {
        return Err(bad(format!("CFBundleExecutable {:?}", info.executable)));
    }
    Ok(bundle.join("Contents/MacOS").join(info.executable))
}

/// macOS only: `codesign --verify --strict` (the bundle is unchanged since it was signed), after
/// dropping the quarantine mark from every file (4.2, the same reason as 4.3 step 5).
pub fn check_signature(bundle: &Path) -> Result<(), UpdateError> {
    let mut xattr = tool_command(tool("xattr"));
    xattr.args(["-dr", "com.apple.quarantine"]).arg(bundle).stdout(Stdio::null()).stderr(Stdio::null());
    xattr.status().ok();
    let mut codesign = tool_command(tool("codesign"));
    codesign.args(["--verify", "--strict"]).arg(bundle);
    let out = codesign.output().map_err(|e| UpdateError::new(Reason::Content, format!("codesign: {e}")))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(UpdateError::new(Reason::Content, format!("codesign: {detail}")));
    }
    Ok(())
}

/// How long `--version` may take.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs `exe --version` and returns its first line. Fails after `timeout`, killing it and all it
/// started: its output is read under the same deadline, so a process it left behind holding the
/// pipe can't make this wait.
pub fn run_version(exe: &Path, timeout: Duration) -> Result<String, String> {
    let mut cmd = tool_command(exe);
    cmd.arg("--version").stdout(Stdio::piped()).stderr(Stdio::null());
    crate::runtime::tree_command(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("starting {}: {e}", exe.display()))?;
    let stdout = child.stdout.take();
    let mut child = crate::runtime::ProcessTree::new(child);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        if let Some(mut p) = stdout {
            std::io::Read::read_to_string(&mut p, &mut out).ok();
        }
        tx.send(out).ok();
    });
    let deadline = Instant::now() + timeout;
    let late = || format!("--version did not end in {} s", timeout.as_secs_f32());
    let stop = |child: &mut crate::runtime::ProcessTree| {
        child.kill().ok();
        child.wait().ok();
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                stop(&mut child);
                return Err(late());
            }
            Err(e) => {
                stop(&mut child);
                return Err(e.to_string());
            }
        }
    };
    // Its output: what it left running may still hold the pipe.
    let Ok(out) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
        stop(&mut child);
        return Err(late());
    };
    if !status.success() {
        return Err(format!("--version ended with {status}"));
    }
    Ok(out.lines().next().unwrap_or_default().trim().to_string())
}

/// The real probe for [`super::prepare::Prepare::probe`].
pub fn version_probe(exe: &Path) -> Result<String, String> {
    run_version(exe, VERSION_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// 8.11c.
    #[test]
    fn a_zip_with_an_entry_that_could_land_outside_is_refused_before_unpacking() {
        check_listing(&names(&["Wovi.app/", "Wovi.app/Contents/Info.plist", "a..b", "x/..y/z"])).unwrap();
        check_listing(&names(&["ai-graph.exe", "README.md"])).unwrap();
        for bad in ["../x", "a/../../x", "/abs", "a\\b", "C:x", "c:/x", ".."] {
            let err = check_listing(&names(&["ok", bad])).unwrap_err();
            assert_eq!(err.reason, Reason::Content, "{bad}");
            assert_eq!(err.text(), "받은 파일의 내용이 예상과 달라요");
        }
    }

    fn file(p: &str) -> Entry {
        Entry::new(p, EntryKind::File)
    }
    fn dir(p: &str) -> Entry {
        Entry::new(p, EntryKind::Dir)
    }
    fn link(p: &str, to: &str) -> Entry {
        Entry::new(p, EntryKind::Symlink(PathBuf::from(to)))
    }

    /// 8.5.
    #[test]
    fn only_the_expected_app_may_be_in_the_zip() {
        let bundle = vec![
            dir("Wovi.app"),
            dir("Wovi.app/Contents"),
            file("Wovi.app/Contents/Info.plist"),
            dir("Wovi.app/Contents/Frameworks/X.framework/Versions/A"),
            link("Wovi.app/Contents/Frameworks/X.framework/Versions/Current", "A"),
            link("Wovi.app/Contents/Frameworks/X.framework/X", "Versions/Current/X"),
        ];
        assert_eq!(check_content(Os::Mac, &bundle).unwrap(), "Wovi.app");
        let mut two = bundle.clone();
        two.push(dir("Other.app"));
        assert!(check_content(Os::Mac, &two).is_err(), "two apps");
        let mut extra = bundle.clone();
        extra.push(file("README.md"));
        assert!(check_content(Os::Mac, &extra).is_err(), "another file");
        for out in ["../../../../x", "/etc/passwd", "../../../../Applications/Other.app"] {
            let mut escaping = bundle.clone();
            escaping.push(link("Wovi.app/Contents/Resources/l", out));
            assert!(check_content(Os::Mac, &escaping).is_err(), "{out}");
        }
        assert!(check_content(Os::Mac, &[file("Wovi.app")]).is_err(), "a file named .app");
        assert!(check_content(Os::Mac, &[]).is_err());

        assert_eq!(check_content(Os::Windows, &[file("ai-graph.exe")]).unwrap(), "ai-graph.exe");
        assert_eq!(check_content(Os::Windows, &[file("README.md"), file("wovi.exe")]).unwrap(), "wovi.exe");
        assert!(check_content(Os::Windows, &[file("wovi.exe"), dir("lib"), file("lib/x.dll")]).is_err());
        assert!(check_content(Os::Windows, &[file("wovi.exe"), file("ai-graph.exe")]).is_err(), "two");
        assert!(check_content(Os::Windows, &[file("README.md")]).is_err(), "none");
        assert!(check_content(Os::Windows, &[file("wovi.exe"), file("setup.bat")]).is_err());
        assert!(check_content(Os::Windows, &[link("wovi.exe", "../../x")]).is_err());
        assert!(check_content(Os::Windows, &[link("wovi.exe", "README.md"), file("README.md")]).is_err());
        assert!(check_content(Os::Other, &[file("ai-graph")]).is_err());
    }

    #[test]
    fn a_link_is_followed_on_paper() {
        assert!(!link_escapes("a/b/l", Path::new("../c")));
        assert!(!link_escapes("a/l", Path::new("./b/../c")));
        assert!(link_escapes("a/l", Path::new("../../c")));
        assert!(link_escapes("l", Path::new("../c")));
        assert!(link_escapes("a/l", Path::new("/a")));
    }

    /// Links read from the disk: a chain that ends outside, or a dangling link whose text points
    /// outside, is refused though each link alone looks inside on paper.
    #[cfg(unix)]
    #[test]
    fn a_chain_of_links_that_ends_outside_is_refused() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("wovi-links-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let app = root.join("Wovi.app");
        let ver = app.join("Contents/Frameworks/X.framework/Versions");
        std::fs::create_dir_all(ver.join("A")).unwrap();
        std::fs::write(ver.join("A/X"), "x").unwrap();
        symlink("A", ver.join("Current")).unwrap();
        symlink("Versions/Current/X", app.join("Contents/Frameworks/X.framework/X")).unwrap();
        symlink("Contents/../Contents", app.join("ok")).unwrap();
        symlink("../Wovi.app/Contents", app.join("up-and-back")).unwrap();
        symlink("Contents/not-yet/../Info.plist", app.join("dangling-inside")).unwrap();
        let tree = read_tree(&root).unwrap();
        check_links(&root, &tree).unwrap();
        for e in tree.iter().filter(|e| matches!(e.kind, EntryKind::Symlink(_))) {
            assert!(!link_leaves(&root, &e.path), "{}", e.path);
        }

        // `d -> ..` is the folder above `Wovi.app` (still inside), and `x -> d/..` one more up.
        symlink("..", app.join("d")).unwrap();
        assert!(!link_leaves(&root, "Wovi.app/d"));
        symlink("d/..", app.join("x")).unwrap();
        assert!(!link_escapes("Wovi.app/x", Path::new("d/..")), "on paper it stays");
        assert!(link_leaves(&root, "Wovi.app/x"));
        // Through two links: `a -> b`, `b -> ../..`.
        symlink("b", app.join("a")).unwrap();
        symlink("../..", app.join("b")).unwrap();
        assert!(link_leaves(&root, "Wovi.app/a"));
        // Dangling, its text going outside; a loop; an absolute target.
        symlink("../../nowhere/x", app.join("dangling")).unwrap();
        assert!(link_leaves(&root, "Wovi.app/dangling"));
        symlink("loop2", app.join("loop1")).unwrap();
        symlink("loop1", app.join("loop2")).unwrap();
        assert!(link_leaves(&root, "Wovi.app/loop1"));
        symlink(app.join("Contents"), app.join("abs")).unwrap();
        assert!(link_leaves(&root, "Wovi.app/abs"));
        let tree = read_tree(&root).unwrap();
        let err = check_links(&root, &tree).unwrap_err();
        assert_eq!(err.text(), "받은 파일의 내용이 예상과 달라요");
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn reads_an_unpacked_folder_without_following_links() {
        let root = std::env::temp_dir().join(format!("wovi-tree-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(root.join("Wovi.app/Contents")).unwrap();
        std::fs::write(root.join("Wovi.app/Contents/Info.plist"), "x").unwrap();
        std::os::unix::fs::symlink("/etc", root.join("Wovi.app/Contents/out")).unwrap();
        let tree = read_tree(&root).unwrap();
        assert_eq!(
            tree,
            vec![
                dir("Wovi.app"),
                dir("Wovi.app/Contents"),
                file("Wovi.app/Contents/Info.plist"),
                link("Wovi.app/Contents/out", "/etc")
            ]
        );
        assert!(check_content(Os::Mac, &tree).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    /// 8.6.
    #[test]
    fn reads_the_version_and_executable_from_our_info_plist_only() {
        let ours = include_str!("../../packaging/macos/Info.plist").replace("@VERSION@", "1.2.3");
        let info = read_info_plist(ours.as_bytes()).unwrap();
        assert_eq!(info.short_version, "1.2.3");
        assert!(["ai-graph", "wovi"].contains(&info.executable.as_str()), "{}", info.executable);

        let swapped = r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>CFBundleExecutable</key> <string>wovi</string>
            <key>CFBundleLocalizations</key><array><string>9.9.9</string></array>
            <key>CFBundleShortVersionString</key>
              <string>0.4.0</string>
            </dict></plist>"#;
        assert_eq!(
            read_info_plist(swapped.as_bytes()).unwrap(),
            PlistInfo { short_version: "0.4.0".into(), executable: "wovi".into() }
        );
        let commented = swapped.replace("<plist", "<!-- <key>CFBundleExecutable</key><string>x</string> --><plist");
        assert_eq!(read_info_plist(commented.as_bytes()).unwrap().executable, "wovi");
        let no_version = swapped.replace("CFBundleShortVersionString", "CFBundleVersion");
        assert!(read_info_plist(no_version.as_bytes()).unwrap_err().contains("CFBundleShortVersionString"));
        let no_exe = swapped.replace("CFBundleExecutable", "CFBundleName");
        assert!(read_info_plist(no_exe.as_bytes()).is_err());
        assert!(read_info_plist(b"bplist00\xd1\x01\x02").unwrap_err().contains("binary"));
        assert!(read_info_plist(b"{ CFBundleExecutable = wovi; }").is_err());
    }

    #[test]
    fn the_bundle_must_say_the_release_version() {
        let root = std::env::temp_dir().join(format!("wovi-bundle-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let bundle = root.join("Wovi.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        let plist = include_str!("../../packaging/macos/Info.plist").replace("@VERSION@", "1.2.3");
        std::fs::write(bundle.join("Contents/Info.plist"), &plist).unwrap();
        let exe = check_bundle(&bundle, "1.2.3").unwrap();
        assert_eq!(exe.parent().unwrap(), bundle.join("Contents/MacOS"));
        assert_eq!(check_bundle(&bundle, "1.2.4").unwrap_err().reason, Reason::Content);
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn version_runs_with_a_time_limit() {
        let root = std::env::temp_dir().join(format!("wovi-version-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        let script = |name: &str, body: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = root.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let ok = script("ok", r#"[ "$1" = --version ] && printf '1.2.3\nmore\n'"#);
        assert_eq!(run_version(&ok, VERSION_TIMEOUT).unwrap(), "1.2.3");
        let slow = script("slow", "exec sleep 10");
        let started = Instant::now();
        assert!(run_version(&slow, Duration::from_millis(300)).is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
        // Ends at once but leaves a sleeping process holding its output: still the deadline, and
        // that process is ended too.
        let pid_file = root.join("grandchild.pid");
        let body = format!("sleep 30 &\necho $! > '{}'\necho 1.2.3", pid_file.display());
        let holder = script("holder", &body);
        let started = Instant::now();
        let err = run_version(&holder, Duration::from_millis(500)).unwrap_err();
        assert!(err.contains("did not end"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        let grandchild: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        // Killed and waiting to be reaped (`Z` in Linux's `/proc`) counts as gone.
        let zombie = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "));
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            !crate::runtime::pid_alive(grandchild) || zombie(grandchild)
        });
        assert!(gone, "the sleeping grandchild {grandchild} was killed");
        assert!(run_version(&script("fails", "exit 3"), VERSION_TIMEOUT).is_err());
        assert!(run_version(&root.join("missing"), VERSION_TIMEOUT).is_err());
        std::fs::remove_dir_all(&root).ok();
    }
}
