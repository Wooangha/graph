//! Reusable template and runtime starter card component (O3), shared by the empty canvas
//! and upcoming first-run onboarding (O1).

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, MouseButton, SharedString, div, prelude::*, px, relative, rgb,
};

use crate::model::Runtime;

use super::components::dot;
use super::templates::{self, TEMPLATES, Template};
use super::theme::{ACCENT, BG, BORDER, BORDER_STRONG, CODE_BG, FAINT, MUTED, RAISED, RED, SURFACE, TEXT, alpha};
use super::{GraphEditor, Tab};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickerMode {
    /// Applies the chosen template or single agent directly into the currently open empty graph.
    EmptyCanvas,
    /// Creates a new graph from the chosen template (or adds a single agent).
    NewGraph,
}

/// What a new graph starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Starter {
    Empty,
    /// `TEMPLATES[index]`, with each `(missing, replacement)` runtime swapped.
    Template(usize, Vec<(Runtime, Runtime)>),
    /// A single agent of this runtime.
    Agent(Runtime),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PickerOpts {
    pub(super) mode: PickerMode,
    /// When true, only templates whose required runtimes are all available are shown.
    pub(super) only_installed: bool,
    /// Whether to include the single-runtime starter row below templates.
    pub(super) show_runtimes: bool,
    /// Prefix for GPUI element IDs so multiple pickers do not collide.
    pub(super) id_prefix: &'static str,
}

/// Returns the runtimes required by `template` that are currently unavailable.
pub(super) fn missing_runtimes_for(template: &Template, is_unavailable: impl Fn(Runtime) -> bool) -> Vec<Runtime> {
    templates::required_runtimes(template).into_iter().filter(|&rt| is_unavailable(rt)).collect()
}

/// Whether `template` should be displayed under `only_installed`.
pub(super) fn template_visible(
    template: &Template,
    only_installed: bool,
    is_unavailable: impl Fn(Runtime) -> bool,
) -> bool {
    !only_installed || missing_runtimes_for(template, is_unavailable).is_empty()
}

/// Builds replacement choices when a template needs one or more unavailable runtimes.
/// Each entry is `(replacement_runtime, swaps)` mapping every missing runtime to `replacement`.
pub(super) fn swap_suggestions(missing: &[Runtime], available: &[Runtime]) -> Vec<(Runtime, Vec<(Runtime, Runtime)>)> {
    if missing.is_empty() || available.is_empty() {
        return Vec::new();
    }
    available
        .iter()
        .copied()
        .map(|replacement| {
            let swaps = missing.iter().copied().map(|m| (m, replacement)).collect();
            (replacement, swaps)
        })
        .collect()
}

/// Human-readable label for a runtime swap chip on a template card.
pub(super) fn swap_chip_label(missing: &[Runtime], replacement: Runtime) -> String {
    if missing.len() == 1 {
        format!("{} 대신 {}로", missing[0].label(), replacement.label())
    } else {
        format!("미설치 대신 {}로", replacement.label())
    }
}

impl GraphEditor {
    /// Applies `TEMPLATES[index]` (with optional runtime swaps) directly into the current empty graph,
    /// selects its primary/leader node, and pre-fills the chat input with `first_message`.
    pub(super) fn apply_template_to_current_graph(
        &mut self,
        index: usize,
        swaps: &[(Runtime, Runtime)],
        cx: &mut Context<Self>,
    ) {
        let Some(template) = TEMPLATES.get(index) else { return };
        if !self.guard_edit(cx) {
            return;
        }
        self.pull_runtime_graph(cx);
        templates::apply_with_swaps(template, &mut self.graph, swaps);
        self.sync();
        if let Some(primary) = templates::primary_node(&self.graph) {
            self.select(Some(primary), cx);
            self.tab = Tab::Activity;
            if self.chat.read(cx).text().trim().is_empty() {
                let first_msg = template.first_message.to_string();
                self.chat.update(cx, |t, cx| t.set_text(first_msg, cx));
            }
        }
        self.fit_pending = true;
        if swaps.is_empty() {
            self.notice(format!("'{}' 템플릿을 적용했어요.", template.name));
        } else {
            self.notice(format!("'{}' 템플릿을 런타임 교체 후 적용했어요.", template.name));
        }
        cx.notify();
    }

    fn run_picker_template(
        &mut self,
        mode: PickerMode,
        index: usize,
        swaps: &[(Runtime, Runtime)],
        cx: &mut Context<Self>,
    ) {
        match mode {
            PickerMode::EmptyCanvas => self.apply_template_to_current_graph(index, swaps, cx),
            PickerMode::NewGraph => {
                self.new_graph_from_starter(Starter::Template(index, swaps.to_vec()), cx);
            }
        }
    }

    /// Reusable starter card grid: templates (with required-runtime badges, swap chips and
    /// suggested first message) plus optional single-runtime cards.
    pub(super) fn render_template_cards(&self, opts: PickerOpts, cx: &mut Context<Self>) -> AnyElement {
        let is_unavailable = |rt: Runtime| self.unavailable_runtime(rt).is_some();
        let available_runtimes: Vec<Runtime> = Runtime::ALL.iter().copied().filter(|&rt| !is_unavailable(rt)).collect();

        let template_cards: Vec<AnyElement> =
            TEMPLATES
                .iter()
                .enumerate()
                .filter(|(_, t)| template_visible(t, opts.only_installed, is_unavailable))
                .map(|(i, t)| {
                    let required = templates::required_runtimes(t);
                    let missing = missing_runtimes_for(t, is_unavailable);
                    let swaps = swap_suggestions(&missing, &available_runtimes);
                    let mode = opts.mode;

                    let runtime_badges = required.into_iter().map(|rt| {
                        let unavail = is_unavailable(rt);
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(if unavail { alpha(RED, 0x1c) } else { alpha(rt.color(), 0x1c) })
                            .border_1()
                            .border_color(if unavail { alpha(RED, 0x55) } else { alpha(rt.color(), 0x44) })
                            .text_size(px(10.5))
                            .text_color(if unavail { rgb(RED) } else { rgb(MUTED) })
                            .child(dot(rt.color(), 5.5))
                            .child(rt.label())
                            .when(unavail, |d| d.child("미설치"))
                    });

                    let swap_chips = (!swaps.is_empty()).then(|| {
                        div().flex().flex_wrap().gap_1().pt_1().children(swaps.into_iter().enumerate().map(
                            |(si, (replacement, map))| {
                                let label = swap_chip_label(&missing, replacement);
                                let chip_id = SharedString::from(format!("{}-tpl-{i}-swap-{si}", opts.id_prefix));
                                div()
                                    .id(chip_id)
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_md()
                                    .bg(alpha(ACCENT, 0x1c))
                                    .border_1()
                                    .border_color(alpha(ACCENT, 0x66))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(ACCENT))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(alpha(ACCENT, 0x30)))
                                    .child(label)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.run_picker_template(mode, i, &map, cx);
                                    }))
                            },
                        ))
                    });

                    div()
                        .id(SharedString::from(format!("{}-tpl-{i}", opts.id_prefix)))
                        .w(px(220.))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .p_3()
                        .rounded_xl()
                        .bg(rgb(SURFACE))
                        .border_1()
                        .border_color(if missing.is_empty() { rgb(BORDER) } else { alpha(RED, 0x55) })
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(BORDER_STRONG)).bg(rgb(RAISED)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.run_picker_template(mode, i, &[], cx);
                        }))
                        .child(div().flex().items_center().justify_between().gap_1().child(
                            div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(t.name),
                        ))
                        .child(div().flex().flex_wrap().gap_1().children(runtime_badges))
                        .child(div().text_xs().line_height(relative(1.4)).text_color(rgb(MUTED)).child(t.summary))
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(CODE_BG))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .text_size(px(11.))
                                .line_height(relative(1.35))
                                .text_color(rgb(FAINT))
                                .child(format!("💬 {}", t.first_message)),
                        )
                        .children(swap_chips)
                        .into_any_element()
                })
                .collect();

        let runtime_section = opts.show_runtimes.then(|| {
            let mode = opts.mode;
            let cards = Runtime::ALL
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, rt)| !opts.only_installed || !is_unavailable(rt))
                .map(|(ri, rt)| {
                    let unavail = is_unavailable(rt);
                    div()
                        .id(SharedString::from(format!("{}-rt-{ri}", opts.id_prefix)))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(rgb(SURFACE))
                        .border_1()
                        .border_color(if unavail { alpha(RED, 0x55) } else { rgb(BORDER) })
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(BORDER_STRONG)).bg(rgb(RAISED)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| match mode {
                            PickerMode::EmptyCanvas => this.add_agent(rt, cx),
                            PickerMode::NewGraph => this.new_graph_from_starter(Starter::Agent(rt), cx),
                        }))
                        .child(dot(rt.color(), 8.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(format!("{} 에이전트", rt.label())),
                        )
                        .when(unavail, |d| {
                            d.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(alpha(RED, 0x20))
                                    .text_size(px(10.))
                                    .text_color(rgb(RED))
                                    .child("미설치"),
                            )
                        })
                });
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(MUTED))
                        .child("단일 에이전트로 시작"),
                )
                .child(div().flex().flex_wrap().gap_2().children(cards))
        });

        div()
            .max_w(px(720.))
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .rounded_xl()
            .bg(alpha(BG, 0xe8))
            .border_1()
            .border_color(rgb(BORDER))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child("어떻게 시작할까요?"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("템플릿을 고르거나 단일 에이전트를 추가해 바로 대화를 시작할 수 있어요."),
                    ),
            )
            .when(!template_cards.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(MUTED)).child("템플릿"))
                        .child(div().flex().flex_wrap().gap_2p5().children(template_cards)),
                )
            })
            .children(runtime_section)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_missing_runtimes_and_filters_only_installed() {
        let only_claude = |rt: Runtime| rt != Runtime::ClaudeCli;
        // Review team requires Claude + Codex -> Codex is missing.
        assert_eq!(missing_runtimes_for(&TEMPLATES[0], only_claude), vec![Runtime::CodexCli]);
        assert!(!template_visible(&TEMPLATES[0], true, only_claude));
        assert!(template_visible(&TEMPLATES[0], false, only_claude));

        let claude_and_codex = |rt: Runtime| rt == Runtime::Agy;
        assert!(missing_runtimes_for(&TEMPLATES[0], claude_and_codex).is_empty());
        assert!(template_visible(&TEMPLATES[0], true, claude_and_codex));
        // 3-runtime debate needs Agy -> filtered out when only_installed=true.
        assert_eq!(missing_runtimes_for(&TEMPLATES[2], claude_and_codex), vec![Runtime::Agy]);
        assert!(!template_visible(&TEMPLATES[2], true, claude_and_codex));
    }

    #[test]
    fn builds_swap_suggestions_and_labels_for_missing_runtimes() {
        let missing = vec![Runtime::CodexCli];
        let available = vec![Runtime::ClaudeCli, Runtime::Agy];
        let swaps = swap_suggestions(&missing, &available);
        assert_eq!(swaps.len(), 2);
        assert_eq!(swaps[0], (Runtime::ClaudeCli, vec![(Runtime::CodexCli, Runtime::ClaudeCli)]));
        assert_eq!(swaps[1], (Runtime::Agy, vec![(Runtime::CodexCli, Runtime::Agy)]));
        assert_eq!(swap_chip_label(&missing, Runtime::ClaudeCli), "Codex 대신 Claude로");

        let two_missing = vec![Runtime::CodexCli, Runtime::Agy];
        let multi = swap_suggestions(&two_missing, &[Runtime::ClaudeCli]);
        assert_eq!(
            multi,
            vec![(
                Runtime::ClaudeCli,
                vec![(Runtime::CodexCli, Runtime::ClaudeCli), (Runtime::Agy, Runtime::ClaudeCli)]
            )]
        );
        assert_eq!(swap_chip_label(&two_missing, Runtime::ClaudeCli), "미설치 대신 Claude로");
        assert!(swap_suggestions(&[], &available).is_empty());
        assert!(swap_suggestions(&missing, &[]).is_empty());
    }
}
