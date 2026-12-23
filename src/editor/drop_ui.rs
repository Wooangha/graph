//! Dropping files onto an agent's side panel attaches them (attachments spec 5, stage 2).

use gpui::{
    AnyElement, Context, ExternalPaths, Focusable, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled,
    Window, div, px, rgb,
};

use super::GraphEditor;
use super::theme::{ACCENT, BORDER_STRONG, FS_BODY, MUTED, SURFACE, TEXT, alpha};

/// What a drop on a panel does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DropZone {
    /// The files become the composer's chips.
    Attach,
    /// Nothing: the agent can't be sent to (archived, or its backend is not connected).
    Refuse,
}

impl DropZone {
    pub(super) fn of(archived: bool, connected: bool) -> Self {
        if archived || !connected { DropZone::Refuse } else { DropZone::Attach }
    }

    /// The words in the middle of the cover.
    pub(super) fn words(self) -> &'static str {
        match self {
            DropZone::Attach => "여기에 놓으면 첨부해요",
            DropZone::Refuse => "여기에는 놓을 수 없어요",
        }
    }

    /// The cover's dashed border.
    pub(super) fn border(self) -> u32 {
        match self {
            DropZone::Attach => ACCENT,
            DropZone::Refuse => BORDER_STRONG,
        }
    }
}

impl GraphEditor {
    /// `body` (an agent's log and composer; for a group, its leader's) as a place to drop files.
    /// While files are dragged over it a cover says what a drop does; it goes when the drag leaves.
    pub(super) fn with_drop_zone(&self, agent: u64, body: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let archived = self.graph.node(agent).is_none_or(|n| n.archived);
        let connected = self.runtime.binding().is_none_or(|b| b.is_connected());
        let zone = DropZone::of(archived, connected);
        let cover = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded_lg()
            .border_2()
            .border_dashed()
            .border_color(rgb(zone.border()))
            .bg(alpha(SURFACE, 0xe0))
            .text_size(px(FS_BODY))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if zone == DropZone::Attach { TEXT } else { MUTED }))
            .child(zone.words())
            .opacity(0.)
            // GPUI 0.3 needs drag_over to create the cover's hitbox; group_drag_over alone does not.
            .drag_over::<ExternalPaths>(|s, _, _, _| s.opacity(1.));
        div()
            .id("attach-drop")
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(body)
            .child(cover)
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window: &mut Window, cx| {
                if zone == DropZone::Refuse {
                    return;
                }
                this.add_attachments(paths.paths().to_vec());
                window.focus(&this.chat.focus_handle(cx), cx);
                cx.notify();
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D3: an archived agent, or one whose backend is gone, takes no drop and says so.
    #[test]
    fn only_an_agent_one_can_send_to_takes_a_drop() {
        assert_eq!(DropZone::of(false, true), DropZone::Attach);
        assert_eq!(DropZone::of(true, true), DropZone::Refuse);
        assert_eq!(DropZone::of(false, false), DropZone::Refuse);
        assert_eq!(DropZone::Attach.words(), "여기에 놓으면 첨부해요");
        assert_eq!(DropZone::Refuse.words(), "여기에는 놓을 수 없어요");
        assert_eq!((DropZone::Attach.border(), DropZone::Refuse.border()), (ACCENT, BORDER_STRONG));
    }
}
