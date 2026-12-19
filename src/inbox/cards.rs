//! What the inbox's question cards and the chat's answer strip decide (docs/ask-user-spec.md
//! 4.2, 4.3, 4.6, 4.8, 4.9): pure, so the screen only draws what these say.

use super::view::ViewQuestion;
use super::{InboxQuestion, display_name, plain_text, shorten};
use crate::runtime::{AskOutcome, MessageIntent, UserAnswer};

/// One question, by where it is: drafts and what became of a sent answer go by it (4.3).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QuestionKey {
    pub machine: String,
    pub graph: String,
    pub id: u64,
}

impl QuestionKey {
    pub fn new(machine: &str, graph: &str, id: u64) -> Self {
        Self { machine: machine.to_string(), graph: graph.to_string(), id }
    }
}

/// Which questions share a card: those of one request; a separate question has its own (4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// The request the agent was handling when it asked.
    Request(u64),
    /// A question asked outside any request: the question's own id.
    Separate(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CardKey {
    pub machine: String,
    pub graph: String,
    pub group: Group,
}

impl CardKey {
    pub fn of(machine: &str, q: &InboxQuestion) -> Self {
        let group = q.parent.map_or(Group::Separate(q.id), Group::Request);
        Self { machine: machine.to_string(), graph: q.graph.clone(), group }
    }
}

/// A card: the questions of one request, in the order they were asked.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub key: CardKey,
    pub questions: Vec<ViewQuestion>,
}

impl Card {
    pub fn first(&self) -> &ViewQuestion {
        &self.questions[0]
    }

    pub fn question_keys(&self) -> Vec<QuestionKey> {
        self.questions.iter().map(|q| QuestionKey::new(&q.machine, &q.question.graph, q.question.id)).collect()
    }
}

/// The cards of `questions`, in the order of each card's first question there.
pub fn cards(questions: &[ViewQuestion]) -> Vec<Card> {
    let mut out: Vec<Card> = Vec::new();
    for q in questions {
        let key = CardKey::of(&q.machine, &q.question);
        match out.iter_mut().find(|c| c.key == key) {
            Some(card) => card.questions.push(q.clone()),
            None => out.push(Card { key, questions: vec![q.clone()] }),
        }
    }
    for card in &mut out {
        card.questions.sort_by_key(|q| q.question.id);
    }
    out
}

/// What the user picked on a question.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    #[default]
    None,
    /// One of the agent's options, by its label.
    Option(String),
    /// `알아서 해 주세요`.
    Delegate,
}

/// What is chosen and written on one question; the text itself lives in its input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub choice: Choice,
    pub text: String,
}

impl Draft {
    /// The answer to send; `None` while nothing is chosen or written (`보내기` is off, 4.2).
    pub fn answer(&self) -> Option<UserAnswer> {
        let text = Some(self.text.trim().to_string()).filter(|t| !t.is_empty());
        match &self.choice {
            Choice::Delegate => Some(UserAnswer { delegate: true, ..Default::default() }),
            Choice::Option(label) => Some(UserAnswer { choice: Some(label.clone()), text, delegate: false }),
            Choice::None => text.map(|t| UserAnswer { text: Some(t), ..Default::default() }),
        }
    }

    /// The user wrote something: a card that closes keeps it (4.3).
    pub fn written(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

/// An answer as one short line: `장바구니`, `장바구니 · 첫 줄에 오류를…`, `알아서 해 주세요`.
pub fn answer_label(answer: &UserAnswer) -> String {
    if answer.delegate {
        return "알아서 해 주세요".into();
    }
    let parts: Vec<String> = [answer.choice.as_deref(), answer.text.as_deref()]
        .into_iter()
        .flatten()
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect();
    shorten(&plain_text(&parts.join(" · ")), 60)
}

/// What `[바꾸기]` asks for (4.5), whole: the option chosen and the words written, as the user
/// gave them. Not [`answer_label`], which is the short line a screen shows.
pub fn change_value(answer: &UserAnswer) -> String {
    [answer.choice.as_deref(), answer.text.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The answer an outcome holds, as `내 답:` shows it (4.6); `None` for one closed without an answer.
pub fn outcome_answer(outcome: Option<&AskOutcome>) -> Option<String> {
    match outcome? {
        AskOutcome::Answered { choice, text, .. } => {
            Some(answer_label(&UserAnswer { choice: choice.clone(), text: text.clone(), delegate: false }))
        }
        AskOutcome::Delegated => Some("알아서 해 주세요".into()),
        _ => None,
    }
}

/// What became of a question on screen (4.3). An open one is `Open`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Open,
    /// `보내는 중…`: the fields are locked.
    Sending,
    /// Folded to one line, kept in place until the panel closes.
    Sent { answer: String, paused: bool },
    /// The text stays: `보내지 못했어요. 다시 보내 주세요: {why}`.
    Failed(String),
    /// Answered on another screen first.
    Elsewhere(String),
    /// Closed without an answer: withdrawn, stopped, or ended with its default.
    Closed(String),
}

impl Phase {
    /// The line the card says, if any.
    pub fn line(&self) -> Option<String> {
        match self {
            Phase::Open | Phase::Sending => None,
            Phase::Sent { paused: true, .. } => {
                Some("✓ 답했어요. 그래프가 멈춰 있어서 이어서 진행하면 전해져요".into())
            }
            Phase::Sent { answer, .. } => Some(format!("✓ 답했어요: {answer}")),
            Phase::Failed(why) => Some(format!("보내지 못했어요. 다시 보내 주세요: {why}")),
            Phase::Elsewhere(answer) => Some(format!("다른 곳에서 이미 답했어요: {answer}")),
            Phase::Closed(why) => Some(why.clone()),
        }
    }

    /// The question can't be answered any more: its card is dim with `[복사]` `[새 메시지로 보내기]`.
    pub fn is_over(&self) -> bool {
        matches!(self, Phase::Elsewhere(_) | Phase::Closed(_))
    }

    /// Fields can be edited and the answer sent.
    pub fn answerable(&self) -> bool {
        matches!(self, Phase::Open | Phase::Failed(_))
    }
}

const WITHDRAWN: &str = "에이전트가 질문을 거뒀어요";
const DEFAULTED: &str = "기본값으로 정해졌어요";
const STOPPED: &str = "요청이 중지돼서 질문이 닫혔어요";

/// What a question that closed already became, from how it closed (`GET …/request/{id}`).
pub fn phase_of_outcome(outcome: Option<&AskOutcome>) -> Phase {
    match outcome {
        Some(AskOutcome::Answered { .. } | AskOutcome::Delegated) => {
            Phase::Elsewhere(outcome_answer(outcome).unwrap_or_default())
        }
        Some(AskOutcome::Withdrawn) => Phase::Closed(WITHDRAWN.into()),
        Some(AskOutcome::Default) => Phase::Closed(DEFAULTED.into()),
        _ => Phase::Closed(STOPPED.into()),
    }
}

/// Whether a refusal's words say the question was closed already (spec 3). A 409 with other
/// words is an ordinary failure: the text stays and it can be sent again.
pub fn is_closed_message(message: &str) -> bool {
    crate::runtime::QuestionClosed::from_message(message, 0).is_some()
}

/// What a 409 says: `질문이 이미 닫혔어요 (#31): 이미 답했어요 · 앞의 답: 장바구니` (spec 3).
pub fn phase_of_conflict(message: &str) -> Phase {
    let after = message.split_once("): ").map_or(message, |(_, rest)| rest);
    let (reason, answer) = match after.split_once(" · 앞의 답: ") {
        Some((reason, answer)) => (reason.trim(), Some(answer.trim())),
        None => (after.trim(), None),
    };
    match (reason, answer) {
        (_, Some(answer)) => Phase::Elsewhere(shorten(&plain_text(answer), 60)),
        ("이미 알아서 하라고 답했어요", None) => Phase::Elsewhere("알아서 해 주세요".into()),
        (WITHDRAWN, None) => Phase::Closed(WITHDRAWN.into()),
        (DEFAULTED, None) => Phase::Closed(DEFAULTED.into()),
        _ => Phase::Closed(STOPPED.into()),
    }
}

/// A question left the inbox: what its card does (4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vanished {
    /// It stays as it is (sent: in place until the panel closes; over: already says why).
    Keep,
    /// The user wrote on it: find out how it closed, and keep the text.
    AskWhy,
    /// Nothing written on it: it goes.
    Drop,
}

pub fn on_vanish(phase: &Phase, draft: &Draft) -> Vanished {
    match phase {
        Phase::Sent { .. } | Phase::Elsewhere(_) | Phase::Closed(_) => Vanished::Keep,
        // An answer on its way: its own result tells.
        Phase::Sending => Vanished::Keep,
        Phase::Open | Phase::Failed(_) if draft.written() => Vanished::AskWhy,
        Phase::Open | Phase::Failed(_) => Vanished::Drop,
    }
}

/// Closing the panel (4.3): a sent card had kept its place until now and goes; one the user
/// wrote on whose question closed stays (its line comes once `ask_why_closed` answers); one with
/// nothing written goes.
pub fn kept_on_close(phase: &Phase, draft: &Draft) -> bool {
    match phase {
        Phase::Sent { .. } => false,
        Phase::Open => draft.written(),
        Phase::Sending | Phase::Failed(_) | Phase::Elsewhere(_) | Phase::Closed(_) => true,
    }
}

/// The card's send button: `보내기`, or `2개 중 1개 보내기` when only some are answered (4.2);
/// `보내는 중…` while it sends.
pub fn send_label(ready: usize, open: usize, sending: bool) -> String {
    match () {
        _ if sending => "보내는 중…".into(),
        _ if ready == 0 || ready >= open => "보내기".into(),
        _ => format!("{open}개 중 {ready}개 보내기"),
    }
}

/// Under a card some of whose questions were answered: what the agent still waits for.
pub fn remaining_line(left: usize) -> String {
    format!("질문 {left}개에 더 답하면 이어서 일해요")
}

/// `"결제 화면 고쳐 줘" › head › dev-ui` (4.2).
pub fn path_line(q: &InboxQuestion) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(first) = q.path.first_line.as_deref().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")) {
        parts.push(format!("\"{}\"", shorten(&plain_text(&first), 40)));
    }
    parts.extend(q.path.agents.iter().map(|a| display_name(a)));
    (parts.len() > 1 || q.path.first_line.is_some()).then(|| parts.join(" › "))
}

// ---- the chat's answer strip (4.6) ----

/// What the strip above an agent's chat box is set to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StripMode {
    /// The default: what is written answers the questions shown.
    #[default]
    Answer,
    /// `새 요청으로 보내기` was pressed: a new request, until it is sent.
    NewRequest,
    /// The answer came back 409: nothing was sent, the text stays.
    Closed,
}

/// What the strip says and its button, or `None` when it isn't shown.
pub fn strip_text(shown: &[(u64, String)], mode: StripMode) -> Option<(String, &'static str)> {
    match (mode, shown) {
        (StripMode::Closed, _) => Some(("질문이 이미 닫혔어요. 새 요청으로 보낼까요?".into(), "새 요청으로 보내기")),
        (_, []) => None,
        (StripMode::NewRequest, _) => Some(("새 요청으로 보내요".into(), "질문에 답하기")),
        (StripMode::Answer, [(_, question)]) => {
            let flat = plain_text(question).split_whitespace().collect::<Vec<_>>().join(" ");
            Some((format!("질문에 답해요: {}", shorten(&flat, 24)), "새 요청으로 보내기"))
        }
        (StripMode::Answer, many) => Some((format!("질문 {}개에 한 번에 답해요", many.len()), "새 요청으로 보내기")),
    }
}

/// What the chat box sends: always one or the other, never left to the backend (4.6). `shown`:
/// the questions the strip showed when the user sent.
pub fn chat_intent(shown: &[u64], mode: StripMode) -> MessageIntent {
    match mode {
        StripMode::Answer if !shown.is_empty() => MessageIntent::AnswerTo(shown.to_vec()),
        _ => MessageIntent::NewRequest,
    }
}

/// What the chat box sends while a sent message is rewritten (`고쳐서 다시 보내기`, `새 메시지로
/// 보내기`): always a new request, never an answer (4.6). Else what the strip says.
pub fn chat_send_intent(rewriting: bool, shown: &[u64], mode: StripMode) -> MessageIntent {
    if rewriting { MessageIntent::NewRequest } else { chat_intent(shown, mode) }
}

/// Whether the strip's `Closed` still stands (4.6). It is about the questions the 409 was for
/// (`closed_for`) and the text that wasn't sent: other questions shown now (a new one came) or
/// an empty box end it. No question shown at all keeps it: those closed, the text is still there.
pub fn closed_stays(closed_for: &[u64], shown: &[u64], input_empty: bool) -> bool {
    if input_empty {
        return false;
    }
    let mut a = closed_for.to_vec();
    let mut b = shown.to_vec();
    a.sort_unstable();
    a.dedup();
    b.sort_unstable();
    b.dedup();
    b.is_empty() || a == b
}

/// The strip's mode after its button is pressed.
pub fn strip_toggled(mode: StripMode) -> StripMode {
    match mode {
        StripMode::Answer => StripMode::NewRequest,
        StripMode::NewRequest | StripMode::Closed => StripMode::Answer,
    }
}

/// After a chat message failed: a 409 on an answer keeps the text and turns the strip to
/// `Closed`; anything else is said as before.
pub fn closed_on_conflict(intent: &MessageIntent, conflict: bool) -> bool {
    conflict && matches!(intent, MessageIntent::AnswerTo(_))
}

// ---- `기본값으로 정함`: `[바꾸기]` (4.5) ----

/// The last Hangul syllable of `word` before trailing punctuation: whether it has a final
/// consonant, and whether that is ㄹ. `None` when the word doesn't end in Hangul.
fn last_batchim(word: &str) -> Option<(bool, bool)> {
    let last = word.trim_end_matches(|c: char| !c.is_alphanumeric()).chars().last().map(u32::from)?;
    (0xAC00..=0xD7A3).contains(&last).then(|| {
        let jong = (last - 0xAC00) % 28;
        (jong != 0, jong == 8)
    })
}

fn object_particle(word: &str) -> &'static str {
    if last_batchim(word).is_some_and(|(b, _)| b) { "을" } else { "를" }
}

fn direction_particle(word: &str) -> &'static str {
    match last_batchim(word) {
        Some((true, false)) => "으로",
        _ => "로",
    }
}

/// The new request `[바꾸기]` sends: `앞서 "파일 이름"을 guide.md로 정했는데, manual.md로 바꿔 주세요.`
pub fn change_default_message(question: &str, default: &str, new: &str) -> String {
    let (question, default, new) = (question.trim(), default.trim(), new.trim());
    format!(
        "앞서 \"{question}\"{} {default}{} 정했는데, {new}{} 바꿔 주세요.",
        object_particle(question),
        direction_particle(default),
        direction_particle(new)
    )
}

// ---- notifications (4.8) ----

/// Whether a question gets its toast: not when the user already looks at it (the inbox is open,
/// or that agent's activity).
pub fn question_toast_wanted(inbox_open: bool, watching_agent: bool) -> bool {
    !inbox_open && !watching_agent
}

/// The OS notification of a question while the window is in the background: who asks, and the
/// graph's name. Never the question itself (it may show on a lock screen).
pub fn question_os_text(name: &str, graph: &str) -> (String, String) {
    let name = display_name(name);
    (format!("{name}{} 물어봐요", crate::runtime::subject_particle(&name)), display_name(graph))
}

// ---- width and keys (4.9) ----

/// The panel's width, and whether it covers the activity panel too: 420 px beside it, the
/// canvas's width under 420, and over both under 320.
pub fn panel_width(canvas_w: f32, sidebar_w: f32) -> (f32, bool) {
    const FULL: f32 = 420.;
    const NARROW: f32 = 320.;
    if canvas_w >= FULL {
        (FULL, false)
    } else if canvas_w >= NARROW {
        (canvas_w, false)
    } else {
        ((canvas_w + sidebar_w).min(FULL), true)
    }
}

/// An option's detail goes under its label once the panel is narrower than 420 px.
pub fn detail_below(panel_w: f32) -> bool {
    panel_w < 420.
}

/// The top bar's button drops its word once the window is narrow: the icon and the badge stay.
pub fn compact_button(window_w: f32) -> bool {
    window_w < 1100.
}

/// What a key does in the inbox when it has the focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAct {
    /// Not the inbox's: goes on as usual.
    Pass,
    Up,
    Down,
    /// Choose the option with this index (0-based): digits only choose, never send.
    Choose(usize),
    FocusInput,
    Send,
    /// Leave the input for the card.
    LeaveInput,
    Close,
}

/// `key` as gpui names it. In an input only Esc is the inbox's (Enter sends through the input,
/// which knows the IME); on a card ↑/↓ move, 1–6 choose, Tab goes to the input, Enter sends a
/// chosen answer, Esc closes.
pub fn panel_key(key: &str, in_input: bool, composing: bool, options: usize, ready: bool) -> KeyAct {
    if in_input {
        return if key == "escape" && !composing { KeyAct::LeaveInput } else { KeyAct::Pass };
    }
    match key {
        "up" => KeyAct::Up,
        "down" => KeyAct::Down,
        "tab" => KeyAct::FocusInput,
        "enter" if ready => KeyAct::Send,
        "escape" => KeyAct::Close,
        k => match k.parse::<usize>() {
            Ok(n @ 1..=6) if n <= options => KeyAct::Choose(n - 1),
            _ => KeyAct::Pass,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::QuestionPath;
    use crate::runtime::Ask;

    fn q(id: u64, parent: Option<u64>) -> ViewQuestion {
        ViewQuestion {
            machine: "m".into(),
            place: "g".into(),
            connected: true,
            question: InboxQuestion {
                graph: "g".into(),
                id,
                parent,
                blocking: true,
                ask: Ask { to_user: true, question: format!("q{id}"), ..Default::default() },
                ..Default::default()
            },
        }
    }

    /// 4.2: one card per request; a separate question has its own.
    #[test]
    fn questions_of_one_request_share_a_card() {
        let all = [q(12, Some(10)), q(31, None), q(11, Some(10)), q(40, Some(39))];
        let cards = cards(&all);
        let ids: Vec<Vec<u64>> = cards.iter().map(|c| c.questions.iter().map(|q| q.question.id).collect()).collect();
        assert_eq!(ids, vec![vec![11, 12], vec![31], vec![40]]);
        assert_eq!(cards[1].key.group, Group::Separate(31));
        assert_eq!(cards[0].question_keys()[1], QuestionKey::new("m", "g", 12));
    }

    /// 4.2: nothing is chosen for the user; `보내기` waits for a choice or words.
    #[test]
    fn a_draft_answers_only_once_something_is_chosen_or_written() {
        let mut d = Draft::default();
        assert_eq!(d.answer(), None);
        d.text = "  ".into();
        assert_eq!(d.answer(), None, "blank isn't an answer");
        d.text = " 첫 줄에 오류를 두세요 ".into();
        assert_eq!(d.answer().unwrap().text.as_deref(), Some("첫 줄에 오류를 두세요"));
        d.choice = Choice::Option("장바구니".into());
        let a = d.answer().unwrap();
        assert_eq!(
            (a.choice.as_deref(), a.text.as_deref(), a.delegate),
            (Some("장바구니"), Some("첫 줄에 오류를 두세요"), false)
        );
        assert_eq!(answer_label(&a), "장바구니 · 첫 줄에 오류를 두세요");
        d.choice = Choice::Delegate;
        assert_eq!(d.answer(), Some(UserAnswer { delegate: true, ..Default::default() }));
        assert_eq!(answer_label(&d.answer().unwrap()), "알아서 해 주세요");
        assert_eq!(send_label(0, 2, false), "보내기");
        assert_eq!(send_label(1, 2, false), "2개 중 1개 보내기");
        assert_eq!(send_label(2, 2, false), "보내기");
        assert_eq!(send_label(2, 2, true), "보내는 중…");
        assert_eq!(remaining_line(1), "질문 1개에 더 답하면 이어서 일해요");
    }

    /// Stage 2 test 3 (and 4.3): a draft survives what can happen while it is written; what a
    /// closed card says.
    #[test]
    fn what_was_written_stays_when_the_question_goes() {
        let written = Draft { choice: Choice::None, text: "manual.md로".into() };
        let chosen = Draft { choice: Choice::Option("a".into()), text: String::new() };
        // Answered elsewhere or closed while writing: kept, and why is asked.
        assert_eq!(on_vanish(&Phase::Open, &written), Vanished::AskWhy);
        assert_eq!(on_vanish(&Phase::Failed("x".into()), &written), Vanished::AskWhy);
        // Nothing written: it goes.
        assert_eq!(on_vanish(&Phase::Open, &chosen), Vanished::Drop);
        assert_eq!(on_vanish(&Phase::Open, &Draft::default()), Vanished::Drop);
        // Sent: in place until the panel closes; on its way: its result tells.
        assert_eq!(on_vanish(&Phase::Sent { answer: "a".into(), paused: false }, &chosen), Vanished::Keep);
        assert_eq!(on_vanish(&Phase::Sending, &chosen), Vanished::Keep);

        let answered = AskOutcome::Answered { choice: Some("장바구니".into()), text: None, chat: false };
        assert_eq!(phase_of_outcome(Some(&answered)), Phase::Elsewhere("장바구니".into()));
        assert_eq!(phase_of_outcome(Some(&answered)).line().unwrap(), "다른 곳에서 이미 답했어요: 장바구니");
        assert_eq!(phase_of_outcome(Some(&AskOutcome::Delegated)), Phase::Elsewhere("알아서 해 주세요".into()));
        assert_eq!(phase_of_outcome(Some(&AskOutcome::Withdrawn)).line().unwrap(), "에이전트가 질문을 거뒀어요");
        let stopped = AskOutcome::Closed { reason: "중지".into() };
        assert_eq!(phase_of_outcome(Some(&stopped)).line().unwrap(), "요청이 중지돼서 질문이 닫혔어요");
        assert_eq!(phase_of_outcome(None), Phase::Closed(STOPPED.into()), "pruned: 404");
        assert!(phase_of_outcome(None).is_over() && !Phase::Sending.answerable());
        assert!(Phase::Failed("x".into()).answerable());

        // A 409 of our own answer says the same.
        assert_eq!(
            phase_of_conflict("질문이 이미 닫혔어요 (#31): 이미 답했어요 · 앞의 답: 장바구니"),
            Phase::Elsewhere("장바구니".into())
        );
        assert_eq!(
            phase_of_conflict("질문이 이미 닫혔어요 (#31): 이미 알아서 하라고 답했어요 · 앞의 답: 알아서 해 주세요"),
            Phase::Elsewhere("알아서 해 주세요".into())
        );
        assert_eq!(
            phase_of_conflict("질문이 이미 닫혔어요 (#31): 에이전트가 질문을 거뒀어요"),
            Phase::Closed(WITHDRAWN.into())
        );
        assert_eq!(
            phase_of_conflict("질문이 이미 닫혔어요 (#31): 요청이 끝나서 질문이 닫혔어요"),
            Phase::Closed(STOPPED.into())
        );

        let sent = Phase::Sent { answer: "장바구니".into(), paused: false };
        assert_eq!(sent.line().unwrap(), "✓ 답했어요: 장바구니");
        let paused = Phase::Sent { answer: "장바구니".into(), paused: true };
        assert_eq!(paused.line().unwrap(), "✓ 답했어요. 그래프가 멈춰 있어서 이어서 진행하면 전해져요");
        assert_eq!(
            Phase::Failed("연결이 끊겼어요".into()).line().unwrap(),
            "보내지 못했어요. 다시 보내 주세요: 연결이 끊겼어요"
        );
    }

    /// 4.6: the app always says what a chat message is; the strip's words and its button.
    #[test]
    fn the_strip_decides_whether_the_chat_answers_or_asks_anew() {
        let one = vec![(31, "첫 화면에 무엇을 먼저 보일까요? 지금은 최근 주문이 먼저 나와요".to_string())];
        let (text, button) = strip_text(&one, StripMode::Answer).unwrap();
        assert!(text.starts_with("질문에 답해요: 첫 화면에 무엇을") && text.ends_with('…'), "{text}");
        assert_eq!(button, "새 요청으로 보내기");
        assert_eq!(chat_intent(&[31], StripMode::Answer), MessageIntent::AnswerTo(vec![31]));
        // Pressed: a new request until it is sent.
        let mode = strip_toggled(StripMode::Answer);
        assert_eq!(strip_text(&one, mode).unwrap(), ("새 요청으로 보내요".to_string(), "질문에 답하기"));
        assert_eq!(chat_intent(&[31], mode), MessageIntent::NewRequest);
        assert_eq!(strip_toggled(mode), StripMode::Answer);
        // Two questions of one request: one answer for both.
        let two = vec![(31, "a".to_string()), (32, "b".to_string())];
        assert_eq!(strip_text(&two, StripMode::Answer).unwrap().0, "질문 2개에 한 번에 답해요");
        assert_eq!(chat_intent(&[31, 32], StripMode::Answer), MessageIntent::AnswerTo(vec![31, 32]));
        // No strip shown: a new request, never left to the backend's rule.
        assert_eq!(strip_text(&[], StripMode::Answer), None);
        assert_eq!(chat_intent(&[], StripMode::Answer), MessageIntent::NewRequest);
        // A 409 on the answer: the strip says so, the next send is a new request.
        assert!(closed_on_conflict(&MessageIntent::AnswerTo(vec![31]), true));
        assert!(!closed_on_conflict(&MessageIntent::NewRequest, true));
        assert!(!closed_on_conflict(&MessageIntent::AnswerTo(vec![31]), false));
        let closed = strip_text(&[], StripMode::Closed).unwrap();
        assert_eq!(closed, ("질문이 이미 닫혔어요. 새 요청으로 보낼까요?".to_string(), "새 요청으로 보내기"));
        assert_eq!(chat_intent(&[31], StripMode::Closed), MessageIntent::NewRequest);
    }

    /// Review item 2: `Closed` ends once another question is shown or the box is empty; while
    /// the closed ones are shown (or none), it stays and the chat sends a new request.
    #[test]
    fn a_closed_strip_gives_way_to_a_new_question_or_an_empty_box() {
        assert!(closed_stays(&[31], &[31], false), "the backend hasn't said it closed yet");
        assert!(closed_stays(&[31, 32], &[32, 31], false), "the same set");
        assert!(closed_stays(&[31], &[], false), "closed, and the text is still there");
        assert!(!closed_stays(&[31], &[40], false), "a new question: the strip answers it");
        assert!(!closed_stays(&[31], &[31, 40], false));
        assert!(!closed_stays(&[31], &[31], true), "the box was emptied");
        assert!(!closed_stays(&[31], &[], true));
        // Once it gave way, a new question is answered again.
        assert_eq!(chat_intent(&[40], StripMode::Answer), MessageIntent::AnswerTo(vec![40]));
        let (text, _) = strip_text(&[(40, "새 질문".into())], StripMode::Answer).unwrap();
        assert_eq!(text, "질문에 답해요: 새 질문");
    }

    /// Review item 6: a rewritten message is a new request whatever the strip shows.
    #[test]
    fn a_rewritten_message_is_always_a_new_request() {
        assert_eq!(chat_send_intent(true, &[31], StripMode::Answer), MessageIntent::NewRequest);
        assert_eq!(chat_send_intent(false, &[31], StripMode::Answer), MessageIntent::AnswerTo(vec![31]));
        assert_eq!(chat_send_intent(false, &[31], StripMode::NewRequest), MessageIntent::NewRequest);
    }

    /// Review item 9: closing the panel drops the sent cards and those with nothing written, and
    /// keeps a closed card the user wrote on, even before it knows how it closed.
    #[test]
    fn closing_the_panel_keeps_what_the_user_wrote() {
        let written = Draft { choice: Choice::None, text: "manual.md로".into() };
        let empty = Draft { choice: Choice::Option("a".into()), text: " ".into() };
        assert!(!kept_on_close(&Phase::Sent { answer: "a".into(), paused: false }, &written));
        assert!(kept_on_close(&Phase::Open, &written), "waiting for ask_why_closed");
        assert!(!kept_on_close(&Phase::Open, &empty));
        assert!(kept_on_close(&Phase::Closed(WITHDRAWN.into()), &written));
        assert!(kept_on_close(&Phase::Elsewhere("a".into()), &empty));
        assert!(kept_on_close(&Phase::Sending, &empty), "its result tells");
        assert!(kept_on_close(&Phase::Failed("x".into()), &written));
    }

    /// Review item 10: only the closed-question words make a 409 close the card.
    #[test]
    fn only_the_closed_words_close_a_card() {
        assert!(is_closed_message("질문이 이미 닫혔어요 (#3): 에이전트가 질문을 거뒀어요"));
        assert!(!is_closed_message("이 에이전트의 질문이 아니에요 (#3)"));
        assert!(!is_closed_message("conflict"));
    }

    /// Review item 3: `[바꾸기]` sends what the user chose and wrote, whole; the short label is
    /// only for the screen.
    #[test]
    fn a_change_carries_the_whole_value() {
        let long = "가".repeat(100);
        let text = format!("{long}\n둘째 줄  그대로");
        let answer =
            UserAnswer { choice: Some("manual-for-everyone.md".into()), text: Some(text.clone()), delegate: false };
        let value = change_value(&answer);
        assert_eq!(value, format!("manual-for-everyone.md · {text}"));
        let message = change_default_message("파일 이름", "guide.md", &value);
        assert!(message.contains(&long) && message.contains("둘째 줄  그대로"), "{message}");
        assert!(answer_label(&answer).chars().count() <= 60, "the label stays short");
        let only = UserAnswer { choice: Some("초록".into()), text: None, delegate: false };
        assert_eq!(
            change_default_message("색깔", "파랑", &change_value(&only)),
            "앞서 \"색깔\"을 파랑으로 정했는데, 초록으로 바꿔 주세요."
        );
    }

    #[test]
    fn changing_a_default_asks_anew_in_words() {
        assert_eq!(
            change_default_message("파일 이름", "guide.md", "manual.md"),
            "앞서 \"파일 이름\"을 guide.md로 정했는데, manual.md로 바꿔 주세요."
        );
        assert_eq!(
            change_default_message("색깔?", "파랑", "초록"),
            "앞서 \"색깔?\"을 파랑으로 정했는데, 초록으로 바꿔 주세요."
        );
        assert_eq!(
            change_default_message("크기", "서울", "하나"),
            "앞서 \"크기\"를 서울로 정했는데, 하나로 바꿔 주세요."
        );
    }

    /// 4.8: no toast for what the user already looks at; the OS shows who and where, never what.
    #[test]
    fn a_question_is_announced_only_where_the_user_does_not_look() {
        assert!(question_toast_wanted(false, false));
        assert!(!question_toast_wanted(true, false), "the inbox is open");
        assert!(!question_toast_wanted(false, true), "its activity is open");
        assert_eq!(question_os_text("dev-ui", "쇼핑몰"), ("dev-ui가 물어봐요".to_string(), "쇼핑몰".to_string()));
        assert_eq!(question_os_text("리뷰어팀\u{202E}", "a\nb").0, "리뷰어팀이 물어봐요");
        assert_eq!(question_os_text("리뷰어팀", "a\nb").1, "a b");
    }

    /// 4.9: the panel's width and the keys it takes.
    #[test]
    fn a_narrow_window_and_the_keyboard() {
        assert_eq!(panel_width(900., 520.), (420., false));
        assert_eq!(panel_width(380., 520.), (380., false), "the whole canvas");
        assert_eq!(panel_width(300., 520.), (420., true), "over the activity panel too");
        assert_eq!(panel_width(200., 150.), (350., true));
        assert!(detail_below(380.) && !detail_below(420.));
        assert!(compact_button(900.) && !compact_button(1400.));

        assert_eq!(panel_key("down", false, false, 3, false), KeyAct::Down);
        assert_eq!(panel_key("up", false, false, 3, false), KeyAct::Up);
        assert_eq!(panel_key("2", false, false, 3, false), KeyAct::Choose(1));
        assert_eq!(panel_key("4", false, false, 3, false), KeyAct::Pass, "no fourth option");
        assert_eq!(panel_key("7", false, false, 7, false), KeyAct::Pass, "1–6 only");
        assert_eq!(panel_key("tab", false, false, 0, false), KeyAct::FocusInput);
        assert_eq!(panel_key("enter", false, false, 3, true), KeyAct::Send, "a choice made: Enter sends");
        assert_eq!(panel_key("enter", false, false, 3, false), KeyAct::Pass, "digits alone never send");
        assert_eq!(panel_key("escape", false, false, 0, false), KeyAct::Close);
        // In the input: Esc leaves it (not while composing); the input's own Enter sends.
        assert_eq!(panel_key("escape", true, false, 3, true), KeyAct::LeaveInput);
        assert_eq!(panel_key("escape", true, true, 3, true), KeyAct::Pass);
        assert_eq!(panel_key("1", true, false, 3, true), KeyAct::Pass, "a digit is text there");
        assert_eq!(panel_key("enter", true, false, 3, true), KeyAct::Pass);
    }

    #[test]
    fn the_path_names_the_first_request_and_who_passed_it_on() {
        let mut question = q(5, Some(4)).question;
        question.path = QuestionPath {
            first_line: Some("결제 화면\n고쳐 줘".into()),
            agents: vec!["head".into(), "dev\u{202E}-ui".into()],
        };
        assert_eq!(path_line(&question).unwrap(), "\"결제 화면 고쳐 줘\" › head › dev-ui");
        question.path = QuestionPath { first_line: None, agents: vec!["dev".into()] };
        assert_eq!(path_line(&question), None, "only the agent itself: nothing to add");
        assert_eq!(outcome_answer(Some(&AskOutcome::Default)), None);
    }
}
