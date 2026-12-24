//! Toast stack: up to three messages over the canvas. Info and warning toasts close by
//! themselves after a few seconds; errors stay until dismissed, so a later message never
//! hides an earlier failure.

use std::time::{Duration, Instant};

use gpui::{AnyElement, ClickEvent, Context, FontWeight, MouseButton, div, prelude::*, px, relative, rgb};

use super::GraphEditor;
use super::components::dot;
use super::pinch::{TargetKind, pinch_target};
use super::theme::{
    ACCENT, ACCENT_SOFT, AMBER, BORDER, BORDER_STRONG, CODE_BG, FAINT, MONO, MUTED, RED, SURFACE, TEXT, alpha,
};

pub const MAX_TOASTS: usize = 3;
pub const INFO_LIFETIME: Duration = Duration::from_secs(5);
pub const WARN_LIFETIME: Duration = Duration::from_secs(8);

/// Explicit toast severity. Keyword guessing (`looks_like_error`) is only used as a fallback
/// for legacy `notice(msg)` callers that do not pass a severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warn,
    Error,
}

impl Severity {
    pub fn lifetime(self) -> Option<Duration> {
        match self {
            Self::Info => Some(INFO_LIFETIME),
            Self::Warn => Some(WARN_LIFETIME),
            Self::Error => None,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_error(self) -> bool {
        matches!(self, Self::Error)
    }
}

/// Identifies a graph across backends for toast navigation and usage actions.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GraphRef {
    pub backend_key: String,
    pub graph_id: String,
}

/// Identifies a node across backends and graphs for toast navigation and retry actions.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Constructed by upcoming O4/V2/R3 callers and unit tests.
pub struct NodeRef {
    pub backend_key: String,
    pub graph_id: String,
    pub node_id: u64,
}

/// A button on a toast (for example "열기", "다시 시도", "되돌리기", "복사").
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Variants are consumed by upcoming O4/V2/R3/O2 callers.
pub enum ToastAction {
    /// [끊기] of a phone, on the card with this number.
    DisconnectPhone(u64, String),
    /// Switches to the node's backend/graph if needed and selects the node.
    Open(NodeRef),
    /// Opens the inbox on the card of this agent's question (docs/ask-user-spec.md 4.8).
    OpenQuestion(NodeRef),
    /// Switches to the node's backend/graph if needed and retries its last failed request.
    Retry(NodeRef),
    /// Switches to the graph's backend if needed and opens its budget settings.
    OpenBudget(GraphRef),
    /// Switches to the graph's backend if needed and resets its recorded usage.
    ResetUsage(GraphRef),
    /// Undoes this history entry (only while it is the next undo).
    Undo(u64),
    /// Copies the payload text to the clipboard.
    Copy(String),
    /// Opens the health card at a CLI, on the backend with this key.
    OpenHealth(crate::model::Runtime, String),
    /// Opens a web page in the browser.
    OpenUrl(String),
    /// Opens an address after the remote-machine warning was accepted.
    OpenUrlConfirmed(String),
    /// Undoes an agent's graph edit (by its number) through the backend that has it.
    UndoGraphEdit(GraphRef, u64),
    /// Opens the activity of the agent that made a graph edit at its record line.
    ShowGraphEdit(NodeRef, u64),
    /// The app update card's `업데이트`: downloads the new version (the card shows how far).
    StartUpdate,
    /// The app update card's `다시 시작`: switches to the downloaded version.
    RestartToUpdate,
    /// Opens the app update card in the settings.
    OpenUpdateCard,
}

/// Input specification for pushing a toast onto [`ToastStack`].
#[derive(Clone, Debug)]
#[allow(dead_code)] // Builder methods are used by upcoming O4/V2/R3 callers.
pub struct ToastSpec {
    pub key: Option<String>,
    pub severity: Severity,
    pub message: String,
    pub details: Option<String>,
    pub actions: Vec<(String, ToastAction)>,
    /// Stays until closed, whatever its severity (an `Info` one too).
    pub sticky: bool,
}

#[allow(dead_code)]
impl ToastSpec {
    pub fn new(severity: Severity, message: impl Into<String>) -> Self {
        Self { key: None, severity, message: message.into(), details: None, actions: Vec::new(), sticky: false }
    }

    /// Keeps the toast until it is closed (or replaced by one with the same key).
    pub fn sticky(mut self) -> Self {
        self.sticky = true;
        self
    }

    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.key = (!key.trim().is_empty()).then_some(key);
        self
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        let details = details.into();
        self.details = (!details.trim().is_empty()).then_some(details);
        self
    }

    pub fn with_action(mut self, label: impl Into<String>, action: ToastAction) -> Self {
        self.actions.push((label.into(), action));
        self
    }
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub key: Option<String>,
    pub severity: Severity,
    pub message: String,
    pub details: Option<String>,
    pub details_open: bool,
    pub created: Instant,
    pub actions: Vec<(String, ToastAction)>,
    pub sticky: bool,
}

impl Toast {
    /// How long it stays by itself; `None` until closed.
    fn lifetime(&self) -> Option<Duration> {
        if self.sticky { None } else { self.severity.lifetime() }
    }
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

/// Fallback classification used only when a caller does not specify [`Severity`].
pub fn fallback_severity(msg: &str) -> Severity {
    if looks_like_error(msg) { Severity::Error } else { Severity::Info }
}

impl ToastStack {
    pub fn push(&mut self, message: impl Into<String>, severity: Severity, now: Instant) {
        self.push_spec(ToastSpec::new(severity, message), now);
    }

    pub fn push_with(
        &mut self,
        message: impl Into<String>,
        severity: Severity,
        action: Option<(String, ToastAction)>,
        now: Instant,
    ) {
        let mut spec = ToastSpec::new(severity, message);
        spec.actions.extend(action);
        self.push_spec(spec, now);
    }

    /// Adds a toast, refreshing in place when an existing toast shares the same `key` (or when
    /// both are unkeyed with identical message and severity). Past `MAX_TOASTS`, oldest `Info`
    /// is evicted first, then oldest `Warn`, then oldest `Error`.
    pub fn push_spec(&mut self, spec: ToastSpec, now: Instant) {
        let existing = if let Some(ref key) = spec.key {
            self.items.iter_mut().find(|t| t.key.as_deref() == Some(key.as_str()))
        } else {
            self.items.iter_mut().find(|t| t.key.is_none() && t.message == spec.message && t.severity == spec.severity)
        };
        if let Some(existing) = existing {
            existing.severity = spec.severity;
            existing.message = spec.message;
            if spec.details.is_none() {
                existing.details_open = false;
            }
            existing.details = spec.details;
            existing.actions = spec.actions;
            existing.sticky = spec.sticky;
            existing.created = now;
            return;
        }
        self.next_id += 1;
        self.items.push(Toast {
            id: self.next_id,
            key: spec.key,
            severity: spec.severity,
            message: spec.message,
            details: spec.details,
            details_open: false,
            created: now,
            actions: spec.actions,
            sticky: spec.sticky,
        });
        while self.items.len() > MAX_TOASTS {
            // A sticky one waits for its close button: the ones that would go by themselves first.
            let passing = |s: Severity| move |t: &Toast| t.severity == s && !t.sticky;
            let victim = self
                .items
                .iter()
                .position(passing(Severity::Info))
                .or_else(|| self.items.iter().position(passing(Severity::Warn)))
                .unwrap_or(0);
            self.items.remove(victim);
        }
    }

    /// Drops non-sticky toasts past their lifetime. True when something went away.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.items.len();
        self.items.retain(|t| t.lifetime().is_none_or(|ttl| now.duration_since(t.created) < ttl));
        self.items.len() != before
    }

    pub fn dismiss(&mut self, id: u64) {
        self.items.retain(|t| t.id != id);
    }

    /// Silently removes alerts with this exact key when their condition no longer applies.
    pub fn clear_key(&mut self, key: &str) {
        self.items.retain(|t| t.key.as_deref() != Some(key));
    }

    pub fn toggle_details(&mut self, id: u64) {
        if let Some(toast) = self.items.iter_mut().find(|t| t.id == id) {
            toast.details_open = !toast.details_open;
        }
    }

    /// Drops "되돌리기" buttons for every history entry but `top`, the next one to undo.
    pub fn retain_undo(&mut self, top: Option<u64>) {
        let stale = |a: &(String, ToastAction)| matches!(a.1, ToastAction::Undo(id) if Some(id) != top);
        self.items.retain(|t| !t.actions.iter().any(stale));
    }
}

impl GraphEditor {
    /// The toast column, top-left over the canvas. The row is bounded on both sides so a long
    /// message wraps inside its card instead of pushing the close button away.
    pub(super) fn render_toasts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.toasts.items.is_empty() {
            return None;
        }
        let (editor, targets) = (cx.entity().downgrade(), self.pinch_targets.clone());
        let cards = self.toasts.items.iter().map(|t| {
            let id = t.id;
            let border = match t.severity {
                Severity::Error => alpha(RED, 0xaa),
                Severity::Warn => alpha(AMBER, 0xaa),
                Severity::Info => rgb(BORDER_STRONG),
            };
            let badge_dot = match t.severity {
                Severity::Error => Some(RED),
                Severity::Warn => Some(AMBER),
                Severity::Info => None,
            };
            let actions = t.actions.clone();
            let has_details = t.details.is_some();
            let details_open = t.details_open;
            let details_body = details_open.then(|| t.details.clone()).flatten();

            let header = div()
                .w_full()
                .min_w_0()
                .flex()
                .items_start()
                .gap_2p5()
                .when_some(badge_dot, |d, color| d.child(div().pt(px(6.)).child(dot(color, 7.))))
                .child(div().flex_1().min_w_0().overflow_hidden().child(t.message.clone()))
                .when(has_details, |d| {
                    d.child(
                        div()
                            .id(("toast-details-toggle", id))
                            .flex_none()
                            .cursor_pointer()
                            .text_xs()
                            .pt(px(2.))
                            .text_color(rgb(MUTED))
                            .hover(|s| s.text_color(rgb(TEXT)))
                            .child(if details_open { "접기" } else { "자세히" })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.toasts.toggle_details(id);
                                cx.notify();
                            })),
                    )
                })
                .children(actions.into_iter().enumerate().map(|(i, (label, action))| {
                    div()
                        .id(gpui::SharedString::from(format!("toast-action-{id}-{i}")))
                        .flex_none()
                        .cursor_pointer()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ACCENT))
                        .hover(|s| s.text_color(rgb(ACCENT_SOFT)))
                        .child(label)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.run_toast_action(id, &action, cx);
                        }))
                }))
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
                );

            div()
                .max_w(px(560.))
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .px_3p5()
                .py_2()
                .rounded_lg()
                .bg(rgb(SURFACE))
                .border_1()
                .border_color(border)
                .shadow_md()
                .text_sm()
                .text_color(rgb(TEXT))
                .child(header)
                .when_some(details_body, |d, raw| {
                    let copy_raw = raw.clone();
                    d.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .relative()
                            // Reading long details must not move the canvas behind, nor a pinch zoom it.
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(pinch_target(TargetKind::Swallow, editor.clone(), targets.clone()))
                            .child(
                                div()
                                    .id(("toast-details-body", id))
                                    .w_full()
                                    .max_h(px(160.))
                                    .overflow_y_scroll()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(rgb(CODE_BG))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .font_family(MONO)
                                    .text_xs()
                                    .line_height(relative(1.4))
                                    .text_color(rgb(MUTED))
                                    .child(raw),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    div()
                                        .id(("toast-details-copy", id))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(FAINT))
                                        .hover(|s| s.text_color(rgb(TEXT)))
                                        .child("오류 원문 복사")
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.copy_text(format!("toast-details-{id}"), copy_raw.clone(), cx);
                                        })),
                                ),
                            ),
                    )
                })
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
    fn info_and_warn_expire_but_errors_stay() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push("저장 실패: 디스크", Severity::Error, t0);
        s.push("예산 80% 도달", Severity::Warn, t0);
        s.push("붙여넣었어요", Severity::Info, t0);
        assert!(!s.expire(t0 + Duration::from_secs(4)));
        assert_eq!(s.items.len(), 3);
        // After 6 s: Info expires, Warn and Error stay.
        assert!(s.expire(t0 + Duration::from_secs(6)));
        assert_eq!(s.items.len(), 2);
        assert_eq!(s.items[0].severity, Severity::Error);
        assert_eq!(s.items[1].severity, Severity::Warn);
        // After 9 s: Warn expires too, Error stays.
        assert!(s.expire(t0 + Duration::from_secs(9)));
        assert_eq!(s.items.len(), 1);
        assert!(s.items[0].severity.is_error());
    }

    #[test]
    fn keeps_at_most_three_dropping_info_then_warn_before_errors() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push("오류 A", Severity::Error, t0);
        s.push("정보 1", Severity::Info, t0);
        s.push("경고 1", Severity::Warn, t0);
        s.push("오류 B", Severity::Error, t0);
        let msgs: Vec<_> = s.items.iter().map(|t| t.message.as_str()).collect();
        assert_eq!(msgs, vec!["오류 A", "경고 1", "오류 B"]);
        s.push("오류 C", Severity::Error, t0);
        let msgs: Vec<_> = s.items.iter().map(|t| t.message.as_str()).collect();
        assert_eq!(msgs, vec!["오류 A", "오류 B", "오류 C"]);
        s.push("오류 D", Severity::Error, t0);
        assert_eq!(s.items.len(), 3);
        assert!(s.items.iter().all(|t| t.severity.is_error()));
        assert_eq!(s.items[0].message, "오류 B"); // all errors: the oldest goes
    }

    #[test]
    fn same_message_refreshes_and_dismiss_removes() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push("복사했어요", Severity::Info, t0);
        s.push("복사했어요", Severity::Info, t0 + Duration::from_secs(4));
        assert_eq!(s.items.len(), 1);
        assert!(!s.expire(t0 + Duration::from_secs(8)));
        let id = s.items[0].id;
        s.dismiss(id);
        assert!(s.items.is_empty());
    }

    #[test]
    fn keyed_toast_dedupes_updating_message_severity_details_and_timestamp() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push_spec(ToastSpec::new(Severity::Warn, "예산 80% 도달").with_key("budget:g1"), t0);
        let first_id = s.items[0].id;
        s.push_spec(
            ToastSpec::new(Severity::Error, "예산 100% 초과")
                .with_key("budget:g1")
                .with_details("cost=5.02 / limit=5.00"),
            t0 + Duration::from_secs(7),
        );
        assert_eq!(s.items.len(), 1);
        assert_eq!(s.items[0].id, first_id);
        assert_eq!(s.items[0].severity, Severity::Error);
        assert_eq!(s.items[0].message, "예산 100% 초과");
        assert_eq!(s.items[0].details.as_deref(), Some("cost=5.02 / limit=5.00"));
        assert!(!s.items[0].details_open);
        s.toggle_details(first_id);
        assert!(s.items[0].details_open);
        // Upgraded to Error, so it no longer expires.
        assert!(!s.expire(t0 + Duration::from_secs(30)));
    }

    /// docs/app-update-spec.md 2.4: "준비됨" is an `Info` toast that stays until closed, and the
    /// same key turns the new-version toast into it.
    #[test]
    fn a_sticky_info_toast_stays_until_closed() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push_spec(ToastSpec::new(Severity::Info, "새 버전").with_key("update"), t0);
        s.push_spec(ToastSpec::new(Severity::Info, "준비됐어요").with_key("update").sticky(), t0);
        assert_eq!(s.items.len(), 1);
        assert!(!s.expire(t0 + Duration::from_secs(600)));
        // Three more: the sticky one is not the first to go.
        for m in ["a", "b", "c"] {
            s.push(m, Severity::Info, t0);
        }
        assert!(s.items.iter().any(|t| t.message == "준비됐어요"));
        // Replaced by a passing one with the same key: it goes by itself again.
        s.push_spec(ToastSpec::new(Severity::Info, "업데이트했어요").with_key("update"), t0);
        assert!(s.expire(t0 + Duration::from_secs(6)));
        assert!(s.items.iter().all(|t| t.key.as_deref() != Some("update")));
    }

    #[test]
    fn fallback_severity_classifies_failures_as_errors() {
        assert_eq!(fallback_severity("저장 실패: x"), Severity::Error);
        assert_eq!(fallback_severity("그래프를 불러오지 못했어요: x"), Severity::Error);
        assert_eq!(fallback_severity("저장했어요: a.json"), Severity::Info);
        assert_eq!(fallback_severity("에이전트가 새 에이전트를 만들었어요"), Severity::Info);
    }

    #[test]
    fn undo_buttons_stay_only_for_the_next_undo() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push_with("a 삭제", Severity::Info, Some(("되돌리기".into(), ToastAction::Undo(1))), t0);
        s.push_with("b 삭제", Severity::Info, Some(("되돌리기".into(), ToastAction::Undo(2))), t0);
        s.push("다른 알림", Severity::Info, t0);
        s.retain_undo(Some(2));
        assert_eq!(s.items.len(), 2);
        s.retain_undo(None);
        assert_eq!(s.items.len(), 1);
    }

    #[test]
    fn clearing_a_key_removes_only_that_alert_and_can_be_repeated() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        s.push_spec(ToastSpec::new(Severity::Error, "spent").with_key("budget:local:g1"), t0);
        s.push_spec(ToastSpec::new(Severity::Warn, "remote warning").with_key("budget:remote:g1"), t0);
        s.push("budget:local:g1", Severity::Info, t0);
        let preserved_ids: Vec<_> = s.items[1..].iter().map(|toast| toast.id).collect();

        s.clear_key("budget:local:g1");
        s.clear_key("budget:local:g1");
        s.clear_key("budget:remote");

        assert_eq!(s.items.iter().map(|toast| toast.id).collect::<Vec<_>>(), preserved_ids);
        assert_eq!(s.items[0].key.as_deref(), Some("budget:remote:g1"));
        assert_eq!(s.items[1].key, None);
    }
}
