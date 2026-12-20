//! App Translocation (docs/app-update-spec.md 2.2, 4.3 "미리 볼 것"): macOS runs a quarantined app
//! that was replaced by hand from a read-only random copy. The card asks the system where the copy
//! came from and, on the user's click, clears the quarantine mark there and opens that app again.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use super::after::{relaunch_args, run_open};
use super::platform::{tool, tool_command};

/// The attribute that makes macOS translocate the app.
pub const QUARANTINE: &str = "com.apple.quarantine";

/// `original`, the bundle macOS says the running copy came from, if it is this app: an absolute
/// `*.app` path with no `..`, not itself translocated, holding `Contents/MacOS/{exe_name}`
/// (`is_file`). Anything else is `None`, and the card only explains what to do.
pub fn valid_original(original: &Path, exe_name: &OsStr, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let plain = original.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    let app = original.extension().is_some_and(|e| e == "app");
    let exe_name_ok = !exe_name.is_empty() && Path::new(exe_name).components().count() == 1;
    // `has_root` with only root and plain names: absolute on macOS, and the same answer on every
    // system, so the rule is tested anywhere (a Windows drive is a prefix, refused).
    let ok = original.has_root()
        && plain
        && app
        && exe_name_ok
        && !original.to_string_lossy().contains("/AppTranslocation/")
        && is_file(&original.join("Contents").join("MacOS").join(exe_name));
    ok.then(|| original.to_path_buf())
}

/// Where macOS copied the translocated bundle `bundle` from, as the system says
/// (`SecTranslocateCreateOriginalPathForURL`). `None` when it is not translocated, the call is
/// missing or fails, and on other systems. Not checked yet: see [`valid_original`].
pub fn system_original(bundle: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        mac::original_of(bundle)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bundle;
        None
    }
}

/// `xattr`'s arguments: the quarantine mark off `original` and everything in it.
pub fn xattr_args(original: &Path) -> Vec<OsString> {
    vec!["-dr".into(), QUARANTINE.into(), original.as_os_str().to_owned()]
}

/// `open`'s arguments for opening `original` as a new instance (this one still runs until it
/// quits), with this app's own arguments. No `--after-update`: nothing was updated.
pub fn reopen_args(original: &Path, args: &[String]) -> Vec<OsString> {
    let mut out: Vec<OsString> = vec!["-n".into(), original.as_os_str().to_owned()];
    if !args.is_empty() {
        out.push("--args".into());
        out.extend(args.iter().map(OsString::from));
    }
    out
}

/// Why `격리 풀고 다시 열기` didn't get through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnquarantineError {
    /// `xattr` failed, or the mark is still on the bundle.
    Clear(String),
    /// The mark is gone but `open` failed: opening the app by hand now works.
    Reopen(String),
}

impl UnquarantineError {
    /// The card's red line (2.2).
    pub fn text(&self) -> String {
        match self {
            UnquarantineError::Clear(why) => format!("격리를 풀지 못했어요: {why}"),
            UnquarantineError::Reopen(why) => format!("격리는 풀었지만 다시 열지 못했어요: {why}"),
        }
    }
}

/// The first line of a tool's complaint, or its exit status.
fn complaint(stderr: &[u8], status: std::process::ExitStatus) -> String {
    let text = String::from_utf8_lossy(stderr);
    match text.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) => line.to_string(),
        None => format!("xattr {status}"),
    }
}

/// `격리 풀고 다시 열기` (2.2, 4.3): `/usr/bin/xattr -dr com.apple.quarantine {original}` (the path
/// as an argument, no shell), then `/usr/bin/open -n {original}`. On success the caller ends this
/// app (`save_and_stop_all()`, `cx.quit()`). Blocks: call it off the UI thread.
pub fn unquarantine_and_reopen(original: &Path) -> Result<(), UnquarantineError> {
    let out = tool_command(tool("xattr"))
        .args(xattr_args(original))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| UnquarantineError::Clear(e.to_string()))?;
    if !out.status.success() {
        return Err(UnquarantineError::Clear(complaint(&out.stderr, out.status)));
    }
    if quarantined(original) == Some(true) {
        return Err(UnquarantineError::Clear("격리 표시가 그대로 남아 있어요".into()));
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_open(&reopen_args(original, &relaunch_args(&args))).map_err(|e| UnquarantineError::Reopen(e.to_string()))
}

/// Whether `path` itself still has the quarantine mark. `None`: can't tell (other systems, or the
/// attribute couldn't be read).
fn quarantined(path: &Path) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        mac::has_xattr(path, QUARANTINE)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}

/// Security.framework's translocation calls, looked up at run time (`dlopen`/`dlsym`): a macOS
/// without them gives `None` instead of an app that doesn't start. CoreFoundation for the `CFURL`s.
#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{CStr, CString, OsStr, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};

    type CFTypeRef = *const c_void;
    type CFURLRef = *const c_void;
    type CFErrorRef = *mut c_void;
    type CFAllocatorRef = *const c_void;
    type CFIndex = isize;
    type Boolean = u8;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: CFAllocatorRef,
            buffer: *const u8,
            buf_len: CFIndex,
            is_directory: Boolean,
        ) -> CFURLRef;
        fn CFURLGetFileSystemRepresentation(
            url: CFURLRef,
            resolve_against_base: Boolean,
            buffer: *mut u8,
            max_buf_len: CFIndex,
        ) -> Boolean;
        fn CFRelease(cf: CFTypeRef);
    }

    /// `Boolean SecTranslocateIsTranslocatedURL(CFURLRef path, bool *isTranslocated, CFErrorRef *error)`.
    type IsTranslocatedFn = unsafe extern "C" fn(CFURLRef, *mut bool, *mut CFErrorRef) -> Boolean;
    /// `CFURLRef SecTranslocateCreateOriginalPathForURL(CFURLRef translocatedPath, CFErrorRef *error)`.
    type CreateOriginalFn = unsafe extern "C" fn(CFURLRef, *mut CFErrorRef) -> CFURLRef;

    const SECURITY: &CStr = c"/System/Library/Frameworks/Security.framework/Security";

    /// A CoreFoundation object we own (a `Create` call's result): released once.
    struct Owned(CFTypeRef);

    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a non-null object from a `Create` call, released only here.
                unsafe { CFRelease(self.0) }
            }
        }
    }

    /// The `dlopen` handle, closed when done.
    struct Library(*mut c_void);

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: a handle `dlopen` gave; nothing from it is used after this.
            unsafe { libc::dlclose(self.0) };
        }
    }

    /// Releases the error a call may have set (it is ours under the Create rule).
    fn drop_error(error: CFErrorRef) {
        drop(Owned(error.cast_const()));
    }

    pub fn original_of(bundle: &Path) -> Option<PathBuf> {
        // SAFETY: a nul-terminated path; the handle is checked before use.
        let handle = unsafe { libc::dlopen(SECURITY.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        // Declared first, dropped last: after every CF object below is released.
        let library = Library(handle);
        // SAFETY: a valid handle and nul-terminated names; a missing symbol is null.
        let (is_sym, create_sym) = unsafe {
            (
                libc::dlsym(library.0, c"SecTranslocateIsTranslocatedURL".as_ptr()),
                libc::dlsym(library.0, c"SecTranslocateCreateOriginalPathForURL".as_ptr()),
            )
        };
        if is_sym.is_null() || create_sym.is_null() {
            return None;
        }
        // SAFETY: the symbols have these C signatures (SecTranslocate.h, macOS 10.12+).
        let is_translocated: IsTranslocatedFn = unsafe { std::mem::transmute::<*mut c_void, IsTranslocatedFn>(is_sym) };
        // SAFETY: as above.
        let create_original: CreateOriginalFn =
            unsafe { std::mem::transmute::<*mut c_void, CreateOriginalFn>(create_sym) };

        let bytes = bundle.as_os_str().as_bytes();
        // SAFETY: the buffer and its length match; the default allocator (null).
        let url = Owned(unsafe {
            CFURLCreateFromFileSystemRepresentation(null(), bytes.as_ptr(), bytes.len() as CFIndex, 1)
        });
        if url.0.is_null() {
            return None;
        }

        let mut translocated = false;
        let mut error: CFErrorRef = null_mut();
        // SAFETY: a valid URL and pointers to live locals.
        let ok = unsafe { is_translocated(url.0, &mut translocated, &mut error) };
        drop_error(error);
        if ok == 0 || !translocated {
            return None;
        }

        let mut error: CFErrorRef = null_mut();
        // SAFETY: as above; the result follows the Create rule and is released by `Owned`.
        let original = Owned(unsafe { create_original(url.0, &mut error) });
        drop_error(error);
        if original.0.is_null() {
            return None;
        }

        let mut buf = [0u8; libc::PATH_MAX as usize];
        // SAFETY: the buffer is as long as said; CF writes a nul-terminated path into it.
        let ok = unsafe { CFURLGetFileSystemRepresentation(original.0, 1, buf.as_mut_ptr(), buf.len() as CFIndex) };
        if ok == 0 {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&buf).ok()?;
        (!path.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(path.to_bytes())))
    }

    /// Whether `path` has the extended attribute `name` (not following a link). `None`: unreadable.
    pub fn has_xattr(path: &Path, name: &str) -> Option<bool> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let name = CString::new(name).ok()?;
        // SAFETY: nul-terminated strings; a null buffer of size 0 only asks for the size.
        let n = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), null_mut(), 0, 0, libc::XATTR_NOFOLLOW) };
        if n >= 0 {
            return Some(true);
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOATTR) => Some(false),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "wovi";

    fn only(files: &'static [&'static str]) -> impl Fn(&Path) -> bool {
        move |p| files.iter().any(|f| Path::new(f) == p)
    }

    /// 2.2: the system's answer is used only when it is this app, somewhere real.
    #[test]
    fn the_original_is_taken_only_when_it_is_this_app() {
        let there =
            only(&["/Applications/Wovi.app/Contents/MacOS/wovi", "/Users/me/Apps/Wovi.app/Contents/MacOS/wovi"]);
        let exe = OsStr::new(EXE);
        let ok = |p: &str| valid_original(Path::new(p), exe, &there);
        assert_eq!(ok("/Applications/Wovi.app"), Some(PathBuf::from("/Applications/Wovi.app")));
        assert_eq!(ok("/Users/me/Apps/Wovi.app"), Some(PathBuf::from("/Users/me/Apps/Wovi.app")));
        for bad in [
            "Applications/Wovi.app",
            "/Applications/Wovi",
            "/Applications/Other.app",
            "/Applications/../Applications/Wovi.app",
            "/private/var/folders/x/AppTranslocation/1/d/Wovi.app",
            "/.app",
            "",
        ] {
            assert_eq!(ok(bad), None, "{bad:?}");
        }
        // The bundle is there but its executable has another name: not this app.
        assert_eq!(valid_original(Path::new("/Applications/Wovi.app"), OsStr::new("ai-graph"), &there), None);
        // An exe name that is a path is refused.
        assert_eq!(valid_original(Path::new("/Applications/Wovi.app"), OsStr::new("../x"), |_| true), None);
        assert_eq!(valid_original(Path::new("/Applications/Wovi.app"), OsStr::new(""), |_| true), None);
        // Translocated paths are refused even when the exe is there.
        let moved = Path::new("/private/var/folders/x/AppTranslocation/1/d/Wovi.app");
        assert_eq!(valid_original(moved, exe, |_| true), None);
    }

    /// 4.1, 2.2: the tools get the path as one argument, no shell; no `--after-update`.
    #[test]
    fn the_fix_calls_xattr_then_open_with_the_path_as_an_argument() {
        let original = Path::new("/Applications/My Wovi; rm -rf ~.app");
        let xattr = xattr_args(original);
        assert_eq!(xattr, [OsString::from("-dr"), "com.apple.quarantine".into(), original.as_os_str().to_owned()]);
        assert_eq!(reopen_args(original, &[]), [OsString::from("-n"), original.as_os_str().to_owned()]);
        let args = relaunch_args(&["--after-update".into(), "42".into(), "project".into()]);
        assert_eq!(
            reopen_args(original, &args),
            [OsString::from("-n"), original.as_os_str().to_owned(), "--args".into(), "project".into()]
        );
        assert_eq!(tool_path_for_mac("xattr"), PathBuf::from("/usr/bin/xattr"));
    }

    fn tool_path_for_mac(name: &str) -> PathBuf {
        super::super::platform::tool_path(super::super::platform::Os::Mac, name, None)
    }

    #[test]
    fn a_failed_fix_says_which_half_failed() {
        let clear = UnquarantineError::Clear("Operation not permitted".into());
        assert_eq!(clear.text(), "격리를 풀지 못했어요: Operation not permitted");
        let reopen = UnquarantineError::Reopen("open: LSOpenURLsWithRole() failed".into());
        assert_eq!(reopen.text(), "격리는 풀었지만 다시 열지 못했어요: open: LSOpenURLsWithRole() failed");
    }

    #[cfg(unix)]
    #[test]
    fn the_complaint_is_the_first_line_or_the_status() {
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw(1 << 8);
        assert_eq!(
            complaint(b"\n  xattr: [Errno 1] Operation not permitted\nmore\n", status),
            "xattr: [Errno 1] Operation not permitted"
        );
        assert!(complaint(b"", status).starts_with("xattr "), "{}", complaint(b"", status));
    }

    /// Off macOS nothing is asked of the system.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_systems_find_no_original() {
        assert_eq!(system_original(Path::new("/private/var/folders/x/AppTranslocation/1/d/Wovi.app")), None);
        assert_eq!(quarantined(Path::new("/")), None);
    }
}
