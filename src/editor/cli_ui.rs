//! One CLI's row in the health card: its state, the one next step (install, then login), the quiet
//! update button and how the running job is doing. The backend installs and updates; signing in
//! needs the user, so it runs in the built-in terminal on that machine.

use gpui::{AnyElement, ClickEvent, Context, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, rgb};

use crate::machines::MachineId;
use crate::model::Runtime;
use crate::runtime::cli_jobs::{CliJob, JobKind, JobState};
use crate::runtime::guard_notes::{Tone, guard_card_line};
use crate::runtime::health::{
    Busy, CliLock, LoginState, RuntimeHealth, docs_url, login_args, login_command, program, use_cli,
};
use crate::terminal::posix_shell_quote;

use super::GraphEditor;
use super::components::{chip, dot, ghost, tip};
use super::health_ui::{status_label, unavailable_hint};
use super::term_view::TerminalView;
use super::theme::{ACCENT, AMBER, CODE_BG, FAINT, GREEN, MONO, MUTED, RED, TEXT, alpha};

/// What the row offers as its one button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NextStep {
    Install,
    Login,
    /// The login state is unknown: offered quietly.
    MaybeLogin,
}

/// A CLI login in the built-in terminal.
pub(super) struct CliLogin {
    machine: MachineId,
    runtime: Runtime,
    view: gpui::WeakEntity<TerminalView>,
    /// On this PC: no update starts under it.
    _lock: Option<CliLock>,
}

/// `focused`: the row was opened because of a problem, so a login is offered even if the CLI says
/// that it is signed in (the server may refuse its token).
fn next_step(h: &RuntimeHealth, actions: &[String], focused: bool) -> Option<NextStep> {
    if h.job.as_ref().is_some_and(CliJob::active) {
        return None;
    }
    match (h.status.as_str(), h.login) {
        ("unavailable", _) if h.needs_install() => actions.iter().any(|a| a == "install").then_some(NextStep::Install),
        ("available", LoginState::Needed) => Some(NextStep::Login),
        ("available", LoginState::Unknown) => Some(NextStep::MaybeLogin),
        ("available", LoginState::Ready) if focused => Some(NextStep::MaybeLogin),
        _ => None,
    }
}

fn can_update(h: &RuntimeHealth, actions: &[String]) -> bool {
    h.status == "available" && !h.job.as_ref().is_some_and(CliJob::active) && actions.iter().any(|a| a == "update")
}

pub(super) fn login_label(h: &RuntimeHealth) -> Option<(&'static str, u32)> {
    (h.status == "available").then_some(match h.login {
        LoginState::Ready => ("로그인됨", FAINT),
        LoginState::Needed => ("로그인 필요", AMBER),
        LoginState::Unknown => ("로그인 확인 못 함", FAINT),
    })
}

/// The line under a row about its running or last job.
pub(super) fn job_line(job: &CliJob) -> Option<(String, u32)> {
    let what = job.kind.label();
    let to = job.to.as_deref().unwrap_or("?");
    Some(match job.state {
        JobState::Waiting if job.waiting_for.is_empty() => (format!("{what} 준비 중…"), MUTED),
        JobState::Waiting => {
            let agents = job.waiting_for.join(", ");
            (format!("실행 중인 에이전트가 끝나면 {what}해요. 새 작업은 그때까지 기다려요 · 실행 중: {agents}"), MUTED)
        }
        JobState::Running => (format!("{what} 중… 끝날 때까지 이 CLI의 새 작업은 기다려요"), MUTED),
        JobState::Done => match &job.from {
            Some(from) if from != to => (format!("{what}했어요 · {from} → {to}"), GREEN),
            // There was no version to compare with.
            None if job.kind == JobKind::Update => (format!("업데이트가 끝났어요 · 지금 버전 {to}"), GREEN),
            _ => (format!("{what}했어요 · {to}"), GREEN),
        },
        JobState::Unchanged if job.kind == JobKind::Install => (format!("이미 설치되어 있어요 · {to}"), MUTED),
        JobState::Unchanged => (format!("바뀐 버전이 없어요 · {to}"), MUTED),
        JobState::Failed => (format!("{what} 실패: {}", job.error.as_deref().unwrap_or("알 수 없는 오류")), RED),
        JobState::Interrupted => (job.error.clone().unwrap_or_else(|| format!("{what}가 중단됐어요")), AMBER),
        JobState::Unknown => return None,
    })
}

/// The command that signs in on a machine reached over SSH. It goes through the login shell: a CLI
/// installed with npm needs the PATH that a plain SSH command doesn't have.
fn ssh_login_command(runtime: Runtime, path: &str, windows: bool) -> String {
    let args = login_args(runtime, true).join(" ");
    if windows {
        return format!("cmd /d /c \"{path}\" {args}");
    }
    let run = format!("exec {} {args}", posix_shell_quote(path));
    format!("exec \"${{SHELL:-/bin/sh}}\" -lic {}", posix_shell_quote(&run))
}

/// The row's main button.
fn step_button(id: SharedString, label: &'static str) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .px_2p5()
        .py_0p5()
        .rounded_md()
        .border_1()
        .border_color(alpha(ACCENT, 0x99))
        .bg(alpha(ACCENT, 0x18))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(ACCENT))
        .cursor_pointer()
        .hover(|s| s.bg(alpha(ACCENT, 0x30)))
        .child(label)
}

/// A button that stays in the background.
fn quiet_button(id: SharedString, label: &'static str) -> Stateful<gpui::Div> {
    ghost(id).flex_none().text_xs().px_1p5().py_0p5().child(label)
}

/// A command or its output: fixed-width and scrollable, so a long one doesn't push the card apart.
fn command_box(id: SharedString, text: String) -> impl IntoElement {
    div()
        .id(id)
        .max_h(px(160.))
        .overflow_y_scroll()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(CODE_BG))
        .font_family(MONO)
        .text_xs()
        .text_color(rgb(MUTED))
        .child(text)
}

/// An element id of `rt`'s row.
fn row_id(name: &str, rt: Runtime) -> SharedString {
    SharedString::from(format!("cli-{name}-{}", program(rt)))
}

impl GraphEditor {
    /// "이 PC" or the label of the machine on screen.
    fn machine_label(&self) -> String {
        self.machine(&self.active_machine).map_or("이 PC", |m| m.label()).to_string()
    }

    /// Whether the machine on screen can be signed in on from here. One that was connected by
    /// port and token may have no SSH.
    fn can_open_terminal(&self) -> bool {
        self.machine(&self.active_machine).is_some_and(|m| m.is_local() || m.cfg.manual.is_none())
    }

    pub(super) fn render_cli_row(&self, h: &RuntimeHealth, actions: &[String], cx: &mut Context<Self>) -> AnyElement {
        let rt = h.runtime;
        let (color, ok) = match h.status.as_str() {
            "available" => (GREEN, true),
            "unavailable" => (RED, false),
            _ => (AMBER, false),
        };
        let focused = self.health_focus == Some(rt);
        let next = next_step(h, actions, focused);
        let asking = self.cli_confirm == Some(rt) && next == Some(NextStep::Install);
        let login_tip = format!("터미널에서 {}", login_command(rt, self.active_machine != MachineId::Local));
        let step = next.filter(|_| !asking).map(|step| match step {
            NextStep::Install => step_button(row_id("install", rt), "설치")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.cli_confirm = Some(rt);
                    cx.notify();
                }))
                .into_any_element(),
            _ if !self.can_open_terminal() => {
                let cmd = login_command(rt, true);
                chip(row_id("login-copy", rt), "로그인 명령 복사", false)
                    .tooltip(tip(format!("그 컴퓨터의 터미널에서 실행하세요: {cmd}")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.copy_text(format!("login-{}", program(rt)), cmd.clone(), cx);
                        this.notice_with(super::toast::Severity::Info, "클립보드에 복사했어요.");
                    }))
                    .into_any_element()
            }
            NextStep::Login => step_button(row_id("login", rt), "로그인")
                .tooltip(tip(login_tip))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.login_cli(rt, window, cx)))
                .into_any_element(),
            NextStep::MaybeLogin => quiet_button(row_id("login", rt), "로그인")
                .tooltip(tip(login_tip))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.login_cli(rt, window, cx)))
                .into_any_element(),
        });
        let update = (can_update(h, actions) && !self.logging_in(rt)).then(|| {
            quiet_button(row_id("update", rt), "업데이트")
                .tooltip(tip(format!("{} update · 실행 중인 에이전트가 끝난 뒤에 해요", program(rt))))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.cli_job(rt, "update", cx)))
        });
        let login = login_label(h).map(|(text, color)| div().text_xs().text_color(rgb(color)).child(text));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(focused, |d| d.px_2().py_1p5().rounded_md().border_1().border_color(rgb(AMBER)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(dot(rt.color(), 7.5))
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(rt.label()))
                    .child(div().text_xs().text_color(rgb(color)).child(status_label(h)))
                    .when(ok, |d| {
                        d.child(div().text_xs().text_color(rgb(FAINT)).child(h.version.clone().unwrap_or_default()))
                    })
                    .children(update)
                    .children(login)
                    .child(div().flex_1())
                    .children(step),
            )
            .children(unavailable_hint(h).map(|t| div().text_xs().text_color(rgb(RED)).child(t)))
            .children(guard_card_line(h.guards.as_ref()).map(|(tone, text, tooltip)| {
                let color = if tone == Tone::Warn { AMBER } else { FAINT };
                div().id(row_id("guards", rt)).text_xs().text_color(rgb(color)).tooltip(tip(tooltip)).child(text)
            }))
            .when(asking, |d| d.children(self.render_install_question(h, cx)))
            .children(h.job.as_ref().and_then(|job| self.render_cli_job(rt, job, cx)))
            // Also the way in when this backend can't install.
            .when(h.status == "unavailable" && (focused || next.is_none()), |d| {
                let url = docs_url(rt).to_string();
                let copy = cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.copy_text(format!("docs-{}", program(rt)), url.clone(), cx);
                    this.notice_with(super::toast::Severity::Info, "클립보드에 복사했어요.");
                });
                d.child(div().flex().child(chip(row_id("docs", rt), "공식 안내 주소 복사", false).on_click(copy)))
            })
            .into_any_element()
    }

    /// Asked before anything is downloaded and run: where, and what. Parts of the row itself: in a
    /// box of their own, gpui measures the wrapping text too high and the card gets a large gap.
    fn render_install_question(&self, h: &RuntimeHealth, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let rt = h.runtime;
        let question = format!(
            "{}에 {} CLI를 설치할까요? 공식 설치 스크립트를 내려받아 실행해요.",
            self.machine_label(),
            rt.label()
        );
        [
            div().text_xs().text_color(rgb(TEXT)).child(question).into_any_element(),
            command_box(row_id("command", rt), h.install.clone()).into_any_element(),
            div()
                .flex()
                .gap_1p5()
                .child(step_button(row_id("confirm", rt), "설치").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.cli_confirm = None;
                        this.cli_job(rt, "install", cx);
                    },
                )))
                .child(quiet_button(row_id("decline", rt), "취소").on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.cli_confirm = None;
                        cx.notify();
                    },
                )))
                .into_any_element(),
        ]
    }

    fn render_cli_job(&self, rt: Runtime, job: &CliJob, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, color) = job_line(job)?;
        let output = job.output.clone();
        let cancel = (job.state == JobState::Waiting).then(|| {
            quiet_button(row_id("cancel", rt), "취소")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.cli_job(rt, "cancel", cx)))
        });
        let line = div()
            .id(row_id("job", rt))
            .flex_1()
            .min_w_0()
            .text_xs()
            .line_height(gpui::relative(1.45))
            .text_color(rgb(color))
            .child(text)
            // What the updater itself said about it.
            .when(job.state == JobState::Unchanged && !output.is_empty(), |d| d.tooltip(tip(output.clone())));
        let failed = job.state == JobState::Failed && !output.is_empty();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().flex().items_center().gap_1p5().child(line).children(cancel))
                .when(failed, |d| {
                    let text = output.clone();
                    let copy = cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.copy_text(format!("cli-output-{}", program(rt)), text.clone(), cx);
                        this.notice_with(super::toast::Severity::Info, "클립보드에 복사했어요.");
                    });
                    d.child(command_box(row_id("output", rt), output))
                        .child(div().flex().child(chip(row_id("output-copy", rt), "출력 복사", false).on_click(copy)))
                })
                .into_any_element(),
        )
    }

    /// Asks the backend on screen to `install`, `update` or `cancel`.
    fn cli_job(&mut self, rt: Runtime, op: &'static str, cx: &mut Context<Self>) {
        self.ask_health(cx, move |b| b.cli_job(rt, op));
    }

    /// Opens the CLI's own login in the built-in terminal, on the machine on screen. Its state is
    /// checked again when that ends ([`Self::watch_cli_login`]).
    fn login_cli(&mut self, rt: Runtime, window: &mut Window, cx: &mut Context<Self>) {
        let path = self
            .health
            .as_ref()
            .and_then(|r| r.runtimes.iter().find(|h| h.runtime == rt)?.path.clone())
            .unwrap_or_else(|| program(rt).to_string());
        let Some(m) = self.machine(&self.active_machine) else { return };
        let lock = match m.is_local().then(|| use_cli(rt)).transpose() {
            Ok(lock) => lock,
            Err(Busy) => {
                self.notice_with(super::toast::Severity::Warn, "이 CLI를 설치하거나 업데이트하는 중이에요.");
                return;
            }
        };
        let title = format!("{} · {} 로그인", m.label(), rt.label());
        let view = if m.is_local() {
            let args = login_args(rt, false).iter().map(|a| a.to_string()).collect();
            cx.new(|cx| TerminalView::new_command(path.into(), args, cx))
        } else {
            let command = ssh_login_command(rt, &path, m.remote_os().to_ascii_lowercase().starts_with("windows"));
            let shell = m.ssh_shell(None);
            cx.new(|cx| TerminalView::new_ssh_command(shell, command, cx))
        };
        self.cli_login =
            Some(CliLogin { machine: self.active_machine.clone(), runtime: rt, view: view.downgrade(), _lock: lock });
        self.show_setup_terminal("CLI 로그인", title, view, window, cx);
    }

    /// The IME is composing in the CLI login terminal.
    pub(super) fn cli_login_composing(&self, cx: &gpui::App) -> bool {
        self.cli_login.as_ref().and_then(|l| l.view.upgrade()).is_some_and(|v| v.read(cx).is_composing())
    }

    /// Checks again once the login terminal has ended or was closed.
    pub(super) fn watch_cli_login(&mut self, cx: &mut Context<Self>) {
        let Some(login) = &self.cli_login else { return };
        if login.view.upgrade().is_some_and(|v| !v.read(cx).exited()) {
            return;
        }
        let machine = login.machine.clone();
        self.cli_login = None;
        if machine == self.active_machine {
            self.recheck_health_now(cx);
        } else {
            self.login_ended.insert(machine);
        }
    }

    /// Whether `rt`'s login is open in the terminal for the machine on screen.
    fn logging_in(&self, rt: Runtime) -> bool {
        self.cli_login.as_ref().is_some_and(|l| l.runtime == rt && l.machine == self.active_machine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health(status: &str, login: LoginState, job: Option<serde_json::Value>) -> RuntimeHealth {
        RuntimeHealth {
            status: status.into(),
            login,
            job: job.map(|j| serde_json::from_value(j).unwrap()),
            ..RuntimeHealth::checking(Runtime::CodexCli)
        }
    }

    #[test]
    fn a_row_offers_one_next_step_install_then_login_then_nothing() {
        use LoginState::{Needed, Ready, Unknown};
        let actions = ["install".to_string(), "update".to_string()];
        let step = |h: &RuntimeHealth| next_step(h, &actions, false);
        assert_eq!(step(&health("unavailable", Unknown, None)), Some(NextStep::Install));
        assert_eq!(step(&health("available", Needed, None)), Some(NextStep::Login));
        assert_eq!(step(&health("available", Unknown, None)), Some(NextStep::MaybeLogin));
        assert_eq!(step(&health("available", Ready, None)), None);
        assert_eq!(next_step(&health("available", Ready, None), &actions, true), Some(NextStep::MaybeLogin));
        let slow = RuntimeHealth {
            diagnostic: Some("CLI --version timed out".into()),
            ..health("unavailable", Unknown, None)
        };
        assert_eq!(step(&slow), None, "it is installed");
        assert_eq!(step(&health("checking", Unknown, None)), None);
        let running = health("unavailable", Unknown, Some(serde_json::json!({"kind": "install", "state": "running"})));
        assert_eq!(step(&running), None, "not while one runs");

        assert!(can_update(&health("available", Ready, None), &actions));
        assert!(!can_update(&health("unavailable", Ready, None), &actions));
        let waiting = health("available", Ready, Some(serde_json::json!({"kind": "update", "state": "waiting"})));
        assert!(!can_update(&waiting, &actions));
        // An older backend can do neither; signing in doesn't need it.
        assert_eq!(next_step(&health("unavailable", Unknown, None), &[], false), None);
        assert!(!can_update(&health("available", Ready, None), &[]));
        assert_eq!(next_step(&health("available", Needed, None), &[], false), Some(NextStep::Login));
    }

    #[test]
    fn a_job_is_one_line() {
        let line = |v: serde_json::Value| job_line(&serde_json::from_value(v).unwrap()).map(|l| l.0);
        let waiting = line(serde_json::json!({"kind": "update", "state": "waiting", "waiting_for": ["기획", "검토"]}));
        assert!(waiting.unwrap().contains("기획, 검토"));
        let done = line(serde_json::json!({"kind": "update", "state": "done", "from": "1.0", "to": "1.1"}));
        assert_eq!(done.unwrap(), "업데이트했어요 · 1.0 → 1.1");
        let unsure = line(serde_json::json!({"kind": "update", "state": "done", "to": "1.1"}));
        assert_eq!(unsure.unwrap(), "업데이트가 끝났어요 · 지금 버전 1.1");
        let installed = line(serde_json::json!({"kind": "install", "state": "done", "to": "1.1"}));
        assert_eq!(installed.unwrap(), "설치했어요 · 1.1");
        let failed = line(serde_json::json!({"kind": "install", "state": "failed", "error": "디스크 부족"}));
        assert_eq!(failed.unwrap(), "설치 실패: 디스크 부족");
        assert_eq!(line(serde_json::json!({"kind": "update", "state": "from-the-future"})), None);
    }

    #[test]
    fn remote_logins_need_no_browser_there_and_quote_the_path() {
        let unix = ssh_login_command(Runtime::CodexCli, "/home/o'neil/.local/bin/codex", false);
        assert!(unix.starts_with("exec \"${SHELL:-/bin/sh}\" -lic '") && unix.contains("login --device-auth"));
        assert_eq!(
            ssh_login_command(Runtime::Agy, "C:\\Users\\a b\\agy.exe", true),
            "cmd /d /c \"C:\\Users\\a b\\agy.exe\" login --no-browser"
        );
    }
}
