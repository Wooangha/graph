//! Right-click menu on the messages the user sent (activity log, its waiting area, timeline), and
//! rewriting a sent message in the composer.

use std::collections::HashMap;

use gpui::{
    Anchor, AnyElement, App, ClickEvent, Context, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    Window, anchored, deferred, div, prelude::*, px, rgb,
};

use crate::runtime::{InboxItem, LogEntry, MessageReceipt, NodeState, Party, ReqId, Request, waiting_inbox};

use super::activity::ChatDraft;
use super::components::ghost;
use super::sidebar::{menu_item, menu_sep, toolbar_menu_panel};
use super::steer_ui::SteerButton;
use super::theme::{ACCENT, AMBER, FAINT, FS_BODY_SM, FS_META, MUTED, RED, alpha};
use super::{GraphEditor, Tab};

/// What a sent message's request is doing, as far as the menu cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MessageState {
    /// No turn has started on it: the text can still change.
    Waiting,
    /// The agent has it, is waiting for others because of it, or will run it again by itself.
    Running,
    /// Answered, failed, stopped or cancelled, or so old that its request is gone.
    Closed,
}

/// The state of `req` at its node: waiting by the backend's rule (`waiting_inbox`, the one
/// `cancel_queued` and `edit_queued` use), so the menu edits what the waiting area shows.
pub(super) fn message_state(
    req: Option<&Request>,
    node: &NodeState,
    requests: &HashMap<ReqId, Request>,
) -> MessageState {
    let Some(req) = req.filter(|r| r.open) else { return MessageState::Closed };
    if waiting_inbox(node, requests).contains(&InboxItem::Request(req.id)) {
        MessageState::Waiting
    } else {
        MessageState::Running
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MessageAction {
    CopySelection,
    /// Into the request the agent works on (steer spec 4).
    Steer,
    Edit,
    Cancel,
    Stop,
    StopAndEdit,
    EditAndResend,
    Resend,
    Copy,
}

impl MessageAction {
    fn label(self) -> &'static str {
        match self {
            Self::CopySelection => "선택 복사",
            Self::Steer => "지금 전하기",
            Self::Edit => "수정",
            Self::Cancel => "대기 취소",
            Self::Stop => "중지",
            Self::StopAndEdit => "중지하고 수정해서 다시 보내기",
            Self::EditAndResend => "수정해서 다시 보내기",
            Self::Resend => "그대로 다시 보내기",
            Self::Copy => "복사",
        }
    }

    fn danger(self) -> bool {
        matches!(self, Self::Cancel | Self::Stop | Self::StopAndEdit)
    }

    fn copies(self) -> bool {
        matches!(self, Self::Copy | Self::CopySelection)
    }
}

/// What the menu offers for a message in `state`; `selection`: some log text is selected;
/// `steer`: `지금 전하기` can take it.
pub(super) fn message_actions(state: MessageState, selection: bool, steer: bool) -> Vec<MessageAction> {
    use MessageAction::*;
    let mut out = if selection { vec![CopySelection] } else { Vec::new() };
    if steer && state == MessageState::Waiting {
        out.push(Steer);
    }
    out.extend(match state {
        MessageState::Waiting => [Edit, Cancel, Copy],
        MessageState::Running => [Stop, StopAndEdit, Copy],
        MessageState::Closed => [EditAndResend, Resend, Copy],
    });
    out
}

/// What was right-clicked.
#[derive(Clone, Debug)]
pub(super) enum MessageTarget {
    Request(ReqId),
    /// A `UserIn` card; its request is looked up when the menu opens.
    Entry(Box<LogEntry>),
}

/// The open menu. What it offers is fixed while it is open, so an item never turns into another
/// one under the pointer; running an item checks the request again.
pub(super) struct MessageMenu {
    request: Option<ReqId>,
    node: u64,
    text: String,
    selected: Option<String>,
    actions: Vec<MessageAction>,
    at: Point<Pixels>,
}

/// The composer holds a message that was sent before instead of a new one.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Rewrite {
    pub(super) request: Option<ReqId>,
    /// Sending changes the waiting request; otherwise it makes a new one.
    pub(super) in_place: bool,
    /// The unsent message that was in the composer. It comes back afterwards.
    pub(super) prior: ChatDraft,
}

/// The request a logged user message made. Older backends don't name it in the entry; its text and
/// time tell.
fn request_of<'a>(e: &LogEntry, requests: &'a std::collections::HashMap<ReqId, Request>) -> Option<&'a Request> {
    match e.req_id {
        Some(rid) => requests.get(&rid),
        None => requests.values().find(|r| r.from == Party::User && e.sent_at(&r.content, r.created_ms)),
    }
}

impl GraphEditor {
    /// A right-click handler that opens the menu of a sent message at the pointer.
    pub(super) fn open_message_menu(
        target: MessageTarget,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |this, e: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let found = {
                let s = this.runtime.lock();
                let req = match &target {
                    MessageTarget::Request(rid) => s.requests.get(rid),
                    MessageTarget::Entry(e) => request_of(e, &s.requests),
                };
                let (node, text) = match (&target, req) {
                    (_, Some(r)) => (r.to, r.content.clone()),
                    (MessageTarget::Entry(e), None) => (this.entry_node(e.seq), e.text.clone()),
                    (MessageTarget::Request(_), None) => return,
                };
                let state = s.nodes.get(&node).map_or(MessageState::Closed, |n| message_state(req, n, &s.requests));
                (req.map(|r| r.id), node, text, state)
            };
            let (request, node, text, state) = found;
            let selected = this.log_views.group.visible_selection(window, cx);
            // The canvas takes the focus, so Esc closes the menu. A selection only shows while its
            // text has the focus and keeps it; Esc then comes through `close_popup_on_escape`.
            if selected.is_none() {
                window.focus(&this.focus, cx);
            }
            this.toolbar_menu = None;
            this.nav_menu = None;
            let steer = request.is_some() && this.steer_view(node, request).button == SteerButton::Ready;
            let actions = message_actions(state, selected.is_some(), steer);
            this.message_menu = Some(MessageMenu { request, node, text, selected, actions, at: e.position });
            cx.notify();
        })
    }

    fn state_of(&self, request: Option<ReqId>) -> MessageState {
        let s = self.runtime.lock();
        let req = request.and_then(|rid| s.requests.get(&rid));
        req.and_then(|r| s.nodes.get(&r.to)).map_or(MessageState::Closed, |n| message_state(req, n, &s.requests))
    }

    pub(super) fn close_popup_on_escape(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A text field keeps Esc itself while composing; a terminal only sees it after this.
        let terminal_composing = self
            .terminals
            .values()
            .chain(self.setup_terminal.as_ref().map(|(_, _, view)| view))
            .any(|view| view.read(cx).is_composing())
            || self.cli_login_composing(cx);
        if escape_closes_popups(&e.keystroke.key, terminal_composing)
            && (self.image_view.take().is_some()
                || self.message_menu.take().is_some()
                || self.act.close_older_menu()
                // A dropdown with the focus (the canvas's own Esc closes it otherwise); the
                // focus goes back where it was.
                || self.close_dropdown(window, cx)
                || self.close_phone_code(cx))
        {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn render_message_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.message_menu.as_ref()?;
        let items: Vec<_> = menu
            .actions
            .iter()
            .enumerate()
            .map(|(i, &action)| {
                menu_item(("message-menu-item", i))
                    .when(action.danger(), |d| d.text_color(rgb(RED)))
                    .child(action.label())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if let Some(menu) = this.message_menu.take() {
                            this.run_message_action(menu, action, window, cx);
                        }
                        cx.notify();
                    }))
            })
            .collect();
        let panel = toolbar_menu_panel("message-context-menu", cx)
            .min_w(px(160.))
            .max_w(px(260.))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.message_menu = None;
                cx.notify();
            }))
            // The log behind would take the press as the start of a new selection.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(items)
            .when(menu.actions.contains(&MessageAction::Stop), |d| {
                d.child(menu_sep()).child(
                    div()
                        .px_2p5()
                        .pb_1()
                        .text_size(px(FS_META))
                        .text_color(rgb(FAINT))
                        .child("중지하면 이 에이전트의 지금 턴 전체와 대기 중인 요청, 하위 에이전트가 모두 멈춰요"),
                )
            });
        let at = anchored().anchor(Anchor::TopLeft).position(menu.at).snap_to_window().child(panel);
        Some(deferred(at).into_any_element())
    }

    fn run_message_action(
        &mut self,
        menu: MessageMenu,
        action: MessageAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let MessageMenu { request, node, text, selected, .. } = menu;
        if !action.copies() && !self.guard_edit(cx) {
            return;
        }
        match action {
            MessageAction::CopySelection => self.copy_text("message-menu".into(), selected.unwrap_or_default(), cx),
            MessageAction::Copy => self.copy_text("message-menu".into(), text, cx),
            MessageAction::Steer => {
                if let Some(rid) = request {
                    self.steer_waiting(node, rid, cx);
                }
            }
            MessageAction::Cancel => {
                if let Some(rid) = request {
                    self.cancel_request(rid, cx);
                }
            }
            // The menu may have been open for a while: a stop now would hit the next request.
            MessageAction::Stop | MessageAction::StopAndEdit if self.state_of(request) != MessageState::Running => {
                self.notice("이 요청은 이미 끝나서 중지하지 않았어요.");
            }
            MessageAction::Stop => self.runtime.stop_node(node),
            MessageAction::StopAndEdit => {
                if self.start_rewrite(node, request, text, false, window, cx) {
                    self.runtime.stop_node(node);
                }
            }
            MessageAction::Edit => {
                self.start_rewrite(node, request, text, true, window, cx);
            }
            MessageAction::EditAndResend => {
                self.start_rewrite(node, request, text, false, window, cx);
            }
            MessageAction::Resend => {
                let sent = self.runtime.user_message(node, text);
                self.report_resent(sent, cx);
            }
        }
    }

    /// `수정` on a waiting message (pending-messages spec 3): the same as the menu's `수정`.
    pub(super) fn edit_waiting(&mut self, node: u64, rid: ReqId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
        let text = self.runtime.lock().requests.get(&rid).map(|r| r.content.clone());
        match (self.state_of(Some(rid)), text) {
            (MessageState::Waiting, Some(text)) => {
                self.start_rewrite(node, Some(rid), text, true, window, cx);
            }
            _ => self.notice(format!("요청 #{rid}은(는) 더 이상 대기 중이 아니라 고칠 수 없어요")),
        }
    }

    /// Whether the composer is changing waiting request `rid` in place (`수정 중`).
    pub(super) fn rewriting(&self, rid: ReqId) -> bool {
        self.rewrite.as_deref().is_some_and(|r| r.in_place && r.request == Some(rid))
    }

    pub(super) fn cancel_request(&mut self, rid: ReqId, cx: &mut Context<Self>) {
        match self.runtime.cancel_queued(rid) {
            Ok(()) => self.notice(format!("요청 #{rid}을(를) 취소했어요.")),
            Err(e) => self.notice_error(e.to_string()),
        }
        cx.notify();
    }

    pub(super) fn report_resent(&mut self, sent: anyhow::Result<MessageReceipt>, cx: &mut Context<Self>) {
        match sent {
            Ok(r) if r.queued => self.notice(format!("다시 보냈어요 · 대기열 · 요청 #{}", r.request_id)),
            Ok(r) => self.notice(format!("다시 보냈어요 · 요청 #{}", r.request_id)),
            Err(e) => self.notice_error(e.to_string()),
        }
        cx.notify();
    }

    /// Puts `text` in `node`'s composer. What was being written there is set aside and comes back
    /// once the message is sent or given up. Returns whether the composer took it.
    fn start_rewrite(
        &mut self,
        node: u64,
        request: Option<ReqId>,
        text: String,
        in_place: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.graph.node(node).is_none() {
            self.notice_error("대상 에이전트가 없어요");
            return false;
        }
        // A group's composer already writes to its leader.
        if self.selected.and_then(|s| self.graph.recipient(s)) != Some(node) {
            self.select(Some(node), cx);
        }
        self.tab = Tab::Activity;
        if self.sending_chat {
            self.notice("메시지를 보내는 중이에요. 잠시 뒤 다시 시도해 주세요.");
            return false;
        }
        if self.rewrite.is_some() {
            self.notice("입력창에 고치던 메시지가 있어요. 먼저 보내거나 취소해 주세요.");
            return false;
        }
        let prior = ChatDraft {
            text: self.chat.read(cx).text().to_string(),
            images: std::mem::take(&mut self.pending_images),
            files: std::mem::take(&mut self.pending_files),
            rewrite: None,
        };
        self.rewrite = Some(Box::new(Rewrite { request, in_place, prior }));
        self.chat.update(cx, |c, cx| c.set_text(text, cx));
        window.focus(&self.chat.focus_handle(cx), cx);
        cx.notify();
        true
    }

    /// Back to the message that was being written before. Pictures added meanwhile stay.
    pub(super) fn end_rewrite(&mut self, cx: &mut Context<Self>) {
        let Some(rewrite) = self.rewrite.take() else { return };
        let ChatDraft { text, images, files, .. } = rewrite.prior;
        let added = std::mem::replace(&mut self.pending_images, images);
        self.pending_images.extend(added);
        let added = std::mem::replace(&mut self.pending_files, files);
        self.pending_files.extend(added);
        self.chat.update(cx, |c, cx| c.set_text(text, cx));
        cx.notify();
    }

    /// The line over the composer's text that says which message is being rewritten.
    pub(super) fn render_rewrite_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rewrite = self.rewrite.as_deref()?;
        let name = rewrite.request.map_or_else(|| "보낸 메시지".to_string(), |rid| format!("요청 #{rid}"));
        let too_late = rewrite.in_place && self.state_of(rewrite.request) != MessageState::Waiting;
        let mut text = if too_late {
            format!("{name}은(는) 더 이상 대기 중이 아니라 고칠 수 없어요")
        } else if rewrite.in_place {
            format!("{name} 수정 중 · 대기 순서는 그대로예요")
        } else {
            format!("{name} 고쳐서 다시 보내기 · 새 요청으로 보내요")
        };
        if !rewrite.prior.text.trim().is_empty() || !rewrite.prior.images.is_empty() {
            text.push_str(" · 쓰던 글은 끝나면 돌아와요");
        }
        let color = if too_late { AMBER } else { ACCENT };
        let button = |id: &'static str, label: &'static str| {
            ghost(id).flex_none().px_1p5().py_0p5().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(label)
        };
        Some(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(alpha(color, 0x16))
                .text_size(px(FS_BODY_SM))
                .text_color(rgb(color))
                .child(div().flex_1().min_w_0().child(text))
                .when(too_late, |d| {
                    d.child(button("rewrite-as-new", "새 메시지로 보내기").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            if let Some(r) = &mut this.rewrite {
                                r.in_place = false;
                            }
                            this.send_chat(cx);
                        },
                    )))
                })
                .child(button("rewrite-cancel", "취소").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if !this.sending_chat {
                        this.end_rewrite(cx);
                    }
                })))
                .into_any_element(),
        )
    }
}

/// Whether a key closes the open popups: Esc, unless a terminal's IME is composing (it is the
/// IME's then).
pub(super) fn escape_closes_popups(key: &str, terminal_composing: bool) -> bool {
    key == "escape" && !terminal_composing
}

#[cfg(test)]
mod tests {
    use super::MessageAction::*;
    use super::*;
    use crate::runtime::{LogKind, RequestStatus};

    fn req(id: ReqId, open: bool) -> Request {
        Request {
            id,
            from: Party::User,
            to: 5,
            content: format!("m{id}"),
            created_ms: 10_000,
            open,
            ..Default::default()
        }
    }

    #[test]
    fn esc_while_a_terminal_composes_is_the_imes() {
        assert!(escape_closes_popups("escape", false));
        assert!(!escape_closes_popups("escape", true), "a terminal (or the CLI login) is composing");
        assert!(!escape_closes_popups("enter", false));
    }

    #[test]
    fn the_menu_offers_what_the_request_still_allows() {
        assert_eq!(message_actions(MessageState::Waiting, false, false), [Edit, Cancel, Copy]);
        assert_eq!(message_actions(MessageState::Running, false, true), [Stop, StopAndEdit, Copy]);
        assert_eq!(message_actions(MessageState::Closed, false, true), [EditAndResend, Resend, Copy]);
        for state in [MessageState::Waiting, MessageState::Running, MessageState::Closed] {
            let with = message_actions(state, true, false);
            assert_eq!(with[0], CopySelection);
            assert_eq!(with[1..], message_actions(state, false, false));
        }
        // `지금 전하기` only on a waiting message, before the rest.
        assert_eq!(message_actions(MessageState::Waiting, false, true), [Steer, Edit, Cancel, Copy]);
    }

    #[test]
    fn a_message_waits_until_a_turn_has_started_on_it() {
        let item = InboxItem::Request;
        let mut node = NodeState::for_test();
        node.inbox = std::collections::VecDeque::from([item(2), item(3), item(5)]);
        node.current = Some(item(1));
        let mut requests: HashMap<ReqId, Request> = (1..=5).map(|id| (id, req(id, true))).collect();
        // Started once (a retry, a restart): it waits in the queue but is no waiting message.
        requests.get_mut(&3).unwrap().started_ms = Some(20_000);
        let state = |id: ReqId, node: &NodeState, requests: &HashMap<ReqId, Request>| {
            message_state(requests.get(&id), node, requests)
        };
        assert_eq!(state(1, &node, &requests), MessageState::Running);
        assert_eq!(state(2, &node, &requests), MessageState::Waiting);
        assert_eq!(state(3, &node, &requests), MessageState::Running);
        // Waiting for the answers of others, out of the queue.
        requests.get_mut(&4).unwrap().pending = 1;
        assert_eq!(state(4, &node, &requests), MessageState::Running);
        // The first of the queue after a restart still waits when no turn has started on it.
        node.current = None;
        node.resumed = true;
        assert_eq!(state(2, &node, &requests), MessageState::Waiting);
        for status in [RequestStatus::Answered, RequestStatus::Error, RequestStatus::Cancelled] {
            requests.insert(5, Request { status, ..req(5, false) });
            assert_eq!(state(5, &node, &requests), MessageState::Closed);
        }
        assert_eq!(message_state(None, &node, &requests), MessageState::Closed);
    }

    #[test]
    fn a_card_finds_its_request_also_without_an_id() {
        let requests = [req(1, true), req(2, true)].into_iter().map(|r| (r.id, r)).collect();
        let mut e = LogEntry { kind: LogKind::UserIn, text: "m2".into(), ms: 10_003, ..Default::default() };
        assert_eq!(request_of(&e, &requests).map(|r| r.id), Some(2));
        e.ms = 90_000;
        assert!(request_of(&e, &requests).is_none()); // the same words, sent another time
        e.req_id = Some(1);
        assert_eq!(request_of(&e, &requests).map(|r| r.id), Some(1));
    }
}
