//! The toolbar is also the window's title bar: the system draws none above it. Windows keeps its own
//! behaviour through hit areas (moving, double click, snap layouts); macOS draws its three buttons
//! over the left end.

use gpui::{AnyElement, Window, WindowControlArea, deferred, div, prelude::*, px, rgb};

use super::theme::{FAINT, MUTED, RAISED, TEXT};

/// Height of the toolbar.
pub(super) const BAR_H: f32 = 40.;
const BUTTON_W: f32 = 46.;
/// Above dialogs and menus: the window can always be minimized and closed.
const ON_TOP: usize = 100;

/// What the window should be opened with.
pub fn options() -> gpui::TitlebarOptions {
    gpui::TitlebarOptions {
        title: Some("AI Graph".into()),
        appears_transparent: cfg!(any(windows, target_os = "macos")),
        traffic_light_position: Some(gpui::point(px(13.), px((BAR_H - 14.) / 2.))),
    }
}

/// Room the system's buttons need at the left and the right end of the toolbar.
pub(super) fn insets(window: &Window) -> (f32, f32) {
    if cfg!(windows) {
        (0., 3. * BUTTON_W)
    } else if cfg!(target_os = "macos") && !window.is_fullscreen() {
        (72., 0.)
    } else {
        (0., 0.)
    }
}

/// An empty part of the toolbar, to move the window by. Its top edge stays free for resizing.
pub(super) fn drag_area(window: &Window) -> impl IntoElement {
    let edge = if window.is_maximized() { 0. } else { 5. };
    div().flex_1().min_w_0().h_full().pt(px(edge)).child(
        div().id("title-drag").size_full().window_control_area(WindowControlArea::Drag).when(
            cfg!(target_os = "macos"),
            |d| {
                d.on_click(|e, window, _| {
                    if e.click_count() == 2 {
                        window.titlebar_double_click();
                    }
                })
            },
        ),
    )
}

/// Minimize, maximize and close, as Windows draws them. The system handles the clicks.
pub(super) fn window_buttons(window: &Window) -> Option<AnyElement> {
    if !cfg!(windows) || window.is_fullscreen() {
        return None;
    }
    let color = if window.is_window_active() { MUTED } else { FAINT };
    let button = |id: &'static str, icon: &'static str, area: WindowControlArea| {
        let close = area == WindowControlArea::Close;
        div()
            .id(id)
            .w(px(BUTTON_W))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            // Part of Windows 10 and 11.
            .font_family("Segoe MDL2 Assets")
            .text_size(px(10.))
            .text_color(rgb(color))
            .occlude()
            .window_control_area(area)
            .hover(move |s| s.bg(rgb(if close { 0xc42b1c } else { RAISED })).text_color(rgb(TEXT)))
            .child(icon)
    };
    let (max, restore) = ("\u{e922}", "\u{e923}");
    let bar = div()
        .absolute()
        .top_0()
        .right_0()
        .h(px(BAR_H - 1.))
        .flex()
        .child(button("win-min", "\u{e921}", WindowControlArea::Min))
        .child(button("win-max", if window.is_maximized() { restore } else { max }, WindowControlArea::Max))
        .child(button("win-close", "\u{e8bb}", WindowControlArea::Close));
    Some(deferred(bar).with_priority(ON_TOP).into_any_element())
}
