//! Drawings agents write in the chat as code blocks (`docs/drawing-spec.md`): reading and checking
//! them. Kept out of the editor, as the backend reads them too.

pub mod chart;
pub mod fence;
pub mod flow;
pub mod flow_layout;
