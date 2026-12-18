//! Node-local history pages and the single older-history row; no I/O or UI dependencies.

use std::collections::{BTreeMap, HashSet};

use crate::machines::MachineId;
use crate::runtime::{LogEntry, LogKind, OlderPage};

pub(super) type HistoryKey = (MachineId, String, u64);
pub(super) const PAGE_SIZE: usize = 500;
const ENTRY_CAP: usize = 5000;
const TEXT_CAP: usize = 20 * 1024 * 1024;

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
    pub joined_at: Option<u64>,
    pub epoch: u64,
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
        Some(OlderRequest { key: log.key.clone(), joined_at: log.joined_at, epoch: self.epoch })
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
            || request.joined_at != first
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
}
