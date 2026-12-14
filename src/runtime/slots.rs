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
    fn of(self, runtime: Runtime) -> Option<u32> {
        match runtime {
            Runtime::ClaudeCli => self.claude,
            Runtime::CodexCli => self.codex,
            Runtime::Agy => self.agy,
        }
        .filter(|n| *n > 0)
    }
}

#[derive(Default)]
struct Usage {
    limits: RuntimeLimits,
    running: [u32; Runtime::ALL.len()],
    /// No new turn may start while its CLI is being installed or updated.
    held: [bool; Runtime::ALL.len()],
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

    /// How many turns of `runtime` are running now.
    pub(super) fn running(&self, runtime: Runtime) -> u32 {
        self.usage().running[runtime as usize]
    }

    /// A place for one more turn of `runtime`, or `None` when it is at its limit or held.
    pub(super) fn try_acquire(self: &Arc<Self>, runtime: Runtime) -> Option<Slot> {
        let mut usage = self.usage();
        if usage.held[runtime as usize] {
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
}
