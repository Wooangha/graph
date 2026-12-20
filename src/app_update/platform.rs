//! Which build this is, whether it can replace itself (docs/app-update-spec.md 2.2, 3.3) and the
//! system tools the update runs (4.1).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::translocation::{system_original, valid_original};

/// Windows: no console window for the tools the update runs.
#[cfg_attr(not(windows), allow(dead_code))]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
    /// Linux and anything else: no app file in the releases.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    Arm64,
    X86_64,
    Other,
}

/// The build whose release file is taken: the running one's (`cfg!(target_os)`), so an x86_64 app
/// under Rosetta takes the x86_64 file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    pub os: Os,
    pub arch: Arch,
}

impl Platform {
    pub const fn current() -> Self {
        let os = if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else {
            Os::Other
        };
        let arch = if cfg!(target_arch = "aarch64") {
            Arch::Arm64
        } else if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else {
            Arch::Other
        };
        Self { os, arch }
    }

    /// The release files for this build, the new name first (3.2). Empty: none is published.
    pub fn asset_names(self) -> &'static [&'static str] {
        match (self.os, self.arch) {
            (Os::Mac, Arch::Arm64) => &["wovi-desktop-macos-arm64.zip", "ai-graph-desktop-macos-arm64.zip"],
            (Os::Mac, Arch::X86_64) => &["wovi-desktop-macos-x86_64.zip", "ai-graph-desktop-macos-x86_64.zip"],
            (Os::Windows, Arch::X86_64) => &["wovi-desktop-windows-x86_64.zip", "ai-graph-desktop-windows-x86_64.zip"],
            _ => &[],
        }
    }

    /// Whether the releases have an app file for this build at all.
    pub fn supported(self) -> bool {
        !self.asset_names().is_empty()
    }
}

/// 2.2, translocated, with `격리 풀고 다시 열기`.
pub const TRANSLOCATED_FIXABLE: &str = "macOS가 이 앱을 격리된 임시 위치에서 열었어요(격리 실행). 응용 프로그램 폴더에 있어도 내려받은 앱을 손으로 바꾸면 이렇게 돼요. 격리를 풀고 다시 열면 여기서 업데이트할 수 있어요.";
/// 2.2, translocated, where the app came from is not known or can't be written: what to do by hand.
/// Also the explanation under a failed `격리 풀고 다시 열기`.
pub const TRANSLOCATED_GUIDE: &str = "macOS가 이 앱을 격리된 임시 위치에서 열었어요(격리 실행). Finder에서 Wovi.app을 응용 프로그램 폴더로 옮겨 다시 열어 주세요. 이미 거기 있으면 터미널에서 xattr -dr com.apple.quarantine /Applications/Wovi.app을 실행한 뒤 다시 열어 주세요.";

/// Why this app can't replace itself, known before `업데이트` is pressed (2.2). The card then says
/// `v{새} 버전이 나왔어요. {text}` with `릴리스 보기`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// Linux, or an OS or architecture without an app file.
    Unsupported,
    /// Built with cargo, not from a release zip (3.3).
    BuiltFromSource,
    /// macOS runs the app from a read-only copy (App Translocation). `original`: the bundle it was
    /// copied from, when the system names it, it is this app and its folder can be written; then
    /// the card offers `격리 풀고 다시 열기` (4.3). `None`: the card only says what to do.
    Translocated { original: Option<PathBuf> },
    /// The app's folder can't be written: `P` on macOS, `D` on Windows.
    NotWritable(PathBuf),
}

impl Blocker {
    pub fn text(&self) -> String {
        match self {
            Blocker::Unsupported => "이 PC용 앱은 여기서 업데이트하지 않아요. 릴리스에서 받아 주세요.".into(),
            Blocker::BuiltFromSource => "직접 빌드한 앱이라 여기서 업데이트하지 않아요.".into(),
            Blocker::Translocated { original: Some(_) } => TRANSLOCATED_FIXABLE.into(),
            Blocker::Translocated { original: None } => TRANSLOCATED_GUIDE.into(),
            Blocker::NotWritable(dir) => format!("앱이 있는 폴더에 쓸 권한이 없어요: {}", dir.display()),
        }
    }
}

fn name_of(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// 3.3: macOS, an executable outside `<…>.app/Contents/MacOS/`; Windows, one in `target/debug` or
/// `target/release` (also `target/<triple>/release`, as the release job builds).
pub fn built_from_source(platform: Platform, exe: &Path) -> bool {
    let up = |n: usize| exe.ancestors().nth(n).map(name_of).unwrap_or("");
    match platform.os {
        Os::Mac => !(up(1) == "MacOS" && up(2) == "Contents" && up(3).ends_with(".app")),
        Os::Windows => {
            let is = |n: usize, name: &str| up(n).eq_ignore_ascii_case(name);
            (is(1, "debug") || is(1, "release")) && (is(2, "target") || is(3, "target"))
        }
        Os::Other => true,
    }
}

/// What a restart replaces: `T`, the first `*.app` above the executable on macOS, or `E`, the
/// executable itself, on Windows (4.3, 4.4). `None` elsewhere.
pub fn update_target(platform: Platform, exe: &Path) -> Option<PathBuf> {
    match platform.os {
        Os::Mac => exe.ancestors().skip(1).find(|p| name_of(p).ends_with(".app")).map(Path::to_path_buf),
        Os::Windows => Some(exe.to_path_buf()),
        Os::Other => None,
    }
}

/// The folder that must be writable: `P` or `D`.
pub fn update_dir(platform: Platform, exe: &Path) -> Option<PathBuf> {
    update_target(platform, exe).and_then(|t| t.parent().map(Path::to_path_buf))
}

/// 2.2 as a pure function: `dir_writable` is whether [`update_dir`] can be written.
pub fn update_blocker(platform: Platform, exe: &Path, dir_writable: bool) -> Option<Blocker> {
    if !platform.supported() {
        return Some(Blocker::Unsupported);
    }
    if built_from_source(platform, exe) {
        return Some(Blocker::BuiltFromSource);
    }
    if platform.os == Os::Mac && exe.to_string_lossy().contains("/AppTranslocation/") {
        return Some(Blocker::Translocated { original: None });
    }
    let dir = update_dir(platform, exe)?;
    (!dir_writable).then_some(Blocker::NotWritable(dir))
}

/// [`update_blocker`] for this running app. Touches the disk (a test file in the app's folder):
/// call it off the UI thread, once when the card is first shown and after each check.
pub fn update_blocker_now() -> Option<Blocker> {
    let platform = Platform::current();
    let Ok(exe) = std::env::current_exe() else { return Some(Blocker::Unsupported) };
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    // The folder is only tried when the earlier rows pass, so no test file lands in a cargo
    // `target` folder or a translocated copy.
    match update_blocker(platform, &exe, true) {
        None => {
            let writable = update_dir(platform, &exe).is_some_and(|dir| dir_writable(&dir));
            update_blocker(platform, &exe, writable)
        }
        Some(Blocker::Translocated { .. }) => {
            Some(Blocker::Translocated { original: translocated_original(platform, &exe) })
        }
        before => before,
    }
}

/// Where the translocated app at `exe` came from (4.3): the system's answer for its bundle, if it
/// is this app ([`valid_original`]) and its folder can be written (the quarantine mark is taken off
/// there). `None` off macOS.
fn translocated_original(platform: Platform, exe: &Path) -> Option<PathBuf> {
    let bundle = update_target(platform, exe)?;
    let original = valid_original(&system_original(&bundle)?, exe.file_name()?, Path::is_file)?;
    dir_writable(original.parent()?).then_some(original)
}

/// Whether a file can be created in `dir` (it is removed again).
pub fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".wovi-write-test-{}", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            std::fs::remove_file(&probe).ok();
            true
        }
        Err(_) => false,
    }
}

/// A system tool by absolute path (4.1): macOS `/usr/bin/<name>`, Windows
/// `%SystemRoot%\System32\<name>.exe`, so the login shell's PATH or Git Bash can't put another one
/// first. Elsewhere (tests on Linux) the one on PATH.
pub fn tool_path(os: Os, name: &str, system_root: Option<OsString>) -> PathBuf {
    match os {
        Os::Mac => PathBuf::from("/usr/bin").join(name),
        Os::Windows => {
            let root = system_root.filter(|r| !r.is_empty()).unwrap_or_else(|| OsString::from(r"C:\Windows"));
            PathBuf::from(root).join("System32").join(format!("{name}.exe"))
        }
        Os::Other => PathBuf::from(name),
    }
}

/// This PC's [`tool_path`].
pub fn tool(name: &str) -> PathBuf {
    tool_path(Platform::current().os, name, std::env::var_os("SystemRoot"))
}

/// A command for a tool: no stdin, and on Windows no console window.
pub fn tool_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC_ARM: Platform = Platform { os: Os::Mac, arch: Arch::Arm64 };
    const WIN: Platform = Platform { os: Os::Windows, arch: Arch::X86_64 };

    /// 8.8: each case gives its 2.2 reason.
    #[test]
    fn says_why_this_app_cannot_replace_itself() {
        let linux = Platform { os: Os::Other, arch: Arch::X86_64 };
        assert_eq!(update_blocker(linux, Path::new("/usr/bin/ai-graph"), true), Some(Blocker::Unsupported));
        let win_arm = Platform { os: Os::Windows, arch: Arch::Arm64 };
        assert_eq!(update_blocker(win_arm, Path::new("/c/Wovi/wovi.exe"), true), Some(Blocker::Unsupported));

        let app = Path::new("/Applications/Wovi.app/Contents/MacOS/wovi");
        let moved = Path::new("/private/var/folders/x/AppTranslocation/1234/d/Wovi.app/Contents/MacOS/wovi");
        // The pure rule doesn't know where it came from: `update_blocker_now` asks the system.
        assert_eq!(update_blocker(MAC_ARM, moved, true), Some(Blocker::Translocated { original: None }));
        assert_eq!(update_blocker(MAC_ARM, moved, false), Some(Blocker::Translocated { original: None }));
        let no_write = update_blocker(MAC_ARM, app, false);
        assert_eq!(no_write, Some(Blocker::NotWritable(PathBuf::from("/Applications"))));
        assert_eq!(no_write.unwrap().text(), "앱이 있는 폴더에 쓸 권한이 없어요: /Applications");
        assert_eq!(update_blocker(MAC_ARM, app, true), None, "4.3 replaces it");
        let cargo = Path::new("/Users/me/graph/target/release/ai-graph");
        assert_eq!(update_blocker(MAC_ARM, cargo, true), Some(Blocker::BuiltFromSource));

        let unzipped = Path::new("/c/Users/me/Wovi/ai-graph.exe");
        assert_eq!(update_blocker(WIN, unzipped, true), None);
        let program_files = update_blocker(WIN, unzipped, false);
        assert_eq!(program_files, Some(Blocker::NotWritable(PathBuf::from("/c/Users/me/Wovi"))));
        for built in ["/c/graph/target/debug/ai-graph.exe", "/c/graph/Target/Release/ai-graph.exe"] {
            assert_eq!(update_blocker(WIN, Path::new(built), true), Some(Blocker::BuiltFromSource), "{built}");
        }
        let triple = Path::new("/c/graph/target/x86_64-pc-windows-msvc/release/ai-graph.exe");
        assert_eq!(update_blocker(WIN, triple, true), Some(Blocker::BuiltFromSource));
        // A folder merely called `release` is not a cargo build.
        assert_eq!(update_blocker(WIN, Path::new("/c/apps/release/ai-graph.exe"), true), None);

        assert_eq!(Blocker::BuiltFromSource.text(), "직접 빌드한 앱이라 여기서 업데이트하지 않아요.");
        assert_eq!(Blocker::Unsupported.text(), "이 PC용 앱은 여기서 업데이트하지 않아요. 릴리스에서 받아 주세요.");
        let fixable = Blocker::Translocated { original: Some(PathBuf::from("/Applications/Wovi.app")) };
        assert_eq!(
            fixable.text(),
            "macOS가 이 앱을 격리된 임시 위치에서 열었어요(격리 실행). 응용 프로그램 폴더에 있어도 내려받은 앱을 손으로 \
             바꾸면 이렇게 돼요. 격리를 풀고 다시 열면 여기서 업데이트할 수 있어요."
        );
        assert_eq!(
            Blocker::Translocated { original: None }.text(),
            "macOS가 이 앱을 격리된 임시 위치에서 열었어요(격리 실행). Finder에서 Wovi.app을 응용 프로그램 폴더로 옮겨 \
             다시 열어 주세요. 이미 거기 있으면 터미널에서 xattr -dr com.apple.quarantine /Applications/Wovi.app을 \
             실행한 뒤 다시 열어 주세요."
        );
    }

    /// Off macOS a translocated-looking path never gets an original (no system to ask).
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn no_original_is_found_off_macos() {
        let moved = Path::new("/private/var/folders/x/AppTranslocation/1/d/Wovi.app/Contents/MacOS/wovi");
        assert_eq!(translocated_original(MAC_ARM, moved), None);
    }

    #[test]
    fn the_target_is_the_bundle_on_macos_and_the_exe_on_windows() {
        let exe = Path::new("/Applications/Wovi.app/Contents/MacOS/wovi");
        assert_eq!(update_target(MAC_ARM, exe), Some(PathBuf::from("/Applications/Wovi.app")));
        assert_eq!(update_dir(MAC_ARM, exe), Some(PathBuf::from("/Applications")));
        let exe = Path::new("/c/Wovi/ai-graph.exe");
        assert_eq!(update_target(WIN, exe).as_deref(), Some(exe));
        assert_eq!(update_target(Platform { os: Os::Other, arch: Arch::X86_64 }, exe), None);
    }

    /// 8.3a (the tool half): absolute paths, so no other curl or a GNU tar is picked up.
    #[test]
    fn tools_are_called_by_absolute_path() {
        assert_eq!(tool_path(Os::Mac, "curl", None), PathBuf::from("/usr/bin/curl"));
        assert_eq!(tool_path(Os::Mac, "ditto", None), PathBuf::from("/usr/bin/ditto"));
        let win = tool_path(Os::Windows, "curl", Some(r"D:\Win".into()));
        assert_eq!(win, PathBuf::from(r"D:\Win").join("System32").join("curl.exe"));
        let win = tool_path(Os::Windows, "tar", None);
        assert_eq!(win, PathBuf::from(r"C:\Windows").join("System32").join("tar.exe"));
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    }

    #[test]
    fn a_writable_folder_is_told_from_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("wovi-writable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(dir_writable(&dir));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the test file is gone");
        assert!(!dir_writable(&dir.join("missing")));
        std::fs::remove_dir_all(&dir).ok();
    }
}
