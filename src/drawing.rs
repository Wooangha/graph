//! Drawings agents write in the chat as code blocks (`docs/drawing-spec.md`): reading and checking
//! them. Kept out of the editor, as the backend reads them too.

pub mod chart;
// Only a screen has somewhere to lay a chart out.
#[cfg(any(feature = "gui", test))]
pub mod chart_layout;
pub mod fence;
pub mod figure;
pub mod flow;
pub mod flow_layout;
pub mod guide;
