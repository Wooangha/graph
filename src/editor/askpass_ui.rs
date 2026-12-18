//! Answers SSH's own questions (password, key passphrase, one-time code, new host key) in a
//! dialog instead of a hidden console. The `ssh` processes the app starts ask through
//! `SSH_ASKPASS`, which reaches [`crate::machines::AskpassServer`]; each question waits here.

use std::sync::Arc;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton,
    Subscription, Window, div, prelude::*, px, relative, rgb,
};

use crate::machines::{AskpassKind, AskpassRequest};
use crate::text_input::{Submit, TextInput};

use super::GraphEditor;
use super::components::ghost;
use super::theme::{ACCENT, AMBER, BG, BORDER, BORDER_STRONG, FAINT, MONO, MUTED, PANEL, TEXT, alpha};

/// The question on screen.
pub(super) struct AskpassDialog {
    request: Arc<AskpassRequest>,
    input: Entity<TextInput>,
    focus: FocusHandle,
    /// A secret typed so far is shown in clear ("보기").
    revealed: bool,
    _sub: Subscription,
}

impl GraphEditor {
    /// Takes the next waiting SSH question, if none is on screen (called every UI tick; the
    /// dialog itself opens at the next render, which has the window for focus). Questions whose
    /// `ssh` already gave up (timed out, cancelled) are skipped.
    pub(super) fn poll_askpass(&mut self) -> bool {
        if self.askpass_dialog.is_some() || self.askpass_next.is_some() {
            return false;
        }
        let Some(server) = self.askpass.clone() else { return false };
        while let Some(req) = server.next_request() {
            if req.is_expired() {
                continue;
            }
            // A machine that had to ask is not retried on its own later (it would ask again).
            if let Some(label) = req.prompt.machine.clone() {
                for m in self.machines.iter_mut().filter(|m| m.label() == label) {
                    m.reconnect.interactive_auth = true;
                }
            }
            self.askpass_next = Some(req);
            return true;
        }
        false
    }

    /// The question on screen expired (its `ssh` timed out or was cancelled): close it.
    pub(super) fn drop_expired_askpass(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.askpass_dialog.as_ref().is_some_and(|d| d.request.is_expired()) {
            self.askpass_dialog = None;
            self.notice("SSH 입력 요청이 시간이 지나 취소됐어요. 다시 연결하면 다시 물어봐요.");
            self.restore_focus_after_askpass(window, cx);
        }
    }

    /// Focus goes back to whatever the question interrupted: an open dialog, or the window.
    fn restore_focus_after_askpass(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.machine_dialog_focus(cx) {
            window.focus(&f, cx);
        } else if let Some(p) = &self.remote_folder_picker {
            window.focus(&p.focus, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn toggle_askpass_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.askpass_dialog.as_mut() else { return };
        d.revealed = !d.revealed;
        let masked = !d.revealed;
        d.input.update(cx, |t, cx| t.set_masked(masked, cx));
    }

    pub(super) fn open_askpass_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.askpass_next.take() else { return };
        let secret = request.prompt.is_secret;
        let input = cx.new(|cx| {
            let t = TextInput::new(cx, "", if secret { "입력해도 화면에 보이지 않아요" } else { "" });
            if secret { t.masked() } else { t }
        });
        let sub =
            cx.subscribe_in(&input, window, |this: &mut Self, _, _: &Submit, w, cx| this.answer_askpass(true, w, cx));
        let focus = cx.focus_handle();
        if request.prompt.kind == AskpassKind::HostKeyConfirm {
            window.focus(&focus, cx);
        } else {
            window.focus(&input.focus_handle(cx), cx);
        }
        self.askpass_dialog = Some(AskpassDialog { request, input, focus, revealed: false, _sub: sub });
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
        self.restore_focus_after_askpass(window, cx);
    }

    fn askpass_key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.answer_askpass(false, window, cx);
            }
            "enter"
                if self
                    .askpass_dialog
                    .as_ref()
                    .is_some_and(|d| d.request.prompt.kind == AskpassKind::HostKeyConfirm) =>
            {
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
            .max_w_full()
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
                    .child(div().text_color(rgb(if host_key { AMBER } else { ACCENT })).child(if host_key {
                        "🔑"
                    } else {
                        "🔒"
                    }))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(p.title.clone()),
                    )
                    .children(p.machine.clone().map(|m| {
                        div()
                            .flex_none()
                            .px_1p5()
                            .rounded_sm()
                            .bg(alpha(ACCENT, 0x22))
                            .text_xs()
                            .text_color(rgb(ACCENT))
                            .child(m)
                    })),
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
                    .font_family(MONO)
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
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_sm()
                        .text_color(rgb(TEXT))
                        .child(div().flex_1().min_w_0().child(d.input.clone()))
                        .when(p.is_secret, |row| {
                            row.child(
                                ghost("askpass-reveal")
                                    .flex_none()
                                    .px_1p5()
                                    .py_0p5()
                                    .text_xs()
                                    .child(if d.revealed { "숨기기" } else { "보기" })
                                    .on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_askpass_reveal(cx)),
                                    ),
                            )
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        ghost("askpass-cancel")
                            .text_xs()
                            .child("취소")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.answer_askpass(false, w, cx))),
                    )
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
                // The wheel must not move the canvas behind.
                .occlude()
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
