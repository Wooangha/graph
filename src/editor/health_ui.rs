//! Runtime health (#18): which CLIs are installed, shown on the runtime chips, the toolbar's
//! add buttons and an overview card with "진단 복사". The check runs in the backend and is
//! fetched off the UI thread at start and on demand.

use gpui::{AnyElement, ClickEvent, Context, FontWeight, div, prelude::*, rgb};

use crate::client::Backend;
use crate::model::Runtime;
use crate::runtime::health::{FailureKind, HealthReport, LoginState, RuntimeHealth, docs_url, login_command};

use super::GraphEditor;
use super::components::{card, chip, ghost};
use super::theme::{FAINT, MUTED, RED, TEXT};

/// How long to wait before asking again after a failed check.
pub const HEALTH_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);
/// The status line of one runtime: "available", "unavailable" or "checking".
pub fn status_label(h: &RuntimeHealth) -> &'static str {
    match h.status.as_str() {
        "available" => "사용 가능",
        "unavailable" => "사용할 수 없음",
        _ => "확인 중",
    }
}

/// What to tell the user about an unavailable runtime, or `None` when it is fine / unknown.
pub fn unavailable_hint(h: &RuntimeHealth) -> Option<String> {
    (h.status == "unavailable").then(|| {
        let kind = h.failure_kind.map(|k| k.hint().to_string());
        h.hint.clone().or(kind).unwrap_or_else(|| "CLI를 찾지 못했어요".to_string())
    })
}

/// How many log lines "진단 복사" takes along.
const DIAGNOSTIC_LOG_LINES: usize = 100;

/// Everything "진단 복사" puts in a bug report, as plain text.
struct Diagnostics<'a> {
    /// "이 PC" or the remote machine's name.
    machine: &'a str,
    /// The backend's version and protocol; `None` when there is no connection.
    backend: Option<&'a crate::daemon::DaemonInfo>,
    health: Option<&'a HealthReport>,
    health_error: Option<&'a str>,
    /// (graph name, error)
    save_errors: Vec<(String, String)>,
    /// The log, or why it could not be read.
    log: Result<String, String>,
}

impl Diagnostics<'_> {
    fn text(&self) -> String {
        let mut out = format!(
            "Wovi 진단\n- 앱: {} (빌드 {}, 프로토콜 {}, {})\n",
            env!("CARGO_PKG_VERSION"),
            crate::client::build_id(),
            crate::daemon::PROTOCOL_VERSION,
            std::env::consts::OS,
        );
        out.push_str(&match self.backend {
            Some(b) => format!(
                "- 백엔드: {} · {} (빌드 {}, 프로토콜 {})\n",
                self.machine,
                if b.app_version.is_empty() { "버전 모름" } else { &b.app_version },
                b.version,
                b.proto
            ),
            None => format!("- 백엔드: {} · 연결 안 됨\n", self.machine),
        });
        out.push_str("\n[실행 환경]\n");
        match (self.health, self.health_error) {
            (Some(h), _) => out.push_str(&health_text(h)),
            (None, Some(e)) => out.push_str(&format!("점검 실패: {e}\n")),
            (None, None) => out.push_str("아직 점검하지 않았어요\n"),
        }
        out.push_str("\n[저장 오류]\n");
        for (graph, error) in &self.save_errors {
            out.push_str(&format!("- {graph}: {error}\n"));
        }
        if self.save_errors.is_empty() {
            out.push_str("없음\n");
        }
        out.push_str(&format!("\n[daemon.log 최근 {DIAGNOSTIC_LOG_LINES}줄]\n"));
        match &self.log {
            Ok(log) if log.trim().is_empty() => out.push_str("비어 있음\n"),
            Ok(log) => out.push_str(&format!("{}\n", log.trim_end())),
            Err(e) => out.push_str(&format!("읽지 못했어요: {e}\n")),
        }
        out
    }
}

/// Every runtime with its install and login commands when it can't be used, and missing folders.
fn health_text(report: &HealthReport) -> String {
    let mut out = String::new();
    for h in &report.runtimes {
        out.push_str(&format!(
            "- {}: {} · 경로 {} · 버전 {}\n",
            h.runtime.label(),
            status_label(h),
            h.path.as_deref().unwrap_or("(없음)"),
            h.version.as_deref().unwrap_or("(알 수 없음)"),
        ));
        if h.status == "unavailable" {
            if !h.install.is_empty() {
                out.push_str(&format!("    설치: {}\n", h.install));
            }
            out.push_str(&format!("    안내: {}\n", docs_url(h.runtime)));
        }
        if let Some((login, _)) = super::cli_ui::login_label(h) {
            out.push_str(&format!("    {login}\n"));
            if h.login == LoginState::Needed {
                out.push_str(&format!("    로그인: {}\n", login_command(h.runtime, false)));
            }
        }
        if let Some((line, _)) = h.job.as_ref().and_then(super::cli_ui::job_line) {
            out.push_str(&format!("    {line}\n"));
        }
        if let Some(d) = &h.diagnostic {
            out.push_str(&format!("    {}\n", d.trim()));
        }
    }
    for w in report.workdirs.iter().filter(|w| !w.exists) {
        out.push_str(&format!("- 없는 작업 폴더: {} (노드 #{})\n", w.path, w.node_id));
    }
    out
}

/// Pure rule behind `health_due`: nothing is asked while a check runs, once everything is known
/// and no install or update goes on, or during the backoff after a failure.
pub fn health_poll_due(
    loading: bool,
    report: Option<&HealthReport>,
    retry_at: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    if loading {
        return false;
    }
    let moving = |r: &RuntimeHealth| r.status == "checking" || r.job.as_ref().is_some_and(|j| j.active());
    let pending = report.is_none_or(|h| h.runtimes.iter().any(moving));
    pending && retry_at.is_none_or(|t| now >= t)
}

/// Whether a health answer is still wanted: it answers the newest request, and the window still
/// shows the backend it was asked of.
pub fn answer_applies(asked: u64, key: &str, newest: u64, key_now: &str) -> bool {
    asked == newest && key == key_now
}

/// The graphs that report a save error in a `/api/graphs` status map, as (id, message).
pub fn save_errors(status: &serde_json::Map<String, serde_json::Value>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> =
        status.iter().filter_map(|(id, v)| v["save_error"].as_str().map(|e| (id.clone(), e.to_string()))).collect();
    out.sort();
    out
}

impl GraphEditor {
    /// The backend's last save error for graph `id`, if its autosave is failing.
    pub(super) fn graph_save_error(&self, id: &str) -> Option<&str> {
        self.graph_status.get(id)?["save_error"].as_str()
    }

    /// The health entry of `rt` when the check says it cannot be used.
    pub(super) fn unavailable_runtime(&self, rt: Runtime) -> Option<&RuntimeHealth> {
        self.health.as_ref()?.runtimes.iter().find(|h| h.runtime == rt && h.status == "unavailable")
    }

    /// Which backend a health answer belongs to: this PC's daemon, or a remote one by label and port.
    pub(super) fn backend_key(&self) -> String {
        self.backend().map(super::backend_key_of).unwrap_or_default()
    }

    /// Whether the poll loop should ask for health now: nothing known yet or still "checking",
    /// and, after a failure, only once the backoff has passed.
    pub(super) fn health_due(&self, now: std::time::Instant) -> bool {
        health_poll_due(self.health_loading, self.health.as_ref(), self.health_retry_at, now)
    }

    /// Forgets the health of the previous backend and asks the new one (after switching backend).
    /// Its CLI defaults go with it, and events may ask the new one at once; an ask kept for the
    /// previous one is dropped.
    pub(super) fn reset_health(&mut self, cx: &mut Context<Self>) {
        self.health = None;
        self.health_runtimes = Default::default();
        self.defaults_asked = None;
        self.defaults_ask_kept = None;
        self.health_error = None;
        self.health_retry_at = None;
        self.health_loading = false;
        self.poll_models(cx);
        if self.login_ended.remove(&self.active_machine) {
            self.recheck_health_now(cx);
        } else {
            self.refresh_health(cx);
        }
    }

    /// Asks the backend for a fresh check on a background thread. A failure is kept and shown
    /// (and retried after `HEALTH_BACKOFF`) instead of being retried every poll.
    pub(super) fn refresh_health(&mut self, cx: &mut Context<Self>) {
        if !self.health_loading {
            self.ask_health(cx, Backend::health);
        }
    }

    /// "다시 확인": has the backend probe its CLIs again, then follows the new results as they
    /// come in.
    pub(super) fn recheck_health(&mut self, cx: &mut Context<Self>) {
        if !self.health_loading {
            self.ask_health(cx, Backend::refresh_health);
        }
    }

    /// The same without the wait between checks: a login just ended.
    pub(super) fn recheck_health_now(&mut self, cx: &mut Context<Self>) {
        self.ask_health(cx, Backend::refresh_health_now);
    }

    /// Runs `ask` on a background thread and shows the report it answers with. An answer that is
    /// still on its way is dropped: it would bring back what was true before this.
    pub(super) fn ask_health(
        &mut self,
        cx: &mut Context<Self>,
        ask: impl FnOnce(&Backend) -> anyhow::Result<HealthReport> + Send + 'static,
    ) {
        let Some(backend) = self.backend().cloned() else { return };
        self.health_loading = true;
        self.health_asked += 1;
        let (asked, key) = (self.health_asked, self.backend_key());
        // The runtimes the answer's node defaults are for: the graph as sent to the backend (when
        // switching machines, `self.graph` is still the one left behind).
        let runtimes: super::defaults_ui::AskedRuntimes =
            (self.active_graph_id.clone(), self.runtime.lock().graph.nodes.iter().map(|n| (n.id, n.runtime)).collect());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { ask(&backend) }).await;
            this.update(cx, |this, cx| {
                // The window may have moved to another backend while the check ran.
                if !answer_applies(asked, &key, this.health_asked, &this.backend_key()) {
                    return;
                }
                this.health_loading = false;
                match got {
                    Ok(report) => {
                        this.watch_models(&report, cx);
                        this.health = Some(report);
                        // Asked for a graph no longer shown: the one shown keeps the runtimes it
                        // was loaded with (`note_graph_loaded`).
                        if runtimes.0 == this.active_graph_id {
                            this.health_runtimes = runtimes;
                        }
                        this.health_error = None;
                        this.health_retry_at = None;
                    }
                    // Refused (a second install, a cancel that came too late): the report still holds.
                    Err(e) if e.is::<crate::remote::RemoteApiError>() && this.health.is_some() => {
                        this.notice_error(super::api_message(&e));
                    }
                    Err(e) => {
                        this.health_error = Some(super::api_message(&e));
                        this.health_retry_at = Some(std::time::Instant::now() + HEALTH_BACKOFF);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Refreshes the viewed machine's catalog after its CLI was installed, updated or signed in.
    fn watch_models(&mut self, report: &HealthReport, cx: &mut Context<Self>) {
        let Some(m) = self.machine(&self.active_machine) else { return };
        let (id, epoch) = (m.id.clone(), m.epoch);
        let changed = self.model_lists.observe_health(id.clone(), epoch, report);
        if id != crate::machines::MachineId::Local {
            self.poll_models(cx);
            return;
        }
        for rt in changed {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .spawn(async move {
                        match rt {
                            Runtime::CodexCli => crate::model::refresh_codex_models(),
                            Runtime::Agy => crate::model::refresh_agy_models(),
                            Runtime::ClaudeCli => {}
                        }
                    })
                    .await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
        }
    }

    /// A runtime that can't run was picked (the add menu): show its row, where it can be
    /// installed, instead of adding an agent that would only fail.
    pub(super) fn show_runtime_help(&mut self, rt: Runtime, cx: &mut Context<Self>) {
        self.open_health(rt, cx);
        self.notice_with(
            super::toast::Severity::Warn,
            format!("{}가 아직 준비되지 않았어요. 실행 환경 점검에서 설치할 수 있어요.", rt.label()),
        );
    }

    /// Opens the health card with `rt`'s row marked.
    pub(super) fn open_health(&mut self, rt: Runtime, cx: &mut Context<Self>) {
        self.health_focus = Some(rt);
        self.open_overview_tab(super::OverviewTab::Settings, cx);
    }

    /// A turn failed because its CLI isn't logged in: say once per failed turn, with the way to
    /// the card where it can sign in. Called when the runtime changes.
    pub(super) fn watch_auth_failures(&mut self) {
        let failed: Vec<(u64, u32, Runtime, String)> = {
            let s = self.runtime.lock();
            s.nodes
                .iter()
                .filter(|(_, n)| n.failure_kind == Some(FailureKind::Auth) && n.status == crate::runtime::Status::Error)
                .filter_map(|(id, n)| s.graph.node(*id).map(|cfg| (*id, n.turns, cfg.runtime, cfg.name.clone())))
                .collect()
        };
        for (id, turns, rt, name) in failed {
            if !self.auth_noticed.insert((self.active_graph_id.clone(), id, turns)) {
                continue;
            }
            let spec = super::toast::ToastSpec::new(
                super::toast::Severity::Error,
                format!("{name}: {} 로그인이 필요해요. 로그인한 뒤 다시 보내 주세요.", rt.label()),
            )
            .with_action("로그인하기", super::toast::ToastAction::OpenHealth(rt, self.backend_key()));
            self.notice_spec(spec.with_key(format!("auth-{}", rt.label())));
        }
    }

    /// "진단 복사": versions, CLI health, save errors and the backend's recent log, in one go.
    /// The log is read from this PC's file, or asked of a remote backend.
    fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        if self.diagnostics_loading {
            return;
        }
        self.diagnostics_loading = true;
        cx.notify();
        let remote = self.active_machine != crate::machines::MachineId::Local;
        let backend = self.backend().cloned();
        let root = self.store_root.clone();
        let asked = self.active_machine.clone();
        cx.spawn(async move |this, cx| {
            let log = cx
                .background_executor()
                .spawn(async move {
                    match backend {
                        Some(b) if remote => {
                            b.daemon_log(DIAGNOSTIC_LOG_LINES).map_err(|e| crate::remote::plain_error(&e))
                        }
                        None if remote => Err("연결 안 됨".to_string()),
                        _ => Ok(crate::daemon_log::tail(&root, DIAGNOSTIC_LOG_LINES)),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.diagnostics_loading = false;
                // Another machine's state would not go with this log.
                if this.active_machine == asked {
                    let text = this.diagnostics(log);
                    this.copy_text("health-diagnostics".to_string(), text, cx);
                    this.notice_with(super::toast::Severity::Info, "진단 내용을 복사했어요.");
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn diagnostics(&self, log: Result<String, String>) -> String {
        let machine = self.machine(&self.active_machine);
        let errors = self.graph_status.iter().filter_map(|(id, v)| Some((id, v["save_error"].as_str()?)));
        let mut save_errors: Vec<(String, String)> = errors
            .map(|(id, e)| (self.store_index.graph(id).map_or_else(|| id.clone(), |g| g.name.clone()), e.to_string()))
            .collect();
        save_errors.sort();
        Diagnostics {
            machine: machine.map_or("이 PC", |m| m.label()),
            backend: machine.filter(|m| m.connected()).and_then(|m| m.backend.as_ref()).map(|b| &b.info),
            health: self.health.as_ref(),
            health_error: self.health_error.as_deref(),
            save_errors,
            log,
        }
        .text()
    }

    /// Overview card: version/path per CLI, missing workdirs, refresh and copy diagnostics.
    pub(super) fn render_health_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<AnyElement> = match &self.health {
            Some(report) => report.runtimes.iter().map(|h| self.render_cli_row(h, &report.actions, cx)).collect(),
            None if self.health_error.is_some() => Vec::new(),
            None => vec![div().text_xs().text_color(rgb(FAINT)).child("확인 중…").into_any_element()],
        };
        // Still running since before an app update: it can't install anything yet.
        let older = self.health.as_ref().is_some_and(|r| r.actions.is_empty());
        let missing = self.health.as_ref().map_or(0, |r| r.workdirs.iter().filter(|w| !w.exists).count());
        card()
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child("실행 환경 점검"),
                    )
                    .child(div().flex_1())
                    .child(
                        ghost("health-refresh")
                            .text_xs()
                            .border_1()
                            .border_color(rgb(super::theme::BORDER))
                            .child(if self.health_loading { "확인 중…" } else { "↻ 다시 점검" })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.recheck_health(cx))),
                    ),
            )
            .children(rows)
            .children(self.health_error.as_ref().map(|e| {
                div()
                    .text_xs()
                    .line_height(gpui::relative(1.45))
                    .text_color(rgb(RED))
                    .child(format!("점검 실패: {e} · 30초 뒤 자동으로 다시 시도하거나 '↻ 다시 점검'을 눌러 주세요"))
            }))
            .when(missing > 0, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(RED))
                        .child(format!("작업 폴더가 없는 노드 {missing}개 — 노드 설정에서 폴더를 다시 골라 주세요")),
                )
            })
            .child(
                div().flex().child(
                    chip("health-copy", if self.diagnostics_loading { "모으는 중…" } else { "진단 복사" }, false)
                        .tooltip(super::components::tip("버전, 실행 환경, 저장 오류, 백엔드 로그를 한 번에 복사해요"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_diagnostics(cx))),
                ),
            )
            .when(older, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("백엔드를 업데이트하면 여기서 CLI를 설치하고 업데이트할 수 있어요."),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::health::{FailureKind, WorkdirHealth};

    fn rt(runtime: Runtime, status: &str) -> RuntimeHealth {
        RuntimeHealth {
            path: (status == "available").then(|| "C:/bin/x.exe".to_string()),
            version: (status == "available").then(|| "1.2.3".to_string()),
            status: status.to_string(),
            failure_kind: (status == "unavailable").then_some(FailureKind::NotInstalled),
            diagnostic: (status == "unavailable").then(|| "program not found".to_string()),
            ..RuntimeHealth::checking(runtime)
        }
    }

    #[test]
    fn unavailable_runtimes_get_a_hint_and_available_ones_do_not() {
        assert_eq!(unavailable_hint(&rt(Runtime::CodexCli, "available")), None);
        assert_eq!(unavailable_hint(&rt(Runtime::CodexCli, "checking")), None);
        let hint = unavailable_hint(&rt(Runtime::CodexCli, "unavailable")).unwrap();
        assert!(hint.contains("설치"));
    }

    #[test]
    fn diagnostics_list_every_runtime_and_missing_folders() {
        let report = HealthReport {
            checked_ms: 0,
            runtimes: vec![rt(Runtime::ClaudeCli, "available"), rt(Runtime::CodexCli, "unavailable")],
            workdirs: vec![WorkdirHealth {
                graph_id: "g".into(),
                node_id: 3,
                path: "D:/gone".into(),
                exists: false,
                defaults: None,
                runtime: None,
            }],
            actions: vec![],
        };
        let text = health_text(&report);
        assert!(text.contains("1.2.3") && text.contains("program not found") && text.contains("D:/gone"));
        assert!(text.contains("chatgpt.com/codex/install"), "how to install what is missing");
        assert_eq!(text.lines().filter(|l| l.starts_with("- ")).count(), 3);

        let info = crate::daemon::DaemonInfo {
            version: "build-9".into(),
            app_version: "0.1.0".into(),
            proto: 7,
            token: "topsecret".into(),
            ..Default::default()
        };
        let mut d = Diagnostics {
            machine: "서버",
            backend: Some(&info),
            health: Some(&report),
            health_error: None,
            save_errors: vec![("내 그래프".into(), "디스크가 가득 찼어요".into())],
            log: Ok("2026-01-01 시작\n".into()),
        };
        let all = d.text();
        for part in [
            env!("CARGO_PKG_VERSION"),
            "서버 · 0.1.0",
            "build-9",
            "프로토콜 7",
            "1.2.3",
            "내 그래프: 디스크",
            "01 시작",
        ] {
            assert!(all.contains(part), "{part} is missing from\n{all}");
        }
        assert!(!all.contains("topsecret"));
        // It still says something when nothing could be reached.
        (d.backend, d.health, d.health_error) = (None, None, Some("timeout"));
        (d.save_errors, d.log) = (vec![], Err("연결 안 됨".into()));
        let none = d.text();
        assert!(none.contains("서버 · 연결 안 됨") && none.contains("점검 실패: timeout"));
        assert!(none.contains("읽지 못했어요: 연결 안 됨") && none.contains("[저장 오류]\n없음"));
    }

    #[test]
    fn save_errors_are_picked_out_of_the_status_map() {
        let status = serde_json::json!({
            "a": { "running": 0, "save_error": null },
            "b": { "save_error": "디스크가 가득 찼어요" },
        });
        let errs = save_errors(status.as_object().unwrap());
        assert_eq!(errs, vec![("b".to_string(), "디스크가 가득 찼어요".to_string())]);
    }

    #[test]
    fn health_polling_stops_while_loading_when_known_and_during_backoff() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let known = HealthReport {
            checked_ms: 0,
            runtimes: vec![rt(Runtime::ClaudeCli, "available")],
            workdirs: vec![],
            actions: vec![],
        };
        let checking = HealthReport {
            checked_ms: 0,
            runtimes: vec![rt(Runtime::ClaudeCli, "checking")],
            workdirs: vec![],
            actions: vec![],
        };
        assert!(health_poll_due(false, None, None, now)); // nothing yet
        assert!(!health_poll_due(true, None, None, now)); // a check is running
        assert!(!health_poll_due(false, Some(&known), None, now)); // all known
        assert!(health_poll_due(false, Some(&checking), None, now)); // still checking
        let mut updating = known.clone();
        updating.runtimes[0].job = serde_json::from_str(r#"{"kind":"update","state":"waiting"}"#).ok();
        assert!(health_poll_due(false, Some(&updating), None, now)); // an update goes on
        let later = now + Duration::from_secs(30);

        assert!(!health_poll_due(false, None, Some(later), now)); // failed: back off
        assert!(health_poll_due(false, None, Some(later), later)); // ...then try again
    }
}
