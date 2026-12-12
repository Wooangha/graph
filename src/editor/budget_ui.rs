//! Token / cost budget inputs of the overview's limits card (#25). The runtime checks them
//! before starting a turn; here they are edited with the same inline validation as other numbers.

use std::collections::HashMap;

use gpui::{
    AnyElement, ClickEvent, Context, CursorStyle, Entity, FontWeight, Subscription, div, prelude::*, relative, rgb,
};

use crate::text_input::{Changed, TextInput};

use super::components::{ghost, meter_row};
use super::theme::{BORDER, FAINT, MUTED, RED, TEXT, fmt_tokens};
use super::toast::{GraphRef, Severity, ToastAction, ToastSpec};
use super::{GraphEditor, OverviewTab};

/// Whole tokens, `0` = no limit.
pub fn parse_tokens(text: &str) -> Result<u64, String> {
    let t = text.trim().replace(',', "");
    if t.is_empty() {
        return Ok(0);
    }
    t.parse::<u64>().map_err(|_| "숫자(정수)로 입력해 주세요. 0이면 끄는 거예요".to_string())
}

/// Dollars with at most a few decimals, `0` = no limit.
pub fn parse_cost(text: &str) -> Result<f64, String> {
    let t = text.trim().trim_start_matches('$');
    if t.is_empty() {
        return Ok(0.0);
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(v),
        Ok(_) => Err("0 이상의 금액이어야 해요".to_string()),
        Err(_) => Err("금액을 숫자로 입력해 주세요 (예: 5 또는 2.5). 0이면 끄는 거예요".to_string()),
    }
}

pub struct BudgetUi {
    pub tokens: Entity<TextInput>,
    pub cost: Entity<TextInput>,
    pub tokens_error: Option<String>,
    pub cost_error: Option<String>,
    _subs: Vec<Subscription>,
}

fn show_tokens(v: u64) -> String {
    if v == 0 { String::new() } else { v.to_string() }
}

fn show_cost(v: f64) -> String {
    if v <= 0.0 { String::new() } else { format!("{v}") }
}

impl BudgetUi {
    pub fn new(limits: crate::model::Limits, cx: &mut Context<GraphEditor>) -> Self {
        let tokens = cx.new(|cx| TextInput::new(cx, show_tokens(limits.max_tokens), "끔 (0)"));
        let cost = cx.new(|cx| TextInput::new(cx, show_cost(limits.max_cost_usd), "끔 (0)"));
        let t = cx.subscribe(&tokens, |this: &mut GraphEditor, input, _: &Changed, cx| {
            let text = input.read(cx).text().to_string();
            match parse_tokens(&text) {
                Ok(v) => {
                    this.graph.limits.max_tokens = v;
                    this.budget.tokens_error = None;
                    this.sync();
                }
                Err(e) => {
                    this.budget.tokens_error = Some(format!("{e} · 지금 적용된 값: {}", this.graph.limits.max_tokens));
                }
            }
            cx.notify();
        });
        let c = cx.subscribe(&cost, |this: &mut GraphEditor, input, _: &Changed, cx| {
            let text = input.read(cx).text().to_string();
            match parse_cost(&text) {
                Ok(v) => {
                    this.graph.limits.max_cost_usd = v;
                    this.budget.cost_error = None;
                    this.sync();
                }
                Err(e) => {
                    this.budget.cost_error = Some(format!("{e} · 지금 적용된 값: ${}", this.graph.limits.max_cost_usd));
                }
            }
            cx.notify();
        });
        Self { tokens, cost, tokens_error: None, cost_error: None, _subs: vec![t, c] }
    }
}

impl GraphEditor {
    /// Puts the active graph's limits into the inputs (after switching graph).
    pub(super) fn reload_budget_inputs(&mut self, cx: &mut Context<Self>) {
        let l = self.graph.limits;
        self.budget.tokens.update(cx, |t, cx| t.set_text(show_tokens(l.max_tokens), cx));
        self.budget.cost.update(cx, |t, cx| t.set_text(show_cost(l.max_cost_usd), cx));
        self.budget.tokens_error = None;
        self.budget.cost_error = None;
    }

    /// The two budget inputs plus a usage bar when a limit is set and usage is reported.
    pub(super) fn render_budget_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let field =
            |label: &'static str, hint: &'static str, input: Entity<TextInput>, error: Option<String>| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(div().text_sm().text_color(rgb(TEXT)).child(label))
                            .child(div().text_xs().text_color(rgb(FAINT)).child(hint)),
                    )
                    .child(input)
                    .children(error.map(|e| {
                        div().text_xs().line_height(relative(1.4)).text_color(rgb(RED)).child(format!("⚠ {e}"))
                    }))
            };
        let (fraction, used) = {
            let s = self.runtime.lock();
            (s.budget_fraction(), s.total_usage)
        };
        let l = self.graph.limits;
        let usage = fraction.map(|f| {
            let mut detail = Vec::new();
            if l.max_tokens > 0 && used.has_usage {
                detail.push(format!(
                    "{} / {}",
                    fmt_tokens(used.input_tokens.saturating_add(used.output_tokens)),
                    fmt_tokens(l.max_tokens)
                ));
            }
            if l.max_cost_usd > 0.0 && used.has_cost {
                detail.push(format!("${:.2} / ${:.2}", used.cost_usd, l.max_cost_usd));
            }
            meter_row("예산 사용", detail.join(" · "), f)
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .pt_1()
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child("그래프 누적 예산 · 새 턴을 시작하기 전에 확인하고, 넘으면 새 턴을 시작하지 않아요"),
            )
            .child(field(
                "토큰 상한",
                "입력+출력 합계, 비워두면 끔",
                self.budget.tokens.clone(),
                self.budget.tokens_error.clone(),
            ))
            .child(field(
                "비용 상한 (USD)",
                "비용을 보고하지 않는 런타임은 포함되지 않아요",
                self.budget.cost.clone(),
                self.budget.cost_error.clone(),
            ))
            .children(usage)
            .child(
                ghost("reset-usage")
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child("사용량 초기화")
                    .when(self.can_reset_usage(), |button| {
                        button.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.request_reset_usage(cx);
                        }))
                    })
                    .when(!self.can_reset_usage(), |button| button.opacity(0.45).cursor(CursorStyle::Arrow)),
            )
            .child(
                div().text_xs().text_color(rgb(FAINT)).child("그래프에 누적된 토큰·비용 집계를 0부터 다시 시작해요."),
            )
            .into_any_element()
    }
}

/// How close the graph is to its token / cost budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum BudgetLevel {
    #[default]
    Fine,
    /// 80 % used.
    Warning,
    /// Used up: no new turn starts.
    Spent,
}

impl BudgetLevel {
    pub(super) fn of(fraction: Option<f64>) -> Self {
        match fraction {
            Some(f) if f >= 1.0 => Self::Spent,
            Some(f) if f >= 0.8 => Self::Warning,
            _ => Self::Fine,
        }
    }
}

/// The level just reached, if `now` is above what was last seen. Coming back down (a raised
/// limit or reset usage) only re-arms the warning; it says nothing.
pub(super) fn budget_crossed(seen: BudgetLevel, now: BudgetLevel) -> Option<BudgetLevel> {
    (now > seen).then_some(now)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Observation {
    generation: u64,
    level: BudgetLevel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BudgetUpdate {
    crossed: Option<BudgetLevel>,
    clear: bool,
}

/// Alert history belongs to a graph on one backend, rather than to the view on screen.
#[derive(Default)]
pub(super) struct BudgetAlerts {
    seen: HashMap<GraphRef, Observation>,
}

impl BudgetAlerts {
    fn baseline(&mut self, graph: GraphRef, generation: u64, level: BudgetLevel) {
        self.seen.insert(graph, Observation { generation, level });
    }

    fn observe(&mut self, graph: GraphRef, generation: u64, level: BudgetLevel) -> BudgetUpdate {
        let next = Observation { generation, level };
        match self.seen.insert(graph, next) {
            Some(previous) if previous.generation == generation => {
                BudgetUpdate { crossed: budget_crossed(previous.level, level), clear: level < previous.level }
            }
            _ => BudgetUpdate { clear: true, ..Default::default() },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BudgetAction {
    Open,
    Reset,
}

fn graph_matches(target: &GraphRef, current: &GraphRef) -> bool {
    !target.backend_key.is_empty() && !target.graph_id.is_empty() && target == current
}

fn reset_allowed(connected: bool, usage: crate::runtime::Usage) -> bool {
    connected && (usage.has_usage || usage.has_cost)
}

fn take_pending_action(
    pending: &mut Option<(GraphRef, BudgetAction)>,
    current: &GraphRef,
    ready: bool,
) -> Option<BudgetAction> {
    let (target, action) = pending.take()?;
    (ready && graph_matches(&target, current)).then_some(action)
}

fn toast_key(graph: &GraphRef) -> String {
    format!("budget:{}:{}:{}", graph.backend_key.len(), graph.backend_key, graph.graph_id)
}

fn crossing_toast(graph: GraphRef, level: BudgetLevel) -> Option<ToastSpec> {
    let key = toast_key(&graph);
    let spec = match level {
        BudgetLevel::Warning => ToastSpec::new(
            Severity::Warn,
            "예산의 80%를 사용했어요. 누적 사용량이 상한에 가까워지고 있어요. 예산을 늘리거나 사용량을 초기화해주세요.",
        ).with_action("예산 관리", ToastAction::OpenBudget(graph)),
        BudgetLevel::Spent => ToastSpec::new(
            Severity::Error,
            "예산을 소진해 새 턴이 시작되지 않아요. 누적 사용량이 상한에 도달했어요. 예산을 늘리거나 사용량을 초기화해주세요.",
        ).with_action("사용량 초기화", ToastAction::ResetUsage(graph)),
        BudgetLevel::Fine => return None,
    };
    Some(spec.with_key(key))
}

impl GraphEditor {
    /// The graph's budget level now.
    pub(super) fn budget_level(&self) -> BudgetLevel {
        let s = self.runtime.lock();
        BudgetLevel::of(s.budget_fraction())
    }

    fn budget_graph_ref(&self) -> GraphRef {
        GraphRef { backend_key: self.backend_key(), graph_id: self.active_graph_id.clone() }
    }

    fn budget_observation(&self) -> (u64, BudgetLevel) {
        let s = self.runtime.lock();
        // Generation is published under this same lock with usage and limits.
        (self.runtime.snapshot_generation(), BudgetLevel::of(s.budget_fraction()))
    }

    /// A newly opened graph starts from its present level, even when already over budget.
    pub(super) fn baseline_budget(&mut self) {
        let graph = self.budget_graph_ref();
        let (generation, level) = self.budget_observation();
        self.budget_alerts.baseline(graph.clone(), generation, level);
        self.toasts.clear_key(&toast_key(&graph));
    }

    /// Announces upward crossings once; load/reconnect snapshots and downward changes are quiet.
    pub(super) fn watch_budget(&mut self) {
        if self.active_graph_id.is_empty() {
            return;
        }
        let graph = self.budget_graph_ref();
        let (generation, level) = self.budget_observation();
        let update = self.budget_alerts.observe(graph.clone(), generation, level);
        if update.clear {
            self.toasts.clear_key(&toast_key(&graph));
        }
        if let Some(spec) = update.crossed.and_then(|level| crossing_toast(graph, level)) {
            self.notice_spec(spec);
        }
    }

    pub(super) fn can_reset_usage(&self) -> bool {
        let s = self.runtime.lock();
        reset_allowed(self.can_edit(), s.total_usage)
    }

    pub(super) fn open_budget_settings(&mut self, cx: &mut Context<Self>) {
        self.open_overview_tab(OverviewTab::Settings, cx);
    }

    pub(super) fn request_reset_usage(&mut self, cx: &mut Context<Self>) {
        if !self.can_reset_usage() {
            return;
        }
        self.runtime.reset_usage();
        self.notice_spec(ToastSpec::new(Severity::Info, "사용량 초기화를 요청했어요. 새 사용량부터 예산을 집계해요."));
        cx.notify();
    }

    pub(super) fn run_budget_action(&mut self, target: GraphRef, action: BudgetAction, cx: &mut Context<Self>) {
        self.pending_budget_action = None;
        if target.backend_key.is_empty() || target.graph_id.is_empty() {
            self.notice_warn("알림의 대상 그래프를 확인하지 못했어요. 그래프를 다시 열어주세요.");
            return;
        }
        let Some(machine) = self.machine_for_backend_key(&target.backend_key) else {
            self.notice_warn("대상 백엔드가 연결되어 있지 않아요. 다시 연결한 뒤 시도해주세요.");
            return;
        };
        self.pending_toast_nav = None;
        if graph_matches(&target, &self.budget_graph_ref()) && self.view == super::machines_ui::ViewState::Ready {
            self.apply_budget_action(action, cx);
        } else {
            self.open_graph(machine, Some(target.graph_id.clone()), cx);
            // open_graph cancels older pending budget actions before starting a new navigation.
            self.pending_budget_action = Some((target, action));
        }
    }

    pub(super) fn complete_pending_budget_action(&mut self, cx: &mut Context<Self>) {
        let current = self.budget_graph_ref();
        let ready = self.view == super::machines_ui::ViewState::Ready;
        if let Some(action) = take_pending_action(&mut self.pending_budget_action, &current, ready) {
            self.apply_budget_action(action, cx);
        }
    }

    fn apply_budget_action(&mut self, action: BudgetAction, cx: &mut Context<Self>) {
        match action {
            BudgetAction::Open => self.open_budget_settings(cx),
            BudgetAction::Reset => self.request_reset_usage(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_threshold_is_announced_once_per_crossing() {
        use BudgetLevel::*;
        let levels = [0.5, 0.79, 0.81, 0.85, 0.99, 1.0, 1.2, 0.3, 0.9];
        let mut seen = Fine;
        let mut said = Vec::new();
        for f in levels {
            let now = BudgetLevel::of(Some(f));
            if let Some(l) = budget_crossed(seen, now) {
                said.push((f, l));
            }
            seen = now;
        }
        // 0.81 → warning, 1.0 → spent, and after coming back down 0.9 warns again.
        assert_eq!(said, vec![(0.81, Warning), (1.0, Spent), (0.9, Warning)]);
        // Jumping straight past both says only the higher one.
        assert_eq!(budget_crossed(Fine, BudgetLevel::of(Some(1.5))), Some(Spent));
    }

    #[test]
    fn absent_or_low_usage_is_fine_and_thresholds_are_inclusive() {
        assert_eq!(BudgetLevel::of(None), BudgetLevel::Fine);
        assert_eq!(BudgetLevel::of(Some(0.1)), BudgetLevel::Fine);
        assert_eq!(BudgetLevel::of(Some(0.8)), BudgetLevel::Warning);
        assert_eq!(BudgetLevel::of(Some(1.0)), BudgetLevel::Spent);
    }

    fn graph(backend: &str, graph_id: &str) -> GraphRef {
        GraphRef { backend_key: backend.into(), graph_id: graph_id.into() }
    }

    #[test]
    fn loading_switching_and_mirror_generations_only_record_baselines() {
        use BudgetLevel::*;
        let mut alerts = BudgetAlerts::default();
        let first = graph("local:1234", "same-id");
        let remote = graph("work:4321", "same-id");
        assert_eq!(alerts.observe(first.clone(), 1, Spent), BudgetUpdate { crossed: None, clear: true });
        assert_eq!(alerts.observe(first.clone(), 1, Spent), BudgetUpdate::default());
        assert_eq!(alerts.observe(remote.clone(), 1, Warning), BudgetUpdate { crossed: None, clear: true });
        assert_eq!(alerts.observe(remote, 1, Spent).crossed, Some(Spent));
        // A fresh mirror may have the same numeric generation as the one replaced.
        alerts.baseline(first.clone(), 1, Fine);
        assert_eq!(alerts.observe(first.clone(), 1, Warning).crossed, Some(Warning));
        assert_eq!(alerts.observe(first.clone(), 2, Spent), BudgetUpdate { crossed: None, clear: true });
        assert_eq!(alerts.observe(first, 2, Spent), BudgetUpdate::default());
    }

    #[test]
    fn raising_limits_or_resetting_usage_rearms_only_the_thresholds_left() {
        use BudgetLevel::*;
        let mut alerts = BudgetAlerts::default();
        let target = graph("local:1234", "g");
        alerts.baseline(target.clone(), 1, Fine);
        let mut observe = |fraction| alerts.observe(target.clone(), 1, BudgetLevel::of(fraction));
        assert_eq!(observe(Some(0.8)).crossed, Some(Warning));
        assert_eq!(observe(Some(1.0)).crossed, Some(Spent));
        assert_eq!(observe(Some(0.9)), BudgetUpdate { crossed: None, clear: true });
        assert_eq!(observe(Some(0.95)), BudgetUpdate::default());
        assert_eq!(observe(Some(1.0)).crossed, Some(Spent));
        assert_eq!(observe(None), BudgetUpdate { crossed: None, clear: true });
        assert_eq!(observe(Some(0.8)).crossed, Some(Warning));
        // Ordinary full snapshots and log resets retain their generation and still cross.
        assert_eq!(observe(Some(1.2)).crossed, Some(Spent));
    }

    #[test]
    fn graph_alerts_are_independent_and_toast_keys_do_not_alias() {
        use BudgetLevel::*;
        let mut alerts = BudgetAlerts::default();
        let a = graph("a:1", "g");
        let b = graph("a:1", "other");
        let c = graph("b:1", "g");
        for target in [&a, &b, &c] {
            alerts.baseline(target.clone(), 0, Fine);
        }
        assert_eq!(alerts.observe(a.clone(), 0, Warning).crossed, Some(Warning));
        assert_eq!(alerts.observe(b.clone(), 0, Warning).crossed, Some(Warning));
        assert_eq!(alerts.observe(c.clone(), 0, Warning).crossed, Some(Warning));
        assert_eq!(alerts.observe(a.clone(), 0, Warning), BudgetUpdate::default());
        assert_ne!(toast_key(&a), toast_key(&b));
        assert_ne!(toast_key(&a), toast_key(&c));
        assert_ne!(toast_key(&graph("a", "b:c")), toast_key(&graph("a:b", "c")));
    }

    #[test]
    fn pending_reset_requires_the_exact_ready_backend_and_graph() {
        let target = graph("remote:1234", "wanted");
        let mut pending = Some((target.clone(), BudgetAction::Reset));
        assert_eq!(take_pending_action(&mut pending, &graph("remote:1234", "other"), true), None);
        assert!(pending.is_none(), "wrong navigation consumes the stale action");
        for (current, ready) in [(graph("local:1234", "wanted"), true), (target.clone(), false), (graph("", ""), true)]
        {
            let mut pending = Some((target.clone(), BudgetAction::Reset));
            assert_eq!(take_pending_action(&mut pending, &current, ready), None);
        }
        let mut pending = Some((target.clone(), BudgetAction::Reset));
        assert_eq!(take_pending_action(&mut pending, &target, true), Some(BudgetAction::Reset));
        assert_eq!(take_pending_action(&mut pending, &target, true), None, "never replay a reset");
    }

    #[test]
    fn reset_requires_a_connected_graph_and_reported_usage_or_cost() {
        use crate::runtime::Usage;
        assert!(!reset_allowed(true, Usage::default()));
        assert!(!reset_allowed(true, Usage { input_tokens: 100, cost_usd: 1.0, ..Default::default() }));
        assert!(reset_allowed(true, Usage { has_usage: true, ..Default::default() }));
        assert!(reset_allowed(true, Usage { has_cost: true, ..Default::default() }));
        assert!(!reset_allowed(false, Usage { has_usage: true, has_cost: true, ..Default::default() }));
    }

    #[test]
    fn budget_toasts_use_explicit_severity_deduplication_and_graph_actions() {
        let target = graph("remote:1234", "wanted");
        let warning = crossing_toast(target.clone(), BudgetLevel::Warning).unwrap();
        assert_eq!(warning.severity, Severity::Warn);
        assert_eq!(warning.action.unwrap().1, ToastAction::OpenBudget(target.clone()));
        let spent = crossing_toast(target.clone(), BudgetLevel::Spent).unwrap();
        assert_eq!(spent.severity, Severity::Error);
        assert_eq!(spent.key, warning.key);
        assert_eq!(spent.action.unwrap().1, ToastAction::ResetUsage(target));
        assert!(spent.message.contains("새 턴이 시작되지 않아요"));
        assert!(!spent.message.contains("새 작업으로"));
        assert!(crossing_toast(graph("b", "g"), BudgetLevel::Fine).is_none());
    }

    #[test]
    fn parses_token_limits() {
        assert_eq!(parse_tokens("50000"), Ok(50_000));
        assert_eq!(parse_tokens(" 1,200,000 "), Ok(1_200_000));
        assert_eq!(parse_tokens(""), Ok(0));
        assert!(parse_tokens("5k").is_err());
        assert!(parse_tokens("-1").is_err());
    }

    #[test]
    fn parses_cost_limits() {
        assert_eq!(parse_cost("2.5"), Ok(2.5));
        assert_eq!(parse_cost("$10"), Ok(10.0));
        assert_eq!(parse_cost(""), Ok(0.0));
        assert!(parse_cost("-3").is_err());
        assert!(parse_cost("abc").is_err());
        assert!(parse_cost("NaN").is_err());
    }
}
