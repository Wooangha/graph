//! One locked commit path and the backend's bounded, in-memory graph change history.

use super::State;
use crate::graph_diff::GraphDiff;
use crate::model::Graph;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const MAX_GRAPH_CHANGES: usize = 200;

/// The change history also stays under this many bytes (as the diffs serialize): an agent whose
/// instructions are megabytes long and is created and deleted over and over must not fill memory.
/// The newest change always stays.
pub const MAX_GRAPH_HISTORY_BYTES: usize = 16 << 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeAuthor {
    User,
    Agent(u64),
    App,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSource {
    pub by: ChangeAuthor,
    pub editor_save: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_id: Option<String>,
}

impl ChangeSource {
    pub fn app() -> Self {
        Self { by: ChangeAuthor::App, editor_save: false, save_id: None }
    }
    pub fn user_save() -> Self {
        Self { by: ChangeAuthor::User, editor_save: true, save_id: None }
    }
    pub fn agent(id: u64) -> Self {
        Self { by: ChangeAuthor::Agent(id), editor_save: false, save_id: None }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphChange {
    pub base_rev: u64,
    pub rev: u64,
    pub ms: i64,
    pub source: ChangeSource,
    pub diff: GraphDiff,
    pub movement: bool,
}

/// What became of one save from an editor, as the backend answers it (and answers a repeat).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SaveResult {
    pub save_id: String,
    pub ok: bool,
    /// Why nothing of this save was applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// (name asked for, name given) for new agents and groups whose name was taken.
    pub renamed: Vec<(String, String)>,
    /// Edges left out: an end is gone, or they would close a cycle.
    pub skipped: usize,
    /// Changed agents or groups that were gone.
    pub missing: usize,
    /// New agents or groups left out: their number is something else's now.
    #[serde(default)]
    pub left_out: usize,
    /// Deletions left out: of agents, groups, edges or members that someone else made after the
    /// graph the editor changed, or that can't be told apart from those (a restart since).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub kept: usize,
    /// The graph's revision after this save.
    pub rev: u64,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A number an old editor made up for something new that an agent had already made under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renumbering {
    pub old: u64,
    pub new: u64,
    /// The revision at which the agent made `old`; editors that saw less than that mean their own.
    pub since_rev: u64,
}

#[derive(Clone, Debug, Default)]
pub struct GraphHistory {
    start_rev: u64,
    entries: VecDeque<GraphChange>,
    /// The serialized size of each entry's diff, and their sum.
    sizes: VecDeque<usize>,
    bytes: usize,
    saves: VecDeque<SaveResult>,
    renumbered: Vec<Renumbering>,
    /// The last agents' graph edits, for the editors' record and undo (`graph_edits.rs`).
    pub(super) edits: VecDeque<super::graph_edits::GraphEdit>,
    /// A mirror of a backend that doesn't report graph edits (before 0.4): no switch, no undo.
    pub(super) edits_unknown: bool,
}

#[allow(dead_code)]
impl GraphHistory {
    pub fn new(start_rev: u64) -> Self {
        Self { start_rev, ..Default::default() }
    }
    /// The answer to an earlier save with this id, among the last [`MAX_GRAPH_CHANGES`].
    pub fn save(&self, save_id: &str) -> Option<&SaveResult> {
        self.saves.iter().rev().find(|s| s.save_id == save_id)
    }
    pub(super) fn remember_save(&mut self, result: SaveResult) {
        self.saves.push_back(result);
        if self.saves.len() > MAX_GRAPH_CHANGES {
            self.saves.pop_front();
        }
    }
    pub(super) fn renumbered(&self) -> &[Renumbering] {
        &self.renumbered
    }
    pub(super) fn remember_renumbering(&mut self, r: Renumbering) {
        self.renumbered.push(r);
        if self.renumbered.len() > MAX_GRAPH_CHANGES {
            self.renumbered.remove(0);
        }
    }
    pub fn start_rev(&self) -> u64 {
        self.start_rev
    }
    pub fn entries(&self) -> &VecDeque<GraphChange> {
        &self.entries
    }
    pub fn is_too_old(&self, rev: u64) -> bool {
        rev < self.entries.front().map_or(self.start_rev, |entry| entry.base_rev)
    }
    fn push(&mut self, mut change: GraphChange) {
        if change.movement
            && self.entries.back().is_some_and(|last| {
                last.movement
                    && last.source.by == change.source.by
                    && last.source.editor_save == change.source.editor_save
            })
        {
            let last = self.entries.pop_back().unwrap();
            self.bytes -= self.sizes.pop_back().unwrap_or(0);
            change.base_rev = last.base_rev;
            change.diff = last.diff.then(change.diff).unwrap_or_default();
        }
        let size = serde_json::to_vec(&change.diff).map_or(0, |v| v.len());
        self.entries.push_back(change);
        self.sizes.push_back(size);
        self.bytes += size;
        while self.entries.len() > 1 && (self.entries.len() > MAX_GRAPH_CHANGES || self.bytes > MAX_GRAPH_HISTORY_BYTES)
        {
            self.entries.pop_front();
            self.bytes -= self.sizes.pop_front().unwrap_or(0);
        }
    }
}

impl State {
    /// Commits configuration and reconciles node state under the caller's existing state lock.
    /// An error leaves both unchanged; sessions and the id watermark remain runtime-owned.
    pub fn change_graph<R, E>(
        &mut self,
        source: ChangeSource,
        change: impl FnOnce(&mut Graph) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut next = self.graph.clone();
        let result = change(&mut next)?;
        next.next_id_hint = next.next_id_hint.max(self.graph.next_id_hint);
        for node in &mut next.nodes {
            node.session_id = self.graph.node(node.id).and_then(|old| old.session_id.clone());
        }
        if let Some(diff) = GraphDiff::between(&self.graph, &next) {
            let base_rev = self.graph_rev;
            super::sync_graph_locked(self, &next);
            self.graph_rev = self.graph_rev.saturating_add(1);
            self.graph_history.push(GraphChange {
                base_rev,
                rev: self.graph_rev,
                ms: chrono::Utc::now().timestamp_millis(),
                source,
                movement: diff.is_movement(),
                diff,
            });
        } else {
            self.graph.next_id_hint = next.next_id_hint;
        }
        Ok(result)
    }
}
