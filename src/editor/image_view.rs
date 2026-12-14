//! A picture from a message, large: the wheel zooms, a drag moves it, Esc or a click beside it
//! closes it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels,
    Point, ScrollWheelEvent, Size, Window, div, img, point, prelude::*, px, rgb,
};

use super::GraphEditor;
use super::components::ghost;
use super::sharp_image::{self, Dims, sharp_fill, sharp_image};
use super::theme::{BG, BORDER, FS_BODY_SM, MUTED, PANEL, alpha};

/// Room kept free around a fitted picture, and for the bar under it.
const MARGIN: f32 = 32.;
const BAR_H: f32 = 48.;
/// A small picture opens enlarged up to this much.
const MAX_FIT: f32 = 2.;
const MAX_ZOOM: f32 = 8.;

pub(super) struct ImageView {
    path: PathBuf,
    natural: Dims,
    /// Screen pixels per picture pixel; `None` fits the window.
    zoom: Option<f32>,
    /// The picture's middle from the window's middle.
    offset: Point<Pixels>,
    drag: Option<Point<Pixels>>,
}

/// The zoom at which `natural` fits in `area` (logical pixels).
fn fit_zoom(natural: Dims, area: Size<Pixels>, scale: f32) -> f32 {
    let w = (f32::from(area.width) - MARGIN * 2.).max(1.) * scale / natural.0 as f32;
    let h = (f32::from(area.height) - MARGIN * 2. - BAR_H).max(1.) * scale / natural.1 as f32;
    w.min(h).min(MAX_FIT)
}

/// Where the middle goes when zooming by `by` so that the point at `at` (from the window's
/// middle) stays where it is.
fn zoomed_offset(offset: Point<Pixels>, at: Point<Pixels>, by: f32) -> Point<Pixels> {
    point(at.x + (offset.x - at.x) * by, at.y + (offset.y - at.y) * by)
}

/// Applies a zoom factor around `at`; `None` means fitted and centered.
fn zoomed_image(
    fit: f32,
    zoom: Option<f32>,
    offset: Point<Pixels>,
    at: Point<Pixels>,
    by: f32,
) -> (Option<f32>, Point<Pixels>) {
    let old = zoom.unwrap_or(fit);
    let new = (old * by).clamp(fit.min(1.), MAX_ZOOM);
    let offset = zoomed_offset(offset, at, new / old);
    if fit <= 1. && new <= fit { (None, Point::default()) } else { (Some(new), offset) }
}

fn is_gif(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"))
}

/// A picture in a message: click to see it large. `None` if it can't be read.
pub(super) fn message_image(
    id: String,
    path: &Path,
    max_h: f32,
    cx: &mut Context<GraphEditor>,
) -> Option<gpui::Stateful<gpui::Div>> {
    let natural = sharp_image::dims(path)?;
    let open = path.to_path_buf();
    let picture = if is_gif(path) {
        // gpui plays these.
        let (w, h) = sharp_image::fit(natural, f32::MAX, max_h, sharp_image::scale());
        img(open.clone()).w(px(w)).h(px(h)).max_w_full().object_fit(ObjectFit::Contain).rounded_lg().into_any_element()
    } else {
        sharp_image(path, max_h, 7.)?.into_any_element()
    };
    Some(
        div()
            .id(gpui::SharedString::from(id))
            .max_w_full()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(MUTED)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                // Keys go to the picture now, not to the message being written behind it.
                window.focus(&this.focus);
                this.open_image(&open, cx);
            }))
            .child(picture),
    )
}

/// Opens the file with the program this PC uses for pictures.
fn open_outside(path: &Path) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    // Explorer takes `/` for an option.
    let path = if cfg!(windows) { path.display().to_string().replace('/', "\\").into() } else { path.to_path_buf() };
    Command::new(program).arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ())
}

impl GraphEditor {
    pub(super) fn open_image(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(natural) = sharp_image::dims(path) else {
            self.notice_error("이미지를 열 수 없어요");
            return;
        };
        self.image_view =
            Some(ImageView { path: path.to_path_buf(), natural, zoom: None, offset: Point::default(), drag: None });
        cx.notify();
    }

    fn close_image(&mut self, cx: &mut Context<Self>) {
        self.image_view = None;
        cx.notify();
    }

    fn image_wheel(&mut self, e: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(view) = &mut self.image_view else { return };
        let (area, scale) = (window.viewport_size(), window.scale_factor());
        let fit = fit_zoom(view.natural, area, scale);
        let dy = f32::from(e.delta.pixel_delta(window.line_height()).y);
        let at = e.position - point(area.width / 2., area.height / 2.);
        (view.zoom, view.offset) = zoomed_image(fit, view.zoom, view.offset, at, (dy * 0.004).exp());
        cx.notify();
    }

    pub(super) fn render_image_view(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.image_view.as_ref()?;
        let (area, scale) = (window.viewport_size(), window.scale_factor());
        let zoom = view.zoom.unwrap_or_else(|| fit_zoom(view.natural, area, scale));
        let (w, h) = (view.natural.0 as f32 * zoom / scale, view.natural.1 as f32 * zoom / scale);
        // The bar takes its room at the bottom; a fitted picture sits above it.
        let lift = if view.zoom.is_none() { BAR_H / 2. } else { 0. };
        let left = (f32::from(area.width) - w) / 2. + f32::from(view.offset.x);
        let top = (f32::from(area.height) - h) / 2. - lift + f32::from(view.offset.y);
        let picture = if is_gif(&view.path) {
            img(view.path.clone()).size_full().object_fit(ObjectFit::Fill).into_any_element()
        } else {
            sharp_fill(&view.path)?.into_any_element()
        };
        let real_size = view.zoom.is_some_and(|z| (z - 1.).abs() < 0.001);
        let toggle = cx.listener(move |this, _: &ClickEvent, _, cx| {
            if let Some(view) = &mut this.image_view {
                (view.zoom, view.offset) = (if real_size { None } else { Some(1.) }, Point::default());
            }
            cx.notify();
        });
        let name = view.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let info = format!("{name} · {}×{} · {:.0}%", view.natural.0, view.natural.1, zoom * 100.);
        let bar = div().absolute().bottom(px(12.)).left_0().right_0().flex().justify_center().child(
            div()
                .id("image-view-bar")
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded_lg()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .text_size(px(FS_BODY_SM))
                .text_color(rgb(MUTED))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().mr_2().child(info))
                .child(
                    ghost("image-view-size").child(if real_size { "창에 맞춤" } else { "원본 크기" }).on_click(toggle),
                )
                .child(ghost("image-view-open").child("외부 앱으로 열기").on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        if let Some(Err(e)) = this.image_view.as_ref().map(|v| open_outside(&v.path)) {
                            this.notice_error(format!("이미지를 열지 못했어요: {e}"));
                        }
                        cx.notify();
                    },
                )))
                .child(
                    ghost("image-view-close")
                        .child("닫기")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_image(cx))),
                ),
        );
        Some(
            div()
                .id("image-view")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .overflow_hidden()
                .occlude()
                .bg(alpha(BG, 0xe6))
                .on_scroll_wheel(cx.listener(Self::image_wheel))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.close_image(cx);
                    }),
                )
                .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                    let Some(view) = &mut this.image_view else { return };
                    let Some(last) = view.drag else { return };
                    if e.pressed_button != Some(MouseButton::Left) {
                        view.drag = None;
                        return;
                    }
                    view.offset += e.position - last;
                    view.drag = Some(e.position);
                    cx.notify();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, _| {
                        if let Some(view) = &mut this.image_view {
                            view.drag = None;
                        }
                    }),
                )
                .child(
                    div()
                        .id("image-view-picture")
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(w))
                        .h(px(h))
                        .cursor_grab()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some(view) = &mut this.image_view {
                                    // Keep the size it has: a fitted picture would snap back.
                                    if view.zoom.is_none() {
                                        (view.zoom, view.offset) = (Some(zoom), point(px(0.), px(-lift)));
                                    }
                                    view.drag = Some(e.position);
                                }
                            }),
                        )
                        .child(picture),
                )
                .child(bar)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn a_picture_opens_whole_and_a_small_one_enlarged() {
        let area = size(px(1064.), px(912.)); // 1000 x 800 free
        assert_eq!(fit_zoom((2000, 800), area, 1.), 0.5);
        assert_eq!(fit_zoom((500, 1600), area, 1.), 0.5);
        assert_eq!(fit_zoom((40, 40), area, 1.), MAX_FIT);
        assert_eq!(fit_zoom((2000, 800), area, 2.), 1.0);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        let (offset, at) = (point(px(10.), px(-20.)), point(px(110.), px(80.)));
        // The pointer is 100 right of the middle; at twice the size that spot is 200 away.
        assert_eq!(zoomed_offset(offset, at, 2.), point(px(-90.), px(-120.)));
    }

    #[test]
    fn image_zoom_f1_small_pictures_stay_at_one_hundred_percent_until_zooming_in() {
        let at = point(px(120.), px(-60.));
        for fit in [2., 1.5] {
            let (mut zoom, mut offset) = zoomed_image(fit, None, Point::default(), at, 0.1);
            assert_eq!(zoom, Some(1.), "fit {fit} must stay at 100% instead of fitting again");
            assert_eq!(offset, zoomed_offset(Point::default(), at, 1. / fit));
            let minimum_offset = offset;
            for by in [0.5, 0.1, 0.001] {
                (zoom, offset) = zoomed_image(fit, zoom, offset, at, by);
                assert_eq!(zoom, Some(1.));
                assert_eq!(offset, minimum_offset);
            }
            let (zoom, offset) = zoomed_image(fit, zoom, offset, at, 1.25);
            assert_eq!(zoom, Some(1.25), "reversing direction must respond immediately");
            assert_eq!(offset, zoomed_offset(minimum_offset, at, 1.25));
        }
    }

    #[test]
    fn image_zoom_f2_large_picture_returns_to_fitted_and_centered_at_minimum() {
        let at = point(px(120.), px(-60.));
        let state = zoomed_image(0.4, Some(2.), point(px(35.), px(-45.)), at, 0.1);
        assert_eq!(state, (None, Point::default()));
        assert_eq!(zoomed_image(0.4, state.0, state.1, at, 0.5), state);
    }

    #[test]
    fn image_zoom_f3_exact_one_hundred_percent_fit_returns_to_fitted_and_centered() {
        let at = point(px(120.), px(-60.));
        let (zoom, offset) = zoomed_image(1., None, Point::default(), at, 1.5);
        assert_eq!(zoom, Some(1.5));
        assert_ne!(offset, Point::default());
        assert_eq!(zoomed_image(1., zoom, offset, at, 0.5), (None, Point::default()));
    }
}
