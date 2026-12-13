//! Asks GitHub at most once a day whether a newer version is out, and says so once per version.
//! Nothing is downloaded or installed. Can be turned off.

use std::path::{Path, PathBuf};

use gpui::{ClickEvent, Context, prelude::*};
use serde::{Deserialize, Serialize};

use crate::release::{self, APP_VERSION};

use super::GraphEditor;
use super::components::toggle_row;
use super::toast::{Severity, ToastAction, ToastSpec};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `<store root>/update.json` on this PC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct UpdateCheck {
    enabled: bool,
    /// When GitHub was last asked, successfully or not (Unix ms).
    checked_ms: i64,
    /// The newest published version the last answer named.
    latest: String,
    /// The version the user was last told about.
    announced: String,
}

impl Default for UpdateCheck {
    fn default() -> Self {
        Self { enabled: true, checked_ms: 0, latest: String::new(), announced: String::new() }
    }
}

impl UpdateCheck {
    fn path(root: &Path) -> PathBuf {
        root.join("update.json")
    }

    pub(super) fn load(root: &Path) -> Self {
        std::fs::read(Self::path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self, root: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(root)?;
        Ok(std::fs::write(Self::path(root), serde_json::to_vec_pretty(self)?)?)
    }

    /// Whether to ask now. A time in the future (the clock was set back) counts as long ago.
    fn due(&self, now_ms: i64) -> bool {
        self.enabled && !(0..DAY_MS).contains(&(now_ms - self.checked_ms))
    }

    /// A newer version than this build, from the last answer.
    fn newer(&self) -> Option<&str> {
        release::is_newer(&self.latest, APP_VERSION).then_some(self.latest.as_str())
    }

    /// Takes in an answer. Returns the version to announce: newer and not announced before.
    fn answered(&mut self, latest: String) -> Option<String> {
        self.latest = latest;
        let new = self.newer()?.to_string();
        (self.announced != new).then(|| {
            self.announced = new.clone();
            new
        })
    }
}

impl GraphEditor {
    /// Called regularly from the poll loop; does nothing until a day has passed.
    pub(super) fn check_for_update(&mut self, cx: &mut Context<Self>) {
        let now = chrono::Local::now().timestamp_millis();
        if !self.update_check.due(now) {
            return;
        }
        // Counted before the answer, so being offline doesn't mean asking over and over. If that
        // can't be remembered across restarts, not asking at all keeps the once-a-day promise.
        self.update_check.checked_ms = now;
        if self.update_check.save(&self.store_root).is_err() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let latest = cx
                .background_executor()
                .spawn(async { release::version_of(&release::fetch(&release::latest_release_api()).ok()?) })
                .await;
            // No answer: tomorrow is early enough.
            let Some(latest) = latest else { return };
            this.update(cx, |this, cx| {
                let new = this.update_check.answered(latest);
                this.update_check.save(&this.store_root).ok();
                if let Some(v) = new.filter(|_| this.update_check.enabled) {
                    this.notice_spec(
                        ToastSpec::new(
                            Severity::Info,
                            format!("새 버전 v{v}이 나왔어요. 지금 쓰는 버전은 v{APP_VERSION}이에요."),
                        )
                        .with_key("update")
                        .with_action("릴리스 보기", ToastAction::OpenUrl(release::latest_release_page())),
                    );
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The line in the 알림 card that turns the check on and off.
    pub(super) fn render_update_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let on = self.update_check.enabled;
        let detail = match self.update_check.newer() {
            Some(v) => format!("v{v}을 받을 수 있어요. 지금 버전은 v{APP_VERSION}이에요."),
            None => format!("하루에 한 번 GitHub에 물어봐요. 지금 버전은 v{APP_VERSION}이에요."),
        };
        toggle_row("notify-update", "새 버전이 나왔을 때", detail, on).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.update_check.enabled = !on;
                if let Err(e) = this.update_check.save(&this.store_root) {
                    this.notice_error(format!("알림 설정을 저장하지 못했어요: {e:#}"));
                }
                cx.notify();
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let root = std::env::temp_dir().join(format!("aig-update-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(UpdateCheck::load(&root), UpdateCheck::default());
        let c = UpdateCheck { enabled: false, checked_ms: 5, ..Default::default() };
        c.save(&root).unwrap();
        assert_eq!(UpdateCheck::load(&root), c);
        std::fs::write(UpdateCheck::path(&root), "{").unwrap();
        assert_eq!(UpdateCheck::load(&root), UpdateCheck::default());
        std::fs::remove_dir_all(&root).ok();
    }
}
