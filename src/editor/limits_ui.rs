//! Presentation of finite and unlimited caps, shared by the settings and usage views.

use crate::model::{Graph, LimitKind, Limits, Runtime, is_unlimited};
use gpui::{ClickEvent, Context, ElementId, Stateful, div, prelude::*, rgb};

use super::components::{chip, tip};
use super::theme::{FAINT, TEXT};
use super::{Field, GraphEditor};

/// A CLI's 동시 실행 when it is first limited (from `제한 없음`).
pub(super) const RUNNING_START: u32 = 2;
/// The most a CLI's 동시 실행 goes up to by `+`.
const RUNNING_MAX: u32 = 32;

/// A CLI's 동시 실행 after `−` or `+`: stays limited (1 at least); `제한 없음` is its own chip.
pub(super) fn bumped_running(current: Option<u32>, delta: i64) -> Option<u32> {
    current.map(|n| (i64::from(n) + delta).clamp(1, i64::from(RUNNING_MAX)) as u32)
}

/// A CLI's 동시 실행 after its `제한 없음` chip is pressed.
pub(super) fn toggled_running(current: Option<u32>) -> Option<u32> {
    if current.is_some() { None } else { Some(RUNNING_START) }
}

pub(super) fn finite_cap(cap: u32) -> Option<u64> {
    (!is_unlimited(cap)).then_some(u64::from(cap))
}

pub(super) fn cap_text(label: &str, used: u64, cap: u32) -> String {
    match finite_cap(cap) {
        Some(cap) => format!("{label} {used}/{cap}"),
        None => format!("{label} {used}"),
    }
}

pub(super) fn near_cap(used: u64, cap: u32) -> bool {
    finite_cap(cap).is_some_and(|cap| cap == 0 || used as f64 >= cap as f64 * 0.8)
}

pub(super) fn group_badge_visible(used: u32, cap: u32, selected: bool) -> bool {
    used > 0 && (selected || near_cap(u64::from(used), cap))
}

pub(super) fn spawn_hint(limits: &Limits) -> String {
    let children = if limits.is_unlimited(LimitKind::Children) {
        "자식 제한 없음".to_string()
    } else {
        format!("자식 {}개", limits.max_children)
    };
    let depth = if limits.is_unlimited(LimitKind::Depth) {
        "깊이 제한 없음".to_string()
    } else {
        format!("깊이 {}까지", limits.max_depth)
    };
    format!("켜면 하위 에이전트({children}, {depth})와 새 그래프를 만들 수 있어요.")
}

pub(super) fn unlimited_advice(graph: &Graph) -> Option<&'static str> {
    let limits = &graph.limits;
    if !limits.is_unlimited(LimitKind::TotalTurns) || limits.max_tokens > 0 {
        return None;
    }
    if limits.max_cost_usd <= 0.0 {
        Some("토큰·비용 예산도 꺼져 있어요. 에이전트가 멈출 때까지 계속 쓸 수 있으니 토큰 예산을 정해 두길 권해요.")
    } else if graph.nodes.iter().any(|n| !n.archived && n.runtime != Runtime::ClaudeCli) {
        Some("비용 예산은 Claude에만 적용돼요. 토큰 예산도 정해 두길 권해요.")
    } else {
        None
    }
}

pub(super) fn unlimited_tip(on: bool, restore: u32, used: Option<u32>) -> String {
    if !on {
        return "이 한도를 없애요".into();
    }
    let mut text = format!("다시 {restore}까지로 제한해요");
    if let Some(used) = used.filter(|used| *used >= restore) {
        text.push_str(&format!("\n이미 {used}턴을 써서 기다리는 요청이 오류로 닫혀요"));
    }
    text
}

pub(super) fn bumped_limit(limits: &Limits, kind: LimitKind, delta: i64) -> u32 {
    (i64::from(limits.get(kind)) + delta).clamp(if kind == LimitKind::Depth { 0 } else { 1 }, 10_000) as u32
}

/// A pasted cap in the range its settings field accepts (1..=`max`); "no limit" stays.
pub(super) fn pasted_cap(cap: u32, max: u32) -> u32 {
    if is_unlimited(cap) { cap } else { cap.clamp(1, max) }
}

/// What a settings field with "no limit" on shows instead of its text field.
pub(super) fn unlimited_field_text(field: Field) -> &'static str {
    if field == Field::Timeout { "출력이 없어도 중지하지 않아요" } else { "제한 없이 써요" }
}

pub(super) fn turn_field_value(cap: u32, restore: u32) -> u32 {
    if crate::model::is_unlimited(cap) { restore } else { cap }
}

pub(super) fn turn_field_refresh(was_unlimited: bool, unlimited: bool, restore: u32) -> Option<String> {
    (was_unlimited != unlimited).then(|| restore.to_string())
}

// The label can wrap, while the controls keep their intrinsic width in this ordinary flex row.
pub(super) fn limit_row(label: &'static str, hint: &'static str, controls: impl IntoElement) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text_sm().text_color(rgb(TEXT)).child(label))
                .child(div().text_xs().text_color(rgb(FAINT)).child(hint)),
        )
        .child(div().flex_none().flex().items_center().gap_2().child(controls))
}

impl GraphEditor {
    /// Whether the cap behind `field` of `owner` is unlimited, and the number its text field shows.
    /// `None` for fields that have no "no limit".
    pub(super) fn cap_field_state(&self, owner: u64, field: Field) -> Option<(bool, u32)> {
        match field {
            Field::MaxTurns => self
                .graph
                .node(owner)
                .map(|n| (n.turns_unlimited(), turn_field_value(n.max_turns, n.turns_restore_value()))),
            Field::Timeout => self
                .graph
                .node(owner)
                .map(|n| (n.timeout_unlimited(), turn_field_value(n.timeout_min, n.timeout_restore_value()))),
            Field::GroupMaxTurns => self
                .graph
                .group(owner)
                .map(|g| (g.turns_unlimited(), turn_field_value(g.max_turns, g.turns_restore_value()))),
            _ => None,
        }
    }

    /// Hides or shows the text fields whose cap became unlimited or finite elsewhere, refilling a
    /// field that comes back with the cap's number.
    pub(super) fn sync_cap_fields(&mut self, cx: &mut Context<Self>) {
        let Some(owner) = self.selected else { return };
        let states: Vec<_> = self.fields.iter().map(|f| self.cap_field_state(owner, f.kind)).collect();
        for (field, state) in self.fields.iter_mut().zip(states) {
            let Some((unlimited, restore)) = state else { continue };
            if let Some(value) = turn_field_refresh(field.unlimited, unlimited, restore) {
                field.input.update(cx, |input, cx| input.set_text(value, cx));
                field.error = None;
            }
            field.unlimited = unlimited;
        }
    }

    /// The `제한 없음` chip of a settings field with a cap (`cap_field_state`).
    pub(super) fn cap_chip(
        &self,
        id: impl Into<ElementId>,
        owner: u64,
        field: Field,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let fallback = match field {
            Field::GroupMaxTurns => crate::model::GROUP_TURNS_FALLBACK,
            Field::Timeout => crate::model::TIMEOUT_MIN_FALLBACK,
            _ => crate::model::AGENT_TURNS_FALLBACK,
        };
        let (on, restore) = self.cap_field_state(owner, field).unwrap_or((false, fallback));
        chip(id, "제한 없음", on)
            .flex_none()
            .whitespace_nowrap()
            .tooltip(tip(unlimited_tip(on, restore, None)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                match field {
                    Field::GroupMaxTurns => {
                        if let Some(g) = this.graph.group_mut(owner) {
                            g.set_turns_unlimited(!on);
                        }
                    }
                    Field::Timeout => {
                        if let Some(n) = this.graph.node_mut(owner) {
                            n.set_timeout_unlimited(!on);
                        }
                    }
                    _ => {
                        if let Some(n) = this.graph.node_mut(owner) {
                            n.set_turns_unlimited(!on);
                        }
                    }
                }
                this.sync_cap_fields(cx);
                this.sync();
                cx.notify();
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentNode, Group, UNLIMITED};

    /// The backend card's 동시 실행: `+`/`−` stay between 1 and the most, `제한 없음` toggles.
    #[test]
    fn running_steps_stay_limited_and_the_chip_toggles() {
        assert_eq!(bumped_running(Some(2), 1), Some(3));
        assert_eq!(bumped_running(Some(1), -1), Some(1), "not to 0, which would mean no limit");
        assert_eq!(bumped_running(Some(RUNNING_MAX), 1), Some(RUNNING_MAX));
        assert_eq!(bumped_running(None, 1), None);
        assert_eq!(toggled_running(None), Some(RUNNING_START));
        assert_eq!(toggled_running(Some(5)), None);
    }

    #[test]
    fn unlimited_display_has_no_denominator_meter_or_warning() {
        for label in ["턴", "자식", "그룹 턴", "이번 메시지 턴"] {
            assert_eq!(cap_text(label, 12, 30), format!("{label} 12/30"));
            let text = cap_text(label, 12, UNLIMITED);
            assert_eq!(text, format!("{label} 12"));
            assert!(!text.contains(&UNLIMITED.to_string()));
        }
        assert_eq!(finite_cap(200), Some(200));
        assert_eq!(finite_cap(UNLIMITED), None);
        assert!(near_cap(180, 200));
        assert!(!near_cap(900, UNLIMITED));
        assert!(!group_badge_visible(12, UNLIMITED, false));
        assert!(group_badge_visible(12, UNLIMITED, true));
        assert!(!group_badge_visible(0, UNLIMITED, true));
    }

    #[test]
    fn creation_hint_handles_each_unlimited_cap_independently() {
        for children in [false, true] {
            for depth in [false, true] {
                let mut limits = Limits::default();
                limits.set_unlimited(LimitKind::Children, children);
                limits.set_unlimited(LimitKind::Depth, depth);
                let text = spawn_hint(&limits);
                assert!(text.contains(if children { "자식 제한 없음" } else { "자식 4개" }));
                assert!(text.contains(if depth { "깊이 제한 없음" } else { "깊이 2까지" }));
                assert!(!text.contains(&UNLIMITED.to_string()));
            }
        }
    }

    #[test]
    fn unlimited_cost_advice_covers_budgets_and_live_runtimes() {
        for unlimited in [false, true] {
            for tokens in [false, true] {
                for cost in [false, true] {
                    // No agents, Claude only, mixed, archived non-Claude only, mixed with Agy.
                    for composition in 0..5 {
                        let mut graph = Graph::default();
                        graph.nodes.clear();
                        if composition > 0 {
                            graph.nodes.push(AgentNode::default());
                        }
                        if composition >= 2 {
                            graph.nodes.push(AgentNode {
                                runtime: if composition == 4 { Runtime::Agy } else { Runtime::CodexCli },
                                archived: composition == 3,
                                ..Default::default()
                            });
                        }
                        graph.limits.set_unlimited(LimitKind::TotalTurns, unlimited);
                        graph.limits.max_tokens = if tokens { 1 } else { 0 };
                        graph.limits.max_cost_usd = if cost { 1.0 } else { 0.0 };
                        let text = unlimited_advice(&graph);
                        let expected = unlimited && !tokens && (!cost || composition == 2 || composition == 4);
                        assert_eq!(text.is_some(), expected, "{unlimited} {tokens} {cost} {composition}");
                        if let Some(text) = text {
                            assert!(text.starts_with(if cost {
                                "비용 예산은 Claude에만"
                            } else {
                                "토큰·비용 예산도 꺼져"
                            }));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn limit_buttons_saturate_and_restore_tooltip_warns_only_when_needed() {
        let mut limits = Limits::default();
        for kind in [LimitKind::Nodes, LimitKind::Children, LimitKind::Depth, LimitKind::TotalTurns] {
            limits.set_value(kind, 10_000);
            assert_eq!(bumped_limit(&limits, kind, 10), 10_000);
            limits.set_value(kind, if kind == LimitKind::Depth { 0 } else { 1 });
            assert_eq!(bumped_limit(&limits, kind, -10), limits.get(kind));
        }
        assert_eq!(unlimited_tip(false, 30, Some(900)), "이 한도를 없애요");
        assert_eq!(unlimited_tip(true, 200, Some(199)), "다시 200까지로 제한해요");
        assert_eq!(
            unlimited_tip(true, 200, Some(200)),
            "다시 200까지로 제한해요\n이미 200턴을 써서 기다리는 요청이 오류로 닫혀요"
        );
    }

    #[test]
    fn turn_fields_restore_remembered_values_and_accept_external_finite_values() {
        let mut node = AgentNode { max_turns: 45, ..Default::default() };
        let mut group = Group { max_turns: 75, ..Default::default() };
        assert_eq!(turn_field_value(node.max_turns, node.turns_restore_value()), 45);
        assert_eq!(turn_field_value(group.max_turns, group.turns_restore_value()), 75);
        node.set_turns_unlimited(true);
        group.set_turns_unlimited(true);
        assert_eq!(turn_field_value(node.max_turns, node.turns_restore_value()), 45);
        assert_eq!(turn_field_value(group.max_turns, group.turns_restore_value()), 75);
        node.set_turns_unlimited(false);
        group.set_turns_unlimited(false);
        node.max_turns = 55;
        group.max_turns = 85;
        assert_eq!(
            turn_field_refresh(
                true,
                node.turns_unlimited(),
                turn_field_value(node.max_turns, node.turns_restore_value())
            ),
            Some("55".into())
        );
        assert_eq!(
            turn_field_refresh(
                true,
                group.turns_unlimited(),
                turn_field_value(group.max_turns, group.turns_restore_value())
            ),
            Some("85".into())
        );
        assert_eq!(turn_field_refresh(false, false, 55), None);
        let legacy_node = AgentNode { max_turns: UNLIMITED, ..Default::default() };
        let legacy_group = Group { max_turns: UNLIMITED, ..Default::default() };
        assert_eq!(turn_field_value(legacy_node.max_turns, legacy_node.turns_restore_value()), 30);
        assert_eq!(turn_field_value(legacy_group.max_turns, legacy_group.turns_restore_value()), 60);
        for value in ["", "0", "1001", "4294967295"] {
            assert!(super::super::parse_limit(value, 1, 1000).is_err());
        }
    }

    #[test]
    fn the_timeout_field_pastes_shows_and_restores_like_the_turn_fields() {
        assert_eq!(pasted_cap(UNLIMITED, 1_440), UNLIMITED);
        assert_eq!(pasted_cap(0, 1_440), 1);
        assert_eq!(pasted_cap(5_000, 1_440), 1_440);
        assert_eq!(pasted_cap(5_000, 1_000), 1_000);
        assert_eq!(unlimited_field_text(Field::Timeout), "출력이 없어도 중지하지 않아요");
        assert_eq!(unlimited_field_text(Field::MaxTurns), "제한 없이 써요");
        let mut node = AgentNode::default();
        assert_eq!(turn_field_value(node.timeout_min, node.timeout_restore_value()), 30);
        node.timeout_min = 45;
        node.set_timeout_unlimited(true);
        assert_eq!(turn_field_value(node.timeout_min, node.timeout_restore_value()), 45);
        assert_eq!(unlimited_tip(true, node.timeout_restore_value(), None), "다시 45까지로 제한해요");
    }
}
