//! Activity log panel: deduplicating redundant ReplyOut entries, collapsing tool/thinking
//! noise, filter toggles, Markdown message cards, copy buttons, and the chat composer.

use gpui::{AnyElement, ClickEvent, Context, FontWeight, SharedString, div, img, prelude::*, px, relative, rgb};

use crate::runtime::{LogEntry, LogKind};

use super::GraphEditor;
use super::components::{chip, copy_button, dot, ghost};
use super::markdown::render_markdown;
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, CODE_BG, FAINT, GREEN, LOG_RENDER_MAX, MUTED,
    PANEL, PURPLE, RAISED, RED, SURFACE, TEXT, USER_BUBBLE_BG, alpha, preview,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityFilter {
    All,
    ChatOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedMessage<'a> {
    pub peer: &'a str,
    pub req_id: Option<u64>,
    pub body: &'a str,
}

/// Parses runtime-formatted routed log prefixes such as:
/// - `→ user (req 4): body`
/// - `← lead (req 2): body`
/// - `← helper 답장 (req 3): body`
/// - `→ 그룹 team [m1, m2]: body`
pub fn parse_routed_message(kind: LogKind, text: &str) -> Option<RoutedMessage<'_>> {
    let rest = match kind {
        LogKind::ReplyOut | LogKind::SendOut => text.strip_prefix("→ ")?,
        LogKind::RequestIn | LogKind::ReplyIn => text.strip_prefix("← ")?,
        _ => return None,
    };

    let (header, body) = match rest.split_once(": ") {
        Some((h, b)) => (h, b),
        None => match rest.split_once(':') {
            Some((h, b)) => (h, b.trim_start()),
            None => return None,
        },
    };

    let (peer_part, req_id) = if let Some((before, after)) = header.rsplit_once(" (req ") {
        if let Some(num_str) = after.strip_suffix(')') {
            if let Ok(id) = num_str.trim().parse::<u64>() {
                (before.trim(), Some(id))
            } else {
                (header.trim(), None)
            }
        } else {
            (header.trim(), None)
        }
    } else {
        (header.trim(), None)
    };

    let peer = if kind == LogKind::ReplyIn {
        peer_part.strip_suffix(" 답장").unwrap_or(peer_part).trim()
    } else {
        peer_part
    };

    Some(RoutedMessage { peer, req_id, body })
}

#[derive(Clone, Debug)]
pub enum ActivityItem {
    /// Normal chat / request / reply / error / system message.
    Message(LogEntry),
    /// A `ReplyOut` whose body duplicates the immediately preceding `Assistant` response.
    ReplyDelivered {
        entry: LogEntry,
        target: Option<String>,
        req_id: Option<u64>,
    },
    /// A single `Thinking` / `Tool` / `ToolResult` entry shown as a compact collapsible row.
    CompactWork(LogEntry),
    /// Two or more consecutive `Thinking` / `Tool` / `ToolResult` entries grouped together.
    WorkGroup {
        group_id: u64,
        entries: Vec<LogEntry>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivityStats {
    pub chat_count: usize,
    pub work_count: usize,
}

fn is_work_kind(kind: LogKind) -> bool {
    matches!(kind, LogKind::Thinking | LogKind::Tool | LogKind::ToolResult)
}

fn is_turn_summary_system(e: &LogEntry) -> bool {
    e.kind == LogKind::System && e.text.starts_with("턴 종료 ·")
}

fn normalize_body(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

/// Transforms raw runtime log entries into UI-ready items without mutating runtime data:
/// - Visually merges duplicate `ReplyOut` entries that repeat the latest `Assistant` body
///   into a compact `ReplyDelivered` badge.
/// - Filters or groups `Thinking` / `Tool` / `ToolResult` entries according to `filter`.
pub fn prepare_activity_items(log: &[LogEntry], filter: ActivityFilter) -> (Vec<ActivityItem>, ActivityStats) {
    let mut items = Vec::new();
    let mut stats = ActivityStats::default();
    let mut last_assistant: Option<String> = None;
    let mut work_buf: Vec<LogEntry> = Vec::new();

    let flush_work = |buf: &mut Vec<LogEntry>, out: &mut Vec<ActivityItem>| {
        if buf.len() == 1 {
            out.push(ActivityItem::CompactWork(buf.remove(0)));
        } else if buf.len() >= 2 {
            let group_id = buf[0].seq;
            let entries = std::mem::take(buf);
            out.push(ActivityItem::WorkGroup { group_id, entries });
        }
    };

    for entry in log {
        if is_work_kind(entry.kind) {
            stats.work_count += 1;
            if filter == ActivityFilter::All {
                work_buf.push(entry.clone());
            }
            continue;
        }

        // Flush any buffered work entries before a non-work item.
        if filter == ActivityFilter::All {
            flush_work(&mut work_buf, &mut items);
        }

        match entry.kind {
            LogKind::UserIn | LogKind::RequestIn | LogKind::ReplyIn => {
                last_assistant = None;
                stats.chat_count += 1;
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::Assistant => {
                last_assistant = Some(normalize_body(&entry.text));
                stats.chat_count += 1;
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::ReplyOut => {
                let routed = parse_routed_message(LogKind::ReplyOut, &entry.text);
                let body = normalize_body(routed.as_ref().map(|r| r.body).unwrap_or(&entry.text));
                let is_dup = last_assistant.as_deref().is_some_and(|prev| !prev.is_empty() && prev == body);
                last_assistant = None;
                if is_dup {
                    items.push(ActivityItem::ReplyDelivered {
                        entry: entry.clone(),
                        target: routed.as_ref().map(|r| r.peer.to_string()),
                        req_id: routed.as_ref().and_then(|r| r.req_id),
                    });
                } else {
                    stats.chat_count += 1;
                    items.push(ActivityItem::Message(entry.clone()));
                }
            }
            LogKind::SendOut | LogKind::Error => {
                stats.chat_count += 1;
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::System => {
                if filter == ActivityFilter::ChatOnly && is_turn_summary_system(entry) {
                    continue;
                }
                items.push(ActivityItem::Message(entry.clone()));
            }
            LogKind::Thinking | LogKind::Tool | LogKind::ToolResult => unreachable!(),
        }
    }

    if filter == ActivityFilter::All {
        flush_work(&mut work_buf, &mut items);
    }

    (items, stats)
}

impl GraphEditor {
    pub(super) fn render_activity(&mut self, id: u64, cx: &mut Context<Self>) -> AnyElement {
        self.log_views.begin_frame(format!("activity:{}:{id}", self.active_graph_id));
        let (log, session) = {
            let s = self.runtime.lock();
            s.nodes
                .get(&id)
                .map(|st| {
                    let skip = st.log.len().saturating_sub(LOG_RENDER_MAX);
                    (st.log[skip..].to_vec(), st.session_id.clone())
                })
                .unwrap_or_default()
        };
        let node_meta = self.graph.node(id).map(|n| (n.name.clone(), n.runtime.color()));
        let total = log.last().map_or(0, |e| e.seq as usize + 1);
        if total != self.last_log_len {
            self.last_log_len = total;
            self.log_scroll.scroll_to_bottom();
        }

        let (items, stats) = prepare_activity_items(&log, self.activity_filter);
        let filter_bar = self.render_activity_filter_bar(stats, cx);

        let log_empty = items.is_empty();
        let rendered_items: Vec<AnyElement> = items
            .into_iter()
            .map(|item| self.render_activity_item(item, node_meta.as_ref(), cx))
            .collect();
        self.log_views.finish_frame();

        let log_view = div()
            .id("log")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.log_scroll)
            .px_4()
            .py_4()
            .flex()
            .flex_col()
            .gap_3()
            .when(log_empty, |d| {
                let (title, hint) = if stats.work_count > 0 && self.activity_filter == ActivityFilter::ChatOnly {
                    ("표시할 대화 메시지가 없어요", "상단의 '전체 로그'를 누르면 도구·생각 기록을 볼 수 있어요")
                } else {
                    ("아직 활동이 없어요", "아래에 메시지를 보내면 이 에이전트가 일을 시작해요")
                };
                d.child(
                    div()
                        .pt_10()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1p5()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child(title))
                        .child(div().text_xs().text_color(rgb(FAINT)).child(hint)),
                )
            })
            .children(rendered_items);

        let composer = div()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_3()
            .pt_2()
            .pb_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3p5()
                    .pt_2p5()
                    .pb_2()
                    .rounded_xl()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER_STRONG))
                    .when(!self.pending_images.is_empty(), |d| d.child(self.render_pending_images(cx)))
                    // A definite width all the way down lets the composer wrap (even URLs
                    // without spaces) instead of growing past the panel.
                    .child(
                        div()
                            .id("chat-scroll")
                            .w_full()
                            .min_w_0()
                            .max_h(px(140.))
                            .overflow_x_hidden()
                            .overflow_y_scroll()
                            .child(self.chat.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(rgb(FAINT))
                            .child(
                                div().min_w_0().overflow_hidden().whitespace_nowrap().child(format!(
                                    "세션 {}",
                                    session.as_deref().map(|s| preview(s, 14)).unwrap_or_else(|| "새로 시작".into())
                                )),
                            )
                            .child(div().flex_1())
                            .child(
                                ghost("attach-chat-image")
                                    .flex_none()
                                    .px_2()
                                    .text_xs()
                                    .child("🖼 이미지")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_chat_images(cx))),
                            )
                            .child(
                                div()
                                    .id("send")
                                    .size(px(28.))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(BG))
                                    .font_weight(FontWeight::BOLD)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(0xec9578)))
                                    .child("↑")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.send_chat(cx))),
                            ),
                    ),
            );

        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(filter_bar)
            .child(log_view)
            .child(composer)
            .into_any_element()
    }

    fn render_pending_images(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("pending-chat-images")
            .w_full()
            .min_w_0()
            .flex_none()
            .overflow_x_scroll()
            .pb_1()
            .flex()
            .gap_2()
            .children(self.pending_images.iter().enumerate().map(|(idx, path)| {
                let filename = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
                let remove_path = path.clone();
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_1p5()
                    .rounded_lg()
                    .bg(rgb(CODE_BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        img(path.clone())
                            .id(SharedString::from(format!("pending-chat-image-{idx}")))
                            .flex_none()
                            .size(px(48.))
                            .object_fit(gpui::ObjectFit::Contain)
                            .rounded_md()
                            .with_fallback(|| {
                                div().size(px(48.)).flex().items_center().justify_center()
                                    .text_color(rgb(FAINT)).child("🖼").into_any_element()
                            }),
                    )
                    .child(
                        div().w(px(112.)).overflow_hidden().whitespace_nowrap()
                            .text_xs().text_color(rgb(MUTED)).child(filename),
                    )
                    .child(
                        ghost(("remove-chat-image", idx)).flex_none().px_1().py_0p5().child("×")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.pending_images.retain(|image| image != &remove_path);
                                cx.notify();
                            })),
                    )
            }))
            .into_any_element()
    }

    fn render_activity_filter_bar(&self, stats: ActivityStats, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let chat_label = if stats.chat_count > 0 {
            format!("대화만 · {}", stats.chat_count)
        } else {
            "대화만".to_string()
        };
        let all_label = if stats.work_count > 0 {
            format!("전체 로그 · 도구·생각 {}", stats.work_count)
        } else {
            "전체 로그".to_string()
        };
        let show_expand_toggle = self.activity_filter == ActivityFilter::All && stats.work_count > 0;

        div()
            .flex_none()
            .px_4()
            .py_2()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_1p5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(
                chip("act-chat", chat_label, self.activity_filter == ActivityFilter::ChatOnly).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.activity_filter = ActivityFilter::ChatOnly;
                        cx.notify();
                    }),
                ),
            )
            .child(
                chip("act-all", all_label, self.activity_filter == ActivityFilter::All).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.activity_filter = ActivityFilter::All;
                        cx.notify();
                    }),
                ),
            )
            .child(div().flex_1())
            .when(show_expand_toggle, |d| {
                let label = if self.expand_all_tools { "도구·생각 접기" } else { "도구·생각 펼치기" };
                d.child(chip("act-expand-tools", label, self.expand_all_tools).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.expand_all_tools = !this.expand_all_tools;
                        this.expanded_log_items.clear();
                        this.expanded_tool_groups.clear();
                        cx.notify();
                    },
                )))
            })
    }

    fn render_activity_item(
        &self,
        item: ActivityItem,
        node_meta: Option<&(String, u32)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match item {
            ActivityItem::ReplyDelivered { entry, target, req_id } => {
                self.render_reply_delivered_badge(entry, target, req_id, cx)
            }
            ActivityItem::CompactWork(entry) => self.render_compact_work_row(entry, cx),
            ActivityItem::WorkGroup { group_id, entries } => self.render_work_group(group_id, entries, cx),
            ActivityItem::Message(entry) => self.render_message_card(entry, node_meta, cx),
        }
    }

    fn render_reply_delivered_badge(
        &self,
        entry: LogEntry,
        target: Option<String>,
        req_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let seq = entry.seq;
        let expanded = self.expanded_log_items.contains(&seq);
        let mut label = "✓ 답장 전송됨".to_string();
        if let Some(t) = target.filter(|t| !t.is_empty()) {
            label.push_str(&format!(" · {t}"));
        }
        if let Some(rid) = req_id {
            label.push_str(&format!(" · req {rid}"));
        }

        let copy_key = format!("log-{seq}");
        let is_copied = self.copied_key.as_deref() == Some(copy_key.as_str());
        let body = parse_routed_message(LogKind::ReplyOut, &entry.text)
            .map(|r| r.body.to_string())
            .unwrap_or_else(|| entry.text.clone());
        let copy_payload = body.clone();
        let key_clone = copy_key.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .id(("reply-badge", seq))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .rounded_lg()
                    .bg(alpha(GREEN, 0x14))
                    .border_1()
                    .border_color(alpha(GREEN, 0x44))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(GREEN, 0x20)).border_color(alpha(GREEN, 0x66)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_log_items.remove(&seq) {
                            this.expanded_log_items.insert(seq);
                        }
                        cx.notify();
                    }))
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(GREEN)).child(label))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time.clone()))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(FAINT))
                            .child(if expanded { "▾" } else { "▸" }),
                    ),
            )
            .when(expanded, |d| {
                let md = render_markdown(&copy_key, &body, self.copied_key.as_deref(), &self.log_views, cx);
                d.child(
                    div()
                        .ml_2()
                        .px_3p5()
                        .py_2p5()
                        .rounded_lg()
                        .bg(rgb(SURFACE))
                        .border_1()
                        .border_color(alpha(GREEN, 0x44))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_xs().text_color(rgb(MUTED)).child("전송된 답장 전문"))
                                .child(
                                    copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(key_clone.clone(), copy_payload.clone(), cx);
                                        }),
                                    ),
                                ),
                        )
                        .child(md),
                )
            })
            .into_any_element()
    }

    fn render_work_group(&self, group_id: u64, entries: Vec<LogEntry>, cx: &mut Context<Self>) -> AnyElement {
        let toggled = self.expanded_tool_groups.contains(&group_id);
        let expanded = if self.expand_all_tools { !toggled } else { toggled };

        let mut think_n = 0usize;
        let mut tool_n = 0usize;
        let mut res_n = 0usize;
        let mut last_tool_preview = String::new();
        for e in &entries {
            match e.kind {
                LogKind::Thinking => think_n += 1,
                LogKind::Tool => {
                    tool_n += 1;
                    last_tool_preview = preview(&e.text, 44);
                }
                LogKind::ToolResult => res_n += 1,
                _ => {}
            }
        }
        let mut parts = Vec::new();
        if tool_n > 0 {
            parts.push(format!("도구 {tool_n}"));
        }
        if res_n > 0 {
            parts.push(format!("결과 {res_n}"));
        }
        if think_n > 0 {
            parts.push(format!("생각 {think_n}"));
        }
        let summary = format!("작업 과정 · {}", parts.join(" · "));
        let time = entries.last().map(|e| e.time.clone()).unwrap_or_default();

        let rows: Vec<AnyElement> = if expanded {
            entries.into_iter().map(|e| self.render_compact_work_row(e, cx)).collect()
        } else {
            Vec::new()
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .id(("work-grp", group_id))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .rounded_lg()
                    .bg(alpha(SURFACE, 0xcc))
                    .border_1()
                    .border_color(if expanded { rgb(BORDER_STRONG) } else { rgb(BORDER) })
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_tool_groups.remove(&group_id) {
                            this.expanded_tool_groups.insert(group_id);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(AMBER))
                            .child(if expanded { "▾" } else { "▸" }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(MUTED))
                            .child(summary),
                    )
                    .when(!expanded && !last_tool_preview.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_family("Consolas")
                                .text_color(rgb(FAINT))
                                .child(format!("— {last_tool_preview}")),
                        )
                    })
                    .when(expanded || last_tool_preview.is_empty(), |d| d.child(div().flex_1()))
                    .child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(time)),
            )
            .when(expanded, |d| {
                d.child(
                    div()
                        .ml_2()
                        .pl_2p5()
                        .border_l_2()
                        .border_color(rgb(BORDER_STRONG))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows),
                )
            })
            .into_any_element()
    }

    fn render_compact_work_row(&self, entry: LogEntry, cx: &mut Context<Self>) -> AnyElement {
        let seq = entry.seq;
        let toggled = self.expanded_log_items.contains(&seq);
        let expanded = if self.expand_all_tools { !toggled } else { toggled };

        let (icon, badge_label, accent_color, is_mono) = match entry.kind {
            LogKind::Thinking => ("💭", "생각", AMBER, false),
            LogKind::Tool => ("⚙", "도구", BLUE, true),
            LogKind::ToolResult => ("↳", "결과", MUTED, true),
            _ => ("•", "로그", FAINT, false),
        };

        let line_preview = preview(&entry.text, 76);
        let copy_key = format!("work-{seq}");
        let is_copied = self.copied_key.as_deref() == Some(copy_key.as_str());
        let raw_text = entry.text.clone();
        let key_clone = copy_key.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .id(("work-row", seq))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .bg(if expanded { rgb(SURFACE) } else { alpha(SURFACE, 0x88) })
                    .border_1()
                    .border_color(if expanded { rgb(BORDER_STRONG) } else { alpha(BORDER, 0x99) })
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.expanded_log_items.remove(&seq) {
                            this.expanded_log_items.insert(seq);
                        }
                        cx.notify();
                    }))
                    .child(div().flex_none().text_xs().text_color(rgb(accent_color)).child(icon))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(accent_color))
                            .child(badge_label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .when(is_mono, |d| d.font_family("Consolas"))
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(line_preview),
                    )
                    .child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(rgb(FAINT))
                            .child(if expanded { "▾" } else { "▸" }),
                    ),
            )
            .when(expanded, |d| {
                d.child(
                    div()
                        .ml_3()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(CODE_BG))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(format!("{badge_label} 전문")))
                                .child(
                                    copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(key_clone.clone(), raw_text.clone(), cx);
                                        }),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .when(is_mono, |d| d.font_family("Consolas"))
                                .when(entry.kind == LogKind::Thinking, |d| d.italic())
                                .text_xs()
                                .line_height(relative(1.55))
                                .text_color(rgb(MUTED))
                                .child(if is_mono {
                                    self.log_views.plain(&copy_key, &entry.text, cx).into_any_element()
                                } else {
                                    render_markdown(&copy_key, &entry.text, self.copied_key.as_deref(), &self.log_views, cx)
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_message_card(
        &self,
        entry: LogEntry,
        node_meta: Option<&(String, u32)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let seq = entry.seq;
        let copy_key = format!("msg-{seq}");
        let is_copied = self.copied_key.as_deref() == Some(copy_key.as_str());
        let raw_text = entry.text.clone();
        let key_for_copy = copy_key.clone();

        match entry.kind {
            LogKind::UserIn => div()
                .w_full()
                .flex()
                .flex_col()
                .items_end()
                .child(
                    div()
                        .max_w(relative(0.88))
                        .min_w(px(140.))
                        .px_3p5()
                        .py_2p5()
                        .rounded_xl()
                        .bg(rgb(USER_BUBBLE_BG))
                        .border_1()
                        .border_color(alpha(ACCENT, 0x66))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(ACCENT))
                                        .child("나"),
                                )
                                .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time))
                                .child(div().flex_1())
                                .child(
                                    copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(key_for_copy.clone(), raw_text.clone(), cx);
                                        }),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .line_height(relative(1.55))
                                .text_color(rgb(TEXT))
                                .child(render_markdown(&copy_key, &entry.text, self.copied_key.as_deref(), &self.log_views, cx)),
                        ),
                )
                .into_any_element(),

            LogKind::Assistant => {
                let (agent_name, agent_color) = node_meta
                    .map(|(n, c)| (n.clone(), *c))
                    .unwrap_or_else(|| ("에이전트".to_string(), ACCENT));
                let md = render_markdown(&copy_key, &entry.text, self.copied_key.as_deref(), &self.log_views, cx);
                div()
                    .w_full()
                    .px_4()
                    .py_3()
                    .rounded_xl()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pb_1p5()
                            .border_b_1()
                            .border_color(alpha(BORDER, 0x88))
                            .child(dot(agent_color, 7.5))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(agent_name),
                            )
                            .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time))
                            .child(div().flex_1())
                            .child(
                                copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.copy_text(key_for_copy.clone(), raw_text.clone(), cx);
                                    }),
                                ),
                            ),
                    )
                    .child(md)
                    .into_any_element()
            }

            LogKind::RequestIn | LogKind::ReplyIn | LogKind::SendOut | LogKind::ReplyOut | LogKind::Error => {
                let (label, icon, color) = match entry.kind {
                    LogKind::RequestIn => ("요청 받음", "←", PURPLE),
                    LogKind::ReplyIn => ("답장 받음", "←", GREEN),
                    LogKind::SendOut => ("요청 보냄", "→", PURPLE),
                    LogKind::ReplyOut => ("답장 보냄", "→", GREEN),
                    _ => ("오류", "!", RED),
                };

                let routed = parse_routed_message(entry.kind, &entry.text);
                let peer_badge = routed.as_ref().map(|r| {
                    match r.req_id {
                        Some(rid) => format!("{} · req {}", r.peer, rid),
                        None => r.peer.to_string(),
                    }
                });
                let body_str = routed.as_ref().map(|r| r.body).unwrap_or(&entry.text);
                let body_el = if entry.kind == LogKind::Error {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_sm()
                        .line_height(relative(1.55))
                        .text_color(rgb(TEXT))
                        .child(self.log_views.plain(&copy_key, body_str, cx))
                        .into_any_element()
                } else {
                    render_markdown(&copy_key, body_str, self.copied_key.as_deref(), &self.log_views, cx)
                };
                let copy_payload = body_str.to_string();

                div()
                    .w_full()
                    .px_3p5()
                    .py_3()
                    .rounded_xl()
                    .bg(alpha(color, 0x12))
                    .border_1()
                    .border_color(alpha(color, 0x48))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pb_1p5()
                            .border_b_1()
                            .border_color(alpha(color, 0x2a))
                            .child(
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(alpha(color, 0x24))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(color))
                                    .child(format!("{icon} {label}")),
                            )
                            .when_some(peer_badge, |d, badge| {
                                d.child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(TEXT))
                                        .child(badge),
                                )
                            })
                            .child(div().flex_1())
                            .child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(entry.time))
                            .child(
                                copy_button(SharedString::from(format!("cp-{copy_key}")), is_copied).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.copy_text(key_for_copy.clone(), copy_payload.clone(), cx);
                                    }),
                                ),
                            ),
                    )
                    .child(body_el)
                    .into_any_element()
            }

            LogKind::System => div()
                .w_full()
                .py_0p5()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(alpha(SURFACE, 0xcc))
                        .border_1()
                        .border_color(alpha(BORDER, 0x88))
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child(self.log_views.plain(&copy_key, &format!("{} · {}", entry.text, entry.time), cx)),
                )
                .into_any_element(),

            LogKind::Thinking | LogKind::Tool | LogKind::ToolResult => {
                self.render_compact_work_row(entry, cx)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(seq: u64, kind: LogKind, text: &str) -> LogEntry {
        LogEntry { time: "12:00:00".into(), kind, text: text.into(), seq }
    }

    #[test]
    fn parses_all_routed_message_formats() {
        let r1 = parse_routed_message(LogKind::ReplyOut, "→ user (req 4): 안녕하세요").unwrap();
        assert_eq!(r1.peer, "user");
        assert_eq!(r1.req_id, Some(4));
        assert_eq!(r1.body, "안녕하세요");

        let r2 = parse_routed_message(LogKind::RequestIn, "← lead (req 12): 작업 요청").unwrap();
        assert_eq!(r2.peer, "lead");
        assert_eq!(r2.req_id, Some(12));
        assert_eq!(r2.body, "작업 요청");

        let r3 = parse_routed_message(LogKind::ReplyIn, "← reviewer 답장 (req 7): 검토 끝").unwrap();
        assert_eq!(r3.peer, "reviewer");
        assert_eq!(r3.req_id, Some(7));
        assert_eq!(r3.body, "검토 끝");

        let r4 = parse_routed_message(LogKind::SendOut, "→ 그룹 team [m1, m2]: 시작하세요").unwrap();
        assert_eq!(r4.peer, "그룹 team [m1, m2]");
        assert_eq!(r4.req_id, None);
        assert_eq!(r4.body, "시작하세요");
    }

    #[test]
    fn merges_duplicate_reply_out_even_across_turn_summary_system_log() {
        let log = vec![
            mk(1, LogKind::UserIn, "질문"),
            mk(2, LogKind::Assistant, "### 답변\n완료했어요."),
            mk(3, LogKind::System, "턴 종료 · 입력 100 / 출력 50 토큰"),
            mk(4, LogKind::ReplyOut, "→ user (req 9): ### 답변\n완료했어요."),
        ];
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All);
        assert_eq!(items.len(), 4);
        assert_eq!(stats.chat_count, 2); // UserIn + Assistant (duplicate ReplyOut does not double-count)
        assert!(matches!(
            &items[3],
            ActivityItem::ReplyDelivered { target: Some(t), req_id: Some(9), .. } if t == "user"
        ));
    }

    #[test]
    fn keeps_distinct_reply_out_as_full_message() {
        let log = vec![
            mk(1, LogKind::Assistant, "중간 설명 텍스트"),
            mk(2, LogKind::ReplyOut, "→ lead (req 5): 최종 요약 결과"),
        ];
        let (items, stats) = prepare_activity_items(&log, ActivityFilter::All);
        assert_eq!(items.len(), 2);
        assert_eq!(stats.chat_count, 2);
        assert!(matches!(&items[1], ActivityItem::Message(e) if e.kind == LogKind::ReplyOut));
    }

    #[test]
    fn groups_consecutive_work_items_and_filters_in_chat_only_mode() {
        let log = vec![
            mk(1, LogKind::UserIn, "코드 확인"),
            mk(2, LogKind::Thinking, "생각 1"),
            mk(3, LogKind::Tool, "read_file src/main.rs"),
            mk(4, LogKind::ToolResult, "ok"),
            mk(5, LogKind::Assistant, "확인 완료"),
            mk(6, LogKind::Tool, "single tool"),
            mk(7, LogKind::System, "턴 종료 · 입력 20 / 출력 10 토큰"),
        ];

        let (all_items, stats) = prepare_activity_items(&log, ActivityFilter::All);
        assert_eq!(stats.work_count, 4);
        assert_eq!(all_items.len(), 5);
        assert!(matches!(&all_items[1], ActivityItem::WorkGroup { group_id: 2, entries } if entries.len() == 3));
        assert!(matches!(&all_items[3], ActivityItem::CompactWork(e) if e.seq == 6));

        let (chat_items, _) = prepare_activity_items(&log, ActivityFilter::ChatOnly);
        assert_eq!(chat_items.len(), 2);
        assert!(matches!(&chat_items[0], ActivityItem::Message(e) if e.kind == LogKind::UserIn));
        assert!(matches!(&chat_items[1], ActivityItem::Message(e) if e.kind == LogKind::Assistant));
    }
}
