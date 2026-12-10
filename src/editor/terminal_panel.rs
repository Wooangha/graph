//! Resizable bottom terminal drawer under the canvas, backed by `crate::terminal`.

use std::path::Path;

use gpui::{
    ClickEvent, Context, CursorStyle, Focusable, FontWeight, MouseButton, MouseDownEvent, Window, div,
    prelude::*, px, rgb,
};

use crate::terminal::{TermLine, TermLineKind, open_external_terminal};
use crate::text_input::TextStyleSpan;

use super::components::{copy_button, dot, ghost, icon_button};
use super::nav::short_path;
use super::theme::{ACCENT, BORDER, CODE_BG, FAINT, MUTED, PANEL, RAISED, RED, TEXT, alpha};
use super::{Drag, GraphEditor, TermHistoryNext, TermHistoryPrev, ToggleTerminal};

pub(super) const TERMINAL_DEFAULT_H: f32 = 230.0;
const TERMINAL_MIN_H: f32 = 130.0;
const TERMINAL_MAX_H: f32 = 480.0;
/// Canvas height kept visible above the drawer.
const MIN_CANVAS_H: f32 = 180.0;
/// Approximate single-row toolbar height above the body.
const TOOLBAR_H: f32 = 48.0;
/// Lines shown in the drawer; the runner itself keeps more.
const OUTPUT_MAX_LINES: usize = 1_000;
const COMMAND_PREFIX: &str = "PS> ";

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

/// Joins terminal lines into one selectable buffer with a colour span per line.
fn build_output(lines: &[TermLine]) -> (String, Vec<TextStyleSpan>) {
    let mut text = String::new();
    let mut spans = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        let start = text.len();
        if line.kind == TermLineKind::Command {
            text.push_str(COMMAND_PREFIX);
        }
        text.push_str(&line.text);
        let (color, bold) = match line.kind {
            TermLineKind::Command => (ACCENT, true),
            TermLineKind::Stdout => (TEXT, false),
            TermLineKind::Stderr => (RED, false),
            TermLineKind::System => (FAINT, false),
        };
        spans.push(TextStyleSpan {
            range: start..text.len(),
            bold,
            color: Some(rgb(color).into()),
            ..Default::default()
        });
    }
    (text, spans)
}

impl GraphEditor {
    pub(super) fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            window.focus(&self.terminal_input.focus_handle(cx));
        } else {
            if matches!(self.drag, Drag::ResizeTerminal { .. }) {
                self.drag = Drag::None;
            }
            window.focus(&self.focus);
        }
        cx.notify();
    }

    pub(super) fn run_terminal_command(&mut self, cx: &mut Context<Self>) {
        let command = self.terminal_input.read(cx).text().trim().to_string();
        if command.is_empty() {
            return;
        }
        match self.terminal.run_command(&command) {
            Ok(()) => {
                self.terminal_input.update(cx, |input, cx| input.set_text("", cx));
                self.terminal_history_cursor = None;
            }
            Err(error) => self.notice(error),
        }
        cx.notify();
    }

    fn terminal_history(&mut self, prev: bool, cx: &mut Context<Self>) {
        let mut cursor = self.terminal_history_cursor;
        let text = if prev {
            self.terminal.history_prev(&mut cursor)
        } else {
            self.terminal.history_next(&mut cursor)
        };
        self.terminal_history_cursor = cursor;
        if let Some(text) = text {
            self.terminal_input.update(cx, |input, cx| input.set_text(text, cx));
        }
    }

    /// Opens an interactive console in `dir`, reporting failures as a notice.
    pub(super) fn open_external_terminal_at(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if let Err(error) = open_external_terminal(dir) {
            self.notice(format!("{error:#}"));
            cx.notify();
        }
    }

    /// Refreshes the cached output view only when the runner changed, so drag
    /// selection survives ordinary repaints.
    fn sync_terminal_output(&mut self, cx: &mut Context<Self>) {
        let version = self.terminal.version();
        if version == self.terminal_view_version {
            return;
        }
        self.terminal_view_version = version;
        let (_, _, lines) = self.terminal.snapshot(OUTPUT_MAX_LINES);
        let (text, spans) = build_output(&lines);
        self.terminal_output_empty = text.is_empty();
        self.terminal_output.update(cx, |view, cx| view.set_read_only_styled(text, spans, cx));
        self.terminal_scroll.scroll_to_bottom();
    }

    pub(super) fn render_terminal_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        self.sync_terminal_output(cx);
        let cwd = self.terminal.cwd();
        let running = self.terminal.is_running();
        let cwd_text = short_path(&cwd.display().to_string());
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
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child(">_ 터미널"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(rgb(FAINT))
                    .child(cwd_text),
            )
            .when(running, |d| {
                d.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(rgb(ACCENT))
                        .child(dot(ACCENT, 6.))
                        .child("실행 중"),
                )
                .child(
                    icon_button("term-stop", "■", "중지")
                        .text_color(rgb(RED))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.terminal.stop();
                            cx.notify();
                        })),
                )
            })
            .child(copy_button("term-copy", copied).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let text = build_output(&this.terminal.snapshot(usize::MAX).2).0;
                this.copy_text("terminal-output".into(), text, cx);
            })))
            .child(icon_button("term-clear", "⌫", "지우기").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.terminal.clear();
                cx.notify();
            })))
            .child(icon_button("term-external", "↗", "외부 창").on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    let cwd = this.terminal.cwd();
                    this.open_external_terminal_at(&cwd, cx);
                },
            )))
            .child(icon_button("term-close", "×", "").on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                this.toggle_terminal(&ToggleTerminal, w, cx)
            })));

        let output = div()
            .id("terminal-output")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.terminal_scroll)
            .px_3()
            .py_2()
            .bg(rgb(CODE_BG))
            .font_family("Consolas")
            .text_size(px(12.5))
            .text_color(rgb(TEXT))
            .when(self.terminal_output_empty, |d| {
                d.child(
                    div()
                        .font_family("Malgun Gothic")
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child("명령을 입력하고 Enter를 누르세요. 대화형 프로그램은 ↗ 외부 창에서 실행하세요."),
                )
            })
            .when(!self.terminal_output_empty, |d| d.child(self.terminal_output.clone()));

        let history_button = |id: &'static str, label: &'static str| {
            ghost(id).flex_none().px_1p5().py_0p5().text_xs().child(label)
        };
        let input_bar = div()
            .key_context("TerminalInput")
            .on_action(cx.listener(|this, _: &TermHistoryPrev, _, cx| this.terminal_history(true, cx)))
            .on_action(cx.listener(|this, _: &TermHistoryNext, _, cx| this.terminal_history(false, cx)))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex_none()
                    .font_family("Consolas")
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ACCENT))
                    .child("PS >"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(CODE_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .font_family("Consolas")
                    .text_sm()
                    .child(self.terminal_input.clone()),
            )
            .child(history_button("term-hist-prev", "↑").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.terminal_history(true, cx)
            })))
            .child(history_button("term-hist-next", "↓").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.terminal_history(false, cx)
            })))
            .child(
                ghost("term-run")
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .border_1()
                    .border_color(alpha(ACCENT, 0x66))
                    .text_color(rgb(ACCENT))
                    .when(running, |d| d.text_color(rgb(MUTED)).border_color(rgb(BORDER)))
                    .hover(|s| s.bg(rgb(RAISED)))
                    .child("실행")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.run_terminal_command(cx))),
            );

        div()
            .flex_none()
            .w_full()
            .h(px(self.terminal_height))
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .text_color(rgb(MUTED))
            .child(handle)
            .child(header)
            .child(output)
            .child(input_bar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: TermLineKind, text: &str) -> TermLine {
        TermLine { seq: 0, kind, text: text.into() }
    }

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

    #[test]
    fn output_buffer_styles_each_line_by_kind() {
        let lines = [
            line(TermLineKind::Command, "dir"),
            line(TermLineKind::Stdout, "한글 출력"),
            line(TermLineKind::Stderr, "err"),
            line(TermLineKind::System, "종료 코드 1"),
        ];
        let (text, spans) = build_output(&lines);
        assert_eq!(text, "PS> dir\n한글 출력\nerr\n종료 코드 1");
        assert_eq!(spans.len(), 4);
        assert_eq!(&text[spans[0].range.clone()], "PS> dir");
        assert!(spans[0].bold);
        assert_eq!(spans[0].color, Some(rgb(ACCENT).into()));
        assert_eq!(&text[spans[1].range.clone()], "한글 출력");
        assert_eq!(&text[spans[2].range.clone()], "err");
        assert_eq!(spans[2].color, Some(rgb(RED).into()));
        assert_eq!(spans[3].color, Some(rgb(FAINT).into()));
        assert_eq!(build_output(&[]), (String::new(), Vec::new()));
    }
}
