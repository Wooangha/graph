//! Updating the desktop app from inside it (docs/app-update-spec.md), without the screen.
//!
//! The screen (the 앱 업데이트 card, the toasts) uses it in this order:
//! 1. Start-up: [`on_startup`]`(store, `[`after_update_pid`]`())` once the window is open. Its
//!    `StartupNote::updated_to` is the one-time "v{새}로 업데이트했어요." toast.
//! 2. Before `업데이트` is offered: [`update_blocker_now`] (2.2, off the UI thread).
//! 3. Check: [`fetch_release`]`(&`[`Source::from_env`]`())` then [`assess`] gives a [`Check`]
//!    for the status line; keep `asset` in [`UpdateCheck`].
//! 4. `업데이트`: [`prepare_update`] off the UI thread, with an `Arc<`[`Progress`]`>` the card reads
//!    and an `Arc<AtomicBool>` `취소` sets. It returns the [`Staged`] version (also saved in
//!    `update.json`): `준비됨`.
//! 5. `다시 시작` (macOS 4.3, Windows 4.4): [`swap_and_launch`], then `Swapped::wait_started` with
//!    [`STARTED_WAIT`] off the UI thread. Seen: `save_and_stop_all()` then `cx.quit()`. Not seen:
//!    `Swapped::roll_back`, whose error is the card's `실패` reason. Don't save the screen's copy of
//!    [`UpdateCheck`] in between: the new app writes its mark in the same file. Reload it after.
//!    macOS refusing the swap is `Reason::MacBlocked` (4.3 "막힐 때"): [`open_privacy_settings`]
//!    then `다시 시작` again, or [`show_swap_in_finder`] and quit.
//!
//! 6. The 2.3 line's `앱 다시 시작`: [`relaunch_self`] (no swap), then the same quit.
//! 7. A translocated Mac app (2.2) whose [`Blocker`] names the original bundle: `격리 풀고 다시
//!    열기` is [`unquarantine_and_reopen`] off the UI thread, then the same quit.
//!
//! The pure rules the screen also needs: [`remote_action`] (7), [`crate::client::backend_replaceable`]
//! (2.3).

mod after;
mod download;
mod error;
mod platform;
mod prepare;
mod release_info;
mod remote;
mod state;
mod swap;
mod translocation;
mod unpack;

// `ai-graph machine install` (both builds).
pub use remote::install_precheck;
// The desktop app's: `main`'s `--after-update`, the 앱 업데이트 card and the remote card. The
// headless build has no screen.
#[cfg_attr(not(feature = "gui"), allow(unused_imports))]
pub use self::{
    after::{
        LATE_AFTER_ROLL_BACK, STARTED_WAIT, after_update_pid, begin_after_update, on_startup, open_privacy_settings,
        relaunch_self, set_after_update_pid, show_swap_in_finder, started_after_roll_back, swap_and_launch,
    },
    download::{Progress, Stage},
    error::{Reason, UpdateError},
    platform::{Blocker, Platform, TRANSLOCATED_GUIDE, update_blocker_now},
    prepare::prepare_update,
    release_info::{Check, Source, assess, fetch_release},
    remote::{RemoteAction, remote_action},
    state::{Staged, UpdateCheck},
    translocation::{UnquarantineError, unquarantine_and_reopen},
};
