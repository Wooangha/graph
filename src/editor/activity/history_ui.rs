//! Background history requests, row actions and the history row's context menu.

use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, CursorStyle, HighlightStyle, MouseButton, MouseDownEvent, Pixels,
    Point, StyledText, Window, anchored, deferred, div, prelude::*, px, rgb,
};

use super::history::{
    HistoryKey, OlderAction, OlderRequest, OlderRow, OlderState, PAGE_SIZE, SEEK_TOO_OLD, Seek, history_counts,
    seek_step, sync_with_mirror,
};
use super::{ActivityUi, Anchor, FeedRow, RowId, item_first, item_last_seq};
use crate::editor::components::{OneLine, ghost, tip};
use crate::editor::sidebar::{menu_item, toolbar_menu_panel};
use crate::editor::theme::{BORDER, FAINT, FS_BODY_SM, RED};
use crate::editor::{GraphEditor, Tab, graph_edit_ui};
use crate::runtime::OlderPage;

pub(super) struct OlderMenu {
    key: HistoryKey,
    file: Option<String>,
    at: Point<Pixels>,
}

impl ActivityUi {
    pub(in crate::editor) fn clear_older(&mut self) {
        if let Some(log) = &self.older.log {
            self.limits.remove(&(log.key.1.clone(), log.key.2));
        }
        super::history::let_go(&mut self.older, &mut self.older_mirror);
        self.prepared = None;
        self.older_anchor = None;
        self.older_menu = None;
    }

    pub(in crate::editor) fn close_older_menu(&mut self) -> bool {
        self.older_menu.take().is_some()
    }
}

/// A newly fetched step may extend the turn that contained the anchor's first seq.
pub(super) fn remap_anchor(anchor: Anchor, rows: &[FeedRow]) -> Anchor {
    let RowId::Card(seq) = anchor.id else { return anchor };
    for row in rows {
        if let FeedRow::Card(card) = row
            && item_first(&card.item).seq <= seq
            && seq <= item_last_seq(&card.item)
        {
            return Anchor { id: RowId::Card(item_first(&card.item).seq), ..anchor };
        }
    }
    anchor
}

impl GraphEditor {
    fn load_older(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.act.older.log.as_ref().map(|log| log.key.clone()) else { return };
        let rt = self.runtime.clone();
        let request = {
            // What was cut so far is joined first, so the request starts from the real front.
            let mut s = rt.lock();
            sync_with_mirror(&mut self.act.older, &mut s, &key);
            let request = self.act.older.begin();
            s.keep_trimmed_for(self.act.older.keeping());
            request
        };
        let Some(request) = request else { return };
        self.act.older_mirror = Some(rt.clone());
        let before = request.before;
        let future = cx.background_executor().spawn(async move { rt.fetch_older_log(key.2, before, PAGE_SIZE) });
        cx.spawn_in(window, async move |this, cx| {
            let page = future.await;
            this.update_in(cx, |this, window, cx| {
                let anchor = (this.tab == Tab::Activity).then(|| this.act.list.card_anchor()).flatten();
                if this.take_older_page(&request, page) {
                    // `보기` waiting for this page jumps to its line instead.
                    if this.ge.seek.is_some() {
                        this.seek_graph_edit_line(false, cx);
                    } else {
                        this.act.older_anchor = anchor;
                        this.finish_older_scroll(anchor, window, cx);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Takes in the page `request` brought; returns whether it applied.
    fn take_older_page(&mut self, request: &OlderRequest, page: Result<OlderPage, String>) -> bool {
        let current_key = (self.active_machine.clone(), self.active_graph_id.clone(), request.key.2);
        // Cut entries are joined before the answer is checked against the front (5.3).
        let first = {
            let mut s = self.runtime.lock();
            if self.act.older.log.as_ref().is_some_and(|log| log.key == current_key) {
                let (first, discarded) = sync_with_mirror(&mut self.act.older, &mut s, &current_key);
                if discarded {
                    self.act.limits.remove(&(current_key.1.clone(), current_key.2));
                }
                first
            } else {
                s.nodes.get(&request.key.2).and_then(|st| st.log.first()).map(|e| e.seq)
            }
        };
        let previous = self.act.older.log.as_ref().map_or(0, |log| log.entries.len());
        if !self.act.older.apply(request, &current_key, first, page) {
            return false;
        }
        let next = self.act.older.log.as_ref().map_or(0, |log| log.entries.len());
        // A fetched page is shown immediately, without another 400-entry unfold click.
        let feed_key = (request.key.1.clone(), request.key.2);
        let visible = self.act.limit(&feed_key).saturating_add(next.saturating_sub(previous));
        self.act.limits.insert(feed_key, visible);
        true
    }

    /// `보기` toward the record line of `self.ge.seek`: jumps to it once it is loaded, loads the
    /// next older page while the backend has one, or says why it can't be reached. Stops when
    /// the user went elsewhere meanwhile. `first`: the look right after `보기`.
    pub(in crate::editor) fn seek_graph_edit_line(&mut self, first: bool, cx: &mut Context<Self>) {
        let Some((node, edit)) = self.ge.seek else { return };
        if self.act.focus_edit != Some((node, edit)) || self.selected != Some(node) {
            self.ge.seek = None;
            return;
        }
        let key = (self.active_machine.clone(), self.active_graph_id.clone(), node);
        let edit_ms = self.ge.edits.iter().flatten().find(|e| e.id == edit).map(|e| e.ms);
        let old_backend = self.act.older.old_backends.contains(&self.active_machine);
        let rt = self.runtime.clone();
        let (step, request) = {
            let mut s = rt.lock();
            let (_, discarded) = sync_with_mirror(&mut self.act.older, &mut s, &key);
            if discarded {
                self.act.limits.remove(&(key.1.clone(), key.2));
            }
            let step = match s.nodes.get(&node) {
                None => Seek::GiveUp(SEEK_TOO_OLD),
                Some(st) => {
                    let log = self.act.older.log.as_ref();
                    let older = log.map_or(&[][..], |l| &l.entries[..]);
                    let found = older.iter().chain(&st.log).any(|e| graph_edit_ui::records_edit_line(e, edit));
                    let front_ms = older.first().or(st.log.first()).map(|e| e.ms);
                    let (more, _) = history_counts(log, st.log_file.is_some(), st.dropped_entries, st.omitted_older);
                    let state = match log.map(|l| &l.state) {
                        _ if old_backend => OlderState::OldBackend,
                        Some(state) => state.clone(),
                        None => OlderState::Idle,
                    };
                    seek_step(found, front_ms, edit_ms, &state, more > 0, first)
                }
            };
            let request = if step == Seek::Load { self.act.older.begin() } else { None };
            s.keep_trimmed_for(self.act.older.keeping());
            (step, request)
        };
        match step {
            Seek::Jump => {
                self.ge.seek = None;
                self.act.older_anchor = None;
                self.act.focus_jump = true;
            }
            Seek::Wait => {}
            Seek::GiveUp(why) => {
                self.ge.seek = None;
                self.notice_warn(why);
            }
            Seek::Load => {
                let Some(request) = request else {
                    self.ge.seek = None;
                    self.notice_warn(SEEK_TOO_OLD);
                    return;
                };
                self.act.older_mirror = Some(rt.clone());
                let before = request.before;
                let task = cx.background_executor().spawn(async move { rt.fetch_older_log(node, before, PAGE_SIZE) });
                cx.spawn(async move |this, cx| {
                    let page = task.await;
                    this.update(cx, |this, cx| {
                        this.take_older_page(&request, page);
                        this.seek_graph_edit_line(false, cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn finish_older_scroll(&self, anchor: Option<Anchor>, window: &mut Window, cx: &Context<Self>) {
        let Some(anchor) = anchor.filter(|anchor| anchor.offset < 0.) else { return };
        let Some(key) = self.act.older.log.as_ref().map(|log| log.key.clone()) else { return };
        let epoch = self.act.older.epoch();
        // A frame callback can run before the pending anchor is consumed. Let one layout
        // measure the leading rows before translating the offset on the following frame.
        cx.on_next_frame(window, move |_, window, cx| {
            cx.on_next_frame(window, move |this, _, cx| {
                if this.act.older.epoch() != epoch || this.act.older.log.as_ref().is_none_or(|log| log.key != key) {
                    return;
                }
                if this.tab != Tab::Activity {
                    this.act.older_anchor = None;
                    return;
                }
                if this.act.older_anchor.is_some() {
                    return;
                }
                let anchor = remap_anchor(anchor, &this.act.rows.rows);
                if this.act.list.finish_restore(anchor) {
                    cx.notify();
                }
            });
        });
    }

    pub(super) fn render_older_row(&self, row: &OlderRow, key: &(String, u64), cx: &mut Context<Self>) -> AnyElement {
        let action = row.action;
        let node = key.1;
        let feed_key = key.clone();
        let history_key = (self.active_machine.clone(), key.0.clone(), node);
        let file = row.file.clone();
        let mut tooltip = row.text.clone();
        if let Some(file) = &file {
            tooltip.push_str(&format!("\n전체 로그 파일: {file}"));
        }
        if let Some(log) = self.act.older.log.as_ref()
            && let super::history::OlderState::Failed(error) = &log.state
        {
            tooltip.push_str(&format!("\n{error}"));
        }
        let menu = cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            this.toolbar_menu = None;
            this.nav_menu = None;
            this.message_menu = None;
            window.focus(&this.focus, cx);
            this.act.older_menu = Some(OlderMenu { key: history_key.clone(), file: file.clone(), at: event.position });
            cx.notify();
        });
        let text = div().flex_1().min_w_0().one_line().text_center().child(
            StyledText::new(row.text.clone()).with_highlights(row.failed.then(|| {
                (
                    0.."이전 기록을 불러오지 못했어요".len(),
                    HighlightStyle { color: Some(rgb(RED).into()), ..Default::default() },
                )
            })),
        );
        if row.action == OlderAction::None && row.text != "이전 기록 불러오는 중…" {
            return div()
                .id("log-older")
                .min_w_0()
                .text_size(px(FS_BODY_SM))
                .text_color(rgb(FAINT))
                .child(text)
                .tooltip(tip(tooltip))
                .on_mouse_down(MouseButton::Right, menu)
                .into_any_element();
        }
        ghost("log-older")
            .w_full()
            .min_w_0()
            .justify_center()
            .border_1()
            .border_color(rgb(BORDER))
            .text_size(px(FS_BODY_SM))
            .when(action == OlderAction::None, |d| d.cursor(CursorStyle::Arrow))
            .child(text)
            .tooltip(tip(tooltip))
            .on_mouse_down(MouseButton::Right, menu)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                match action {
                    OlderAction::Expand => {
                        this.act.older_anchor = this.act.list.card_anchor();
                        this.finish_older_scroll(this.act.older_anchor, window, cx);
                        this.act.show_more(&feed_key);
                    }
                    OlderAction::Fetch => this.load_older(window, cx),
                    OlderAction::Export => this.export_log_markdown(node, cx),
                    OlderAction::None => {}
                }
                cx.notify();
            }))
            .into_any_element()
    }

    pub(in crate::editor) fn render_older_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.act.older_menu.as_ref()?;
        let mut panel = toolbar_menu_panel("log-older-menu", cx)
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.act.older_menu = None;
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if let Some(file) = menu.file.clone() {
            panel = panel.child(menu_item("older-copy-path").child("파일 경로 복사").on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.act.older_menu = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(file.clone()));
                    cx.notify();
                },
            )));
        }
        let key = menu.key.clone();
        panel = panel.child(menu_item("older-export").child("Markdown으로 내보내기").on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.act.older_menu = None;
                if this.active_machine == key.0 && this.active_graph_id == key.1 {
                    this.export_log_markdown(key.2, cx);
                }
                cx.notify();
            },
        )));
        Some(
            deferred(anchored().anchor(gpui::Anchor::TopLeft).position(menu.at).snap_to_window().child(panel))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ActivityItem, FeedItem};
    use super::*;
    use crate::runtime::LogEntry;
    use std::rc::Rc;

    #[test]
    fn history_anchor_follows_a_turn_extended_by_older_entries() {
        let rows = vec![FeedRow::Card(FeedItem {
            item: Rc::new(ActivityItem::Turn {
                group_id: 1,
                steps: [5, 10, 12].map(|seq| LogEntry { seq, ..Default::default() }).to_vec(),
                end_note: None,
            }),
            meta: None,
            sender: None,
        })];
        let anchor = Anchor { id: RowId::Card(10), offset: 7.5 };
        assert_eq!(remap_anchor(anchor, &rows), Anchor { id: RowId::Card(5), offset: 7.5 });
    }
}
