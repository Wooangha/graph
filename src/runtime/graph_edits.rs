//! The record of agents' graph edits: log lines, what editors see (`/mirror`), and undo
//! (`docs/graph-edit-mcp-spec.md` 6.2, 6.3, 7). Owned by b-lead.

use super::State;

impl State {
    /// Called by `edit_graph` right after its change was committed with `change_graph`: `rev` is
    /// the graph's revision after it, `summary` the lines of its answer, `touched` the agents whose
    /// settings it changed (each gets a log line).
    #[allow(dead_code, clippy::unused_self)]
    pub(super) fn remember_graph_edit(&mut self, _caller: u64, _rev: u64, _summary: &[String], _touched: &[u64]) {}
}
