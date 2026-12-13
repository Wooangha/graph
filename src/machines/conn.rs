//! When a saved machine is retried: the reconnect rules, apart from the UI that runs them.
//!
//! A machine's connection is its [`ConnState`]. A dropped connection is `Error` with a retry
//! time; there is no separate "dropped" state. These rules decide that time, back off between
//! tries, give up on automatic tries for a machine that needs a typed password, and tell the
//! poll loop what to do with each machine.

use std::time::{Duration, Instant};

use super::ConnState;
use crate::backoff::with_jitter;

/// First wait before retrying, doubled after every failed try.
pub const RETRY_MIN_S: u64 = 2;
/// The wait never grows past this (plus jitter).
pub const RETRY_MAX_S: u64 = 60;
/// Failed `/api/graphs` polls in a row before a remote machine counts as dropped.
pub const POLL_FAILURES_TO_DROP: u32 = 2;

/// One machine's reconnect bookkeeping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconnect {
    /// When to try again; `None`: not scheduled.
    pub retry_at: Option<Instant>,
    backoff_s: u64,
    fails: u32,
    /// Connecting asked the user something (password, code): it would ask again on every
    /// automatic try, so it is retried only when the user says so.
    pub interactive_auth: bool,
}

impl Default for Reconnect {
    fn default() -> Self {
        Self { retry_at: None, backoff_s: RETRY_MIN_S, fails: 0, interactive_auth: false }
    }
}

/// What the poll loop does with a machine this round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollAction {
    /// Its tunnel died: mark it dropped.
    Drop,
    /// Connected: refresh its graph list and status.
    Refresh,
    /// Its retry is due: connect again.
    Retry,
    Nothing,
}

impl Reconnect {
    /// The current wait.
    #[cfg(test)]
    pub fn backoff_s(&self) -> u64 {
        self.backoff_s
    }

    /// Schedules the next try after the current wait, then doubles the wait. `roll` (0 to 1) is
    /// how much jitter to add: see [`crate::backoff`].
    pub fn schedule(&mut self, now: Instant, roll: f64) {
        self.retry_at = Some(now + with_jitter(Duration::from_secs(self.backoff_s), roll));
        self.backoff_s = (self.backoff_s * 2).min(RETRY_MAX_S);
    }

    /// Nothing scheduled (a try starts, an install starts, the user turned it off).
    pub fn cancel(&mut self) {
        self.retry_at = None;
    }

    /// Connected: the next drop starts from the shortest wait again.
    pub fn connected(&mut self) {
        self.retry_at = None;
        self.backoff_s = RETRY_MIN_S;
        self.fails = 0;
    }

    /// The connection was lost. Returns the state to show; a retry is scheduled unless the
    /// machine needs a typed password.
    pub fn dropped(&mut self, why: &str, now: Instant, roll: f64) -> ConnState {
        if !self.interactive_auth {
            self.schedule(now, roll);
        }
        ConnState::Error(why.to_string())
    }

    /// A connection attempt ended with `state`. Only plain errors are retried (a refused login
    /// or a missing install would fail the same way), only for machines that connect on their
    /// own, and never for one that needs a typed password.
    pub fn attempt_failed(&mut self, state: &ConnState, auto_connect: bool, now: Instant, roll: f64) {
        if matches!(state, ConnState::Error(_)) && auto_connect && !self.interactive_auth {
            self.schedule(now, roll);
        }
    }

    /// "지금 다시 연결": the next try starts from the shortest wait.
    pub fn retry_now(&mut self) {
        self.backoff_s = RETRY_MIN_S;
    }

    /// The PC woke from sleep: a dropped machine that may retry on its own does so now.
    pub fn woke(&mut self, state: &ConnState, auto_connect: bool, now: Instant) {
        if auto_connect && matches!(state, ConnState::Error(_)) && !self.interactive_auth {
            self.backoff_s = RETRY_MIN_S;
            self.retry_at = Some(now);
        }
    }

    /// A status poll answered.
    pub fn poll_ok(&mut self) {
        self.fails = 0;
    }

    /// A status poll failed. Returns whether a remote machine should now count as dropped.
    pub fn poll_failed(&mut self, remote: bool) -> bool {
        self.fails += 1;
        remote && self.fails >= POLL_FAILURES_TO_DROP
    }

    /// Seconds until the next automatic try, rounded up.
    pub fn retry_in(&self, now: Instant) -> Option<u64> {
        self.retry_at.map(|t| t.saturating_duration_since(now).as_secs() + 1)
    }

    /// What to do with a machine in `state` this round. `tunnel_alive` is `None` for a machine
    /// without a tunnel (this PC, or not connected).
    pub fn poll_action(&self, state: &ConnState, tunnel_alive: Option<bool>, now: Instant) -> PollAction {
        let connected = matches!(state, ConnState::Connected { .. });
        if connected && tunnel_alive == Some(false) {
            PollAction::Drop
        } else if connected {
            PollAction::Refresh
        } else if !matches!(state, ConnState::Connecting | ConnState::Installing)
            && self.retry_at.is_some_and(|t| now >= t)
        {
            PollAction::Retry
        } else {
            PollAction::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> ConnState {
        ConnState::Connected { proto_mismatch: false, remote_os: "linux".into() }
    }

    #[test]
    fn the_wait_doubles_up_to_a_minute_and_resets_once_connected() {
        let (mut r, now) = (Reconnect::default(), Instant::now());
        let mut waits = Vec::new();
        for _ in 0..7 {
            r.schedule(now, 0.0);
            waits.push(r.backoff_s());
        }
        assert_eq!(waits, vec![4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(r.retry_at, Some(now + Duration::from_secs(60)));
        r.connected();
        assert_eq!((r.retry_at, r.backoff_s()), (None, RETRY_MIN_S));
        r.schedule(now, 1.0);
        assert_eq!(r.retry_at, Some(now + Duration::from_millis(2500)), "jitter");
        assert_eq!(r.backoff_s(), 4, "the next wait doubles without the jitter");
    }

    #[test]
    fn a_drop_is_an_error_with_a_retry_unless_a_password_is_needed() {
        let now = Instant::now();
        let mut r = Reconnect::default();
        assert_eq!(r.dropped("SSH 연결이 끊겼어요.", now, 0.0), ConnState::Error("SSH 연결이 끊겼어요.".into()));
        assert_eq!(r.retry_at, Some(now + Duration::from_secs(RETRY_MIN_S)));

        let mut asks = Reconnect { interactive_auth: true, ..Reconnect::default() };
        assert!(matches!(asks.dropped("끊김", now, 0.0), ConnState::Error(_)));
        assert_eq!(asks.retry_at, None, "it would pop a password question on every try");
    }

    #[test]
    fn only_plain_errors_of_self_connecting_machines_are_retried() {
        let now = Instant::now();
        let try_after = |state: ConnState, auto: bool, interactive: bool| {
            let mut r = Reconnect { interactive_auth: interactive, ..Reconnect::default() };
            r.attempt_failed(&state, auto, now, 0.0);
            r.retry_at.is_some()
        };
        assert!(try_after(ConnState::Error("timeout".into()), true, false));
        assert!(!try_after(ConnState::Error("timeout".into()), false, false));
        assert!(!try_after(ConnState::Error("timeout".into()), true, true));
        assert!(!try_after(ConnState::AuthErr("denied".into()), true, false));
        assert!(!try_after(ConnState::NotInstalled("missing".into()), true, false));
    }

    #[test]
    fn the_poll_drops_dead_tunnels_refreshes_live_ones_and_retries_when_due() {
        let now = Instant::now();
        let mut r = Reconnect::default();
        assert_eq!(r.poll_action(&connected(), Some(false), now), PollAction::Drop);
        assert_eq!(r.poll_action(&connected(), Some(true), now), PollAction::Refresh);
        assert_eq!(r.poll_action(&connected(), None, now), PollAction::Refresh, "this PC has no tunnel");
        let state = r.dropped("끊김", now, 0.0);
        assert_eq!(r.poll_action(&state, None, now), PollAction::Nothing, "not due yet");
        let due = now + Duration::from_secs(RETRY_MIN_S);
        assert_eq!(r.poll_action(&state, None, due), PollAction::Retry);
        assert_eq!(r.poll_action(&ConnState::Connecting, None, due), PollAction::Nothing, "already trying");
        assert_eq!(r.poll_action(&ConnState::Installing, None, due), PollAction::Nothing);
    }

    #[test]
    fn two_failed_polls_in_a_row_drop_a_remote_machine_but_never_this_pc() {
        let mut r = Reconnect::default();
        assert!(!r.poll_failed(true));
        r.poll_ok();
        assert!(!r.poll_failed(true), "an answer in between starts the count over");
        assert!(r.poll_failed(true));
        let mut local = Reconnect::default();
        assert!(!local.poll_failed(false) && !local.poll_failed(false) && !local.poll_failed(false));
    }

    #[test]
    fn waking_up_retries_dropped_machines_now_except_password_ones() {
        let now = Instant::now();
        let mut r = Reconnect::default();
        let state = r.dropped("끊김", now, 0.0);
        for _ in 0..4 {
            r.schedule(now, 0.0);
        }
        r.woke(&state, true, now);
        assert_eq!((r.retry_at, r.backoff_s()), (Some(now), RETRY_MIN_S));

        let mut asks = Reconnect { interactive_auth: true, ..Reconnect::default() };
        asks.woke(&ConnState::Error("끊김".into()), true, now);
        assert_eq!(asks.retry_at, None);
        let mut off = Reconnect::default();
        off.woke(&ConnState::Error("끊김".into()), false, now);
        assert_eq!(off.retry_at, None, "a machine that doesn't connect on its own stays off");
    }

    #[test]
    fn the_countdown_rounds_up_and_retry_now_resets_the_wait() {
        let now = Instant::now();
        let mut r = Reconnect::default();
        assert_eq!(r.retry_in(now), None);
        r.schedule(now, 0.0);
        assert_eq!(r.retry_in(now), Some(RETRY_MIN_S + 1));
        assert_eq!(r.retry_in(now + Duration::from_secs(10)), Some(1));
        r.schedule(now, 0.0);
        r.retry_now();
        assert_eq!(r.backoff_s(), RETRY_MIN_S);
    }
}
