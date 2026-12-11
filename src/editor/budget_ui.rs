//! Token / cost budget inputs of the overview's limits card (#25). The runtime checks them
//! before starting a turn; here they are edited with the same inline validation as other numbers.

use gpui::{AnyElement, Context, Entity, FontWeight, Subscription, div, prelude::*, relative, rgb};

use crate::text_input::{Changed, TextInput};

use super::GraphEditor;
use super::components::meter_row;
use super::theme::{BORDER, FAINT, MUTED, RED, TEXT, fmt_tokens};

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
    pub(super) fn render_budget_rows(&self) -> AnyElement {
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
                    fmt_tokens(used.input_tokens + used.output_tokens),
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
                    .child("작업 예산 · 새 턴을 시작하기 전에 확인하고, 넘으면 새 턴을 시작하지 않아요"),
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
            .into_any_element()
    }
}

/// How close the graph is to its token / cost budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum BudgetLevel {
    #[default]
    Fine,
    /// 80 % used (or the backend says so).
    Warning,
    /// Used up: no new turn starts.
    Spent,
}

impl BudgetLevel {
    pub(super) fn of(fraction: Option<f64>, backend_warning: bool) -> Self {
        match fraction {
            Some(f) if f >= 1.0 => Self::Spent,
            Some(f) if f >= 0.8 => Self::Warning,
            _ if backend_warning => Self::Warning,
            _ => Self::Fine,
        }
    }
}

/// The level just reached, if `now` is above what was last seen. Coming back down (a raised
/// limit, a new task) only re-arms the warning; it says nothing.
pub(super) fn budget_crossed(seen: BudgetLevel, now: BudgetLevel) -> Option<BudgetLevel> {
    (now > seen).then_some(now)
}

impl GraphEditor {
    /// The graph's budget level now.
    pub(super) fn budget_level(&self) -> BudgetLevel {
        let s = self.runtime.lock();
        BudgetLevel::of(s.budget_fraction(), s.backend_budget_warning)
    }

    /// Says once when the budget passes 80 % and once when it runs out (called when the runtime
    /// changes). Showing another graph only takes in its level, without a toast.
    pub(super) fn watch_budget(&mut self) {
        let now = self.budget_level();
        match budget_crossed(self.budget_seen, now) {
            Some(BudgetLevel::Spent) => self.notice_error(
                "예산을 다 썼어요 · 새 턴이 시작되지 않아요. 개요의 예산을 올리거나 새 작업으로 시작하세요.",
            ),
            Some(BudgetLevel::Warning) => self.notice("예산의 80%를 넘었어요. 이대로 가면 곧 새 턴이 멈춰요."),
            _ => {}
        }
        self.budget_seen = now;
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
            let now = BudgetLevel::of(Some(f), false);
            if let Some(l) = budget_crossed(seen, now) {
                said.push((f, l));
            }
            seen = now;
        }
        // 0.81 → warning, 1.0 → spent, and after coming back down 0.9 warns again.
        assert_eq!(said, vec![(0.81, Warning), (1.0, Spent), (0.9, Warning)]);
        // Jumping straight past both says only the higher one.
        assert_eq!(budget_crossed(Fine, BudgetLevel::of(Some(1.5), false)), Some(Spent));
    }

    #[test]
    fn the_backend_warning_counts_and_no_budget_is_fine() {
        assert_eq!(BudgetLevel::of(None, false), BudgetLevel::Fine);
        assert_eq!(BudgetLevel::of(None, true), BudgetLevel::Warning);
        assert_eq!(BudgetLevel::of(Some(0.1), true), BudgetLevel::Warning);
        assert_eq!(BudgetLevel::of(Some(1.0), true), BudgetLevel::Spent);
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
