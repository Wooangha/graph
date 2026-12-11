//! Answers SSH's own questions (password, key passphrase, one-time code, new host key) in a
//! dialog instead of a hidden console. The `ssh` processes the app starts ask through
//! `SSH_ASKPASS`, which reaches [`crate::machines::AskpassServer`]; each question waits here.

use std::sync::Arc;

use gpui::{AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton, Subscription, Window, div, prelude::*, px, relative, rgb};

use crate::machines::{AskpassKind, AskpassRequest};
use crate::text_input::{Submit, TextInput};

use super::GraphEditor;
use super::components::ghost;
use super::theme::{ACCENT, AMBER, BG, BORDER, BORDER_STRONG, FAINT, MUTED, PANEL, TEXT, alpha};

/// The question on screen.
pub(super) struct AskpassDialog {
    request: Arc<AskpassRequest>,
    input: Entity<TextInput>,
    focus: FocusHandle,
    _sub: Subscription,
}

impl GraphEditor {
    /// Takes the next waiting SSH question, if none is on screen (called every UI tick; the
    /// dialog itself opens at the next render, which has the window for focus).
    pub(super) fn poll_askpass(&mut self) -> bool {
        if self.askpass_dialog.is_some() || self.askpass_next.is_some() {
            return false;
        }
        let Some(req) = self.askpass.as_ref().and_then(|s| s.next_request()) else { return false };
        self.askpass_next = Some(req);
        true
    }

    pub(super) fn open_askpass_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.askpass_next.take() else { return };
        let secret = request.prompt.is_secret;
        let input = cx.new(|cx| {
            let t = TextInput::new(cx, "", if secret { "입력해도 화면에 보이지 않아요" } else { "" });
            if secret { t.masked() } else { t }
        });
        let sub = cx.subscribe_in(&input, window, |this: &mut Self, _, _: &Submit, w, cx| this.answer_askpass(true, w, cx));
        let focus = cx.focus_handle();
        if request.prompt.kind == AskpassKind::HostKeyConfirm {
            window.focus(&focus);
        } else {
            window.focus(&input.focus_handle(cx));
        }
        self.askpass_dialog = Some(AskpassDialog { request, input, focus, _sub: sub });
        cx.notify();
    }

    /// `ok`: send the answer ("yes" for a host key); otherwise tell SSH the user cancelled.
    fn answer_askpass(&mut self, ok: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.askpass_dialog.take() else { return };
        let answer = ok.then(|| match d.request.prompt.kind {
            AskpassKind::HostKeyConfirm => "yes".to_string(),
            _ => d.input.read(cx).text().to_string(),
        });
        d.request.respond(answer);
        window.focus(&self.focus);
        cx.notify();
    }

    fn askpass_key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.answer_askpass(false, window, cx);
            }
            "enter" if self.askpass_dialog.as_ref().is_some_and(|d| d.request.prompt.kind == AskpassKind::HostKeyConfirm) => {
                cx.stop_propagation();
                self.answer_askpass(true, window, cx);
            }
            _ => {}
        }
    }

    pub(super) fn render_askpass_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.askpass_dialog.as_ref()?;
        let p = &d.request.prompt;
        let host_key = p.kind == AskpassKind::HostKeyConfirm;
        let (ok_label, hint) = match p.kind {
            AskpassKind::HostKeyConfirm => (
                "연결 허용",
                "처음 접속하는 서버예요. 아래 지문이 서버 관리자가 알려준 값과 같은지 확인하세요. 허용하면 다음부터는 묻지 않아요.",
            ),
            AskpassKind::Password => ("확인", "서버 계정의 비밀번호예요. 저장하지 않아요."),
            AskpassKind::Passphrase => ("확인", "SSH 키 파일을 잠근 암호예요. 저장하지 않아요."),
            AskpassKind::Otp => ("확인", "인증 앱이나 문자로 받은 일회용 코드를 입력하세요."),
            AskpassKind::Other => ("확인", "SSH가 묻는 값을 입력하세요. 저장하지 않아요."),
        };
        let card = div()
            .id("askpass-card")
            .w(px(480.))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER_STRONG))
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_color(rgb(if host_key { AMBER } else { ACCENT })).child(if host_key { "🔑" } else { "🔒" }))
                    .child(div().text_sm().font_weight(FontWeight::BOLD).text_color(rgb(TEXT)).child(p.title.clone())),
            )
            .child(div().text_xs().line_height(relative(1.45)).text_color(rgb(MUTED)).child(hint))
            .child(
                div()
                    .id("askpass-raw")
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .font_family("Consolas")
                    .text_size(px(11.5))
                    .text_color(rgb(if host_key { TEXT } else { FAINT }))
                    .child(p.raw.clone()),
            )
            .when(!host_key, |el| {
                el.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(BG))
                        .border_1()
                        .border_color(alpha(ACCENT, 0x88))
                        .text_sm()
                        .text_color(rgb(TEXT))
                        .child(d.input.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(ghost("askpass-cancel").text_xs().child("취소").on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.answer_askpass(false, w, cx))))
                    .child(
                        ghost("askpass-ok")
                            .text_xs()
                            .bg(alpha(ACCENT, 0x22))
                            .border_1()
                            .border_color(alpha(ACCENT, 0x99))
                            .text_color(rgb(ACCENT))
                            .child(ok_label)
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.answer_askpass(true, w, cx))),
                    ),
            );
        Some(
            div()
                .id("askpass-backdrop")
                .absolute()
                .size_full()
                .top_0()
                .left_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(alpha(BG, 0xc0))
                .track_focus(&d.focus)
                .on_key_down(cx.listener(Self::askpass_key_down))
                // A stray click outside must not cancel a login; only the buttons and Esc do.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(card)
                .into_any_element(),
        )
    }
}
