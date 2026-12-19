//! The screen's part of stand-in runs (`docs/quota-routing-spec.md` 5, stage 2): the settings
//! (the `한도와 예산` card, an agent's `고급`), the limit item's `[Claude로 대신하기]`, an agent's
//! band and card while another CLI runs it, and what each CLI did in the usage tab. The backend
//! decides everything; this only shows it and sends the user's choice. An older backend has none
//! of it, and the screen hides it (9).

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{AnyElement, ClickEvent, Context, SharedString, div, prelude::*, px, relative, rgb};
use serde_json::Value;

use crate::machines::MachineId;
use crate::model::{AgentNode, AgentStandin, Limits, LongBlock, Runtime};
use crate::runtime::{RuntimeUsage, Standin};

use super::GraphEditor;
use super::attention::{BlockKey, HeldAgent, LimitBlock, agent_place, limit_name, month_day_time};
use super::components::{chip, dot, tip};
use super::sidebar::{DropOption, Pick};
use super::theme::{AMBER, BORDER, FAINT, FS_BODY_SM, FS_META, MUTED, RED, TEXT, alpha, fmt_tokens};

/// The settings' tooltip (5.4).
pub(super) const STANDIN_TIP: &str = "막힌 동안만 같은 에이전트를 다른 실행 환경으로 돌려요. 대화는 이어지지 않고, 권한은 늘지 않아요. 그 실행 환경의 사용량과 비용을 써요";

/// In place of the item's button when no CLI may stand in for any agent it holds (2.4).
pub(super) const NO_RUNTIME: &str = "대신할 실행 환경이 없어요 (설치·로그인·한도를 확인해 주세요)";

/// `오래 막히면`'s choices, in the order shown.
pub(super) const LONG_BLOCK_CHOICES: [(LongBlock, &str); 3] =
    [(LongBlock::Ask, "묻기"), (LongBlock::StandIn, "대신 실행"), (LongBlock::Wait, "기다리기")];

/// The agent setting's values that are not a CLI.
const FOLLOW_GRAPH: &str = "graph";
const NEVER: &str = "never";

/// 으로 after a Hangul final consonant other than ㄹ, 로 otherwise. The CLIs' names end in a vowel
/// as read in Korean: `Claude로`, `Codex로`, `Antigravity로`.
pub(super) fn ro(word: &str) -> &'static str {
    let last = word.chars().last().map_or(0, u32::from);
    match (0xAC00..=0xD7A3).contains(&last).then(|| (last - 0xAC00) % 28) {
        Some(final_consonant) if final_consonant != 0 && final_consonant != 8 => "으로",
        _ => "로",
    }
}

/// `Claude로`.
pub(super) fn by(runtime: Runtime) -> String {
    format!("{}{}", runtime.label(), ro(runtime.label()))
}

// ---- settings (5.1) ----

/// The CLIs that may stand in for `from`: the others.
pub(super) fn targets(from: Runtime) -> Vec<Runtime> {
    Runtime::ALL.into_iter().filter(|r| *r != from).collect()
}

/// The CLI the graph names for `from`; its default when it names `from` itself.
pub(super) fn graph_target(limits: &Limits, from: Runtime) -> Runtime {
    limits.standin_for(from).or_else(|| Limits::default().standin_for(from)).unwrap_or(from)
}

/// Names `to` as the CLI that stands in for `from`. `from` itself is no choice.
pub(super) fn set_graph_target(limits: &mut Limits, from: Runtime, to: Runtime) {
    if to == from {
        return;
    }
    match from {
        Runtime::ClaudeCli => limits.standin_for_claude = to,
        Runtime::CodexCli => limits.standin_for_codex = to,
        Runtime::Agy => limits.standin_for_agy = to,
    }
}

fn runtime_named(label: &str) -> Option<Runtime> {
    Runtime::ALL.into_iter().find(|r| r.label() == label)
}

/// The agent setting's dropdown value. Its own CLI stands in for nothing: that reads as
/// `대신하지 않음`, as the backend treats it.
pub(super) fn agent_choice_value(choice: AgentStandin, own: Runtime) -> String {
    match choice {
        AgentStandin::Graph => FOLLOW_GRAPH.into(),
        AgentStandin::Use(rt) if rt != own => rt.label().into(),
        AgentStandin::Never | AgentStandin::Use(_) => NEVER.into(),
    }
}

/// What the agent setting's value `value` saves; anything else follows the graph.
pub(super) fn agent_choice(value: &str, own: Runtime) -> AgentStandin {
    match value {
        NEVER => AgentStandin::Never,
        v => match runtime_named(v) {
            Some(rt) if rt != own => AgentStandin::Use(rt),
            _ => AgentStandin::Graph,
        },
    }
}

/// The agent setting's choices: (value, label, what the graph's setting is now).
pub(super) fn agent_choices(own: Runtime, limits: &Limits) -> Vec<(String, String, Option<String>)> {
    let graph = format!("지금 그래프 설정: {}", graph_target(limits, own).label());
    [
        (FOLLOW_GRAPH.to_string(), "그래프 설정 따름".to_string(), Some(graph)),
        (NEVER.into(), "대신하지 않음".into(), None),
    ]
    .into_iter()
    .chain(targets(own).into_iter().map(|rt| (rt.label().to_string(), rt.label().to_string(), None)))
    .collect()
}

// ---- the inbox's limit item (2.4, 5.3) ----

/// What the limit item offers in place of a stand-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ItemOffer {
    /// Nothing: an older backend, the graphs wait (`기다리기`), or no agent is held.
    Hidden,
    /// `[{CLI}로 대신하기]`: the CLI most of its agents would run on.
    Button(Runtime),
    /// [`NO_RUNTIME`]: no CLI may stand in for any of them.
    NoRuntime,
}

pub(super) fn item_offer(b: &LimitBlock) -> ItemOffer {
    if !b.knows_standin() || b.waits_by_setting == Some(true) || b.held.is_empty() {
        return ItemOffer::Hidden;
    }
    let mut counts: Vec<(Runtime, usize)> = Vec::new();
    for rt in b.held.iter().filter_map(HeldAgent::offer) {
        match counts.iter_mut().find(|(r, _)| *r == rt) {
            Some((_, n)) => *n += 1,
            None => counts.push((rt, 1)),
        }
    }
    // The first of the most named.
    let best = counts.iter().fold(None::<(Runtime, usize)>, |best, &(rt, n)| match best {
        Some((_, m)) if m >= n => best,
        _ => Some((rt, n)),
    });
    match best {
        Some((rt, _)) => ItemOffer::Button(rt),
        None if b.held.iter().any(|h| h.standin_refusal.is_some()) => ItemOffer::NoRuntime,
        None => ItemOffer::Hidden,
    }
}

/// Whether the item shows why an agent can't be stood in for: not when its graphs wait anyway.
pub(super) fn shows_refusals(b: &LimitBlock) -> bool {
    b.knows_standin() && b.waits_by_setting != Some(true)
}

/// One line for each held agent no CLI may stand in for: `dev-ui · 개발팀 — Claude로 대신할 수
/// 없어요: 로그인이 필요해요`.
pub(super) fn refused_lines(b: &LimitBlock) -> Vec<String> {
    if !shows_refusals(b) {
        return Vec::new();
    }
    b.held
        .iter()
        .filter_map(|h| {
            h.standin_refusal.as_ref().map(|why| format!("{} — {why}", agent_place(&h.name, &h.graph_name)))
        })
        .collect()
}

/// On the inbox's badge: not when every graph it holds waits by its setting (5.1), nor when a
/// backend that runs stand-ins holds no agent with it any more (they all stand in, say).
pub(super) fn item_counted(b: &LimitBlock) -> bool {
    b.waits_by_setting != Some(true) && !(b.knows_standin() && b.held.is_empty())
}

/// The item's line after `[Claude로 대신하기]`, from `{ started, rest, note }` (5.5).
pub(super) fn item_result_text(v: &Value) -> String {
    let started = v["started"].as_u64().unwrap_or(0);
    let note = v["note"].as_str().filter(|n| !n.trim().is_empty());
    match (started, note) {
        (0, Some(note)) => note.to_string(),
        (0, None) => "대신할 수 있는 에이전트가 없었어요".into(),
        (n, Some(note)) => format!("에이전트 {n}개를 대신 실행해요. {note}"),
        (n, None) => format!("에이전트 {n}개를 대신 실행해요"),
    }
}

/// An agent of the item's limit that another CLI runs now: `dev-core · 개발팀 ↪ Claude로 대신`.
/// Both names are cleaned (ask-user spec 5.2).
pub(super) fn standing_line(name: &str, graph_name: &str, runtime: Runtime) -> String {
    format!("{} ↪ {} 대신", agent_place(name, graph_name), by(runtime))
}

/// The item's lines for the agents another CLI runs now (5.4). A backend that sends `standing`
/// (5.5) tells them all, in every graph, and only those, even none; one it names a CLI this
/// version doesn't know has no line. An older backend sends none: `open_graph` tells those of
/// the graph on screen, from its own state.
pub(super) fn standing_lines_of(b: &LimitBlock, open_graph: impl FnOnce() -> Vec<String>) -> Vec<String> {
    match &b.standing {
        Some(standing) => {
            standing.iter().filter_map(|s| s.runtime().map(|rt| standing_line(&s.name, &s.graph_name, rt))).collect()
        }
        None => open_graph(),
    }
}

/// The band's line once the backend started a stand-in run on a CLI this version doesn't know.
pub(super) const STANDIN_STARTED: &str = "대신 실행을 시작했어요";

/// What `POST …/node/{id}/standin {"on": true}` answered (5.5: `{ ok, runtime }`). `Ok(None)`: it
/// started on a CLI this version knows, and the band tells which once the state comes. `Ok(Some)`:
/// it started on a CLI this version doesn't know (or the answer names none), so the band can't
/// tell; the line says it started. `Err` only when the answer says it didn't (`ok: false`); a
/// refusal comes as a 409 before this.
pub(super) fn standin_on_note(v: &Value) -> Result<Option<&'static str>, String> {
    if v["ok"].as_bool() == Some(false) {
        let why = v["error"].as_str().map(str::trim).filter(|w| !w.is_empty());
        return Err(why.unwrap_or("대신 실행을 시작하지 못했어요").to_string());
    }
    match serde_json::from_value::<Runtime>(v["runtime"].clone()) {
        Ok(_) => Ok(None),
        Err(_) => Ok(Some(STANDIN_STARTED)),
    }
}

// ---- an agent (2.4, 5.3, 5.4) ----

/// What an agent's activity band offers while its own CLI holds it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AgentOffer {
    None,
    /// `[{CLI}로 대신하기]`.
    Button(Runtime),
    /// Why no CLI may: the backend's line.
    Refused(String),
}

/// `api`: the backend runs stand-ins. `long`: a long wait (a short one is waited out, 5.1).
/// `held`: the agent in its limit's item, with what the backend would do for it.
pub(super) fn agent_offer(
    api: bool,
    long: bool,
    limits: &Limits,
    node: &AgentNode,
    held: Option<&HeldAgent>,
) -> AgentOffer {
    if !api || !long || limits.long_block == LongBlock::Wait {
        return AgentOffer::None;
    }
    if let Some(h) = held {
        if let Some(rt) = h.offer() {
            return AgentOffer::Button(rt);
        }
        if let Some(why) = &h.standin_refusal {
            return AgentOffer::Refused(why.clone());
        }
    }
    // Not in a shared limit (a wait of its own): the settings tell the CLI the backend tries first.
    match node.standin {
        AgentStandin::Never => AgentOffer::None,
        AgentStandin::Use(rt) if rt != node.runtime => AgentOffer::Button(rt),
        AgentStandin::Use(_) => AgentOffer::None,
        AgentStandin::Graph => AgentOffer::Button(graph_target(limits, node.runtime)),
    }
}

/// The band while another CLI runs the agent:
/// `↪ Codex 주간 한도로 Claude가 대신 일해요 · 12월 20일 02:24까지`.
pub(super) fn standing_text(st: &Standin) -> String {
    let b = &st.block;
    let limit = limit_name(b.runtime, b.scope, b.window);
    let who = st.runtime.label();
    let mut text = format!("↪ {limit}{} {who}{} 대신 일해요", ro(&limit), crate::runtime::subject_particle(who));
    if b.reset_ms > 0 {
        text.push_str(&format!(" · {}까지", month_day_time(b.reset_ms)));
    }
    text
}

/// The band's line when `[{target}로 대신하기]` was refused: the backend's line, which names the
/// CLI already (`Claude로 대신할 수 없어요: 로그인이 필요해요`), else that with its reason.
pub(super) fn refusal_text(target: Runtime, message: &str) -> String {
    let message = message.trim();
    if message.contains("대신할 수 없어요") {
        message.to_string()
    } else {
        format!("{} 대신할 수 없어요: {message}", by(target))
    }
}

/// The card's second row while another CLI runs it: `↪ Claude로 대신`. A running turn keeps what
/// it is doing, with the CLI beside it.
pub(super) fn card_line(
    standin: Runtime,
    running: Option<(String, Option<String>, u32)>,
) -> (String, Option<String>, u32) {
    match running {
        Some((text, elapsed, color)) => {
            let right = match elapsed {
                Some(e) => format!("↪ {} · {e}", standin.label()),
                None => format!("↪ {}", standin.label()),
            };
            (text, Some(right), color)
        }
        None => (format!("↪ {} 대신", by(standin)), None, standin.color()),
    }
}

/// The usage tab's lines for an agent's turns on other CLIs (5.3): `Claude로 대신: 3턴, $1.20`.
/// None from an older backend (no `usage_by_runtime`).
pub(super) fn usage_lines(own: Runtime, by_runtime: &HashMap<Runtime, RuntimeUsage>) -> Vec<String> {
    targets(own)
        .into_iter()
        .filter_map(|rt| {
            let u = by_runtime.get(&rt).filter(|u| u.turns > 0 || u.usage.has_usage)?;
            let mut line = format!("{} 대신: {}턴", by(rt), u.turns);
            if u.usage.has_cost {
                line.push_str(&format!(", ${:.2}", u.usage.cost_usd));
            } else if u.usage.has_usage {
                line.push_str(&format!(
                    ", 토큰 {}",
                    fmt_tokens(u.usage.input_tokens.saturating_add(u.usage.output_tokens))
                ));
            }
            Some(line)
        })
        .collect()
}

// ---- what the screen sent ----

/// A request the screen sent for a limit or an agent, and what came back.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Sent {
    pub sending: bool,
    pub note: Option<String>,
    pub error: Option<String>,
    /// For an agent: which wait or run it was about (its `quota_since_ms` or the run's `since_ms`),
    /// so a line about an earlier one doesn't show again.
    pub episode: Option<i64>,
}

#[derive(Default)]
pub(super) struct StandinUi {
    /// The limit items' `[Claude로 대신하기]`.
    pub items: HashMap<(MachineId, BlockKey), Sent>,
    /// The bands' `[Claude로 대신하기]` (`true`) and `[대신하기 그만]` (`false`).
    agents: HashMap<(MachineId, String, u64, bool), Sent>,
}

/// A small bordered button of the band and the item; faint and inert while `busy`.
pub(super) fn small_button(id: impl Into<gpui::ElementId>, label: String, busy: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded_sm()
        .border_1()
        .border_color(rgb(BORDER))
        .text_size(px(FS_META))
        .text_color(rgb(TEXT))
        .child(label)
        .when(busy, |d| d.opacity(0.45))
        .when(!busy, |d| d.cursor_pointer().hover(|s| s.bg(alpha(AMBER, 0x33))))
}

fn line(text: String, color: u32) -> AnyElement {
    div().text_size(px(FS_META)).line_height(relative(1.4)).text_color(rgb(color)).child(text).into_any_element()
}

impl GraphEditor {
    // ---- settings ----

    /// The `한도와 예산` card's rows: `오래 막히면` and `대신 쓸 실행 환경` (5.1). Hidden for an
    /// older backend (9).
    pub(super) fn render_standin_settings(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.runtime.backend_has_standin() {
            return None;
        }
        let l = self.graph.limits;
        let mut modes = div().flex().items_center().gap_1();
        for (mode, label) in LONG_BLOCK_CHOICES {
            modes = modes.child(
                chip(SharedString::from(format!("long-block-{label}")), label, l.long_block == mode).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.graph.limits.long_block = mode;
                        this.sync();
                        cx.notify();
                    }),
                ),
            );
        }
        let mut targets_rows = div().flex().flex_col().gap_1p5();
        for from in Runtime::ALL {
            let options = targets(from).into_iter().map(|rt| DropOption::new(rt.label(), rt.label())).collect();
            let pick: Pick = Rc::new(move |this: &mut GraphEditor, v: String, cx: &mut Context<GraphEditor>| {
                if let Some(to) = runtime_named(&v) {
                    set_graph_target(&mut this.graph.limits, from, to);
                    this.sync();
                    cx.notify();
                }
            });
            let current = graph_target(&l, from).label().to_string();
            let select =
                self.dropdown(format!("standin-for-{}", from.label()), options, &current, pick, None, None, cx);
            targets_rows = targets_rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dot(from.color(), 7.))
                    .child(div().w(px(84.)).flex_none().text_sm().text_color(rgb(TEXT)).child(from.label()))
                    .child(div().flex_none().text_xs().text_color(rgb(FAINT)).child("→"))
                    .child(div().w(px(150.)).flex_none().child(select)),
            );
        }
        let label = |id: &'static str, title: &'static str, hint: &'static str| {
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text_sm().text_color(rgb(TEXT)).child(title))
                .child(div().text_xs().text_color(rgb(FAINT)).child(hint))
                .tooltip(tip(STANDIN_TIP))
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .pt_1()
                .border_t_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(label("long-block-label", "오래 막히면", "사용 한도로 한 시간 넘게 멈출 때"))
                        .child(modes),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(label("standin-for-label", "대신 쓸 실행 환경", "막힌 실행 환경 → 대신 돌릴 실행 환경"))
                        .child(targets_rows),
                )
                .into_any_element(),
        )
    }

    /// An agent's `고급` row: `대신 쓸 실행 환경: [그래프 설정 따름 ▾]` (5.1). Hidden for an older
    /// backend (9).
    pub(super) fn render_agent_standin_setting(&self, node: &AgentNode, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.runtime.backend_has_standin() {
            return None;
        }
        let (id, own) = (node.id, node.runtime);
        let options = agent_choices(own, &self.graph.limits)
            .into_iter()
            .map(|(value, label, sub)| DropOption { value, label, sub })
            .collect();
        let pick: Pick = Rc::new(move |this: &mut GraphEditor, v: String, cx: &mut Context<GraphEditor>| {
            if let Some(n) = this.graph.node_mut(id) {
                n.standin = agent_choice(&v, n.runtime);
            }
            this.sync();
            cx.notify();
        });
        let current = agent_choice_value(node.standin, own);
        let select = self.dropdown(format!("node-standin-{id}"), options, &current, pick, None, None, cx);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .id("node-standin-label")
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child("대신 쓸 실행 환경"),
                        )
                        .child(div().text_xs().text_color(rgb(FAINT)).child("이 실행 환경이 오래 막혔을 때"))
                        .tooltip(tip(STANDIN_TIP)),
                )
                .child(div().w(px(220.)).child(select))
                .into_any_element(),
        )
    }

    // ---- an agent's band ----

    /// The limit item's entry for agent `id` of the graph on screen.
    fn held_entry(&self, id: u64) -> Option<HeldAgent> {
        let blocks = &self.machine(&self.active_machine)?.blocks;
        blocks.iter().flat_map(|b| &b.held).find(|h| h.graph == self.active_graph_id && h.node == id).cloned()
    }

    fn agent_sent(&self, id: u64, on: bool, episode: Option<i64>) -> Option<&Sent> {
        let key = (self.active_machine.clone(), self.active_graph_id.clone(), id, on);
        self.standin_ui.agents.get(&key).filter(|s| s.episode == episode)
    }

    /// For the band of agent `id` that waits for a usage limit: `[Claude로 대신하기]` and the
    /// lines under it (why it can't, or what went wrong).
    pub(super) fn quota_standin_offer(&self, id: u64, cx: &mut Context<Self>) -> (Option<AnyElement>, Vec<AnyElement>) {
        let Some(node) = self.graph.node(id) else { return (None, Vec::new()) };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let (long, episode, standing) = {
            let s = self.runtime.lock();
            let Some(st) = s.nodes.get(&id) else { return (None, Vec::new()) };
            (crate::runtime::waits_long(st, now_ms), st.quota_since_ms, st.standin.is_some())
        };
        if standing {
            return (None, Vec::new());
        }
        let held = self.held_entry(id);
        let offer = agent_offer(self.runtime.backend_has_standin(), long, &self.graph.limits, node, held.as_ref());
        let sent = self.agent_sent(id, true, episode).cloned().unwrap_or_default();
        let mut lines = Vec::new();
        let button = match offer {
            AgentOffer::None => None,
            AgentOffer::Refused(why) => {
                lines.push(line(why, MUTED));
                None
            }
            // Started on a CLI this version doesn't know: the line below says so (no second press).
            AgentOffer::Button(_) if sent.note.is_some() => None,
            AgentOffer::Button(rt) => {
                let busy = sent.sending;
                Some(
                    small_button("quota-standin", format!("{} 대신하기", by(rt)), busy)
                        .when(!busy, |d| {
                            d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.send_agent_standin(id, true, rt, episode, cx);
                            }))
                        })
                        .into_any_element(),
                )
            }
        };
        lines.extend(sent.note.map(|n| line(n, MUTED)));
        lines.extend(sent.error.map(|e| line(e, RED)));
        (button, lines)
    }

    /// The band while another CLI runs agent `id`: what and until when, and `[대신하기 그만]`.
    pub(super) fn render_standin_band(&self, id: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let st = self.runtime.lock().nodes.get(&id)?.standin.clone()?;
        let own = self.graph.node(id).map_or(st.block.runtime, |n| n.runtime);
        let episode = Some(st.since_ms);
        let sent = self.agent_sent(id, false, episode).cloned().unwrap_or_default();
        let busy = sent.sending;
        let color = st.runtime.color();
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_1p5()
                .border_b_1()
                .border_color(rgb(BORDER))
                .bg(alpha(color, 0x18))
                .text_size(px(FS_BODY_SM))
                .text_color(rgb(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(standing_text(&st))
                        .children(sent.note.map(|n| line(n, FAINT)))
                        .children(sent.error.map(|e| line(e, RED))),
                )
                .child(
                    small_button("standin-stop", "대신하기 그만".into(), busy)
                        .tooltip(tip(format!("다음 턴부터 {}로 돌아가 한도가 풀리길 기다려요", own.label())))
                        .when(!busy, |d| {
                            d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.send_agent_standin(id, false, own, episode, cx);
                            }))
                        }),
                )
                .into_any_element(),
        )
    }

    /// `POST …/node/{id}/standin {"on": on}` off the UI thread. `runtime`: the CLI named on the
    /// button (for the refusal's line), or the agent's own when stopping.
    fn send_agent_standin(
        &mut self,
        id: u64,
        on: bool,
        runtime: Runtime,
        episode: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        let key = (self.active_machine.clone(), self.active_graph_id.clone(), id, on);
        if self.standin_ui.agents.get(&key).is_some_and(|s| s.sending && s.episode == episode) {
            return;
        }
        self.standin_ui.agents.insert(key.clone(), Sent { sending: true, episode, ..Default::default() });
        // A line about the other button is about an earlier state.
        self.standin_ui.agents.remove(&(key.0.clone(), key.1.clone(), id, !on));
        let rt = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move { if on { start_standin(&rt, id) } else { rt.standin_off(id).map(|()| None) } })
                .await;
            this.update(cx, |this, cx| {
                match got {
                    // The band changes with the backend's next state.
                    Ok(None) => {
                        this.standin_ui.agents.remove(&key);
                    }
                    // Started, on a CLI the band can't name.
                    Ok(Some(note)) => {
                        let sent = Sent { note: Some(note.to_string()), episode, ..Default::default() };
                        this.standin_ui.agents.insert(key, sent);
                    }
                    Err(e) => {
                        let error = if on {
                            refusal_text(runtime, &e)
                        } else {
                            format!("대신하기를 그만두지 못했어요: {e}")
                        };
                        this.standin_ui.agents.insert(key, Sent { error: Some(error), episode, ..Default::default() });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ---- the limit item ----

    /// The agents of limit `b` of `machine` that another CLI runs now ([`standing_lines_of`]).
    pub(super) fn standing_lines(&self, machine: &MachineId, b: &LimitBlock) -> Vec<String> {
        standing_lines_of(b, || self.open_graph_standing(machine, b.key()))
    }

    /// The agents of limit `key` that another CLI runs now, as the graph on screen knows them: for
    /// an older backend, whose item lists neither them nor those of other graphs.
    fn open_graph_standing(&self, machine: &MachineId, key: BlockKey) -> Vec<String> {
        if *machine != self.active_machine {
            return Vec::new();
        }
        let graph_name = self
            .store_index
            .graph(&self.active_graph_id)
            .map_or_else(|| self.active_graph_id.clone(), |g| g.name.clone());
        let s = self.runtime.lock();
        let mut standing: Vec<(u64, Runtime)> = s
            .nodes
            .iter()
            .filter_map(|(&id, st)| st.standin.as_ref().map(|run| (id, run)))
            .filter(|(_, run)| (run.block.runtime, run.block.scope) == key)
            .map(|(id, run)| (id, run.runtime))
            .collect();
        drop(s);
        standing.sort_by_key(|(id, _)| *id);
        standing
            .into_iter()
            .filter_map(|(id, rt)| self.graph.node(id).map(|n| standing_line(&n.name, &graph_name, rt)))
            .collect()
    }
}

/// `[Claude로 대신하기]` of an agent's band: on a backend, its answer as [`standin_on_note`] reads
/// it (a CLI this version doesn't know started all the same); here, the CLI it started on.
fn start_standin(rt: &crate::runtime::AgentRuntime, id: u64) -> Result<Option<&'static str>, String> {
    let Some(b) = rt.binding() else { return rt.standin_on(id).map(|_| None) };
    let v = b.post_result(&format!("/node/{id}/standin"), serde_json::json!({ "on": true })).map_err(|e| {
        // The backend's line (a 409's reason, 5.4), else what went wrong on the way.
        match e.downcast_ref::<crate::remote::RemoteApiError>() {
            Some(api) => api.message.clone(),
            None => format!("{e:#}"),
        }
    })?;
    standin_on_note(&v)
}

/// `docs/quota-routing-spec.md` 11장 2단계, the screen's share: 자 1 (the item per setting), 6
/// (`usage_by_runtime`, `대신하기 그만`), 7 (the user's editor saves the settings).
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::graph_diff::GraphDiff;
    use crate::model::Graph;
    use crate::quota::{QuotaScope, QuotaWindow};
    use crate::runtime::{AgentRuntime, Usage};

    fn held(name: &str, standin: Option<&str>, refusal: Option<&str>) -> HeldAgent {
        HeldAgent {
            graph: "g".into(),
            graph_name: "개발팀".into(),
            node: name.len() as u64,
            name: name.into(),
            standin: standin.map(|s| json!(s)),
            standin_refusal: refusal.map(str::to_string),
        }
    }

    fn codex_block(held: Vec<HeldAgent>, waits: Option<bool>) -> LimitBlock {
        LimitBlock {
            runtime: Runtime::CodexCli,
            scope: QuotaScope::Account,
            reset_ms: 1,
            window: QuotaWindow::Weekly,
            first_node: held.first().map(|h| h.name.clone()).unwrap_or_default(),
            graph: "g".into(),
            waiting: false,
            held,
            waits_by_setting: waits,
            standing: None,
        }
    }

    const LOGIN: &str = "Claude로 대신할 수 없어요: 로그인이 필요해요";

    fn local_ms(month: u32, day: u32, h: u32, m: u32) -> i64 {
        use chrono::TimeZone;
        chrono::Local.with_ymd_and_hms(2026, month, day, h, m, 0).unwrap().timestamp_millis()
    }

    #[test]
    fn the_cli_names_take_ro() {
        assert_eq!(
            [by(Runtime::ClaudeCli), by(Runtime::CodexCli), by(Runtime::Agy)],
            ["Claude로", "Codex로", "Antigravity로"]
        );
        assert_eq!((ro("한도"), ro("서울"), ro("집"), ro("")), ("로", "로", "으로", "로"));
    }

    /// 자 1: `묻기` has the button, `기다리기` none and is off the badge; partly or wholly refused.
    #[test]
    fn the_limit_item_offers_a_stand_in_by_the_graphs_setting() {
        // 묻기: the CLI most agents would run on, and every agent on the badge's item.
        let ask = codex_block(
            vec![
                held("dev-core", Some("ClaudeCli"), None),
                held("qa", Some("Agy"), None),
                held("ui", Some("ClaudeCli"), None),
            ],
            Some(false),
        );
        assert_eq!(item_offer(&ask), ItemOffer::Button(Runtime::ClaudeCli));
        assert!(item_counted(&ask));
        assert!(refused_lines(&ask).is_empty());
        assert_eq!(ask.standin_path(), "/api/blocks/CodexCli/account/standin");

        // 기다리기 in every graph it holds: no button, no reasons, not on the badge.
        let wait =
            codex_block(vec![held("dev-core", Some("ClaudeCli"), None), held("qa", None, Some(LOGIN))], Some(true));
        assert_eq!(item_offer(&wait), ItemOffer::Hidden);
        assert!(!item_counted(&wait));
        assert!(refused_lines(&wait).is_empty());

        // Some can't: the button stays, and each of those says why next to its name.
        let partly =
            codex_block(vec![held("dev-core", Some("ClaudeCli"), None), held("qa", None, Some(LOGIN))], Some(false));
        assert_eq!(item_offer(&partly), ItemOffer::Button(Runtime::ClaudeCli));
        assert_eq!(refused_lines(&partly), [format!("qa · 개발팀 — {LOGIN}")]);

        // None can: the text in place of the button.
        let none = codex_block(
            vec![
                held("dev-core", None, Some(LOGIN)),
                held("qa", None, Some("Claude로 대신할 수 없어요: 설치되지 않았어요")),
            ],
            Some(false),
        );
        assert_eq!(item_offer(&none), ItemOffer::NoRuntime);
        assert_eq!(NO_RUNTIME, "대신할 실행 환경이 없어요 (설치·로그인·한도를 확인해 주세요)");
        assert_eq!(refused_lines(&none).len(), 2);
        assert!(item_counted(&none), "still the user's to know");

        // Everyone stands in already: nothing left to decide.
        let empty = codex_block(Vec::new(), Some(false));
        assert_eq!(item_offer(&empty), ItemOffer::Hidden);
        assert!(!item_counted(&empty));

        // An older backend: as in stage 1.
        let old = codex_block(vec![held("dev-core", None, None)], None);
        assert_eq!(item_offer(&old), ItemOffer::Hidden);
        assert!(item_counted(&old));
        assert!(refused_lines(&old).is_empty());
        assert!(item_counted(&codex_block(Vec::new(), None)), "stage 1 counts it as before");
    }

    #[test]
    fn the_items_answer_tells_how_many_started_and_the_rest() {
        let both =
            json!({ "ok": true, "started": 3, "rest": 2, "note": "2개는 대신할 수 없어서 기다려요", "blocks": [] });
        assert_eq!(item_result_text(&both), "에이전트 3개를 대신 실행해요. 2개는 대신할 수 없어서 기다려요");
        let all = json!({ "ok": true, "started": 1, "rest": 0, "note": null });
        assert_eq!(item_result_text(&all), "에이전트 1개를 대신 실행해요");
        let none = json!({ "ok": true, "started": 0, "rest": 2, "note": "2개는 대신할 수 없어서 기다려요" });
        assert_eq!(item_result_text(&none), "2개는 대신할 수 없어서 기다려요");
        assert_eq!(
            item_result_text(&json!({ "ok": true, "started": 0, "rest": 0 })),
            "대신할 수 있는 에이전트가 없었어요"
        );
        assert_eq!(standing_line("dev-core", "개발팀", Runtime::ClaudeCli), "dev-core · 개발팀 ↪ Claude로 대신");
    }

    #[test]
    fn a_new_backends_limit_is_read_with_what_it_would_do_for_each_agent() {
        let graphs = json!({ "blocks": [{
            "runtime": "CodexCli", "scope": "account", "reset_ms": 5, "window": "weekly", "first_node": "a",
            "graph": "g", "waiting": false, "waits_by_setting": false,
            "held": [
                { "graph": "g", "graph_name": "개발팀", "node": 1, "name": "a", "long_block": "ask",
                  "standin": "ClaudeCli", "standin_refusal": null },
                { "graph": "g", "graph_name": "개발팀", "node": 2, "name": "b", "long_block": "ask",
                  "standin": null, "standin_refusal": LOGIN },
                // A CLI this version doesn't know drops neither the agent nor the limit.
                { "graph": "g", "graph_name": "개발팀", "node": 3, "name": "c", "standin": "FutureCli" },
            ],
        }]});
        let blocks = super::super::attention::parse_blocks(&graphs);
        assert_eq!(blocks.len(), 1);
        let b = &blocks[0];
        assert!(b.knows_standin());
        assert_eq!(b.held.iter().map(HeldAgent::offer).collect::<Vec<_>>(), [Some(Runtime::ClaudeCli), None, None]);
        assert_eq!(b.held[1].standin_refusal.as_deref(), Some(LOGIN));
        assert_eq!(item_offer(b), ItemOffer::Button(Runtime::ClaudeCli));
    }

    /// 5.5 `standing[]`: a backend that sends it tells every agent that stands in, in every graph,
    /// and only those; empty means none (not the graph on screen's); a CLI this version doesn't
    /// know skips its line, not the limit. Without it (an older backend): the graph on screen.
    #[test]
    fn the_limit_item_tells_who_stands_in_from_the_backend_else_from_the_graph_on_screen() {
        use super::super::attention::parse_blocks;
        let item = |standing: Value| {
            json!({ "blocks": [{
                "runtime": "CodexCli", "scope": "account", "reset_ms": 5, "window": "weekly", "first_node": "a",
                "graph": "g", "waiting": false, "waits_by_setting": false,
                "held": [{ "graph": "g", "graph_name": "개발팀", "node": 1, "name": "a", "standin": "ClaudeCli" }],
                "standing": standing,
            }]})
        };
        let open_graph = || vec!["열어 둔 그래프의 줄".to_string()];
        let present = item(json!([
            { "graph": "g", "graph_name": "개발팀", "node": 2, "name": "dev-core", "runtime": "ClaudeCli",
              "since_ms": 10 },
            { "graph": "h", "graph_name": "회\u{200B}의", "node": 7, "name": "moderator\n", "runtime": "Agy",
              "since_ms": 11 },
            { "graph": "h", "graph_name": "회의", "node": 8, "name": "qa", "runtime": "FutureCli", "since_ms": 12 },
            { "graph": "h", "graph_name": "회의", "node": 9, "name": "nobody" },
            { "graph": "h", "node": "열", "name": "broken", "runtime": "ClaudeCli" },
            "not an agent",
        ]));
        let blocks = parse_blocks(&present);
        assert_eq!(blocks.len(), 1, "an unknown CLI (or an entry this version can't read) doesn't drop the limit");
        let b = &blocks[0];
        assert_eq!(b.held.len(), 1);
        let standing = b.standing.as_deref().unwrap();
        assert_eq!(standing.len(), 4);
        assert_eq!((standing[1].graph.as_str(), standing[1].node, standing[1].since_ms), ("h", 7, Some(11)));
        assert_eq!(standing[2].runtime(), None);
        assert_eq!(
            standing_lines_of(b, open_graph),
            ["dev-core · 개발팀 ↪ Claude로 대신", "moderator · 회의 ↪ Antigravity로 대신"],
            "another graph's too, and not the graph on screen's"
        );

        // Sent, but empty: no one stands in; the graph on screen isn't asked.
        let empty = parse_blocks(&item(json!([])));
        assert_eq!(empty[0].standing.as_deref(), Some(&[][..]));
        assert!(standing_lines_of(&empty[0], || panic!("no fallback when the backend says")).is_empty());

        // An older backend: no `standing` (or `null`), the graph on screen tells.
        let mut older = item(Value::Null);
        assert_eq!(standing_lines_of(&parse_blocks(&older)[0], open_graph), ["열어 둔 그래프의 줄"]);
        older["blocks"][0].as_object_mut().unwrap().remove("standing");
        let old = parse_blocks(&older);
        assert_eq!(old[0].standing, None);
        assert_eq!(standing_lines_of(&old[0], open_graph), ["열어 둔 그래프의 줄"]);
        let odd = parse_blocks(&item(json!("dev-core")));
        assert_eq!((odd.len(), odd[0].standing.as_ref()), (1, None), "not a list: as if not sent");

        // `/api/inbox` has the same `blocks` (2.4, 5.5).
        let inbox = json!({ "questions": [], "replies": [], "blocks": present["blocks"].clone() });
        assert_eq!(parse_blocks(&inbox), blocks);
    }

    /// 5.5: `{ ok, runtime }` of an agent's `[Claude로 대신하기]`. A CLI this version doesn't know
    /// (or none named) started all the same; only `ok: false` didn't.
    #[test]
    fn an_agents_stand_in_started_on_a_cli_this_version_doesnt_know_is_started() {
        assert_eq!(standin_on_note(&json!({ "ok": true, "runtime": "ClaudeCli" })), Ok(None));
        assert_eq!(standin_on_note(&json!({ "ok": true, "runtime": "Agy" })), Ok(None));
        assert_eq!(standin_on_note(&json!({ "ok": true, "runtime": "FutureCli" })), Ok(Some(STANDIN_STARTED)));
        assert_eq!(standin_on_note(&json!({ "ok": true })), Ok(Some(STANDIN_STARTED)));
        assert_eq!(standin_on_note(&json!({ "ok": true, "runtime": null })), Ok(Some(STANDIN_STARTED)));
        assert_eq!(STANDIN_STARTED, "대신 실행을 시작했어요");
        assert_eq!(
            standin_on_note(&json!({ "ok": false, "runtime": "ClaudeCli" })),
            Err("대신 실행을 시작하지 못했어요".into())
        );
        assert_eq!(standin_on_note(&json!({ "ok": false, "error": LOGIN })), Err(LOGIN.into()));
    }

    /// The band: blocked → `[Claude로 대신하기]` (or why not); standing in → what, until when.
    #[test]
    fn an_agents_band_offers_a_stand_in_or_tells_whose_it_runs_on() {
        let limits = Limits::default();
        let node = AgentNode { runtime: Runtime::CodexCli, ..AgentNode::default() };
        let from_item = held("dev-core", Some("Agy"), None);
        assert_eq!(agent_offer(true, true, &limits, &node, Some(&from_item)), AgentOffer::Button(Runtime::Agy));
        let refused = held("dev-core", None, Some(LOGIN));
        assert_eq!(agent_offer(true, true, &limits, &node, Some(&refused)), AgentOffer::Refused(LOGIN.into()));
        // A wait of its own: the settings name the CLI.
        assert_eq!(agent_offer(true, true, &limits, &node, None), AgentOffer::Button(Runtime::ClaudeCli));
        let own = AgentNode { standin: AgentStandin::Use(Runtime::Agy), ..node.clone() };
        assert_eq!(agent_offer(true, true, &limits, &own, None), AgentOffer::Button(Runtime::Agy));
        let never = AgentNode { standin: AgentStandin::Never, ..node.clone() };
        assert_eq!(agent_offer(true, true, &limits, &never, None), AgentOffer::None);
        // Short, an older backend, or the graph waits: none.
        assert_eq!(agent_offer(true, false, &limits, &node, Some(&from_item)), AgentOffer::None);
        assert_eq!(agent_offer(false, true, &limits, &node, Some(&from_item)), AgentOffer::None);
        let wait = Limits { long_block: LongBlock::Wait, ..limits };
        assert_eq!(agent_offer(true, true, &wait, &node, Some(&from_item)), AgentOffer::None);

        // 409: the backend's line, which names the CLI; else that with the reason.
        assert_eq!(refusal_text(Runtime::ClaudeCli, LOGIN), LOGIN);
        assert_eq!(
            refusal_text(Runtime::ClaudeCli, "지금 도는 턴이 끝난 뒤에 대신할 수 있어요"),
            "Claude로 대신할 수 없어요: 지금 도는 턴이 끝난 뒤에 대신할 수 있어요"
        );

        let reset = local_ms(12, 20, 2, 24);
        let run: Standin = serde_json::from_value(json!({
            "runtime": "ClaudeCli", "model": "", "since_ms": 1,
            "block": { "runtime": "CodexCli", "scope": "account", "reset_ms": reset, "window": "weekly", "shared": true },
        }))
        .unwrap();
        assert_eq!(standing_text(&run), "↪ Codex 주간 한도로 Claude가 대신 일해요 · 12월 20일 02:24까지");
        let mut five = run.clone();
        (five.runtime, five.block.runtime, five.block.window) =
            (Runtime::CodexCli, Runtime::ClaudeCli, QuotaWindow::FiveHour);
        assert_eq!(standing_text(&five), "↪ Claude 5시간 한도로 Codex가 대신 일해요 · 12월 20일 02:24까지");
        five.block.window = QuotaWindow::Unknown;
        five.block.reset_ms = 0;
        assert_eq!(standing_text(&five), "↪ Claude 한도로 Codex가 대신 일해요");

        // The card: `↪ Claude로 대신`; a running turn keeps what it does.
        assert_eq!(card_line(Runtime::ClaudeCli, None), ("↪ Claude로 대신".into(), None, Runtime::ClaudeCli.color()));
        assert_eq!(
            card_line(Runtime::ClaudeCli, Some(("⚙ 작업 중".into(), Some("3분".into()), 1))),
            ("⚙ 작업 중".into(), Some("↪ Claude · 3분".into()), 1)
        );
    }

    /// 자 6: what the other CLIs did is in the agent's usage row; nothing from an older backend.
    #[test]
    fn the_usage_row_tells_the_turns_and_cost_on_other_clis() {
        let usage = |turns, cost: Option<f64>, tokens: u64| RuntimeUsage {
            turns,
            usage: Usage {
                input_tokens: tokens,
                output_tokens: 0,
                cost_usd: cost.unwrap_or(0.0),
                has_usage: tokens > 0,
                has_cost: cost.is_some(),
            },
        };
        let by_runtime = HashMap::from([
            (Runtime::CodexCli, usage(7, None, 9_000)),
            (Runtime::ClaudeCli, usage(3, Some(1.2), 5_000)),
            (Runtime::Agy, usage(2, None, 1_500)),
        ]);
        assert_eq!(
            usage_lines(Runtime::CodexCli, &by_runtime),
            ["Claude로 대신: 3턴, $1.20", "Antigravity로 대신: 2턴, 토큰 1.5k"]
        );
        let only_own = HashMap::from([(Runtime::CodexCli, usage(7, None, 9_000))]);
        assert!(usage_lines(Runtime::CodexCli, &only_own).is_empty());
        assert!(usage_lines(Runtime::CodexCli, &HashMap::new()).is_empty(), "an older backend");
        let no_usage = HashMap::from([(Runtime::ClaudeCli, usage(1, None, 0))]);
        assert_eq!(usage_lines(Runtime::Agy, &no_usage), ["Claude로 대신: 1턴"]);
    }

    /// The settings as the screen shows and saves them, and what an unknown value reads as.
    #[test]
    fn the_settings_show_their_values_and_unknown_ones_read_as_the_defaults() {
        let mut l = Limits::default();
        assert_eq!(l.long_block, LongBlock::Ask);
        let shown: Vec<_> = Runtime::ALL.into_iter().map(|from| graph_target(&l, from)).collect();
        assert_eq!(shown, [Runtime::CodexCli, Runtime::ClaudeCli, Runtime::ClaudeCli]);
        assert_eq!(targets(Runtime::CodexCli), [Runtime::ClaudeCli, Runtime::Agy]);
        set_graph_target(&mut l, Runtime::CodexCli, Runtime::Agy);
        set_graph_target(&mut l, Runtime::ClaudeCli, Runtime::ClaudeCli);
        assert_eq!((l.standin_for_codex, l.standin_for_claude), (Runtime::Agy, Runtime::CodexCli));
        // A graph naming the CLI itself shows (and the backend uses) the default.
        l.standin_for_agy = Runtime::Agy;
        assert_eq!(graph_target(&l, Runtime::Agy), Runtime::ClaudeCli);

        let own = Runtime::CodexCli;
        let values: Vec<_> = agent_choices(own, &l).into_iter().map(|(v, label, _)| (v, label)).collect();
        assert_eq!(
            values,
            [
                ("graph", "그래프 설정 따름"),
                ("never", "대신하지 않음"),
                ("Claude", "Claude"),
                ("Antigravity", "Antigravity")
            ]
            .map(|(v, l)| (v.to_string(), l.to_string()))
        );
        assert_eq!(agent_choices(own, &l)[0].2.as_deref(), Some("지금 그래프 설정: Antigravity"));
        for choice in [AgentStandin::Graph, AgentStandin::Never, AgentStandin::Use(Runtime::ClaudeCli)] {
            assert_eq!(agent_choice(&agent_choice_value(choice, own), own), choice);
        }
        assert_eq!(agent_choice_value(AgentStandin::Use(own), own), "never", "its own CLI stands in for nothing");
        assert_eq!(agent_choice("Gemini", own), AgentStandin::Graph);
        assert_eq!(agent_choice("Codex", own), AgentStandin::Graph);

        // What the backend's graph says; values this version doesn't know read as the defaults.
        let g: Graph = serde_json::from_value(json!({
            "limits": { "long_block": "stand-in", "standin_for_codex": "Agy" },
            "nodes": [{ "id": 1, "name": "a", "runtime": "CodexCli", "standin": { "use": "ClaudeCli" } },
                      { "id": 2, "name": "b", "runtime": "CodexCli", "standin": "never" }],
        }))
        .unwrap();
        assert_eq!((g.limits.long_block, g.limits.standin_for_codex), (LongBlock::StandIn, Runtime::Agy));
        assert_eq!(g.limits.standin_for_claude, Runtime::CodexCli, "missing: the default");
        assert_eq!(agent_choice_value(g.nodes[0].standin, Runtime::CodexCli), "Claude");
        assert_eq!(agent_choice_value(g.nodes[1].standin, Runtime::CodexCli), "never");
        let later: Graph = serde_json::from_value(json!({
            "limits": { "long_block": "ask-twice" },
            "nodes": [{ "id": 1, "name": "a", "runtime": "CodexCli", "standin": "only-at-night" }],
        }))
        .unwrap();
        assert_eq!(later.limits.long_block, LongBlock::Ask);
        assert_eq!(agent_choice_value(later.nodes[0].standin, Runtime::CodexCli), "graph");
        // An older backend's graph has none of them: the defaults, and the screen hides them.
        let old: Graph = serde_json::from_value(json!({ "limits": { "max_nodes": 4 } })).unwrap();
        assert_eq!(old.limits.long_block, LongBlock::Ask);
        assert!(AgentRuntime::inert().backend_has_standin(), "a graph run here has them");
    }

    /// 자 7: a change in the user's editor reaches the backend's graph, both as this PC's runtime
    /// takes the editor's graph and as a diff to a backend (what the mirror sends).
    #[test]
    fn the_editors_save_carries_the_stand_in_settings() {
        let mut g = Graph::default();
        let dev = g.add_agent(Runtime::CodexCli, 0., 0.);
        g.node_mut(dev).unwrap().name = "dev".into();
        let before = g.clone();
        let mut after = g.clone();
        after.limits.long_block = LONG_BLOCK_CHOICES[2].0;
        set_graph_target(&mut after.limits, Runtime::CodexCli, Runtime::Agy);
        after.node_mut(dev).unwrap().standin = agent_choice("Claude", Runtime::CodexCli);
        let check = |g: &Graph| {
            assert_eq!((g.limits.long_block, g.limits.standin_for_codex), (LongBlock::Wait, Runtime::Agy));
            assert_eq!(g.node(dev).unwrap().standin, AgentStandin::Use(Runtime::ClaudeCli));
        };

        let here = AgentRuntime::inert();
        let (mut graph, mut rev) = (before.clone(), 0);
        here.sync_editor(&mut graph, &mut rev);
        graph = after.clone();
        here.sync_editor(&mut graph, &mut rev);
        check(&here.lock().graph);

        let backend = AgentRuntime::inert();
        backend.sync_graph(&before);
        let diff = GraphDiff::between(&before, &after).expect("the settings are a change");
        let sent: GraphDiff = serde_json::from_str(&serde_json::to_string(&diff).unwrap()).unwrap();
        backend.apply_editor_diffs(&[("s-1".into(), sent)]).unwrap();
        check(&backend.lock().graph);
    }
}
