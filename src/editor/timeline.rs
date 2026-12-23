//! Request/reply timeline view: hierarchical tree cards with live duration counters,
//! status filters, Markdown-rendered expanded content, and quick node navigation.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, HighlightStyle, MouseButton, SharedString, StyledText, div,
    prelude::*, px, relative, rgb,
};

use crate::drawing::figure::Place;
use crate::runtime::{
    JoinedMessages, Party, ReqId, Request, RequestStatus, Usage, build_request_tree, format_duration_ms,
    subtree_cost_gaps, subtree_usage,
};

use super::GraphEditor;
use super::components::{PARTIAL_COST_TIP, UsageLabel, chip, copy_button, cost_label, dot, ghost, tip};
use super::figure::fold_figures;
use super::markdown::render_markdown;
use super::message_menu::MessageTarget;
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, FAINT, FS_META, GREEN, MONO, MUTED, PURPLE, RED, SURFACE, TEXT,
    alpha, fmt_tokens, preview,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineFilter {
    All,
    Open,
    Errors,
}

impl GraphEditor {
    pub(super) fn render_timeline(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        self.log_views.begin_frame(format!("timeline:{}", self.active_graph_id));
        self.log_views.keep_in_view(&self.act.tl_scroll);
        let (all_reqs, names) = {
            let s = self.runtime.lock();
            let reqs: Vec<Request> = s.requests.values().cloned().collect();
            let mut names: HashMap<u64, String> = HashMap::new();
            for n in &s.graph.nodes {
                names.insert(n.id, n.name.clone());
            }
            (reqs, names)
        };
        // Before filtering: a hidden child still counts.
        let totals = subtree_usage(&all_reqs);
        let cost_gaps = subtree_cost_gaps(&all_reqs);
        let joined = JoinedMessages::of(all_reqs.iter());
        let total_count = all_reqs.len() - joined.len();
        let open_count = all_reqs.iter().filter(|r| r.open).count();
        let error_count = all_reqs.iter().filter(|r| r.status == RequestStatus::Error).count();
        let finished_count = total_count.saturating_sub(open_count);

        let name_of = |id: u64| {
            self.graph
                .node(id)
                .map(|n| n.name.clone())
                .or_else(|| names.get(&id).cloned())
                .unwrap_or_else(|| if id == 0 { "사용자".to_string() } else { format!("#{id}") })
        };
        let party_name = |p: Party| match p {
            Party::User => "사용자".to_string(),
            Party::Node(id) => name_of(id),
        };
        // A question to the user goes to `사용자`, not to an agent 0 (ask-user spec 2.1).
        // An older backend's question has no `ask`, but went to 0 all the same.
        let to_user = |r: &Request| r.went_to_user(&self.graph);
        let to_name = |r: &Request| if to_user(r) { "사용자".to_string() } else { name_of(r.to) };

        // Agent chips: everyone who sent or received a request.
        let mut involved: Vec<(u64, String)> = all_reqs
            .iter()
            .flat_map(|r| [(!to_user(r)).then_some(r.to), if let Party::Node(n) = r.from { Some(n) } else { None }])
            .flatten()
            .collect::<std::collections::BTreeSet<u64>>()
            .into_iter()
            .map(|id| (id, name_of(id)))
            .collect();
        involved.sort_by(|a, b| a.1.cmp(&b.1));

        let query = self.act.tl_search.query.to_lowercase();
        self.log_views.set_highlight(&query);
        let agents = &self.act.tl_agents;
        let filtered = shown_cards(&all_reqs, &joined, self.timeline_filter, agents, |r| {
            request_matches(r, &query, &party_name(r.from), &to_name(r))
        });
        let by_id: HashMap<u64, &Request> = filtered.iter().map(|r| (r.id, r)).collect();
        // When each message shown inside another request was sent.
        let sent_at: HashMap<ReqId, &str> = all_reqs
            .iter()
            .filter(|r| joined.shown_in(r.id).is_some())
            .map(|r| (r.id, r.created_at.as_str()))
            .collect();
        let ordered = build_request_tree(&filtered);
        let now_ms = chrono::Local::now().timestamp_millis();
        let focus = self.act.tl_focus;

        let rows: Vec<(u64, AnyElement)> = ordered
            .into_iter()
            .filter_map(|(rid, depth)| {
                let req = *by_id.get(&rid)?;
                let expanded = self.expanded_requests.contains(&rid);
                let from_label = match req.from {
                    Party::User => "사용자".to_string(),
                    Party::Node(id) => name_of(id),
                };
                let to_label = to_name(req);
                let (st_label, st_color) = match req.status {
                    RequestStatus::Open if req.is_user_question() => ("답 기다림".to_string(), AMBER),
                    RequestStatus::Open if req.pending > 0 => (format!("대기 · 자식 {}", req.pending), BLUE),
                    RequestStatus::Open => ("진행 중".to_string(), ACCENT),
                    RequestStatus::Answered => ("완료".to_string(), GREEN),
                    RequestStatus::Error => ("오류".to_string(), RED),
                    RequestStatus::Interrupted => ("중단".to_string(), MUTED),
                    RequestStatus::Cancelled => (cancelled_label(req), MUTED),
                };
                let dur = if req.created_ms > 0 {
                    let end = req.finished_ms.unwrap_or(now_ms);
                    Some(format_duration_ms(end - req.created_ms))
                } else {
                    None
                };
                let from_node = match req.from {
                    Party::Node(id) if self.graph.node(id).is_some() => Some(id),
                    _ => None,
                };
                let to_node = self.graph.node(req.to).map(|n| n.id).filter(|_| !to_user(req));
                // A question can't be sent again: its request can (ask-user spec 2.1).
                let can_retry = req.ask.is_none() && !to_user(req);
                let reply_preview = req.reply.as_deref().map(|r| preview(&fold_figures(r), 110));
                let full_reply = req.reply.clone();
                let full_content = req.content.clone();
                let added: Vec<(&String, Option<ReqId>)> = req.added.iter().zip(joined.added_from(req)).collect();
                let late = req.late_replies;
                let usage = usage_label(&req.usage, totals.get(&rid).unwrap_or(&req.usage), cost_gaps.contains(&rid));
                let indent = (depth.min(4) as f32) * 16.0;

                let req_copy_key = format!("tl-req-cp-{rid}");
                let rep_copy_key = format!("tl-rep-cp-{rid}");
                let req_copied = self.copied_key.as_deref() == Some(req_copy_key.as_str());
                let rep_copied = self.copied_key.as_deref() == Some(rep_copy_key.as_str());

                let expanded_content = expanded.then(|| {
                    let req_md = render_markdown(
                        &format!("tl-req-{rid}"),
                        &full_content,
                        Place::Finished,
                        self.copied_key.as_deref(),
                        &self.log_views,
                        cx,
                    );
                    let req_raw = full_content.clone();
                    let req_key = req_copy_key.clone();

                    let reply_block = full_reply.map(|r| {
                        let rep_md = render_markdown(
                            &format!("tl-rep-{rid}"),
                            &r,
                            Place::Finished,
                            self.copied_key.as_deref(),
                            &self.log_views,
                            cx,
                        );
                        let rep_raw = r;
                        let rep_key = rep_copy_key.clone();
                        div()
                            .p_3()
                            .rounded_lg()
                            .bg(alpha(st_color, 0x10))
                            .border_1()
                            .border_color(alpha(st_color, 0x44))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(st_color))
                                            .child("응답"),
                                    )
                                    .child(
                                        copy_button(SharedString::from(format!("btn-{rep_copy_key}")), rep_copied)
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.copy_text(rep_key.clone(), rep_raw.clone(), cx);
                                            })),
                                    ),
                            )
                            .child(rep_md)
                    });

                    let added_blocks: Vec<AnyElement> = added
                        .iter()
                        .enumerate()
                        .map(|(i, &(text, from))| {
                            let words = render_markdown(
                                &format!("tl-add-{rid}-{i}"),
                                text,
                                Place::Finished,
                                self.copied_key.as_deref(),
                                &self.log_views,
                                cx,
                            );
                            let copy_key = format!("tl-add-cp-{rid}-{i}");
                            let copied = self.copied_key.as_deref() == Some(copy_key.as_str());
                            let button = copy_button(SharedString::from(format!("btn-{copy_key}")), copied);
                            let raw = text.clone();
                            let sent = from.map(|m| added_source(m, sent_at.get(&m).copied().unwrap_or_default()));
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(rgb(BG))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_x_2()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(MUTED))
                                                        .child("덧붙임"),
                                                )
                                                .children(sent.map(|sent| {
                                                    div().text_size(px(FS_META)).text_color(rgb(FAINT)).child(sent)
                                                })),
                                        )
                                        .child(button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(copy_key.clone(), raw.clone(), cx);
                                        }))),
                                )
                                .child(words)
                                .into_any_element()
                        })
                        .collect();

                    div()
                        .mt_1()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(rgb(BG))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(MUTED))
                                                .child("요청 내용"),
                                        )
                                        .child(
                                            copy_button(SharedString::from(format!("btn-{req_copy_key}")), req_copied)
                                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.copy_text(req_key.clone(), req_raw.clone(), cx);
                                                })),
                                        ),
                                )
                                .child(req_md),
                        )
                        .children(added_blocks)
                        .children(reply_block)
                        .child(
                            div()
                                .pt_1()
                                .flex()
                                .flex_wrap()
                                .gap_1p5()
                                .when_some(from_node, |d, fid| {
                                    d.child(
                                        chip(("tl-from", rid), format!("← {from_label} 활동 보기"), false).on_click(
                                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.jump_to_log_request(fid, rid, cx);
                                            }),
                                        ),
                                    )
                                })
                                .when_some(to_node, |d, tid| {
                                    d.child(chip(("tl-to", rid), format!("→ {to_label} 활동 보기"), false).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.jump_to_log_request(tid, rid, cx);
                                        }),
                                    ))
                                }),
                        )
                });

                let card_body = div()
                    .id(("tl-req", rid))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3p5()
                    .py_3()
                    .rounded_xl()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(if focus == Some(rid) {
                        rgb(ACCENT)
                    } else if req.open {
                        alpha(st_color, 0x88)
                    } else {
                        rgb(BORDER)
                    })
                    .cursor_pointer()
                    .hover(|s| s.border_color(rgb(BORDER_STRONG)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_requests.remove(&rid) {
                            this.expanded_requests.insert(rid);
                        }
                        cx.notify();
                    }))
                    .when(req.from == Party::User, |d| {
                        d.on_mouse_down(MouseButton::Right, Self::open_message_menu(MessageTarget::Request(rid), cx))
                    })
                    // Header row: #id pill + route + status badge
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(rgb(BG))
                                    .text_size(px(11.))
                                    .font_family(MONO)
                                    .text_color(rgb(MUTED))
                                    .child(format!("#{rid}")),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(format!("{from_label} → {to_label}")),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(alpha(st_color, 0x22))
                                    .border_1()
                                    .border_color(alpha(st_color, 0x55))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(st_color))
                                    .child(dot(st_color, 5.))
                                    .child(st_label),
                            ),
                    )
                    // Full-width text rows avoid zero-width measurements in nested wrapping flex rows.
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(req.created_at.clone())
                                    .when_some(dur, |d, t| {
                                        d.child(div().text_color(rgb(MUTED)).child(format!("· {t}")))
                                    })
                                    .when(late > 0, |d| {
                                        d.child(div().text_color(rgb(PURPLE)).child(format!("· 늦은 답장 {late}")))
                                    })
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex_grow_1()
                                            .max_w_full()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_end()
                                            .gap_2()
                                            .when(
                                                can_retry
                                                    && matches!(
                                                        req.status,
                                                        RequestStatus::Error | RequestStatus::Interrupted
                                                    ),
                                                |d| {
                                                    d.child(
                                                        ghost(("tl-retry", rid))
                                                            .max_w_full()
                                                            .whitespace_normal()
                                                            .px_2()
                                                            .py_0p5()
                                                            .text_xs()
                                                            .text_color(rgb(ACCENT))
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .whitespace_normal()
                                                                    .child("↻ 다시 보내기"),
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _: &ClickEvent, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.retry_request(rid, cx);
                                                                },
                                                            )),
                                                    )
                                                },
                                            )
                                            .child(
                                                div().text_size(px(11.)).text_color(rgb(FAINT)).child(if expanded {
                                                    "접기 ▾"
                                                } else {
                                                    "자세히 ▸"
                                                }),
                                            ),
                                    ),
                            )
                            .when_some(usage, |d, t| {
                                d.child(
                                    div()
                                        .id(("tl-usage", rid))
                                        .w_full()
                                        .whitespace_normal()
                                        .child(format!("· {}", t.text))
                                        .when(t.partial_cost, |d| d.tooltip(tip(PARTIAL_COST_TIP))),
                                )
                            }),
                    )
                    // Collapsed preview
                    .when(!expanded, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .line_height(relative(1.5))
                                .text_color(rgb(MUTED))
                                .child(preview(&fold_figures(&full_content), 120)),
                        )
                        .children(added.iter().map(|&(text, from)| {
                            let (line, number) = added_line(&preview(&fold_figures(text), 110), from);
                            let faint = HighlightStyle { color: Some(rgb(FAINT).into()), ..Default::default() };
                            div()
                                .text_xs()
                                .line_height(relative(1.5))
                                .text_color(rgb(MUTED))
                                .child(StyledText::new(line).with_highlights(number.map(|at| (at, faint))))
                        }))
                        .when_some(reply_preview, |d, r| {
                            d.child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_r_md()
                                    .bg(alpha(st_color, 0x0e))
                                    .border_l_2()
                                    .border_color(alpha(st_color, 0x88))
                                    .text_xs()
                                    .line_height(relative(1.45))
                                    .text_color(rgb(TEXT))
                                    .child(format!("↳ {r}")),
                            )
                        })
                    })
                    // Expanded full markdown view
                    .children(expanded_content);

                Some((
                    rid,
                    div()
                        .w_full()
                        .relative()
                        .pl(px(indent + if depth > 0 { 12. } else { 0. }))
                        .flex()
                        .flex_col()
                        .when(depth > 0, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .left(px(indent))
                                    .top_0()
                                    .bottom_0()
                                    .w(px(2.))
                                    .rounded_full()
                                    .bg(if req.open { alpha(st_color, 0x99) } else { rgb(BORDER_STRONG) }),
                            )
                        })
                        .child(card_body)
                        .into_any_element(),
                ))
            })
            .collect();

        let focus_idx = focus.and_then(|f| rows.iter().position(|(rid, _)| *rid == f));
        if self.act.tl_jump.replace(false)
            && let Some(i) = focus_idx
        {
            self.act.tl_scroll.scroll_to_top_of_item(i);
        }
        let rows_len = rows.len();
        let items: Vec<AnyElement> = rows.into_iter().map(|(_, el)| el).collect();
        let shown_count = rows_len;
        let empty = items.is_empty();
        self.log_views.finish_frame();
        let scroll = self.act.tl_scroll.clone();
        let by = move |dy| scroll.set_offset(scroll.offset() - gpui::point(px(0.), dy));
        let selection = crate::text_input::select::selection_layer(&self.log_views.group, by, cx);
        div()
            .relative()
            .child(selection)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .py_2p5()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        chip("tl-all", format!("전체 {total_count}"), self.timeline_filter == TimelineFilter::All)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.timeline_filter = TimelineFilter::All;
                                cx.notify();
                            })),
                    )
                    .child(
                        chip("tl-open", format!("진행 중 {open_count}"), self.timeline_filter == TimelineFilter::Open)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.timeline_filter = TimelineFilter::Open;
                                cx.notify();
                            })),
                    )
                    .child(
                        chip("tl-err", format!("오류 {error_count}"), self.timeline_filter == TimelineFilter::Errors)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.timeline_filter = TimelineFilter::Errors;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .when(finished_count > 0, |d| {
                        d.child(ghost("tl-clear").px_2().py_0p5().text_xs().child("끝난 요청 정리").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.runtime.clear_completed_requests();
                                this.expanded_requests.clear();
                                cx.notify();
                            }),
                        ))
                    }),
            )
            // Search row and agent chips.
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .py_1p5()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(BG))
                                    .border_1()
                                    .border_color(rgb(BORDER_STRONG))
                                    .child(self.act.tl_search.input.clone()),
                            )
                            .when(!self.act.tl_search.query.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(rgb(FAINT))
                                        .child(format!("{}건", shown_count)),
                                )
                            }),
                    )
                    .when(involved.len() > 1, |d| {
                        d.child(div().flex().flex_wrap().gap_1p5().children(involved.iter().map(|(id, name)| {
                            let id = *id;
                            let on = self.act.tl_agents.contains(&id);
                            chip(("tl-agent", id), name.clone(), on).on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    if !this.act.tl_agents.remove(&id) {
                                        this.act.tl_agents.insert(id);
                                    }
                                    cx.notify();
                                },
                            ))
                        })))
                    }),
            )
            .child(
                div()
                    .id("timeline-list")
                    .track_scroll(&self.act.tl_scroll)
                    .flex_1()
                    .min_w_0()
                    .w_full()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .when(empty, |d| {
                        d.child(
                            div()
                                .pt_10()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(MUTED))
                                        .child("표시할 요청이 없어요"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(FAINT))
                                        .child("에이전트에 메시지를 보내면 요청↔응답 흐름이 여기 표시돼요"),
                                ),
                        )
                    })
                    .children(items),
            )
    }
}

/// What a request used, and the total with the requests it led to when those used something too.
/// `None` when nothing was reported.
fn usage_label(own: &Usage, total: &Usage, cost_gaps: bool) -> Option<UsageLabel> {
    let text = |u: &Usage, gaps| {
        let mut t = format!("{} 토큰", fmt_tokens(u.input_tokens.saturating_add(u.output_tokens)));
        if let Some(cost) = cost_label(u, gaps, 3) {
            t.push_str(&format!(" · {}", cost.text));
        }
        t
    };
    let label = if !total.has_usage {
        return None;
    } else if total == own {
        text(total, cost_gaps)
    } else if own.has_usage {
        format!("{} (하위 포함 {})", text(own, false), text(total, cost_gaps))
    } else {
        format!("하위 합계 {}", text(total, cost_gaps))
    };
    Some(UsageLabel { text: label, partial_cost: total.has_cost && cost_gaps })
}

/// A folded card's line for words that joined it, and where in it the number of the waiting
/// message they came from is (steer spec 4).
fn added_line(words: &str, from: Option<ReqId>) -> (String, Option<Range<usize>>) {
    let Some(from) = from else { return (format!("덧붙임 · {words}"), None) };
    let (head, number) = ("덧붙임 ", format!("#{from}"));
    let at = head.len()..head.len() + number.len();
    (format!("{head}{number} · {words}"), Some(at))
}

/// The waiting message `from` that joined words came from, and when it was sent.
fn added_source(from: ReqId, sent_at: &str) -> String {
    if sent_at.is_empty() { format!("#{from}") } else { format!("#{from} · {sent_at} 보냄") }
}

/// How a cancelled request reads: one the user passed on joined another (steer spec 4). Only one
/// with a card of its own shows it (see [`JoinedMessages`]).
fn cancelled_label(r: &Request) -> String {
    r.joined_into.map_or_else(|| "취소".to_string(), |n| format!("#{n}에 덧붙임"))
}

/// The requests that get a card with `filter`, the agent chips and the search (`matches`) as they
/// are. A message shown inside another request has none: the chips and the search find that one by
/// the message too.
fn shown_cards(
    requests: &[Request],
    joined: &JoinedMessages,
    filter: TimelineFilter,
    agents: &HashSet<u64>,
    matches: impl Fn(&Request) -> bool,
) -> Vec<Request> {
    let mut messages: HashMap<ReqId, Vec<&Request>> = HashMap::new();
    for m in requests {
        if let Some(shown_in) = joined.shown_in(m.id) {
            messages.entry(shown_in).or_default().push(m);
        }
    }
    let found = |r: &Request, by: &dyn Fn(&Request) -> bool| {
        by(r) || messages.get(&r.id).is_some_and(|inside| inside.iter().any(|m| by(m)))
    };
    requests
        .iter()
        .filter(|r| joined.shown_in(r.id).is_none())
        .filter(|r| match filter {
            TimelineFilter::All => true,
            TimelineFilter::Open => r.open,
            TimelineFilter::Errors => r.status == RequestStatus::Error,
        })
        .filter(|r| found(r, &|r| request_has_agent(r, agents)) && found(r, &matches))
        .cloned()
        .collect()
}

/// True when no agent chip is on, or the request was sent by / to one of the chosen agents.
fn request_has_agent(r: &Request, agents: &HashSet<u64>) -> bool {
    agents.is_empty() || agents.contains(&r.to) || matches!(r.from, Party::Node(n) if agents.contains(&n))
}

/// Timeline search: `query_lower` (already lowercase) against the request text, the words that
/// joined it, reply, the sender and receiver names, and `#id`.
fn request_matches(r: &Request, query_lower: &str, from_name: &str, to_name: &str) -> bool {
    query_lower.is_empty()
        || r.content.to_lowercase().contains(query_lower)
        || r.added.iter().any(|words| words.to_lowercase().contains(query_lower))
        || r.reply.as_deref().is_some_and(|x| x.to_lowercase().contains(query_lower))
        || from_name.to_lowercase().contains(query_lower)
        || to_name.to_lowercase().contains(query_lower)
        || format!("#{}", r.id).contains(query_lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: u64, from: Party, to: u64, content: &str, reply: Option<&str>) -> Request {
        Request { id, from, to, content: content.into(), reply: reply.map(String::from), ..Default::default() }
    }

    #[test]
    fn search_matches_text_reply_names_and_ids() {
        let r = req(42, Party::Node(1), 2, "Fix the Panic in parser", Some("고쳤어요"));
        assert!(request_matches(&r, "", "a", "b"));
        assert!(request_matches(&r, "panic", "a", "b"));
        assert!(request_matches(&r, "고쳤", "a", "b"));
        assert!(request_matches(&r, "reviewer", "Lead", "Reviewer"));
        assert!(request_matches(&r, "#42", "a", "b"));
        assert!(!request_matches(&r, "missing", "a", "b"));
    }

    #[test]
    fn usage_shows_the_total_only_when_children_used_something() {
        let used = |input_tokens, cost_usd: f64| Usage {
            input_tokens,
            cost_usd,
            has_usage: true,
            has_cost: cost_usd > 0.0,
            ..Default::default()
        };
        let none = Usage::default();
        assert_eq!(usage_label(&none, &none, false), None);
        assert_eq!(usage_label(&used(950, 0.0), &used(950, 0.0), true).unwrap().text, "950 토큰");
        assert_eq!(
            usage_label(&used(950, 0.01), &used(12_345, 0.25), false),
            Some(UsageLabel {
                text: "950 토큰 · $0.010 (하위 포함 12.3k 토큰 · $0.250)".into(), partial_cost: false
            })
        );
        assert_eq!(usage_label(&none, &used(10, 0.0), true).unwrap().text, "하위 합계 10 토큰");
    }

    #[test]
    fn usage_marks_only_the_known_part_of_a_child_total() {
        let own = Usage { input_tokens: 950, cost_usd: 0.01, has_usage: true, has_cost: true, ..Default::default() };
        let total = Usage { input_tokens: 12_345, ..own };
        assert_eq!(
            usage_label(&own, &total, true),
            Some(UsageLabel {
                text: "950 토큰 · $0.010 (하위 포함 12.3k 토큰 · $0.010+)".into(), partial_cost: true
            })
        );
    }

    #[test]
    fn usage_without_any_known_cost_stays_token_only() {
        let own = Usage { input_tokens: 950, has_usage: true, ..Default::default() };
        let total = Usage { input_tokens: 12_345, ..own };
        assert_eq!(
            usage_label(&own, &total, true),
            Some(UsageLabel { text: "950 토큰 (하위 포함 12.3k 토큰)".into(), partial_cost: false })
        );
    }

    #[test]
    fn usage_without_children_keeps_the_existing_cost_label() {
        let own = Usage { input_tokens: 950, cost_usd: 0.01, has_usage: true, has_cost: true, ..Default::default() };
        assert_eq!(
            usage_label(&own, &own, false),
            Some(UsageLabel { text: "950 토큰 · $0.010".into(), partial_cost: false })
        );
    }

    #[test]
    fn usage_can_show_only_the_child_total_with_or_without_cost_gaps() {
        let total = Usage { input_tokens: 950, cost_usd: 0.25, has_usage: true, has_cost: true, ..Default::default() };
        assert_eq!(
            usage_label(&Usage::default(), &total, false),
            Some(UsageLabel { text: "하위 합계 950 토큰 · $0.250".into(), partial_cost: false })
        );
        assert_eq!(
            usage_label(&Usage::default(), &total, true),
            Some(UsageLabel { text: "하위 합계 950 토큰 · $0.250+".into(), partial_cost: true })
        );
    }

    #[test]
    fn a_request_that_joined_another_says_which() {
        let mut r = req(7, Party::User, 1, "m", None);
        assert_eq!(cancelled_label(&r), "취소");
        r.joined_into = Some(12);
        assert_eq!(cancelled_label(&r), "#12에 덧붙임");
    }

    #[test]
    fn agent_chips_match_either_end_of_a_request() {
        let r = req(1, Party::Node(1), 2, "x", None);
        let user = req(2, Party::User, 3, "x", None);
        let none = HashSet::new();
        let only_two: HashSet<u64> = [2].into();
        let only_one: HashSet<u64> = [1].into();
        assert!(request_has_agent(&r, &none));
        assert!(request_has_agent(&r, &only_two));
        assert!(request_has_agent(&r, &only_one));
        assert!(!request_has_agent(&user, &only_one));
        assert!(request_has_agent(&user, &[3].into()));
    }

    /// Request 484 of the lead's with three added words: from waiting messages 485 and 486, and
    /// one typed right in; 487 joined it too, but its words are not there.
    fn joined_team() -> Vec<Request> {
        let message = |id, content: &str| Request {
            status: RequestStatus::Cancelled,
            joined_into: Some(484),
            finished_ms: Some(id as i64),
            ..req(id, Party::User, 2, content, None)
        };
        let mut n = req(484, Party::Node(1), 2, "Fix the parser", Some("고쳤어요"));
        n.status = RequestStatus::Answered;
        n.added = vec!["Use Tabs".into(), "look in docs".into(), "마지막 줄".into()];
        let failed = Request { status: RequestStatus::Error, ..req(490, Party::User, 3, "docs of qa", None) };
        let open = Request { open: true, ..req(491, Party::User, 1, "next", None) };
        vec![n, message(485, "Use Tabs"), message(486, "마지막 줄"), message(487, "gone"), failed, open]
    }

    fn party(id: u64) -> &'static str {
        ["", "Lead", "Dev", "QA"][id as usize]
    }

    fn found(r: &Request, query: &str) -> bool {
        let from = if let Party::Node(n) = r.from { party(n) } else { "사용자" };
        request_matches(r, query, from, party(r.to))
    }

    fn cards(reqs: &[Request], filter: TimelineFilter, agents: &[u64], query: &str) -> Vec<u64> {
        let joined = JoinedMessages::of(reqs.iter());
        let agents = agents.iter().copied().collect();
        shown_cards(reqs, &joined, filter, &agents, |r| found(r, query)).iter().map(|r| r.id).collect()
    }

    #[test]
    fn a_message_shown_inside_another_request_has_no_card_and_is_found_by_that_ones() {
        use TimelineFilter::{All, Errors, Open};
        let reqs = joined_team();
        assert_eq!(cards(&reqs, All, &[], ""), [484, 487, 490, 491]);
        assert_eq!(reqs.len() - JoinedMessages::of(reqs.iter()).len(), 4, "`전체` counts the cards");
        assert_eq!(cards(&reqs, Open, &[], ""), [491]);
        assert_eq!(cards(&reqs, Errors, &[], ""), [490]);
        // Its number, its words and its sender.
        assert_eq!(cards(&reqs, All, &[], "#485"), [484]);
        assert_eq!(cards(&reqs, All, &[], "use tabs"), [484]);
        assert_eq!(cards(&reqs, All, &[], "사용자"), [484, 487, 490, 491]);
        // Words typed right in; one whose words aren't there keeps its card.
        assert_eq!(cards(&reqs, All, &[], "in docs"), [484]);
        assert_eq!(cards(&reqs, All, &[], "#487"), [487]);
        assert_eq!(cards(&reqs, All, &[], "nowhere"), [0; 0]);
        assert_eq!(cards(&reqs, All, &[2], ""), [484, 487]);
        assert_eq!(cards(&reqs, All, &[3], "#485"), [0; 0]);
        // While the request is open, its message's number finds it among the open ones too.
        let mut open = reqs.clone();
        (open[0].open, open[0].status) = (true, RequestStatus::Open);
        assert_eq!(cards(&open, Open, &[], "#486"), [484]);
    }

    /// Whatever would list a message lists the request it is shown in.
    #[test]
    fn no_filter_hides_the_request_a_message_is_shown_in() {
        let reqs = joined_team();
        let joined = JoinedMessages::of(reqs.iter());
        let nothing = JoinedMessages::default();
        let mut checked = 0;
        for filter in [TimelineFilter::All, TimelineFilter::Open, TimelineFilter::Errors] {
            for agents in [vec![], vec![1], vec![2], vec![3], vec![1, 3]] {
                let agents: HashSet<u64> = agents.into_iter().collect();
                for query in ["", "#48", "#485", "#486", "use tabs", "마지막", "사용자", "lead", "dev", "docs"] {
                    let list = |joined: &JoinedMessages| -> HashSet<u64> {
                        shown_cards(&reqs, joined, filter, &agents, |r| found(r, query)).iter().map(|r| r.id).collect()
                    };
                    let (before, now) = (list(&nothing), list(&joined));
                    for id in before {
                        let card = joined.shown_in(id).unwrap_or(id);
                        assert!(now.contains(&card), "{id}: {filter:?} {agents:?} {query:?}");
                        checked += usize::from(card != id);
                    }
                }
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn added_words_say_which_message_they_were() {
        let (line, number) = added_line("use tabs", Some(485));
        assert_eq!(line, "덧붙임 #485 · use tabs");
        assert_eq!(&line[number.unwrap()], "#485");
        assert_eq!(added_line("use tabs", None), ("덧붙임 · use tabs".to_string(), None));
        assert_eq!(added_source(485, "22:08:22"), "#485 · 22:08:22 보냄");
        assert_eq!(added_source(485, ""), "#485");
    }
}
