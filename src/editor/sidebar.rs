//! Top toolbar, resizable right sidebar, overview, node/group settings, and multi-select panel.

use gpui::{
    AnyElement, ClickEvent, Context, CursorStyle, FontWeight, MouseButton, MouseDownEvent,
    SharedString, div, prelude::*, px, relative, rgb,
};

use crate::model::{GroupKind, Runtime};
use crate::quota::{self, QuotaInfo};
use crate::runtime::{Status, Usage};

use super::components::{
    card, chip, dot, ghost, icon_button, limit_meter, meter_color, section_label, setting,
    status_pill, tab_button, toggle_row,
};
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, FAINT, GREEN, MUTED, PANEL, PURPLE, RAISED, RED,
    SIDEBAR_DEFAULT_W, TEXT, alpha, fmt_tokens, folder_name,
};
use super::{
    DeleteSelected, Drag, GraphEditor, NewProject, OpenProject, OverviewTab, SaveProject, StopAll,
    OpenPalette, ShowShortcuts, Tab, ToggleNav, ToggleTerminal,
};

impl GraphEditor {
    // ---- toolbar ----

    pub(super) fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (turns, max, running, open_reqs) = {
            let s = self.runtime.lock();
            let running = s.nodes.values().filter(|n| n.status == Status::Running).count();
            let open_reqs = s.requests.values().filter(|r| r.open).count();
            (s.total_turns, s.max_total_turns, running, open_reqs)
        };
        let timeline_active =
            self.selected.is_none() && self.multi.is_empty() && self.overview_tab == OverviewTab::Timeline;
        let remote_active =
            self.selected.is_none() && self.multi.is_empty() && self.overview_tab == OverviewTab::Remote;
        let remote_connected = self.is_remote_active();
        let ws = if self.graph.workspace.trim().is_empty() {
            "폴더 선택".to_string()
        } else {
            folder_name(&self.graph.workspace)
        };
        let active_name = self.active_graph_name();
        let terminal_running = self.terminal.is_running();
        let sep = || div().flex_none().w(px(1.)).h(px(18.)).bg(rgb(BORDER));
        let mut adds = div().flex_none().flex().items_center().gap_1();
        for rt in Runtime::ALL {
            let short = match rt {
                Runtime::Agy => "Agy",
                _ => rt.label(),
            };
            adds = adds.child(
                ghost(SharedString::from(format!("add-{}", rt.label())))
                    .flex_none()
                    .whitespace_nowrap()
                    .child(dot(rt.color(), 7.5))
                    .child(format!("+ {short}"))
                    .when(self.unavailable_runtime(rt).is_some(), |d| d.child(div().text_xs().text_color(rgb(RED)).child("미설치")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.add_agent(rt, cx))),
            );
        }

        // Left side wraps onto extra rows as the window narrows; the right side holds the
        // critical controls and never gives up `■ 모두 정지`.
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .whitespace_nowrap()
                    .child(
                        ghost("toggle-nav")
                            .px_2()
                            .when(self.nav_open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .child("☰")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                                this.toggle_nav(&ToggleNav, w, cx)
                            })),
                    )
                    .child(dot(ACCENT, 9.))
                    .child(div().font_weight(FontWeight::BOLD).text_color(rgb(TEXT)).child("AI Graph"))
                    .child(div().text_xs().text_color(rgb(FAINT)).child("/"))
                    .child(
                        div()
                            .max_w(px(140.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(MUTED))
                            .child(active_name),
                    ),
            )
            .child(sep())
            .child(
                ghost("workspace")
                    .flex_none()
                    .whitespace_nowrap()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_color(rgb(MUTED)).child("워크스페이스"))
                    .child(
                        div()
                            .max_w(px(120.))
                            .overflow_hidden()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(TEXT))
                            .child(ws),
                    )
                    .child(div().text_color(rgb(FAINT)).child("▾"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_folder(None, cx))),
            )
            .child(adds)
            .child(sep())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        ghost("add-array")
                            .flex_none()
                            .whitespace_nowrap()
                            .child(div().text_color(rgb(PURPLE)).child("▦"))
                            .child("Array")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.add_group(GroupKind::Array, cx)
                            })),
                    )
                    .child(
                        ghost("add-vector")
                            .flex_none()
                            .whitespace_nowrap()
                            .child(div().text_color(rgb(PURPLE)).child("▤"))
                            .child("Vector")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.add_group(GroupKind::Vector, cx)
                            })),
                    ),
            );

        // Secondary controls may wrap (right-aligned) on very narrow windows; the stop button
        // sits outside this group so it is always on screen.
        let secondary = div()
            .min_w_0()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_1p5()
            .when(running > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(alpha(ACCENT, 0x1e))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(ACCENT))
                        .child(dot(ACCENT, 6.))
                        .child(format!("{running}개 실행 중")),
                )
            })
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("턴 {turns}/{max}")),
            )
            .child(
                ghost("timeline-btn")
                    .flex_none()
                    .whitespace_nowrap()
                    .when(timeline_active, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .when(open_reqs > 0, |d| d.child(dot(BLUE, 6.)))
                    .child(if open_reqs > 0 {
                        format!("타임라인 ({open_reqs})")
                    } else {
                        "타임라인".to_string()
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_timeline(cx))),
            )
            .child(
                ghost("terminal-btn")
                    .flex_none()
                    .whitespace_nowrap()
                    .when(self.terminal_open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .when(terminal_running, |d| d.child(dot(ACCENT, 6.)))
                    .child(">_ 터미널")
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.toggle_terminal(&ToggleTerminal, w, cx)
                    })),
            )
            .child(
                ghost("remote-btn")
                    .flex_none()
                    .whitespace_nowrap()
                    .when(remote_active, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .when(remote_connected, |d| d.child(dot(GREEN, 6.)))
                    .child("원격")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_remote(cx))),
            )
            .child(
                ghost("palette-btn")
                    .flex_none()
                    .whitespace_nowrap()
                    .child("찾기 Ctrl+K")
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.open_palette(&OpenPalette, w, cx))),
            )
            .child(
                ghost("shortcuts-btn")
                    .flex_none()
                    .px_2()
                    .whitespace_nowrap()
                    .child("?")
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.show_shortcuts(&ShowShortcuts, w, cx))),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .child(
                        ghost("new")
                            .flex_none()
                            .whitespace_nowrap()
                            .child("새로")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                                this.new_project(&NewProject, w, cx)
                            })),
                    )
                    .child(
                        ghost("open")
                            .flex_none()
                            .whitespace_nowrap()
                            .child("열기")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.open(&OpenProject, w, cx))),
                    )
                    .child(
                        ghost("save")
                            .flex_none()
                            .whitespace_nowrap()
                            .child("저장")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.save(&SaveProject, w, cx))),
                    ),
            );

        // `flex_initial` (shrink allowed) lets `secondary` wrap when even the right side is too
        // wide; the stop button itself never shrinks.
        let right = div()
            .flex_initial()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1p5()
            .child(secondary)
            .child(
                ghost("stop-all")
                    .flex_none()
                    .whitespace_nowrap()
                    .border_1()
                    .border_color(alpha(RED, 0x66))
                    .text_color(rgb(RED))
                    .child("■ 모두 정지")
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.stop_all(&StopAll, w, cx))),
            );

        div()
            .w_full()
            .min_h(px(48.))
            .flex_none()
            .py_1p5()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(left)
            .child(right)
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
                            .child("선택한 것 중 아무거나 끌면 함께 움직여요. Delete로 함께 삭제해요."),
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
                    if self.account_quota.is_none() && !self.quota_loading {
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
                        this.drag = Drag::ResizeSidebar {
                            start_x: e.position.x,
                            start_width: this.sidebar_width,
                        };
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
            .child(
                div()
                    .w(px(self.sidebar_width))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(rgb(PANEL))
                    .children(body),
            )
    }

    // ---- root panel (overview + timeline) ----

    fn render_root_panel(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (total_reqs, open_reqs) = {
            let s = self.runtime.lock();
            (s.requests.len(), s.requests.values().filter(|r| r.open).count())
        };
        let tl_label: SharedString = if open_reqs > 0 {
            format!("타임라인 ({open_reqs})").into()
        } else if total_reqs > 0 {
            format!("타임라인 · {total_reqs}").into()
        } else {
            "타임라인".into()
        };
        let header = div()
            .flex_none()
            .px_4()
            .pt_3()
            .flex()
            .gap_4()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                tab_button("root-overview", "개요", self.overview_tab == OverviewTab::Overview).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.overview_tab = OverviewTab::Overview;
                        cx.notify();
                    }),
                ),
            )
            .child(
                div()
                    .id("root-timeline")
                    .pb_2()
                    .text_sm()
                    .font_weight(if self.overview_tab == OverviewTab::Timeline {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .border_b_2()
                    .cursor_pointer()
                    .when(self.overview_tab == OverviewTab::Timeline, |d| {
                        d.border_color(rgb(ACCENT)).text_color(rgb(TEXT))
                    })
                    .when(self.overview_tab != OverviewTab::Timeline, |d| {
                        d.border_color(gpui::transparent_black())
                            .text_color(rgb(FAINT))
                            .hover(|s| s.text_color(rgb(MUTED)))
                    })
                    .child(tl_label)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.overview_tab = OverviewTab::Timeline;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("root-remote")
                    .pb_2()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_sm()
                    .font_weight(if self.overview_tab == OverviewTab::Remote {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .border_b_2()
                    .cursor_pointer()
                    .when(self.overview_tab == OverviewTab::Remote, |d| {
                        d.border_color(rgb(ACCENT)).text_color(rgb(TEXT))
                    })
                    .when(self.overview_tab != OverviewTab::Remote, |d| {
                        d.border_color(gpui::transparent_black())
                            .text_color(rgb(FAINT))
                            .hover(|s| s.text_color(rgb(MUTED)))
                    })
                    .when(self.is_remote_active(), |d| d.child(dot(GREEN, 6.)))
                    .child("원격")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.overview_tab = OverviewTab::Remote;
                        cx.notify();
                    })),
            );
        let body = match self.overview_tab {
            OverviewTab::Overview => self.render_overview(cx).into_any_element(),
            OverviewTab::Timeline => self.render_timeline(cx).into_any_element(),
            OverviewTab::Remote => self.render_remote_panel(cx).into_any_element(),
        };
        vec![header.into_any_element(), body]
    }

    fn render_overview(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quota_card = self.render_account_quota(cx);
        let templates_card = self.render_templates_card(cx);
        let health_card = self.render_health_card(cx);
        let rows: Vec<_> = {
            let s = self.runtime.lock();
            self.graph
                .nodes
                .iter()
                .map(|n| {
                    let st = s.nodes.get(&n.id).map(|x| x.status).unwrap_or(Status::Idle);
                    let id = n.id;
                    div()
                        .id(("agent-row", id))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2p5()
                        .py_2()
                        .rounded_lg()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(RAISED)))
                        .child(dot(n.runtime.color(), 7.5))
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(n.name.clone()))
                        .child(div().text_xs().text_color(rgb(FAINT)).child(n.runtime.label()))
                        .child(div().flex_1())
                        .child(status_pill(st))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(Some(id), cx)))
                })
                .collect()
        };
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
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .child(format!("{} · {}명", g.kind.label(), g.members.len())),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(Some(gid), cx)))
            })
            .collect();
        let l = self.graph.limits;
        let limit_specs: [(&'static str, &'static str, u32, usize); 4] = [
            ("에이전트 수", "보관되지 않은 에이전트 전체", l.max_nodes, 0),
            ("자식 수", "한 에이전트가 만든 살아있는 자식", l.max_children, 1),
            ("생성 깊이", "자식의 자식… 몇 단계까지", l.max_depth, 2),
            ("전체 턴", "사용자 메시지 하나당 그래프 전체 턴", l.max_total_turns, 3),
        ];
        let limit_rows = limit_specs.into_iter().map(|(label, hint, value, idx)| {
            let step = if idx == 3 { 10 } else { 1 };
            let bump = move |this: &mut Self, delta: i64, cx: &mut Context<Self>| {
                let l = &mut this.graph.limits;
                let f = match idx {
                    0 => &mut l.max_nodes,
                    1 => &mut l.max_children,
                    2 => &mut l.max_depth,
                    _ => &mut l.max_total_turns,
                };
                *f = (i64::from(*f) + delta).clamp(if idx == 2 { 0 } else { 1 }, 10_000) as u32;
                this.sync();
                cx.notify();
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().text_color(rgb(TEXT)).child(label))
                        .child(div().text_xs().text_color(rgb(FAINT)).child(hint)),
                )
                .child(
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
                        .child(value.to_string()),
                )
                .child(
                    chip(("lim-inc", idx), "+", false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| bump(this, step, cx))),
                )
        });
        let mut default_rows = div().flex().flex_col().gap_3();
        for rt in Runtime::ALL {
            let current = self.graph.default_models.get(&rt).cloned().unwrap_or_default();
            let mut options = rt.model_options();
            if !options.iter().any(|(v, _)| *v == current) {
                options.push((current.clone(), current.clone()));
            }
            let mut chips = div().flex().flex_wrap().gap_1p5();
            for (i, (value, label)) in options.into_iter().enumerate() {
                let on = value == current;
                let label = if value.is_empty() { "CLI 기본값".to_string() } else { label };
                chips = chips.child(
                    chip(SharedString::from(format!("dm-{}-{i}", rt.label())), label, on).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_default_model(rt, value.clone(), cx)
                        }),
                    ),
                );
            }
            default_rows = default_rows.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(dot(rt.color(), 7.5))
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(rt.label())),
                    )
                    .child(chips)
                    .child({
                        let current = self.graph.default_efforts.get(&rt).cloned().unwrap_or_default();
                        let mut row = div().flex().flex_wrap().gap_1p5();
                        let efforts = std::iter::once("").chain(crate::capabilities::effort_options(rt).iter().copied());
                        for (i, value) in efforts.enumerate() {
                            let label = if value.is_empty() { "effort 기본값".to_string() } else { value.to_string() };
                            row = row.child(
                                chip(SharedString::from(format!("de-{}-{i}", rt.label())), label, current == value)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_default_effort(rt, value.to_string(), cx)
                                    })),
                            );
                        }
                        row
                    }),
            );
        }
        let line = |s: &'static str| div().text_sm().line_height(relative(1.5)).text_color(rgb(MUTED)).child(s);
        div()
            .id("overview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.render_usage_card())
            .child(quota_card)
            .child(health_card)
            .child(templates_card)
            .child(
                card()
                    .gap_1p5()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child("에이전트 그래프"))
                    .child(line("노드 하나가 에이전트 하나예요. 연결된 에이전트끼리 MCP로 메시지를 주고받아요."))
                    .child(line("a → b 연결이면 a만 b에게 요청하고, b는 그 요청에 답장만 해요."))
                    .child(line("요청은 비동기라서 답장은 나중에 새 턴으로 도착해요."))
                    .child(line("노드를 누르면 실시간 활동과 채팅창이 열려요. 사용자는 아무 노드에나 말할 수 있어요."))
                    .child(line("그룹은 밖에서 보면 노드 하나예요. 리더(★)만 밖과 주고받고, 멤버끼리는 자유롭게 대화해요."))
                    .child(line("'에이전트 만들기'가 켜진 에이전트는 아래 한도 안에서 새 에이전트를 만들 수 있어요.")),
            )
            .when(!group_rows.is_empty(), |d| {
                d.child(div().flex().flex_col().gap_1().child(section_label("그룹")).children(group_rows))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(section_label("에이전트"))
                    .when(rows.is_empty(), |d| d.child(div().text_sm().text_color(rgb(FAINT)).px_2().child("아직 없어요")))
                    .children(rows),
            )
            .child({
                // The backend this window shows: where it runs, and what happens after a restart.
                let b = &self.backend;
                let connected = self.runtime.binding().is_none_or(|x| x.is_connected());
                let where_ = match &b.remote_label {
                    Some(l) => format!("원격 PC · {l} (터널 127.0.0.1:{})", b.info.port),
                    None => format!("이 PC · {} · pid {}", b.info.addr, b.info.pid),
                };
                let state = if connected { "연결됨" } else { "연결 끊김 · 다시 연결 중" };
                let auto = self.backend_settings.auto_resume;
                let is_remote = b.is_remote();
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
                                    .text_sm()
                                    .text_color(rgb(TEXT))
                                    .child(format!("{where_} — {state}")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(relative(1.45))
                                    .text_color(rgb(MUTED))
                                    .child("에이전트는 백엔드에서 돌아요. 앱 창을 닫아도, 모두 idle이어도 백엔드는 계속 켜져 있고 다음에 앱을 열면 그대로 이어서 보여 줘요."),
                            )
                            .child(
                                toggle_row(
                                    "auto-resume",
                                    "재시작 후 자동으로 이어서 진행",
                                    if auto {
                                        "백엔드가 다시 켜지면 멈췄던 작업을 바로 이어서 실행해요.".to_string()
                                    } else {
                                        "꺼짐: 멈췄던 작업은 저장만 해 두고, 캔버스 아래에서 [이어서 진행]/[버리기]를 고를 수 있어요.".to_string()
                                    },
                                    auto,
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_auto_resume(!auto, cx))),
                            )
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
                                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_remote_in_window(cx))),
                                        )
                                    })
                                    .child(
                                        ghost("backend-quit")
                                            .border_1()
                                            .border_color(alpha(RED, 0x66))
                                            .text_color(rgb(RED))
                                            .child(if is_remote { "원격 백엔드 종료" } else { "백엔드 종료 (에이전트도 멈춤)" })
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.shutdown_backend(cx))),
                                    ),
                            ),
                    )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(section_label("기본 모델"))
                    .child(
                        card()
                            .gap_3()
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(relative(1.45))
                                    .text_color(rgb(MUTED))
                                    .child("노드 설정에서 모델을 '기본값'으로 두면 여기서 고른 모델을 써요. 다음 프로젝트에도 기억돼요."),
                            )
                            .child(default_rows),
                    ),
            )
            .child(div().flex().flex_col().gap_2().child(section_label("한도")).child(card().gap_3().children(limit_rows).child(self.render_budget_rows())))
            .children(self.render_confirm(Confirm::ResetAllSessions, cx))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        ghost("reset-all")
                            .border_1()
                            .border_color(rgb(BORDER))
                            .child("모든 세션 초기화")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.confirm = Some(Confirm::ResetAllSessions);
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
                    ),
            )
    }

    /// Turn and agent budgets with meters, plus tokens and cost per runtime and per agent.
    fn render_usage_card(&self) -> impl IntoElement + use<> {
        struct Row {
            name: String,
            runtime: Runtime,
            usage: Usage,
            turns: u32,
            max_turns: u32,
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
                        name: n.name.clone(),
                        runtime: n.runtime,
                        usage: st.usage,
                        turns: st.turns,
                        max_turns: n.max_turns,
                    })
                })
                .collect();
            let open = s.requests.values().filter(|r| r.open).count();
            (s.total_turns, s.max_total_turns, open, s.requests.len(), rows)
        };
        let live = self.graph.nodes.iter().filter(|n| !n.archived).count() as u64;
        let max_nodes = u64::from(self.graph.limits.max_nodes);

        let usage_line = |u: &Usage| {
            let mut t = if u.has_usage {
                format!("입력 {} · 출력 {}", fmt_tokens(u.input_tokens), fmt_tokens(u.output_tokens))
            } else {
                "토큰 기록 없음".to_string()
            };
            if u.has_cost {
                t.push_str(&format!(" · ${:.3}", u.cost_usd));
            }
            t
        };
        let mut per_runtime = div().flex().flex_col().gap_1p5();
        for rt in Runtime::ALL {
            let mine: Vec<&Row> = rows.iter().filter(|r| r.runtime == rt).collect();
            if mine.is_empty() {
                continue;
            }
            let total = mine.iter().fold(Usage::default(), |mut t, r| {
                t.input_tokens += r.usage.input_tokens;
                t.output_tokens += r.usage.output_tokens;
                t.cost_usd += r.usage.cost_usd;
                t.has_usage |= r.usage.has_usage;
                t.has_cost |= r.usage.has_cost;
                t
            });
            let turns: u32 = mine.iter().map(|r| r.turns).sum();
            per_runtime = per_runtime.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dot(rt.color(), 7.))
                    .child(div().flex_none().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(rt.label()))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(rgb(MUTED)).child(format!("턴 {turns} · {}", usage_line(&total)))),
            );
        }
        let agent_rows = rows.iter().filter(|r| r.turns > 0 || r.usage.has_usage).map(|r| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(dot(r.runtime.color(), 6.))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(TEXT))
                        .child(r.name.clone()),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child(format!("턴 {}/{} · {}", r.turns, r.max_turns, usage_line(&r.usage))),
                )
        });
        let any_agent = rows.iter().any(|r| r.turns > 0 || r.usage.has_usage);

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("사용량 & 한도"))
            .child(
                card()
                    .gap_3()
                    .child(
                        limit_meter("전체 턴", u64::from(total_turns), u64::from(max_turns)).child(
                            div()
                                .text_xs()
                                .text_color(rgb(FAINT))
                                .child("사용자 메시지를 보낼 때마다 0부터 다시 세요"),
                        ),
                    )
                    .child(limit_meter("살아있는 에이전트", live, max_nodes))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("요청 {total_reqs}건 · 진행 중 {open_reqs}건")),
                    )
                    .when(!rows.is_empty(), |d| {
                        d.child(div().h(px(1.)).bg(rgb(BORDER)))
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(MUTED)).child("런타임별 누적"))
                            .child(per_runtime)
                    })
                    .when(any_agent, |d| {
                        d.child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(MUTED)).child("에이전트별 누적"))
                            .child(div().flex().flex_col().gap_1().children(agent_rows))
                    }),
            )
    }

    /// Account rate-limit windows reported by the CLIs themselves (see `crate::quota`).
    fn render_account_quota(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let now = quota::now_secs();
        let loading = || QuotaInfo::Missing("불러오는 중…".into());
        let (codex, agy) = match &self.account_quota {
            Some(snap) => (snap.codex.clone(), snap.agy.clone()),
            None => (loading(), loading()),
        };
        let checked = self.account_quota.as_ref().map(|snap| quota::age_text(snap.checked_at, now));

        // One window ("5시간", "주간"): what is left, big; the bar; when it resets.
        let tile = |label: String, used: f64, reset: Option<String>| {
            let frac = (used / 100.).clamp(0., 1.);
            let left = (100. - used).max(0.);
            let color = meter_color(frac);
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .bg(rgb(BG))
                .border_1()
                .border_color(if frac >= 0.8 { alpha(color, 0x77) } else { rgb(BORDER) })
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(label),
                )
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_1()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if frac >= 0.8 { rgb(color) } else { rgb(TEXT) })
                                .child(format!("{left:.0}%")),
                        )
                        .child(div().text_xs().text_color(rgb(FAINT)).child("남음")),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded_full()
                        .bg(rgb(RAISED))
                        .child(div().h_full().w(relative((1. - frac) as f32)).rounded_full().bg(rgb(color))),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child(reset.unwrap_or_else(|| if used <= 0. { "아직 안 썼어요".to_string() } else { format!("{used:.0}% 사용") })),
                )
        };

        let section = |rt: Runtime, info: QuotaInfo| {
            let head = div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(dot(rt.color(), 7.))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(rt.label()));
            match info {
                QuotaInfo::Available(q) => {
                    let plan = q.plan.clone();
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
                        .child(div().grid().grid_cols(2).gap_2().children(tiles))
                        .when_some(q.note, |d, n| d.child(div().text_xs().text_color(rgb(AMBER)).child(n)))
                }
                QuotaInfo::Missing(why) => div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(head)
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .text_xs()
                            .line_height(relative(1.45))
                            .text_color(rgb(FAINT))
                            .child(why),
                    ),
            }
        };
        let divider = || div().h(px(1.)).bg(rgb(BORDER));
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
                    .when_some(checked, |d, c| d.child(div().text_xs().text_color(rgb(FAINT)).child(format!("{c} 확인"))))
                    .child(
                        ghost("quota-refresh")
                            .text_xs()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .child(if self.quota_loading { "확인 중…" } else { "↻ 새로고침" })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_quota(cx))),
                    ),
            )
            .child(
                card()
                    .gap_3()
                    .child(section(Runtime::CodexCli, codex))
                    .child(divider())
                    .child(section(Runtime::Agy, agy))
                    .child(divider())
                    .child(section(Runtime::ClaudeCli, quota::claude_quota()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .child("CLI의 로컬 기록만 읽어요 · 모델 호출이나 한도 소모 없음"),
                    ),
            )
    }

    // ---- node panel & settings ----

    fn render_node_panel(&mut self, id: u64, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(node) = self.graph.node(id).cloned() else { return Vec::new() };
        let (status, usage, turns) = {
            let s = self.runtime.lock();
            s.nodes
                .get(&id)
                .map(|st| (st.status, st.usage, st.turns))
                .unwrap_or((Status::Idle, Default::default(), 0))
        };
        let usage_text = usage.has_usage.then(|| {
            let mut t = format!("토큰 {} 입력 · {} 출력", fmt_tokens(usage.input_tokens), fmt_tokens(usage.output_tokens));
            if usage.has_cost {
                t.push_str(&format!(" · ${:.3}", usage.cost_usd));
            }
            t
        });
        let live_children = self.graph.nodes.iter().filter(|n| n.spawned_by == Some(id) && !n.archived).count();
        let budgets = div()
            .flex()
            .gap_4()
            .child(limit_meter("턴", u64::from(turns), u64::from(node.max_turns)).flex_1())
            .when(node.allow_spawn, |d| {
                d.child(
                    limit_meter("자식 에이전트", live_children as u64, u64::from(self.graph.limits.max_children))
                        .flex_1(),
                )
            });

        let header = div()
            .flex_none()
            .px_4()
            .pt_3()
            .flex()
            .flex_col()
            .gap_2p5()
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
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(node.name.clone()),
                    )
                    .child(status_pill(status))
                    .child(div().flex_1())
                    .child(icon_button("stop-node", "■", "중지").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.runtime.stop_node(id);
                            cx.notify();
                        },
                    )))
                    .child(icon_button("reset-session", "↺", "새 세션").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.runtime.reset_session(id);
                            cx.notify();
                        },
                    )))
                    .child(icon_button("clear-log", "⌫", "지우기").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.confirm = Some(Confirm::ClearLog(id));
                            cx.notify();
                        },
                    )))
                    .child(
                        icon_button("close-panel", "×", "")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.select(None, cx))),
                    ),
            )
            .child(budgets)
            .when_some(usage_text, |d, t| d.child(div().text_xs().text_color(rgb(MUTED)).child(t)))
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        tab_button("tab-activity", "활동", self.tab == Tab::Activity).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Activity;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        tab_button("tab-settings", "설정", self.tab == Tab::Settings).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Settings;
                                cx.notify();
                            },
                        )),
                    ),
            );

        let body = match self.tab {
            Tab::Activity => self.render_activity(id, cx),
            Tab::Settings => self.render_settings(&node, cx),
            // The team tab only exists for groups; a node falls back to its activity.
            Tab::Team => self.render_activity(id, cx),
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
        let mut seg = div()
            .flex()
            .p_0p5()
            .gap_0p5()
            .rounded_lg()
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(BORDER));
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
                    .when(self.unavailable_runtime(rt).is_some(), |d| d.child(div().text_xs().text_color(rgb(RED)).child("⚠")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.request_runtime_change(id, rt, cx))),
            );
        }

        // Model: chips.
        let mut options = node.runtime.model_options();
        if let Some(d) = self.default_label(node.runtime)
            && let Some(first) = options.iter_mut().find(|(v, _)| v.is_empty())
        {
            first.1 = format!("기본값 · {d}");
        }
        if !options.iter().any(|(v, _)| *v == node.model) {
            options.push((node.model.clone(), node.model.clone()));
        }
        let mut chips = div().flex().flex_wrap().gap_1p5();
        for (i, (value, label)) in options.into_iter().enumerate() {
            chips = chips.child(chip(("model", i), label, node.model == value).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if let Some(n) = this.graph.node_mut(id) {
                        n.model = value.clone();
                    }
                    this.sync();
                    cx.notify();
                },
            )));
        }

        // Effort: chips, then what this runtime/model/effort is good at.
        let default_effort = self.graph.default_efforts.get(&node.runtime).cloned().unwrap_or_default();
        let mut effort_chips = div().flex().flex_wrap().gap_1p5();
        let efforts = std::iter::once("").chain(crate::capabilities::effort_options(node.runtime).iter().copied());
        for (i, value) in efforts.enumerate() {
            let label = match value {
                "" if default_effort.is_empty() => "기본값".to_string(),
                "" => format!("기본값 · {default_effort}"),
                v => v.to_string(),
            };
            effort_chips = effort_chips.child(chip(("effort", i), label, node.effort == value).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if let Some(n) = this.graph.node_mut(id) {
                        n.effort = value.to_string();
                    }
                    this.sync();
                    cx.notify();
                },
            )));
        }
        let profile = crate::capabilities::node_profile(&self.graph, node);
        let effort_box = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(effort_chips)
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(BG))
                    .text_sm()
                    .line_height(relative(1.5))
                    .text_color(rgb(MUTED))
                    .child(profile.one_line()),
            );

        // Workspace.
        let own = !node.workdir.trim().is_empty();
        let workdir = self.graph.workdir_for(node);
        let effective = workdir.display().to_string();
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
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(folder_name(&effective)))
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
                    .child(chip("ws-terminal", ">_ 터미널 열기", false).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| this.open_external_terminal_at(&workdir, cx),
                    ))),
            );

        let shell_on = node.allow_shell;
        let permission = toggle_row(
            "perm",
            "파일 수정 · 명령 실행",
            if shell_on {
                "워크스페이스에서 파일을 만들고 고치고 명령을 실행할 수 있어요"
            } else {
                "읽기만 할 수 있어요"
            }
            .to_string(),
            shell_on,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if let Some(n) = this.graph.node_mut(id) {
                n.allow_shell = !n.allow_shell;
            }
            this.sync();
            cx.notify();
        }));

        let l = self.graph.limits;
        let spawn = toggle_row(
            "perm-spawn",
            "에이전트 만들기",
            if node.allow_spawn {
                format!(
                    "spawn_node로 하위 에이전트를 만들 수 있어요 (자식 {}개, 깊이 {}까지)",
                    l.max_children, l.max_depth
                )
            } else {
                "새 에이전트를 만들 수 없어요".to_string()
            },
            node.allow_spawn,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if let Some(n) = this.graph.node_mut(id) {
                n.allow_spawn = !n.allow_spawn;
            }
            this.sync();
            cx.notify();
        }));

        let archived = node.archived;
        let archive = toggle_row(
            "archive",
            "보관",
            if archived {
                "보관됨: 로그는 남고 메시지를 받지 않아요".to_string()
            } else {
                "일을 마친 에이전트를 멈추고 보관해요".to_string()
            },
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
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(format!("{} · {}", g.name, if leader { "리더" } else { "멤버" })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(if leader { "밖과 주고받는 유일한 멤버" } else { "그룹 안에서만 대화해요" }),
                        ),
                )
                .when(!leader, |d| {
                    d.child(chip("to-leader", "리더로", false).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| this.make_leader(gid, id, cx),
                    )))
                })
                .child(chip("open-group", "그룹 열기", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| this.select(Some(gid), cx),
                )))
        });
        let origin = node.spawned_by.and_then(|p| self.graph.node(p)).map(|p| {
            div()
                .text_xs()
                .text_color(rgb(PURPLE))
                .child(format!("↳ {} 이(가) 만든 에이전트 (깊이 {})", p.name, node.spawn_depth))
        });

        let fields = self.fields.iter().map(|f| {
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
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(f.label))
                        .child(div().text_xs().text_color(rgb(FAINT)).child(f.hint)),
                )
                .child(f.input.clone())
                .when(f.in_prompt && new_session_runtime && has_session, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(rgb(AMBER))
                            .child("다음 새 세션부터 적용돼요 · 이 에이전트는 이미 세션이 있어요")
                            .child(
                                chip(SharedString::from(format!("fresh-session-{}", f.label)), "지금 새 세션", false).on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        this.runtime.reset_session(id);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                })
                .when(f.in_prompt && !new_session_runtime && running, |d| {
                    d.child(div().text_xs().text_color(rgb(AMBER)).child("다음 턴부터 적용돼요"))
                })
                .children(f.error.clone().map(|e| div().text_xs().line_height(relative(1.4)).text_color(rgb(RED)).child(format!("⚠ {e}"))))
        })
        .collect::<Vec<_>>();

        let runtime_hint = self.unavailable_runtime(node.runtime).and_then(super::health_ui::unavailable_hint).map(|t| {
            div().text_xs().line_height(relative(1.45)).text_color(rgb(RED)).child(format!("⚠ {} 사용 불가: {t}", node.runtime.label()))
        });
        let runtime_confirm = match self.confirm {
            Some(c @ Confirm::ChangeRuntime(target, _)) if target == id => self.render_confirm(c, cx),
            _ => None,
        };
        let running_note = running.then(|| {
            div()
                .text_xs()
                .line_height(relative(1.45))
                .text_color(rgb(AMBER))
                .child("실행 중이에요 · 모델·생각 강도·권한을 바꾸면 진행 중인 턴은 그대로 두고 다음 턴부터 적용돼요")
        });

        div()
            .id("settings")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_5()
            .children(membership)
            .children(origin)
            .children(running_note)
            .children(runtime_confirm)
            .child(setting(
                "실행 환경",
                div().flex().flex_col().gap_1p5().child(seg).children(runtime_hint),
            ))
            .child(setting("모델", chips))
            .child(setting("생각 강도 (effort)", effort_box))
            .child(setting("작업 폴더", workspace))
            .child(setting("권한", div().flex().flex_col().gap_2().child(permission).child(spawn).child(archive)))
            .children(fields)
            .child(
                div()
                    .pt_2()
                    .flex()
                    .gap_2()
                    .child(
                        ghost("save-preset")
                            .border_1()
                            .border_color(rgb(BORDER))
                            .child("프리셋으로 저장")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.save_node_as_preset(id, cx))),
                    )
                    .child(
                        ghost("del-node")
                            .border_1()
                            .border_color(alpha(RED, 0x66))
                            .text_color(rgb(RED))
                            .child("이 에이전트 삭제")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                                this.delete_selected(&DeleteSelected, w, cx)
                            })),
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
            .child(limit_meter("그룹 턴", u64::from(group_turns), u64::from(g.max_turns)).flex_1())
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
                    .child(
                        tab_button("tab-activity", "리더 활동", self.tab == Tab::Activity).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Activity;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        tab_button("tab-team", "팀", self.tab == Tab::Team).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Team;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        tab_button("tab-settings", "그룹 설정", self.tab == Tab::Settings).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Settings;
                                cx.notify();
                            },
                        )),
                    ),
            );
        let body = match (self.tab, leader) {
            (Tab::Activity, Some(l)) => self.render_activity(l, cx),
            (Tab::Team, _) => self.render_team_feed(gid, cx),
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
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(n.name.clone()))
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
                        .child(status_pill(st))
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
            GroupKind::Array => "고정 크기 그룹이에요. 밖에서 오는 요청은 리더가 받고, 밖으로 보내는 것도 리더만 해요. 멤버끼리는 자유롭게 대화하고 post_group으로 전체에게 보낼 수 있어요.",
            GroupKind::Vector => "크기가 변하는 그룹이에요. 리더 규칙은 Array와 같고, 멤버가 add_member로 새 멤버를 최대 인원까지 추가할 수 있어요.",
        };
        let fields = self.fields.iter().map(|f| {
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
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(f.label))
                        .child(div().text_xs().text_color(rgb(FAINT)).child(f.hint)),
                )
                .child(f.input.clone())
                .children(f.error.clone().map(|e| div().text_xs().line_height(relative(1.4)).text_color(rgb(RED)).child(format!("⚠ {e}"))))
        });
        div()
            .id("group-settings")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_5()
            .child(div().text_sm().line_height(relative(1.55)).text_color(rgb(MUTED)).child(explain))
            .child(setting(
                "멤버",
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows)
                    .child(div().pt_1p5().child(adds)),
            ))
            .children(fields)
            .child(
                div().pt_2().child(
                    ghost("del-group")
                        .border_1()
                        .border_color(alpha(RED, 0x66))
                        .text_color(rgb(RED))
                        .child("그룹과 멤버 모두 삭제")
                        .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                            this.delete_selected(&DeleteSelected, w, cx)
                        })),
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
}

impl GraphEditor {
    /// The "정말 …?" bar for `which`, only while it is the pending confirmation. The text says
    /// what is lost, including how many agents are running.
    fn render_confirm(&self, which: Confirm, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.confirm != Some(which) {
            return None;
        }
        let (text, ok_label) = {
            let s = self.runtime.lock();
            let running = s.nodes.values().filter(|n| n.status == Status::Running).count();
            match which {
                Confirm::ResetAllSessions => {
                    let mut t = "모든 에이전트의 세션을 초기화할까요? 이전 대화 맥락이 사라지고 다음 메시지부터 새로 시작해요.".to_string();
                    if running > 0 {
                        t.push_str(&format!(" 지금 실행 중인 에이전트 {running}개도 포함돼요."));
                    }
                    (t, "초기화")
                }
                Confirm::ChangeRuntime(id, rt) => {
                    let name = self.graph.node(id).map_or_else(|| format!("#{id}"), |n| n.name.clone());
                    let mut t = format!("'{name}'의 실행 환경을 {}(으)로 바꾸면 지금 세션(이전 대화 맥락)이 사라지고 모델도 기본값으로 돌아가요.", rt.label());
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
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.run_confirm(which, cx))),
                )
                .child(
                    ghost("confirm-cancel")
                        .flex_none()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .child("취소")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.confirm = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn run_confirm(&mut self, which: Confirm, cx: &mut Context<Self>) {
        self.confirm = None;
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
        }
        cx.notify();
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
