//! Drawings agents write in the chat as code blocks (`docs/drawing-spec.md`): reading and checking
//! them. Kept out of the editor, as the backend reads them too.

pub mod chart;
// Only a screen has somewhere to lay a drawing out.
#[cfg(any(feature = "gui", test))]
pub mod chart_layout;
pub mod fence;
pub mod figure;
pub mod flow;
#[cfg(any(feature = "gui", test))]
pub mod flow_layout;
#[cfg(any(feature = "gui", test))]
pub mod flow_view;
pub mod guide;
