//! How much log one `/mirror` answer carries.
//!
//! A client takes at most [`super::MAX_RESPONSE_BYTES`] of answer, and a graph's logs together
//! can be larger than that. So a first, resetting or catching-up answer carries the logs only up
//! to a total size, shared fairly between the nodes. Nothing is lost: the full logs stay on the
//! backend (and on disk), and a client that is behind is brought up to date piece by piece.
//!
//! Clients from before this limit work unchanged. They replace their log on `reset` and keep
//! `next_seq` as the place to continue from, so what is sent is always the newest part of a
//! reset and the oldest unsent part of a catch-up, with `next_seq` set to the end of the piece.

use std::borrow::Cow;
use std::ops::Range;

use crate::runtime::LogEntry;

/// What a whole answer should stay under, well below what a client accepts.
pub(super) const RESPONSE_TARGET: usize = 12 * 1024 * 1024;
/// The most log text one answer carries, whatever else it holds.
pub(super) const LOG_BUDGET_MAX: usize = 4 * 1024 * 1024;
/// What is always left for the logs when the rest of the answer is already large.
pub(super) const LOG_BUDGET_MIN: usize = 256 * 1024;
/// The longest text one entry carries on the wire; the full text stays on the backend.
pub(super) const ENTRY_TEXT_MAX: usize = 256 * 1024;
/// A cheap overestimate of an entry's wire size per byte of text (escapes), so small logs are
/// sent without being measured.
const ESCAPE_FACTOR: usize = 6;
const ENTRY_OVERHEAD: usize = 1024;

/// An entry as it goes over the wire: very long texts are cut, with a mark at the end.
pub(super) fn shrink_entry(entry: &LogEntry) -> Cow<'_, LogEntry> {
    if entry.text.len() <= ENTRY_TEXT_MAX {
        return Cow::Borrowed(entry);
    }
    let mut end = ENTRY_TEXT_MAX;
    while !entry.text.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = entry.clone();
    cut.text.truncate(end);
    cut.text.push_str(&format!("\n… ({}바이트 생략)", entry.text.len() - end));
    Cow::Owned(cut)
}

/// The most the entries can take on the wire, counted without serializing them.
pub(super) fn upper_bound(entries: &[&LogEntry]) -> usize {
    entries.iter().map(|e| e.text.len().min(ENTRY_TEXT_MAX + 64).saturating_mul(ESCAPE_FACTOR) + ENTRY_OVERHEAD).sum()
}

/// The size of one entry in the answer.
pub(super) fn wire_size(entry: &LogEntry) -> usize {
    serde_json::to_vec(entry).map_or(entry.text.len() + ENTRY_OVERHEAD, |bytes| bytes.len() + 1)
}

/// What the logs may take: the target minus the rest of the answer, within the bounds.
pub(super) fn log_budget(rest_of_answer: usize) -> usize {
    RESPONSE_TARGET.saturating_sub(rest_of_answer).clamp(LOG_BUDGET_MIN, LOG_BUDGET_MAX)
}

/// Splits `budget` between nodes that need `needs` bytes: a node that needs less than an equal
/// share gets what it needs and the rest is shared by the others, so one noisy node cannot push
/// out the newest entries of the rest.
pub(super) fn fair_shares(needs: &[usize], budget: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..needs.len()).collect();
    order.sort_by_key(|&i| needs[i]);
    let mut shares = vec![0; needs.len()];
    let mut left = budget;
    for (done, &i) in order.iter().enumerate() {
        let equal = left / (needs.len() - done);
        shares[i] = needs[i].min(equal);
        left -= shares[i];
    }
    shares
}

/// Which entries of a node go in. `sizes` are the wire sizes in order. `newest` takes the end of
/// the list (a reset), otherwise the start (catching up). The first entry that does not fit
/// is still taken when nothing else was, so progress is always made.
pub(super) fn pick(sizes: &[usize], share: usize, newest: bool) -> Range<usize> {
    let n = sizes.len();
    if n == 0 {
        return 0..0;
    }
    let mut taken = 0;
    let mut count = 0;
    let order: Box<dyn Iterator<Item = usize>> = if newest { Box::new((0..n).rev()) } else { Box::new(0..n) };
    for i in order {
        if count > 0 && taken + sizes[i] > share {
            break;
        }
        taken += sizes[i];
        count += 1;
    }
    if newest { n - count..n } else { 0..count }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::LogKind;

    fn entry(seq: u64, text: &str) -> LogEntry {
        LogEntry { kind: LogKind::Assistant, text: text.into(), seq, ..Default::default() }
    }

    #[test]
    fn a_node_that_needs_little_leaves_the_rest_to_the_noisy_one() {
        assert_eq!(fair_shares(&[10, 1000, 20], 300), vec![10, 270, 20]);
        assert_eq!(fair_shares(&[1000, 1000], 300), vec![150, 150]);
        assert_eq!(fair_shares(&[5, 5], 300), vec![5, 5]);
        assert!(fair_shares(&[], 300).is_empty());
        let shares = fair_shares(&[7, 900, 900, 3], 500);
        assert!(shares.iter().sum::<usize>() <= 500);
        assert_eq!((shares[0], shares[3]), (7, 3));
    }

    #[test]
    fn a_reset_takes_the_newest_and_a_catch_up_the_oldest_and_both_make_progress() {
        let sizes = [100, 100, 100, 100];
        assert_eq!(pick(&sizes, 250, true), 2..4);
        assert_eq!(pick(&sizes, 250, false), 0..2);
        assert_eq!(pick(&sizes, 10_000, true), 0..4);
        assert_eq!(pick(&sizes, 10, true), 3..4, "the newest entry is never dropped");
        assert_eq!(pick(&sizes, 0, false), 0..1, "a catch-up always moves on by one entry");
        assert_eq!(pick(&[], 10, true), 0..0);
    }

    #[test]
    fn long_texts_are_cut_on_a_character_boundary_with_a_mark() {
        let long = "한".repeat(ENTRY_TEXT_MAX);
        let e = entry(1, &long);
        let shown = shrink_entry(&e);
        assert!(shown.text.len() < ENTRY_TEXT_MAX + 64);
        assert!(shown.text.contains("바이트 생략"));
        assert!(shown.text.starts_with('한'));
        assert!(matches!(shrink_entry(&entry(2, "short")), Cow::Borrowed(_)));
    }

    /// A graph edit's record line keeps its number, kind and details when its text is cut.
    #[test]
    fn a_cut_record_line_keeps_what_the_editor_reads() {
        use crate::runtime::GraphEditLine;
        let line = LogEntry {
            kind: LogKind::System,
            graph_edit: Some(9),
            graph_edit_kind: Some(GraphEditLine::Changed),
            details: Some("[지시사항 · 전]\na".into()),
            ..entry(1, &"x".repeat(ENTRY_TEXT_MAX + 10))
        };
        let shown = shrink_entry(&line);
        assert!(matches!(shown, Cow::Owned(_)));
        assert_eq!((shown.graph_edit, shown.graph_edit_kind), (Some(9), Some(GraphEditLine::Changed)));
        assert_eq!(shown.details, line.details);
        let wire: LogEntry = serde_json::from_slice(&serde_json::to_vec(&*shown).unwrap()).unwrap();
        assert_eq!(wire.graph_edit_kind, Some(GraphEditLine::Changed));
    }

    #[test]
    fn the_budget_shrinks_with_the_rest_of_the_answer_but_never_to_nothing() {
        assert_eq!(log_budget(0), LOG_BUDGET_MAX);
        assert_eq!(log_budget(RESPONSE_TARGET - 1024 * 1024), 1024 * 1024);
        assert_eq!(log_budget(RESPONSE_TARGET * 2), LOG_BUDGET_MIN);
    }

    #[test]
    fn the_upper_bound_covers_the_real_size() {
        let nasty = entry(1, &"\"\n\u{1}".repeat(1000));
        assert!(upper_bound(&[&nasty]) >= wire_size(&nasty));
    }
}
