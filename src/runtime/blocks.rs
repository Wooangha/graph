//! Usage limits that hold back a CLI account (or one model family of it), shared by every graph
//! of the backend: one agent's quota failure tells the others not to start.
//!
//! Lock order: a graph's `State` first, then [`RuntimeBlocks`]. Nothing here locks a graph.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::model::{AgentNode, Graph, Runtime};
use crate::quota::{QuotaScope, QuotaWindow};

/// After a limit resets, agents wait this much longer before they start again.
pub const WAKE_BUFFER_MS: i64 = crate::quota::RESET_BUFFER_SECS * 1000;

/// A probe turn that has run this long without a quota failure counts as a success.
pub(super) const PROBE_OK_AFTER: Duration = Duration::from_secs(120);

/// The file in the store folder that keeps the blocks over a restart.
pub const BLOCKS_FILE: &str = "runtime-blocks.json";

/// One limit that holds back the agents of `runtime` in `scope` until `reset_ms`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub runtime: Runtime,
    pub scope: QuotaScope,
    /// Unix ms when the limit resets, before the wake-up buffer.
    pub reset_ms: i64,
    pub window: QuotaWindow,
    /// The name of the agent whose failure recorded it.
    pub first_node: String,
    /// The graph of that agent.
    pub graph: String,
    /// Unix ms of that failure.
    pub observed_ms: i64,
    /// The user chose to wait it out (`[기다리기]`): screens show it dimmed, out of the badge.
    #[serde(default)]
    pub waiting: bool,
    /// The agent whose turn tests whether the limit is over. Never saved.
    #[serde(skip)]
    pub probing: Option<Prober>,
    /// Stays the same while the limit lasts, even when its time is recorded again.
    #[serde(skip)]
    pub(super) id: u64,
}

/// An agent of one graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prober {
    pub graph: String,
    pub node: u64,
}

/// Which block: one per CLI and scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockKey {
    pub runtime: Runtime,
    pub scope: QuotaScope,
}

impl Block {
    /// When held agents may start again: one of them tests first (see [`RuntimeBlocks::try_probe`]).
    pub fn wake_ms(&self) -> i64 {
        self.reset_ms.saturating_add(WAKE_BUFFER_MS)
    }

    pub fn key(&self) -> BlockKey {
        BlockKey { runtime: self.runtime, scope: self.scope }
    }

    fn covers(&self, runtime: Runtime, family: Option<QuotaScope>) -> bool {
        self.runtime == runtime && (self.scope == QuotaScope::Account || Some(self.scope) == family)
    }
}

/// The model family a node's limit can be narrowed to: its model, else its CLI's default as `cli`
/// (the backend's snapshot, `docs/runtime-defaults-spec.md` 5) or the app's, names Opus or Sonnet.
/// Other models, and an unknown one, only share account-wide blocks.
pub fn model_family(graph: &Graph, node: &AgentNode, cli: Option<&super::defaults::CliDefaults>) -> Option<QuotaScope> {
    let (model, _) = super::defaults::agent_model(graph, node, cli);
    let model = if model.is_empty() { node.runtime.default_model().to_string() } else { model };
    let model = model.to_ascii_lowercase();
    if model.contains("opus") {
        Some(QuotaScope::Opus)
    } else if model.contains("sonnet") {
        Some(QuotaScope::Sonnet)
    } else {
        None
    }
}

#[derive(Default)]
struct Inner {
    blocks: Vec<Block>,
    next_id: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct SavedBlocks {
    #[serde(default)]
    blocks: Vec<Block>,
}

/// Shared by the runtimes of every loaded graph, like [`super::RuntimeSlots`].
#[derive(Default)]
pub struct RuntimeBlocks {
    inner: Mutex<Inner>,
    /// Where the blocks are saved; `None` keeps them in memory only.
    file: Option<PathBuf>,
}

/// What a graph's runtime uses: the backend's blocks and the graph's name in them.
#[derive(Clone, Default)]
pub struct BlockLink {
    pub(super) blocks: Arc<RuntimeBlocks>,
    pub(super) graph: String,
}

impl BlockLink {
    pub(super) fn me(&self, node: u64) -> Prober {
        Prober { graph: self.graph.clone(), node }
    }
}

impl RuntimeBlocks {
    /// Reads the blocks saved in `file` (missing or unreadable: none). Blocks whose time has passed
    /// are dropped.
    pub fn open(file: PathBuf, now_ms: i64) -> Self {
        let saved: SavedBlocks =
            std::fs::read(&file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let count = saved.blocks.len();
        let mut inner = Inner::default();
        for mut block in saved.blocks.into_iter().filter(|b| b.reset_ms > now_ms) {
            inner.next_id += 1;
            block.id = inner.next_id;
            block.probing = None;
            inner.blocks.push(block);
        }
        let blocks = Self { inner: Mutex::new(Inner::default()), file: Some(file) };
        if inner.blocks.len() != count {
            blocks.save(&inner);
        }
        *blocks.lock() = inner;
        blocks
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, inner: &Inner) {
        let Some(file) = &self.file else { return };
        let saved = SavedBlocks { blocks: inner.blocks.clone() };
        let written = serde_json::to_vec_pretty(&saved)
            .map_err(anyhow::Error::from)
            .and_then(|b| crate::store::write_atomic(file, &b));
        if let Err(e) = written {
            crate::daemon_log::line(&format!("실행 환경 막힘 저장 실패: {e:#}"));
        }
    }

    /// Every block now, oldest first, those whose time has passed too.
    #[cfg(test)]
    pub fn list(&self) -> Vec<Block> {
        self.lock().blocks.clone()
    }

    /// The blocks that still hold agents back at `now_ms`, oldest first: what agents, clients and
    /// the app are shown. One whose time has passed is only kept for its probe.
    pub fn current(&self, now_ms: i64) -> Vec<Block> {
        self.lock().blocks.iter().filter(|b| now_ms < b.wake_ms()).cloned().collect()
    }

    /// [`Self::covering`] among the [`Self::current`] blocks: what agents and screens are told.
    pub fn covering_at(&self, runtime: Runtime, family: Option<QuotaScope>, now_ms: i64) -> Option<Block> {
        self.lock()
            .blocks
            .iter()
            .filter(|b| now_ms < b.wake_ms() && b.covers(runtime, family))
            .max_by_key(|b| b.reset_ms)
            .cloned()
    }

    /// The block that holds back an agent of `runtime` and `family` (the one that ends last, if two do).
    pub fn covering(&self, runtime: Runtime, family: Option<QuotaScope>) -> Option<Block> {
        self.lock().blocks.iter().filter(|b| b.covers(runtime, family)).max_by_key(|b| b.reset_ms).cloned()
    }

    /// Records a limit reached with a known reset, by an agent that is not the block's probe. See
    /// [`Self::record_by`].
    #[cfg(test)]
    pub(super) fn record(
        &self,
        key: BlockKey,
        reset_ms: i64,
        window: QuotaWindow,
        node: &str,
        graph: &str,
        observed_ms: i64,
    ) -> u64 {
        self.record_by(key, reset_ms, window, node, graph, observed_ms, None)
    }

    /// Records a limit reached with a known reset; `prober` is the agent that failed. One that is
    /// already recorded keeps who found it first. It is a new limit (a new time, and it began now)
    /// when the old one's time had passed or its probe hit it again; otherwise it is the same limit
    /// still going: when it began stays, and its reset only moves later. Returns the block's id.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_by(
        &self,
        key: BlockKey,
        reset_ms: i64,
        window: QuotaWindow,
        node: &str,
        graph: &str,
        observed_ms: i64,
        prober: Option<&Prober>,
    ) -> u64 {
        let mut inner = self.lock();
        let id = if let Some(b) = inner.blocks.iter_mut().find(|b| b.key() == key) {
            let by_probe = prober.is_some_and(|p| b.probing.as_ref() == Some(p));
            // Only a failure after the block's time is a new block (its senders are told again);
            // a probe before it ("지금 재시도") only brings the time it was given.
            let new_block = observed_ms >= b.wake_ms();
            if new_block || by_probe {
                b.reset_ms = reset_ms;
                b.window = window;
                if new_block {
                    b.observed_ms = observed_ms;
                }
            } else if reset_ms > b.reset_ms {
                b.reset_ms = reset_ms;
                b.window = window;
            }
            b.id
        } else {
            inner.next_id += 1;
            let id = inner.next_id;
            inner.blocks.push(Block {
                runtime: key.runtime,
                scope: key.scope,
                reset_ms,
                window,
                first_node: node.to_string(),
                graph: graph.to_string(),
                observed_ms,
                waiting: false,
                probing: None,
                id,
            });
            id
        };
        self.save(&inner);
        id
    }

    /// The user waits block `key` out. False when there is no such block.
    pub fn mark_waiting(&self, key: BlockKey) -> bool {
        let mut inner = self.lock();
        let Some(b) = inner.blocks.iter_mut().find(|b| b.key() == key) else { return false };
        if !b.waiting {
            b.waiting = true;
            self.save(&inner);
        }
        true
    }

    /// Block `key` lasts at least until `reset_ms`.
    pub(super) fn extend(&self, key: BlockKey, reset_ms: i64) {
        let mut inner = self.lock();
        let Some(b) = inner.blocks.iter_mut().find(|b| b.key() == key && b.reset_ms < reset_ms) else { return };
        b.reset_ms = reset_ms;
        self.save(&inner);
    }

    /// A turn of `runtime` and `family` succeeded: the limits that would have held it back are over.
    pub(super) fn clear_covering(&self, runtime: Runtime, family: Option<QuotaScope>) -> bool {
        let mut inner = self.lock();
        let before = inner.blocks.len();
        inner.blocks.retain(|b| !b.covers(runtime, family));
        let cleared = inner.blocks.len() != before;
        if cleared {
            self.save(&inner);
        }
        cleared
    }

    /// The probe `me` of block `key` ran long enough (or answered): the limit is over.
    pub(super) fn clear_probed(&self, key: BlockKey, me: &Prober) -> bool {
        let mut inner = self.lock();
        let before = inner.blocks.len();
        inner.blocks.retain(|b| b.key() != key || b.probing.as_ref() != Some(me));
        let cleared = inner.blocks.len() != before;
        if cleared {
            self.save(&inner);
        }
        cleared
    }

    /// Makes `me` the one agent that tests block `key`. False when another agent does already.
    pub(super) fn try_probe(&self, key: BlockKey, me: &Prober) -> bool {
        let mut inner = self.lock();
        let Some(b) = inner.blocks.iter_mut().find(|b| b.key() == key) else { return false };
        match &b.probing {
            Some(other) if other != me => false,
            _ => {
                b.probing = Some(me.clone());
                true
            }
        }
    }

    /// `me` no longer tests block `key` (its turn ended without settling it): the next one may.
    pub(super) fn end_probe(&self, key: BlockKey, me: &Prober) {
        let mut inner = self.lock();
        if let Some(b) = inner.blocks.iter_mut().find(|b| b.key() == key && b.probing.as_ref() == Some(me)) {
            b.probing = None;
        }
    }
}
