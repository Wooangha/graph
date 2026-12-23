//! Scroll state of the virtualized activity feed. `gpui::list` only lays out the rows on screen
//! and remembers the height of the others; this keeps it in step with a feed that is rebuilt every
//! frame: which rows are new, which changed height, and what the reader was looking at.

use gpui::{ListAlignment, ListOffset, ListState, px};

/// How far past the viewport rows are measured. It must stay larger than `FOLLOW_TOLERANCE`:
/// unmeasured rows count as 0 px, so this margin is what tells "more below" from "at the end".
const OVERDRAW: f32 = 600.0;

/// How far from the bottom (in px) the log still counts as "at the bottom".
const FOLLOW_TOLERANCE: f32 = 32.0;

/// What a feed row is, stable while its content grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowId {
    Older,
    Empty,
    /// A card, by the seq of its first entry.
    Card(u64),
    Draft,
    Retry(u64),
    /// The waiting area at the end of a node's log (pending-messages spec 3): the line above it,
    /// the line for other agents, and each message of the user by its request.
    WaitHead,
    WaitOthers,
    WaitMine(u64),
}

/// The waiting area's band of row numbers: the top bit, then the kind, clear of cards
/// (`node << 40 | seq` at most) and of the rows at `u64::MAX`.
const WAIT_BAND: u64 = 1 << 63;

impl RowId {
    /// A row of the waiting area at the end of a node's log.
    pub fn is_waiting(self) -> bool {
        matches!(self, RowId::WaitHead | RowId::WaitOthers | RowId::WaitMine(_))
    }

    /// The same identity as one number.
    pub fn num(self) -> u64 {
        match self {
            RowId::Card(seq) => seq,
            RowId::Draft => u64::MAX,
            RowId::Retry(_) => u64::MAX - 1,
            RowId::Older => u64::MAX - 2,
            RowId::Empty => u64::MAX - 4,
            RowId::WaitHead => WAIT_BAND | 1 << 56,
            RowId::WaitOthers => WAIT_BAND | 2 << 56,
            RowId::WaitMine(req) => WAIT_BAND | 3 << 56 | (req & ((1 << 56) - 1)),
        }
    }
}

/// A row plus what its height depends on: when `sig` changes, the row is measured again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowKey {
    pub id: RowId,
    pub sig: (u64, u8),
}

impl RowKey {
    /// `figures`: how the row's drawings are shown (`MarkdownTextCache::figures_sig`).
    pub fn with_figures(self, figures: u64) -> Self {
        Self { sig: (self.sig.0 ^ figures, self.sig.1), ..self }
    }
}

/// The row at the top of the viewport and how far (px) it is scrolled past.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub id: RowId,
    pub offset: f32,
}

pub struct FeedList {
    pub state: ListState,
    rows: Vec<RowKey>,
}

impl FeedList {
    pub fn new() -> Self {
        Self { state: ListState::new(0, ListAlignment::Top, px(OVERDRAW)), rows: Vec::new() }
    }

    /// Whether the last drawn frame showed the end of the feed.
    pub fn near_bottom(&self) -> bool {
        let count = self.rows.len();
        let view = self.state.viewport_bounds();
        // Nothing drawn yet, or already sent to the end.
        if view.size.height <= px(0.) || self.state.logical_scroll_top().item_ix >= count {
            return true;
        }
        self.state
            .bounds_for_item(count - 1)
            .is_some_and(|last| f32::from(last.bottom() - view.bottom()) <= FOLLOW_TOLERANCE)
    }

    /// What the reader is looking at; None at the very end.
    pub fn anchor(&self) -> Option<Anchor> {
        let top = self.state.logical_scroll_top();
        self.rows.get(top.item_ix).map(|r| Anchor { id: r.id, offset: f32::from(top.offset_in_item) })
    }

    /// A history action anchors the first visible card, even when the older-history row is above it.
    pub fn card_anchor(&self) -> Option<Anchor> {
        let top = self.state.logical_scroll_top();
        let (ix, row) =
            self.rows.iter().enumerate().skip(top.item_ix).find(|(_, row)| matches!(row.id, RowId::Card(_)))?;
        let offset = if ix == top.item_ix {
            f32::from(top.offset_in_item)
        } else {
            self.state
                .bounds_for_item(ix)
                .map_or(0., |bounds| f32::from(self.state.viewport_bounds().top() - bounds.top()))
        };
        Some(Anchor { id: row.id, offset })
    }

    /// Takes over this frame's rows. Only the rows that differ are measured again, and the row at
    /// the top of the viewport stays where it was. `same_log` is false when another log is shown.
    pub fn sync(&mut self, rows: Vec<RowKey>, same_log: bool) {
        if !same_log {
            self.state.reset(rows.len());
            self.rows = rows;
            return;
        }
        if self.rows == rows {
            return;
        }
        let anchor = self.anchor();
        let prefix = self.rows.iter().zip(&rows).take_while(|(a, b)| a == b).count();
        let rest = self.rows.len().min(rows.len()) - prefix;
        let suffix = self.rows.iter().rev().zip(rows.iter().rev()).take(rest).take_while(|(a, b)| a == b).count();
        self.state.splice(prefix..self.rows.len() - suffix, rows.len() - suffix - prefix);
        self.rows = rows;
        if let Some(anchor) = anchor {
            self.restore(anchor);
        }
    }

    /// Scrolls back to `anchor`, or to the card that took its place (folded into another card,
    /// filtered out, trimmed).
    pub fn restore(&self, anchor: Anchor) {
        let exact = self.rows.iter().position(|r| r.id == anchor.id);
        if let Some(item_ix) = exact {
            // A negative list offset leaves an unpainted band in GPUI 0.2.2. History actions
            // finish the upward adjustment after layout has measured the preceding new rows.
            self.state.scroll_to(ListOffset { item_ix, offset_in_item: px(anchor.offset.max(0.)) });
            return;
        }
        if let RowId::Card(seq) = anchor.id
            && let Some(item_ix) = self.rows.iter().position(|r| matches!(r.id, RowId::Card(s) if s >= seq))
        {
            self.scroll_to_row(item_ix);
        }
    }

    /// Before a drawing in `row` gets lower by `by`, above what the reader looks at: that stays where
    /// it is, or comes down as far as the row goes. The next `sync` has to have the row measured.
    pub fn shorten(&self, row: u64, by: f32) {
        if let Some(anchor) = self.anchor().filter(|anchor| anchor.id.num() == row) {
            self.restore(Anchor { offset: (anchor.offset - by).max(0.), ..anchor });
        }
    }

    /// Completes an anchor below the viewport after the leading overdraw has been measured.
    /// A reader who scrolled in the meantime keeps their new position.
    pub fn finish_restore(&self, anchor: Anchor) -> bool {
        if anchor.offset >= 0. || self.anchor() != Some(Anchor { id: anchor.id, offset: 0. }) {
            return false;
        }
        self.state.scroll_by(px(anchor.offset));
        true
    }

    /// Puts row `ix` at the top of the viewport (as far as the rows below it allow).
    pub fn scroll_to_row(&self, ix: usize) {
        self.state.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.) });
    }

    pub fn scroll_to_bottom(&self) {
        self.scroll_to_row(self.rows.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cards(seqs: &[u64]) -> Vec<RowKey> {
        seqs.iter().map(|s| RowKey { id: RowId::Card(*s), sig: (*s, 0) }).collect()
    }

    fn at(list: &FeedList) -> (usize, f32) {
        let top = list.state.logical_scroll_top();
        (top.item_ix, f32::from(top.offset_in_item))
    }

    #[test]
    fn waiting_rows_have_numbers_no_other_row_has() {
        // The last seq of a node numbered up to 2^23 in the team feed.
        let team_card = (((1 << 23) - 1) << 40) | ((1 << 40) - 1);
        let others =
            [RowId::Card(0), RowId::Card(team_card), RowId::Draft, RowId::Retry(3), RowId::Older, RowId::Empty];
        let waiting = [RowId::WaitHead, RowId::WaitOthers, RowId::WaitMine(1), RowId::WaitMine(2)];
        let mut nums: Vec<u64> = others.iter().chain(&waiting).map(|r| r.num()).collect();
        nums.sort_unstable();
        nums.dedup();
        assert_eq!(nums.len(), others.len() + waiting.len());
        assert!(waiting.iter().all(|r| r.num() > team_card && r.num() < u64::MAX - 4));
        // The rows at the top of the range are no waiting rows, though their top bit is set too.
        assert!(waiting.iter().all(|r| r.is_waiting()) && !others.iter().any(|r| r.is_waiting()));
    }

    /// C6: opening a chart's source has its own row measured again, whatever kind of row it is, and
    /// no other row with the same chart.
    #[test]
    fn a_charts_source_changes_the_sig_of_its_row_only() {
        use crate::editor::figure::Sources;

        let chart = "```chart\n{}\n```";
        let rows = [RowId::Card(1), RowId::Card(2), RowId::Draft, RowId::WaitMine(1), RowId::WaitMine(2)];
        let keys = |sources: &Sources| -> Vec<RowKey> {
            rows.iter().map(|id| RowKey { id: *id, sig: (7, 1) }.with_figures(sources.sig(id.num()))).collect()
        };
        let mut sources = Sources::default();
        let drawn = keys(&sources);
        assert!(drawn.iter().all(|key| key.sig == (7, 1)));
        for (i, id) in rows.iter().enumerate() {
            let key = format!("row{i}-block-0");
            sources.toggle(&key, id.num(), chart);
            let changed: Vec<bool> = keys(&sources).iter().zip(&drawn).map(|(a, b)| a != b).collect();
            assert_eq!(changed, (0..rows.len()).map(|j| j == i).collect::<Vec<_>>(), "{id:?}");
            sources.toggle(&key, id.num(), chart);
            assert_eq!(keys(&sources), drawn);
        }
        // Two of one card, as an answer's chart and its closing text's: each counts.
        sources.toggle("msg-1-block-0", 1, chart);
        let one = keys(&sources);
        sources.toggle("msg-9-block-0", 1, chart);
        assert!(keys(&sources)[0] != one[0] && keys(&sources)[0] != drawn[0]);
    }

    #[test]
    fn a_card_below_the_viewport_never_sets_a_negative_list_offset() {
        let mut list = FeedList::new();
        list.sync(cards(&[1, 10, 20]), false);
        list.restore(Anchor { id: RowId::Card(10), offset: -36.5 });
        assert_eq!(at(&list), (1, 0.));
        list.restore(Anchor { id: RowId::Card(10), offset: 7.5 });
        assert!(!list.finish_restore(Anchor { id: RowId::Card(10), offset: -36.5 }));
        assert_eq!(at(&list), (1, 7.5), "do not undo a reader's subsequent scroll");
        assert!(!list.finish_restore(Anchor { id: RowId::Card(1), offset: -36.5 }));
    }

    #[test]
    fn history_anchor_ignores_the_top_control_and_preserves_fractional_offsets() {
        let mut list = FeedList::new();
        let mut rows = vec![RowKey { id: RowId::Older, sig: (0, 0) }];
        rows.extend(cards(&[10, 20]));
        list.sync(rows, false);
        assert_eq!(list.card_anchor(), Some(Anchor { id: RowId::Card(10), offset: 0. }));
        list.restore(Anchor { id: RowId::Card(10), offset: 7.5 });
        let anchor = list.card_anchor().unwrap();
        list.sync(cards(&[1, 5, 10, 20]), true);
        list.restore(anchor);
        assert_eq!(at(&list), (2, 7.5));
    }

    #[test]
    fn the_row_being_read_stays_put_while_rows_change_around_it() {
        let mut l = FeedList::new();
        l.sync(cards(&[10, 20, 30, 40]), false);
        l.restore(Anchor { id: RowId::Card(30), offset: 12. });
        assert_eq!(at(&l), (2, 12.));

        // Older entries appear above and a new one below.
        l.sync(cards(&[1, 5, 10, 20, 30, 40, 50]), true);
        assert_eq!((at(&l), l.state.item_count()), ((4, 12.), 7));

        // The row itself grows (a running turn got another step): still at the same spot.
        let mut rows = cards(&[1, 5, 10, 20, 30, 40, 50]);
        rows[4].sig = (35, 1);
        l.sync(rows, true);
        assert_eq!(at(&l), (4, 12.));

        // Every height changes ("expand all").
        let mut rows = cards(&[1, 5, 10, 20, 30, 40, 50]);
        rows.iter_mut().for_each(|r| r.sig.1 = 7);
        l.sync(rows, true);
        assert_eq!(at(&l), (4, 12.));
    }

    #[test]
    fn a_folded_drawing_leaves_what_is_under_it_in_place() {
        let mut l = FeedList::new();
        l.sync(cards(&[10, 20, 30]), false);
        for (offset, row, by, left) in [
            (2400., 20, 1500., 900.),
            // Its top is as far as it goes.
            (300., 20, 1500., 0.),
            // The drawing is in a row below the first one seen: nothing above that moves.
            (300., 30, 1500., 300.),
        ] {
            l.restore(Anchor { id: RowId::Card(20), offset });
            l.shorten(row, by);
            assert_eq!(at(&l), (1, left), "{offset} {row}");
        }
        // At the very end the list stays there.
        l.scroll_to_bottom();
        l.shorten(30, 100.);
        assert_eq!(at(&l), (3, 0.));
    }

    #[test]
    fn a_vanished_row_falls_back_to_the_next_card() {
        let mut l = FeedList::new();
        l.sync(cards(&[10, 20, 30, 40]), false);
        l.restore(Anchor { id: RowId::Card(20), offset: 50. });
        l.sync(cards(&[10, 40]), true);
        assert_eq!(at(&l), (1, 0.));
    }

    #[test]
    fn the_end_stays_the_end_and_another_log_starts_over() {
        let mut l = FeedList::new();
        l.sync(cards(&[1, 2, 3]), false);
        l.scroll_to_bottom();
        assert!(l.near_bottom() && l.anchor().is_none());
        l.sync(cards(&[1, 2, 3, 4, 5]), true);
        assert_eq!(at(&l), (5, 0.));
        l.sync(cards(&[7, 8]), false);
        assert_eq!((at(&l), l.state.item_count()), ((0, 0.), 2));
        l.sync(Vec::new(), true);
        assert!(l.near_bottom(), "an empty feed counts as at the end");
    }
}
