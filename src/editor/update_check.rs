//! The 앱 업데이트 card in 개요 → 설정 (docs/app-update-spec.md 2): asks GitHub at most once a day
//! (and whenever `지금 확인` is pressed) whether a newer version is out, says so once per version,
//! downloads and checks it when asked, and restarts into it (macOS 4.3, Windows 4.4). The work
//! itself is `crate::app_update`; this is the screen. When macOS refuses the swap the card offers
//! to allow it or to replace the app in Finder (4.3 "막힐 때"). A Mac app macOS translocated is offered
//! to clear its quarantine mark and open again (2.2). Linux and apps built from source get the
//! notice and `릴리스 보기`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, Div, FocusHandle, FontWeight, HighlightStyle, KeyDownEvent, ScrollHandle,
    Stateful, StyledText, div, prelude::*, px, relative, rgb,
};

use crate::app_update::{
    self, Blocker, Check, Platform, Progress, Reason, Source, Stage, Staged, TRANSLOCATED_GUIDE, UnquarantineError,
    UpdateError,
};
use crate::machines::MachineId;
use crate::release::{self, APP_VERSION};

use super::components::{card, ghost, section_label, tip, toggle_row};
use super::theme::{ACCENT, AMBER, BORDER, MUTED, RAISED, RED, TEXT, alpha};
use super::toast::{Severity, ToastAction, ToastSpec};
use super::{GraphEditor, OverviewTab};

/// `<store root>/update.json`; lives with the update itself (`crate::app_update`), which the
/// headless build compiles too.
pub(super) use crate::app_update::UpdateCheck;

/// `이 PC용 파일이 아직 없음`: looked at once more after this long (2.1), then the daily round.
const NOT_YET_RECHECK: Duration = Duration::from_secs(15 * 60);

/// The first cards of the settings tab. The tab draws them in this order (`sidebar.rs`), and
/// scrolling to 앱 업데이트 counts its place here, so a reorder can't scroll to the wrong card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsCard {
    DefaultModel,
    Limits,
    Notify,
    Update,
}

pub(super) const SETTINGS_CARDS: [SettingsCard; 4] =
    [SettingsCard::DefaultModel, SettingsCard::Limits, SettingsCard::Notify, SettingsCard::Update];

/// The backend card's place in the settings tab: right after [`SETTINGS_CARDS`] (`sidebar.rs`).
pub(super) const BACKEND_CARD_INDEX: usize = SETTINGS_CARDS.len();

/// `card`'s place among the settings tab's cards, for scrolling to it.
pub(super) fn card_index(card: SettingsCard) -> usize {
    SETTINGS_CARDS.iter().position(|c| *c == card).expect("every settings card is drawn")
}

/// The toasts of the update share this key: each replaces the one before (2.4).
const TOAST_KEY: &str = "update";

/// Ends the warning that something unsaved would be lost, on a button that ends the app.
const PRESS_AGAIN: &str = "그래도 하려면 한 번 더 눌러 주세요.";

/// Said when the window is closed or the app quit while the app is being swapped.
pub(super) const CLOSE_WHILE_SWAPPING: &str = "바꾸는 중이에요. 잠시 뒤에 닫아 주세요";

/// Whether the window may close (or the app quit) now. Not while swapping: from the swap to the
/// new app's mark or the roll back the old app must live, or a new app that doesn't start would
/// stay in place with nobody to put the old one back (4.5).
pub(super) fn may_close(state: &UpdateState) -> bool {
    !matches!(state, UpdateState::Swapping { .. })
}

pub(super) const BACKEND_LINE: &str =
    "이 PC 백엔드는 아직 이전 빌드예요. 에이전트 일이 끝난 뒤 앱을 다시 시작하면 바뀌어요.";
pub(super) const BACKEND_BUSY: &str = "에이전트가 일하는 중이에요";

/// The card's state (2.1).
#[derive(Clone, Debug)]
pub(super) enum UpdateState {
    /// `아직 확인 안 함`: never asked (the automatic check is off, or not done yet).
    Unchecked,
    /// `최신`, as of `checked_ms`.
    UpToDate { checked_ms: i64 },
    /// `확인 중` (only for `지금 확인`; the automatic check keeps the line as it is).
    Checking,
    /// `확인 실패`, after `지금 확인` only. The reason of table 5.
    CheckFailed(String),
    /// `새 버전 있음`.
    Available { version: String },
    /// `이 PC용 파일이 아직 없음`.
    NotYet { version: String },
    /// `여기서 바꿀 수 없음` (2.2).
    CantHere { version: String, blocker: Blocker },
    /// `받는 중`, then `확인 중(받은 파일)` as `progress` tells.
    Downloading { version: String, progress: Arc<Progress>, cancel: Arc<AtomicBool> },
    /// `준비됨`.
    Ready { staged: Staged },
    /// `바꾸는 중`: from the swap to the new app's mark, or the roll back.
    Swapping { version: String },
    /// `실패` (table 5's reason).
    Failed { version: Option<String>, reason: String },
    /// `macOS가 막음` (4.3 "막힐 때"): the swap was refused and put back; `staged` is still ready.
    MacBlocked { staged: Staged, step: MacStep },
    /// `격리 푸는 중` (2.2): `격리 풀고 다시 열기` was pressed; on success this app ends.
    Unquarantining { version: String },
    /// `격리 풀기 실패` (2.2): the red line says which half failed, the guide stays under it.
    UnquarantineFailed { version: String, original: PathBuf, error: UnquarantineError },
}

/// Where the user is in 4.3 "막힐 때".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MacStep {
    /// Just refused: `허락하고 다시 시도` or `Finder에서 바꾸기`.
    Blocked,
    /// System Settings was opened: allow 앱 관리, come back, `다시 시도`.
    Allowing,
    /// Finder shows the new app: quit, drag it over.
    Finder,
}

/// 4.3 "막힐 때"'s explanation lines.
pub(super) const MAC_ALLOW_NOTE: &str = "앱 관리에서 Wovi를 켜고 돌아와 다시 시도를 눌러 주세요.";
pub(super) const MAC_FINDER_NOTE: &str =
    "새 Wovi.app을 응용 프로그램 폴더로 끌어다 놓고 '대치'를 눌러 주세요. 그 전에 Wovi를 꺼요.";

impl UpdateState {
    /// The new version the line is about, if any.
    fn version(&self) -> Option<&str> {
        match self {
            UpdateState::Available { version }
            | UpdateState::NotYet { version }
            | UpdateState::CantHere { version, .. }
            | UpdateState::Downloading { version, .. }
            | UpdateState::Swapping { version }
            | UpdateState::Unquarantining { version, .. }
            | UpdateState::UnquarantineFailed { version, .. } => Some(version),
            UpdateState::Ready { staged } | UpdateState::MacBlocked { staged, .. } => Some(&staged.version),
            UpdateState::Failed { version, .. } => version.as_deref(),
            UpdateState::Unchecked
            | UpdateState::UpToDate { .. }
            | UpdateState::Checking
            | UpdateState::CheckFailed(_) => None,
        }
    }

    /// Downloading, checking the download, swapping or clearing the quarantine mark: nothing else
    /// starts meanwhile.
    fn busy(&self) -> bool {
        matches!(
            self,
            UpdateState::Downloading { .. } | UpdateState::Swapping { .. } | UpdateState::Unquarantining { .. }
        )
    }

    /// The bundle `격리 풀고 다시 열기` works on (2.2), when the card offers it.
    fn unquarantine_target(&self) -> Option<&PathBuf> {
        match self {
            UpdateState::CantHere { blocker: Blocker::Translocated { original: Some(original) }, .. }
            | UpdateState::UnquarantineFailed { original, .. } => Some(original),
            _ => None,
        }
    }
}

/// A button of the status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum UpdateButton {
    CheckNow,
    /// `다시 시도` after a failed `지금 확인`.
    RetryCheck,
    Update,
    Changes,
    /// `다시 확인` while this PC's file is not there yet.
    CheckAgain,
    ReleasePage,
    Cancel,
    Restart,
    /// `다시 시도` after a failed update.
    RetryUpdate,
    /// `허락하고 다시 시도` (4.3 "막힐 때"): opens System Settings.
    AllowMac,
    /// `다시 시도` once back from System Settings: 4.3 from the start.
    RetryAllowed,
    /// `Finder에서 바꾸기`.
    FinderSwap,
    /// `Wovi 끄기`, after `Finder에서 바꾸기`.
    QuitForFinder,
    /// `격리 풀고 다시 열기` (2.2): a translocated app whose original bundle is known.
    Unquarantine,
    /// `다시 시도` after `격리 풀고 다시 열기` failed.
    RetryUnquarantine,
}

impl UpdateButton {
    pub(super) fn label(self) -> &'static str {
        match self {
            UpdateButton::CheckNow => "지금 확인",
            UpdateButton::RetryCheck
            | UpdateButton::RetryUpdate
            | UpdateButton::RetryAllowed
            | UpdateButton::RetryUnquarantine => "다시 시도",
            UpdateButton::Update => "업데이트",
            UpdateButton::Changes => "바뀐 점 보기",
            UpdateButton::CheckAgain => "다시 확인",
            UpdateButton::ReleasePage => "릴리스 보기",
            UpdateButton::Cancel => "취소",
            UpdateButton::Restart => "다시 시작",
            UpdateButton::AllowMac => "허락하고 다시 시도",
            UpdateButton::FinderSwap => "Finder에서 바꾸기",
            UpdateButton::QuitForFinder => "Wovi 끄기",
            UpdateButton::Unquarantine => "격리 풀고 다시 열기",
        }
    }

    fn id(self) -> &'static str {
        match self {
            UpdateButton::CheckNow => "update-check-now",
            UpdateButton::RetryCheck => "update-retry-check",
            UpdateButton::Update => "update-start",
            UpdateButton::Changes => "update-changes",
            UpdateButton::CheckAgain => "update-check-again",
            UpdateButton::ReleasePage => "update-release-page",
            UpdateButton::Cancel => "update-cancel",
            UpdateButton::Restart => "update-restart",
            UpdateButton::RetryUpdate => "update-retry",
            UpdateButton::AllowMac => "update-mac-allow",
            UpdateButton::RetryAllowed => "update-mac-retry",
            UpdateButton::FinderSwap => "update-mac-finder",
            UpdateButton::QuitForFinder => "update-mac-quit",
            UpdateButton::Unquarantine => "update-mac-unquarantine",
            UpdateButton::RetryUnquarantine => "update-mac-unquarantine-retry",
        }
    }

    /// The main action (`ACCENT`).
    pub(super) fn primary(self) -> bool {
        // `허락하고 다시 시도` first: the Mac gate (9) renamed the running bundle with no prompt, so
        // allowing is the likelier way through.
        matches!(
            self,
            UpdateButton::Update
                | UpdateButton::Restart
                | UpdateButton::AllowMac
                | UpdateButton::RetryAllowed
                | UpdateButton::QuitForFinder
                | UpdateButton::Unquarantine
        )
    }
}

/// What the status line shows (2.1).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct StatusLine {
    pub text: String,
    pub color: u32,
    pub tooltip: Option<String>,
    /// How far the download is (0..=1), for the thin bar under the line.
    pub progress: Option<f32>,
    pub buttons: Vec<UpdateButton>,
    /// An explanation under the line (4.3 "막힐 때", a failed `격리 풀고 다시 열기`).
    pub note: Option<&'static str>,
    /// ` · 시험용 피드` (`AMBER`) after the text (3.1).
    pub feed: bool,
}

fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

/// `2026-12-19 14:05` in this PC's time.
fn local_time(ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local.timestamp_millis_opt(ms).single().map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

/// The status line of `state` for this app at `current` (2.1). `feed`: the test feed is in use.
pub(super) fn status_line(state: &UpdateState, current: &str, feed: bool) -> StatusLine {
    use UpdateButton as B;
    let line = |text: String, color: u32, buttons: Vec<UpdateButton>| StatusLine {
        text,
        color,
        tooltip: None,
        progress: None,
        buttons,
        note: None,
        feed: false,
    };
    let mut out = match state {
        UpdateState::Unchecked => line(format!("v{current}"), TEXT, vec![B::CheckNow]),
        UpdateState::UpToDate { checked_ms } => StatusLine {
            tooltip: Some(format!("마지막 확인: {}", local_time(*checked_ms))),
            ..line(format!("v{current} · 최신 버전이에요"), MUTED, vec![B::CheckNow])
        },
        UpdateState::Checking => line("새 버전을 확인하는 중…".into(), MUTED, vec![]),
        UpdateState::CheckFailed(reason) => line(format!("확인하지 못했어요: {reason}"), RED, vec![B::RetryCheck]),
        UpdateState::Available { version } => {
            line(format!("v{version} 버전이 나왔어요 · 지금은 v{current}"), TEXT, vec![B::Update, B::Changes])
        }
        UpdateState::NotYet { version } => line(
            format!("v{version} 버전이 나왔어요. 이 PC용 앱 파일은 아직 올라오는 중이에요."),
            TEXT,
            vec![B::CheckAgain, B::Changes],
        ),
        UpdateState::CantHere { version, blocker } => {
            let buttons = match blocker {
                Blocker::Translocated { original: Some(_) } => vec![B::Unquarantine, B::ReleasePage],
                _ => vec![B::ReleasePage],
            };
            line(format!("v{version} 버전이 나왔어요. {}", blocker.text()), TEXT, buttons)
        }
        UpdateState::Unquarantining { .. } => line("격리를 푸는 중…".into(), MUTED, vec![]),
        UpdateState::UnquarantineFailed { error, .. } => StatusLine {
            note: Some(TRANSLOCATED_GUIDE),
            ..line(error.text(), RED, vec![B::RetryUnquarantine, B::ReleasePage])
        },
        UpdateState::Downloading { version, progress, cancel } => match progress.stage() {
            Stage::Verifying => line("받은 파일을 확인하는 중…".into(), MUTED, vec![]),
            Stage::Starting | Stage::Downloading => {
                let (done, total) = (progress.done(), progress.total());
                let text = if total > 0 {
                    format!("v{version} 받는 중… {} / {} MB", mb(done.min(total)), mb(total))
                } else {
                    format!("v{version} 받는 중…")
                };
                // `취소` once: after it the download is stopping.
                let buttons = if cancel.load(Ordering::Relaxed) { vec![] } else { vec![B::Cancel] };
                let frac = if total > 0 { (done as f64 / total as f64).clamp(0.0, 1.0) as f32 } else { 0.0 };
                StatusLine { progress: Some(frac), ..line(text, TEXT, buttons) }
            }
        },
        UpdateState::Ready { staged } => line(
            format!("v{} 준비됐어요. 다시 시작하면 바뀌어요. 에이전트는 멈추지 않아요.", staged.version),
            TEXT,
            vec![B::Restart],
        ),
        UpdateState::Swapping { .. } => line("바꾸는 중…".into(), MUTED, vec![]),
        UpdateState::Failed { reason, .. } => {
            line(format!("업데이트하지 못했어요: {reason}"), RED, vec![B::RetryUpdate, B::ReleasePage])
        }
        UpdateState::MacBlocked { step, .. } => {
            let (note, buttons) = match step {
                MacStep::Blocked => (None, vec![B::AllowMac, B::FinderSwap]),
                MacStep::Allowing => (Some(MAC_ALLOW_NOTE), vec![B::RetryAllowed, B::FinderSwap]),
                MacStep::Finder => (Some(MAC_FINDER_NOTE), vec![B::QuitForFinder]),
            };
            StatusLine { note, ..line(Reason::MacBlocked.text(), AMBER, buttons) }
        }
    };
    // Only what came from the feed is marked: not before anything was read.
    out.feed = feed && !matches!(state, UpdateState::Unchecked | UpdateState::Checking);
    out
}

/// The card's state from `update.json` at start-up: `준비됨` survives a restart (2.1), and the
/// last check's answer is shown again. `ready` is [`UpdateCheck::ready`], `blocker` 2.2's.
pub(super) fn state_from_saved(check: &UpdateCheck, ready: Option<&Staged>, blocker: Option<&Blocker>) -> UpdateState {
    if let Some(staged) = ready {
        return UpdateState::Ready { staged: staged.clone() };
    }
    match check.newer() {
        Some(version) => {
            let version = version.to_string();
            match (blocker, check.asset.as_ref().filter(|a| a.usable())) {
                (Some(blocker), _) => UpdateState::CantHere { version, blocker: blocker.clone() },
                (None, Some(_)) => UpdateState::Available { version },
                (None, None) => UpdateState::NotYet { version },
            }
        }
        None if check.checked_ms > 0 && !check.latest.is_empty() => {
            UpdateState::UpToDate { checked_ms: check.checked_ms }
        }
        None => UpdateState::Unchecked,
    }
}

/// The 2.3 line: shown only while this PC's backend runs another build than this app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BackendLine {
    /// `앱 다시 시작` can be pressed (else dimmed, with [`BACKEND_BUSY`]).
    pub restart: bool,
}

/// `backend_build` is `local_backend().info.version`, `app_build` `client::build_id()`;
/// `replaceable` is [`crate::client::backend_replaceable`] of this PC's graphs, `None` before the
/// first answer.
pub(super) fn backend_line(backend_build: &str, app_build: &str, replaceable: Option<bool>) -> Option<BackendLine> {
    (!app_build.is_empty() && backend_build != app_build).then_some(BackendLine { restart: replaceable == Some(true) })
}

/// The card's own state, next to `update.json`'s ([`UpdateCheck`]).
pub(super) struct UpdateUi {
    pub(super) state: UpdateState,
    /// GitHub, or the test feed (read once: it logs a line).
    source: Source,
    /// Why this app can't replace itself (2.2), from the last look.
    blocker: Option<Blocker>,
    /// The start-up step ran: the card shows the saved state, checks may start.
    started: bool,
    /// A check is on its way.
    checking: bool,
    /// `지금 확인` was pressed while an automatic check was on its way: its answer is shown.
    manual_waiting: bool,
    /// The one look again at a version whose file is not there yet, and when.
    recheck: Option<(String, Instant)>,
    rechecked: Option<String>,
    /// This app's build (`client::build_id()`), for the 2.3 line.
    app_build: String,
    /// The card's buttons take the keyboard focus (Tab, Enter, Space).
    focus: RefCell<HashMap<&'static str, FocusHandle>>,
    /// The settings tab's scroll, to bring the card into view.
    pub(super) scroll: ScrollHandle,
}

impl UpdateUi {
    pub(super) fn new() -> Self {
        Self {
            state: UpdateState::Unchecked,
            source: Source::from_env(),
            blocker: None,
            started: false,
            checking: false,
            manual_waiting: false,
            recheck: None,
            rechecked: None,
            app_build: crate::client::build_id(),
            focus: RefCell::default(),
            scroll: ScrollHandle::new(),
        }
    }
}

fn now_ms() -> i64 {
    chrono::Local::now().timestamp_millis()
}

impl GraphEditor {
    /// From the poll loop (every 80 ms): the start-up step once, the daily check, the one look again
    /// at a file not there yet, and a redraw now and then while downloading. True: redraw.
    pub(super) fn tick_update(&mut self, ticks: u32, cx: &mut Context<Self>) -> bool {
        if ticks == 1 {
            self.start_update_card(cx);
        }
        // A little after the start, then about once a minute (it asks GitHub at most once a day).
        if ticks % 750 == 60 {
            self.check_for_update(cx);
        }
        if self.update.recheck.as_ref().is_some_and(|(_, at)| Instant::now() >= *at)
            && let Some((version, _)) = self.update.recheck.take()
        {
            let still = matches!(&self.update.state, UpdateState::NotYet { version: v } if *v == version);
            self.update.rechecked = Some(version);
            if still && self.update_check.enabled && !self.update.checking {
                self.run_update_check(false, cx);
            }
        }
        matches!(self.update.state, UpdateState::Downloading { .. }) && ticks.is_multiple_of(3)
    }

    /// Once the window is up (4.5): the update's start-up step (the "업데이트했어요" toast, the clean
    /// up), 2.2's look and the saved state.
    fn start_update_card(&mut self, cx: &mut Context<Self>) {
        let store = self.store_root.clone();
        let old_pid = app_update::after_update_pid();
        cx.spawn(async move |this, cx| {
            let (note, blocker, saved) = cx
                .background_executor()
                .spawn(async move {
                    let note = app_update::on_startup(&store, old_pid);
                    (note, app_update::update_blocker_now(), UpdateCheck::load(&store))
                })
                .await;
            this.update(cx, |this, cx| {
                for path in &note.not_removed {
                    eprintln!("업데이트: 지우지 못해 다음 시작 때 다시 지워요: {}", path.display());
                }
                // Only `enabled` may have changed here meanwhile.
                let enabled = this.update_check.enabled;
                this.update_check = UpdateCheck { enabled, ..saved };
                this.update.blocker = blocker;
                let ready = this.update_check.ready(&this.store_root, APP_VERSION).cloned();
                this.update.state = state_from_saved(&this.update_check, ready.as_ref(), this.update.blocker.as_ref());
                this.update.started = true;
                if let Some(v) = note.updated_to {
                    this.notice_spec(
                        ToastSpec::new(Severity::Info, format!("v{v}로 업데이트했어요."))
                            .with_key(TOAST_KEY)
                            .with_action("바뀐 점 보기", ToastAction::OpenUrl(release::release_page(&v))),
                    );
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The daily check; does nothing until a day has passed, or while it is turned off.
    pub(super) fn check_for_update(&mut self, cx: &mut Context<Self>) {
        if !self.update.started || self.update.checking || self.update.state.busy() {
            return;
        }
        let now = now_ms();
        if !self.update_check.due(now) {
            return;
        }
        // Counted before the answer, so being offline doesn't mean asking over and over. If that
        // can't be remembered across restarts, not asking at all keeps the once-a-day promise.
        self.update_check.checked_ms = now;
        if self.save_update_check().is_err() {
            return;
        }
        self.run_update_check(false, cx);
    }

    /// `지금 확인` (also `다시 확인`, and `다시 시도` after a failed check): works with the
    /// automatic check off. A version ready to restart into stays as it is.
    pub(super) fn check_update_now(&mut self, cx: &mut Context<Self>) {
        if !self.update.started || self.update.state.busy() || matches!(self.update.state, UpdateState::Ready { .. }) {
            return;
        }
        self.update.state = UpdateState::Checking;
        if self.update.checking {
            self.update.manual_waiting = true;
        } else {
            self.update_check.checked_ms = now_ms();
            self.save_update_check().ok();
            self.run_update_check(true, cx);
        }
        cx.notify();
    }

    /// Reads the newest release and decides (3.1, 3.2) off the UI thread.
    fn run_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        self.update.checking = true;
        let source = self.update.source.clone();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move {
                    let release = app_update::fetch_release(&source)?;
                    let blocker = app_update::update_blocker_now();
                    let check =
                        app_update::assess(&release, APP_VERSION, Platform::current(), blocker.clone(), &source)?;
                    Ok::<_, UpdateError>((check, blocker))
                })
                .await;
            this.update(cx, |this, cx| {
                this.took_update_check(got, manual);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn took_update_check(&mut self, got: Result<(Check, Option<Blocker>), UpdateError>, manual: bool) {
        self.update.checking = false;
        let manual = manual || std::mem::take(&mut self.update.manual_waiting);
        let (check, blocker) = match got {
            Ok(answer) => answer,
            Err(e) => {
                eprintln!("업데이트 확인: {e}");
                // The automatic one fails quietly; the line stays as it was (2.1).
                if manual {
                    self.update.state = UpdateState::CheckFailed(e.text());
                }
                return;
            }
        };
        self.update.blocker = blocker;
        let announce = match &check {
            // Said once the file is there, with `업데이트` (until then the card shows it).
            Check::NotYet { version } => {
                self.update_check.latest = version.clone();
                None
            }
            Check::UpToDate { latest } => self.update_check.answered(latest.clone()),
            Check::CantHere { version, .. } | Check::Available { version, .. } => {
                self.update_check.answered(version.clone())
            }
        };
        self.update_check.asset = match &check {
            Check::Available { asset, .. } => Some(asset.clone()),
            _ => None,
        };
        if let Err(e) = self.save_update_check() {
            eprintln!("업데이트: update.json을 저장하지 못했어요: {e:#}");
        }
        let next = match check.clone() {
            Check::UpToDate { .. } => UpdateState::UpToDate { checked_ms: self.update_check.checked_ms },
            Check::NotYet { version } => {
                if self.update.rechecked.as_deref() != Some(version.as_str()) {
                    self.update.recheck = Some((version.clone(), Instant::now() + NOT_YET_RECHECK));
                }
                UpdateState::NotYet { version }
            }
            Check::CantHere { version, blocker } => UpdateState::CantHere { version, blocker },
            Check::Available { version, .. } => UpdateState::Available { version },
        };
        let shown = match &self.update.state {
            // Ready (and a refused macOS swap, still ready) stays unless something newer came out.
            UpdateState::Ready { staged } | UpdateState::MacBlocked { staged, .. } => {
                next.version().is_some_and(|v| release::is_newer(v, &staged.version))
            }
            UpdateState::Downloading { .. } | UpdateState::Swapping { .. } | UpdateState::Unquarantining { .. } => {
                false
            }
            // A failure stays until the user does something about it.
            UpdateState::Failed { .. } | UpdateState::UnquarantineFailed { .. } => manual,
            _ => true,
        };
        if shown {
            self.update.state = next;
        }
        let Some(v) = announce.filter(|_| self.update_check.enabled) else { return };
        let spec =
            ToastSpec::new(Severity::Info, format!("새 버전 v{v}이 나왔어요. 지금 쓰는 버전은 v{APP_VERSION}이에요."))
                .with_key(TOAST_KEY);
        self.notice_spec(match check {
            Check::Available { .. } => spec
                .with_action("업데이트", ToastAction::StartUpdate)
                .with_action("바뀐 점 보기", ToastAction::OpenUrl(release::release_page(&v))),
            _ => spec.with_action("릴리스 보기", ToastAction::OpenUrl(release::release_page(&v))),
        });
    }

    /// `업데이트` (card or toast): downloads and checks the new version off the UI thread (4.1, 4.2).
    pub(super) fn start_update(&mut self, cx: &mut Context<Self>) {
        let version = match &self.update.state {
            UpdateState::Available { version } => version.clone(),
            UpdateState::Failed { version: Some(version), .. } if self.update.blocker.is_none() => version.clone(),
            _ => return,
        };
        let (progress, cancel) = (Arc::new(Progress::new()), Arc::new(AtomicBool::new(false)));
        self.update.state =
            UpdateState::Downloading { version: version.clone(), progress: progress.clone(), cancel: cancel.clone() };
        // The new-version toast's `업데이트` has been pressed in effect.
        self.toasts.clear_key(TOAST_KEY);
        let (source, store) = (self.update.source.clone(), self.store_root.clone());
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(
                    async move { app_update::prepare_update(&source, Platform::current(), &store, &progress, &cancel) },
                )
                .await;
            this.update(cx, |this, cx| {
                this.took_prepared_update(version, got);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn took_prepared_update(&mut self, version: String, got: Result<Staged, UpdateError>) {
        match got {
            Ok(staged) => {
                // `prepare_update` saved it too; the screen's copy must not drop it at its next save.
                self.update_check.staged = Some(staged.clone());
                self.save_update_check().ok();
                let v = staged.version.clone();
                self.update.state = UpdateState::Ready { staged };
                self.notice_spec(
                    ToastSpec::new(Severity::Info, format!("v{v} 준비됐어요. 다시 시작하면 바뀌어요."))
                        .with_key(TOAST_KEY)
                        .sticky()
                        .with_action("다시 시작", ToastAction::RestartToUpdate),
                );
            }
            // `취소`: back to `새 버전 있음`, nothing said.
            Err(e) if e.is_cancelled() => self.update.state = UpdateState::Available { version },
            Err(e) => self.update_failed(Some(version), e),
        }
    }

    /// `실패` on the card and an error toast that stays, with the details in 자세히.
    fn update_failed(&mut self, version: Option<String>, e: UpdateError) {
        let reason = e.text();
        eprintln!("업데이트: {e}");
        self.update.state = UpdateState::Failed { version, reason: reason.clone() };
        self.notice_spec(
            ToastSpec::new(Severity::Error, format!("업데이트하지 못했어요: {reason}"))
                .with_key(TOAST_KEY)
                .with_details(e.details)
                .with_action("설정 열기", ToastAction::OpenUpdateCard),
        );
    }

    /// 4.3 "막힐 때": the swap was put back, the version stays ready. A warning toast (it is not
    /// a failure: there are two ways on) that leads to the card.
    fn mac_blocked(&mut self, staged: Staged, e: UpdateError) {
        eprintln!("업데이트: {e}");
        self.update.state = UpdateState::MacBlocked { staged, step: MacStep::Blocked };
        self.notice_spec(
            ToastSpec::new(Severity::Warn, e.text())
                .with_key(TOAST_KEY)
                .with_details(e.details)
                .with_action("설정 열기", ToastAction::OpenUpdateCard),
        );
    }

    /// The buttons of `macOS가 막음`.
    fn press_mac_button(&mut self, button: UpdateButton, cx: &mut Context<Self>) {
        let UpdateState::MacBlocked { staged, .. } = &self.update.state else { return };
        let staged = staged.clone();
        let next = match button {
            UpdateButton::AllowMac => match app_update::open_privacy_settings() {
                Ok(()) => MacStep::Allowing,
                Err(e) => return self.notice_error(format!("시스템 설정을 열지 못했어요: {e}")),
            },
            UpdateButton::FinderSwap => match app_update::show_swap_in_finder(&self.store_root, &staged) {
                Ok(()) => MacStep::Finder,
                Err(e) => return self.notice_error(format!("Finder를 열지 못했어요: {e}")),
            },
            UpdateButton::RetryAllowed => {
                self.update.state = UpdateState::Ready { staged };
                return self.restart_to_update(cx);
            }
            UpdateButton::QuitForFinder => {
                if !self.may_lose_unsent(PRESS_AGAIN, cx) {
                    return;
                }
                // As at the end of 4.5: `cx.quit()` alone skips the window's clean-up.
                self.save_and_stop_all();
                return cx.quit();
            }
            _ => return,
        };
        self.update.state = UpdateState::MacBlocked { staged, step: next };
    }

    /// `격리 풀고 다시 열기` and its `다시 시도` (2.2, 4.3): clears the quarantine mark on the original
    /// bundle and opens it off the UI thread, then ends this app as an update does (4.5). Failed:
    /// the red line with the guide under it.
    fn unquarantine_and_reopen(&mut self, cx: &mut Context<Self>) {
        let (Some(original), Some(version)) =
            (self.update.state.unquarantine_target().cloned(), self.update.state.version().map(str::to_string))
        else {
            return;
        };
        if !self.may_lose_unsent(PRESS_AGAIN, cx) {
            return;
        }
        self.update.state = UpdateState::Unquarantining { version: version.clone() };
        cx.spawn(async move |this, cx| {
            let target = original.clone();
            let got = cx.background_executor().spawn(async move { app_update::unquarantine_and_reopen(&target) }).await;
            this.update(cx, |this, cx| match got {
                Ok(()) => {
                    // The app opened again from `original` is not translocated; this copy ends.
                    this.save_and_stop_all();
                    cx.quit();
                }
                Err(e) => {
                    eprintln!("업데이트: 격리 풀기 ({}): {e:?}", original.display());
                    this.update.state = UpdateState::UnquarantineFailed { version, original, error: e };
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// `취소` while downloading.
    fn cancel_update(&mut self) {
        if let UpdateState::Downloading { cancel, .. } = &self.update.state {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// `다시 시작` (card or toast), 4.4–4.5: swaps the app and starts the new one, waits for its
    /// mark and ends this one; or rolls back and says why.
    pub(super) fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Ready { staged } = &self.update.state else { return };
        let staged = staged.clone();
        let version = staged.version.clone();
        // Before the swap: nothing may stop it once it runs.
        if !self.may_lose_unsent(PRESS_AGAIN, cx) {
            return;
        }
        self.toasts.clear_key(TOAST_KEY);
        // From here to the end of the wait `update.json` is the new app's to write: the screen
        // doesn't save its copy (`save_update_check`) and reads the file again after.
        self.update.state = UpdateState::Swapping { version: version.clone() };
        let store = self.store_root.clone();
        let staged_again = staged.clone();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move {
                    let mut swapped = app_update::swap_and_launch(&store, &staged)?;
                    if swapped.wait_started(&store, app_update::STARTED_WAIT) {
                        Ok(())
                    } else {
                        Err(swapped.roll_back(&store))
                    }
                })
                .await;
            this.update(cx, |this, cx| match got {
                Ok(()) => {
                    // Still `Swapping`: `cx.quit()` ends the app without asking the window
                    // (`may_close`). `cx.quit()` alone skips the window's clean-up on Windows (4.5).
                    this.save_and_stop_all();
                    cx.quit();
                }
                Err(e) => {
                    let enabled = this.update_check.enabled;
                    this.update_check = UpdateCheck { enabled, ..UpdateCheck::load(&this.store_root) };
                    if e.reason == Reason::MacBlocked {
                        this.mac_blocked(staged_again, e);
                    } else {
                        this.update_failed(Some(version), e);
                    }
                    this.save_update_check().ok();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// `다시 시도` after a failed update: the version still ready is switched to, else it is
    /// downloaded again, else (nothing to update to) checked again.
    fn retry_update(&mut self, cx: &mut Context<Self>) {
        if let Some(staged) = self.update_check.ready(&self.store_root, APP_VERSION).cloned() {
            self.update.state = UpdateState::Ready { staged };
            self.restart_to_update(cx);
        } else if matches!(self.update.state, UpdateState::Failed { version: Some(_), .. })
            && self.update.blocker.is_none()
        {
            self.start_update(cx);
        } else {
            self.check_update_now(cx);
        }
    }

    /// The 2.3 line's `앱 다시 시작`: this app only, started again; the backend is replaced by the
    /// start-up rule when it is idle.
    fn restart_app(&mut self, cx: &mut Context<Self>) {
        if self.update.state.busy() || !self.may_lose_unsent(PRESS_AGAIN, cx) {
            return;
        }
        match app_update::relaunch_self() {
            Ok(()) => {
                self.save_and_stop_all();
                cx.quit();
            }
            Err(e) => self.notice_error(format!("앱을 다시 시작하지 못했어요: {e}")),
        }
    }

    /// Opens the settings tab at the card (`설정 열기`, and the remote card's `앱 업데이트`).
    pub(super) fn open_update_card(&mut self, cx: &mut Context<Self>) {
        self.open_overview_tab(OverviewTab::Settings, cx);
        self.update.scroll.scroll_to_item(card_index(SettingsCard::Update));
    }

    /// Opens the settings tab at the backend card, drawn right after [`SETTINGS_CARDS`]: its
    /// `CLI별 동시 실행` (the usage tab's `동시 실행 수를 줄이면 천천히 써요`, quota-routing spec 6).
    pub(super) fn open_max_running(&mut self, cx: &mut Context<Self>) {
        self.open_overview_tab(OverviewTab::Settings, cx);
        self.update.scroll.scroll_to_item(BACKEND_CARD_INDEX);
    }

    /// Asked before the window closes or the app quits (`main.rs`, the menu's quit, stopping this
    /// PC's backend): false while swapping ([`may_close`]), with a toast saying to wait.
    pub fn may_close_now(&mut self, cx: &mut Context<Self>) -> bool {
        if may_close(&self.update.state) {
            return self.may_lose_unsent("그래도 닫으려면 한 번 더 닫아 주세요.", cx);
        }
        self.notice_warn(CLOSE_WHILE_SWAPPING);
        cx.notify();
        false
    }

    /// Saves the screen's copy of `update.json`, except while a swap waits for the new app's mark.
    fn save_update_check(&self) -> anyhow::Result<()> {
        if matches!(self.update.state, UpdateState::Swapping { .. }) {
            return Ok(());
        }
        self.update_check.save(&self.store_root)
    }

    fn press_update_button(&mut self, button: UpdateButton, cx: &mut Context<Self>) {
        let page = || match self.update.state.version() {
            Some(v) => release::release_page(v),
            None => release::latest_release_page(),
        };
        match button {
            UpdateButton::CheckNow | UpdateButton::RetryCheck | UpdateButton::CheckAgain => self.check_update_now(cx),
            UpdateButton::Update => self.start_update(cx),
            UpdateButton::Changes | UpdateButton::ReleasePage => {
                let url = page();
                self.open_web_link(&url, false, cx);
            }
            UpdateButton::Cancel => self.cancel_update(),
            UpdateButton::Restart => self.restart_to_update(cx),
            UpdateButton::RetryUpdate => self.retry_update(cx),
            UpdateButton::AllowMac
            | UpdateButton::RetryAllowed
            | UpdateButton::FinderSwap
            | UpdateButton::QuitForFinder => self.press_mac_button(button, cx),
            UpdateButton::Unquarantine | UpdateButton::RetryUnquarantine => self.unquarantine_and_reopen(cx),
        }
    }

    /// 2.3 for this PC's backend now. Its graphs are `graph_status` while this PC is on screen,
    /// else its machine's copy.
    fn local_backend_line(&self) -> Option<BackendLine> {
        let local = &self.machines[0];
        let status = if self.active_machine == MachineId::Local { &self.graph_status } else { &local.status };
        let replaceable = local.sends_blocks.map(|blocks| crate::client::backend_replaceable(status.values(), blocks));
        backend_line(&self.local_backend().info.version, &self.update.app_build, replaceable)
    }

    fn update_focus(&self, id: &'static str, cx: &mut Context<Self>) -> FocusHandle {
        self.update.focus.borrow_mut().entry(id).or_insert_with(|| cx.focus_handle().tab_stop(true)).clone()
    }

    /// A card button ([`card_button`]): Tab reaches it, Enter and Space press it (gpui turns them
    /// into a click on the focused element).
    fn update_card_button(
        &self,
        id: &'static str,
        label: &'static str,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focus = self.update_focus(id, cx);
        card_button(id, label, primary).track_focus(&focus)
    }

    /// The 앱 업데이트 card (2), right below the 알림 card.
    pub(super) fn render_update_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let line = status_line(&self.update.state, APP_VERSION, self.update.source.is_feed());
        let buttons = line
            .buttons
            .iter()
            .map(|&b| {
                self.update_card_button(b.id(), b.label(), b.primary(), cx)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.press_update_button(b, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let status = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(line_with_buttons(status_text(&line), buttons))
            .children(line.note.map(note_text))
            .children(line.progress.map(|frac| {
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgb(RAISED))
                    .child(div().h_full().w(relative(frac)).rounded_full().bg(rgb(ACCENT)))
            }));

        let on = self.update_check.enabled;
        let toggle = toggle_row(
            "notify-update",
            "새 버전 자동 확인",
            "하루에 한 번 GitHub에 물어보고, 새 버전이면 한 번 알려요.".to_string(),
            on,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.update_check.enabled = !on;
            if let Err(e) = this.save_update_check() {
                this.notice_error(format!("업데이트 설정을 저장하지 못했어요: {e:#}"));
            }
            cx.notify();
        }));

        let backend = self.local_backend_line().map(|l| {
            let restart = self.update_card_button("update-restart-app", "앱 다시 시작", false, cx);
            let restart = if l.restart {
                restart.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.restart_app(cx)))
            } else {
                restart.opacity(0.45).cursor_default().tooltip(tip(BACKEND_BUSY))
            };
            line_with_buttons(backend_text(), vec![restart.into_any_element()])
        });

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("앱 업데이트"))
            .child(
                card()
                    .gap_3()
                    // Tab and Shift-Tab move between the card's buttons (and on to the next stops).
                    .on_key_down(cx.listener(|_, e: &KeyDownEvent, window, cx| {
                        let k = &e.keystroke;
                        if k.key == "tab" && !k.modifiers.control && !k.modifiers.alt && !k.modifiers.platform {
                            if k.modifiers.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .child(status)
                    .child(toggle)
                    .children(backend),
            )
            .into_any_element()
    }
}

/// The least width the text of a card line keeps beside its buttons; with less room the buttons go
/// to the next line (2.5).
const TEXT_MIN_W: f32 = 180.;

/// A card line (2.5): `text` ([`wrapping_text`]) takes the room its buttons leave and wraps in it.
/// When that room would be under [`TEXT_MIN_W`] the buttons go to the next line, whole; their
/// labels are never cut.
fn line_with_buttons(text: impl IntoElement, buttons: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(text)
        .when(!buttons.is_empty(), |d| d.child(div().flex_none().flex().gap_2().children(buttons)))
}

/// The text side of [`line_with_buttons`]: a block holding one text element. `flex_1` with a fixed
/// `min_w` lets it be narrower than its text on one line (an `auto` minimum would be exactly that:
/// gpui measures a text's min-content width without wrapping), and the text, a block child,
/// wraps at the block's width. A text inside another flex item would not.
fn wrapping_text() -> Div {
    div().flex_1().min_w(px(TEXT_MIN_W)).whitespace_normal()
}

/// The status line's text (2.1), with ` · 시험용 피드` in `AMBER` as part of the same text (3.1).
fn status_text(line: &StatusLine) -> Stateful<Div> {
    let mut text = line.text.clone();
    let mut marks = Vec::new();
    if line.feed {
        let start = text.len();
        text.push_str(" · 시험용 피드");
        marks.push((start..text.len(), HighlightStyle { color: Some(rgb(AMBER).into()), ..Default::default() }));
    }
    wrapping_text()
        .id("update-status")
        .text_sm()
        .line_height(relative(1.45))
        .text_color(rgb(line.color))
        .child(StyledText::new(text).with_highlights(marks))
        .when_some(line.tooltip.clone(), |d, t| d.tooltip(tip(t)))
}

/// The explanation line under the status line, the card's full width.
fn note_text(note: &'static str) -> Stateful<Div> {
    div()
        .id("update-note")
        .min_w_0()
        .whitespace_normal()
        .text_xs()
        .line_height(relative(1.45))
        .text_color(rgb(MUTED))
        .child(note)
}

/// The 2.3 line's text.
fn backend_text() -> Div {
    wrapping_text().text_xs().line_height(relative(1.45)).text_color(rgb(AMBER)).child(BACKEND_LINE)
}

/// How a card button looks: its label whole on one line, never shrunk.
pub(super) fn card_button(id: impl Into<gpui::ElementId>, label: &'static str, primary: bool) -> Stateful<Div> {
    ghost(id)
        .flex_none()
        .whitespace_nowrap()
        .text_xs()
        .border_1()
        .when(primary, |d| {
            d.border_color(alpha(ACCENT, 0x77))
                .bg(alpha(ACCENT, 0x18))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(ACCENT))
        })
        .when(!primary, |d| d.border_color(rgb(BORDER)))
        .focus(|s| s.border_color(alpha(ACCENT, 0xdd)))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buttons(line: &StatusLine) -> Vec<&'static str> {
        line.buttons.iter().map(|b| b.label()).collect()
    }

    /// 8.9: each state of table 2.1 says its text and offers its buttons.
    #[test]
    fn each_state_has_its_line_and_buttons() {
        let cur = "0.3.1";
        let downloading = |stage: Stage, done: u64, total: u64, cancelled: bool| {
            let progress = Progress::new();
            progress.set(done, total);
            progress.set_stage(stage);
            UpdateState::Downloading {
                version: "0.4.0".into(),
                progress: Arc::new(progress),
                cancel: Arc::new(AtomicBool::new(cancelled)),
            }
        };
        let staged = Staged { version: "0.4.0".into(), path: "updates/v0.4.0/app/wovi.exe".into() };
        let rows: Vec<(UpdateState, &str, u32, Vec<&str>)> = vec![
            (UpdateState::UpToDate { checked_ms: 1 }, "v0.3.1 · 최신 버전이에요", MUTED, vec!["지금 확인"]),
            (UpdateState::Unchecked, "v0.3.1", TEXT, vec!["지금 확인"]),
            (UpdateState::Checking, "새 버전을 확인하는 중…", MUTED, vec![]),
            (
                UpdateState::CheckFailed("GitHub에 연결하지 못했어요".into()),
                "확인하지 못했어요: GitHub에 연결하지 못했어요",
                RED,
                vec!["다시 시도"],
            ),
            (
                UpdateState::Available { version: "0.4.0".into() },
                "v0.4.0 버전이 나왔어요 · 지금은 v0.3.1",
                TEXT,
                vec!["업데이트", "바뀐 점 보기"],
            ),
            (
                UpdateState::NotYet { version: "0.4.0".into() },
                "v0.4.0 버전이 나왔어요. 이 PC용 앱 파일은 아직 올라오는 중이에요.",
                TEXT,
                vec!["다시 확인", "바뀐 점 보기"],
            ),
            (
                UpdateState::CantHere { version: "0.4.0".into(), blocker: Blocker::Unsupported },
                "v0.4.0 버전이 나왔어요. 이 PC용 앱은 여기서 업데이트하지 않아요. 릴리스에서 받아 주세요.",
                TEXT,
                vec!["릴리스 보기"],
            ),
            (
                downloading(Stage::Downloading, 3 * 1024 * 1024, 18 * 1024 * 1024, false),
                "v0.4.0 받는 중… 3.0 / 18.0 MB",
                TEXT,
                vec!["취소"],
            ),
            (downloading(Stage::Verifying, 1, 1, false), "받은 파일을 확인하는 중…", MUTED, vec![]),
            (
                UpdateState::Ready { staged },
                "v0.4.0 준비됐어요. 다시 시작하면 바뀌어요. 에이전트는 멈추지 않아요.",
                TEXT,
                vec!["다시 시작"],
            ),
            (UpdateState::Swapping { version: "0.4.0".into() }, "바꾸는 중…", MUTED, vec![]),
            (
                UpdateState::Failed {
                    version: Some("0.4.0".into()),
                    reason: "새 버전이 켜지지 않아 이전 버전으로 돌아왔어요".into(),
                },
                "업데이트하지 못했어요: 새 버전이 켜지지 않아 이전 버전으로 돌아왔어요",
                RED,
                vec!["다시 시도", "릴리스 보기"],
            ),
            (
                UpdateState::MacBlocked { staged: mac_staged(), step: MacStep::Blocked },
                "macOS가 앱 교체를 막았어요",
                AMBER,
                vec!["허락하고 다시 시도", "Finder에서 바꾸기"],
            ),
        ];
        for (state, text, color, want) in rows {
            let line = status_line(&state, cur, false);
            assert_eq!((line.text.as_str(), line.color), (text, color), "{state:?}");
            assert_eq!(buttons(&line), want, "{state:?}");
            assert!(!line.feed);
        }
        let up = status_line(&UpdateState::UpToDate { checked_ms: 1_800_000_000_000 }, cur, false);
        assert!(up.tooltip.unwrap().starts_with("마지막 확인: 20"));
        // The primary buttons.
        let primary: Vec<_> =
            [UpdateButton::Update, UpdateButton::Restart].into_iter().filter(|b| b.primary()).collect();
        assert_eq!(primary.len(), 2);
        assert!(!UpdateButton::Changes.primary() && !UpdateButton::Cancel.primary());
    }

    fn mac_staged() -> Staged {
        Staged { version: "0.4.0".into(), path: "updates/v0.4.0/app/Wovi.app".into() }
    }

    /// 4.3 "막힐 때": allow first (the gate saw no prompt), the explanation line once a way is
    /// taken, `Wovi 끄기` after Finder. The version stays ready, and nothing is half swapped.
    #[test]
    fn a_refused_mac_swap_offers_allowing_or_finder() {
        let at = |step| UpdateState::MacBlocked { staged: mac_staged(), step };
        let blocked = status_line(&at(MacStep::Blocked), "0.3.1", false);
        assert_eq!(blocked.note, None);
        assert_eq!(blocked.buttons, [UpdateButton::AllowMac, UpdateButton::FinderSwap]);
        assert!(UpdateButton::AllowMac.primary() && !UpdateButton::FinderSwap.primary());
        let allowing = status_line(&at(MacStep::Allowing), "0.3.1", false);
        assert_eq!(allowing.note, Some("앱 관리에서 Wovi를 켜고 돌아와 다시 시도를 눌러 주세요."));
        assert_eq!(buttons(&allowing), ["다시 시도", "Finder에서 바꾸기"]);
        assert!(UpdateButton::RetryAllowed.primary());
        let finder = status_line(&at(MacStep::Finder), "0.3.1", false);
        assert_eq!(
            finder.note,
            Some("새 Wovi.app을 응용 프로그램 폴더로 끌어다 놓고 '대치'를 눌러 주세요. 그 전에 Wovi를 꺼요.")
        );
        assert_eq!(buttons(&finder), ["Wovi 끄기"]);
        for step in [MacStep::Blocked, MacStep::Allowing, MacStep::Finder] {
            let state = at(step);
            assert_eq!(status_line(&state, "0.3.1", false).color, AMBER);
            assert_eq!(state.version(), Some("0.4.0"));
            assert!(!state.busy() && may_close(&state), "{step:?}");
        }
        // Every button has its own id (the focus handles are kept by it).
        let all = [
            UpdateButton::CheckNow,
            UpdateButton::RetryCheck,
            UpdateButton::Update,
            UpdateButton::Changes,
            UpdateButton::CheckAgain,
            UpdateButton::ReleasePage,
            UpdateButton::Cancel,
            UpdateButton::Restart,
            UpdateButton::RetryUpdate,
            UpdateButton::AllowMac,
            UpdateButton::RetryAllowed,
            UpdateButton::FinderSwap,
            UpdateButton::QuitForFinder,
            UpdateButton::Unquarantine,
            UpdateButton::RetryUnquarantine,
        ];
        let ids: std::collections::HashSet<_> = all.iter().map(|b| b.id()).collect();
        assert_eq!(ids.len(), all.len());
    }

    /// The download's bar, the size not known yet, and `취소` that can't be pressed twice.
    #[test]
    fn a_download_shows_how_far_it_is_and_cancels_once() {
        let progress = Arc::new(Progress::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let state =
            UpdateState::Downloading { version: "0.4.0".into(), progress: progress.clone(), cancel: cancel.clone() };
        let line = status_line(&state, "0.3.1", false);
        assert_eq!((line.text.as_str(), line.progress), ("v0.4.0 받는 중…", Some(0.0)));
        progress.set_stage(Stage::Downloading);
        progress.set(512 * 1024, 2 * 1024 * 1024);
        let line = status_line(&state, "0.3.1", false);
        assert_eq!((line.text.as_str(), line.progress), ("v0.4.0 받는 중… 0.5 / 2.0 MB", Some(0.25)));
        cancel.store(true, Ordering::Relaxed);
        assert!(status_line(&state, "0.3.1", false).buttons.is_empty(), "stopping: no second 취소");
        assert!(state.busy() && UpdateState::Swapping { version: "0.4.0".into() }.busy());
        assert!(!UpdateState::Available { version: "0.4.0".into() }.busy());
    }

    /// 3.1: what came from the test feed says so, in AMBER.
    #[test]
    fn the_test_feed_is_marked() {
        let available = UpdateState::Available { version: "0.4.0".into() };
        assert!(status_line(&available, "0.3.1", true).feed);
        assert!(!status_line(&available, "0.3.1", false).feed);
        assert!(!status_line(&UpdateState::Unchecked, "0.3.1", true).feed, "nothing read yet");
        assert!(!status_line(&UpdateState::Checking, "0.3.1", true).feed);
    }

    /// macOS where it can't swap (2.2): a translocated app whose original is not known (or can't be
    /// written) gets the guide and the release link, nothing else.
    #[test]
    fn macos_shows_the_release_link() {
        let state =
            UpdateState::CantHere { version: "0.4.0".into(), blocker: Blocker::Translocated { original: None } };
        let line = status_line(&state, "0.3.1", false);
        assert_eq!(
            line.text,
            "v0.4.0 버전이 나왔어요. macOS가 이 앱을 격리된 임시 위치에서 열었어요(격리 실행). Finder에서 Wovi.app을 \
             응용 프로그램 폴더로 옮겨 다시 열어 주세요. 이미 거기 있으면 터미널에서 xattr -dr com.apple.quarantine \
             /Applications/Wovi.app을 실행한 뒤 다시 열어 주세요."
        );
        assert_eq!(buttons(&line), ["릴리스 보기"]);
        assert_eq!((line.color, line.note), (TEXT, None));
        assert_eq!(state.unquarantine_target(), None);
        let built = UpdateState::CantHere { version: "0.4.0".into(), blocker: Blocker::BuiltFromSource };
        assert_eq!(
            status_line(&built, "0.3.1", false).text,
            "v0.4.0 버전이 나왔어요. 직접 빌드한 앱이라 여기서 업데이트하지 않아요."
        );
    }

    /// 2.1: `준비됨` survives a restart, and the last answer is shown again.
    #[test]
    fn the_saved_state_comes_back_after_a_restart() {
        let staged = Staged { version: "999.0.0".into(), path: "updates/v999.0.0/app/wovi.exe".into() };
        let c = UpdateCheck::default();
        assert!(matches!(state_from_saved(&c, Some(&staged), None), UpdateState::Ready { .. }));
        assert!(matches!(state_from_saved(&c, None, None), UpdateState::Unchecked));
        let checked = UpdateCheck { checked_ms: 5, latest: APP_VERSION.into(), ..Default::default() };
        assert!(matches!(state_from_saved(&checked, None, None), UpdateState::UpToDate { checked_ms: 5 }));
        let newer = UpdateCheck { checked_ms: 5, latest: "999.0.0".into(), ..Default::default() };
        assert!(matches!(state_from_saved(&newer, None, None), UpdateState::NotYet { .. }));
        // The file the check chose (`update.json`'s `asset`), as it is saved.
        let asset = serde_json::from_value(serde_json::json!({
            "name": "wovi-desktop-windows-x86_64.zip",
            "size": 10,
            "digest": format!("sha256:{}", "a".repeat(64)),
            "url": "",
        }))
        .unwrap();
        let with_file = UpdateCheck { asset: Some(asset), ..newer.clone() };
        assert!(matches!(state_from_saved(&with_file, None, None), UpdateState::Available { .. }));
        let translocated = Blocker::Translocated { original: Some(PathBuf::from("/Applications/Wovi.app")) };
        let mac = state_from_saved(&with_file, None, Some(&translocated));
        assert!(matches!(&mac, UpdateState::CantHere { blocker, .. } if *blocker == translocated));
        // A refused macOS swap is not saved: after a restart the version is `준비됨` again.
        assert!(matches!(state_from_saved(&with_file, Some(&mac_staged()), None), UpdateState::Ready { .. }));
    }

    /// Closing the window (or quitting) while swapping would leave a new app that doesn't start in
    /// place with no roll back: refused then, allowed in every other state.
    #[test]
    fn the_window_does_not_close_while_swapping() {
        assert!(!may_close(&UpdateState::Swapping { version: "0.4.0".into() }));
        let staged = Staged { version: "0.4.0".into(), path: "updates/v0.4.0/app/wovi.exe".into() };
        let progress = Arc::new(Progress::new());
        let cancel = Arc::new(AtomicBool::new(false));
        for state in [
            UpdateState::Unchecked,
            UpdateState::UpToDate { checked_ms: 1 },
            UpdateState::Checking,
            UpdateState::CheckFailed("x".into()),
            UpdateState::Available { version: "0.4.0".into() },
            UpdateState::NotYet { version: "0.4.0".into() },
            UpdateState::CantHere { version: "0.4.0".into(), blocker: Blocker::Unsupported },
            // A download is cancelled by closing: nothing is half swapped.
            UpdateState::Downloading { version: "0.4.0".into(), progress, cancel },
            UpdateState::Ready { staged },
            UpdateState::Failed { version: None, reason: "x".into() },
        ] {
            assert!(may_close(&state), "{state:?}");
        }
        assert_eq!(CLOSE_WHILE_SWAPPING, "바꾸는 중이에요. 잠시 뒤에 닫아 주세요");
    }

    /// The tab draws its first cards in `SETTINGS_CARDS`' order and `설정 열기` scrolls to the
    /// update card's place in it.
    #[test]
    fn the_update_card_is_found_by_its_key() {
        assert_eq!(card_index(SettingsCard::Update), 3);
        assert_eq!(card_index(SettingsCard::DefaultModel), 0);
        for card in SETTINGS_CARDS {
            assert_eq!(SETTINGS_CARDS.iter().filter(|c| **c == card).count(), 1, "{card:?} once");
        }
    }

    /// 2.2: a translocated app whose original bundle is known offers `격리 풀고 다시 열기` first; while
    /// it runs nothing else starts; a failure is red, keeps the guide under it and offers `다시
    /// 시도` on the same bundle.
    #[test]
    fn a_translocated_mac_app_offers_to_clear_the_quarantine() {
        let original = PathBuf::from("/Applications/Wovi.app");
        let blocker = Blocker::Translocated { original: Some(original.clone()) };
        let state = UpdateState::CantHere { version: "0.4.0".into(), blocker };
        let line = status_line(&state, "0.3.1", false);
        assert_eq!(
            line.text,
            "v0.4.0 버전이 나왔어요. macOS가 이 앱을 격리된 임시 위치에서 열었어요(격리 실행). 응용 프로그램 폴더에 \
             있어도 내려받은 앱을 손으로 바꾸면 이렇게 돼요. 격리를 풀고 다시 열면 여기서 업데이트할 수 있어요."
        );
        assert_eq!(buttons(&line), ["격리 풀고 다시 열기", "릴리스 보기"]);
        assert!(UpdateButton::Unquarantine.primary() && !UpdateButton::RetryUnquarantine.primary());
        assert_eq!(state.unquarantine_target(), Some(&original));

        let running = UpdateState::Unquarantining { version: "0.4.0".into() };
        let line = status_line(&running, "0.3.1", false);
        assert_eq!((line.text.as_str(), line.color, line.buttons.len()), ("격리를 푸는 중…", MUTED, 0));
        assert!(running.busy() && may_close(&running));
        assert_eq!(running.unquarantine_target(), None, "not twice");

        let error = UnquarantineError::Clear("Operation not permitted".into());
        let failed = UpdateState::UnquarantineFailed { version: "0.4.0".into(), original: original.clone(), error };
        let line = status_line(&failed, "0.3.1", false);
        assert_eq!((line.text.as_str(), line.color), ("격리를 풀지 못했어요: Operation not permitted", RED));
        assert_eq!(line.note, Some(TRANSLOCATED_GUIDE));
        assert_eq!(buttons(&line), ["다시 시도", "릴리스 보기"]);
        assert_eq!(failed.unquarantine_target(), Some(&original));
        assert_eq!(failed.version(), Some("0.4.0"), "릴리스 보기 opens the new version's page");
        assert!(!failed.busy() && may_close(&failed));
        let error = UnquarantineError::Reopen("open: no".into());
        let reopen = UpdateState::UnquarantineFailed { version: "0.4.0".into(), original, error };
        assert_eq!(status_line(&reopen, "0.3.1", false).text, "격리는 풀었지만 다시 열지 못했어요: open: no");
    }

    /// 2.5 in a real gpui layout (the headless platform, as the inbox glance test, with a window that
    /// lays out but draws nothing): long lines wrap beside their buttons without running under
    /// them; with too little room the buttons go below, whole.
    #[cfg(target_os = "linux")]
    #[test]
    fn long_card_lines_wrap_and_never_run_under_their_buttons() {
        use std::rc::Rc;

        use gpui::{Bounds, Pixels, Render, Window, WindowBounds, WindowOptions, canvas, point, size};

        type Seen = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;
        /// Records the bounds of the element it is put in (absolute, so it takes no room).
        fn probe(seen: &Seen, key: String) -> impl IntoElement {
            let seen = seen.clone();
            canvas(
                move |b, _, _| {
                    seen.borrow_mut().insert(key, b);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        }
        struct Cards(Box<dyn Fn() -> AnyElement>);
        impl Render for Cards {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                (self.0)()
            }
        }

        let translocated = |original: Option<&str>| UpdateState::CantHere {
            version: "0.3.5".into(),
            blocker: Blocker::Translocated { original: original.map(PathBuf::from) },
        };
        let failed = UpdateState::UnquarantineFailed {
            version: "0.3.5".into(),
            original: "/Applications/Wovi.app".into(),
            error: UnquarantineError::Clear("xattr: [Errno 1] Operation not permitted".into()),
        };
        let lines: Vec<StatusLine> = vec![
            status_line(&translocated(None), "0.3.4", false),
            status_line(&translocated(Some("/Applications/Wovi.app")), "0.3.4", true),
            status_line(&failed, "0.3.4", false),
        ];
        // The width of the card's inside: a narrow settings column, a usual one, a wide one.
        let widths = [240.0f32, 300., 420., 560., 760.];
        let seen: Seen = Rc::default();
        let build = {
            let seen = seen.clone();
            let lines = lines.clone();
            move || {
                let mut rows = Vec::new();
                for w in widths {
                    for (i, line) in lines.iter().enumerate() {
                        let key = |part: &str| format!("{w}/{i}/{part}");
                        let buttons = line
                            .buttons
                            .iter()
                            .enumerate()
                            .map(|(j, b)| {
                                card_button(b.id(), b.label(), b.primary())
                                    .child(probe(&seen, key(&format!("button{j}"))))
                                    .into_any_element()
                            })
                            .collect();
                        let text = status_text(line).child(probe(&seen, key("text")));
                        let status = div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(line_with_buttons(text, buttons))
                            .children(line.note.map(|n| note_text(n).child(probe(&seen, key("note")))));
                        rows.push(div().w(px(w)).relative().child(status).child(probe(&seen, key("row"))));
                    }
                    let restart = card_button("update-restart-app", "앱 다시 시작", false)
                        .child(probe(&seen, format!("{w}/backend/button0")));
                    let backend = line_with_buttons(
                        backend_text().relative().child(probe(&seen, format!("{w}/backend/text"))),
                        vec![restart.into_any_element()],
                    );
                    rows.push(div().w(px(w)).relative().child(backend).child(probe(&seen, format!("{w}/backend/row"))));
                }
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_4()
                    .font_family(super::super::theme::UI_FONT)
                    .children(rows)
                    .into_any_element()
            }
        };

        let opened: Rc<RefCell<Option<String>>> = Rc::default();
        let app = gpui::Application::with_platform(gpui_platform::current_platform(true));
        let result = opened.clone();
        app.run(move |cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(8000.)));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: false,
                ..Default::default()
            };
            // Opening draws the window once: the probes have their bounds by then.
            let task = cx.open_window(options, move |_, cx| cx.new(|_| Cards(Box::new(build))));
            cx.spawn(async move |cx| {
                *result.borrow_mut() = Some(match task.await {
                    Ok(_) => "opened".into(),
                    Err(e) => format!("{e:#}"),
                });
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert_eq!(opened.borrow().as_deref(), Some("opened"));

        let seen = seen.borrow();
        let at = |key: String| *seen.get(&key).unwrap_or_else(|| panic!("{key} was not laid out"));
        let overlap = |a: Bounds<Pixels>, b: Bounds<Pixels>| {
            a.left() < b.right() && b.left() < a.right() && a.top() < b.bottom() && b.top() < a.bottom()
        };
        // (row, buttons, line height, longer than one line can hold): the two translocation lines
        // are always; the failure and the backend line only at the narrower cards.
        let mut rows: Vec<(String, usize, f32, bool)> = Vec::new();
        for w in widths {
            for (i, line) in lines.iter().enumerate() {
                // `text_sm` (14 px) at 1.45.
                rows.push((format!("{w}/{i}"), line.buttons.len(), 14. * 1.45, i < 2 || w <= 420.));
            }
            rows.push((format!("{w}/backend"), 1, 12. * 1.45, w <= 420.));
        }
        for (row, button_count, line_h, long) in rows {
            let (text, frame) = (at(format!("{row}/text")), at(format!("{row}/row")));
            // Wrapped: more than one line, inside the card's width.
            if long {
                assert!(text.size.height > px(line_h * 1.5), "{row}: one line, {text:?}");
            }
            assert!(
                text.right() <= frame.right() + px(0.5) && text.left() >= frame.left(),
                "{row}: {text:?} {frame:?}"
            );
            let buttons: Vec<_> = (0..button_count).map(|j| at(format!("{row}/button{j}"))).collect();
            for (j, b) in buttons.iter().enumerate() {
                assert!(!overlap(text, *b), "{row}: the text runs under button {j}: {text:?} {b:?}");
                assert!(b.right() <= frame.right() + px(0.5), "{row}: button {j} is cut: {b:?} {frame:?}");
            }
            let first = buttons[0];
            let beside = first.left() >= text.right() && first.top() < text.bottom();
            let below = first.top() >= text.bottom();
            assert!(beside || below, "{row}: {text:?} {first:?}");
            // At the narrowest card there is no room for 180 px of text and the buttons: below.
            if row.starts_with("240/") {
                assert!(below, "{row}: the buttons go to the next line: {text:?} {first:?}");
            }
            // At the widest, the text keeps its place beside them.
            if row.starts_with("760/") {
                assert!(beside, "{row}: the buttons stay beside: {text:?} {first:?}");
            }
            if let Some(note) = seen.get(&format!("{row}/note")) {
                assert!(note.top() >= text.bottom() && note.right() <= frame.right() + px(0.5), "{row}: {note:?}");
                assert!(note.size.height > px(12. * 1.45 * 1.5), "{row}: the guide wraps: {note:?}");
            }
        }
    }

    /// 8.14: the line only while the builds differ; the button only when the backend may be
    /// replaced (`client::backend_replaceable`), and not before its first answer.
    #[test]
    fn the_backend_line_shows_only_for_another_build() {
        assert_eq!(backend_line("100-5", "100-5", Some(true)), None);
        assert_eq!(backend_line("100-5", "100-5", Some(false)), None);
        assert_eq!(backend_line("90-4", "100-5", Some(true)), Some(BackendLine { restart: true }));
        assert_eq!(backend_line("90-4", "100-5", Some(false)), Some(BackendLine { restart: false }));
        assert_eq!(backend_line("90-4", "100-5", None), Some(BackendLine { restart: false }));
        assert_eq!(backend_line("", "100-5", Some(true)), Some(BackendLine { restart: true }), "an older backend");
        assert_eq!(backend_line("90-4", "", Some(true)), None, "this build unknown");

        // With the statuses the screen passes: an idle older backend, then one with work.
        let idle = serde_json::json!({ "running": 0, "waiting": 0, "open_requests": 0, "queued": 0 });
        let busy = serde_json::json!({ "running": 1 });
        let status: HashMap<String, serde_json::Value> = [("g".to_string(), idle)].into();
        let r = crate::client::backend_replaceable(status.values(), false);
        assert_eq!(backend_line("90-4", "100-5", Some(r)), Some(BackendLine { restart: true }));
        let status: HashMap<String, serde_json::Value> = [("g".to_string(), busy)].into();
        let r = crate::client::backend_replaceable(status.values(), false);
        assert_eq!(backend_line("90-4", "100-5", Some(r)), Some(BackendLine { restart: false }));
        assert_eq!(BACKEND_BUSY, "에이전트가 일하는 중이에요");
    }
}
