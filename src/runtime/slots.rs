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
}

/// Shared by the runtimes of every loaded graph.
#[derive(Default)]
pub struct RuntimeSlots(Mutex<Usage>);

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

    /// A place for one more turn of `runtime`, or `None` when it is at its limit.
    pub(super) fn try_acquire(self: &Arc<Self>, runtime: Runtime) -> Option<Slot> {
        let mut usage = self.usage();
        let limit = usage.limits.of(runtime);
        let running = &mut usage.running[runtime as usize];
        if limit.is_some_and(|max| *running >= max) {
            return None;
        }
        *running += 1;
        Some(Slot { slots: self.clone(), runtime })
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
}
