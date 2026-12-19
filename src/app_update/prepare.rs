//! From the release to `준비됨` in one OS-independent function (docs/app-update-spec.md 4.2, last
//! bullet): Linux tests run it end to end with a Windows-shaped zip.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::download::{Progress, Stage, UpdateLock, download, updates_dir};
use super::error::{Reason, UpdateError};
use super::platform::{Os, Platform};
use super::release_info::{Check, Source, assess, fetch_release};
use super::state::{Staged, UpdateCheck};
use super::unpack::{
    check_bundle, check_content, check_links, check_listing, check_signature, extract_zip, list_zip, read_tree,
};
use crate::release::APP_VERSION;

/// Runs the new executable's `--version` and returns its first line.
pub type VersionProbe<'a> = dyn Fn(&Path) -> Result<String, String> + Sync + 'a;

/// Everything [`prepare_update_with`] needs; tests swap the platform, the version and the probe.
pub struct Prepare<'a> {
    pub source: &'a Source,
    /// Which app file and which content checks: the running build's in the app.
    pub platform: Platform,
    /// The running version (`APP_VERSION`).
    pub current: &'a str,
    pub store: &'a Path,
    pub progress: &'a Progress,
    pub cancel: &'a AtomicBool,
    pub probe: &'a VersionProbe<'a>,
}

/// Reads the release again, downloads this PC's file, checks it and unpacks it under
/// `<store>/updates/v{new}/app/`, then records `staged` in `update.json`. Blocks for minutes: run it
/// off the UI thread. `progress` tells how far it is, `cancel` stops it (then
/// [`Reason::Cancelled`], nothing left behind).
pub fn prepare_update(
    source: &Source,
    platform: Platform,
    store: &Path,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Result<Staged, UpdateError> {
    let probe = super::unpack::version_probe;
    prepare_update_with(&Prepare { source, platform, current: APP_VERSION, store, progress, cancel, probe: &probe })
}

fn cancelled(cancel: &AtomicBool) -> Result<(), UpdateError> {
    if cancel.load(Ordering::Relaxed) { Err(UpdateError::cancelled()) } else { Ok(()) }
}

pub fn prepare_update_with(p: &Prepare<'_>) -> Result<Staged, UpdateError> {
    p.progress.set_stage(Stage::Starting);
    cancelled(p.cancel)?;
    let _lock = UpdateLock::acquire(p.store)?;
    let release = fetch_release(p.source)?;
    // Checked again here: never a version that is not newer, whatever the card showed (8.1).
    let (version, asset) = match assess(&release, p.current, p.platform, None, p.source)? {
        Check::Available { version, asset } => (version, asset),
        other => return Err(UpdateError::new(Reason::BadRelease, format!("{other:?}, running {}", p.current))),
    };
    cancelled(p.cancel)?;
    // Only one version is kept: other versions' folders and unfinished files go. The lock and
    // another window's lock on its way in (`.lock-{pid}-{n}.tmp`) stay.
    let updates = updates_dir(p.store);
    if let Ok(items) = std::fs::read_dir(&updates) {
        for item in items.flatten().filter(|i| !i.file_name().to_string_lossy().starts_with(".lock")) {
            let path = item.path();
            if path.is_dir() {
                std::fs::remove_dir_all(&path).ok()
            } else {
                std::fs::remove_file(&path).ok()
            };
        }
    }
    UpdateCheck::change(p.store, |s| s.staged = None).ok();
    let dir = updates.join(format!("v{version}"));
    std::fs::create_dir_all(&dir).map_err(|e| UpdateError::io(Reason::Interrupted, "updates folder", &e))?;
    let staged = stage(p, &version, &asset, &dir);
    if staged.is_err() {
        std::fs::remove_dir_all(&dir).ok();
    }
    let staged = staged?;
    UpdateCheck::change(p.store, |s| {
        s.staged = Some(staged.clone());
        s.asset = Some(asset.clone());
    })
    .map_err(|e| {
        std::fs::remove_dir_all(&dir).ok();
        match e.downcast_ref::<std::io::Error>() {
            Some(io) => UpdateError::io(Reason::Interrupted, "saving update.json", io),
            None => UpdateError::new(Reason::Interrupted, format!("saving update.json: {e:#}")),
        }
    })?;
    Ok(staged)
}

fn stage(
    p: &Prepare<'_>,
    version: &str,
    asset: &super::release_info::Asset,
    dir: &Path,
) -> Result<Staged, UpdateError> {
    let zip = download(asset, dir, p.progress, p.cancel)?;
    p.progress.set_stage(Stage::Verifying);
    cancelled(p.cancel)?;
    check_listing(&list_zip(&zip)?)?;
    let app_dir = dir.join("app");
    extract_zip(&zip, &app_dir)?;
    std::fs::remove_file(&zip).ok();
    cancelled(p.cancel)?;
    let entries = read_tree(&app_dir).map_err(|e| UpdateError::new(Reason::Unpack, e.to_string()))?;
    check_links(&app_dir, &entries)?;
    let top = check_content(p.platform.os, &entries)?;
    let app = app_dir.join(&top);
    let exe = if p.platform.os == Os::Mac {
        let exe = check_bundle(&app, version)?;
        if cfg!(target_os = "macos") {
            check_signature(&app)?;
        }
        exe
    } else {
        app.clone()
    };
    let said = (p.probe)(&exe).map_err(|e| UpdateError::new(Reason::Content, format!("--version: {e}")))?;
    if said != version {
        return Err(UpdateError::new(Reason::Content, format!("--version says {said:?}, the release {version}")));
    }
    cancelled(p.cancel)?;
    Ok(Staged { version: version.to_string(), path: format!("updates/v{version}/app/{top}") })
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::super::platform::Arch;
    use super::*;
    use crate::release;

    const WIN: Platform = Platform { os: Os::Windows, arch: Arch::X86_64 };
    const NAME: &str = "wovi-desktop-windows-x86_64.zip";

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// A zip without compression: enough for `unzip`, `tar.exe` and `ditto`, with no zip tool on
    /// the test machine.
    pub(crate) fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let header = |sig: u32, central: bool| {
                let mut h = Vec::new();
                h.extend(sig.to_le_bytes());
                if central {
                    h.extend(20u16.to_le_bytes()); // made by
                }
                h.extend(20u16.to_le_bytes()); // needed
                h.extend(0u16.to_le_bytes()); // flags
                h.extend(0u16.to_le_bytes()); // stored
                h.extend(0u16.to_le_bytes()); // time
                h.extend(0x21u16.to_le_bytes()); // 1980-01-01
                h.extend(crc.to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((name.len() as u16).to_le_bytes());
                h.extend(0u16.to_le_bytes()); // extra
                if central {
                    h.extend(0u16.to_le_bytes()); // comment
                    h.extend(0u16.to_le_bytes()); // disk
                    h.extend(0u16.to_le_bytes()); // internal
                    let external: u32 = if name.ends_with('/') { 0x10 } else { 0 };
                    h.extend(external.to_le_bytes());
                    h.extend(offset.to_le_bytes());
                }
                h.extend(name.as_bytes());
                h
            };
            out.extend(header(0x0403_4b50, false));
            out.extend_from_slice(data);
            central.extend(header(0x0201_4b50, true));
        }
        let cd_offset = out.len() as u32;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn sha256(bytes: &[u8]) -> String {
        use sha2::{Digest as _, Sha256};
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A release feed on 127.0.0.1: `/latest.json` and the zip, counting the zip's downloads.
    struct Feed {
        server: Arc<tiny_http::Server>,
        url: String,
        downloads: Arc<AtomicUsize>,
    }

    impl Drop for Feed {
        fn drop(&mut self) {
            self.server.unblock();
        }
    }

    fn feed(version: &str, zip: Vec<u8>, digest: String, file_base: Option<String>) -> Feed {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let base = format!("http://{}", server.server_addr());
        let file_url = format!("{}/files/{NAME}", file_base.unwrap_or(base.clone()));
        let json = serde_json::json!({
            "tag_name": format!("v{version}"),
            "assets": [{ "name": NAME, "size": zip.len(), "digest": digest, "browser_download_url": file_url }],
        })
        .to_string();
        let downloads = Arc::new(AtomicUsize::new(0));
        let (s, count) = (server.clone(), downloads.clone());
        std::thread::spawn(move || {
            for request in s.incoming_requests() {
                let response = if request.url() == "/latest.json" {
                    tiny_http::Response::from_data(json.clone().into_bytes())
                } else if request.url() == format!("/files/{NAME}") {
                    count.fetch_add(1, Ordering::SeqCst);
                    tiny_http::Response::from_data(zip.clone())
                } else {
                    tiny_http::Response::from_data(Vec::new()).with_status_code(404)
                };
                request.respond(response).ok();
            }
        });
        Feed { url: format!("{base}/latest.json"), server, downloads }
    }

    fn windows_zip(version: &str) -> Vec<u8> {
        stored_zip(&[("wovi.exe", format!("fake wovi {version}").as_bytes()), ("README.md", b"# Wovi")])
    }

    fn temp_store(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wovi-prepare-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The test's `--version`: reads the fake exe instead of running it.
    fn fake_probe(exe: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(exe).map_err(|e| e.to_string())?;
        text.strip_prefix("fake wovi ").map(str::to_string).ok_or(text)
    }

    fn run(store: &Path, feed_url: &str, cancel: &AtomicBool) -> Result<Staged, UpdateError> {
        // The same reading as `WOVI_UPDATE_FEED` (the variable itself is not set: tests run side
        // by side in one process).
        let (source, _) = Source::from_values(Some(feed_url.to_string()), None);
        assert!(source.is_feed());
        let progress = Progress::new();
        let p = Prepare {
            source: &source,
            platform: WIN,
            current: "1.0.0",
            store,
            progress: &progress,
            cancel,
            probe: &fake_probe,
        };
        prepare_update_with(&p)
    }

    fn files_under(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(tree) = read_tree(dir) {
            out.extend(tree.into_iter().map(|e| e.path));
        }
        out
    }

    /// 8.15.
    #[test]
    fn a_windows_release_from_a_local_feed_is_downloaded_checked_and_staged() {
        let zip = windows_zip("9.0.0");
        let feed = feed("9.0.0", zip.clone(), format!("sha256:{}", sha256(&zip)), None);
        let store = temp_store("ok");
        // Left by an earlier run: another version and an unfinished file.
        std::fs::create_dir_all(store.join("updates/v8.0.0/app")).unwrap();
        std::fs::write(store.join("updates/x.zip.part"), "half").unwrap();
        let staged = run(&store, &feed.url, &AtomicBool::new(false)).unwrap();
        assert_eq!(staged, Staged { version: "9.0.0".into(), path: "updates/v9.0.0/app/wovi.exe".into() });
        assert_eq!(std::fs::read_to_string(staged.full_path(&store).unwrap()).unwrap(), "fake wovi 9.0.0");
        let saved = UpdateCheck::load(&store);
        assert_eq!(saved.staged.as_ref(), Some(&staged));
        assert_eq!(saved.asset.as_ref().map(|a| a.name.as_str()), Some(NAME));
        assert_eq!(saved.ready(&store, "1.0.0"), Some(&staged));
        assert_eq!(
            files_under(&store.join("updates")),
            ["v9.0.0", "v9.0.0/app", "v9.0.0/app/README.md", "v9.0.0/app/wovi.exe"]
        );
        std::fs::remove_dir_all(&store).ok();
    }

    /// 8.1: not newer, nothing is downloaded.
    #[test]
    fn the_same_or_a_lower_version_is_never_downloaded() {
        for version in ["1.0.0", "0.9.0"] {
            let zip = windows_zip(version);
            let feed = feed(version, zip.clone(), format!("sha256:{}", sha256(&zip)), None);
            let store = temp_store(&format!("old-{version}"));
            let err = run(&store, &feed.url, &AtomicBool::new(false)).unwrap_err();
            assert_eq!(err.reason, Reason::BadRelease, "{version}");
            assert_eq!(feed.downloads.load(Ordering::SeqCst), 0);
            assert_eq!(UpdateCheck::load(&store).staged, None);
            std::fs::remove_dir_all(&store).ok();
        }
    }

    /// 8.16: a wrong digest.
    #[test]
    fn a_file_that_differs_from_the_release_is_removed_and_not_staged() {
        let zip = windows_zip("9.0.0");
        let feed = feed("9.0.0", zip, format!("sha256:{}", "ab".repeat(32)), None);
        let store = temp_store("digest");
        let err = run(&store, &feed.url, &AtomicBool::new(false)).unwrap_err();
        assert_eq!(err.text(), "받은 파일이 릴리스와 달라요");
        assert_eq!(feed.downloads.load(Ordering::SeqCst), 1);
        assert_eq!(UpdateCheck::load(&store).staged, None);
        assert!(files_under(&store.join("updates")).is_empty(), "{:?}", files_under(&store.join("updates")));
        std::fs::remove_dir_all(&store).ok();
    }

    #[test]
    fn the_wrong_version_inside_or_a_file_elsewhere_is_refused() {
        let zip = windows_zip("8.9.9");
        let feed1 = feed("9.0.0", zip.clone(), format!("sha256:{}", sha256(&zip)), None);
        let store = temp_store("inside");
        assert_eq!(run(&store, &feed1.url, &AtomicBool::new(false)).unwrap_err().reason, Reason::Content);
        assert!(files_under(&store.join("updates")).is_empty());

        let zip = stored_zip(&[("../evil.exe", b"x"), ("wovi.exe", b"fake wovi 9.0.0")]);
        let feed2 = feed("9.0.0", zip.clone(), format!("sha256:{}", sha256(&zip)), None);
        assert_eq!(run(&store, &feed2.url, &AtomicBool::new(false)).unwrap_err().reason, Reason::Content);
        assert!(!store.join("evil.exe").exists() && !store.join("updates/evil.exe").exists());

        // The feed names a file on another origin.
        let zip = windows_zip("9.0.0");
        let feed3 = feed("9.0.0", zip.clone(), format!("sha256:{}", sha256(&zip)), Some("http://127.0.0.1:9".into()));
        assert_eq!(run(&store, &feed3.url, &AtomicBool::new(false)).unwrap_err().reason, Reason::BadRelease);
        assert_eq!(feed3.downloads.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(&store).ok();
    }

    /// Serves the feed's JSON and then a zip that stops early (`cut`) or trickles until cancelled.
    fn raw_feed(size: usize, cut: bool) -> (String, std::thread::JoinHandle<()>) {
        raw_feed_with(size, Some(size), cut)
    }

    /// [`raw_feed`] whose file says `length` in `Content-Length` (`None`: not at all).
    fn raw_feed_with(size: usize, length: Option<usize>, cut: bool) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let json = serde_json::json!({
            "tag_name": "v9.0.0",
            "assets": [{ "name": NAME, "size": size, "digest": format!("sha256:{}", "ab".repeat(32)),
                         "browser_download_url": format!("{base}/files/{NAME}") }],
        })
        .to_string();
        // Never waits forever: a run cancelled before it asked for the file never connects
        // again, and the test still joins this thread.
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let Some(mut conn) = accept_until(&listener, deadline) else { return };
                let mut buf = [0u8; 4096];
                let n = conn.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                if head.starts_with("GET /latest.json") {
                    let reply =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}", json.len());
                    conn.write_all(reply.as_bytes()).ok();
                    continue;
                }
                let length = length.map_or(String::new(), |n| format!("Content-Length: {n}\r\n"));
                conn.write_all(format!("HTTP/1.1 200 OK\r\n{length}Connection: close\r\n\r\n").as_bytes()).ok();
                conn.write_all(&vec![b'z'; 1000]).ok();
                if cut {
                    return; // closed early
                }
                // Trickles until curl is killed.
                for _ in 0..200 {
                    std::thread::sleep(Duration::from_millis(50));
                    if conn.write_all(b"z").is_err() {
                        return;
                    }
                }
                return;
            }
        });
        (format!("{base}/latest.json"), handle)
    }

    /// The next connection to `listener` (non-blocking), or `None` once `deadline` passed.
    fn accept_until(listener: &TcpListener, deadline: std::time::Instant) -> Option<std::net::TcpStream> {
        loop {
            match listener.accept() {
                Ok((conn, _)) => {
                    // Some systems hand on the listener's non-blocking mode; this one talks plainly.
                    conn.set_nonblocking(false).ok()?;
                    return Some(conn);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        }
    }

    /// 8.16: the server stops in the middle.
    #[test]
    fn a_download_cut_off_is_said_so_and_leaves_nothing() {
        let (url, server) = raw_feed(100_000, true);
        let store = temp_store("cut");
        let err = run(&store, &url, &AtomicBool::new(false)).unwrap_err();
        assert_eq!(err.text(), "받다가 끊겼어요", "{err}");
        server.join().ok();
        assert!(files_under(&store.join("updates")).is_empty());
        std::fs::remove_dir_all(&store).ok();
    }

    /// A file bigger than the release says: refused by curl when the server says so first
    /// (`--max-filesize`), else stopped once the `.part` grows past it.
    #[test]
    fn a_download_bigger_than_the_release_is_stopped_and_leaves_nothing() {
        for (name, length) in [("big-said", Some(5_000)), ("big-unsaid", None)] {
            let (url, server) = raw_feed_with(500, length, false);
            let store = temp_store(name);
            let started = std::time::Instant::now();
            let err = run(&store, &url, &AtomicBool::new(false)).unwrap_err();
            assert_eq!(err.text(), "받은 파일이 릴리스와 달라요", "{name}: {err}");
            assert!(started.elapsed() < Duration::from_secs(8), "{name}: stopped, not read to the end");
            server.join().ok();
            assert!(files_under(&store.join("updates")).is_empty(), "{name}");
            assert!(!store.join("updates/.lock").exists(), "{name}: the lock is let go");
            std::fs::remove_dir_all(&store).ok();
        }
    }

    /// 8.16: cancelled while downloading.
    #[test]
    fn a_cancelled_download_leaves_no_part_file() {
        let (url, server) = raw_feed(100_000, false);
        let store = temp_store("cancel");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let part = store.join(format!("updates/v9.0.0/{NAME}.part"));
        let watcher = std::thread::spawn(move || {
            // Cancel once the download has begun.
            for _ in 0..200 {
                if part.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            flag.store(true, Ordering::Relaxed);
        });
        let err = run(&store, &url, &cancel).unwrap_err();
        watcher.join().unwrap();
        assert!(err.is_cancelled(), "{err}");
        server.join().ok();
        assert!(files_under(&store.join("updates")).is_empty(), "{:?}", files_under(&store.join("updates")));
        assert!(!store.join("updates/.lock").exists(), "the lock is let go");
        std::fs::remove_dir_all(&store).ok();
    }

    #[test]
    fn our_zip_writer_makes_what_the_system_tool_lists() {
        let dir = temp_store("zip");
        let zip = dir.join("t.zip");
        std::fs::write(&zip, stored_zip(&[("ai-graph.exe", b"x"), ("README.md", b"y")])).unwrap();
        assert_eq!(list_zip(&zip).unwrap(), ["ai-graph.exe", "README.md"]);
        extract_zip(&zip, &dir.join("out")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("out/README.md")).unwrap(), "y");
        assert_eq!(release::file_sha256(&dir.join("out/ai-graph.exe")).unwrap(), sha256(b"x"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
