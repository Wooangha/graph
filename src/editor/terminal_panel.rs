//! Resizable bottom terminal drawer under the canvas. The screen itself is `term_view::TerminalView`,
//! a real shell on a pseudo console.

use std::path::Path;

use gpui::{
    AnyElement, ClickEvent, Context, CursorStyle, Focusable, FontWeight, MouseButton, MouseDownEvent, Window, div,
    prelude::*, px, rgb,
};

use crate::machines::{MachineCfg, parse_ssh_target};
use crate::terminal::{
    EXTERNAL_TERMINAL, SshShell, open_external_ssh_terminal, open_external_terminal, posix_shell_quote,
};

use super::components::{OneLine, copy_button, icon_button};
use super::nav::short_path;
use super::term_view::TerminalView;
use super::theme::{ACCENT, BORDER, CODE_BG, FAINT, MUTED, PANEL, TEXT, alpha};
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
        (viewport_h - TOOLBAR_H - MIN_CANVAS_H).clamp(TERMINAL_MIN_H, TERMINAL_MAX_H)
    } else {
        TERMINAL_MAX_H
    };
    desired.clamp(TERMINAL_MIN_H, max_h).round()
}

/// Builds a `cd '<quoted>'\r` line for an active POSIX SSH shell, or `None` when unsupported.
fn ssh_cd_line(workspace: &str, remote_os: &str) -> Option<String> {
    if remote_os.eq_ignore_ascii_case("windows") || remote_os.eq_ignore_ascii_case("windows_nt") {
        return None;
    }
    if workspace.chars().any(char::is_control) {
        return None;
    }
    let ws = workspace.trim();
    if ws.is_empty() {
        return None;
    }
    Some(format!("cd {}\r", posix_shell_quote(ws)))
}

impl GraphEditor {
    pub(super) fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            let focus = match &self.setup_terminal {
                Some((.., view)) => view.focus_handle(cx),
                None => self.terminal(cx).focus_handle(cx),
            };
            window.focus(&focus, cx);
        } else {
            if matches!(self.drag, Drag::ResizeTerminal { .. }) {
                self.drag = Drag::None;
            }
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// The shell of the computer on screen, whatever the drawer showed: opened, or only focused.
    pub(super) fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setup_terminal = None;
        self.terminal_open = true;
        let focus = self.terminal(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Runs a one-shot interactive SSH command (such as key registration) in the bottom drawer.
    pub(super) fn run_ssh_setup_in_terminal(
        &mut self,
        cfg: MachineCfg,
        remote_cmd: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (target, parsed_port) = parse_ssh_target(&cfg.target);
        let label = if cfg.label.trim().is_empty() { target.clone() } else { cfg.label.clone() };
        let shell = SshShell {
            label,
            target,
            port: cfg.ssh_port.or(parsed_port),
            identity_file: cfg.identity_file.clone(),
            proxy_jump: cfg.proxy_jump.clone(),
            initial_dir: None,
            remote_os: String::new(),
        };
        let view = cx.new(|cx| TerminalView::new_ssh_command(shell, remote_cmd, cx));
        self.show_setup_terminal("SSH 설정", title, view, window, cx);
    }

    /// Shows a one-shot command in the bottom drawer instead of the shell, until it is closed.
    pub(super) fn show_setup_terminal(
        &mut self,
        badge: &'static str,
        title: String,
        view: gpui::Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = view.focus_handle(cx);
        self.setup_terminal = Some((badge, title, view));
        self.terminal_open = true;
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Opens an interactive console in `dir`, reporting failures as a notice.
    pub(super) fn open_external_terminal_at(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if let Err(error) = open_external_terminal(dir) {
            self.notice(format!("{error:#}"));
            cx.notify();
        }
    }

    /// Opens an interactive external SSH console for `shell`, reporting failures as a notice.
    pub(super) fn open_external_ssh_terminal_for(&mut self, shell: &SshShell, cx: &mut Context<Self>) {
        if let Err(error) = open_external_ssh_terminal(shell) {
            self.notice(format!("{error:#}"));
            cx.notify();
        }
    }

    /// "↗": the drawer's shell in a window of its own, where the system has one to show.
    fn external_terminal_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        EXTERNAL_TERMINAL.then(|| {
            icon_button("term-external", "↗", "외부 창").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let term = this.terminal(cx);
                let ssh = term.read(cx).ssh().cloned();
                if let Some(mut ssh) = ssh {
                    if ssh.initial_dir.as_deref().is_none_or(|d| d.trim().is_empty())
                        && !this.graph.workspace.trim().is_empty()
                    {
                        ssh.initial_dir = Some(this.graph.workspace.trim().to_string());
                    }
                    this.open_external_ssh_terminal_for(&ssh, cx);
                } else {
                    let cwd = term.read(cx).cwd().to_path_buf();
                    this.open_external_terminal_at(&cwd, cx);
                }
            }))
        })
    }

    pub(super) fn render_terminal_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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

        let (header, body): (AnyElement, AnyElement) =
            if let Some((badge, setup_title, setup_view)) = self.setup_terminal.clone() {
                let setup_view_copy = setup_view.clone();
                let header = div()
                    .flex_none()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .bg(rgb(PANEL))
                    .child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_sm()
                            .bg(alpha(ACCENT, 0x24))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ACCENT))
                            .child(badge),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .one_line()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(TEXT))
                            .child(setup_title),
                    )
                    .when(self.setup_connect.is_some(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(10.5))
                                .text_color(rgb(MUTED))
                                .child("비밀번호를 입력하고 끝나면 →"),
                        )
                        .child(
                            div()
                                .id("term-setup-connect")
                                .flex_none()
                                .px_2()
                                .py(px(1.))
                                .rounded_sm()
                                .border_1()
                                .border_color(alpha(ACCENT, 0x99))
                                .text_size(px(11.))
                                .text_color(rgb(ACCENT))
                                .cursor_pointer()
                                .hover(|s| s.bg(alpha(ACCENT, 0x18)))
                                .child("연결")
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| this.finish_key_setup(window, cx)),
                                ),
                        )
                    })
                    .child(copy_button("term-setup-copy", copied).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            let text = setup_view_copy.read(cx).copy_text();
                            this.copy_text("terminal-output".into(), text, cx);
                        },
                    )))
                    .child(icon_button("term-setup-close", "×", "닫기").on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.setup_terminal = None;
                            window.focus(&this.focus, cx);
                            cx.notify();
                        },
                    )))
                    .into_any_element();
                (header, setup_view.into_any_element())
            } else {
                let term_entity = self.terminal(cx);
                let view = term_entity.read(cx);
                let cwd = view.cwd().to_path_buf();
                let ssh_info = view.ssh().cloned();
                // A program's own title wins, but not the shell announcing its exe path.
                let title = view.title().filter(|t| !t.trim().is_empty() && !t.to_ascii_lowercase().ends_with(".exe"));
                let label = match view.ssh_label() {
                    Some(machine) => match title {
                        Some(t) => format!("{machine} (ssh) · {t}"),
                        None => format!("{machine} (ssh)"),
                    },
                    None => title.unwrap_or_else(|| short_path(&cwd.display().to_string())),
                };
                let cd_cmd = ssh_info.as_ref().and_then(|ssh| ssh_cd_line(&self.graph.workspace, &ssh.remote_os));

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
                    .child(div().flex_1().min_w_0().ml_2().one_line().text_xs().text_color(rgb(FAINT)).child(label))
                    .when_some(cd_cmd, |d, cmd| {
                        d.child(icon_button("term-ssh-cd", "📁", "cd").on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                let term = this.terminal(cx);
                                term.read(cx).send_text(&cmd);
                                window.focus(&term.focus_handle(cx), cx);
                            },
                        )))
                    })
                    .child(copy_button("term-copy", copied).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let text = this.terminal(cx).read(cx).copy_text();
                        this.copy_text("terminal-output".into(), text, cx);
                    })))
                    .child(icon_button("term-clear", "⌫", "지우기").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.terminal(cx).update(cx, |t, cx| t.clear(cx));
                        },
                    )))
                    .child(icon_button("term-restart", "↻", "새 셸").on_click(cx.listener(
                        |this, _: &ClickEvent, w, cx| {
                            this.terminal(cx).update(cx, |t, cx| t.restart(cx));
                            w.focus(&this.terminal(cx).focus_handle(cx), cx);
                        },
                    )))
                    .children(self.external_terminal_button(cx))
                    .child(icon_button("term-close", "×", "").on_click(
                        cx.listener(|this, _: &ClickEvent, w, cx| this.toggle_terminal(&ToggleTerminal, w, cx)),
                    ))
                    .into_any_element();
                (header, term_entity.into_any_element())
            };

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
            .child(div().flex_1().min_h_0().child(body))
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

    #[test]
    fn ssh_cd_line_quotes_posix_paths_and_skips_windows_or_invalid() {
        assert_eq!(ssh_cd_line("/home/me/O'Brien", "linux").as_deref(), Some("cd '/home/me/O'\\''Brien'\r"));
        assert_eq!(ssh_cd_line("", "linux"), None);
        assert_eq!(ssh_cd_line("/home/me\nrm -rf /", "linux"), None);
        assert_eq!(ssh_cd_line(r"C:\work", "windows"), None);
    }
}
