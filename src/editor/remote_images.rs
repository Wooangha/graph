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

/// Where to show `path` from: the cached copy of a remote machine's file, fetched in the
/// background the first time (`None` until it is there).
pub(super) fn resolve(path: &Path) -> Option<PathBuf> {
    let raw = path.to_string_lossy().replace('\\', "/");
    // Only remote (POSIX) absolute paths; this PC's own files are shown directly.
    if !raw.starts_with('/') || raw.starts_with("//") {
        return None;
    }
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
        assert!(resolve(Path::new(r"C:\Users\me\a.png")).is_none());
        assert!(resolve(Path::new("//server/share/a.png")).is_none());
    }

    #[test]
    fn machine_ids_become_safe_folder_names() {
        assert_eq!(sanitize("work box/../x"), "work_box____x");
    }
}
