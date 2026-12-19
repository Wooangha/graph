//! Node-local history pages and the single older-history row; no I/O or UI dependencies.

use std::collections::{BTreeMap, HashSet};

use crate::machines::MachineId;
use crate::runtime::{LogEntry, LogKind, OlderPage, State, Trimmed};

pub(super) type HistoryKey = (MachineId, String, u64);
pub(super) const PAGE_SIZE: usize = 500;
const ENTRY_CAP: usize = crate::runtime::KEEP_ENTRIES;
const TEXT_CAP: usize = crate::runtime::KEEP_TEXT_BYTES;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum OlderState {
    #[default]
    Idle,
    Loading,
    Failed(String),
    Capped,
    OldBackend,
}

pub(super) struct OlderLog {
    pub key: HistoryKey,
    pub entries: Vec<LogEntry>,
    pub older_left: Option<u64>,
    pub lost: u64,
    pub joined_at: Option<u64>,
    pub state: OlderState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OlderRequest {
    pub key: HistoryKey,
    /// The front end when it was sent: the first loaded entry, else the first in memory (5.3).
    pub before: u64,
    pub epoch: u64,
}

impl OlderLog {
    /// Where loading goes on from: the first loaded entry, else the first in memory.
    pub fn front(&self) -> u64 {
        self.entries.first().map(|e| e.seq).or(self.joined_at).unwrap_or(0)
    }

    /// Over the caps (6): drops the oldest loaded entries, counting them as older again.
    /// Returns whether any were dropped.
    fn trim_to_caps(&mut self) -> bool {
        let mut text: usize = self.entries.iter().map(|e| e.text.len()).sum();
        let mut drop_n = 0;
        while self.entries.len() - drop_n > ENTRY_CAP || text > TEXT_CAP {
            text -= self.entries[drop_n].text.len();
            drop_n += 1;
        }
        if drop_n > 0 {
            self.entries.drain(..drop_n);
            self.older_left = Some(self.older_left.unwrap_or(0).saturating_add(drop_n as u64));
            self.state = OlderState::Capped;
        }
        drop_n > 0
    }
}

#[derive(Default)]
pub(super) struct OlderHistory {
    pub log: Option<OlderLog>,
    pub old_backends: HashSet<MachineId>,
    epoch: u64,
}

impl OlderHistory {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn clear(&mut self) {
        self.log = None;
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub fn ensure(&mut self, key: HistoryKey, first: Option<u64>) -> bool {
        if self.log.as_ref().is_some_and(|log| log.key == key && log.joined_at == first) {
            return false;
        }
        let discarded = self.log.as_ref().is_some_and(|log| !log.entries.is_empty());
        self.clear();
        self.log = Some(OlderLog {
            key,
            entries: Vec::new(),
            older_left: None,
            lost: 0,
            joined_at: first,
            state: OlderState::Idle,
        });
        discarded
    }

    pub fn begin(&mut self) -> Option<OlderRequest> {
        let log = self.log.as_mut()?;
        if matches!(log.state, OlderState::Loading | OlderState::Capped | OlderState::OldBackend) {
            return None;
        }
        self.epoch = self.epoch.wrapping_add(1);
        log.state = OlderState::Loading;
        Some(OlderRequest { key: log.key.clone(), before: log.front(), epoch: self.epoch })
    }

    /// The node whose cut entries the mirror should keep: one with loaded entries, or loading.
    pub fn keeping(&self) -> Option<u64> {
        self.log.as_ref().filter(|log| !log.entries.is_empty() || log.state == OlderState::Loading).map(|log| log.key.2)
    }

    /// Joins what the mirror cut from `key`'s log (5.1) to the end of the loaded entries, when it
    /// goes on right where they meet the log; otherwise, or when the front broke, drops them.
    /// `first` is the log's first entry now. Returns whether loaded entries were dropped.
    pub fn take_trimmed(&mut self, key: &HistoryKey, trimmed: Trimmed, first: Option<u64>) -> bool {
        let Some(log) = self.log.as_mut().filter(|log| log.key == *key) else { return false };
        if !trimmed.broken && trimmed.entries.is_empty() {
            return false;
        }
        if trimmed.broken || trimmed.entries.first().map(|e| e.seq) != log.joined_at {
            let discarded = !log.entries.is_empty();
            self.clear();
            return discarded;
        }
        let mut entries = std::mem::take(&mut log.entries);
        entries.extend(trimmed.entries);
        log.entries = join_older(&entries, &[]).into_iter().filter(|e| first.is_none_or(|f| e.seq < f)).collect();
        log.joined_at = first;
        log.trim_to_caps();
        false
    }

    pub fn apply(
        &mut self,
        request: &OlderRequest,
        key: &HistoryKey,
        first: Option<u64>,
        page: Result<OlderPage, String>,
    ) -> bool {
        let Some(log) = self.log.as_mut() else { return false };
        if request.epoch != self.epoch
            || request.key != *key
            || log.key != *key
            || log.joined_at != first
            || request.before != log.front()
            || log.state != OlderState::Loading
        {
            return false;
        }
        match page {
            Ok(page) => match page.older {
                None => {
                    self.old_backends.insert(key.0.clone());
                    log.state = OlderState::OldBackend;
                }
                Some(left) => {
                    let entries = join_older(&page.entries, &log.entries);
                    log.entries = entries.into_iter().filter(|e| first.is_none_or(|first| e.seq < first)).collect();
                    log.older_left = Some(left);
                    log.lost = page.lost;
                    log.state = if log.entries.len() > ENTRY_CAP
                        || log.entries.iter().map(|e| e.text.len()).sum::<usize>() > TEXT_CAP
                    {
                        OlderState::Capped
                    } else {
                        OlderState::Idle
                    };
                }
            },
            Err(error) => log.state = OlderState::Failed(error),
        }
        true
    }
}

/// Takes what the mirror cut, joins it, then checks the log's front, in this order and under
/// the mirror's lock (5.1): checking first would see the cut as a changed front. Then tells the
/// mirror which node's cut entries to keep. Returns the log's first entry and whether loaded
/// entries were dropped.
pub(super) fn sync_with_mirror(older: &mut OlderHistory, s: &mut State, key: &HistoryKey) -> (Option<u64>, bool) {
    let node = key.2;
    let trimmed = s.take_trimmed(node);
    let first = s.nodes.get(&node).and_then(|st| st.log.first()).map(|e| e.seq);
    let mut discarded = older.take_trimmed(key, trimmed, first);
    discarded |= older.ensure(key.clone(), first);
    s.keep_trimmed_for(older.keeping());
    (first, discarded)
}

/// Drops the loaded history; the mirror that kept what it cut for it (perhaps another graph's or
/// machine's) stops keeping it.
pub(super) fn let_go(older: &mut OlderHistory, mirror: &mut Option<crate::runtime::AgentRuntime>) {
    older.clear();
    if let Some(mirror) = mirror.take() {
        mirror.keep_trimmed_for(None);
    }
}

pub(super) fn joined_entries<'a>(older: &'a [LogEntry], log: &'a [LogEntry]) -> Vec<&'a LogEntry> {
    let first = log.first().map(|e| e.seq);
    let mut by_seq = BTreeMap::new();
    for entry in older.iter().filter(|e| first.is_none_or(|first| e.seq < first)).chain(log) {
        by_seq.insert(entry.seq, entry);
    }
    let mut seen = HashSet::new();
    let mut entries: Vec<_> = by_seq
        .into_values()
        .rev()
        .filter(|e| e.req_id.filter(|_| e.kind == LogKind::UserIn).is_none_or(|rid| seen.insert(rid)))
        .collect();
    entries.reverse();
    entries
}

pub(super) fn join_older(older: &[LogEntry], log: &[LogEntry]) -> Vec<LogEntry> {
    joined_entries(older, log).into_iter().cloned().collect()
}

pub(super) fn history_counts(log: Option<&OlderLog>, has_file: bool, dropped: u64, omitted: u64) -> (u64, u64) {
    if !has_file {
        return (0, dropped);
    }
    (log.and_then(|h| h.older_left).unwrap_or(dropped.saturating_add(omitted)), log.map_or(0, |h| h.lost))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OlderAction {
    Expand,
    Fetch,
    Export,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OlderRow {
    pub text: String,
    pub action: OlderAction,
    pub failed: bool,
    pub file: Option<String>,
}

pub(super) fn older_row(
    hidden: usize,
    backend: Option<u64>,
    lost: u64,
    state: &OlderState,
    old_backend: bool,
) -> Option<OlderRow> {
    let (text, action, failed) = if matches!(state, OlderState::Loading) {
        ("이전 기록 불러오는 중…".into(), OlderAction::None, false)
    } else if hidden > 0 {
        (
            format!("이전 기록 {}개 더 보기", (hidden as u64).saturating_add(backend.unwrap_or(0))),
            OlderAction::Expand,
            false,
        )
    } else if old_backend || matches!(state, OlderState::OldBackend) {
        ("백엔드가 이전 버전이라 이전 기록을 여기서 볼 수 없어요 · 내보내기".into(), OlderAction::Export, false)
    } else if let OlderState::Failed(_) = state {
        ("이전 기록을 불러오지 못했어요 · 다시 시도".into(), OlderAction::Fetch, true)
    } else if backend != Some(0) {
        if matches!(state, OlderState::Capped) {
            (
                format!("이전 기록 {}개는 Markdown으로 내보내서 볼 수 있어요 · 내보내기", backend.unwrap_or(0)),
                OlderAction::Export,
                false,
            )
        } else {
            (
                backend.map_or_else(|| "이전 기록 더 보기".into(), |n| format!("이전 기록 {n}개 더 보기")),
                OlderAction::Fetch,
                false,
            )
        }
    } else if lost > 0 {
        (format!("보관 한도를 넘어 더 오래된 항목 {lost}개는 삭제됐어요"), OlderAction::None, false)
    } else {
        return None;
    };
    Some(OlderRow { text, action, failed, file: None })
}

/// `보기` couldn't reach the record line: older history has no more, or not this far.
pub(in crate::editor) const SEEK_TOO_OLD: &str = "기록이 너무 오래돼서 보기를 할 수 없어요";
/// Loading older history for it failed.
pub(in crate::editor) const SEEK_FAILED: &str = "이전 기록을 불러오지 못해서 보기를 할 수 없어요";

/// The next step of `보기` toward a record line that may be older than the log on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seek {
    /// It is loaded: jump to it.
    Jump,
    /// Load the next older page, then look again.
    Load,
    /// A page is on its way already: look again when it comes.
    Wait,
    /// It can't be reached: say why.
    GiveUp(&'static str),
}

/// `found`: the line is among the entries loaded or in memory; `front_ms`: when the oldest of
/// them was written; `edit_ms`: when the edit was made (lines are written right after it, so
/// once the front is older the line would be loaded: it is gone); `more`: older entries the
/// backend still has; `first`: the first look (a failure before it is tried again).
pub(super) fn seek_step(
    found: bool,
    front_ms: Option<u64>,
    edit_ms: Option<u64>,
    state: &OlderState,
    more: bool,
    first: bool,
) -> Seek {
    if found {
        return Seek::Jump;
    }
    if *state == OlderState::Loading {
        return Seek::Wait;
    }
    if let (Some(front), Some(at)) = (front_ms.filter(|ms| *ms > 0), edit_ms.filter(|ms| *ms > 0))
        && front < at
    {
        return Seek::GiveUp(SEEK_TOO_OLD);
    }
    match state {
        OlderState::Failed(_) if !first => Seek::GiveUp(SEEK_FAILED),
        OlderState::Capped | OlderState::OldBackend => Seek::GiveUp(SEEK_TOO_OLD),
        _ if !more => Seek::GiveUp(SEEK_TOO_OLD),
        _ => Seek::Load,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(seq: u64) -> LogEntry {
        LogEntry { seq, text: format!("entry {seq}"), ..Default::default() }
    }
    fn key(node: u64) -> HistoryKey {
        (MachineId::Local, "graph".into(), node)
    }
    fn page(seqs: &[u64], older: Option<u64>) -> Result<OlderPage, String> {
        Ok(OlderPage { entries: seqs.iter().map(|s| entry(*s)).collect(), older, lost: 3 })
    }
    fn seqs(log: &[LogEntry]) -> Vec<u64> {
        log.iter().map(|e| e.seq).collect()
    }

    /// Node 1 of a mirror holding entries 1000..5000 (its 4000), with 500..1000 loaded before
    /// them: the mirror keeps what it cuts from now on.
    fn loaded() -> (crate::runtime::AgentRuntime, OlderHistory) {
        let rt = crate::runtime::AgentRuntime::inert();
        rt.mirror_log(1, 1000..5000, None, true);
        let mut history = OlderHistory::default();
        sync(&rt, &mut history);
        let request = history.begin().unwrap();
        assert_eq!(request.before, 1000);
        assert!(history.apply(&request, &key(1), Some(1000), page(&(500..1000).collect::<Vec<_>>(), Some(500))));
        sync(&rt, &mut history);
        (rt, history)
    }

    fn sync(rt: &crate::runtime::AgentRuntime, history: &mut OlderHistory) -> (Option<u64>, bool) {
        sync_with_mirror(history, &mut rt.lock(), &key(1))
    }

    fn shown(rt: &crate::runtime::AgentRuntime, history: &OlderHistory) -> Vec<u64> {
        let s = rt.lock();
        seqs(&join_older(&history.log.as_ref().unwrap().entries, &s.nodes[&1].log))
    }

    /// 10, 7a: cut one, then 300 more: they join the loaded entries, and nothing is missing.
    #[test]
    fn what_a_full_mirror_cuts_joins_the_loaded_history() {
        let (rt, mut history) = loaded();
        assert_eq!(rt.lock().trimmed_for(), Some(1));
        rt.mirror_log(1, 5000..5001, None, false);
        assert_eq!(sync(&rt, &mut history), (Some(1001), false));
        rt.mirror_log(1, 5001..5301, None, false);
        assert_eq!(sync(&rt, &mut history), (Some(1301), false));
        let log = history.log.as_ref().unwrap();
        assert_eq!(seqs(&log.entries), (500..1301).collect::<Vec<_>>());
        assert_eq!(log.joined_at, Some(1301));
        assert_eq!(shown(&rt, &history), (500..5301).collect::<Vec<_>>());
        // The backend letting go of its oldest is the same.
        rt.mirror_log(1, 5301..5302, Some(2000), false);
        sync(&rt, &mut history);
        assert_eq!(shown(&rt, &history), (500..5302).collect::<Vec<_>>());
    }

    /// 7b: nothing is kept without loaded entries, nor for another node.
    #[test]
    fn nothing_is_kept_without_a_loaded_history() {
        let rt = crate::runtime::AgentRuntime::inert();
        rt.mirror_log(1, 1000..5000, None, true);
        let mut history = OlderHistory::default();
        sync(&rt, &mut history);
        assert_eq!(rt.lock().trimmed_for(), None);
        rt.mirror_log(1, 5000..5010, None, false);
        assert!(rt.lock().take_trimmed(1).entries.is_empty());
        let (rt, mut history) = loaded();
        sync_with_mirror(&mut history, &mut rt.lock(), &key(2));
        assert_eq!(rt.lock().trimmed_for(), None, "another node's history: the loaded one is gone");
    }

    /// 7c: a cut that doesn't go on where they meet, or a reset, clear or resent first entry
    /// after a cut (both before the editor takes it), drops the loaded history.
    #[test]
    fn a_broken_front_drops_the_loaded_history_and_joins_nothing() {
        let (rt, mut history) = loaded();
        rt.mirror_log(1, 5000..5001, None, false);
        rt.mirror_log(1, 9000..9100, None, true);
        assert_eq!(sync(&rt, &mut history), (Some(9000), true));
        assert!(history.log.as_ref().unwrap().entries.is_empty());
        assert_eq!(rt.lock().trimmed_for(), None);

        let (rt, mut history) = loaded();
        rt.mirror_log(1, 5000..5001, None, false);
        rt.clear_log(1);
        assert!(sync(&rt, &mut history).1);

        let (_, mut history) = loaded();
        let gap = Trimmed { entries: vec![entry(1500)], broken: false };
        assert!(history.take_trimmed(&key(1), gap, Some(1501)));
        assert!(history.log.is_none());
    }

    /// 7f: letting go of the history (another node, graph or machine) stops the mirror keeping.
    #[test]
    fn letting_go_stops_the_mirror_keeping() {
        let (rt, mut history) = loaded();
        rt.mirror_log(1, 5000..5005, None, false);
        let mut mirror = Some(rt.clone());
        let_go(&mut history, &mut mirror);
        assert!(history.log.is_none() && mirror.is_none());
        assert_eq!(rt.lock().trimmed_for(), None);
        assert!(rt.lock().take_trimmed(1).entries.is_empty(), "what was kept is gone");
    }

    /// 7g: taking the cut entries first keeps the history; checking the front first loses it.
    #[test]
    fn the_cut_is_taken_before_the_front_is_checked() {
        let (rt, mut history) = loaded();
        rt.mirror_log(1, 5000..5001, None, false);
        let first = rt.lock().nodes[&1].log.first().map(|e| e.seq);
        assert!(history.ensure(key(1), first), "checked first, the cut reads as a changed front");
        let (rt, mut history) = loaded();
        rt.mirror_log(1, 5000..5001, None, false);
        assert!(!sync(&rt, &mut history).1);
        assert_eq!(seqs(&history.log.as_ref().unwrap().entries), (500..1001).collect::<Vec<_>>());
    }

    /// 7d: an answer still applies after cuts while it was on its way, also when nothing was
    /// loaded yet; a reset meanwhile drops it.
    #[test]
    fn an_answer_on_its_way_survives_cuts_but_not_a_reset() {
        let (rt, mut history) = loaded();
        let request = history.begin().unwrap();
        assert_eq!(request.before, 500);
        rt.mirror_log(1, 5000..5050, None, false);
        let (first, _) = sync(&rt, &mut history);
        assert!(history.apply(&request, &key(1), first, page(&(0..500).collect::<Vec<_>>(), Some(0))));
        assert_eq!(shown(&rt, &history), (0..5050).collect::<Vec<_>>());

        // Nothing loaded yet: the request is sent from the log's front, which the cut becomes.
        let rt = crate::runtime::AgentRuntime::inert();
        rt.mirror_log(1, 1000..5000, None, true);
        let mut history = OlderHistory::default();
        sync(&rt, &mut history);
        let request = history.begin().unwrap();
        rt.lock().keep_trimmed_for(history.keeping());
        rt.mirror_log(1, 5000..5010, None, false);
        let (first, _) = sync(&rt, &mut history);
        assert!(history.apply(&request, &key(1), first, page(&(500..1000).collect::<Vec<_>>(), Some(500))));
        assert_eq!(shown(&rt, &history), (500..5010).collect::<Vec<_>>());

        let (rt, mut history) = loaded();
        let request = history.begin().unwrap();
        rt.mirror_log(1, 9000..9010, None, true);
        let (first, _) = sync(&rt, &mut history);
        assert!(!history.apply(&request, &key(1), first, page(&[1, 2], Some(0))));
    }

    /// 7e: joined past the cap, the oldest loaded entries go, counted as older again; the answer
    /// on its way is dropped.
    #[test]
    fn joining_past_the_cap_drops_the_oldest_and_the_answer_on_its_way() {
        let rt = crate::runtime::AgentRuntime::inert();
        rt.mirror_log(1, 10_000..14_000, None, true);
        let mut history = OlderHistory::default();
        sync(&rt, &mut history);
        let request = history.begin().unwrap();
        let loaded: Vec<u64> = (10_000 - ENTRY_CAP as u64 + 100..10_000).collect();
        assert!(history.apply(&request, &key(1), Some(10_000), page(&loaded, Some(7))));
        sync(&rt, &mut history);
        let request = history.begin().unwrap();
        rt.mirror_log(1, 14_000..14_300, None, false);
        let (first, _) = sync(&rt, &mut history);
        let log = history.log.as_ref().unwrap();
        assert_eq!(log.entries.len(), ENTRY_CAP);
        assert_eq!(log.entries.last().unwrap().seq, 10_299, "the newest cut stays");
        assert_eq!(log.state, OlderState::Capped);
        assert_eq!(log.older_left, Some(7 + 200));
        assert!(!history.apply(&request, &key(1), first, page(&[1, 2], Some(0))));
        let row = older_row(0, history.log.as_ref().unwrap().older_left, 0, &OlderState::Capped, false).unwrap();
        assert_eq!(row.action, OlderAction::Export);
        assert!(row.text.contains("207"));
    }

    #[test]
    fn history_join_deduplicates_orders_and_keeps_memory_overlaps() {
        let older = vec![entry(3), entry(1), entry(2), entry(2), entry(4)];
        let log = vec![entry(3), entry(4), entry(5)];
        assert_eq!(seqs(&join_older(&older, &log)), vec![1, 2, 3, 4, 5]);
        assert_eq!(seqs(&join_older(&older, &[])), vec![1, 2, 3, 4]);
        let older = vec![LogEntry { req_id: Some(7), kind: LogKind::UserIn, ..entry(1) }];
        let log = vec![LogEntry { req_id: Some(7), kind: LogKind::UserIn, ..entry(4) }];
        assert_eq!(seqs(&join_older(&older, &log)), vec![4]);
    }

    #[test]
    fn history_row_covers_all_eight_states_and_counts() {
        let row = |hidden, backend, lost, state, old| older_row(hidden, backend, lost, &state, old);
        let expand = row(400, Some(600), 0, OlderState::Idle, false).unwrap();
        assert_eq!((expand.text.as_str(), expand.action), ("이전 기록 1000개 더 보기", OlderAction::Expand));
        let fetch = row(0, Some(600), 0, OlderState::Idle, false).unwrap();
        assert_eq!((fetch.text.as_str(), fetch.action), ("이전 기록 600개 더 보기", OlderAction::Fetch));
        assert_eq!(row(0, None, 0, OlderState::Idle, false).unwrap().text, "이전 기록 더 보기");
        assert_eq!(row(0, Some(600), 0, OlderState::Loading, false).unwrap().action, OlderAction::None);
        let failed = row(0, Some(600), 0, OlderState::Failed("offline".into()), false).unwrap();
        assert!(failed.failed && failed.text.contains("다시 시도"));
        assert_eq!(failed.action, OlderAction::Fetch);
        assert_eq!(row(0, Some(600), 0, OlderState::Capped, false).unwrap().action, OlderAction::Export);
        assert!(row(0, Some(0), 0, OlderState::Idle, true).unwrap().text.contains("이전 버전"));
        assert_eq!(row(400, Some(600), 0, OlderState::OldBackend, true).unwrap().action, OlderAction::Expand);
        let lost = row(0, Some(0), 9, OlderState::Idle, false).unwrap();
        assert_eq!(
            (lost.text.as_str(), lost.action),
            ("보관 한도를 넘어 더 오래된 항목 9개는 삭제됐어요", OlderAction::None)
        );
        assert!(row(0, Some(0), 0, OlderState::Idle, false).is_none());
    }

    #[test]
    fn history_discards_on_first_seq_or_key_change_and_rejects_late_answers() {
        let mut history = OlderHistory::default();
        history.ensure(key(1), Some(10));
        let request = history.begin().unwrap();
        assert!(history.apply(&request, &key(1), Some(10), page(&[8, 9], Some(7))));
        assert!(!history.ensure(key(1), Some(10)));
        assert_eq!(seqs(&history.log.as_ref().unwrap().entries), vec![8, 9]);
        assert!(history.ensure(key(1), Some(11)));
        assert!(history.log.as_ref().unwrap().entries.is_empty());
        let request = history.begin().unwrap();
        assert!(!history.apply(&request, &key(2), Some(11), page(&[8, 9], Some(7))));
        assert!(!history.apply(&request, &key(1), Some(12), page(&[8, 9], Some(7))));
        history.ensure(key(2), Some(11));
        history.ensure(key(1), Some(11));
        assert!(!history.apply(&request, &key(1), Some(11), page(&[8, 9], Some(7))));
        let request = history.begin().unwrap();
        assert!(history.apply(&request, &key(1), Some(11), page(&[8, 9], Some(7))));
        assert!(history.ensure(key(1), None));
        assert!(history.log.as_ref().unwrap().entries.is_empty());
    }

    #[test]
    fn history_old_backend_discards_page_and_is_remembered_per_machine() {
        let mut history = OlderHistory::default();
        history.ensure(key(1), Some(10));
        let request = history.begin().unwrap();
        assert!(history.apply(&request, &key(1), Some(10), page(&[0, 1], None)));
        assert!(history.log.as_ref().unwrap().entries.is_empty());
        assert_eq!(history.log.as_ref().unwrap().state, OlderState::OldBackend);
        history.clear();
        history.ensure(key(2), Some(10));
        assert!(history.old_backends.contains(&MachineId::Local));
        assert!(!history.old_backends.contains(&MachineId::Remote("ssh".into())));
    }

    #[test]
    fn history_counts_use_estimate_then_exact_page_and_no_file_means_loss() {
        let mut history = OlderHistory::default();
        history.ensure(key(1), Some(10));
        assert_eq!(history_counts(history.log.as_ref(), true, 20, 30), (50, 0));
        let request = history.begin().unwrap();
        assert!(history.apply(&request, &key(1), Some(10), page(&[8, 9], Some(7))));
        assert_eq!(history_counts(history.log.as_ref(), true, 20, 30), (7, 3));
        assert_eq!(history_counts(history.log.as_ref(), false, 20, 30), (0, 20));
    }

    #[test]
    fn history_machine_graph_switch_and_same_key_return_do_not_accept_an_old_request() {
        let mut history = OlderHistory::default();
        for other in [(MachineId::Remote("ssh".into()), "graph".into(), 1), (MachineId::Local, "other".into(), 1)] {
            history.ensure(key(1), Some(10));
            let request = history.begin().unwrap();
            history.ensure(other.clone(), Some(10));
            assert!(!history.apply(&request, &other, Some(10), page(&[8, 9], Some(7))));
            history.ensure(key(1), Some(10));
            assert!(!history.apply(&request, &key(1), Some(10), page(&[8, 9], Some(7))));
        }
        let request = history.begin().unwrap();
        history.clear();
        assert!(!history.apply(&request, &key(1), Some(10), page(&[8, 9], Some(7))));
    }

    #[test]
    fn history_failures_retry_and_pages_crossing_caps_are_kept() {
        let mut history = OlderHistory::default();
        history.ensure(key(1), Some(10_000));
        let request = history.begin().unwrap();
        assert!(history.begin().is_none());
        assert!(history.apply(&request, &key(1), Some(10_000), Err("offline".into())));
        assert!(matches!(history.log.as_ref().unwrap().state, OlderState::Failed(_)));
        let request = history.begin().unwrap();
        let entries = (0..5001).map(entry).collect();
        assert!(history.apply(&request, &key(1), Some(10_000), Ok(OlderPage { entries, older: Some(6), lost: 0 })));
        assert_eq!(history.log.as_ref().unwrap().entries.len(), 5001);
        assert_eq!(history.log.as_ref().unwrap().state, OlderState::Capped);
        assert!(history.begin().is_none());
        let mut history = OlderHistory::default();
        history.ensure(key(1), Some(10));
        let request = history.begin().unwrap();
        let entries = vec![LogEntry { text: "x".repeat(TEXT_CAP + 1), ..entry(1) }];
        assert!(history.apply(&request, &key(1), Some(10), Ok(OlderPage { entries, older: Some(1), lost: 0 })));
        assert_eq!(history.log.as_ref().unwrap().state, OlderState::Capped);
    }

    /// `보기` on a record line older than the log on screen: pages are loaded until it is there,
    /// and it gives up, saying why, when there is no more, not this far back, or loading failed.
    #[test]
    fn seeking_a_record_line_loads_older_pages_until_it_is_there() {
        let idle = OlderState::Idle;
        assert_eq!(seek_step(true, Some(5), Some(9), &OlderState::Capped, false, true), Seek::Jump, "loaded");
        assert_eq!(seek_step(false, Some(20), Some(9), &idle, true, true), Seek::Load, "older than the front");
        assert_eq!(seek_step(false, Some(20), Some(9), &OlderState::Loading, true, true), Seek::Wait);
        assert_eq!(seek_step(false, Some(20), Some(9), &idle, false, false), Seek::GiveUp(SEEK_TOO_OLD), "no more");
        assert_eq!(
            seek_step(false, Some(5), Some(9), &idle, true, false),
            Seek::GiveUp(SEEK_TOO_OLD),
            "loaded past it"
        );
        assert_eq!(seek_step(false, Some(9), Some(9), &idle, true, false), Seek::Load, "the same moment: not past");
        assert_eq!(seek_step(false, Some(0), Some(9), &idle, true, false), Seek::Load, "legacy entries have no time");
        assert_eq!(seek_step(false, Some(20), None, &idle, true, false), Seek::Load, "an edit no longer listed");
        for state in [OlderState::Capped, OlderState::OldBackend] {
            assert_eq!(seek_step(false, Some(20), Some(9), &state, true, false), Seek::GiveUp(SEEK_TOO_OLD));
        }
        let failed = OlderState::Failed("offline".into());
        assert_eq!(seek_step(false, Some(20), Some(9), &failed, true, true), Seek::Load, "tried again first");
        assert_eq!(seek_step(false, Some(20), Some(9), &failed, true, false), Seek::GiveUp(SEEK_FAILED));
        assert_eq!(SEEK_TOO_OLD, "기록이 너무 오래돼서 보기를 할 수 없어요");
    }
}
