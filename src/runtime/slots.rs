//! How many turns may run at once per CLI, over every graph of the backend.

use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::model::Runtime;

/// The most turns each CLI may run at the same time. `None` or 0 = no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeLimits {
    pub claude: Option<u32>,
    pub codex: Option<u32>,
    pub agy: Option<u32>,
}

impl RuntimeLimits {
    /// `runtime`'s limit, if it has one.
    pub fn of(self, runtime: Runtime) -> Option<u32> {
        match runtime {
            Runtime::ClaudeCli => self.claude,
            Runtime::CodexCli => self.codex,
            Runtime::Agy => self.agy,
        }
        .filter(|n| *n > 0)
    }

    /// Sets `runtime`'s limit; `None` takes it away (the settings tab's backend card).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn set(&mut self, runtime: Runtime, limit: Option<u32>) {
        let slot = match runtime {
            Runtime::ClaudeCli => &mut self.claude,
            Runtime::CodexCli => &mut self.codex,
            Runtime::Agy => &mut self.agy,
        };
        *slot = limit.filter(|n| *n > 0);
    }
}

#[derive(Default)]
struct Usage {
    limits: RuntimeLimits,
    running: [u32; Runtime::ALL.len()],
    /// No new turn may start while its CLI is being installed or updated.
    held: [bool; Runtime::ALL.len()],
    /// No new turn of any CLI may start: the backend is about to stop.
    stopping: bool,
}

/// Shared by the runtimes of every loaded graph.
#[derive(Default)]
pub struct RuntimeSlots(Mutex<Usage>);

/// While this exists, new turns of one CLI wait in their inboxes.
pub(super) struct Hold {
    slots: Arc<RuntimeSlots>,
    runtime: Runtime,
}

/// One running turn's place; dropping it lets another turn start.
pub(super) struct Slot {
    slots: Arc<RuntimeSlots>,
    runtime: Runtime,
}

impl RuntimeSlots {
    fn usage(&self) -> MutexGuard<'_, Usage> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A lower limit doesn't stop turns that are already running.
    pub fn set_limits(&self, limits: RuntimeLimits) {
        self.usage().limits = limits;
    }

    /// Keeps new turns of `runtime` from starting; running ones go on. One holder per CLI.
    pub(super) fn hold(self: &Arc<Self>, runtime: Runtime) -> Hold {
        self.usage().held[runtime as usize] = true;
        Hold { slots: self.clone(), runtime }
    }

    /// Keeps new turns of every CLI from starting (`true`), or lets them start again. Running
    /// ones go on.
    pub fn stop_new_turns(&self, stop: bool) {
        self.usage().stopping = stop;
    }

    /// Whether new turns are kept from starting for a stop (see [`Self::stop_new_turns`]).
    #[cfg(test)]
    pub(crate) fn stopping(&self) -> bool {
        self.usage().stopping
    }

    /// How many turns of `runtime` are running now.
    pub(super) fn running(&self, runtime: Runtime) -> u32 {
        self.usage().running[runtime as usize]
    }

    /// A place for one more turn of `runtime`, or `None` when it is at its limit or held.
    pub(super) fn try_acquire(self: &Arc<Self>, runtime: Runtime) -> Option<Slot> {
        let mut usage = self.usage();
        if usage.held[runtime as usize] || usage.stopping {
            return None;
        }
        let limit = usage.limits.of(runtime);
        let running = &mut usage.running[runtime as usize];
        if limit.is_some_and(|max| *running >= max) {
            return None;
        }
        *running += 1;
        Some(Slot { slots: self.clone(), runtime })
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.slots.usage().held[self.runtime as usize] = false;
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut usage = self.slots.usage();
        let running = &mut usage.running[self.runtime as usize];
        *running = running.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_set_per_cli_and_zero_is_none() {
        let mut l = RuntimeLimits::default();
        l.set(Runtime::CodexCli, Some(2));
        assert_eq!((l.of(Runtime::CodexCli), l.of(Runtime::ClaudeCli)), (Some(2), None));
        l.set(Runtime::Agy, Some(0));
        assert_eq!(l.agy, None);
        l.set(Runtime::CodexCli, None);
        assert_eq!(l, RuntimeLimits::default());
        // 0 saved by hand still means no limit.
        assert_eq!(RuntimeLimits { claude: Some(0), ..Default::default() }.of(Runtime::ClaudeCli), None);
    }

    #[test]
    fn a_limit_counts_one_cli_only_and_a_finished_turn_frees_its_place() {
        let slots = Arc::new(RuntimeSlots::default());
        let many: Vec<_> = (0..50).map(|_| slots.try_acquire(Runtime::CodexCli)).collect();
        assert!(many.iter().all(Option::is_some), "off by default");
        slots.set_limits(RuntimeLimits { claude: Some(2), codex: Some(0), ..Default::default() });
        let first = slots.try_acquire(Runtime::ClaudeCli);
        let second = slots.try_acquire(Runtime::ClaudeCli);
        assert!(first.is_some() && second.is_some());
        assert!(slots.try_acquire(Runtime::ClaudeCli).is_none());
        assert!(slots.try_acquire(Runtime::CodexCli).is_some(), "0 means no limit");
        drop(first);
        assert!(slots.try_acquire(Runtime::ClaudeCli).is_some());
    }

    #[test]
    fn a_held_cli_starts_no_turn_until_the_hold_is_gone() {
        let slots = Arc::new(RuntimeSlots::default());
        let turn = slots.try_acquire(Runtime::ClaudeCli);
        let hold = slots.hold(Runtime::ClaudeCli);
        assert!(slots.try_acquire(Runtime::ClaudeCli).is_none());
        assert!(slots.try_acquire(Runtime::CodexCli).is_some(), "only that CLI");
        assert_eq!(slots.running(Runtime::ClaudeCli), 1, "a running turn goes on");
        drop((turn, hold));
        assert_eq!(slots.running(Runtime::ClaudeCli), 0);
        assert!(slots.try_acquire(Runtime::ClaudeCli).is_some());
    }

    #[test]
    fn a_stopping_backend_starts_no_turn_of_any_cli_until_it_goes_on() {
        let slots = Arc::new(RuntimeSlots::default());
        let turn = slots.try_acquire(Runtime::ClaudeCli);
        slots.stop_new_turns(true);
        assert!(Runtime::ALL.into_iter().all(|rt| slots.try_acquire(rt).is_none()));
        assert_eq!(slots.running(Runtime::ClaudeCli), 1, "a running turn goes on");
        slots.stop_new_turns(false);
        assert!(slots.try_acquire(Runtime::CodexCli).is_some());
        drop(turn);
    }
}
