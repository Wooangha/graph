//! Top toolbar, resizable right sidebar, overview, node/group settings, and multi-select panel.

use gpui::{
    Anchor, AnyElement, ClickEvent, Context, CursorStyle, FontWeight, MouseButton, MouseDownEvent, ScrollHandle,
    SharedString, Window, anchored, deferred, div, point, prelude::*, px, relative, rgb,
};

use crate::model::{GroupKind, LimitKind, Runtime};
use std::rc::Rc;

use crate::codex_limits::{self, LimitResets};
use crate::quota::{self, QuotaInfo};
use crate::quota_ahead;
use crate::runtime::{JoinedMessages, Status, Usage};

use super::claude_ui;
use super::components::{
    OneLine, PARTIAL_COST_TIP, card, chip, cost_label, dot, ghost, icon_button, limit_meter, meta_text, meter_color,
    section_label, setting, status_pill, summed_usage, tab_button, tip, toggle_line, toggle_row, usage_breakdown,
};
use super::defaults_ui::{
    Field, Scope, Shown, agy_effort, canvas_model_text, runtime_defaults, shown_default, source_text,
};
use super::limits_ui::{
    bumped_running, cap_text, finite_cap, near_cap, spawn_hint, toggled_running, unlimited_advice, unlimited_tip,
};
use super::palette::pretty_key;
use super::shortcuts;
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, FAINT, FS_BODY_SM, FS_META, FS_TITLE, GREEN, MUTED, PANEL, PURPLE, RAISED, RED,
    SIDEBAR_DEFAULT_W, TEXT, alpha, fmt_tokens, folder_name, preview, status_color,
};
use super::title_bar;
use super::update_check::{SETTINGS_CARDS, SettingsCard};
use super::{
    DeleteSelected, Drag, GraphEditor, NewProject, OpenPalette, OpenProject, OverviewTab, SaveProject, ShowShortcuts,
    StopAll, Tab, ToggleNav, ToggleTerminal, ToolbarMenu,
};

thread_local! {
    /// The node settings tab's "고급" section is expanded. UI-only, shared by every node, not saved.
    static SETTINGS_ADVANCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Scroll position of the settings tab and the node or group (`true` = group) it belongs to.
    static SETTINGS_SCROLL: std::cell::RefCell<Option<((bool, u64), ScrollHandle)>> =
        const { std::cell::RefCell::new(None) };
    /// The confirmation bar on screen and since when: a click that comes too soon after it
    /// appeared was not meant for it.
    static CONFIRM_SHOWN: std::cell::Cell<Option<(Confirm, std::time::Instant)>> =
        const { std::cell::Cell::new(None) };
}

/// How long a confirmation bar is on screen before its button counts. The bar can appear right
/// under the pointer (the button that opened it moves away), and a quick second click must not
/// confirm what was not read.
const CONFIRM_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether a click on a confirmation's button confirms: not the second click of a double click,
/// and not one that comes before the bar could be read.
fn confirm_click_counts(click_count: usize, shown_for: std::time::Duration) -> bool {
    click_count <= 1 && shown_for >= CONFIRM_SETTLE
}

/// The settings tab's scroll handle for a node or group; another owner starts at the top. Its
/// fields keep their caret line in view through it while they are edited.
fn settings_scroll(owner: (bool, u64)) -> ScrollHandle {
    SETTINGS_SCROLL.with_borrow_mut(|slot| match slot {
        Some((id, handle)) if *id == owner => handle.clone(),
        _ => slot.insert((owner, ScrollHandle::new())).1.clone(),
    })
}

#[derive(Default)]
pub(super) struct ModelListWaits(std::collections::HashSet<Runtime>);

impl ModelListWaits {
    fn begin(&mut self, rt: Runtime) -> bool {
        rt != Runtime::ClaudeCli && self.0.insert(rt)
    }

    fn finish(&mut self, rt: Runtime) {
        self.0.remove(&rt);
    }
}

pub(super) fn loading_efforts(rt: Runtime, model: &str) -> Vec<&'static str> {
    if rt == Runtime::Agy && !model.is_empty() { Vec::new() } else { crate::capabilities::effort_options(rt).to_vec() }
}

impl GraphEditor {
    // ---- toolbar ----

    pub(super) fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (turns, max, running) = {
            let s = self.runtime.lock();
            let running = s.nodes.values().filter(|n| n.status == Status::Running).count();
            (s.total_turns, s.max_total_turns, running)
        };
        let no_ws = self.graph.workspace.trim().is_empty();
        let ws_tip = if no_ws {
            "작업 폴더를 고르세요".to_string()
        } else {
            format!("작업 폴더: {}\n클릭해서 바꾸기", self.graph.workspace.trim())
        };
        let active_name = self.active_graph_name();
        let menu = self.toolbar_menu;
        // Which machine this is, impossible to miss. Clicking it offers reconnect, edit, leave.
        let remote_badge = self.machine(&self.active_machine).filter(|m| !m.is_local()).map(|m| {
            let ok = m.connected();
            let color = if ok { BLUE } else { RED };
            let id = m.id.clone();
            let (id_retry, id_edit, id_off) = (id.clone(), id.clone(), id.clone());
            let popup = (menu == Some(ToolbarMenu::Remote)).then(|| {
                let items = toolbar_menu_panel("remote-menu", cx)
                    .child(menu_item("rm-reconnect").child(div().flex_1().child("지금 다시 연결")).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toolbar_menu = None;
                            this.reconnect_now(id_retry.clone(), cx);
                        }),
                    ))
                    .child(menu_item("rm-edit").child(div().flex_1().child("머신 설정…")).on_click(cx.listener(
                        move |this, _: &ClickEvent, w, cx| {
                            this.toolbar_menu = None;
                            this.open_machine_dialog(Some(id_edit.clone()), w, cx);
                        },
                    )))
                    .child(menu_sep())
                    .child(menu_item("rm-home").child(div().flex_1().child("이 PC로 돌아가기")).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.toolbar_menu = None;
                            this.open_graph(crate::machines::MachineId::Local, None, cx);
                        },
                    )))
                    .child(menu_item("rm-off").child(div().flex_1().text_color(rgb(RED)).child("연결 끊기")).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toolbar_menu = None;
                            this.disconnect_machine(id_off.clone(), cx);
                        }),
                    ));
                deferred(
                    anchored().anchor(Anchor::TopLeft).offset(point(px(0.), px(26.))).snap_to_window().child(items),
                )
            });
            div()
                .flex_none()
                .relative()
                .child(
                    div()
                        .id("remote-badge")
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py(px(1.))
                        .rounded_full()
                        .bg(alpha(color, 0x22))
                        .border_1()
                        .border_color(alpha(color, 0x88))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(color))
                        .cursor_pointer()
                        .child(format!("⇄ SSH · {}", m.label()))
                        .when(!ok, |d| d.child("· 끊김"))
                        // Latency only once it is noticeable.
                        .children(m.rtt_ms.filter(|&ms| ok && ms >= 300).map(|ms| {
                            div()
                                .font_weight(FontWeight::NORMAL)
                                .text_color(rgb(super::machines_ui::rtt_color(ms)))
                                .child(format!("{ms}ms"))
                        }))
                        .child("▾")
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_toolbar_menu(ToolbarMenu::Remote, cx)
                            }),
                        ),
                )
                .child(div().absolute().top_0().left_0().children(popup))
        });
        let sep = || div().flex_none().w(px(1.)).h(px(18.)).bg(rgb(BORDER));

        // "+ 추가" dropdown: one entry per runtime, then the two group kinds.
        let add_menu = (menu == Some(ToolbarMenu::Add)).then(|| {
            let mut items = toolbar_menu_panel("add-menu", cx);
            for rt in Runtime::ALL {
                let missing = self.unavailable_runtime(rt).is_some();
                items = items.child(
                    menu_item(SharedString::from(format!("add-{}", rt.label())))
                        .child(dot(rt.color(), 7.5))
                        .child(div().flex_1().child(format!("{} 에이전트", rt.label())))
                        .when(missing, |d| d.child(div().text_xs().text_color(rgb(RED)).child("미설치")))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toolbar_menu = None;
                            if missing {
                                this.show_runtime_help(rt, cx);
                            } else {
                                this.add_agent(rt, cx);
                            }
                        })),
                );
            }
            items = items.child(menu_sep());
            for (kind, icon, label, hint) in [
                (GroupKind::Array, "▦", "Array 그룹", "인원 고정"),
                (GroupKind::Vector, "▤", "Vector 그룹", "멤버가 멤버를 추가"),
            ] {
                items = items.child(
                    menu_item(SharedString::from(format!("add-group-{label}")))
                        .child(div().w(px(8.)).text_color(rgb(PURPLE)).child(icon))
                        .child(div().flex_1().child(label))
                        .child(div().text_xs().text_color(rgb(FAINT)).child(hint))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toolbar_menu = None;
                            this.add_group(kind, cx)
                        })),
                );
            }
            deferred(anchored().anchor(Anchor::TopLeft).offset(point(px(0.), px(34.))).snap_to_window().child(items))
        });

        // "⋯" dropdown: things used now and then.
        let more_menu = (menu == Some(ToolbarMenu::More)).then(|| {
            let entry = |id: &'static str, label: &'static str, key: &str| {
                menu_item(id)
                    .child(div().flex_1().child(label))
                    .child(div().text_xs().text_color(rgb(FAINT)).child(pretty_key(key)))
            };
            let items = toolbar_menu_panel("more-menu", cx)
                .child(entry("m-new", "새 그래프", "secondary-n").on_click(cx.listener(
                    |this, _: &ClickEvent, w, cx| {
                        this.toolbar_menu = None;
                        this.new_project(&NewProject, w, cx)
                    },
                )))
                .child(entry("m-open", "파일에서 열기…", "secondary-o").on_click(cx.listener(
                    |this, _: &ClickEvent, w, cx| {
                        this.toolbar_menu = None;
                        this.open(&OpenProject, w, cx)
                    },
                )))
                .child(entry("m-save", "파일로 내보내기…", "secondary-s").on_click(cx.listener(
                    |this, _: &ClickEvent, w, cx| {
                        this.toolbar_menu = None;
                        this.save(&SaveProject, w, cx)
                    },
                )))
                .child(menu_sep())
                .child(entry("m-timeline", "타임라인", "").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toolbar_menu = None;
                    this.open_overview_tab(OverviewTab::Timeline, cx)
                })))
                .child(entry("m-settings", "그래프 설정", "").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toolbar_menu = None;
                    this.open_overview_tab(OverviewTab::Settings, cx)
                })))
                .child(entry("m-keys", "단축키", "?").on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.toolbar_menu = None;
                    this.show_shortcuts(&ShowShortcuts, w, cx)
                })));
            deferred(anchored().anchor(Anchor::TopRight).offset(point(px(0.), px(34.))).snap_to_window().child(items))
        });

        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost("toggle-nav")
                    .flex_none()
                    .px_2()
                    .when(self.nav_open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .child("☰")
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.toggle_nav(&ToggleNav, w, cx))),
            )
            .child(
                div().flex_none().flex().items_center().gap_2().whitespace_nowrap().children(remote_badge).child(
                    div()
                        .max_w(px(260.))
                        .overflow_hidden()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .child(active_name),
                ),
            )
            // The folder is a tooltip on its icon; only a missing folder is spelled out.
            .child(
                ghost("workspace")
                    .flex_none()
                    .px_2()
                    .whitespace_nowrap()
                    .text_size(px(FS_BODY_SM))
                    .tooltip(tip(ws_tip))
                    .child(div().text_color(rgb(FAINT)).child("📁"))
                    .when(no_ws, |d| d.child(div().text_color(rgb(AMBER)).child("폴더 선택")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_folder(None, cx))),
            )
            .child(sep())
            .child(
                div()
                    .flex_none()
                    .relative()
                    .child(
                        ghost("add-menu-btn")
                            .whitespace_nowrap()
                            .bg(if menu == Some(ToolbarMenu::Add) { rgb(RAISED) } else { alpha(ACCENT, 0x22) })
                            .text_color(rgb(TEXT))
                            .child("+ 추가")
                            .child(div().text_xs().text_color(rgb(FAINT)).child("▾"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_toolbar_menu(ToolbarMenu::Add, cx)
                            })),
                    )
                    .children(add_menu),
            )
            .child(title_bar::drag_area(window));

        // The graph-wide turn count only matters near its cap.
        let turns_warn = (max > 0 && near_cap(u64::from(turns), max)).then(|| {
            let c = meter_color(turns as f64 / max as f64);
            div()
                .id("turns-warn")
                .flex_none()
                .whitespace_nowrap()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(alpha(c, 0x1e))
                .text_size(px(FS_META))
                .text_color(rgb(c))
                .child(format!("턴 {turns}/{max}"))
                .tooltip(tip("그래프 전체 턴 한도에 가까워요. 한도에 닿으면 새 턴이 시작되지 않아요."))
        });
        // Running count and stop-all as one control; idle, only a faint ■ stays (Ctrl+. works always).
        let stop_all = ghost("stop-all")
            .flex_none()
            .whitespace_nowrap()
            .tooltip(tip(format!("모든 에이전트 정지 ({})", pretty_key("secondary-."))))
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.stop_all(&StopAll, w, cx)));
        let run_control = if running > 0 {
            div()
                .flex_none()
                .flex()
                .items_center()
                .rounded_lg()
                .border_1()
                .border_color(alpha(ACCENT, 0x66))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .whitespace_nowrap()
                        .text_size(px(FS_BODY_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(ACCENT))
                        .child(dot(ACCENT, 6.))
                        .child(format!("{running} 실행 중")),
                )
                .child(div().w(px(1.)).h(px(16.)).bg(alpha(ACCENT, 0x55)))
                .child(stop_all.rounded_l_none().text_color(rgb(RED)).child("■ 정지"))
        } else {
            div().flex_none().child(stop_all.px_2().text_color(rgb(FAINT)).child("■"))
        };
        // A week that runs out before it resets at this pace (quota-routing spec 6); nothing otherwise.
        let week_chips: Vec<_> = self
            .weekly_runs_out(quota::now_secs())
            .into_iter()
            .map(|(rt, used)| {
                div()
                    .id(SharedString::from(format!("week-chip-{}", rt.label())))
                    .flex_none()
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .bg(alpha(AMBER, 0x1e))
                    .text_size(px(FS_META))
                    .text_color(rgb(AMBER))
                    .cursor_pointer()
                    .child(format!("{} 주간 {used:.0}%", rt.label()))
                    .tooltip(tip("이 속도면 초기화 전에 바닥나요. 눌러서 사용량 보기"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_overview_tab(OverviewTab::Usage, cx)))
            })
            .collect();
        let right = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .children(week_chips)
            .children(turns_warn)
            .child(self.render_inbox_button(window, cx))
            .child(
                ghost("palette-btn")
                    .flex_none()
                    .px_2()
                    .tooltip(tip(format!("찾기 ({})", pretty_key("secondary-k"))))
                    .child("🔍")
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.open_palette(&OpenPalette, w, cx))),
            )
            .child(
                ghost("terminal-btn")
                    .flex_none()
                    .px_2()
                    .whitespace_nowrap()
                    .tooltip(tip(format!("터미널 ({})", pretty_key(shortcuts::TERMINAL_KEY))))
                    .when(self.terminal_open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .child(">_")
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.toggle_terminal(&ToggleTerminal, w, cx))),
            )
            .child(
                div()
                    .flex_none()
                    .relative()
                    .child(
                        ghost("more-menu-btn")
                            .px_2()
                            .when(menu == Some(ToolbarMenu::More), |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .child("⋯")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_toolbar_menu(ToolbarMenu::More, cx)
                            })),
                    )
                    .child(div().absolute().top_0().right_0().children(more_menu)),
            )
            .child(run_control);

        let (start, end) = title_bar::insets(window);
        div()
            .w_full()
            .h(px(title_bar::BAR_H))
            .flex_none()
            .pl(px(start + 8.))
            .pr(px(end + 8.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(left)
            .child(right)
    }

    pub(super) fn toggle_toolbar_menu(&mut self, which: ToolbarMenu, cx: &mut Context<Self>) {
        let key = match which {
            ToolbarMenu::Add => "add-menu",
            ToolbarMenu::More => "more-menu",
            ToolbarMenu::Remote => "remote-menu",
            ToolbarMenu::NodeMore => "node-more-menu",
            ToolbarMenu::NavAdd => "nav-add-menu",
        };
        if self.just_dismissed(key) {
            return;
        }
        self.toolbar_menu = if self.toolbar_menu == Some(which) { None } else { Some(which) };
        cx.notify();
    }

    /// Shows the overview side panel on `tab` (deselecting so the panel is visible).
    pub(super) fn open_overview_tab(&mut self, tab: OverviewTab, cx: &mut Context<Self>) {
        self.selected = None;
        self.multi.clear();
        self.overview_tab = tab;
        cx.notify();
    }

    // ---- sidebar shell + drag resize handle ----

    pub(super) fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let body: Vec<AnyElement> = if !self.multi.is_empty() {
            let mut names: Vec<String> = self
                .multi
                .iter()
                .filter_map(|id| {
                    self.graph
                        .group(*id)
                        .map(|g| format!("▦ {}", g.name))
                        .or_else(|| self.graph.node(*id).map(|n| n.name.clone()))
                })
                .collect();
            names.sort();
            let count = self.multi.len();
            vec![
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(format!("{count}개 선택됨")),
                    )
                    .child(div().text_sm().text_color(rgb(MUTED)).child(names.join(", ")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .child("선택한 것 중 아무거나 끌면 함께 움직여요. Shift+클릭으로 넣거나 빼요."),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                ghost("multi-stop")
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .child("■  모두 중지")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        let mut ids = Vec::new();
                                        for id in &this.multi {
                                            match this.graph.group(*id) {
                                                Some(g) => ids.extend(g.members.iter().copied()),
                                                None => ids.push(*id),
                                            }
                                        }
                                        for id in ids {
                                            this.runtime.stop_node(id);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                ghost("multi-del")
                                    .border_1()
                                    .border_color(alpha(RED, 0x66))
                                    .text_color(rgb(RED))
                                    .child(format!("{count}개 삭제"))
                                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                                        this.delete_selected(&DeleteSelected, w, cx)
                                    })),
                            )
                            .child(ghost("multi-clear").child("선택 해제").on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.multi.clear();
                                    cx.notify();
                                },
                            ))),
                    )
                    .into_any_element(),
            ]
        } else if let Some(gid) = self.selected.filter(|id| self.graph.group(*id).is_some()) {
            self.render_group_panel(gid, cx)
        } else {
            match self.selected.filter(|id| self.graph.node(*id).is_some()) {
                Some(id) => self.render_node_panel(id, cx),
                None => {
                    // Again after a while: the toolbar's week chip goes by it.
                    let old = |q: &super::QuotaView| quota::now_secs() - q.received_at > QUOTA_STALE_SECS;
                    if self.shown_quota().is_none_or(old) && !self.quota_loading_here() {
                        self.refresh_quota(cx);
                    }
                    self.render_root_panel(cx)
                }
            }
        };

        let resizing = matches!(self.drag, Drag::ResizeSidebar { .. });
        let resize_handle = div()
            .id("sidebar-resize")
            .w(px(6.))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(PANEL))
            .cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if e.click_count >= 2 {
                        this.sidebar_width = SIDEBAR_DEFAULT_W;
                        this.drag = Drag::None;
                    } else {
                        this.drag = Drag::ResizeSidebar { start_x: e.position.x, start_width: this.sidebar_width };
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(if resizing { 2. } else { 1. }))
                    .h_full()
                    .bg(if resizing { rgb(ACCENT) } else { rgb(BORDER) })
                    .hover(|s| s.w(px(2.)).bg(rgb(ACCENT))),
            );

        div()
            .flex_none()
            .h_full()
            .flex()
            .child(resize_handle)
            .child(div().w(px(self.sidebar_width)).flex_none().h_full().flex().flex_col().bg(rgb(PANEL)).children(body))
    }

    // ---- root panel (overview + timeline) ----

    fn render_root_panel(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let open_reqs = self.runtime.lock().requests.values().filter(|r| r.open).count();
        let tabs: [(OverviewTab, &'static str, SharedString); 4] = [
            (OverviewTab::Overview, "root-overview", "개요".into()),
            (
                OverviewTab::Timeline,
                "root-timeline",
                if open_reqs > 0 { format!("타임라인 {open_reqs}").into() } else { "타임라인".into() },
            ),
            (OverviewTab::Usage, "root-usage", "사용량".into()),
            (OverviewTab::Settings, "root-settings", "설정".into()),
        ];
        let mut header = div().flex_none().px_4().pt_3().flex().gap_4().border_b_1().border_color(rgb(BORDER));
        for (tab, id, label) in tabs {
            header = header.child(tab_button(id, label, self.overview_tab == tab).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.overview_tab = tab;
                    cx.notify();
                },
            )));
        }
        let body = match self.overview_tab {
            OverviewTab::Timeline => self.render_timeline(cx).into_any_element(),
            tab => self.render_overview(tab, cx).into_any_element(),
        };
        vec![header.into_any_element(), body]
    }

    fn render_overview(&self, tab: OverviewTab, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quota_card = self.render_account_quota(cx);
        let templates_card = self.render_templates_card(cx);
        let health_card = self.render_health_card(cx);
        let group_rows: Vec<_> = self
            .graph
            .groups
            .iter()
            .map(|g| {
                let gid = g.id;
                div()
                    .id(("group-row", gid))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_2()
                    .rounded_lg()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)))
                    .child(div().text_color(rgb(PURPLE)).child(if g.kind == GroupKind::Array { "▦" } else { "▤" }))
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(g.name.clone()))
                    .child(div().text_xs().text_color(rgb(FAINT)).child(format!(
                        "{} · {}명",
                        g.kind.label(),
                        g.members.len()
                    )))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(Some(gid), cx)))
            })
            .collect();
        let l = self.graph.limits;
        let total_used = self.runtime.lock().total_turns;
        let limit_specs = [
            ("에이전트 수", "보관되지 않은 에이전트 전체", LimitKind::Nodes),
            ("자식 수", "한 에이전트가 만든 살아있는 자식", LimitKind::Children),
            ("생성 깊이", "자식의 자식… 몇 단계까지", LimitKind::Depth),
            ("전체 턴", "사용자 메시지 하나당 그래프 전체 턴", LimitKind::TotalTurns),
        ];
        let limit_rows: Vec<_> = limit_specs
            .into_iter()
            .enumerate()
            .map(|(idx, (label, hint, kind))| {
                let on = l.is_unlimited(kind);
                let step = if kind == LimitKind::TotalTurns { 10 } else { 1 };
                let bump = move |this: &mut Self, delta: i64, cx: &mut Context<Self>| {
                    let value = super::limits_ui::bumped_limit(&this.graph.limits, kind, delta);
                    this.graph.limits.set_value(kind, value);
                    this.sync();
                    cx.notify();
                };
                let controls = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!on, |d| {
                        d.child(
                            chip(("lim-dec", idx), "−", false)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| bump(this, -step, cx))),
                        )
                        .child(
                            div()
                                .w(px(36.))
                                .flex()
                                .justify_center()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(l.get(kind).to_string()),
                        )
                        .child(
                            chip(("lim-inc", idx), "+", false)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| bump(this, step, cx))),
                        )
                    })
                    .child(
                        chip(("lim-unlimited", idx), "제한 없음", on)
                            .whitespace_nowrap()
                            .tooltip(tip(unlimited_tip(
                                on,
                                l.restore_value(kind),
                                (kind == LimitKind::TotalTurns).then_some(total_used),
                            )))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.graph.limits.set_unlimited(kind, !on);
                                this.sync();
                                cx.notify();
                            })),
                    );
                div().w_full().flex().flex_col().gap_2().child(super::limits_ui::limit_row(label, hint, controls)).when(
                    kind == LimitKind::TotalTurns,
                    |d| {
                        d.children(unlimited_advice(&self.graph).map(|text| {
                            div().w_full().text_xs().line_height(relative(1.45)).text_color(rgb(AMBER)).child(text)
                        }))
                    },
                )
            })
            .collect();
        let mut default_rows = div().flex().flex_col().gap_2();
        for rt in Runtime::ALL {
            let current = self.graph.default_models.get(&rt).cloned().unwrap_or_default();
            let current_effort = self.graph.default_efforts.get(&rt).cloned().unwrap_or_default();
            let (cli, names) = (runtime_defaults(self.health.as_ref(), rt), self.model_names(rt));
            let shown = |graph: &str, field| {
                shown_default(
                    Scope::Project,
                    rt,
                    "",
                    graph,
                    cli,
                    field,
                    &names,
                    self.claude_models().unwrap_or_default(),
                )
            };
            let defaults = FieldDefaults {
                scope: Scope::Project,
                project_model: current.clone(),
                model: shown(&current, Field::Model),
                effort: shown(&current_effort, Field::Effort),
            };
            let (model, effort) = self.model_effort_dropdowns(
                &format!("dm-{}", rt.label()),
                rt,
                &current,
                &current_effort,
                defaults,
                Rc::new(move |this, v, cx| this.set_default_model(rt, v, cx)),
                Rc::new(move |this, v, cx| this.set_default_effort(rt, v, cx)),
                cx,
            );
            default_rows = default_rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dot(rt.color(), 7.5))
                    .child(
                        div()
                            .w(px(84.))
                            .flex_none()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(TEXT))
                            .child(rt.label()),
                    )
                    .child(div().flex_1().min_w_0().child(model))
                    .child(div().w(px(118.)).flex_none().child(effort)),
            );
        }
        let line = |s: &str| div().text_sm().line_height(relative(1.5)).text_color(rgb(MUTED)).child(s.to_string());
        let scroll = div().id("overview").flex_1().min_h_0().overflow_y_scroll().p_4().flex().flex_col().gap_4();
        match tab {
            OverviewTab::Usage => scroll.child(self.render_usage_card()).child(quota_card),
            OverviewTab::Settings => {
                let mut default_card = Some(
                    div().flex().flex_col().gap_2().child(section_label("기본 모델")).child(
                        card()
                            .gap_3()
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(relative(1.45))
                                    .text_color(rgb(MUTED))
                                    .child(
                                        "에이전트 설정에서 모델을 '기본값'으로 두면 여기서 고른 모델을 써요. 여기도 비워 두면 각 CLI 설정을 따르고, Codex 모델만 앱 기본값을 써요.",
                                    ),
                            )
                            .child(default_rows),
                    ),
                );
                let mut limits_card = Some(limit_rows);
                // In `SETTINGS_CARDS`' order, which scrolling to 앱 업데이트 counts.
                let first = SETTINGS_CARDS.map(|c| match c {
                    SettingsCard::DefaultModel => default_card.take().map(IntoElement::into_any_element),
                    SettingsCard::Limits => limits_card.take().map(|rows| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(section_label("한도와 예산"))
                            .child(
                                card()
                                    .gap_3()
                                    .children(rows)
                                    .children(self.render_standin_settings(cx))
                                    .child(self.render_budget_rows(cx)),
                            )
                            .into_any_element()
                    }),
                    SettingsCard::Notify => Some(self.render_notify_card(cx)),
                    SettingsCard::Update => Some(self.render_update_card(cx)),
                });
                scroll
                    .track_scroll(&self.update.scroll)
                    .children(first.into_iter().flatten())
                    .child(self.render_backend_card(cx))
                    .children(self.render_confirm(Confirm::ShutdownBackend, cx))
                    .children(self.render_remote_backend_card(cx))
                    .child(self.render_phone_card(cx))
                    .child(self.render_local_remote_access_card(cx))
                    .child(health_card)
                    .child(templates_card)
                    .children(self.render_confirm(Confirm::ResetAllSessions, cx))
                    .children(self.render_confirm(Confirm::ClearAttachments, cx))
                    .child(
                        div().flex().flex_col().gap_2().child(section_label("정리")).child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    ghost("reset-all")
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .child("모든 세션 초기화")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.confirm = Some(Confirm::ResetAllSessions);
                                            // The bar shows above this row: the whole of it in view.
                                            this.update.scroll.scroll_to_bottom();
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    ghost("clear-reqs")
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .child("끝난 요청 정리")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.runtime.clear_completed_requests();
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    ghost("clear-attachments")
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .child(format!(
                                            "첨부 폴더 비우기 ({})",
                                            crate::attachments::format_size(self.attachments_usage())
                                        ))
                                        .tooltip(tip(format!(
                                            "이 PC의 {}에 있는 보낸 첨부의 복사본",
                                            crate::attachments::attachments_dir().display()
                                        )))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.attach_usage.set(None);
                                            if let Err(why) = this.attachments_clear_target() {
                                                this.notice(why);
                                            } else if this.attachments_usage() == 0 {
                                                this.notice("첨부 폴더가 비어 있어요.");
                                            } else {
                                                this.confirm = Some(Confirm::ClearAttachments);
                                                this.update.scroll.scroll_to_bottom();
                                            }
                                            cx.notify();
                                        })),
                                ),
                        ),
                    )
            }
            _ => {
                let empty = self.graph.nodes.is_empty();
                let help_open = self.help_open || empty;
                let glance = self.render_glance(cx);
                let groups = (!group_rows.is_empty())
                    .then(|| div().flex().flex_col().gap_1().child(section_label("그룹")).children(group_rows));
                scroll
                    // An empty graph: start from a template, or add agents from the toolbar.
                    .when(empty, |d| d.child(templates_card))
                    .when(!empty, |d| d.child(glance))
                    .children(groups)
                    .child(
                        card()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("help-toggle")
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child("사용법"))
                                    .child(div().text_xs().text_color(rgb(FAINT)).child(if help_open { "접기" } else { "펼치기" }))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.help_open = !this.help_open;
                                        cx.notify();
                                    })),
                            )
                            .when(help_open, |d| {
                                d.child(line("노드 하나가 에이전트 하나예요. 연결된 에이전트끼리 메시지를 주고받아요."))
                                    .child(line("a → b 연결이면 a만 b에게 요청하고, b는 답장만 해요. 오른쪽 점에서 왼쪽 점으로 끌어 연결해요."))
                                    .child(line("노드를 누르면 실시간 활동과 채팅창이 열려요. 아무 노드에나 말할 수 있어요."))
                                    .child(line("그룹은 밖에서 보면 노드 하나예요. 리더(★)만 밖과 주고받고, 멤버끼리는 자유롭게 대화해요."))
                                    .child(line(&format!("앱을 닫아도 에이전트는 백엔드에서 계속 돌아요. {}로 무엇이든 찾고, ?로 단축키를 볼 수 있어요.", pretty_key("secondary-k"))))
                            }),
                    )
            }
        }
    }

    /// The backend card's 동시 실행 (`max_running`): per CLI, how many turns run at once over every
    /// graph of the backend. Where the usage tab's `동시 실행 수를 줄이면 천천히 써요` leads
    /// (quota-routing spec 6).
    fn render_max_running(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let limits = self.backend_settings.max_running;
        let on_click = |rt: Runtime, next: Option<u32>| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| this.set_max_running(rt, next, cx))
        };
        let rows: Vec<_> = Runtime::ALL
            .into_iter()
            .enumerate()
            .map(|(idx, rt)| {
                let current = limits.of(rt);
                let set = |next: Option<u32>| on_click(rt, next);
                let stepper = current.map(|n| {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(chip(("run-dec", idx), "−", false).on_click(set(bumped_running(current, -1))))
                        .child(
                            div()
                                .w(px(28.))
                                .flex()
                                .justify_center()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(n.to_string()),
                        )
                        .child(chip(("run-inc", idx), "+", false).on_click(set(bumped_running(current, 1))))
                });
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dot(rt.color(), 7.))
                    .child(div().w(px(96.)).text_sm().text_color(rgb(TEXT)).child(rt.label()))
                    .child(div().flex_1())
                    .children(stepper)
                    .child(
                        chip(("run-unlimited", idx), "제한 없음", current.is_none())
                            .whitespace_nowrap()
                            .on_click(set(toggled_running(current))),
                    )
            })
            .collect();
        div()
            .id("max-running")
            .flex()
            .flex_col()
            .gap_1p5()
            .child(div().text_sm().text_color(rgb(TEXT)).child("CLI별 동시 실행"))
            .child(div().text_xs().line_height(relative(1.45)).text_color(rgb(MUTED)).child(
                "이 백엔드의 모든 그래프를 합쳐 한 번에 도는 턴 수예요. 줄이면 한도를 천천히 써요. 넘는 일은 차례를 기다려요.",
            ))
            .children(rows)
    }

    /// The backend this window shows: where it runs, and what happens after a restart.
    fn render_backend_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let m = self.machine(&self.active_machine);
        let connected = m.is_some_and(|m| m.connected()) && self.runtime.binding().is_none_or(|x| x.is_connected());
        let is_remote = m.is_some_and(|m| !m.is_local());
        let where_ = match m.filter(|m| !m.is_local()) {
            Some(m) => format!("원격 PC · {}", m.label()),
            None => "이 PC".to_string(),
        };
        let auto = self.backend_settings.auto_resume;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("백엔드"))
            .child(
                card()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(dot(if connected { GREEN } else { RED }, 7.))
                            .child(div().text_sm().text_color(rgb(TEXT)).child(where_))
                            .child(div().flex_1())
                            .child(div().text_xs().text_color(rgb(FAINT)).child(if connected {
                                "연결됨"
                            } else {
                                "다시 연결 중…"
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(relative(1.45))
                            .text_color(rgb(MUTED))
                            .child("앱을 닫아도 에이전트는 백엔드에서 계속 돌아요."),
                    )
                    .child(
                        toggle_row(
                            "auto-resume",
                            "재시작 후 자동으로 이어서 진행",
                            if auto {
                                "백엔드가 다시 켜지면 멈췄던 작업을 바로 이어서 실행해요.".to_string()
                            } else {
                                "꺼짐: 멈췄던 작업은 캔버스 아래에서 이어서 할지 고를 수 있어요.".to_string()
                            },
                            auto,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_auto_resume(!auto, cx))),
                    )
                    .child(self.render_max_running(cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .when(is_remote, |d| {
                                d.child(
                                    ghost("backend-home")
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .child("이 PC 백엔드로 돌아가기")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.open_graph(crate::machines::MachineId::Local, None, cx);
                                        })),
                                )
                            })
                            .child(
                                ghost("backend-quit")
                                    .border_1()
                                    .border_color(alpha(RED, 0x66))
                                    .text_color(rgb(RED))
                                    .child(if is_remote {
                                        "원격 백엔드 종료"
                                    } else {
                                        "백엔드 종료 (에이전트도 멈춤)"
                                    })
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.confirm = Some(Confirm::ShutdownBackend);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Turn and agent budgets with meters, plus tokens and cost per runtime and per agent.
    fn render_usage_card(&self) -> impl IntoElement + use<> {
        struct Row {
            id: u64,
            name: String,
            runtime: Runtime,
            usage: Usage,
            turns: u32,
            max_turns: u32,
            /// `Claude로 대신: 3턴, $1.20` (quota-routing spec 5.3).
            standin: Vec<String>,
        }
        let (total_turns, max_turns, open_reqs, total_reqs, rows) = {
            let s = self.runtime.lock();
            let rows: Vec<Row> = self
                .graph
                .nodes
                .iter()
                .filter_map(|n| {
                    let st = s.nodes.get(&n.id)?;
                    Some(Row {
                        id: n.id,
                        name: n.name.clone(),
                        runtime: n.runtime,
                        usage: st.usage,
                        turns: st.turns,
                        max_turns: n.max_turns,
                        standin: super::standin_ui::usage_lines(n.runtime, &st.usage_by_runtime),
                    })
                })
                .collect();
            let open = s.requests.values().filter(|r| r.open).count();
            // As many as the timeline has cards for (`전체`).
            let total = s.requests.len() - JoinedMessages::of(s.requests.values()).len();
            (s.total_turns, s.max_total_turns, open, total, rows)
        };
        let live = self.graph.nodes.iter().filter(|n| !n.archived).count() as u64;
        let max_nodes = finite_cap(self.graph.limits.max_nodes);

        let mut per_runtime = div().flex().flex_col().gap_1p5();
        let mut any_rt = false;
        for rt in Runtime::ALL {
            let mine: Vec<&Row> = rows.iter().filter(|r| r.runtime == rt).collect();
            if mine.is_empty() {
                continue;
            }
            let (total, cost_gaps) = summed_usage(mine.iter().map(|r| &r.usage));
            let turns: u32 = mine.iter().map(|r| r.turns).sum();
            if turns == 0 && !total.has_usage {
                continue;
            }
            any_rt = true;
            let usage = usage_breakdown(&total, cost_gaps);
            per_runtime = per_runtime.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div().flex().items_center().gap_2().child(dot(rt.color(), 7.)).child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(rt.label()),
                        ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("usage-runtime-{}", rt.label())))
                            .w_full()
                            .whitespace_normal()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("턴 {turns} · {}", usage.text))
                            .when(usage.partial_cost, |d| d.tooltip(tip(PARTIAL_COST_TIP))),
                    ),
            );
        }
        let agent_rows = rows.iter().filter(|r| r.turns > 0 || r.usage.has_usage).map(|r| {
            let model = self.graph.node(r.id).map(|n| canvas_model_text(n.runtime, &self.node_model_shown(n)).0);
            let head =
                usage_head(r.runtime, usage_name(r.name.clone()), model.map(|m| usage_model(("usage-model", r.id), m)));
            let numbers = format!(
                "{} · {}",
                cap_text("턴", u64::from(r.turns), r.max_turns),
                usage_breakdown(&r.usage, false).text
            );
            usage_row(head, std::iter::once(numbers).chain(r.standin.iter().cloned()).map(usage_line))
        });
        let any_agent = rows.iter().any(|r| r.turns > 0 || r.usage.has_usage);

        // A small stat: big number, "/ max" beside it, a thin bar, a label.
        let stat = |label: &'static str, value: u64, max: Option<u64>, sub: String| {
            let frac = max.map(|m| if m == 0 { 1.0 } else { value as f64 / m as f64 }).unwrap_or(0.);
            let color = meter_color(frac);
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .bg(rgb(BG))
                .child(div().text_xs().text_color(rgb(MUTED)).child(label))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT))
                                .child(value.to_string()),
                        )
                        .when_some(max, |d, m| d.child(div().text_xs().text_color(rgb(FAINT)).child(format!("/ {m}")))),
                )
                .when(max.is_some(), |d| {
                    d.child(
                        div()
                            .w_full()
                            .h(px(3.))
                            .rounded_full()
                            .bg(rgb(RAISED))
                            .child(div().h_full().w(relative(frac.clamp(0., 1.) as f32)).rounded_full().bg(rgb(color))),
                    )
                })
                .child(div().text_xs().text_color(rgb(FAINT)).whitespace_nowrap().child(sub))
        };
        div().flex().flex_col().gap_2().child(section_label("이 그래프")).child(
            card()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(stat("턴", u64::from(total_turns), finite_cap(max_turns), "메시지마다 새로 세요".into()))
                        .child(stat("에이전트", live, max_nodes, "살아있는 수".into()))
                        .child(stat("요청", open_reqs as u64, None, format!("진행 중 · 전체 {total_reqs}"))),
                )
                .when(any_rt, |d| {
                    d.child(div().h(px(1.)).bg(rgb(BORDER)))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(MUTED))
                                .child("런타임별 누적"),
                        )
                        .child(per_runtime)
                })
                .when(any_agent, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child("에이전트별 누적"),
                    )
                    .child(div().flex().flex_col().gap_1().children(agent_rows))
                }),
        )
    }

    /// The accounts whose weekly window runs out before it resets at this pace, and how much of it
    /// is used: from the last account check of the machine shown.
    fn weekly_runs_out(&self, now: i64) -> Vec<(Runtime, f64)> {
        let Some(shown) = self.shown_quota() else { return Vec::new() };
        // Drawn every frame: Claude's from memory only, not its file.
        let claude = self.shown_claude_quota().or_else(|| quota::claude_quota_in_memory().map(QuotaInfo::Available));
        [
            (Runtime::CodexCli, Some(shown.codex.clone())),
            (Runtime::Agy, Some(shown.agy.clone())),
            (Runtime::ClaudeCli, claude),
        ]
        .into_iter()
        .filter_map(|(rt, info)| {
            let Some(QuotaInfo::Available(q)) = info else { return None };
            let w = quota_ahead::weekly_window(&q, now).filter(|w| quota_ahead::runs_out_before_reset(w, now))?;
            Some((rt, w.used_percent))
        })
        .collect()
    }

    /// Account rate-limit windows reported by the CLIs themselves (see `crate::quota`).
    fn render_account_quota(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let now = quota::now_secs();
        let loading = || QuotaInfo::Missing("불러오는 중…".into());
        let shown = self.shown_quota();
        let (codex, agy) = match shown {
            Some(q) => (q.codex.clone(), q.agy.clone()),
            None => (loading(), loading()),
        };
        let claude = self.shown_claude_quota().unwrap_or_else(quota::claude_quota);
        // A remote machine whose backend can't read its own: these are this PC's.
        let this_pc = shown.is_some_and(|q| q.this_pc);
        let checked = shown.map(|q| quota::age_text(q.checked_at, now));

        // One window ("5시간", "주간") as a row: label and reset time, the bar, what is left.
        let tile = |label: String, used: f64, reset: Option<String>| {
            let left = (100. - used).clamp(0., 100.);
            let color = if left <= 10. {
                RED
            } else if left <= 30. {
                AMBER
            } else {
                GREEN
            };
            let unused = used <= 0. && reset.is_none();
            let label = label.replace("Claude and GPT models", "Claude·GPT").replace("Gemini Models", "Gemini");
            div()
                .flex()
                .items_center()
                .gap_3()
                .py_1()
                .child(
                    div()
                        .w(px(128.))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().text_color(rgb(TEXT)).whitespace_nowrap().overflow_hidden().child(label))
                        .child(div().text_xs().text_color(rgb(FAINT)).whitespace_nowrap().child(reset.unwrap_or_else(
                            || if unused { "아직 안 씀".to_string() } else { format!("{used:.0}% 사용") },
                        ))),
                )
                .child(div().flex_1().h(px(6.)).rounded_full().bg(rgb(RAISED)).child(
                    div().h_full().w(relative((left / 100.) as f32)).rounded_full().bg(if unused {
                        alpha(color, 0x66)
                    } else {
                        rgb(color)
                    }),
                ))
                .child(
                    div()
                        .w(px(44.))
                        .flex_none()
                        .flex()
                        .justify_end()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if unused {
                            rgb(FAINT)
                        } else if left <= 30. {
                            rgb(color)
                        } else {
                            rgb(TEXT)
                        })
                        .child(format!("{left:.0}%")),
                )
        };

        // A limit that only says how many are left: no bar, as there is no "of how many".
        let count_tile = |c: quota::LimitCount| {
            let label = c.label.replace("Claude and GPT models", "Claude·GPT").replace("Gemini Models", "Gemini");
            div()
                .flex()
                .items_center()
                .gap_3()
                .py_1()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(div().text_sm().text_color(rgb(TEXT)).whitespace_nowrap().overflow_hidden().child(label))
                        .when_some(c.resets_at, |d, at| {
                            d.child(div().text_xs().text_color(rgb(FAINT)).child(quota::reset_text(at, now)))
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if c.left == 0 { RED } else { TEXT }))
                        .child(c.left.to_string()),
                )
        };

        let section = |rt: Runtime, info: QuotaInfo, this_pc: bool| {
            let head = div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(dot(rt.color(), 7.))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(rt.label()))
                .when(this_pc, |d| d.child(div().text_xs().text_color(rgb(AMBER)).child("이 PC의 값이에요")));
            match info {
                QuotaInfo::Available(q) => {
                    let plan = q.plan.clone();
                    let warnings: Vec<_> = q
                        .windows
                        .iter()
                        .filter_map(|w| Some((w.label.clone(), quota_ahead::warning(w, now)?)))
                        .collect();
                    let several = warnings.len() > 1;
                    let warnings = warnings.into_iter().map(move |(label, text)| {
                        div().text_xs().text_color(rgb(AMBER)).child(if several {
                            format!("{label} · {text}")
                        } else {
                            text
                        })
                    });
                    let used_up = codex_limits::used_up(&q.windows);
                    let counts: Vec<_> = q.counts.into_iter().map(count_tile).collect();
                    let age = q.observed_at.map(|at| format!("{} 기준", quota::age_text(at, now)));
                    let tiles: Vec<_> = q
                        .windows
                        .into_iter()
                        .map(|w| {
                            let reset = w.resets_at.map(|r| quota::reset_text(r, now));
                            tile(w.label, w.used_percent, reset)
                        })
                        .collect();
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            head.when_some(plan, |d, p| {
                                d.child(
                                    div()
                                        .px_1p5()
                                        .rounded_sm()
                                        .bg(rgb(RAISED))
                                        .text_xs()
                                        .text_color(rgb(MUTED))
                                        .child(p),
                                )
                            })
                            .child(div().flex_1())
                            .when_some(age, |d, a| d.child(div().text_xs().text_color(rgb(FAINT)).child(a))),
                        )
                        .child(div().flex().flex_col().children(tiles).children(counts))
                        .children(warnings)
                        .children(account_lines(q.note, q.resets, used_up, now))
                }
                QuotaInfo::Missing(why) => div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(head)
                    .child(div().text_xs().line_height(relative(1.45)).text_color(rgb(FAINT)).child(why)),
            }
        };
        let divider = || div().h(px(1.)).bg(rgb(BORDER));
        // Slower use is the user's call: the setting is one click away (spec 6).
        let runs_out = |info: &QuotaInfo| matches!(info, QuotaInfo::Available(q) if q.windows.iter().any(|w| quota_ahead::runs_out_before_reset(w, now)));
        let slow_down = [&codex, &agy, &claude].into_iter().any(runs_out).then(|| {
            ghost("quota-slow-down")
                .text_xs()
                .text_color(rgb(BLUE))
                .child("동시 실행 수를 줄이면 천천히 써요")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_max_running(cx)))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(section_label("계정 한도"))
                    .child(div().flex_1())
                    .when_some(checked, |d, c| {
                        d.child(div().text_xs().text_color(rgb(FAINT)).child(format!("{c} 확인")))
                    })
                    .child(
                        ghost("quota-refresh")
                            .text_xs()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .child(if self.quota_loading_here() { "확인 중…" } else { "↻ 새로고침" })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_quota(cx))),
                    ),
            )
            .child(
                card()
                    .gap_3()
                    .child(section(Runtime::CodexCli, codex, this_pc))
                    .child(divider())
                    .child(section(Runtime::Agy, agy, this_pc))
                    .child(divider())
                    .child(section(Runtime::ClaudeCli, claude, false))
                    .children(slow_down)
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .child("CLI가 알려 준 값이에요 · 모델 호출이나 한도 소모 없음"),
                    ),
            )
    }

    // ---- node panel & settings ----

    fn render_node_panel(&mut self, id: u64, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(node) = self.graph.node(id).cloned() else { return Vec::new() };
        let (status, usage, turns, session, asks) = {
            let s = self.runtime.lock();
            let (status, usage, turns, session) = s
                .nodes
                .get(&id)
                .map(|st| (st.status, st.usage, st.turns, st.session_id.clone()))
                .unwrap_or((Status::Idle, Default::default(), 0, None));
            (status, usage, turns, session, s.waits_for_user(id))
        };
        let live_children = self.graph.nodes.iter().filter(|n| n.spawned_by == Some(id) && !n.archived).count();
        let max_children = self.graph.limits.max_children;
        // One faint line of numbers; a gauge only once a limit is close.
        let mut meta = vec![cap_text("턴", u64::from(turns), node.max_turns)];
        if usage.has_usage {
            meta.push(format!("{} 토큰", fmt_tokens(usage.input_tokens + usage.output_tokens)));
            if usage.has_cost {
                meta.push(format!("${:.2}", usage.cost_usd));
            }
        }
        if node.allow_spawn && live_children > 0 {
            meta.push(cap_text("자식", live_children as u64, max_children));
        }
        let turns_near = near_cap(u64::from(turns), node.max_turns);
        let children_near = node.allow_spawn && near_cap(live_children as u64, max_children);
        let usage_tip = usage.has_usage.then(|| {
            format!("입력 {} · 출력 {} 토큰", fmt_tokens(usage.input_tokens), fmt_tokens(usage.output_tokens))
        });
        let budgets = (turns_near || children_near).then(|| {
            div()
                .flex()
                .gap_4()
                .when(turns_near, |d| d.child(limit_meter("턴", u64::from(turns), u64::from(node.max_turns)).flex_1()))
                .when(children_near, |d| {
                    d.child(limit_meter("자식 에이전트", live_children as u64, u64::from(max_children)).flex_1())
                })
        });

        let more_open = self.toolbar_menu == Some(ToolbarMenu::NodeMore);
        let more_menu = more_open.then(|| {
            let session_copy = session.clone();
            let items = toolbar_menu_panel("node-more-menu", cx)
                .child(menu_item("nm-reset").child(div().flex_1().child("새 세션")).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.toolbar_menu = None;
                        this.runtime.reset_session(id);
                        cx.notify();
                    },
                )))
                .child(
                    menu_item("nm-copy-session")
                        .child(div().flex_1().child("세션 ID 복사"))
                        .child(meta_text(session.as_deref().map(|s| preview(s, 10)).unwrap_or_else(|| "없음".into())))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toolbar_menu = None;
                            match &session_copy {
                                Some(s) => {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(s.clone()));
                                    this.notice("세션 ID를 복사했어요.");
                                }
                                None => this.notice("아직 세션이 없어요."),
                            }
                            cx.notify();
                        })),
                )
                .child(menu_sep())
                .child(
                    menu_item("nm-clear").child(div().flex_1().text_color(rgb(RED)).child("로그 지우기…")).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toolbar_menu = None;
                            this.confirm = Some(Confirm::ClearLog(id));
                            cx.notify();
                        }),
                    ),
                );
            deferred(anchored().anchor(Anchor::TopRight).offset(point(px(0.), px(26.))).snap_to_window().child(items))
        });

        let header = div()
            .flex_none()
            .px_4()
            .pt_3()
            .flex()
            .flex_col()
            .gap_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dot(node.runtime.color(), 9.))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(FS_TITLE))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(node.name.clone()),
                    )
                    .child(status_pill(status, asks))
                    .child(div().flex_1())
                    .when(status == Status::Running, |d| {
                        d.child(icon_button("stop-node", "■", "중지").tooltip(tip("이 에이전트 중지")).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.runtime.stop_node(id);
                                cx.notify();
                            }),
                        ))
                    })
                    .child(
                        div()
                            .flex_none()
                            .relative()
                            .child(
                                icon_button("node-more", "⋯", "")
                                    .tooltip(tip("새 세션 · 세션 ID 복사 · 로그 지우기"))
                                    .when(more_open, |d| d.bg(rgb(RAISED)))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.toggle_toolbar_menu(ToolbarMenu::NodeMore, cx)
                                    })),
                            )
                            .child(div().absolute().top_0().right_0().children(more_menu)),
                    )
                    .child(
                        icon_button("close-panel", "×", "")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.select(None, cx))),
                    ),
            )
            .child(
                div()
                    .id("node-meta")
                    .text_size(px(FS_META))
                    .text_color(rgb(FAINT))
                    .child(meta.join(" · "))
                    .when_some(usage_tip, |d, t| d.tooltip(tip(t))),
            )
            .children(budgets)
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(tab_button("tab-activity", "활동", self.tab == Tab::Activity).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.tab = Tab::Activity;
                            cx.notify();
                        },
                    )))
                    .child(tab_button("tab-settings", "설정", self.tab == Tab::Settings).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.tab = Tab::Settings;
                            cx.notify();
                        },
                    ))),
            );

        let body = match self.tab {
            // The team tab only exists for groups; a node falls back to its activity.
            Tab::Activity | Tab::Team => {
                let log = self.render_activity(id, cx);
                self.with_drop_zone(id, log, cx)
            }
            Tab::Settings => self.render_settings(&node, cx),
        };
        let mut out = vec![header.into_any_element()];
        out.extend(self.render_confirm(Confirm::ClearLog(id), cx));
        out.push(body);
        out
    }

    fn render_settings(&self, node: &crate::model::AgentNode, cx: &mut Context<Self>) -> AnyElement {
        let id = node.id;
        let (running, has_session) = {
            let s = self.runtime.lock();
            s.nodes.get(&id).map_or((false, false), |st| (st.status == Status::Running, st.session_id.is_some()))
        };
        let new_session_runtime = matches!(node.runtime, Runtime::CodexCli | Runtime::Agy);

        // Runtime: segmented control.
        let mut seg = div().flex().p_0p5().gap_0p5().rounded_lg().bg(rgb(BG)).border_1().border_color(rgb(BORDER));
        for rt in Runtime::ALL {
            let on = node.runtime == rt;
            seg = seg.child(
                div()
                    .id(SharedString::from(format!("rt-{}", rt.label())))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(RAISED)).font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)))
                    .when(!on, |d| d.text_color(rgb(MUTED)).hover(|s| s.text_color(rgb(TEXT))))
                    .child(dot(rt.color(), 7.5))
                    .child(rt.label())
                    .when(self.unavailable_runtime(rt).is_some(), |d| {
                        d.child(div().text_xs().text_color(rgb(RED)).child("⚠"))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.request_runtime_change(id, rt, cx))),
            );
        }

        // Model and effort: two dropdowns on one row, then what this combination is good at.
        let rt = node.runtime;
        let project_model = self.graph.default_models.get(&rt).cloned().unwrap_or_default();
        let project_effort = self.graph.default_efforts.get(&rt).cloned().unwrap_or_default();
        let (cli, names) = (self.node_cli_defaults(node), self.model_names(rt));
        let shown = |graph: &str, field| {
            shown_default(Scope::Agent, rt, "", graph, cli, field, &names, self.claude_models().unwrap_or_default())
        };
        let defaults = FieldDefaults {
            scope: Scope::Agent,
            model: shown(&project_model, Field::Model),
            effort: shown(&project_effort, Field::Effort),
            project_model,
        };
        let (model_select, effort_select) = self.model_effort_dropdowns(
            &format!("node-{id}"),
            rt,
            &node.model,
            &node.effort,
            defaults,
            Rc::new(move |this, v, cx| {
                if let Some(n) = this.graph.node_mut(id) {
                    n.model = v;
                }
                this.sync();
                cx.notify();
            }),
            Rc::new(move |this, v, cx| {
                if let Some(n) = this.graph.node_mut(id) {
                    n.effort = v;
                }
                this.sync();
                cx.notify();
            }),
            cx,
        );
        let profile = crate::capabilities::node_profile(&self.graph, node, self.node_cli_defaults(node));
        let effort_box = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(model_select))
                    .child(div().w(px(130.)).flex_none().child(effort_select)),
            )
            .child(div().text_xs().line_height(relative(1.5)).text_color(rgb(FAINT)).child(profile.one_line()));

        // Workspace.
        let own = !node.workdir.trim().is_empty();
        let workdir = self.graph.workdir_for(node);
        let workdir_missing = workdir.is_none();
        let effective =
            workdir.as_ref().map_or_else(|| "작업 폴더를 선택해 주세요".to_string(), |p| p.display().to_string());
        let workspace = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(TEXT))
                            .child(folder_name(&effective)),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child(effective.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1p5()
                    .child(chip("ws-project", "프로젝트 워크스페이스", !own).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            if let Some(n) = this.graph.node_mut(id) {
                                n.workdir.clear();
                            }
                            this.sync();
                            cx.notify();
                        },
                    )))
                    .child(
                        chip("ws-own", if own { "이 노드 전용 폴더 ✓" } else { "다른 폴더 선택…" }, own)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick_folder(Some(id), cx))),
                    )
                    .when_some(workdir.filter(|_| crate::terminal::EXTERNAL_TERMINAL), |d, workdir| {
                        d.child(chip("ws-terminal", ">_ 터미널 열기", false).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| this.open_terminal_at(workdir.display().to_string(), cx),
                        )))
                    }),
            );

        let cli = self.health.as_ref().and_then(|r| r.runtimes.iter().find(|h| h.runtime == node.runtime));
        let notes = crate::runtime::guard_notes::permission_notes(
            node.runtime,
            node.allow_shell,
            node.allow_web,
            node.no_sandbox && self.runtime.backend_has_no_sandbox(),
            cli.and_then(|h| h.guards.as_ref()),
        );
        let trust = "파일을 고치고 명령을 실행할 수 있어요 · 이 PC의 다른 그래프도 건드릴 수 있을 만큼 신뢰해야 해요";
        let permission = toggle_line(
            "perm",
            "파일 수정 · 명령 실행",
            "켜면 작업 폴더에서 파일을 만들고 고치고 명령을 실행할 수 있어요. 끄면 읽기만 해요.",
            node.allow_shell.then_some(trust).or(notes.shell_warn),
            node.allow_shell,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if let Some(n) = this.graph.node_mut(id) {
                n.allow_shell = !n.allow_shell;
            }
            this.sync();
            cx.notify();
        }));

        let web = toggle_line("perm-web", "웹 검색 · 가져오기", notes.web_explain, notes.web_warn, node.allow_web)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(n) = this.graph.node_mut(id) {
                    n.allow_web = !n.allow_web;
                }
                this.sync();
                cx.notify();
            }));

        let l = self.graph.limits;
        let spawn = toggle_line("perm-spawn", "에이전트 만들기", spawn_hint(&l), None, node.allow_spawn).on_click(
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(n) = this.graph.node_mut(id) {
                    n.allow_spawn = !n.allow_spawn;
                }
                this.sync();
                cx.notify();
            }),
        );

        let edit_graph = self.edit_graph_switch(node, cx);
        let no_sandbox = self.no_sandbox_switch(node, cx);

        let archived = node.archived;
        let archive = toggle_line(
            "archive",
            "보관",
            "일을 마친 에이전트를 멈추고 보관해요. 로그는 남고 메시지는 받지 않아요.",
            archived.then_some("보관됨 · 메시지를 받지 않아요"),
            archived,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_archived(id, !archived, cx)));

        let membership = self.graph.group_of(id).cloned().map(|g| {
            let gid = g.id;
            let leader = g.leader() == Some(id);
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(alpha(PURPLE, 0x16))
                .border_1()
                .border_color(alpha(PURPLE, 0x55))
                .child(div().text_color(rgb(PURPLE)).child("▦"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(format!(
                            "{} · {}",
                            g.name,
                            if leader { "리더" } else { "멤버" }
                        )))
                        .child(div().text_xs().text_color(rgb(MUTED)).child(if leader {
                            "밖과 주고받는 유일한 멤버"
                        } else {
                            "그룹 안에서만 대화해요"
                        })),
                )
                .when(!leader, |d| {
                    d.child(
                        chip("to-leader", "리더로", false)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.make_leader(gid, id, cx))),
                    )
                })
                .child(
                    chip("open-group", "그룹 열기", false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(Some(gid), cx))),
                )
        });
        let origin = node.spawned_by.and_then(|p| self.graph.node(p)).map(|p| {
            div()
                .text_xs()
                .text_color(rgb(PURPLE))
                .child(format!("↳ {} 이(가) 만든 에이전트 (깊이 {})", p.name, node.spawn_depth))
        });

        let scroll = settings_scroll((false, id));
        for f in &self.fields {
            f.input.update(cx, |input, _| input.reveal_caret_in(&scroll));
        }
        let last_prompt = self.fields.iter().rposition(|f| f.in_prompt);
        let (identity, limits): (Vec<_>, Vec<_>) = self
            .fields
            .iter()
            .enumerate()
            .map(|(fi, f)| {
                (f.in_prompt, {
                    let note = f.in_prompt && Some(fi) == last_prompt;
                    let capped = matches!(f.kind, super::Field::MaxTurns | super::Field::Timeout);
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(TEXT))
                                        .when(capped, |d| d.flex_none().whitespace_nowrap())
                                        .child(f.label),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(FAINT))
                                        .when(capped, |d| d.flex_1().min_w_0())
                                        .child(f.hint),
                                )
                                .when(capped, |d| {
                                    let chip_id = if f.kind == super::Field::Timeout {
                                        "node-timeout-unlimited"
                                    } else {
                                        "node-turns-unlimited"
                                    };
                                    d.child(self.cap_chip(chip_id, id, f.kind, cx))
                                }),
                        )
                        .when(!f.unlimited, |d| d.child(f.input.clone()))
                        .when(f.unlimited, |d| {
                            d.child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(FAINT))
                                    .child(super::limits_ui::unlimited_field_text(f.kind)),
                            )
                        })
                        .when(note && new_session_runtime && has_session, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(rgb(AMBER))
                                    .child("다음 턴에 바뀐 내용을 알려줘요")
                                    .child(
                                        chip(
                                            SharedString::from(format!("fresh-session-{}", f.label)),
                                            "지금 새 세션",
                                            false,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.runtime.reset_session(id);
                                                cx.notify();
                                            },
                                        )),
                                    ),
                            )
                        })
                        .when(note && !new_session_runtime && running, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(AMBER))
                                    .child("이름·역할·지시사항은 다음 턴부터 적용돼요"),
                            )
                        })
                        .children(self.field_notice(fi, cx))
                        .children(f.error.clone().map(|e| {
                            div().text_xs().line_height(relative(1.4)).text_color(rgb(RED)).child(format!("⚠ {e}"))
                        }))
                })
            })
            .partition(|(in_prompt, _)| *in_prompt);
        let identity = identity.into_iter().map(|(_, e)| e);
        let limits = limits.into_iter().map(|(_, e)| e);

        let runtime_hint =
            self.unavailable_runtime(node.runtime).and_then(super::health_ui::unavailable_hint).map(|t| {
                div()
                    .text_xs()
                    .line_height(relative(1.45))
                    .text_color(rgb(RED))
                    .child(format!("⚠ {} 사용 불가: {t}", node.runtime.label()))
            });
        let runtime_confirm = match self.confirm {
            Some(c @ Confirm::ChangeRuntime(target, _)) if target == id => self.render_confirm(c, cx),
            _ => None,
        };
        let running_note =
            running.then(|| {
                div().text_xs().line_height(relative(1.45)).text_color(rgb(AMBER)).child(
                    "실행 중이에요 · 모델·생각 강도·권한을 바꾸면 진행 중인 턴은 그대로 두고 다음 턴부터 적용돼요",
                )
            });

        // Basics, permissions, the rest folded away, and the destructive bits last.
        let advanced_open = SETTINGS_ADVANCED.get();
        // A missing folder blocks the agent, so it stays up front; a set one is a detail.
        let (basics_workspace, adv_workspace) = if workdir_missing {
            (Some(setting("작업 폴더", workspace)), None)
        } else {
            (None, Some(setting("작업 폴더", workspace)))
        };
        let section = |title: &'static str| {
            div().pt_1().text_size(px(FS_META)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FAINT)).child(title)
        };
        let standin = self.render_agent_standin_setting(node, cx);
        let advanced_hint = if standin.is_some() {
            "▸ 작업 폴더 · 한도 · 대신 실행 · 프리셋"
        } else {
            "▸ 작업 폴더 · 한도 · 프리셋"
        };
        let advanced =
            div().flex().flex_col().gap_5().children(adv_workspace).children(limits).children(standin).child(
                div().child(
                    ghost("save-preset")
                        .border_1()
                        .border_color(rgb(BORDER))
                        .child("프리셋으로 저장")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.save_node_as_preset(id, cx))),
                ),
            );

        div()
            .id("settings")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .p_4()
            .flex()
            .flex_col()
            .gap_5()
            .children(membership)
            .children(origin)
            .children(running_note)
            .children(runtime_confirm)
            .children(identity)
            .child(setting("실행 환경", div().flex().flex_col().gap_1p5().child(seg).children(runtime_hint)))
            .child(setting("모델 · 생각 강도", effort_box))
            .children(basics_workspace)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(section("권한"))
                    .child(permission)
                    .child(web)
                    .child(spawn)
                    .child(edit_graph)
                    .children(no_sandbox),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .id("settings-advanced")
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .child(section("고급"))
                            .child(meta_text(if advanced_open { "▾" } else { advanced_hint }))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                SETTINGS_ADVANCED.set(!SETTINGS_ADVANCED.get());
                                cx.notify();
                            })),
                    )
                    .when(advanced_open, |d| d.child(advanced)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(section("위험"))
                    .child(archive)
                    .child(
                        div().px_3().pt_1().child(
                            ghost("del-node")
                                .border_1()
                                .border_color(alpha(RED, 0x66))
                                .text_color(rgb(RED))
                                .child("이 에이전트 삭제")
                                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                                    this.delete_selected(&DeleteSelected, w, cx)
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    // ---- group panel & settings ----

    fn render_group_panel(&mut self, gid: u64, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(g) = self.graph.group(gid).cloned() else { return Vec::new() };
        let leader = g.leader();
        let kind = match g.kind {
            GroupKind::Array => "Array 그룹",
            GroupKind::Vector => "Vector 그룹",
        };
        let members = g.members.clone();
        let group_turns = self.runtime.lock().group_turns.get(&gid).copied().unwrap_or(0);
        let budgets = div()
            .flex()
            .gap_4()
            .when(!g.turns_unlimited(), |d| {
                d.child(limit_meter("그룹 턴", u64::from(group_turns), u64::from(g.max_turns)).flex_1())
            })
            .when(g.turns_unlimited(), |d| {
                d.child(div().flex_1().text_xs().text_color(rgb(FAINT)).child(cap_text(
                    "그룹 턴",
                    u64::from(group_turns),
                    g.max_turns,
                )))
            })
            .when(g.kind == GroupKind::Vector, |d| {
                d.child(limit_meter("멤버", g.members.len() as u64, u64::from(g.max_members)).flex_1())
            });
        let header = div()
            .flex_none()
            .px_4()
            .pt_3()
            .flex()
            .flex_col()
            .gap_3()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_color(rgb(PURPLE)).child(if g.kind == GroupKind::Array { "▦" } else { "▤" }))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(g.name.clone()),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child(format!("{kind} · {}명", g.members.len())))
                    .child(div().flex_1())
                    .child(icon_button("stop-group", "■", "중지").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            for m in &members {
                                this.runtime.stop_node(*m);
                            }
                            cx.notify();
                        },
                    )))
                    .child(
                        icon_button("close-panel", "×", "")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.select(None, cx))),
                    ),
            )
            .child(budgets)
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(tab_button("tab-activity", "리더 활동", self.tab == Tab::Activity).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.tab = Tab::Activity;
                            cx.notify();
                        },
                    )))
                    .child(tab_button("tab-team", "팀", self.tab == Tab::Team).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.tab = Tab::Team;
                            cx.notify();
                        },
                    )))
                    .child(tab_button("tab-settings", "그룹 설정", self.tab == Tab::Settings).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.tab = Tab::Settings;
                            cx.notify();
                        },
                    ))),
            );
        // Files dropped on a group's log go to its leader's composer.
        let body = match (self.tab, leader) {
            (Tab::Activity, Some(l)) => {
                let log = self.render_activity(l, cx);
                self.with_drop_zone(l, log, cx)
            }
            (Tab::Team, Some(l)) => {
                let feed = self.render_team_feed(gid, cx);
                self.with_drop_zone(l, feed, cx)
            }
            (Tab::Team, None) => self.render_team_feed(gid, cx),
            _ => self.render_group_settings(&g, cx),
        };
        vec![header.into_any_element(), body]
    }

    fn render_group_settings(&self, g: &crate::model::Group, cx: &mut Context<Self>) -> AnyElement {
        let gid = g.id;
        let rows: Vec<_> = {
            let s = self.runtime.lock();
            g.members
                .iter()
                .enumerate()
                .filter_map(|(i, m)| self.graph.node(*m).map(|n| (i, n.clone())))
                .map(|(i, n)| {
                    let st = s.nodes.get(&n.id).map(|x| x.status).unwrap_or(Status::Idle);
                    // The guard held here: never a helper that locks the runtime again (a std
                    // Mutex locked twice on one thread never returns).
                    let asks = s.waits_for_user(n.id);
                    let id = n.id;
                    div()
                        .id(("member-row", id))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2p5()
                        .py_2()
                        .rounded_lg()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(RAISED)))
                        .child(dot(n.runtime.color(), 7.5))
                        .child(
                            div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(n.name.clone()),
                        )
                        .child(div().text_xs().text_color(rgb(FAINT)).child(n.runtime.label()))
                        .when(i == 0, |d| d.child(div().text_xs().text_color(rgb(PURPLE)).child("★ 리더")))
                        .child(div().flex_1())
                        .when(i != 0, |d| {
                            d.child(chip(("make-leader", id), "리더로", false).on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.make_leader(gid, id, cx);
                                },
                            )))
                        })
                        .child(status_pill(st, asks))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.select(Some(id), cx);
                            this.tab = Tab::Settings;
                        }))
                })
                .collect()
        };
        let mut adds = div().flex().flex_wrap().gap_1p5();
        for rt in Runtime::ALL {
            adds = adds.child(
                chip(SharedString::from(format!("gadd-{}", rt.label())), format!("+ {}", rt.label()), false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.add_group_member(gid, rt, cx))),
            );
        }
        let explain = match g.kind {
            GroupKind::Array => {
                "고정 크기 그룹이에요. 밖에서 오는 요청은 리더가 받고, 밖으로 보내는 것도 리더만 해요. 멤버끼리는 자유롭게 대화하고 post_group으로 전체에게 보낼 수 있어요."
            }
            GroupKind::Vector => {
                "크기가 변하는 그룹이에요. 리더 규칙은 Array와 같고, 멤버가 add_member로 새 멤버를 최대 인원까지 추가할 수 있어요."
            }
        };
        let scroll = settings_scroll((true, gid));
        for f in &self.fields {
            f.input.update(cx, |input, _| input.reveal_caret_in(&scroll));
        }
        let fields = self.fields.iter().enumerate().map(|(fi, f)| {
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .when(f.kind == super::Field::GroupMaxTurns, |d| d.flex_none().whitespace_nowrap())
                                .child(f.label),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(FAINT))
                                .when(f.kind == super::Field::GroupMaxTurns, |d| d.flex_1().min_w_0())
                                .child(f.hint),
                        )
                        .when(f.kind == super::Field::GroupMaxTurns, |d| {
                            d.child(self.cap_chip("group-turns-unlimited", gid, f.kind, cx))
                        }),
                )
                .when(!f.unlimited, |d| d.child(f.input.clone()))
                .when(f.unlimited, |d| {
                    d.child(
                        div().text_sm().text_color(rgb(FAINT)).child(super::limits_ui::unlimited_field_text(f.kind)),
                    )
                })
                .children(self.field_notice(fi, cx))
                .children(
                    f.error.clone().map(|e| {
                        div().text_xs().line_height(relative(1.4)).text_color(rgb(RED)).child(format!("⚠ {e}"))
                    }),
                )
        });
        div()
            .id("group-settings")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .p_4()
            .flex()
            .flex_col()
            .gap_5()
            .child(div().text_sm().line_height(relative(1.55)).text_color(rgb(MUTED)).child(explain))
            .child(setting("멤버", div().flex().flex_col().gap_1().children(rows).child(div().pt_1p5().child(adds))))
            .children(fields)
            .child(
                div().pt_2().child(
                    ghost("del-group")
                        .border_1()
                        .border_color(alpha(RED, 0x66))
                        .text_color(rgb(RED))
                        .child("그룹과 멤버 모두 삭제")
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, w, cx| this.delete_selected(&DeleteSelected, w, cx)),
                        ),
                ),
            )
            .into_any_element()
    }
}

/// A destructive sidebar action waiting for its second click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirm {
    ResetAllSessions,
    ClearLog(u64),
    /// Switching runtime drops the agent's session.
    ChangeRuntime(u64, Runtime),
    /// Stopping the backend stops every agent of every graph on that machine.
    ShutdownBackend,
    /// Removes the copies in this PC's attachments folder (attachments spec 5a ①).
    ClearAttachments,
}

impl GraphEditor {
    /// The "정말 …?" bar for `which`, only while it is the pending confirmation. The text says
    /// what is lost, including how many agents are running.
    fn render_confirm(&self, which: Confirm, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.confirm != Some(which) {
            // Closed: the next time it opens, it is new.
            if CONFIRM_SHOWN.get().is_some_and(|(shown, _)| shown == which) {
                CONFIRM_SHOWN.set(None);
            }
            return None;
        }
        if CONFIRM_SHOWN.get().is_none_or(|(shown, _)| shown != which) {
            CONFIRM_SHOWN.set(Some((which, std::time::Instant::now())));
        }
        let (text, ok_label) = {
            let s = self.runtime.lock();
            let running = s.nodes.values().filter(|n| n.status == Status::Running).count();
            match which {
                Confirm::ResetAllSessions => {
                    let mut t =
                        "모든 에이전트의 세션을 초기화할까요? 이전 대화 맥락이 사라지고 다음 메시지부터 새로 시작해요."
                            .to_string();
                    if running > 0 {
                        t.push_str(&format!(" 지금 실행 중인 에이전트 {running}개도 포함돼요."));
                    }
                    (t, "초기화")
                }
                Confirm::ChangeRuntime(id, rt) => {
                    let name = self.graph.node(id).map_or_else(|| format!("#{id}"), |n| n.name.clone());
                    let mut t = format!(
                        "'{name}'의 실행 환경을 {}(으)로 바꾸면 지금 세션(이전 대화 맥락)이 사라지고 모델도 기본값으로 돌아가요.",
                        rt.label()
                    );
                    if s.nodes.get(&id).is_some_and(|n| n.status == Status::Running) {
                        t.push_str(" 실행 중인 작업은 중단돼요.");
                    }
                    (t, "바꾸기")
                }
                Confirm::ClearLog(id) => {
                    let name = self.graph.node(id).map_or_else(|| format!("#{id}"), |n| n.name.clone());
                    let entries = s.nodes.get(&id).map_or(0, |n| n.log.len());
                    let mut t = format!("'{name}'의 로그 {entries}개를 지울까요? 되돌릴 수 없어요.");
                    if s.nodes.get(&id).is_some_and(|n| n.status == Status::Running) {
                        t.push_str(" 실행 중이에요.");
                    }
                    (t, "지우기")
                }
                Confirm::ShutdownBackend => {
                    let running: u64 = self.graph_status.values().filter_map(|v| v["running"].as_u64()).sum();
                    let remote = self.active_machine != crate::machines::MachineId::Local;
                    let mut t = if remote {
                        "원격 백엔드를 종료할까요? 그 PC의 모든 그래프에서 에이전트가 멈추고, 이 창은 이 PC로 돌아와요. 다시 연결하면 새로 켜져요.".to_string()
                    } else {
                        "이 PC의 백엔드를 종료할까요? 모든 그래프의 에이전트가 멈추고 창도 닫혀요.".to_string()
                    };
                    if running > 0 {
                        t.push_str(&format!(
                            " 지금 실행 중인 에이전트 {running}개도 멈춰요(작업은 저장돼 다음에 이어 할 수 있어요)."
                        ));
                    }
                    (t, "종료")
                }
                Confirm::ClearAttachments => {
                    let size = crate::attachments::format_size(self.attachments_usage());
                    let mut t = format!(
                        "이 PC의 첨부 폴더({})를 비울까요? 보낸 첨부의 복사본 {size}가 지워지고, 지난 로그의 사진과 파일은 찾을 수 없게 돼요. 아직 대기 중이거나 에이전트가 작업 중인 메시지의 첨부도 지워져 에이전트가 읽지 못해요. 입력창에 붙여넣고 아직 보내지 않은 사진은 남아요. 되돌릴 수 없어요.",
                        crate::attachments::attachments_dir().display()
                    );
                    if self.active_machine != crate::machines::MachineId::Local {
                        t.push_str(" 원격 PC의 첨부 폴더는 그대로예요.");
                    }
                    (t, "비우기")
                }
            }
        };
        Some(
            div()
                .flex_none()
                .mx_4()
                .my_2()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(alpha(RED, 0x12))
                .border_1()
                .border_color(alpha(RED, 0x66))
                .text_xs()
                .line_height(relative(1.45))
                .text_color(rgb(TEXT))
                .child(div().flex_1().min_w_0().child(text))
                .child(
                    ghost("confirm-ok")
                        .flex_none()
                        .bg(alpha(RED, 0x2a))
                        .border_1()
                        .border_color(alpha(RED, 0x88))
                        .text_color(rgb(RED))
                        .child(ok_label)
                        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                            let shown_for = CONFIRM_SHOWN
                                .get()
                                .filter(|(shown, _)| *shown == which)
                                .map_or(std::time::Duration::ZERO, |(_, at)| at.elapsed());
                            if confirm_click_counts(e.click_count(), shown_for) {
                                this.run_confirm(which, cx);
                            }
                        })),
                )
                .child(ghost("confirm-cancel").flex_none().border_1().border_color(rgb(BORDER)).child("취소").on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.confirm = None;
                        CONFIRM_SHOWN.set(None);
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        )
    }

    fn run_confirm(&mut self, which: Confirm, cx: &mut Context<Self>) {
        self.confirm = None;
        CONFIRM_SHOWN.set(None);
        match which {
            Confirm::ResetAllSessions => {
                self.runtime.reset_all_sessions();
                self.notice("모든 에이전트가 다음 메시지부터 새 세션으로 시작해요.");
            }
            Confirm::ChangeRuntime(id, rt) => {
                // Stop the old process first, then drop the session as part of switching.
                if self.runtime.lock().nodes.get(&id).is_some_and(|st| st.status == Status::Running) {
                    self.runtime.stop_node(id);
                }
                self.set_runtime(id, rt, cx);
            }
            Confirm::ClearLog(id) => {
                self.runtime.clear_log(id);
                self.last_log_len = 0;
                self.expanded_log_items.clear();
                self.expanded_tool_groups.clear();
            }
            Confirm::ShutdownBackend => self.shutdown_backend(cx),
            Confirm::ClearAttachments => self.clear_attachments(cx),
        }
        cx.notify();
    }

    /// The folder `첨부 폴더 비우기` may empty now, or why not: not while a message is being sent
    /// (its copies may be in it), nor when the folder is the shared temp one.
    fn attachments_clear_target(&self) -> Result<std::path::PathBuf, &'static str> {
        if self.sending_chat {
            return Err("메시지를 보내는 중이라 첨부 폴더를 비우지 않았어요. 보낸 뒤 다시 해 주세요.");
        }
        crate::attachments::emptiable_dir().ok_or("저장소가 있는 곳 때문에 첨부 폴더가 임시 폴더라서 비우지 않아요.")
    }

    /// Pictures pasted into a message not sent yet: the composer's and every draft's (also the
    /// ones put aside while rewriting a sent message). They live in the attachments folder.
    fn unsent_pictures(&self) -> Vec<std::path::PathBuf> {
        let mut out = self.pending_images.clone();
        let mut add = |d: &super::activity::ChatDraft| {
            out.extend(d.images.iter().cloned());
            if let Some(r) = &d.rewrite {
                out.extend(r.prior.images.iter().cloned());
            }
        };
        self.chat_drafts.values().for_each(&mut add);
        if let Some(r) = &self.rewrite {
            add(&r.prior);
        }
        out
    }

    /// Bytes in this PC's attachments folder, counted at most every 10 seconds.
    pub(super) fn attachments_usage(&self) -> u64 {
        let now = std::time::Instant::now();
        match self.attach_usage.get() {
            Some((at, bytes)) if now.duration_since(at) < std::time::Duration::from_secs(10) => bytes,
            _ => {
                let bytes = crate::attachments::emptiable_dir().map_or(0, |d| crate::attachments::folder_size(&d));
                self.attach_usage.set(Some((now, bytes)));
                bytes
            }
        }
    }

    /// Empties this PC's attachments folder only: not a remote one, not the old places (`/tmp`,
    /// the old Windows folder), nothing a link inside points at.
    fn clear_attachments(&mut self, cx: &mut Context<Self>) {
        let dir = match self.attachments_clear_target() {
            Ok(dir) => dir,
            Err(why) => {
                self.notice(why);
                return;
            }
        };
        let keep = self.unsent_pictures();
        cx.spawn(async move |this, cx| {
            let done =
                cx.background_executor().spawn(async move { crate::attachments::empty_folder(&dir, &keep) }).await;
            this.update(cx, |this, cx| {
                this.attach_usage.set(None);
                match done {
                    Ok(()) => this.notice("첨부 폴더를 비웠어요."),
                    Err(e) => this.notice(format!("첨부 폴더를 다 비우지 못했어요: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl GraphEditor {
    /// A runtime switch drops the agent's session, so an agent that has one asks first.
    pub(super) fn request_runtime_change(&mut self, id: u64, rt: Runtime, cx: &mut Context<Self>) {
        if self.graph.node(id).is_none_or(|n| n.runtime == rt) {
            return;
        }
        // A running turn would otherwise keep going (and report a session) under the old runtime.
        let (has_session, running) = {
            let s = self.runtime.lock();
            s.nodes.get(&id).map_or((false, false), |st| (st.session_id.is_some(), st.status == Status::Running))
        };
        if has_session || running {
            self.confirm = Some(Confirm::ChangeRuntime(id, rt));
            cx.notify();
        } else {
            self.set_runtime(id, rt, cx);
        }
    }
}

/// How old the account check may get while the overview shows before it is checked again.
const QUOTA_STALE_SECS: i64 = 30 * 60;

/// The box a toolbar dropdown draws its items in. Clicking outside closes it.
pub(super) fn toolbar_menu_panel(id: &'static str, cx: &mut Context<GraphEditor>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .occlude()
        .min_w(px(220.))
        .p_1()
        .flex()
        .flex_col()
        .gap_0p5()
        .rounded_lg()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .shadow_lg()
        .text_sm()
        .text_color(rgb(TEXT))
        .on_mouse_down_out(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
            this.toolbar_menu = None;
            this.popup_dismissed = Some((id.to_string(), std::time::Instant::now()));
            cx.notify();
        }))
}

pub(super) fn menu_item(id: impl Into<gpui::ElementId>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISED)))
}

pub(super) fn menu_sep() -> gpui::Div {
    div().my_1().h(px(1.)).bg(rgb(BORDER))
}

impl GraphEditor {
    /// 개요 top: counts by status, then one line per agent saying what it is doing now.
    fn render_glance(&self, cx: &mut Context<Self>) -> AnyElement {
        struct Row {
            id: u64,
            name: String,
            runtime: Runtime,
            status: Status,
            line: String,
            line_color: u32,
            /// `질문 대기` (ask-user spec 4.1), read under the same lock.
            asks: bool,
        }
        let (rows, usage, cost_gaps, turns, max_turns) = {
            let s = self.runtime.lock();
            let (usage, cost_gaps) = summed_usage(
                self.graph.nodes.iter().filter(|n| !n.archived).filter_map(|n| s.nodes.get(&n.id).map(|st| &st.usage)),
            );
            let rows: Vec<Row> = self
                .graph
                .nodes
                .iter()
                .filter(|n| !n.archived)
                .map(|n| {
                    let st = s.nodes.get(&n.id);
                    let waiting = self.waiting_at(&s, n.id);
                    let status = st.map(|x| x.status).unwrap_or(Status::Idle);
                    let (line, line_color) = match (status, st) {
                        (Status::Running, Some(st)) => {
                            let line = super::canvas::latest_turn_activity(&st.log, &waiting.user_requests);
                            (line.unwrap_or_else(|| "작업 중".into()), ACCENT)
                        }
                        (Status::Waiting, _) => {
                            let pending: usize = s
                                .requests
                                .values()
                                .filter(|r| r.to == n.id && r.open && r.pending > 0)
                                .map(|r| r.pending)
                                .sum();
                            let asked = s
                                .requests
                                .values()
                                .filter(|r| r.open && r.is_user_question() && r.is_blocking_question())
                                .filter(|r| r.from == crate::runtime::Party::Node(n.id));
                            (super::canvas::waiting_line(pending, asked), BLUE)
                        }
                        (Status::Error, Some(st)) => (super::canvas::error_telemetry_text(&st.log), RED),
                        // The same count as the log's `대기 N ↓` (pending-messages spec 4.1).
                        (_, Some(_)) if waiting.count > 0 => (format!("대기열 {}건", waiting.count), MUTED),
                        _ if !n.description.trim().is_empty() => (n.description.clone(), FAINT),
                        _ => (n.runtime.label().to_string(), FAINT),
                    };
                    Row {
                        id: n.id,
                        name: n.name.clone(),
                        runtime: n.runtime,
                        status,
                        line,
                        line_color,
                        asks: s.waits_for_user(n.id),
                    }
                })
                .collect();
            (rows, usage, cost_gaps, s.total_turns, s.max_total_turns)
        };
        let count = |st: Status| rows.iter().filter(|r| r.status == st).count();
        let (running, waiting, errors) = (count(Status::Running), count(Status::Waiting), count(Status::Error));
        let idle = rows.len() - running - waiting - errors;

        let tile = |label: &'static str, value: String, color: u32, dim: bool| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .bg(if dim { rgb(PANEL) } else { alpha(color, 0x18) })
                .border_1()
                .border_color(if dim { rgb(BORDER) } else { alpha(color, 0x44) })
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if dim { rgb(FAINT) } else { rgb(color) })
                        .child(value),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(label))
        };
        let tiles = div()
            .flex()
            .gap_2()
            .child(tile("실행 중", running.to_string(), ACCENT, running == 0))
            .child(tile("응답 대기", waiting.to_string(), BLUE, waiting == 0))
            .child(tile("오류", errors.to_string(), RED, errors == 0))
            .child(tile("쉬는 중", idle.to_string(), MUTED, true));
        let footer = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .px_1()
            .text_xs()
            .text_color(rgb(FAINT))
            .child(cap_text("이번 메시지 턴", u64::from(turns), max_turns))
            .when_some(cost_label(&usage, cost_gaps, 2), |d, cost| {
                d.child(
                    div()
                        .id("glance-cost")
                        .w_full()
                        .whitespace_normal()
                        .child(format!("누적 비용 {}", cost.text))
                        .when(cost.partial_cost, |d| d.tooltip(tip(PARTIAL_COST_TIP))),
                )
            });

        let mut sorted = rows;
        let rank = |s: Status| match s {
            Status::Error => 0,
            Status::Running => 1,
            Status::Waiting => 2,
            _ => 3,
        };
        sorted.sort_by_key(|r| rank(r.status));
        let list = sorted.into_iter().map(|r| {
            let (id, asks) = (r.id, r.asks);
            let sc = status_color(r.status);
            div()
                .id(("glance-row", id))
                .flex()
                .items_center()
                .gap_2p5()
                .px_2p5()
                .py_2()
                .rounded_lg()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISED)))
                .child(
                    div()
                        .flex_none()
                        .size(px(26.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(alpha(r.runtime.color(), 0x22))
                        .border_1()
                        .border_color(alpha(sc, if r.status == Status::Idle { 0x00 } else { 0xcc }))
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(r.runtime.color()))
                        .child(r.runtime.label().chars().next().unwrap_or('?').to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(r.name))
                        .child(div().text_xs().one_line().text_color(rgb(r.line_color)).child(r.line)),
                )
                .when(r.status != Status::Idle, |d| d.child(status_pill(r.status, asks)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(Some(id), cx)))
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(tiles)
            .child(footer)
            .child(div().flex().flex_col().children(list))
            .into_any_element()
    }
}

/// Called with the value picked from a dropdown.
pub(super) type Pick = Rc<dyn Fn(&mut GraphEditor, String, &mut Context<GraphEditor>)>;

const USAGE_MODEL_TIP: &str = "지금 쓰는 모델이에요. 사용량에는 전에 쓴 모델의 것도 들어 있어요";

/// An agent's row in the usage tab: whose it is, then its numbers on lines of their own.
fn usage_row(head: gpui::Div, lines: impl IntoIterator<Item = gpui::Div>) -> gpui::Div {
    div().w_full().flex().flex_col().gap_2().child(head).children(lines)
}

fn usage_line(text: String) -> gpui::Div {
    div().w_full().whitespace_normal().text_xs().text_color(rgb(FAINT)).child(text)
}

/// The first line of an agent's row in the usage tab: whose it is, then the model it is set to run
/// with. The name takes the room it needs; the model is what gets cut (model-version spec 4.3).
fn usage_head(rt: Runtime, name: gpui::Div, model: Option<gpui::Stateful<gpui::Div>>) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .child(dot(rt.color(), 6.))
        .child(div().flex_1().min_w_0().overflow_hidden().flex().items_center().gap_2().child(name).children(model))
}

fn usage_name(name: String) -> gpui::Div {
    div().relative().flex_none().max_w_full().one_line().text_xs().text_color(rgb(TEXT)).child(name)
}

/// The tooltip starts with the whole text when it is cut short, as a dropdown's does.
fn usage_model(id: impl Into<gpui::ElementId>, text: String) -> gpui::Stateful<gpui::Div> {
    let cut: Rc<std::cell::Cell<bool>> = Rc::default();
    let full = text.clone();
    div()
        .id(id.into())
        .relative()
        .flex_1()
        .min_w_0()
        .one_line()
        .text_xs()
        .text_color(rgb(FAINT))
        .child(text.clone())
        .child(measure_cut(text, cut.clone()))
        .tooltip(move |window, cx| {
            tip(closed_tooltip(&full, cut.get(), Some(USAGE_MODEL_TIP)).unwrap_or_default())(window, cx)
        })
}

/// Measures `text` against the box it is put in at each paint: whether it is `cut` short there.
fn measure_cut(text: impl Into<SharedString>, cut: Rc<std::cell::Cell<bool>>) -> impl IntoElement {
    let text = text.into();
    gpui::canvas(
        move |bounds, window, _| {
            let style = window.text_style();
            let size = style.font_size.to_pixels(window.rem_size());
            let run = style.to_run(text.len());
            let width = window.text_system().shape_line(text, size, &[run], None).width;
            cut.set(width > bounds.size.width);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// One item of a dropdown, with a faint second line under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DropOption {
    pub value: String,
    pub label: String,
    pub sub: Option<String>,
}

impl DropOption {
    pub(super) fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self { value: value.into(), label: label.into(), sub: None }
    }
}

/// A dropdown's keyboard focus, and whether its closed text was cut short at the last paint.
pub(super) struct DropHandles {
    focus: gpui::FocusHandle,
    cut: Rc<std::cell::Cell<bool>>,
}

/// Where the focus goes when a dropdown's list or reason closes (`docs/runtime-defaults-spec.md`
/// 3.3): back where it was before the dropdown took it, however it was opened, so the canvas's
/// shortcuts work right after; the canvas when that place is gone. `T`: a focus handle.
#[derive(Debug)]
pub(super) struct FocusReturn<T> {
    /// What had the focus at the last redraw that wasn't a dropdown (`None`: nothing).
    before: Option<T>,
    /// Where a closing dropdown sent the focus, while it still has it.
    sent: Option<T>,
}

impl<T> Default for FocusReturn<T> {
    fn default() -> Self {
        Self { before: None, sent: None }
    }
}

impl<T: Clone + PartialEq> FocusReturn<T> {
    /// At each redraw: what has the focus, and whether that is a dropdown.
    pub fn seen(&mut self, now: Option<T>, in_dropdown: bool) {
        if self.sent.is_some() && self.sent != now {
            self.sent = None;
        }
        if !in_dropdown {
            self.before = now;
        }
    }

    /// A dropdown closed: where the focus goes. `alive`: whether a focus handle still exists.
    pub fn back(&mut self, canvas: T, alive: impl Fn(&T) -> bool) -> T {
        let to = self.before.clone().filter(|t| alive(t)).unwrap_or(canvas);
        self.sent = Some(to.clone());
        to
    }

    /// Nothing drawn has the focus anymore (`focused`: the handle that still holds it): whether
    /// that is the place a dropdown sent it to, gone since, so the canvas takes it.
    pub fn lost(&mut self, focused: Option<&T>) -> bool {
        self.sent.take().is_some_and(|s| focused.is_none_or(|f| *f == s))
    }
}

/// One row of an open dropdown.
#[derive(Debug, PartialEq, Eq)]
enum PopupRow {
    /// The option at this index, to pick.
    Pick(usize),
    /// Why the field can't be changed; nothing to pick.
    Reason(String),
}

/// What an open dropdown lists: its options, or only the reason when it is disabled.
fn popup_rows(options: &[DropOption], disabled_reason: Option<&str>) -> Vec<PopupRow> {
    match disabled_reason {
        Some(reason) => vec![PopupRow::Reason(reason.to_string())],
        None => (0..options.len()).map(PopupRow::Pick).collect(),
    }
}

/// The box of an open dropdown's rows.
fn drop_panel(id: SharedString) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .occlude()
        .min_w(px(200.))
        .max_w(px(320.))
        .max_h(px(320.))
        .overflow_y_scroll()
        .p_1()
        .flex()
        .flex_col()
        .rounded_lg()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .shadow_lg()
        .text_sm()
        .text_color(rgb(TEXT))
}

/// One option in it; `on`: the one in use.
fn drop_row(id: SharedString, on: bool, text: gpui::Div) -> gpui::Stateful<gpui::Div> {
    menu_item(id)
        .when(on, |d| d.bg(alpha(ACCENT, 0x22)))
        .child(div().w(px(12.)).text_xs().text_color(rgb(ACCENT)).child(if on { "✓" } else { "" }))
        .child(text)
}

/// An option's name, and its second line. A name an agent or a file wrote can be longer than the
/// box: it wraps rather than being cut.
fn drop_text(label: String, sub: Option<String>) -> gpui::Div {
    div().flex_1().min_w_0().flex().flex_col().child(div().whitespace_normal().child(label)).children(
        sub.map(|s| div().text_xs().line_height(relative(1.4)).text_color(rgb(FAINT)).whitespace_normal().child(s)),
    )
}

/// Keys that open (or close) a dropdown that has the focus, as a click does.
fn dropdown_key_toggles(keystroke: &gpui::Keystroke) -> bool {
    matches!(keystroke.key.as_str(), "enter" | "space") && !keystroke.modifiers.modified()
}

/// The closed field's tooltip: its whole text first when it is cut short, then where its value
/// comes from (`docs/runtime-defaults-spec.md` 3.3).
fn closed_tooltip(text: &str, cut: bool, source: Option<&str>) -> Option<String> {
    match (cut, source) {
        (true, Some(source)) => Some(format!("{text}\n{source}")),
        (true, None) => Some(text.to_string()),
        (false, source) => source.map(str::to_string),
    }
}

impl GraphEditor {
    fn just_dismissed(&mut self, key: &str) -> bool {
        matches!(self.popup_dismissed.take(), Some((k, at)) if k == key && at.elapsed() < std::time::Duration::from_millis(400))
    }

    /// Opens dropdown `key`, or closes it when it is open.
    fn toggle_dropdown(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_select.as_deref() == Some(key) {
            self.close_dropdown(window, cx);
        } else {
            self.open_select = Some(key.to_string());
            cx.notify();
        }
    }

    /// Closes the open dropdown, if any, and gives the focus back (3.3). Whether one was open.
    pub(super) fn close_dropdown(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.open_select.take().is_none() {
            return false;
        }
        self.return_dropdown_focus(window, cx);
        cx.notify();
        true
    }

    /// The focus goes back where it was before a dropdown took it, else to the canvas.
    fn return_dropdown_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let to = self.dropdown_focus.back(self.focus.downgrade(), |h| h.upgrade().is_some());
        window.focus(&to.upgrade().unwrap_or_else(|| self.focus.clone()), cx);
    }

    /// Called every frame: remembers what had the focus before a dropdown took it, and sends it
    /// to the canvas when the place a dropdown gave it back to is no longer drawn.
    pub(super) fn watch_dropdown_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dropdown_focus_lost.is_none() {
            self.dropdown_focus_lost = Some(cx.on_focus_lost(window, |this, window, cx| {
                let focused = window.focused(cx).map(|f| f.downgrade());
                if this.dropdown_focus.lost(focused.as_ref()) {
                    window.focus(&this.focus, cx);
                }
            }));
        }
        let now = window.focused(cx);
        let in_dropdown = now.as_ref().is_some_and(|f| self.dropdowns.borrow().values().any(|h| h.focus == *f));
        self.dropdown_focus.seen(now.map(|f| f.downgrade()), in_dropdown);
    }

    fn dropdown_handles(&self, key: &str, cx: &mut Context<Self>) -> (gpui::FocusHandle, Rc<std::cell::Cell<bool>>) {
        let mut all = self.dropdowns.borrow_mut();
        let h = all
            .entry(key.to_string())
            .or_insert_with(|| DropHandles { focus: cx.focus_handle().tab_stop(true), cut: Rc::default() });
        (h.focus.clone(), h.cut.clone())
    }

    /// A compact select box: shows the current choice; the list opens below it (on a click, or
    /// Enter or Space while it has the focus). `tooltip`: where the shown value comes from. With
    /// `disabled_reason` it is faint and opens to that reason alone.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dropdown(
        &self,
        key: String,
        mut options: Vec<DropOption>,
        current: &str,
        pick: Pick,
        tooltip: Option<String>,
        disabled_reason: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if disabled_reason.is_none() && !options.iter().any(|o| o.value == current) {
            options.push(DropOption::new(current, current));
        }
        let disabled = disabled_reason.is_some();
        // A disabled field reads as its empty item, whatever is stored.
        let shown = if disabled { options.first() } else { options.iter().find(|o| o.value == current) };
        let label = shown.map(|o| o.label.clone()).unwrap_or_default();
        let open = self.open_select.as_deref() == Some(key.as_str());
        let (focus, cut) = self.dropdown_handles(&key, cx);
        let list = open.then(|| {
            let mut panel = drop_panel(SharedString::from(format!("{key}-list"))).on_mouse_down_out(cx.listener({
                let key = key.clone();
                // Before what was pressed takes the focus itself (this runs first).
                move |this, _: &MouseDownEvent, window, cx| {
                    this.close_dropdown(window, cx);
                    this.popup_dismissed = Some((key.clone(), std::time::Instant::now()));
                }
            }));
            for row in popup_rows(&options, disabled_reason.as_deref()) {
                let i = match row {
                    PopupRow::Reason(reason) => {
                        panel = panel.child(
                            div()
                                .px_2p5()
                                .py_1p5()
                                .text_xs()
                                .line_height(relative(1.45))
                                .text_color(rgb(MUTED))
                                .whitespace_normal()
                                .child(reason),
                        );
                        continue;
                    }
                    PopupRow::Pick(i) => i,
                };
                let DropOption { value, label, sub } = options[i].clone();
                let on = value == current;
                let pick = pick.clone();
                panel = panel.child(
                    drop_row(SharedString::from(format!("{key}-opt-{i}")), on, drop_text(label, sub)).on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.close_dropdown(window, cx);
                            pick(this, value.clone(), cx);
                            cx.notify();
                        }),
                    ),
                );
            }
            deferred(anchored().anchor(Anchor::TopLeft).offset(point(px(0.), px(34.))).snap_to_window().child(panel))
        });
        // Measures the closed text against its box at each paint: cut short, the tooltip leads with it.
        let measure = measure_cut(label.clone(), cut.clone());
        let source = disabled_reason.or(tooltip);
        let has_tooltip = source.is_some() || cut.get();
        let full = label.clone();
        let tooltip = move |window: &mut Window, cx: &mut gpui::App| {
            let text = closed_tooltip(&full, cut.get(), source.as_deref()).unwrap_or_else(|| full.clone());
            tip(text)(window, cx)
        };
        let key_for_keys = key.clone();
        div()
            .relative()
            .w_full()
            .child(
                div()
                    .id(SharedString::from(format!("{key}-btn")))
                    .track_focus(&focus)
                    .w_full()
                    .h(px(30.))
                    .px_2p5()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_lg()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(if open { alpha(ACCENT, 0x99) } else { rgb(BORDER) })
                    .cursor_pointer()
                    .hover(|s| s.border_color(alpha(ACCENT, 0x66)))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .one_line()
                            .text_sm()
                            .text_color(rgb(if disabled { FAINT } else { TEXT }))
                            .child(label)
                            .child(measure),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .when(disabled, |d| d.opacity(0.5))
                            .child("▾"),
                    )
                    .when(has_tooltip, |d| d.tooltip(tooltip))
                    .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, window, cx| {
                        if dropdown_key_toggles(&e.keystroke) {
                            this.toggle_dropdown(&key_for_keys, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if this.just_dismissed(&key) {
                            // The press that closed it put the focus on the button again.
                            this.return_dropdown_focus(window, cx);
                            return;
                        }
                        this.toggle_dropdown(&key, window, cx);
                    })),
            )
            .children(list)
            .into_any_element()
    }
}

/// What a pair of model and effort fields shows when left empty, and where that comes from
/// (`docs/runtime-defaults-spec.md` 3.1–3.4).
pub(super) struct FieldDefaults {
    pub scope: Scope,
    /// The project's default model: Antigravity's effort follows it when the agent has none.
    pub project_model: String,
    pub model: Shown,
    pub effort: Shown,
}

impl GraphEditor {
    /// Redraws once this runtime's model list is there. Drawing must not wait for it.
    fn redraw_when_models_arrive(&self, rt: Runtime, cx: &mut Context<Self>) {
        if !self.model_waiting.borrow_mut().begin(rt) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move { rt.model_options() }).await;
            this.update(cx, |this, cx| {
                this.model_waiting.borrow_mut().finish(rt);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The model and effort dropdowns for one runtime. Antigravity bakes effort into the model id
    /// (`gemini-4-neon-high`), so its model list shows families and its effort list shows only the
    /// efforts that family comes in. Left empty, each reads as `defaults`, with where its value
    /// comes from in its tooltip and under its empty item. Claude's list and tooltips have the
    /// versions that ran on this machine (`docs/model-version-spec.md` 4.1).
    #[allow(clippy::too_many_arguments)]
    fn model_effort_dropdowns(
        &self,
        key: &str,
        rt: Runtime,
        model: &str,
        effort: &str,
        defaults: FieldDefaults,
        set_model: Pick,
        set_effort: Pick,
        cx: &mut Context<Self>,
    ) -> (AnyElement, AnyElement) {
        let machine = self.source_machine();
        let (seen, now) = (self.claude_models(), chrono::Utc::now().timestamp_millis());
        let model_source = source_text(machine.as_deref(), rt, Field::Model, &defaults.model);
        let default =
            DropOption { value: String::new(), label: defaults.model.text.clone(), sub: model_source.clone() };
        let known = self.model_options_ready(rt);
        if known.is_none() && self.model_source(rt) == super::model_lists::ModelSource::Local {
            self.redraw_when_models_arrive(rt, cx);
        }
        let agy =
            (rt == Runtime::Agy).then(|| agy_effort(defaults.scope, model, &defaults.project_model, known.as_deref()));
        let (model_opts, model_current, set_model): (Vec<DropOption>, String, Pick) = if known.is_none() {
            // Keep Antigravity's full id: without the list its effort can't be split off safely.
            let loading = |label: &str| format!("{label} · 모델 목록 불러오는 중…");
            let opts = if model.is_empty() {
                vec![DropOption { label: loading(&default.label), ..default }]
            } else {
                vec![default, DropOption::new(model, loading(model))]
            };
            (opts, model.to_string(), set_model)
        } else if let Some(known) = known.as_ref().filter(|_| rt == Runtime::Agy) {
            let families = crate::capabilities::agy_families(known);
            let (base, suffix) = super::model_lists::agy_current(known, model);
            let opts = std::iter::once(default)
                .chain(families.iter().map(|f| DropOption::new(f.base.clone(), f.label.clone())))
                .collect::<Vec<_>>();
            let current = model.to_string();
            let pick: Pick = Rc::new(move |this, base: String, cx| {
                let id = super::model_lists::agy_pick(&families, base, suffix, &current);
                set_model(this, id, cx)
            });
            (opts, base.to_string(), pick)
        } else if let Some(names) = known.as_ref().filter(|_| rt == Runtime::ClaudeCli) {
            let model = model.trim();
            let opts = claude_ui::model_options(default, names, model, seen.unwrap_or_default(), now);
            (opts, model.to_string(), set_model)
        } else {
            let mut opts: Vec<DropOption> =
                known.unwrap_or_default().into_iter().map(|(v, l)| DropOption::new(v, l)).collect();
            if let Some(first) = opts.iter_mut().find(|o| o.value.is_empty()) {
                *first = default;
            }
            (opts, model.to_string(), set_model)
        };
        // Antigravity: the model id in use (the agent's own, else the project's default) can carry
        // the effort, which is then what empty means for this agent.
        let (effort_shown, efforts) = match agy {
            Some(agy) => (agy.shown(defaults.effort), agy.efforts()),
            None => (defaults.effort, loading_efforts(rt, model)),
        };
        let effort_source = source_text(machine.as_deref(), rt, Field::Effort, &effort_shown);
        let disabled_reason = effort_source.clone().filter(|_| effort_shown.disabled);
        let effort_opts: Vec<DropOption> = std::iter::once(DropOption {
            value: String::new(),
            label: effort_shown.text.clone(),
            sub: effort_source.clone().filter(|_| !effort_shown.disabled),
        })
        .chain(efforts.into_iter().map(|e| DropOption::new(e, e)))
        .collect();
        let model_tip = match model.trim() {
            "" => claude_ui::default_tip(model_source, &defaults.model, now),
            picked if rt == Runtime::ClaudeCli => {
                claude_ui::picked_tip(picked, &self.model_names(rt), seen, machine.as_deref(), now)
            }
            _ => None,
        };
        let effort_tip = effort_source.filter(|_| effort.trim().is_empty() && !effort_shown.disabled);
        let m = self.dropdown(format!("{key}-model"), model_opts, &model_current, set_model, model_tip, None, cx);
        let e =
            self.dropdown(format!("{key}-effort"), effort_opts, effort, set_effort, effort_tip, disabled_reason, cx);
        (m, e)
    }
}

/// Below an account's bars and their warnings: its state, its saved limit resets and, while a
/// window is used up, how to use one (`docs/quota-routing-spec.md` 2.6).
fn account_lines(note: Option<String>, resets: Option<LimitResets>, used_up: bool, now: i64) -> Vec<AnyElement> {
    let line = |color: u32, text: String| div().text_xs().text_color(rgb(color)).child(text);
    let resets = resets.and_then(|r| codex_limits::resets_text(&r, now));
    let how = (used_up && resets.is_some()).then(|| line(FAINT, codex_limits::HOW_TO_RESET.into()));
    let resets = resets.map(|text| line(FAINT, text).id("codex-resets").tooltip(tip(codex_limits::RESETS_TIP)));
    let note = note.map(|text| line(AMBER, text).into_any_element());
    note.into_iter()
        .chain(resets.map(IntoElement::into_any_element))
        .chain(how.map(IntoElement::into_any_element))
        .collect()
}

#[cfg(test)]
mod account_line_tests {
    use super::*;

    /// 2.6 in a real gpui layout (the headless platform, as the model list's test), at the narrowest
    /// and the usual sidebar: the longest lines are whole, one under the other, and an account with
    /// nothing to say takes no room.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_longest_account_lines_fit_and_none_leave_no_gap() {
        use std::cell::RefCell;
        use std::collections::HashMap;

        use gpui::{Bounds, Pixels, Render, WindowBounds, WindowOptions, size};

        use crate::editor::theme::{SIDEBAR_MIN_W, UI_FONT};

        type Seen = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;
        /// Records the bounds of the element it is put in (absolute, so it takes no room).
        fn probe(seen: &Seen, key: String) -> impl IntoElement {
            let seen = seen.clone();
            gpui::canvas(
                move |b, _, _| {
                    seen.borrow_mut().insert(key, b);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        }
        struct Page(Box<dyn Fn() -> AnyElement>);
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                (self.0)()
            }
        }

        let now = 1_797_000_000;
        let resets = |left, first_expires_at| Some(LimitResets { left, first_expires_at });
        let long = "다 쓴 것으로 나오지만 지금 쓸 수 있어요 · 크레딧 잔액 1234567.89";
        // (name, status, resets, used up, lines).
        let accounts = [
            ("full", Some(long), resets(12, Some(now + 86_400)), true, 3),
            ("calm", None, resets(1, None), false, 1),
            ("note", Some(long), None, true, 1),
            ("none", None, None, true, 0),
            ("zero", None, resets(0, None), true, 0),
        ];
        // The last is narrower than any sidebar: there the lines have to wrap.
        let widths = [SIDEBAR_MIN_W, SIDEBAR_DEFAULT_W, 220.];
        let seen: Seen = Rc::default();
        let build = {
            let (seen, accounts) = (seen.clone(), accounts.clone());
            move || {
                let cards = widths.iter().flat_map(|&w| {
                    let seen = &seen;
                    accounts.iter().map(move |(name, note, resets, used_up, _)| {
                        let key = |part: &str| format!("{w}/{name}/{part}");
                        let lines = account_lines(note.map(String::from), resets.clone(), *used_up, now);
                        let lines = lines
                            .into_iter()
                            .enumerate()
                            .map(|(i, line)| div().relative().child(line).child(probe(seen, key(&format!("line{i}")))));
                        // As the card's section: the bars, then the lines.
                        let section = div()
                            .relative()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(div().h(px(40.)).relative().child(probe(seen, key("bars"))))
                            .children(lines)
                            .child(probe(seen, key("section")));
                        div().w(px(w)).flex_none().px_4().child(card().gap_3().child(section))
                    })
                });
                // The width of a text on one line, to know which of them had to wrap.
                let one_line = div().flex().child(
                    div().relative().text_xs().whitespace_nowrap().child(long).child(probe(&seen, "one line".into())),
                );
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .font_family(UI_FONT)
                    .child(one_line)
                    .children(cards)
                    .into_any_element()
            }
        };

        let opened: Rc<RefCell<Option<String>>> = Rc::default();
        let app = gpui::Application::with_platform(gpui_platform::current_platform(true));
        let result = opened.clone();
        app.run(move |cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(4000.)));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: false,
                ..Default::default()
            };
            // Opening draws the window once: the probes have their bounds by then.
            let task = cx.open_window(options, move |_, cx| cx.new(|_| Page(Box::new(build))));
            cx.spawn(async move |cx| {
                *result.borrow_mut() = Some(match task.await {
                    Ok(_) => "opened".into(),
                    Err(e) => format!("{e:#}"),
                });
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert_eq!(opened.borrow().as_deref(), Some("opened"));

        let seen = seen.borrow();
        let at = |key: &str| *seen.get(key).unwrap_or_else(|| panic!("{key} was not laid out"));
        let (slack, one_line) = (px(0.5), at("one line").size);
        for w in widths {
            for (name, _, _, _, count) in &accounts {
                let part = |p: &str| at(&format!("{w}/{name}/{p}"));
                let section = part("section");
                let mut above = part("bars");
                for i in 0..*count {
                    let line = part(&format!("line{i}"));
                    assert_eq!(line.top(), above.bottom() + px(8.), "{w} {name} {i}: one under the other");
                    assert!(line.left() >= section.left(), "{w} {name} {i}: {line:?} {section:?}");
                    assert!(line.right() <= section.right() + slack, "{w} {name} {i}: {line:?} {section:?}");
                    assert!(line.size.height >= one_line.height - slack, "{w} {name} {i}: {line:?}");
                    above = line;
                }
                assert!(!seen.contains_key(&format!("{w}/{name}/line{count}")), "{w} {name}: no empty line");
                assert!((section.bottom() - above.bottom()).abs() <= slack, "{w} {name}: no gap under them");
            }
            // A text too wide for the card takes more lines instead of being cut.
            let (line, room) = (at(&format!("{w}/full/line0")), at(&format!("{w}/full/section")).size.width);
            let wraps = one_line.width > room;
            assert_eq!(line.size.height > one_line.height * 1.5, wraps, "{w}: {line:?} {one_line:?} {room:?}");
            assert!(wraps || w > 220., "the narrow one wraps");
        }
    }
}

#[cfg(test)]
mod model_list_tests {
    use super::*;

    /// `docs/model-version-spec.md` V14 in a real gpui layout (the headless platform, as the update
    /// card's test), at the narrowest sidebar: in an agent's usage row the model gives way to the
    /// name and never to the numbers, and the model list's rows neither overlap nor get cut.
    #[cfg(target_os = "linux")]
    #[test]
    fn v14_usage_rows_and_the_model_list_fit_the_narrowest_sidebar() {
        use std::cell::{Cell, RefCell};
        use std::collections::HashMap;

        use gpui::{Bounds, Pixels, Render, WindowBounds, WindowOptions, size};

        use crate::capabilities::SeenModel;
        use crate::editor::theme::{SIDEBAR_MIN_W, UI_FONT};

        type Cut = Rc<Cell<bool>>;
        type Seen = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;
        /// Records the bounds of the element it is put in (absolute, so it takes no room).
        fn probe(seen: &Seen, key: String) -> impl IntoElement {
            let seen = seen.clone();
            gpui::canvas(
                move |b, _, _| {
                    seen.borrow_mut().insert(key, b);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        }
        struct Page(Box<dyn Fn() -> AnyElement>);
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                (self.0)()
            }
        }

        let long_name = "아주 긴 이름의 에이전트 ".repeat(8);
        // The agent, its model, and which of the two is cut short.
        let agents: Vec<(String, &str, bool, bool)> = vec![
            ("head".into(), "Claude · Opus 5.6", false, false),
            ("dev-lead".into(), "Codex · gpt-6.1-sol", false, false),
            ("오래 걸리는 조사를 맡은 에이전트".into(), "Antigravity · Gemini 4 Neon (High)", false, true),
            (long_name, "Claude · Opus 5.6", true, true),
        ];
        let numbers = "턴 1234 / 5678 · 입력 123.4M · 출력 56.7M · $1234.567";
        let row = |asked: &str, id: &str| SeenModel { asked: asked.into(), id: id.into(), ms: 0 };
        let rows = [
            row("opus", "claude-opus-5-6"),
            row("sonnet", "claude-opus-5-5"),
            row("opus[1m]", "us.anthropic.claude-opus-4-1-20250805-v1:0[1m]"),
        ];
        let default = DropOption {
            value: String::new(),
            label: "기본값 · Opus 5.6".into(),
            sub: Some("이 PC의 ~/.claude/settings.json에 있는 \"model\" 값이에요".into()),
        };
        let names = Runtime::ClaudeCli.model_options();
        // The value in use can be any name an agent or a file wrote.
        let current = "my-company-proxy.example.com/anthropic/a-model-of-our-own";
        let options = claude_ui::model_options(default, &names, current, &rows, 200 * 86_400_000);
        assert_eq!(options.len(), 1 + 4 + 4);

        let seen: Seen = Rc::default();
        // Whether a name or a model is cut short, by the measure the tooltip goes by.
        let cuts: Rc<Vec<(Cut, Cut)>> = Rc::new(agents.iter().map(|_| Default::default()).collect());
        // Lists without second lines, as the effort's and Antigravity's: the box takes their width.
        let plain = ["high", "기본 · xhigh", "Gemini 4 Neon Deep Think (Preview)"];
        let build = {
            let (seen, cuts, agents, options) = (seen.clone(), cuts.clone(), agents.clone(), options.clone());
            move || {
                let usage = agents.iter().enumerate().map(|(i, (name, model, ..))| {
                    let key = |part: &str| format!("{i}/{part}");
                    let (name_cut, model_cut) = &cuts[i];
                    let head = usage_head(
                        Runtime::ClaudeCli,
                        usage_name(name.clone())
                            .child(measure_cut(name.clone(), name_cut.clone()))
                            .child(probe(&seen, key("name"))),
                        Some(
                            usage_model(("model", i), model.to_string())
                                .child(measure_cut(model.to_string(), model_cut.clone()))
                                .child(probe(&seen, key("model"))),
                        ),
                    );
                    let line = usage_line(numbers.into()).relative().child(probe(&seen, key("numbers")));
                    usage_row(head, [line]).relative().child(probe(&seen, key("row")))
                });
                let list = options.iter().enumerate().map(|(i, o)| {
                    let text = drop_text(o.label.clone(), o.sub.clone()).relative();
                    drop_row(format!("opt-{i}").into(), i == 5, text.child(probe(&seen, format!("text{i}"))))
                        .relative()
                        .child(probe(&seen, format!("opt{i}")))
                });
                let panel = drop_panel("list".into()).relative().child(probe(&seen, "panel".into())).children(list);
                div()
                    .w(px(SIDEBAR_MIN_W))
                    .p_4()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_4()
                    .font_family(UI_FONT)
                    .child(card().w_full().relative().child(probe(&seen, "card".into())).children(usage))
                    .child(panel)
                    .children(plain.map(|label| {
                        let text = drop_text(label.into(), None).relative().child(probe(&seen, label.into()));
                        drop_panel(format!("{label}-list").into()).child(drop_row("plain".into(), false, text))
                    }))
                    .into_any_element()
            }
        };

        let opened: Rc<RefCell<Option<String>>> = Rc::default();
        let app = gpui::Application::with_platform(gpui_platform::current_platform(true));
        let result = opened.clone();
        app.run(move |cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(3000.)));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: false,
                ..Default::default()
            };
            // Opening draws the window once: the probes have their bounds by then.
            let task = cx.open_window(options, move |_, cx| cx.new(|_| Page(Box::new(build))));
            cx.spawn(async move |cx| {
                *result.borrow_mut() = Some(match task.await {
                    Ok(_) => "opened".into(),
                    Err(e) => format!("{e:#}"),
                });
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert_eq!(opened.borrow().as_deref(), Some("opened"));

        let seen = seen.borrow();
        let at = |key: &str| *seen.get(key).unwrap_or_else(|| panic!("{key} was not laid out"));
        let slack = px(0.5);
        let inside = at("card");
        let inside = (inside.left() + px(16.), inside.right() - px(16.));
        for (i, (_, _, name_cut, model_cut)) in agents.iter().enumerate() {
            let part = |p: &str| at(&format!("{i}/{p}"));
            let (name, model, line, row) = (part("name"), part("model"), part("numbers"), part("row"));
            assert_eq!((cuts[i].0.get(), cuts[i].1.get()), (*name_cut, *model_cut), "{i}: {name:?} {model:?}");
            assert!(name.left() >= inside.0 && name.right() <= inside.1 + slack, "{i}: {name:?} {inside:?}");
            assert!(model.left() >= name.right(), "{i}: the model is after the name: {name:?} {model:?}");
            assert!(*name_cut || model.right() <= inside.1 + slack, "{i}: {model:?} {inside:?}");
            assert!(name.size.height < px(12. * 1.8 * 1.5), "{i}: one line: {name:?}");
            assert!(line.top() >= name.bottom() && line.top() >= model.bottom(), "{i}: {name:?} {model:?} {line:?}");
            assert_eq!((line.left(), line.right()), (row.left(), row.right()), "{i}: the numbers have the whole row");
            assert!(row.right() <= inside.1 + slack && line.bottom() <= row.bottom() + slack, "{i}: {row:?}");
        }
        // Short names don't wrap, whatever the width of their list.
        let one_line = at("high").size.height;
        for label in plain {
            assert_eq!(at(label).size.height, one_line, "{label}");
        }
        let panel = at("panel");
        assert!(panel.right() <= px(SIDEBAR_MIN_W), "{panel:?}");
        for (i, o) in options.iter().enumerate() {
            let (text, row) = (at(&format!("text{i}")), at(&format!("opt{i}")));
            assert!(row.left() >= panel.left() && row.right() <= panel.right(), "{}: {row:?} {panel:?}", o.label);
            assert!(text.top() >= row.top() && text.bottom() <= row.bottom() + slack, "{}: {text:?} {row:?}", o.label);
            assert!(text.right() <= row.right(), "{}: {text:?} {row:?}", o.label);
            // Taller than one line: a name with a second line, and the long one, which wraps.
            assert!(text.size.height > one_line * 1.5, "{}: {text:?}", o.label);
            if let Some(next) = seen.get(&format!("opt{}", i + 1)) {
                assert!(next.top() + slack >= row.bottom(), "{}: {row:?} {next:?}", o.label);
            }
        }
    }

    /// A disabled dropdown (`docs/runtime-defaults-spec.md` 3.3, test 22): a click, Enter or Space
    /// opens it to its reason alone, with nothing to pick.
    #[test]
    fn rd_t22_a_disabled_dropdown_opens_to_its_reason_only() {
        let options = vec![DropOption::new("", "모델에 따름"), DropOption::new("high", "high")];
        let reason = crate::editor::defaults_ui::AGY_EFFORT_REASON;
        for key in ["enter", "space"] {
            assert!(dropdown_key_toggles(&gpui::Keystroke::parse(key).unwrap()), "{key}");
        }
        assert!(!dropdown_key_toggles(&gpui::Keystroke::parse("ctrl-enter").unwrap()));
        assert!(!dropdown_key_toggles(&gpui::Keystroke::parse("a").unwrap()));
        let rows = popup_rows(&options, Some(reason));
        assert_eq!(rows, vec![PopupRow::Reason(reason.to_string())]);
        assert!(!rows.iter().any(|r| matches!(r, PopupRow::Pick(_))), "nothing can be picked");
        // Enabled, it lists every option.
        assert_eq!(popup_rows(&options, None), vec![PopupRow::Pick(0), PopupRow::Pick(1)]);
        // Hovering shows the reason too.
        assert_eq!(closed_tooltip("모델에 따름", false, Some(reason)).as_deref(), Some(reason));
    }

    /// Test 22: closing the list or the reason (Esc, a press outside, a pick) gives the focus back
    /// where it was before the dropdown took it, opened by a click or a key alike; the canvas when
    /// that place is gone.
    #[test]
    fn rd_t22_closing_a_dropdown_gives_the_focus_back() {
        let alive = |_: &&str| true;
        // Opened by a click: the press focuses the button, after a redraw with the canvas focused.
        let mut f = FocusReturn::default();
        f.seen(Some("canvas"), false);
        f.seen(Some("dropdown"), true);
        assert_eq!(f.back("canvas", alive), "canvas");
        // From a text field, opened with Enter while the button has the focus.
        let mut f = FocusReturn::default();
        f.seen(Some("name field"), false);
        f.seen(Some("dropdown"), true);
        f.seen(Some("dropdown"), true);
        assert_eq!(f.back("canvas", alive), "name field");
        // Another dropdown opened from this one: still the place before both.
        f.seen(Some("other dropdown"), true);
        assert_eq!(f.back("canvas", alive), "name field");
        // That place is gone (its handle dropped): the canvas.
        assert_eq!(f.back("canvas", |h: &&str| *h != "name field"), "canvas");
        // Nothing had the focus: the canvas, so its shortcuts work.
        let mut f = FocusReturn::default();
        f.seen(None, false);
        assert_eq!(f.back("canvas", alive), "canvas");
        // Given back to a place no longer drawn: once nothing drawn has the focus, the canvas.
        let mut f = FocusReturn::default();
        f.seen(Some("chat"), false);
        f.seen(Some("dropdown"), true);
        assert_eq!(f.back("canvas", alive), "chat");
        f.seen(Some("chat"), false);
        assert!(f.lost(Some(&"chat")));
        assert!(!f.lost(Some(&"chat")), "only once");
        // A focus lost later, elsewhere, isn't the dropdown's to handle.
        let mut f = FocusReturn::default();
        f.seen(Some("chat"), false);
        f.back("canvas", alive);
        f.seen(Some("terminal"), false);
        assert!(!f.lost(Some(&"terminal")));
    }

    #[test]
    fn a_cut_closed_text_leads_its_tooltip() {
        let src = "이 PC의 ~/.claude/settings.json에 있는 \"model\" 값이에요";
        assert_eq!(closed_tooltip("CLI 설정 · Opus", false, Some(src)).as_deref(), Some(src));
        assert_eq!(
            closed_tooltip("기본값 · Gemini 4 Neon (High)", true, Some(src)).unwrap(),
            format!("기본값 · Gemini 4 Neon (High)\n{src}")
        );
        assert_eq!(closed_tooltip("기본값 · Gemini", true, None).as_deref(), Some("기본값 · Gemini"));
        assert_eq!(closed_tooltip("기본값", false, None), None, "an older backend: no tooltip, as before");
    }

    #[test]
    fn model_list_waits_are_independent_per_runtime_and_window() {
        let mut waits = ModelListWaits::default();
        assert!(!waits.begin(Runtime::ClaudeCli));
        assert!(waits.begin(Runtime::CodexCli));
        assert!(!waits.begin(Runtime::CodexCli));
        assert!(waits.begin(Runtime::Agy));
        waits.finish(Runtime::CodexCli);
        assert!(!waits.begin(Runtime::Agy));
        assert!(waits.begin(Runtime::CodexCli));
        assert!(ModelListWaits::default().begin(Runtime::CodexCli));
    }

    #[test]
    fn model_list_loading_keeps_codex_efforts_and_unsplit_agy_models() {
        for rt in [Runtime::CodexCli, Runtime::ClaudeCli] {
            for model in ["", "selected-model"] {
                assert_eq!(loading_efforts(rt, model), crate::capabilities::effort_options(rt));
            }
        }
        assert!(loading_efforts(Runtime::Agy, "gemini-4-neon-high").is_empty());
        assert_eq!(loading_efforts(Runtime::Agy, ""), crate::capabilities::effort_options(Runtime::Agy));
    }
}

#[cfg(test)]
mod confirm_tests {
    use std::time::Duration;

    use super::{CONFIRM_SETTLE, confirm_click_counts};

    /// qa: the bar opened under the pointer and the second click of a double click (0.12 s
    /// apart) emptied the attachments folder. Neither that click nor a quick single one counts.
    #[test]
    fn a_confirmation_needs_a_single_click_after_the_bar_could_be_read() {
        assert!(!confirm_click_counts(2, Duration::from_secs(5)), "a double click's second click");
        assert!(!confirm_click_counts(3, Duration::from_secs(5)));
        assert!(!confirm_click_counts(1, Duration::from_millis(120)), "right after the bar appeared");
        assert!(!confirm_click_counts(1, Duration::ZERO));
        assert!(confirm_click_counts(1, CONFIRM_SETTLE));
        assert!(confirm_click_counts(1, Duration::from_secs(2)));
        // A click from the keyboard has no count.
        assert!(confirm_click_counts(0, Duration::from_secs(2)));
    }
}
