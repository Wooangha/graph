//! Left collapsible workspace & multi-graph navigator (Claude Code style).

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, SharedString, div, prelude::*, px, rgb,
};

use crate::runtime::{AgentRuntime, Status};
use crate::store::Store;

use super::components::dot;
use super::theme::{
    ACCENT, BG, BLUE, BORDER, BORDER_STRONG, FAINT, MUTED, NAV_W, PANEL, RAISED, RED, TEXT, alpha,
    folder_name,
};
use super::{CancelRename, GraphEditor};

/// Live execution summary for one graph in the left navigator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GraphStatusSummary {
    pub running: usize,
    pub waiting: usize,
    pub error: usize,
    pub node_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GraphBadge {
    dot_color: u32,
    label: String,
    pill_color: Option<u32>,
}

fn badge_for(summary: GraphStatusSummary, is_active: bool) -> GraphBadge {
    if summary.running > 0 {
        GraphBadge {
            dot_color: ACCENT,
            label: format!("{} 실행", summary.running),
            pill_color: Some(ACCENT),
        }
    } else if summary.waiting > 0 {
        GraphBadge {
            dot_color: BLUE,
            label: "대기".to_string(),
            pill_color: Some(BLUE),
        }
    } else if summary.error > 0 {
        GraphBadge {
            dot_color: RED,
            label: "오류".to_string(),
            pill_color: Some(RED),
        }
    } else {
        GraphBadge {
            dot_color: if is_active { MUTED } else { BORDER_STRONG },
            label: format!("{}명", summary.node_count),
            pill_color: None,
        }
    }
}

fn summarize_runtime(rt: &AgentRuntime, node_count: usize) -> GraphStatusSummary {
    let s = rt.lock();
    let mut running = 0;
    let mut waiting = 0;
    let mut error = 0;
    for n in s.nodes.values() {
        match n.status {
            Status::Running => running += 1,
            Status::Waiting => waiting += 1,
            Status::Error => error += 1,
            Status::Idle | Status::Archived => {}
        }
    }
    GraphStatusSummary { running, waiting, error, node_count }
}

/// Shortens a workspace path for the muted subtitle under a workspace folder name:
/// replaces the user's home directory with `~` and strips redundant trailing separators.
fn short_path_with_home(path: &str, home: Option<&str>) -> String {
    let p = path.trim();
    if p.is_empty() {
        return String::new();
    }
    if let Some(h) = home.map(str::trim).filter(|h| !h.is_empty()) {
        let h_trimmed = h.trim_end_matches(['/', '\\']);
        let matches = if cfg!(windows) {
            p.len() >= h_trimmed.len()
                && p.is_char_boundary(h_trimmed.len())
                && p[..h_trimmed.len()].eq_ignore_ascii_case(h_trimmed)
        } else {
            p.starts_with(h_trimmed)
        };
        if matches {
            let rest = &p[h_trimmed.len()..];
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('\\') || rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    p.to_string()
}

pub(super) fn short_path(path: &str) -> String {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok();
    short_path_with_home(path, home.as_deref())
}

impl GraphEditor {
    pub(super) fn graph_live_status(&self, id: &str, fallback_nodes: usize) -> GraphStatusSummary {
        if id == self.active_graph_id {
            summarize_runtime(&self.runtime, self.graph.nodes.len())
        } else if let Some(bg) = self.bg_graphs.get(id) {
            summarize_runtime(&bg.runtime, bg.graph.nodes.len())
        } else {
            GraphStatusSummary {
                running: 0,
                waiting: 0,
                error: 0,
                node_count: fallback_nodes,
            }
        }
    }

    pub(super) fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let grouped = Store::grouped(&self.store_index);
        let mut sections: Vec<AnyElement> = Vec::with_capacity(grouped.len());

        for (ws_idx, (ws, graphs)) in grouped.into_iter().enumerate() {
            let ws_path = ws.path.clone();
            let collapsed = ws.collapsed;
            let is_empty_ws = graphs.is_empty();
            let ws_title = if ws_path.is_empty() {
                "워크스페이스 없음".to_string()
            } else {
                folder_name(&ws_path)
            };
            let ws_hint = short_path(&ws_path);

            let ws_path_toggle = ws_path.clone();
            let ws_path_add = ws_path.clone();
            let ws_path_rm = ws_path.clone();
            let ws_path_term = ws_path.clone();

            let header = div()
                .flex()
                .items_center()
                .gap_1()
                .px_1p5()
                .py_1()
                .rounded_md()
                .hover(|s| s.bg(alpha(RAISED, 0x80)))
                .child(
                    div()
                        .id(("nav-ws-hdr", ws_idx))
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_start()
                        .gap_1p5()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_workspace_collapsed(ws_path_toggle.clone(), cx);
                        }))
                        .child(
                            div()
                                .flex_none()
                                .pt(px(1.))
                                .text_xs()
                                .text_color(rgb(FAINT))
                                .child(if collapsed { "▸" } else { "▾" }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(TEXT))
                                        .child(ws_title),
                                )
                                .when(!ws_hint.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(px(10.5))
                                            .text_color(rgb(FAINT))
                                            .child(ws_hint),
                                    )
                                }),
                        ),
                )
                .when(!ws_path.is_empty(), |d| {
                    d.child(
                        div()
                            .id(("nav-ws-term", ws_idx))
                            .flex_none()
                            .w(px(20.))
                            .h(px(20.))
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.))
                            .font_family("Consolas")
                            .text_color(rgb(FAINT))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .child(">_")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_external_terminal_at(std::path::Path::new(&ws_path_term), cx);
                            })),
                    )
                })
                .child(
                    div()
                        .id(("nav-ws-add", ws_idx))
                        .flex_none()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded_md()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                        .child("+")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.create_empty_graph_in_workspace(ws_path_add.clone(), cx);
                        })),
                )
                .when(is_empty_ws, |d| {
                    d.child(
                        div()
                            .id(("nav-ws-rm", ws_idx))
                            .flex_none()
                            .w(px(20.))
                            .h(px(20.))
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(RED, 0x22)).text_color(rgb(RED)))
                            .child("×")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remove_workspace(ws_path_rm.clone(), cx);
                            })),
                    )
                });

            let mut group_el = div().flex().flex_col().gap_0p5().child(header);

            if !collapsed {
                if graphs.is_empty() {
                    group_el = group_el.child(
                        div()
                            .pl_5()
                            .py_1()
                            .text_size(px(11.))
                            .text_color(rgb(FAINT))
                            .child("그래프 없음"),
                    );
                } else {
                    let mut rows = div().flex().flex_col().gap_0p5().pl_1p5();
                    for meta in graphs {
                        let gid = meta.id.clone();
                        let is_active = gid == self.active_graph_id;
                        let is_renaming = self
                            .renaming_graph
                            .as_ref()
                            .is_some_and(|(rid, _, _)| rid == &gid);

                        if is_renaming {
                            let input = self.renaming_graph.as_ref().unwrap().1.clone();
                            let rename_row = div()
                                .key_context("GraphRename")
                                .on_action(cx.listener(|this, _: &CancelRename, window, cx| {
                                    this.cancel_rename(window, cx);
                                }))
                                .flex()
                                .items_center()
                                .gap_1()
                                .pl_2()
                                .pr_1()
                                .py_1()
                                .rounded_md()
                                .border_l_2()
                                .border_color(if is_active {
                                    rgb(ACCENT)
                                } else {
                                    rgb(BORDER_STRONG)
                                })
                                .bg(rgb(RAISED))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(BG))
                                        .border_1()
                                        .border_color(rgb(ACCENT))
                                        .text_xs()
                                        .text_color(rgb(TEXT))
                                        .child(input),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("nav-ren-ok-{gid}")))
                                        .flex_none()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded_sm()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(rgb(ACCENT))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(alpha(ACCENT, 0x22)))
                                        .child("✓")
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.commit_rename(window, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("nav-ren-no-{gid}")))
                                        .flex_none()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded_sm()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(rgb(FAINT))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(BG)).text_color(rgb(TEXT)))
                                        .child("×")
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.cancel_rename(window, cx);
                                        })),
                                );
                            rows = rows.child(rename_row);
                            continue;
                        }

                        let summary = self.graph_live_status(&gid, meta.node_count);
                        let badge = badge_for(summary, is_active);

                        let badge_el: AnyElement = match badge.pill_color {
                            Some(c) => div()
                                .flex_none()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(alpha(c, 0x22))
                                .text_size(px(10.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(c))
                                .child(badge.label)
                                .into_any_element(),
                            None => div()
                                .flex_none()
                                .text_size(px(10.5))
                                .text_color(rgb(FAINT))
                                .child(badge.label)
                                .into_any_element(),
                        };

                        let gid_switch = gid.clone();
                        let gid_rename = gid.clone();
                        let gid_delete = gid.clone();

                        let row = div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl_2()
                            .pr_1()
                            .py_1()
                            .rounded_md()
                            .border_l_2()
                            .when(is_active, |d| d.border_color(rgb(ACCENT)).bg(rgb(RAISED)))
                            .when(!is_active, |d| {
                                d.border_color(gpui::transparent_black())
                                    .hover(|s| s.bg(alpha(RAISED, 0x80)))
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("nav-g-{gid}")))
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .py_0p5()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.switch_graph(gid_switch.clone(), cx);
                                    }))
                                    .child(dot(badge.dot_color, 6.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_xs()
                                            .font_weight(if is_active {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_active {
                                                rgb(TEXT)
                                            } else {
                                                rgb(MUTED)
                                            })
                                            .child(meta.name.clone()),
                                    )
                                    .child(badge_el),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("nav-ren-{gid}")))
                                    .flex_none()
                                    .w(px(18.))
                                    .h(px(18.))
                                    .rounded_sm()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.))
                                    .text_color(rgb(FAINT))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(BG)).text_color(rgb(TEXT)))
                                    .child("✎")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.start_rename(gid_rename.clone(), window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("nav-del-{gid}")))
                                    .flex_none()
                                    .w(px(18.))
                                    .h(px(18.))
                                    .rounded_sm()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.))
                                    .text_color(rgb(FAINT))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(alpha(RED, 0x22)).text_color(rgb(RED)))
                                    .child("×")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.delete_graph_by_id(gid_delete.clone(), cx);
                                    })),
                            );

                        rows = rows.child(row);
                    }
                    group_el = group_el.child(rows);
                }
            }

            sections.push(group_el.into_any_element());
        }

        let nav_header = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child("워크스페이스"),
            )
            .child(
                div()
                    .id("nav-add-folder")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(rgb(RAISED))
                            .border_color(rgb(BORDER_STRONG))
                            .text_color(rgb(TEXT))
                    })
                    .child("+ 폴더")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.add_workspace_folder(cx);
                    })),
            );

        div()
            .w(px(NAV_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(nav_header)
            .child(
                div()
                    .id("nav-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .children(sections),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_home_prefix_cleanly() {
        assert_eq!(short_path_with_home("", Some(r"C:\Users\hyeon")), "");
        assert_eq!(
            short_path_with_home(r"C:\Users\hyeon\projects\ai-graph", Some(r"C:\Users\hyeon")),
            r"~\projects\ai-graph"
        );
        assert_eq!(short_path_with_home(r"C:\Users\hyeon", Some(r"C:\Users\hyeon\")), "~");
        // Does not match partial sibling directory names.
        assert_eq!(
            short_path_with_home(r"C:\Users\hyeon2\work", Some(r"C:\Users\hyeon")),
            r"C:\Users\hyeon2\work"
        );
        assert_eq!(short_path_with_home(r"D:\work\repo", Some(r"C:\Users\hyeon")), r"D:\work\repo");
    }

    #[test]
    fn badge_priority_running_over_waiting_over_error_over_idle() {
        let b = badge_for(
            GraphStatusSummary { running: 2, waiting: 1, error: 1, node_count: 4 },
            false,
        );
        assert_eq!(b.dot_color, ACCENT);
        assert_eq!(b.label, "2 실행");
        assert_eq!(b.pill_color, Some(ACCENT));

        let b = badge_for(
            GraphStatusSummary { running: 0, waiting: 1, error: 2, node_count: 3 },
            false,
        );
        assert_eq!(b.dot_color, BLUE);
        assert_eq!(b.label, "대기");
        assert_eq!(b.pill_color, Some(BLUE));

        let b = badge_for(
            GraphStatusSummary { running: 0, waiting: 0, error: 1, node_count: 3 },
            false,
        );
        assert_eq!(b.dot_color, RED);
        assert_eq!(b.label, "오류");
        assert_eq!(b.pill_color, Some(RED));

        let b = badge_for(
            GraphStatusSummary { running: 0, waiting: 0, error: 0, node_count: 5 },
            false,
        );
        assert_eq!(b.dot_color, BORDER_STRONG);
        assert_eq!(b.label, "5명");
        assert_eq!(b.pill_color, None);

        let b_active = badge_for(
            GraphStatusSummary { running: 0, waiting: 0, error: 0, node_count: 5 },
            true,
        );
        assert_eq!(b_active.dot_color, MUTED);
    }
}
