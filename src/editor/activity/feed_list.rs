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
    Dropped,
    More,
    Empty,
    /// A card, by the seq of its first entry.
    Card(u64),
    Draft,
    Retry(u64),
}

impl RowId {
    /// The same identity as one number.
    pub fn num(self) -> u64 {
        match self {
            RowId::Card(seq) => seq,
            RowId::Draft => u64::MAX,
            RowId::Retry(_) => u64::MAX - 1,
            RowId::Dropped => u64::MAX - 2,
            RowId::More => u64::MAX - 3,
            RowId::Empty => u64::MAX - 4,
        }
    }
}

/// A row plus what its height depends on: when `sig` changes, the row is measured again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowKey {
    pub id: RowId,
    pub sig: (u64, u8),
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
            self.state.scroll_to(ListOffset { item_ix, offset_in_item: px(anchor.offset) });
            return;
        }
        if let RowId::Card(seq) = anchor.id
            && let Some(item_ix) = self.rows.iter().position(|r| matches!(r.id, RowId::Card(s) if s >= seq))
        {
            self.scroll_to_row(item_ix);
        }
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
