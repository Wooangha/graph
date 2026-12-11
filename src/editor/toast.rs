//! Toast stack: up to three messages over the canvas. Info toasts close by themselves after a few
//! seconds; errors stay until dismissed, so a later message never hides an earlier failure.

use std::time::{Duration, Instant};

use gpui::{AnyElement, ClickEvent, Context, MouseButton, div, prelude::*, px, rgb};

use super::GraphEditor;
use super::theme::{BORDER_STRONG, MUTED, RED, SURFACE, TEXT, alpha};

pub const MAX_TOASTS: usize = 3;
pub const INFO_LIFETIME: Duration = Duration::from_secs(5);

/// A button on a toast (for example "되돌리기").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToastAction {
    /// Restores the last deleted node/group (#28).
    UndoDelete,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub message: String,
    pub error: bool,
    pub created: Instant,
    pub action: Option<(String, ToastAction)>,
}

#[derive(Default)]
pub struct ToastStack {
    pub items: Vec<Toast>,
    next_id: u64,
}

/// Messages that report a failure or a refusal stay on screen until dismissed.
pub fn looks_like_error(msg: &str) -> bool {
    const MARKERS: [&str; 10] =
        ["실패", "못했어요", "못해요", "오류", "에러", "끊김", "취소했어요", "비어 있어요", "없어요", "수 없"];
    MARKERS.iter().any(|m| msg.contains(m))
}

impl ToastStack {
    pub fn push(&mut self, message: impl Into<String>, error: bool, now: Instant) {
        self.push_with(message, error, None, now);
    }

    /// Adds a toast; the same message again refreshes the old one instead of piling up.
    /// Past `MAX_TOASTS` the oldest info toast goes first (an error only when all are errors).
    pub fn push_with(
        &mut self,
        message: impl Into<String>,
        error: bool,
        action: Option<(String, ToastAction)>,
        now: Instant,
    ) {
        let message = message.into();
        if let Some(existing) = self.items.iter_mut().find(|t| t.message == message && t.error == error) {
            existing.created = now;
            existing.action = action;
            return;
        }
        self.next_id += 1;
        self.items.push(Toast { id: self.next_id, message, error, created: now, action });
        while self.items.len() > MAX_TOASTS {
            let victim = self.items.iter().position(|t| !t.error).unwrap_or(0);
            self.items.remove(victim);
        }
    }

    /// Drops info toasts past their lifetime. True when something went away.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.items.len();
        self.items.retain(|t| t.error || now.duration_since(t.created) < INFO_LIFETIME);
        self.items.len() != before
    }

    pub fn dismiss(&mut self, id: u64) {
        self.items.retain(|t| t.id != id);
    }

    /// Drops the toasts that carry `action` (it no longer applies).
    pub fn clear_action(&mut self, action: &ToastAction) {
        self.items.retain(|t| t.action.as_ref().map(|(_, a)| a) != Some(action));
    }
}

impl GraphEditor {
    /// The toast column, top-left over the canvas. The row is bounded on both sides so a long
    /// message wraps inside its card instead of pushing the close button away.
    pub(super) fn render_toasts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.toasts.items.is_empty() {
            return None;
        }
        let cards = self.toasts.items.iter().map(|t| {
            let id = t.id;
            let color = if t.error { RED } else { BORDER_STRONG };
            let action = t.action.clone();
            div()
                .max_w(px(560.))
                .min_w_0()
                .flex()
                .items_start()
                .gap_3()
                .px_3p5()
                .py_2()
                .rounded_lg()
                .bg(rgb(SURFACE))
                .border_1()
                .border_color(if t.error { alpha(RED, 0xaa) } else { rgb(color) })
                .shadow_md()
                .text_sm()
                .text_color(rgb(TEXT))
                .child(div().flex_1().min_w_0().overflow_hidden().child(t.message.clone()))
                .when_some(action, |d, (label, action)| {
                    d.child(
                        div()
                            .id(("toast-action", id))
                            .flex_none()
                            .cursor_pointer()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(super::theme::ACCENT))
                            .hover(|s| s.text_color(rgb(super::theme::ACCENT_SOFT)))
                            .child(label)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.run_toast_action(id, &action, cx);
                            })),
                    )
                })
                .child(
                    div()
                        .id(("toast-x", id))
                        .flex_none()
                        .cursor_pointer()
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(TEXT)))
                        .child("×")
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toasts.dismiss(id);
                            cx.notify();
                        })),
                )
                .into_any_element()
        });
        Some(
            div()
                .absolute()
                .top_3()
                .left_3()
                .right_3()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .children(cards)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_expires_but_errors_stay() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push("저장 실패: 디스크", true, t0);
        s.push("붙여넣었어요", false, t0);
        assert!(!s.expire(t0 + Duration::from_secs(4)));
        assert_eq!(s.items.len(), 2);
        assert!(s.expire(t0 + Duration::from_secs(6)));
        assert_eq!(s.items.len(), 1);
        assert!(s.items[0].error);
    }

    #[test]
    fn keeps_at_most_three_dropping_info_before_errors() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push("오류 A", true, t0);
        s.push("정보 1", false, t0);
        s.push("오류 B", true, t0);
        s.push("정보 2", false, t0);
        let msgs: Vec<_> = s.items.iter().map(|t| t.message.as_str()).collect();
        assert_eq!(msgs, vec!["오류 A", "오류 B", "정보 2"]);
        s.push("오류 C", true, t0);
        s.push("오류 D", true, t0);
        assert_eq!(s.items.len(), 3);
        assert!(s.items.iter().all(|t| t.error));
        assert_eq!(s.items[0].message, "오류 B"); // all errors: the oldest goes
    }

    #[test]
    fn same_message_refreshes_and_dismiss_removes() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push("복사했어요", false, t0);
        s.push("복사했어요", false, t0 + Duration::from_secs(4));
        assert_eq!(s.items.len(), 1);
        assert!(!s.expire(t0 + Duration::from_secs(8)));
        let id = s.items[0].id;
        s.dismiss(id);
        assert!(s.items.is_empty());
    }

    #[test]
    fn classifies_failures_as_errors() {
        assert!(looks_like_error("저장 실패: x"));
        assert!(looks_like_error("그래프를 불러오지 못했어요: x"));
        assert!(!looks_like_error("저장했어요: a.json"));
        assert!(!looks_like_error("에이전트가 새 에이전트를 만들었어요"));
    }

    #[test]
    fn clearing_an_action_removes_its_toasts() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push_with("노드를 삭제했어요", false, Some(("되돌리기".into(), ToastAction::UndoDelete)), t0);
        s.push("다른 알림", false, t0);
        s.clear_action(&ToastAction::UndoDelete);
        assert_eq!(s.items.len(), 1);
    }
}
