//! `<store>/update.json` (docs/app-update-spec.md 6): the daily check, the file it chose, a version
//! ready to restart into, and the new app's "I started" mark.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::release_info::Asset;
use crate::release::{self, APP_VERSION};

pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// A downloaded and checked version (4.2): restarting switches to it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Staged {
    pub version: String,
    /// The new app (`Wovi.app` or the `.exe`), relative to the store folder, with `/`, so a store
    /// that moves (`~/.wovi` from 0.4.0) still finds it.
    pub path: String,
}

impl Staged {
    pub fn full_path(&self, store: &Path) -> PathBuf {
        self.path.split('/').filter(|p| !p.is_empty()).fold(store.to_path_buf(), |path, part| path.join(part))
    }
}

/// The new app's mark that it started (4.5). The old app writes one with `started_ms` 0 just before
/// it starts the new one, so the new one knows `from`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Applied {
    pub from: String,
    pub to: String,
    pub started_ms: i64,
}

/// `<store root>/update.json` on this PC. Files from before these fields read as before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateCheck {
    pub enabled: bool,
    /// When GitHub was last asked, successfully or not (Unix ms).
    pub checked_ms: i64,
    /// The newest published version the last answer named.
    pub latest: String,
    /// The version the user was last told about.
    pub announced: String,
    /// The file the last check chose for this PC.
    pub asset: Option<Asset>,
    pub staged: Option<Staged>,
    pub applied: Option<Applied>,
}

impl Default for UpdateCheck {
    fn default() -> Self {
        Self {
            enabled: true,
            checked_ms: 0,
            latest: String::new(),
            announced: String::new(),
            asset: None,
            staged: None,
            applied: None,
        }
    }
}

impl UpdateCheck {
    pub fn path(root: &Path) -> PathBuf {
        root.join("update.json")
    }

    pub fn load(root: &Path) -> Self {
        std::fs::read(Self::path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Writes the whole file at once (a temporary file renamed over it), since the old and the new
    /// app read and write it at the same time during a restart.
    pub fn save(&self, root: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(root)?;
        let tmp = root.join(format!("update.json.tmp-{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, Self::path(root)).inspect_err(|_| {
            std::fs::remove_file(&tmp).ok();
        })?;
        Ok(())
    }

    /// Loads, changes and saves the file: for the update's own steps, which run off the UI thread.
    /// The screen keeps its copy; it should take `staged` from what the step returns.
    pub fn change(root: &Path, f: impl FnOnce(&mut Self)) -> anyhow::Result<Self> {
        let mut state = Self::load(root);
        f(&mut state);
        state.save(root)?;
        Ok(state)
    }

    /// Whether to ask now. A time in the future (the clock was set back) counts as long ago.
    pub fn due(&self, now_ms: i64) -> bool {
        self.enabled && !(0..DAY_MS).contains(&(now_ms - self.checked_ms))
    }

    /// A newer version than this build, from the last answer.
    pub fn newer(&self) -> Option<&str> {
        release::is_newer(&self.latest, APP_VERSION).then_some(self.latest.as_str())
    }

    /// Takes in an answer. Returns the version to announce: newer and not announced before.
    pub fn answered(&mut self, latest: String) -> Option<String> {
        self.latest = latest;
        let new = self.newer()?.to_string();
        (self.announced != new).then(|| {
            self.announced = new.clone();
            new
        })
    }

    /// The version ready to restart into: newer than `current`, and its app still there.
    pub fn ready(&self, store: &Path, current: &str) -> Option<&Staged> {
        self.staged.as_ref().filter(|s| release::is_newer(&s.version, current) && s.full_path(store).exists())
    }

    /// The start-up rule for `staged` (6): dropped unless it is [`Self::ready`]. True when dropped.
    pub fn drop_stale_staged(&mut self, store: &Path, current: &str) -> bool {
        if self.staged.is_some() && self.ready(store, current).is_none() {
            self.staged = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("wovi-update-state-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        root
    }

    #[test]
    fn asks_once_a_day_and_never_when_turned_off() {
        let now = 1_800_000_000_000;
        let mut c = UpdateCheck::default();
        assert!(c.due(now));
        c.checked_ms = now;
        assert!(!c.due(now) && !c.due(now + DAY_MS - 1));
        assert!(c.due(now + DAY_MS));
        assert!(c.due(now - 1), "the clock was set back");
        c.enabled = false;
        assert!(!c.due(now + DAY_MS));
    }

    #[test]
    fn announces_each_newer_version_once() {
        let mut c = UpdateCheck::default();
        assert_eq!(c.answered(APP_VERSION.into()), None);
        assert_eq!(c.newer(), None);
        assert_eq!(c.answered("999.0.0".into()).as_deref(), Some("999.0.0"));
        assert_eq!(c.answered("999.0.0".into()), None);
        assert_eq!(c.newer(), Some("999.0.0"), "still shown in the settings");
        assert_eq!(c.answered("999.0.1".into()).as_deref(), Some("999.0.1"));
    }

    #[test]
    fn remembers_across_restarts_and_survives_a_broken_file() {
        let root = temp_root("restart");
        assert_eq!(UpdateCheck::load(&root), UpdateCheck::default());
        let c = UpdateCheck { enabled: false, checked_ms: 5, ..Default::default() };
        c.save(&root).unwrap();
        assert_eq!(UpdateCheck::load(&root), c);
        std::fs::write(UpdateCheck::path(&root), "{").unwrap();
        assert_eq!(UpdateCheck::load(&root), UpdateCheck::default());
        std::fs::remove_dir_all(&root).ok();
    }

    /// 8.10.
    #[test]
    fn an_old_file_still_reads_and_a_stale_staged_version_is_dropped() {
        let root = temp_root("staged");
        std::fs::create_dir_all(&root).unwrap();
        let old = r#"{"enabled":false,"checked_ms":7,"latest":"0.3.1","announced":"0.3.1"}"#;
        std::fs::write(UpdateCheck::path(&root), old).unwrap();
        let c = UpdateCheck::load(&root);
        assert_eq!((c.enabled, c.checked_ms, c.latest.as_str()), (false, 7, "0.3.1"));
        assert_eq!((c.asset.as_ref(), c.staged.as_ref(), c.applied.as_ref()), (None, None, None));

        std::fs::create_dir_all(root.join("updates/v1.2.4/app")).unwrap();
        std::fs::write(root.join("updates/v1.2.4/app/wovi.exe"), "new").unwrap();
        let staged = |v: &str| Staged { version: v.into(), path: format!("updates/v{v}/app/wovi.exe") };
        let mut c = UpdateCheck { staged: Some(staged("1.2.4")), ..Default::default() };
        assert!(!c.drop_stale_staged(&root, "1.2.3"), "newer and there: kept");
        assert_eq!(c.ready(&root, "1.2.3").unwrap().full_path(&root), root.join("updates/v1.2.4/app/wovi.exe"));
        c.save(&root).unwrap();
        assert_eq!(UpdateCheck::load(&root), c, "saved and read back");
        for current in ["1.2.4", "1.2.5"] {
            let mut c = c.clone();
            assert!(c.drop_stale_staged(&root, current), "{current}");
            assert_eq!(c.staged, None);
        }
        let mut gone = UpdateCheck { staged: Some(staged("1.2.5")), ..Default::default() };
        assert!(gone.drop_stale_staged(&root, "1.2.3"), "the file is not there");
        std::fs::remove_dir_all(&root).ok();
    }
}
