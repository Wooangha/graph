//! Images in a remote machine's chat log point at files on that machine (`/home/…/x.png`).
//! They are fetched once through its backend into a local cache and shown from there.
//!
//! The Markdown renderer has no editor at hand, so the machine on screen is kept here,
//! process-wide; the editor watches [`version`] to redraw when an image arrives.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::client::Backend;

struct Remote {
    backend: Backend,
    /// `<store>/remote-cache/<machine id>`.
    dir: PathBuf,
    /// Fetches running or failed (not retried until the machine changes).
    asked: HashSet<String>,
}

static REMOTE: Mutex<Option<Remote>> = Mutex::new(None);
static VERSION: AtomicU64 = AtomicU64::new(0);

/// The machine whose images are being shown: `None` for this PC.
pub(super) fn set_machine(remote: Option<(String, Backend)>, store_root: &Path) {
    let mut r = REMOTE.lock().unwrap_or_else(|e| e.into_inner());
    let dir_of = |id: &str| store_root.join("remote-cache").join(sanitize(id));
    if let (Some(cur), Some((id, backend))) = (r.as_ref(), remote.as_ref())
        && cur.dir == dir_of(id)
        && cur.backend.client.port() == backend.client.port()
    {
        return;
    }
    *r = remote.map(|(id, backend)| Remote {
        backend,
        dir: store_root.join("remote-cache").join(sanitize(&id)),
        asked: HashSet::new(),
    });
}

/// Bumped whenever a fetched image lands in the cache.
pub(super) fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

pub(super) fn is_remote() -> bool {
    REMOTE.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub(super) fn is_network_or_device_target(target: &str) -> bool {
    // Strip Markdown delimiters without decoding escapes a second time.
    crate::attachments::is_network_or_device_path(target)
        || crate::attachments::is_network_or_device_path(target.trim().trim_start_matches('<').trim_end_matches('>'))
}

fn remote_image_path(target: &str, path: &Path) -> Option<String> {
    if is_network_or_device_target(target) {
        return None;
    }
    let raw = path.to_string_lossy().replace('\\', "/");
    (raw.starts_with('/') && !raw.starts_with("//")).then_some(raw)
}

/// Where to show `path` from: the cached copy of a remote machine's file, fetched in the
/// background the first time (`None` until it is there).
pub(super) fn resolve(target: &str, path: &Path) -> Option<PathBuf> {
    let raw = remote_image_path(target, path)?;
    let mut guard = REMOTE.lock().unwrap_or_else(|e| e.into_inner());
    let r = guard.as_mut()?;
    let cached = r.dir.join(cache_name(&raw));
    if cached.is_file() {
        return Some(cached);
    }
    if r.asked.insert(raw.clone()) {
        let backend = r.backend.clone();
        let dir = r.dir.clone();
        std::thread::spawn(move || {
            let Ok(bytes) = backend.fetch_file(&raw) else { return };
            if std::fs::create_dir_all(&dir).is_err() {
                return;
            }
            let tmp = cached.with_extension("part");
            if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &cached).is_ok() {
                VERSION.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    None
}

/// A stable file name for a remote path, keeping its image extension.
fn cache_name(remote: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    remote.hash(&mut h);
    let ext = Path::new(remote)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("img")
        .to_ascii_lowercase();
    format!("{:016x}.{ext}", h.finish())
}

fn sanitize(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_names_are_stable_and_keep_the_extension() {
        let a = cache_name("/home/me/.ai-graph/attachments/a.PNG");
        assert_eq!(a, cache_name("/home/me/.ai-graph/attachments/a.PNG"));
        assert!(a.ends_with(".png"));
        assert_ne!(a, cache_name("/home/me/.ai-graph/attachments/b.PNG"));
        assert!(cache_name("/x/no-extension").ends_with(".img"));
        assert!(cache_name("/x/evil.png/../../y.sh;rm").ends_with(".img"));
    }

    #[test]
    fn this_pcs_paths_are_never_fetched() {
        assert!(resolve(r"C:\Users\me\a.png", Path::new(r"C:\Users\me\a.png")).is_none());
        assert!(resolve("//server/share/a.png", Path::new("//server/share/a.png")).is_none());
    }

    #[test]
    fn remote_image_paths_are_checked_before_cache_access() {
        for target in [
            r"\\server\share\a.png",
            r"\\?\UNC\server\share\a.png",
            r"\\.\pipe\a.png",
            "file://server/share/a.png",
            "file:///%5C%5Cserver/a.png",
            "%5C%5Cserver/a.png",
            r"/\server/a.png",
            "<file://server/share/a.png>",
        ] {
            assert_eq!(remote_image_path(target, Path::new("/otherwise-valid.png")), None, "{target:?}");
        }
        assert_eq!(
            remote_image_path("file:///home/me/a.png", Path::new("/home/me/a.png")),
            Some("/home/me/a.png".into())
        );
        assert_eq!(
            remote_image_path("file:///%255C%255Cserver/a.png", Path::new("/%5C%5Cserver/a.png")),
            Some("/%5C%5Cserver/a.png".into())
        );
    }

    #[test]
    fn machine_ids_become_safe_folder_names() {
        assert_eq!(sanitize("work box/../x"), "work_box____x");
    }
}
