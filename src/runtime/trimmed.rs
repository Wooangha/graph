//! What a mirror cut from the front of the one log whose older history the editor holds
//! (`docs/log-history-spec.md` 5.1): kept until the editor takes it, so the history it loaded
//! grows with the cut instead of going away.

use super::types::LogEntry;
use super::{AgentRuntime, State};

/// At most this many kept entries, or this much text, as the editor's own history (6).
pub const KEEP_ENTRIES: usize = 5000;
pub const KEEP_TEXT_BYTES: usize = 20 * 1024 * 1024;

/// The cut entries of one node, kept for the editor.
#[derive(Default)]
pub struct TrimKeep {
    /// The node whose cut entries are kept; `None`: none are.
    node: Option<u64>,
    entries: Vec<LogEntry>,
    text_bytes: usize,
    /// The front changed in a way that isn't a cut (a reset, a clear, a resent entry removed
    /// first), or too much was kept: what was kept is gone, and the editor drops its history.
    broken: bool,
}

/// What the editor takes: the entries cut since it last took them, oldest first, or `broken`.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
#[derive(Debug, Default)]
pub struct Trimmed {
    pub entries: Vec<LogEntry>,
    pub broken: bool,
}

impl TrimKeep {
    /// Whether `node`'s cut entries are kept.
    pub(super) fn keeps(&self, node: u64) -> bool {
        self.node == Some(node)
    }

    /// Keeps `cut`, the entries just removed from the front of the kept node's log, oldest first.
    pub(super) fn cut(&mut self, cut: impl IntoIterator<Item = LogEntry>) {
        if self.broken {
            return;
        }
        for entry in cut {
            self.text_bytes += entry.text.len();
            self.entries.push(entry);
        }
        if self.entries.len() > KEEP_ENTRIES || self.text_bytes > KEEP_TEXT_BYTES {
            self.break_off();
        }
    }

    /// The kept node's front changed some other way: nothing kept may be joined any more.
    pub(super) fn break_off(&mut self) {
        self.entries = Vec::new();
        self.text_bytes = 0;
        self.broken = true;
    }
}

impl State {
    /// Keeps the entries a mirror cuts from `node`'s log from now on (`None`: from no node).
    /// Changing the node lets go of what was kept for the previous one.
    pub fn keep_trimmed_for(&mut self, node: Option<u64>) {
        if self.trim_keep.node != node {
            self.trim_keep = TrimKeep { node, ..TrimKeep::default() };
        }
    }

    /// The node whose cut entries are kept.
    #[cfg(test)]
    pub fn trimmed_for(&self) -> Option<u64> {
        self.trim_keep.node
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    /// What was cut from `node`'s log since the last call; nothing for a node that isn't kept.
    pub fn take_trimmed(&mut self, node: u64) -> Trimmed {
        if !self.trim_keep.keeps(node) {
            return Trimmed::default();
        }
        let keep = &mut self.trim_keep;
        keep.text_bytes = 0;
        Trimmed { entries: std::mem::take(&mut keep.entries), broken: std::mem::take(&mut keep.broken) }
    }
}

impl AgentRuntime {
    /// [`State::keep_trimmed_for`], for an editor that let go of its history.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn keep_trimmed_for(&self, node: Option<u64>) {
        self.lock().keep_trimmed_for(node);
    }

    /// A mirror update of `node` carrying the entries `seqs` (`reset`: its whole log), with the
    /// backend's first entry `first_seq` when given. For tests here and in the editor.
    #[cfg(test)]
    pub fn mirror_log(&self, node: u64, seqs: std::ops::Range<u64>, first_seq: Option<u64>, reset: bool) {
        let log: Vec<LogEntry> =
            seqs.map(|seq| LogEntry { seq, text: format!("entry {seq}"), ..Default::default() }).collect();
        self.mirror_entries(node, log, first_seq, reset);
    }

    /// [`Self::mirror_log`] with the entries given.
    #[cfg(test)]
    pub fn mirror_entries(&self, node: u64, log: Vec<LogEntry>, first_seq: Option<u64>, reset: bool) {
        let mut n = serde_json::json!({ "id": node, "status": "idle", "log": log, "reset": reset });
        if let Some(first) = first_seq {
            n["first_seq"] = first.into();
        }
        let others: Vec<serde_json::Value> = self
            .lock()
            .nodes
            .keys()
            .filter(|id| **id != node)
            .map(|id| serde_json::json!({ "id": id, "status": "idle", "log": [] }))
            .collect();
        let mut nodes = vec![n];
        nodes.extend(others);
        self.apply_mirror(&serde_json::json!({ "nodes": nodes }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::LogKind;

    fn seqs(t: &Trimmed) -> Vec<u64> {
        t.entries.iter().map(|e| e.seq).collect()
    }

    /// Two nodes with 4000 entries each, a mirror's limit.
    fn full() -> AgentRuntime {
        let rt = AgentRuntime::inert();
        rt.mirror_log(1, 0..4000, None, true);
        rt.mirror_log(2, 0..4000, None, true);
        rt
    }

    /// log-history spec 10, 7a and 7b on the mirror's side.
    #[test]
    fn only_the_kept_node_keeps_what_is_cut_in_order() {
        let rt = full();
        rt.mirror_log(1, 4000..4001, None, false);
        assert!(rt.lock().take_trimmed(1).entries.is_empty(), "nothing is kept before it is asked");
        rt.lock().keep_trimmed_for(Some(1));
        rt.mirror_log(1, 4001..4002, None, false);
        rt.mirror_log(1, 4002..4302, None, false);
        rt.mirror_log(2, 4000..4100, None, false);
        let t = rt.lock().take_trimmed(1);
        assert_eq!(seqs(&t), (1..302).collect::<Vec<_>>());
        assert!(!t.broken);
        assert_eq!(rt.lock().nodes[&1].log.first().unwrap().seq, 302);
        assert!(rt.lock().take_trimmed(1).entries.is_empty(), "taken once");
        assert!(rt.lock().take_trimmed(2).entries.is_empty(), "another node isn't kept");

        // The backend let go of its oldest entries: the same cut.
        rt.mirror_log(1, 4302..4303, Some(400), false);
        assert_eq!(seqs(&rt.lock().take_trimmed(1)), (302..400).collect::<Vec<_>>());

        // Let go: nothing more is kept.
        rt.keep_trimmed_for(Some(1));
        rt.mirror_log(1, 4303..4304, None, false);
        rt.keep_trimmed_for(None);
        assert_eq!(rt.lock().trimmed_for(), None);
        rt.mirror_log(1, 4304..4310, None, false);
        assert!(rt.lock().take_trimmed(1).entries.is_empty());
    }

    /// 7c on the mirror's side: a reset, a cleared log and a resent first entry break it off, also
    /// right after a cut that wasn't taken yet.
    #[test]
    fn a_reset_a_clear_or_a_resent_first_entry_breaks_it_off() {
        let rt = full();
        rt.lock().keep_trimmed_for(Some(1));
        rt.mirror_log(1, 4000..4001, None, false);
        rt.mirror_log(1, 9000..9010, None, true);
        let t = rt.lock().take_trimmed(1);
        assert!(t.broken && t.entries.is_empty());
        assert!(!rt.lock().take_trimmed(1).broken, "said once");

        rt.mirror_log(1, 9010..9011, None, false);
        rt.clear_log(1);
        let t = rt.lock().take_trimmed(1);
        assert!(t.broken && t.entries.is_empty());

        let sent = |seq| LogEntry { seq, kind: LogKind::UserIn, req_id: Some(7), ..Default::default() };
        let rt = AgentRuntime::inert();
        rt.mirror_entries(1, vec![sent(0), LogEntry { seq: 1, ..Default::default() }], None, true);
        rt.lock().keep_trimmed_for(Some(1));
        rt.mirror_entries(1, vec![sent(2)], None, false);
        assert_eq!(rt.lock().nodes[&1].log.first().unwrap().seq, 1);
        assert!(rt.lock().take_trimmed(1).broken);
        // A resent entry that isn't the first leaves the front alone.
        rt.mirror_entries(1, vec![sent(3)], None, false);
        assert!(!rt.lock().take_trimmed(1).broken);
    }

    /// 7f: more cut than the caps without being taken is let go of.
    #[test]
    fn too_much_cut_is_let_go_of() {
        let rt = full();
        rt.lock().keep_trimmed_for(Some(1));
        rt.mirror_log(1, 4000..4000 + KEEP_ENTRIES as u64 + 1, None, false);
        let t = rt.lock().take_trimmed(1);
        assert!(t.broken && t.entries.is_empty());

        let rt = full();
        rt.lock().keep_trimmed_for(Some(1));
        let big = (4000..4003).map(|seq| LogEntry { seq, text: "x".repeat(KEEP_TEXT_BYTES / 2), ..Default::default() });
        rt.mirror_entries(1, big.collect(), Some(4000), false);
        rt.mirror_entries(1, vec![LogEntry { seq: 4003, ..Default::default() }], Some(4003), false);
        assert!(rt.lock().take_trimmed(1).broken, "past the text cap");
    }
}
