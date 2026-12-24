//! Settings card for inspecting and managing the active remote machine's daemon
//! (version/PID/OS, one-click update & restart with running-agent confirmation, and daemon logs).

use std::collections::HashMap;

use gpui::{AnyElement, ClickEvent, Context, FontWeight, div, prelude::*, px, relative, rgb};
use serde_json::Value;

use crate::app_update::{RemoteAction, remote_action};
use crate::machines::{ConnState, MachineId};

use super::GraphEditor;
use super::components::{card, copy_button, dot, ghost, section_label};
use super::machines_ui::MachineConn;
use super::theme::{ACCENT, AMBER, BORDER, CODE_BG, FAINT, GREEN, MONO, MUTED, RAISED, RED, TEXT, alpha};

const LOCAL_APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// State of the collapsible remote `daemon.log` viewer in the settings tab.
#[derive(Clone, Debug)]
pub(super) struct RemoteLogView {
    pub(super) machine: MachineId,
    pub(super) loading: bool,
    pub(super) text: Option<String>,
    pub(super) error: Option<String>,
}

/// Sums the `"running"` agent counts reported across all graphs in `/api/graphs`.
fn running_agent_count(graph_status: &HashMap<String, Value>) -> u64 {
    graph_status.values().map(|v| v["running"].as_u64().unwrap_or(0)).sum()
}

/// What the card offers for `remote_version` against this app (docs/app-update-spec.md 7): a newer
/// remote is never put back to this app's version.
fn version_action(remote_version: Option<&str>, proto_mismatch: bool, local_version: &str) -> RemoteAction {
    remote_action(remote_version.unwrap_or(""), local_version, proto_mismatch)
}

/// [`version_action`] for a connected machine: the running backend's version (`ConnectInfo`, which
/// `machines::bootstrap_with_options` fills from `/api/ping` first). Also `update_remote_daemon`'s
/// check before it installs.
pub(super) fn remote_action_of(m: &MachineConn) -> RemoteAction {
    let proto_mismatch = matches!(m.state, ConnState::Connected { proto_mismatch: true, .. });
    let remote = m.info.as_ref().map(|i| i.app_version.trim()).filter(|v| !v.is_empty());
    version_action(remote, proto_mismatch, LOCAL_APP_VERSION)
}

fn os_display_label(os: &str) -> &str {
    match os.trim().to_ascii_lowercase().as_str() {
        "linux" => "Linux",
        "macos" | "darwin" => "macOS",
        "windows" | "windows_nt" => "Windows",
        "" => "알 수 없음",
        _ => os.trim(),
    }
}

impl GraphEditor {
    /// Fetches the last 100 lines of the active remote machine's `daemon.log` off the UI thread.
    pub(super) fn load_remote_log(&mut self, cx: &mut Context<Self>) {
        if self.active_machine == MachineId::Local {
            return;
        }
        let machine = self.active_machine.clone();
        let prev_text = self.remote_log.as_ref().filter(|v| v.machine == machine).and_then(|v| v.text.clone());
        let Some(backend) = self.backend().cloned() else {
            self.remote_log = Some(RemoteLogView {
                machine,
                loading: false,
                text: prev_text,
                error: Some("원격 백엔드에 연결되어 있지 않아요.".to_string()),
            });
            cx.notify();
            return;
        };
        self.remote_log = Some(RemoteLogView { machine: machine.clone(), loading: true, text: prev_text, error: None });
        cx.notify();

        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.daemon_log(100) }).await;
            this.update(cx, |this, cx| {
                // Discard the response if the user switched machines or closed the log panel.
                if this.active_machine != machine {
                    return;
                }
                let Some(view) = this.remote_log.as_mut().filter(|v| v.machine == machine) else {
                    return;
                };
                view.loading = false;
                match got {
                    Ok(text) => {
                        view.text = Some(text);
                        view.error = None;
                    }
                    Err(error) => {
                        view.error = Some(crate::remote::plain_error(&error));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Settings card for the currently active remote machine (`None` when viewing this PC).
    pub(super) fn render_remote_backend_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.active_machine == MachineId::Local {
            return None;
        }
        let m = self.machine(&self.active_machine)?;
        let machine_id = m.id.clone();
        let label = m.label().to_string();
        let connected = m.connected();
        let info = m.info.as_ref();
        let os_raw =
            if !m.remote_os().trim().is_empty() { m.remote_os() } else { info.map(|i| i.os.as_str()).unwrap_or("") };
        let os_label = os_display_label(os_raw).to_string();
        let pid = info.and_then(|i| (i.pid > 0).then_some(i.pid));
        let remote_ver = info.map(|i| i.app_version.trim()).filter(|v| !v.is_empty()).map(String::from);
        let action = remote_action_of(m);
        let mismatch = matches!(action, RemoteAction::UpdateRemote | RemoteAction::UpdateApp { .. });
        let running = running_agent_count(&self.graph_status);
        let confirming_update = self.confirm_remote_update.as_ref() == Some(&machine_id);

        let log_view = self.remote_log.as_ref().filter(|v| v.machine == machine_id);
        let log_open = log_view.is_some();
        let copied_log = self.copied_key.as_deref() == Some("remote-daemon-log");

        let meta_line = {
            let mut parts = vec![format!("OS: {os_label}")];
            if let Some(pid) = pid {
                parts.push(format!("PID {pid}"));
            }
            match &remote_ver {
                Some(v) => parts.push(format!("원격 v{v} · 로컬 v{LOCAL_APP_VERSION}")),
                None => parts.push(format!("원격 버전 알 수 없음 · 로컬 v{LOCAL_APP_VERSION}")),
            }
            parts.join("  ·  ")
        };

        // The remote is newer: this app is the one to update (no remote update button), or the
        // versions can't be compared (nothing to press).
        let app_note = action.note(LOCAL_APP_VERSION).map(|note| {
            let newer = matches!(action, RemoteAction::UpdateApp { .. });
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .line_height(relative(1.45))
                        .text_color(rgb(if newer { AMBER } else { MUTED }))
                        .child(note),
                )
                .when(newer, |d| {
                    d.child(
                        div().flex().items_center().gap_2().child(
                            ghost("remote-app-update")
                                .border_1()
                                .border_color(alpha(ACCENT, 0x77))
                                .bg(alpha(ACCENT, 0x18))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(ACCENT))
                                .child("앱 업데이트")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.open_update_card(cx);
                                    this.check_update_now(cx);
                                })),
                        ),
                    )
                })
        });

        let update_section = action.updates_remote().then(|| {
            let id_update = machine_id.clone();
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().text_xs().line_height(relative(1.45)).text_color(rgb(AMBER)).child(if confirming_update {
                    format!("실행 중인 에이전트 {running}명이 멈출 수 있어요. 한 번 더 누르면 업데이트하고 재시작해요.")
                } else {
                    "원격 ai-graph 버전이 이 앱과 달라요. 업데이트 후 원격 데몬을 다시 시작할 수 있어요.".to_string()
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            ghost("remote-daemon-update")
                                .border_1()
                                .border_color(if confirming_update { alpha(RED, 0x88) } else { alpha(ACCENT, 0x77) })
                                .bg(if confirming_update { alpha(RED, 0x1e) } else { alpha(ACCENT, 0x18) })
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if confirming_update { rgb(RED) } else { rgb(ACCENT) })
                                .child(if confirming_update {
                                    "확인 · 업데이트 & 재시작"
                                } else {
                                    "원격 데몬 업데이트 & 재시작"
                                })
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    let busy = running_agent_count(&this.graph_status) > 0;
                                    if busy && this.confirm_remote_update.as_ref() != Some(&id_update) {
                                        this.confirm_remote_update = Some(id_update.clone());
                                        cx.notify();
                                        return;
                                    }
                                    this.confirm_remote_update = None;
                                    this.update_remote_daemon(id_update.clone(), cx);
                                })),
                        )
                        .when(confirming_update, |d| {
                            d.child(
                                ghost("remote-daemon-update-cancel")
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_xs()
                                    .child("취소")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.confirm_remote_update = None;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
        });

        let log_panel = log_view.map(|view| {
            let log_text = view.text.clone();
            let log_error = view.error.clone();
            let log_loading = view.loading;
            let copy_payload = log_text.clone().unwrap_or_default();
            let can_copy = !copy_payload.is_empty();

            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(MUTED))
                                .child("daemon.log (최근 100줄)"),
                        )
                        .child(div().flex_1())
                        .child(
                            ghost("remote-log-refresh")
                                .px_2()
                                .py_0p5()
                                .border_1()
                                .border_color(rgb(BORDER))
                                .text_size(px(11.))
                                .child(if log_loading { "불러오는 중…" } else { "↻ 새로고침" })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_remote_log(cx))),
                        )
                        .when(can_copy, |d| {
                            d.child(copy_button("remote-log-copy", copied_log).on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.copy_text("remote-daemon-log".into(), copy_payload.clone(), cx);
                                },
                            )))
                        }),
                )
                .children(log_error.map(|err| {
                    div()
                        .text_xs()
                        .line_height(relative(1.45))
                        .text_color(rgb(RED))
                        .child(format!("로그를 읽지 못했어요: {err}"))
                }))
                .child(
                    div()
                        .id("remote-daemon-log-scroll")
                        .w_full()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(CODE_BG))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .font_family(MONO)
                        .text_size(px(11.))
                        .line_height(relative(1.4))
                        .text_color(rgb(TEXT))
                        .child(match log_text {
                            Some(text) if !text.trim().is_empty() => text,
                            Some(_) => "(로그가 비어 있어요)".to_string(),
                            None if log_loading => "로그를 불러오는 중…".to_string(),
                            None => "(표시할 로그가 없어요)".to_string(),
                        }),
                )
        });

        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(section_label("원격 데몬"))
                .child(
                    card()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(dot(if connected { GREEN } else { AMBER }, 7.))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child(label),
                                )
                                .when(mismatch, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded_sm()
                                            .bg(alpha(AMBER, 0x22))
                                            .text_size(px(10.5))
                                            .text_color(rgb(AMBER))
                                            .child("버전 다름"),
                                    )
                                })
                                .child(div().flex_1())
                                .child(div().text_xs().text_color(rgb(FAINT)).child(if connected {
                                    "연결됨"
                                } else {
                                    "연결 대기"
                                })),
                        )
                        .child(div().text_xs().text_color(rgb(MUTED)).child(meta_line))
                        .children(update_section)
                        .children(app_note)
                        .child(
                            div().flex().items_center().gap_2().child(
                                ghost("remote-log-toggle")
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_xs()
                                    .when(log_open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                                    .child(if log_open {
                                        "▾ 데몬 로그 숨기기"
                                    } else {
                                        "▸ 데몬 로그 보기"
                                    })
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        if log_open {
                                            this.remote_log = None;
                                            cx.notify();
                                        } else {
                                            this.load_remote_log(cx);
                                        }
                                    })),
                            ),
                        )
                        .children(log_panel),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn running_agent_count_sums_across_graphs() {
        let mut status = HashMap::new();
        assert_eq!(running_agent_count(&status), 0);
        status.insert("g1".into(), json!({ "running": 2, "waiting": 1 }));
        status.insert("g2".into(), json!({ "running": 3 }));
        status.insert("g3".into(), json!({ "waiting": 4 }));
        assert_eq!(running_agent_count(&status), 5);
    }

    /// The old `version_mismatch` cases keep their meaning; a newer remote now asks for the app
    /// update instead (docs/app-update-spec.md 7, 8.12).
    #[test]
    fn the_remote_update_is_offered_only_for_an_older_or_other_protocol_remote() {
        let offers = |v: Option<&str>, proto: bool| version_action(v, proto, "0.1.0").updates_remote();
        assert!(!offers(Some("0.1.0"), false));
        assert!(!offers(Some(" 0.1.0 "), false));
        assert!(offers(Some("0.0.9"), false));
        assert!(!offers(None, false));
        assert!(!offers(Some(""), false));
        assert!(offers(None, true));
        assert!(offers(Some("0.1.0"), true));
        // Newer: never put back, with or without another protocol.
        for proto in [false, true] {
            let newer = version_action(Some("0.2.0"), proto, "0.1.0");
            assert_eq!(newer, RemoteAction::UpdateApp { remote: "0.2.0".into() });
            assert_eq!(
                newer.note("0.1.0").as_deref(),
                Some("원격 백엔드(v0.2.0)가 이 앱(v0.1.0)보다 새 버전이에요. 앱을 업데이트해 주세요.")
            );
        }
        let odd = version_action(Some("0.2.0-dev"), false, "0.1.0");
        assert!(!odd.updates_remote() && matches!(odd, RemoteAction::Incomparable { .. }));
    }

    #[test]
    fn os_display_label_formats_known_and_unknown() {
        assert_eq!(os_display_label("linux"), "Linux");
        assert_eq!(os_display_label("Darwin"), "macOS");
        assert_eq!(os_display_label("macos"), "macOS");
        assert_eq!(os_display_label("WINDOWS"), "Windows");
        assert_eq!(os_display_label(""), "알 수 없음");
        assert_eq!(os_display_label("freebsd"), "freebsd");
    }
}
