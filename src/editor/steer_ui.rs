//! `지금 전하기` on the screen (docs/steer-spec.md 2, 4): the composer's button, its key, the
//! line that says whose request it joins, and the same action on a waiting message.
//!
//! Which key passes on and which queues is decided in one place, [`chat_send`] (spec 0: the user
//! may still turn the two around, [`ENTER_STEERS`]).

use std::time::{Duration, Instant};

use gpui::{AnyElement, ClickEvent, Context, div, prelude::*, px, rgb};

use crate::runtime::{MessageIntent, Party, ReqId, Status, SteerOutcome, SteerRefusal, steer_allowed};

use super::GraphEditor;
use super::components::{ghost, tip};
use super::theme::{FAINT, FS_BODY_SM, FS_META, MUTED};

/// Whether plain Enter passes the text on and the other key queues it (Codex CLI's way) instead
/// of the reverse (steer spec 0, "사용자가 정할 것": ① is `false`).
const ENTER_STEERS: bool = false;

/// The keys of the composer that send. The `↑` button is `Enter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatKey {
    Enter,
    /// `secondary-enter`: Ctrl+Enter, on macOS ⌘+Enter.
    Secondary,
}

/// What sending the composer's text does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatSend {
    /// An ordinary message: it starts now, or waits in the queue.
    Message,
    /// `지금 전하기`: it joins the request the agent works on.
    Steer,
}

/// What `key` does while the button is `button`. Where `지금 전하기` can't be, both keys send an
/// ordinary message.
pub(super) fn chat_send(key: ChatKey, button: SteerButton) -> ChatSend {
    let steers = (key == ChatKey::Enter) == ENTER_STEERS;
    if steers && button == SteerButton::Ready { ChatSend::Steer } else { ChatSend::Message }
}

/// The key `지금 전하기` is on, as its tooltip names it.
fn key_name() -> &'static str {
    match (ENTER_STEERS, cfg!(target_os = "macos")) {
        (true, _) => "Enter",
        (false, true) => "⌘+Enter",
        (false, false) => "Ctrl+Enter",
    }
}

/// `지금 전하기` in the composer (spec 3, the table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SteerButton {
    Hidden,
    /// Shown but not pressable: another CLI stands in.
    Dim,
    Ready,
}

/// What only the screen knows (spec 2, 4 to 6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Composer {
    /// The backend has `steer` among its features.
    pub supported: bool,
    /// What is written answers the agent's questions (ask-user spec 4.6).
    pub answering: bool,
    /// A sent message is being rewritten.
    pub rewriting: bool,
}

pub(super) fn steer_button(allowed: Result<(), SteerRefusal>, c: Composer) -> SteerButton {
    if !c.supported || c.answering || c.rewriting {
        return SteerButton::Hidden;
    }
    match allowed {
        Ok(()) => SteerButton::Ready,
        Err(SteerRefusal::StandingIn) => SteerButton::Dim,
        Err(_) => SteerButton::Hidden,
    }
}

/// Under this panel width the button says only `전하기` (spec 4, 380px).
const SHORT_LABEL_W: f32 = 420.;

fn button_label(panel_w: f32) -> &'static str {
    if panel_w < SHORT_LABEL_W { "전하기" } else { "지금 전하기" }
}

fn button_tip(button: SteerButton) -> String {
    match button {
        SteerButton::Dim => SteerRefusal::StandingIn.text().to_string(),
        _ => format!("지금 하던 단계를 멈추고, 한 일은 둔 채 이 말로 이어서 해요 ({})", key_name()),
    }
}

/// `요청 #12를`, `요청 #3을`: the particle after a request's number as it is read aloud.
fn request_object(req: ReqId) -> String {
    format!("요청 #{req}{}", if matches!(req % 10, 2 | 4 | 5 | 9) { "를" } else { "을" })
}

/// The line above the text while the agent works on another agent's request.
fn joins_line(from: &str, req: ReqId) -> String {
    format!("{from}의 {} 하는 중이에요. 지금 전하면 이 일에 반영되고 답은 {from}에게 가요", request_object(req))
}

/// What the composer says once the words went.
pub(super) fn sent_line(outcome: SteerOutcome) -> String {
    match outcome {
        SteerOutcome::Joined(_) => "하던 단계를 멈추고 전했어요".into(),
        SteerOutcome::Queued(m) => format!("작업이 막 끝나서 새 요청 #{m}으로 보냈어요"),
    }
}

/// How long [`sent_line`] stays.
pub(super) const SENT_LINE_FOR: Duration = Duration::from_secs(3);

/// `지금 전하기` as the composer shows it now.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SteerView {
    pub button: SteerButton,
    /// The request the agent works on: sent along, so the words never join another one.
    pub working_on: Option<ReqId>,
    /// Who sent it, when that is another agent.
    pub from: Option<String>,
}

impl GraphEditor {
    /// `지금 전하기` for `node`: the composer's, or with `request` that waiting message's.
    pub(super) fn steer_view(&self, node: u64, request: Option<ReqId>) -> SteerView {
        let composer = Composer {
            supported: self.backend().is_some_and(crate::client::Backend::can_steer),
            answering: matches!(self.chat_intent_for(node), MessageIntent::AnswerTo(_)),
            rewriting: self.rewrite.is_some(),
        };
        let s = self.runtime.lock();
        let Some(st) = s.nodes.get(&node) else {
            return SteerView { button: SteerButton::Hidden, working_on: None, from: None };
        };
        let working_on = st.active.filter(|_| st.status == Status::Running);
        let from = working_on.and_then(|n| s.requests.get(&n)).and_then(|r| match r.from {
            Party::User => None,
            Party::Node(id) => Some(s.graph.node(id).map_or_else(|| format!("#{id}"), |n| n.name.clone())),
        });
        SteerView { button: steer_button(steer_allowed(node, st, &s.requests, request), composer), working_on, from }
    }

    /// Enter, Ctrl+Enter or `↑` in the composer.
    pub(super) fn chat_key(&mut self, key: ChatKey, cx: &mut Context<Self>) {
        let node = self.selected.map(|sel| self.graph.recipient(sel).unwrap_or(sel));
        let Some(view) = node.map(|id| self.steer_view(id, None)) else { return };
        self.send_chat_as(chat_send(key, view.button), view.working_on, cx);
    }

    /// The button left of `↑`. `empty`: there is nothing to pass on.
    pub(super) fn render_steer_button(
        &self,
        view: &SteerView,
        empty: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if view.button == SteerButton::Hidden {
            return None;
        }
        let on = view.button == SteerButton::Ready && !empty && !self.sending_chat && self.can_edit();
        let el = ghost("steer-now")
            .flex_none()
            .whitespace_nowrap()
            .px_2()
            .text_size(px(FS_BODY_SM))
            .child(button_label(self.sidebar_width))
            .tooltip(tip(button_tip(view.button)));
        // The request shown with the button: one that ended meanwhile makes it a new request.
        let working_on = view.working_on;
        Some(if on {
            el.text_color(rgb(MUTED))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.send_chat_as(ChatSend::Steer, working_on, cx);
                }))
                .into_any_element()
        } else {
            el.text_color(rgb(FAINT)).opacity(0.5).cursor_default().into_any_element()
        })
    }

    /// Whose request the words join, when it isn't the user's own.
    pub(super) fn render_joins_line(&self, view: &SteerView) -> Option<AnyElement> {
        let (SteerButton::Ready, Some(from), Some(req)) = (view.button, &view.from, view.working_on) else {
            return None;
        };
        Some(
            div()
                .w_full()
                .text_size(px(FS_META))
                .text_color(rgb(FAINT))
                .line_clamp(2)
                .child(joins_line(from, req))
                .into_any_element(),
        )
    }

    /// `지금 전하기` on the user's waiting message `rid`: it leaves the queue and joins the request
    /// the agent works on.
    pub(super) fn steer_waiting(&mut self, node: u64, rid: ReqId, cx: &mut Context<Self>) {
        if self.act.steering_wait.is_some() || !self.guard_edit(cx) {
            return;
        }
        let view = self.steer_view(node, Some(rid));
        if view.button != SteerButton::Ready {
            self.notice(format!("요청 #{rid}은(는) 지금 전할 수 없어요"));
            return;
        }
        self.act.steering_wait = Some(rid);
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move { runtime.steer(node, String::new(), Some(rid), view.working_on) })
                .await;
            this.update(cx, |this, cx| {
                this.act.steering_wait = None;
                match got {
                    // It shows where it joined the log.
                    Ok(SteerOutcome::Joined(_)) => {}
                    Ok(SteerOutcome::Queued(m)) => {
                        this.notice(format!("작업이 막 끝나서 요청 #{m}은(는) 대기열 순서대로 시작해요"));
                    }
                    Err(e) => this.notice_error(format!("전하지 못했어요: {}", super::api_message(&e))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Draws again when the composer's line of a sent text is over.
    pub(super) fn clear_sent_line_later(&self, until: Instant, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(until.saturating_duration_since(Instant::now())).await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Composer = Composer { supported: true, answering: false, rewriting: false };

    #[test]
    fn the_button_follows_the_table() {
        use SteerButton::*;
        assert_eq!(steer_button(Ok(()), PLAIN), Ready);
        for (refusal, button) in [
            (SteerRefusal::NotWorking, Hidden),
            (SteerRefusal::Stopping, Hidden),
            (SteerRefusal::StandingIn, Dim),
            (SteerRefusal::NotWaiting, Hidden),
            (SteerRefusal::Started, Hidden),
        ] {
            assert_eq!(steer_button(Err(refusal), PLAIN), button, "{refusal:?}");
        }
        // The composer's own reasons hide it, whatever the backend would say.
        for composer in [
            Composer { answering: true, ..PLAIN },
            Composer { rewriting: true, ..PLAIN },
            Composer { supported: false, ..PLAIN },
        ] {
            for allowed in [Ok(()), Err(SteerRefusal::StandingIn)] {
                assert_eq!(steer_button(allowed, composer), Hidden, "{composer:?} {allowed:?}");
            }
        }
    }

    #[test]
    fn enter_queues_and_the_other_key_passes_on_only_where_the_button_is() {
        use SteerButton::*;
        for button in [Hidden, Dim, Ready] {
            assert_eq!(chat_send(ChatKey::Enter, button), ChatSend::Message, "{button:?}");
        }
        assert_eq!(chat_send(ChatKey::Secondary, Ready), ChatSend::Steer);
        for button in [Hidden, Dim] {
            assert_eq!(chat_send(ChatKey::Secondary, button), ChatSend::Message, "{button:?}: the same as Enter");
        }
        // An older backend: no button, so the key sends as Enter does.
        let old = steer_button(Ok(()), Composer { supported: false, ..PLAIN });
        assert_eq!(chat_send(ChatKey::Secondary, old), chat_send(ChatKey::Enter, old));
    }

    #[test]
    fn the_words_around_it() {
        assert_eq!(
            joins_line("dev-lead", 12),
            "dev-lead의 요청 #12를 하는 중이에요. 지금 전하면 이 일에 반영되고 답은 dev-lead에게 가요"
        );
        assert_eq!([request_object(3), request_object(20)], ["요청 #3을", "요청 #20을"]);
        assert_eq!(sent_line(SteerOutcome::Joined(12)), "하던 단계를 멈추고 전했어요");
        assert_eq!(sent_line(SteerOutcome::Queued(13)), "작업이 막 끝나서 새 요청 #13으로 보냈어요");
        assert_eq!([button_label(380.), button_label(520.)], ["전하기", "지금 전하기"]);
        assert_eq!(button_tip(SteerButton::Dim), "대신 실행 중이라 지금 전할 수 없어요");
        assert!(button_tip(SteerButton::Ready).ends_with(if cfg!(target_os = "macos") {
            "(⌘+Enter)"
        } else {
            "(Ctrl+Enter)"
        }));
    }
}
