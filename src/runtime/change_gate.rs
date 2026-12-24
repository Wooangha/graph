//! The backend's last save against changes that arrive meanwhile. What the backend says it took
//! must be there after a restart: every change from outside (an API call, an agent's tool call)
//! runs inside a [`Change`], and the stop closes the gate and waits for those running before it
//! saves. A change that comes later is refused, so the sender keeps what it sent.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long the stop waits for changes that are running. They take milliseconds; an app that
/// replaces the backend waits 10 s for it to be gone.
pub const CLOSE_WAIT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Gate {
    running: usize,
    closed: bool,
    /// The stop gave up waiting: what is still running may miss the last save.
    saving: bool,
    #[cfg(test)]
    refused: usize,
}

#[derive(Default)]
pub struct ChangeGate {
    gate: Mutex<Gate>,
    left: Condvar,
}

impl ChangeGate {
    fn lock(&self) -> MutexGuard<'_, Gate> {
        self.gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts a change; the stop waits until the result is dropped, so keep it until the answer
    /// is on its way. `None`: the backend is stopping, and the change must not be made.
    pub fn enter(self: &Arc<Self>) -> Option<Change> {
        let mut g = self.lock();
        if g.closed {
            #[cfg(test)]
            {
                g.refused += 1;
            }
            return None;
        }
        g.running += 1;
        Some(Change(self.clone()))
    }

    /// Lets no new change in; [`Self::close`] still waits for those running.
    pub fn refuse_new(&self) {
        self.lock().closed = true;
        self.left.notify_all();
    }

    /// Waits up to `wait` for the stop to begin and says whether it has.
    pub fn closes_within(&self, wait: Duration) -> bool {
        let g = self.lock();
        self.left.wait_timeout_while(g, wait, |g| !g.closed).unwrap_or_else(|e| e.into_inner()).0.closed
    }

    /// Lets no new change in and waits up to `wait` for those running. `false`: some still run.
    pub fn close(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        let mut g = self.lock();
        g.closed = true;
        self.left.notify_all();
        while g.running > 0 {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                g.saving = true;
                return false;
            }
            g = self.left.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    #[cfg(test)]
    pub fn running(&self) -> usize {
        self.lock().running
    }

    /// How many changes came too late.
    #[cfg(test)]
    pub fn refused(&self) -> usize {
        self.lock().refused
    }

    /// As if the backend had started again behind the same address.
    #[cfg(test)]
    pub fn reopen(&self) {
        *self.lock() = Gate::default();
    }
}

/// A change that is being made (see [`ChangeGate::enter`]).
pub struct Change(Arc<ChangeGate>);

impl Change {
    /// Whether what was changed until now is in the last save. Ask once it is made, before
    /// saying that it was taken.
    pub fn is_kept(&self) -> bool {
        !self.0.lock().saving
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        g.running = g.running.saturating_sub(1);
        drop(g);
        self.0.left.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stop_waits_for_running_changes_and_lets_no_new_one_in() {
        let gate = Arc::new(ChangeGate::default());
        let (a, b) = (gate.enter().unwrap(), gate.enter().unwrap());
        let stop = std::thread::spawn({
            let gate = gate.clone();
            move || gate.close(Duration::from_secs(60))
        });
        while !gate.is_closed() {
            std::thread::yield_now();
        }
        assert!(gate.enter().is_none());
        drop(a);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!stop.is_finished(), "one is still running");
        assert!(b.is_kept());
        drop(b);
        assert!(stop.join().unwrap());
        assert!(gate.close(Duration::ZERO), "a second stop has nothing to wait for");
    }

    #[test]
    fn a_change_that_outlives_the_wait_is_not_said_to_be_kept() {
        let gate = Arc::new(ChangeGate::default());
        let slow = gate.enter().unwrap();
        assert!(!gate.close(Duration::from_millis(20)));
        assert!(!slow.is_kept());
    }
}
