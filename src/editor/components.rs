//! Reusable low-level UI building blocks (buttons, pills, switches, cards, ports).

use gpui::{
    AnyView, App, CursorStyle, ElementId, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, relative,
    rgb,
};

use crate::runtime::Status;

use super::theme::{
    ACCENT, AMBER, BG, BORDER, BORDER_STRONG, FAINT, FS_BODY_SM, FS_META, GREEN, MUTED, PANEL, RAISED, RED, SURFACE,
    TEXT, alpha, status_color,
};

pub fn dot(color: u32, size: f32) -> gpui::Div {
    div().flex_none().size(px(size)).rounded_full().bg(rgb(color))
}

/// A shape per status, so the color is never the only difference.
pub fn status_icon(s: Status) -> &'static str {
    match s {
        Status::Idle => "○",
        Status::Running => "▶",
        Status::Waiting => "…",
        Status::Error => "✕",
        Status::Archived => "■",
    }
}

pub fn status_label(s: Status) -> &'static str {
    match s {
        Status::Idle => "대기",
        Status::Running => "실행 중",
        Status::Waiting => "응답 대기",
        Status::Error => "오류",
        Status::Archived => "보관",
    }
}

pub fn status_pill(s: Status) -> impl IntoElement {
    status_pill_at(s, 1.0)
}

/// `status_pill` on a canvas card at `zoom`.
pub fn status_pill_at(s: Status, zoom: f32) -> impl IntoElement {
    let c = status_color(s);
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4. * zoom))
        .px(px(8. * zoom))
        .py(px(2. * zoom))
        .rounded_full()
        .bg(alpha(c, if s == Status::Idle { 0x20 } else { 0x24 }))
        .border_1()
        .border_color(alpha(c, if s == Status::Idle { 0x38 } else { 0x55 }))
        .text_size(px(FS_META * zoom))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if s == Status::Idle { rgb(MUTED) } else { rgb(c) })
        .child(status_icon(s))
        .child(status_label(s))
}

pub fn section_label(s: impl Into<SharedString>) -> impl IntoElement {
    div().px_2().text_size(px(FS_META)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(MUTED)).child(s.into())
}

/// Secondary text: timestamps, counts, hints.
pub fn meta_text(s: impl Into<SharedString>) -> gpui::Div {
    div().text_size(px(FS_META)).text_color(rgb(FAINT)).child(s.into())
}

/// One line that ends in "…" when it does not fit. gpui's own `text_ellipsis` under
/// `whitespace_nowrap` keeps the first, unconstrained measurement, so it just cuts the text off;
/// clamping wrapped text to one line measures again at the real width.
pub trait OneLine: Styled + Sized {
    fn one_line(self) -> Self {
        let mut el = self.whitespace_normal().text_ellipsis().line_clamp(1);
        el.style().overflow.x = Some(gpui::Overflow::Hidden);
        el.style().overflow.y = Some(gpui::Overflow::Hidden);
        el
    }
}

impl<E: Styled> OneLine for E {}

/// A plain text tooltip: `.tooltip(tip("…"))` on any element with an id.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |_, cx| cx.new(|_| TextTooltip(text.clone())).into()
}

struct TextTooltip(SharedString);

impl Render for TextTooltip {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(320.))
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER_STRONG))
            .text_size(px(FS_BODY_SM))
            .line_height(relative(1.4))
            .text_color(rgb(TEXT))
            .child(self.0.clone())
    }
}

/// Row actions shown only while the row (an element with `.group(group)`) is hovered, or always
/// when `show` (e.g. the row is selected). Keyboard users can't see these, so every action must
/// also be reachable from a menu or a shortcut.
pub fn row_actions(group: impl Into<SharedString>, show: bool) -> gpui::Div {
    let group: SharedString = group.into();
    div().flex_none().flex().items_center().gap_0p5().when(!show, |d| d.invisible().group_hover(group, |s| s.visible()))
}

pub fn card() -> gpui::Div {
    div().flex().flex_col().p_4().rounded_xl().bg(rgb(SURFACE)).border_1().border_color(rgb(BORDER))
}

pub fn setting(label: &'static str, content: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(label))
        .child(content)
}

/// Quiet button: transparent until hovered.
pub fn ghost(id: impl Into<ElementId>) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1()
        .rounded_lg()
        .text_sm()
        .text_color(rgb(MUTED))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
}

pub fn icon_button(id: &'static str, icon: &'static str, label: &'static str) -> Stateful<gpui::Div> {
    ghost(id)
        .flex_none()
        .px_2()
        .text_xs()
        .child(div().text_color(rgb(MUTED)).child(icon))
        .when(!label.is_empty(), |d| d.child(label))
}

/// Compact copy button shown on message headers and code blocks.
pub fn copy_button(id: impl Into<ElementId>, copied: bool) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex_none()
        .px_2()
        .py_0p5()
        .rounded_md()
        .text_size(px(FS_META))
        .border_1()
        .cursor_pointer()
        .when(copied, |d| {
            d.bg(alpha(GREEN, 0x20)).border_color(alpha(GREEN, 0x66)).text_color(rgb(GREEN)).child("복사됨 ✓")
        })
        .when(!copied, |d| {
            d.bg(alpha(RAISED, 0x88))
                .border_color(rgb(BORDER))
                .text_color(rgb(MUTED))
                .hover(|s| s.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)).text_color(rgb(TEXT)))
                .child("복사")
        })
}

pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_2p5()
        .py_1()
        .rounded_full()
        .text_size(px(FS_BODY_SM))
        .border_1()
        .cursor_pointer()
        // Neutral when on: the accent is kept for the primary action, selection and running.
        .when(on, |d| {
            d.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)).font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT))
        })
        .when(!on, |d| {
            d.border_color(rgb(BORDER))
                .text_color(rgb(MUTED))
                .hover(|s| s.bg(rgb(RAISED)).border_color(rgb(BORDER_STRONG)).text_color(rgb(TEXT)))
        })
        .child(label.into())
}

pub fn tab_button(id: &'static str, label: impl Into<SharedString>, on: bool) -> Stateful<gpui::Div> {
    let label: SharedString = label.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1p5()
        .whitespace_nowrap()
        .pb_2()
        .text_sm()
        .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .border_b_2()
        .cursor_pointer()
        .when(on, |d| d.border_color(rgb(ACCENT)).text_color(rgb(TEXT)))
        .when(!on, |d| {
            d.border_color(gpui::transparent_black()).text_color(rgb(FAINT)).hover(|s| s.text_color(rgb(MUTED)))
        })
        .child(label)
}

pub fn switch(on: bool) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .p(px(2.))
        .rounded_full()
        .flex()
        .when(on, |d| d.bg(rgb(ACCENT)).justify_end())
        .when(!on, |d| d.bg(rgb(BORDER_STRONG)).justify_start())
        .child(div().size(px(16.)).rounded_full().bg(rgb(0xffffff)))
}

/// A settings row with a title, an explanation and a switch; the caller adds `on_click`.
pub fn toggle_row(id: &'static str, title: &'static str, desc: String, on: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_3()
        .px_3()
        .py_2p5()
        .rounded_lg()
        .bg(rgb(BG))
        .border_1()
        .border_color(rgb(BORDER))
        .cursor_pointer()
        .hover(|s| s.border_color(rgb(BORDER_STRONG)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(title))
                .child(div().text_xs().text_color(rgb(MUTED)).child(desc)),
        )
        .child(switch(on))
}

/// One-line settings switch. The explanation is a tooltip; `warn` is shown under the title
/// only while on, for the one thing worth reading every time (what an enabled permission allows).
pub fn toggle_line(
    id: &'static str,
    title: &'static str,
    explain: impl Into<SharedString>,
    warn: Option<&'static str>,
    on: bool,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_0p5()
        .px_3()
        .py_1p5()
        .rounded_lg()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISED)))
        .tooltip(tip(explain))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_1().min_w_0().text_size(px(FS_BODY_SM)).text_color(rgb(TEXT)).child(title))
                .child(switch(on)),
        )
        .when_some(warn.filter(|_| on), |d, w| d.child(meta_text(w).text_color(rgb(AMBER))))
}

/// Bar color for a used fraction: green, amber from 80%, red when exhausted.
pub fn meter_color(frac: f64) -> u32 {
    if frac >= 1.0 {
        RED
    } else if frac >= 0.8 {
        AMBER
    } else {
        GREEN
    }
}

/// Thin progress bar filled to `frac` (0..=1).
pub fn meter(frac: f64) -> impl IntoElement {
    let frac = if frac.is_finite() { frac.clamp(0., 1.) } else { 0. };
    div()
        .w_full()
        .h(px(6.))
        .rounded_full()
        .bg(rgb(RAISED))
        .child(div().h_full().w(relative(frac as f32)).rounded_full().bg(rgb(meter_color(frac))))
}

/// "12 / 200 · 남은 188" for a count against its cap.
pub fn limit_text(used: u64, max: u64) -> String {
    format!("{used} / {max} · 남은 {}", max.saturating_sub(used))
}

/// A labelled meter: `label` on the left, `detail` on the right, the bar below.
pub fn meter_row(label: impl Into<SharedString>, detail: impl Into<SharedString>, frac: f64) -> gpui::Div {
    let warn = frac >= 0.8;
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_baseline()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(TEXT))
                        .child(label.into()),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(if warn { rgb(meter_color(frac)) } else { rgb(MUTED) })
                        .child(detail.into()),
                ),
        )
        .child(meter(frac))
}

/// `meter_row` for a count against its cap.
pub fn limit_meter(label: impl Into<SharedString>, used: u64, max: u64) -> gpui::Div {
    let frac = if max == 0 { 1.0 } else { used as f64 / max as f64 };
    meter_row(label, limit_text(used, max), frac)
}

/// A connection port of `size` pixels centered on (x, y).
pub fn port_dot(id: impl Into<ElementId>, x: gpui::Pixels, y: gpui::Pixels, size: f32) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .absolute()
        .left(x - px(size / 2. + 1.))
        .top(y - px(size / 2. + 1.))
        .size(px(size))
        .rounded_full()
        .bg(rgb(SURFACE))
        .border_2()
        .border_color(rgb(BORDER_STRONG))
        .cursor(CursorStyle::Crosshair)
        .hover(|s| s.bg(rgb(ACCENT)).border_color(rgb(ACCENT)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_status_has_its_own_icon() {
        use crate::runtime::Status::*;
        let icons: std::collections::HashSet<_> =
            [Idle, Running, Waiting, Error, Archived].map(super::status_icon).into();
        assert_eq!(icons.len(), 5);
    }

    use super::{AMBER, GREEN, RED, limit_text, meter_color};

    #[test]
    fn limit_text_and_colors() {
        assert_eq!(limit_text(12, 200), "12 / 200 · 남은 188");
        assert_eq!(limit_text(250, 200), "250 / 200 · 남은 0");
        assert_eq!(meter_color(0.5), GREEN);
        assert_eq!(meter_color(0.8), AMBER);
        assert_eq!(meter_color(1.0), RED);
    }
}
