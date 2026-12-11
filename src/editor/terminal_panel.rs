//! Resizable bottom terminal drawer under the canvas. The screen itself is `term_view::TerminalView`,
//! a real shell on a pseudo console.

use std::path::Path;

use gpui::{
    ClickEvent, Context, CursorStyle, Focusable, FontWeight, MouseButton, MouseDownEvent, Window, div,
    prelude::*, px, rgb,
};

use crate::terminal::open_external_terminal;

use super::components::{copy_button, icon_button};
use super::nav::short_path;
use super::theme::{ACCENT, BORDER, CODE_BG, FAINT, MUTED, PANEL, TEXT};
use super::{Drag, GraphEditor, ToggleTerminal};

pub(super) const TERMINAL_DEFAULT_H: f32 = 260.0;
const TERMINAL_MIN_H: f32 = 130.0;
const TERMINAL_MAX_H: f32 = 640.0;
/// Canvas height kept visible above the drawer.
const MIN_CANVAS_H: f32 = 180.0;
/// Approximate single-row toolbar height above the body.
const TOOLBAR_H: f32 = 48.0;

/// Clamps the drawer height to its range while leaving `MIN_CANVAS_H` for the canvas.
/// On very short windows the minimum height wins.
pub(super) fn clamp_terminal_height(desired: f32, viewport_h: f32) -> f32 {
    let max_h = if viewport_h > 0.0 {
        (viewport_h - TOOLBAR_H - MIN_CANVAS_H).min(TERMINAL_MAX_H).max(TERMINAL_MIN_H)
    } else {
        TERMINAL_MAX_H
    };
    desired.clamp(TERMINAL_MIN_H, max_h).round()
}

impl GraphEditor {
    pub(super) fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            window.focus(&self.terminal(cx).focus_handle(cx));
        } else {
            if matches!(self.drag, Drag::ResizeTerminal { .. }) {
                self.drag = Drag::None;
            }
            window.focus(&self.focus);
        }
        cx.notify();
    }

    /// Opens an interactive console in `dir`, reporting failures as a notice.
    pub(super) fn open_external_terminal_at(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if let Err(error) = open_external_terminal(dir) {
            self.notice(format!("{error:#}"));
            cx.notify();
        }
    }

    pub(super) fn render_terminal_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self.terminal(cx).read(cx);
        let cwd = view.cwd().to_path_buf();
        // A program's own title wins, but not the shell announcing its exe path.
        let title = view.title().filter(|t| !t.trim().is_empty() && !t.to_ascii_lowercase().ends_with(".exe"));
        let label = match view.ssh_label() {
            Some(machine) => match title {
                Some(t) => format!("{machine} (ssh) · {t}"),
                None => format!("{machine} (ssh)"),
            },
            None => title.unwrap_or_else(|| short_path(&cwd.display().to_string())),
        };
        let copied = self.copied_key.as_deref() == Some("terminal-output");

        let resizing = matches!(self.drag, Drag::ResizeTerminal { .. });
        let handle = div()
            .id("terminal-resize")
            .flex_none()
            .w_full()
            .h(px(6.))
            .flex()
            .flex_col()
            .justify_center()
            .cursor(CursorStyle::ResizeUpDown)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if e.click_count >= 2 {
                        this.terminal_height = TERMINAL_DEFAULT_H;
                        this.drag = Drag::None;
                    } else {
                        this.drag = Drag::ResizeTerminal { start_y: e.position.y, start_h: this.terminal_height };
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w_full()
                    .h(px(if resizing { 2. } else { 1. }))
                    .bg(if resizing { rgb(ACCENT) } else { rgb(BORDER) })
                    .hover(|s| s.h(px(2.)).bg(rgb(ACCENT))),
            );

        let header = div()
            .flex_none()
            .h(px(30.))
            .flex()
            .items_center()
            .gap_1()
            .px_3()
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child("터미널"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .ml_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(rgb(FAINT))
                    .child(label),
            )
            .child(copy_button("term-copy", copied).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let text = this.terminal(cx).read(cx).copy_text();
                this.copy_text("terminal-output".into(), text, cx);
            })))
            .child(icon_button("term-clear", "⌫", "지우기").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.terminal(cx).update(cx, |t, cx| t.clear(cx));
            })))
            .child(icon_button("term-restart", "↻", "새 셸").on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                this.terminal(cx).update(cx, |t, cx| t.restart(cx));
                w.focus(&this.terminal(cx).focus_handle(cx));
            })))
            .child(icon_button("term-external", "↗", "외부 창").on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    let cwd = this.terminal(cx).read(cx).cwd().to_path_buf();
                    this.open_external_terminal_at(&cwd, cx);
                },
            )))
            .child(icon_button("term-close", "×", "").on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                this.toggle_terminal(&ToggleTerminal, w, cx)
            })));

        div()
            .flex_none()
            .w_full()
            .h(px(self.terminal_height))
            .flex()
            .flex_col()
            .bg(rgb(CODE_BG))
            .text_color(rgb(MUTED))
            .child(handle)
            .child(header)
            .child(div().flex_1().min_h_0().child(self.terminal(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_terminal_height_while_preserving_canvas_space() {
        assert_eq!(clamp_terminal_height(230.0, 920.0), 230.0);
        assert_eq!(clamp_terminal_height(900.0, 1200.0), TERMINAL_MAX_H);
        assert_eq!(clamp_terminal_height(50.0, 920.0), TERMINAL_MIN_H);
        // 600 - 48 toolbar - 180 canvas leaves 372 for the drawer.
        assert_eq!(clamp_terminal_height(450.0, 600.0), 372.0);
        // Too short for both: the drawer keeps its minimum.
        assert_eq!(clamp_terminal_height(300.0, 300.0), TERMINAL_MIN_H);
        assert_eq!(clamp_terminal_height(300.0, 0.0), 300.0);
    }
}
