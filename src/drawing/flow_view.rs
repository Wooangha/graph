//! How a laid-out flowchart is shown in a panel (`docs/drawing-spec.md` 5): how large, how far it
//! scrolls sideways and how much of its height. Pure: numbers in, numbers out.

use super::flow::{Direction, Flow};
use super::flow_layout::Layout;

/// A flowchart is not made smaller than this: its texts are 12px.
pub const MIN_SCALE: f32 = 0.8;
/// The most of a folded flowchart's height that is seen.
pub const MAX_HEIGHT: f32 = 800.;

/// All in the panel's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// What the layout's numbers are multiplied with.
    pub scale: f32,
    /// Of the whole picture.
    pub height: f32,
    /// Between the panel's left side and the picture, to have it in the middle.
    pub left: f32,
    /// How far the picture scrolls to the right; 0 when all of it is there.
    pub max_offset: f32,
    /// Where it is scrolled to until the user moves it.
    pub first_offset: f32,
    /// It is too high to be shown whole at once: it gets the button that opens and folds it.
    pub folds: bool,
}

impl View {
    /// How much of the picture's height is there.
    pub fn shown_height(&self, open: bool) -> f32 {
        if self.folds && !open { MAX_HEIGHT } else { self.height }
    }
}

/// `layout` in a panel `available` wide. `button`: the height of the row with the button that opens
/// it. To leave out less than that would save no room.
pub fn view(layout: &Layout, available: f32, button: f32) -> View {
    let panel = if available.is_finite() { available.max(0.) } else { 0. };
    let share = panel / layout.width.max(1.);
    let scale = share.clamp(MIN_SCALE, 1.);
    // Shrunk to fit, it is as wide as the panel, whatever the rounding says.
    let max_offset = if share < MIN_SCALE { (layout.width * scale - panel).max(0.) } else { 0. };
    // What was written first is where to start reading. It can be anywhere in a wide layer.
    let first = layout.nodes.first().map_or(0., |node| (node.rect.x + node.rect.w / 2.) * scale);
    let height = layout.height * scale;
    View {
        scale,
        height,
        left: ((panel - layout.width * scale) / 2.).max(0.),
        max_offset,
        first_offset: (first - panel / 2.).clamp(0., max_offset),
        folds: height > MAX_HEIGHT + button,
    }
}

/// About how high `flow` will be, for its place until it is laid out: what the layout gives for
/// flowcharts as agents write them, where going right most nodes stand side by side.
pub fn estimated_height(flow: &Flow) -> f32 {
    let nodes = flow.nodes.len() as f32;
    let height = match flow.direction {
        Direction::Down => 120. + nodes * 45.,
        Direction::Right => 100. + nodes * 12.,
    };
    height.min(MAX_HEIGHT)
}

#[cfg(test)]
#[path = "flow_view_tests.rs"]
mod tests;
