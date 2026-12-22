//! `ask`: an agent asks without closing the request it handles, the user or whoever sent it that
//! request (docs/ask-user-spec.md 1, 2). A question is a request with [`Ask`] on it: a question to
//! the user has `to` 0 and goes into no inbox; only [`AgentRuntime::answer_question`] and
//! [`AgentRuntime::chat_message`] close it, never an agent.
//!
//! The answering API is for the backend's routes (`/question/{id}/answer`, `/node/{id}/message`)
//! and the app; until those call it, only tests do.
#![cfg_attr(not(test), allow(dead_code))]

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::types::LogMeta;
use super::{
    AgentRuntime, Ask, AskOption, AskOutcome, InboxItem, LogKind, Party, ReqId, Request, RequestStatus, State,
};

/// How a question to the user is named wherever an agent's name would be (2.1): never `#0`.
pub const USER_NAME: &str = "사용자";

const MAX_QUESTION: usize = 300;
const MAX_CONTEXT: usize = 2000;
const MAX_LABEL: usize = 80;
const MAX_DETAIL: usize = 200;
const MAX_DEFAULT: usize = 300;
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 6;
/// Open blocking questions one request may have (1.4) [추정].
pub(super) const MAX_OPEN_QUESTIONS: usize = 3;
/// Questions one request may ask in all, default questions included (1.4) [추정].
pub(super) const MAX_ASKED: usize = 10;
/// Open questions to the user one graph may have (1.4) [추정].
pub(super) const MAX_USER_QUESTIONS: usize = 50;

/// What the user answered (3, `POST /question/{id}/answer`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// "알아서 해 주세요".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delegate: bool,
}

/// Why an answer was not taken.
#[derive(Clone, Debug, PartialEq)]
pub enum AnswerError {
    /// No such question to the user.
    NotFound,
    /// The answer doesn't fit the question (an unknown choice, nothing chosen or written).
    Invalid(String),
    /// Closed already, another way: why, and how (409).
    Closed { reason: String, outcome: Option<AskOutcome> },
}

impl std::fmt::Display for AnswerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("질문이 없어요"),
            Self::Invalid(why) => f.write_str(why),
            Self::Closed { reason, .. } => write!(f, "질문이 이미 닫혔어요: {reason}"),
        }
    }
}

impl std::error::Error for AnswerError {}

/// What a chat message is meant as (4.6). The app always says; `Auto` is for those that don't.
#[derive(Clone, Debug, PartialEq)]
pub enum MessageIntent {
    /// The blocking questions of the request the agent asked most recently, if it has any;
    /// otherwise a new request.
    Auto,
    /// The answer to these questions.
    AnswerTo(Vec<ReqId>),
    /// A new request, whatever is open.
    NewRequest,
}

/// What became of a chat message: `request_id` is the new request, or the first question it
/// answered (`answered` lists them). Reads as a [`super::MessageReceipt`] too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatReceipt {
    pub request_id: ReqId,
    pub queued: bool,
    #[serde(default)]
    pub answered: Vec<ReqId>,
}

/// A chat message meant for questions that are closed already (409): it is not sent.
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionClosed {
    pub question: ReqId,
    pub reason: String,
    pub outcome: Option<AskOutcome>,
}

/// How a 409 for a closed question begins (spec 3): `질문이 이미 닫혔어요 (#31): 이미 답했어요`.
pub const CLOSED_PREFIX: &str = "질문이 이미 닫혔어요";

impl std::fmt::Display for QuestionClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{CLOSED_PREFIX} (#{}): {}", self.question, self.reason)
    }
}

impl QuestionClosed {
    /// A backend's error words, when they say a question was closed already (spec 3); `None` for
    /// any other refusal, even with the same status. `fallback`: the question when the words
    /// don't name it.
    pub fn from_message(message: &str, fallback: ReqId) -> Option<Self> {
        let rest = message.trim().strip_prefix(CLOSED_PREFIX)?;
        let (question, reason) = match rest.trim_start().strip_prefix("(#").and_then(|r| r.split_once("): ")) {
            Some((n, reason)) => (n.trim().parse().unwrap_or(fallback), reason.trim().to_string()),
            None => (fallback, rest.trim_start_matches([':', ' ', '.']).trim().to_string()),
        };
        Some(Self { question, reason, outcome: None })
    }
}

impl std::error::Error for QuestionClosed {}

impl Request {
    /// A question asked with a default: the agent goes on meanwhile (2.3).
    pub fn is_default_question(&self) -> bool {
        self.ask.as_ref().is_some_and(|a| a.default.is_some())
    }

    /// What its parent waits for: any request but a default question (2.3).
    pub(super) fn holds_parent(&self) -> bool {
        !self.is_default_question()
    }

    /// An open question to the user that its agent waits for.
    pub(super) fn is_open_user_wait(&self) -> bool {
        self.open && self.is_user_question() && self.is_blocking_question()
    }
}

/// Whitespace runs as one space, without the ends: how questions compare (1.3).
fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

/// Reads `ask`'s arguments (1.1): what it asks, and whether it asks the user.
fn parse_ask(args: &Value) -> Result<(Ask, bool), String> {
    let text = |key: &str| -> Result<Option<String>, String> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.trim().to_string())),
            Some(_) => Err(format!("ask `{key}` must be a string")),
        }
    };
    let question =
        text("question")?.filter(|q| !q.is_empty()).ok_or("ask needs `question`: one question, not empty")?;
    if chars(&question) > MAX_QUESTION {
        return Err(format!(
            "ask `question` is {} characters; at most {MAX_QUESTION}. Ask one thing, shorter; put the background in `context`",
            chars(&question)
        ));
    }
    let context = text("context")?.unwrap_or_default();
    if chars(&context) > MAX_CONTEXT {
        return Err(format!(
            "ask `context` is {} characters; at most {MAX_CONTEXT}. Keep only what is needed to answer",
            chars(&context)
        ));
    }
    let mut options = Vec::new();
    match args.get("options") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) => {
            if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&list.len()) {
                return Err(format!("ask `options` has {}; give {MIN_OPTIONS} to {MAX_OPTIONS}, or none", list.len()));
            }
            for option in list {
                let (label, detail) = match option {
                    Value::String(s) => (s.trim().to_string(), String::new()),
                    Value::Object(o) => (
                        o.get("label").and_then(Value::as_str).unwrap_or_default().trim().to_string(),
                        o.get("detail").and_then(Value::as_str).unwrap_or_default().trim().to_string(),
                    ),
                    _ => return Err("each ask option is {label, detail?}".into()),
                };
                if label.is_empty() {
                    return Err("each ask option needs a `label`".into());
                }
                if chars(&label) > MAX_LABEL {
                    return Err(format!("ask option label \"{label}\" is over {MAX_LABEL} characters"));
                }
                if chars(&detail) > MAX_DETAIL {
                    return Err(format!("the detail of ask option \"{label}\" is over {MAX_DETAIL} characters"));
                }
                if options.iter().any(|o: &AskOption| o.label == label) {
                    return Err(format!("ask options must have different labels; \"{label}\" is there twice"));
                }
                options.push(AskOption { label, detail });
            }
        }
        Some(_) => return Err("ask `options` must be an array of {label, detail?}".into()),
    }
    let is_label = |value: &str| options.iter().any(|o| o.label == value);
    let recommend = text("recommend")?.filter(|r| !r.is_empty());
    if let Some(r) = &recommend
        && !is_label(r)
    {
        return Err(format!("ask `recommend` \"{r}\" is not one of the option labels"));
    }
    let default = text("default")?.filter(|d| !d.is_empty());
    if let Some(d) = &default {
        if !options.is_empty() && !is_label(d) {
            return Err(format!("ask `default` \"{d}\" is not one of the option labels"));
        }
        if chars(d) > MAX_DEFAULT {
            return Err(format!("ask `default` is over {MAX_DEFAULT} characters"));
        }
    }
    let to_user = match text("to")?.as_deref() {
        None | Some("" | "requester") => false,
        Some("user") => true,
        Some(other) => return Err(format!("ask `to` is \"requester\" (the default) or \"user\", not \"{other}\"")),
    };
    Ok((Ask { to_user, question, context, options, recommend, default, outcome: None }, to_user))
}

/// A question as text, for its request's `content`: an app that doesn't know `ask` reads it (2.1).
pub(super) fn question_text(ask: &Ask) -> String {
    let mut text = ask.question.clone();
    if !ask.context.is_empty() {
        text.push_str("\n\n");
        text.push_str(&ask.context);
    }
    if !ask.options.is_empty() {
        text.push_str("\n\nOptions:");
        for o in &ask.options {
            let mark = if ask.recommend.as_deref() == Some(&o.label) { " (recommended)" } else { "" };
            text.push_str(&format!("\n- {}{mark}", o.label));
            if !o.detail.is_empty() {
                text.push_str(&format!(": {}", o.detail));
            }
        }
    }
    if let Some(d) = &ask.default {
        text.push_str(&format!("\n\nDefault, used meanwhile: {d}"));
    }
    text
}

/// The answer in a question's outcome as the agent reads it: the label, then the words (2.5).
fn answer_words(outcome: &AskOutcome) -> String {
    match outcome {
        AskOutcome::Answered { choice, text, .. } => {
            let lines: Vec<&str> = choice.iter().chain(text).map(String::as_str).collect();
            lines.join("\n   ")
        }
        AskOutcome::Delegated => {
            "(the user leaves it to you) Choose what you think is best and say what you chose in your answer.".into()
        }
        _ => String::new(),
    }
}

/// The answer for logs and screens: the label and the words, or that it was left to the agent.
fn answer_brief(outcome: &AskOutcome) -> String {
    match outcome {
        AskOutcome::Answered { choice, text, .. } => {
            choice.iter().chain(text).map(String::as_str).collect::<Vec<_>>().join("\n")
        }
        AskOutcome::Delegated => "알아서 해 주세요".into(),
        _ => String::new(),
    }
}

/// `Q:` and `A:`: what an answered question hands its agent.
pub(super) fn answer_body(ask: &Ask) -> String {
    let outcome = ask.outcome.as_ref().map(answer_words).unwrap_or_default();
    format!("Q: {}\nA: {outcome}", ask.question)
}

/// Why a question closed, for a refused answer (409) and the log.
fn closed_reason(outcome: Option<&AskOutcome>) -> String {
    match outcome {
        Some(AskOutcome::Answered { .. }) => "이미 답했어요".into(),
        Some(AskOutcome::Delegated) => "이미 알아서 하라고 답했어요".into(),
        Some(AskOutcome::Default) => "기본값으로 정해졌어요".into(),
        Some(AskOutcome::Withdrawn) => "에이전트가 질문을 거뒀어요".into(),
        Some(AskOutcome::Closed { reason }) if !reason.is_empty() => reason.clone(),
        _ => "요청이 끝나서 질문이 닫혔어요".into(),
    }
}

/// Whether `outcome` is the answer `answer` gives (the same answer sent again succeeds, 3).
fn same_answer(outcome: Option<&AskOutcome>, answer: &AskOutcome) -> bool {
    let norm = |o: &AskOutcome| match o {
        AskOutcome::Answered { choice, text, .. } => {
            Some((choice.as_deref().map(normalized), text.as_deref().map(normalized), false))
        }
        AskOutcome::Delegated => Some((None, None, true)),
        _ => None,
    };
    outcome.and_then(norm).is_some_and(|o| Some(o) == norm(answer))
}

/// The outcome `answer` gives `ask`, or why it doesn't fit.
fn outcome_of(ask: &Ask, answer: &UserAnswer, chat: bool) -> Result<AskOutcome, AnswerError> {
    let clean = |t: &Option<String>| t.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(String::from);
    let (choice, text) = (clean(&answer.choice), clean(&answer.text));
    if answer.delegate {
        if choice.is_some() || text.is_some() {
            return Err(AnswerError::Invalid("알아서 해 달라는 답에는 고른 것이나 글을 함께 보낼 수 없어요".into()));
        }
        return Ok(AskOutcome::Delegated);
    }
    if let Some(c) = &choice
        && !ask.options.iter().any(|o| &o.label == c)
    {
        return Err(AnswerError::Invalid(format!("고를 수 있는 것이 아니에요: {c}")));
    }
    if choice.is_none() && text.is_none() {
        return Err(AnswerError::Invalid("고르거나 글을 써 주세요".into()));
    }
    Ok(AskOutcome::Answered { choice, text, chat })
}

impl State {
    /// The name of whoever `r` went to: `사용자` for a question to the user, never `#0` (2.1).
    pub fn request_to_name(&self, r: &Request) -> String {
        if r.went_to_user(&self.graph) { USER_NAME.to_string() } else { self.name(r.to) }
    }

    /// Open questions to the user that their agents wait for (`/api/graphs` `questions`).
    pub fn open_user_questions(&self) -> usize {
        self.requests.values().filter(|r| r.is_open_user_wait()).count()
    }

    /// Whether `node` waits for the user's answer to a question of its own (`waiting_for_user`).
    pub fn waits_for_user(&self, node: u64) -> bool {
        self.requests.values().any(|r| r.is_open_user_wait() && r.from == Party::Node(node))
    }

    /// The open questions asked for `request` (blocking only, or all), by id.
    pub(super) fn open_questions(&self, request: ReqId, blocking_only: bool) -> Vec<ReqId> {
        let mut ids: Vec<ReqId> = self
            .requests
            .values()
            .filter(|r| r.open && r.parent == Some(request) && r.ask.is_some())
            .filter(|r| !blocking_only || r.is_blocking_question())
            .map(|r| r.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Open questions to the user that `request` waits for.
    pub(super) fn open_user_waits(&self, request: ReqId) -> Vec<ReqId> {
        let mut ids: Vec<ReqId> = self
            .requests
            .values()
            .filter(|r| r.is_open_user_wait() && r.parent == Some(request))
            .map(|r| r.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Whether an open question to the user waits somewhere under `request` (itself excluded).
    pub(super) fn user_waits_below(&self, request: ReqId) -> bool {
        let mut stack = vec![request];
        let mut seen = std::collections::HashSet::from([request]);
        while let Some(at) = stack.pop() {
            for r in self.requests.values().filter(|r| r.open && r.parent == Some(at)) {
                if r.is_open_user_wait() {
                    return true;
                }
                if seen.insert(r.id) {
                    stack.push(r.id);
                }
            }
        }
        false
    }

    /// A new request; with `ask`, a question (2.1): a question to the user goes into no inbox,
    /// and a default question is nothing its parent waits for.
    pub(super) fn new_request_with(
        &mut self,
        from: Party,
        to: u64,
        content: String,
        parent: Option<ReqId>,
        ask: Option<Ask>,
    ) -> ReqId {
        let parent = parent.filter(|p| self.requests.get(p).is_some_and(|p| p.open));
        self.next_req += 1;
        let id = self.next_req;
        let now = chrono::Local::now();
        let to_user = ask.as_ref().is_some_and(|a| a.to_user);
        let holds = ask.as_ref().is_none_or(|a| a.default.is_none());
        self.requests.insert(
            id,
            Request {
                id,
                from,
                to,
                content,
                parent,
                open: true,
                status: RequestStatus::Open,
                created_at: now.format("%H:%M:%S").to_string(),
                created_ms: now.timestamp_millis(),
                ask,
                ..Default::default()
            },
        );
        if holds && let Some(p) = parent.and_then(|p| self.requests.get_mut(&p)) {
            if p.pending == 0 {
                p.waited_ms = 0; // a new wait starts; the last one may have used up its deadline
            }
            p.pending += 1;
            // It waits for something again: no turn is due to finish it.
            p.finish_due = false;
        }
        if !to_user && let Some(n) = self.nodes.get_mut(&to) {
            n.inbox.push_back(InboxItem::Request(id));
        }
        id
    }

    /// Closes open question `id` with `outcome` and says so in its agent's log, unless it was
    /// answered (the answer has its own line). What its parent waits for goes down by it.
    pub(super) fn close_question(&mut self, id: ReqId, outcome: AskOutcome) {
        let now_ms = chrono::Local::now().timestamp_millis();
        let Some(q) = self.requests.get_mut(&id).filter(|q| q.open && q.ask.is_some()) else { return };
        let answered = matches!(outcome, AskOutcome::Answered { .. } | AskOutcome::Delegated);
        q.open = false;
        q.pending = 0;
        q.status = match outcome {
            AskOutcome::Answered { .. } | AskOutcome::Delegated | AskOutcome::Default => RequestStatus::Answered,
            AskOutcome::Withdrawn => RequestStatus::Cancelled,
            AskOutcome::Closed { .. } => RequestStatus::Interrupted,
        };
        q.finished_ms = Some(now_ms);
        let reason = closed_reason(Some(&outcome));
        if let Some(ask) = q.ask.as_mut() {
            ask.outcome = Some(outcome);
        }
        q.reply = Some(if answered { answer_body(q.ask.as_ref().unwrap()) } else { reason.clone() });
        let (from, to, parent, holds, to_user) = (q.from, q.to, q.parent, q.holds_parent(), q.is_user_question());
        if holds && let Some(p) = parent.and_then(|p| self.requests.get_mut(&p)).filter(|p| p.open) {
            p.pending = p.pending.saturating_sub(1);
        }
        if !to_user && let Some(n) = self.nodes.get_mut(&to) {
            // An agent asked: the question goes from its inbox if it hasn't started on it.
            n.inbox.retain(|item| *item != InboxItem::Request(id));
        }
        if let Party::Node(asker) = from {
            if !answered {
                let meta = LogMeta { req_id: Some(id), turn_req: parent, ..LogMeta::default() };
                self.log_with(asker, LogKind::System, format!("질문을 닫았어요 (req {id}): {reason}"), meta);
            }
            self.refresh_status(asker);
        }
        if !to_user {
            self.refresh_status(to);
        }
    }

    /// Closes every open question whose request is closed (2.2), until none is left: a question
    /// closed this way may be the request another question was asked for. Every way a request
    /// closes calls this. A default question of a request that was answered closes as `default`.
    pub(super) fn close_orphan_questions(&mut self) -> bool {
        let mut changed = false;
        loop {
            let mut orphans: Vec<(ReqId, AskOutcome)> = self
                .requests
                .values()
                .filter(|q| q.open && q.ask.is_some())
                .filter_map(|q| {
                    let p = self.requests.get(&q.parent?).filter(|p| !p.open)?;
                    let outcome = match p.status {
                        RequestStatus::Answered if q.is_default_question() => AskOutcome::Default,
                        RequestStatus::Answered => AskOutcome::Closed { reason: "요청이 끝났어요".into() },
                        RequestStatus::Cancelled => AskOutcome::Closed { reason: "요청이 취소됐어요".into() },
                        RequestStatus::Error => {
                            let why = p.reply.as_deref().unwrap_or("").trim_start_matches("[system_error]").trim();
                            let why = if why.is_empty() {
                                "요청이 오류로 끝났어요".to_string()
                            } else {
                                why.to_string()
                            };
                            AskOutcome::Closed { reason: why }
                        }
                        _ => AskOutcome::Closed { reason: "요청이 중단됐어요".into() },
                    };
                    Some((q.id, outcome))
                })
                .collect();
            if orphans.is_empty() {
                return changed;
            }
            orphans.sort_unstable_by_key(|(id, _)| *id);
            for (id, outcome) in orphans {
                self.close_question(id, outcome);
            }
            changed = true;
        }
    }

    /// Closes the questions `node` asked on its own, outside any request (2.2: stop, archive,
    /// delete). Before `detach_own_requests`, which would make them look like nobody's.
    pub(super) fn close_separate_questions(&mut self, node: u64, reason: &str) {
        let mut ids: Vec<ReqId> = self
            .requests
            .values()
            .filter(|q| q.open && q.ask.is_some() && q.from == Party::Node(node) && q.parent.is_none())
            .map(|q| q.id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            self.close_question(id, AskOutcome::Closed { reason: reason.to_string() });
        }
        self.close_orphan_questions();
    }

    /// Gives the user's answer to open question `id` (2.2, 2.3, 2.4): it closes, its agent's log
    /// says what came, and its agent hears it unless it only confirms the default it goes on
    /// with. Every request above it starts its wait deadline over.
    fn give_answer(&mut self, id: ReqId, outcome: AskOutcome) {
        let Some(q) = self.requests.get(&id).cloned() else { return };
        let Party::Node(asker) = q.from else { return };
        let ask = q.ask.clone().unwrap_or_default();
        let keeps_default = match (&outcome, &ask.default) {
            (_, None) => false,
            (AskOutcome::Delegated, Some(_)) => true,
            (AskOutcome::Answered { choice, text, .. }, Some(d)) => match (choice, text) {
                (Some(c), None) => c == d,
                (None, Some(t)) => ask.options.is_empty() && normalized(t) == normalized(d),
                _ => false,
            },
            _ => false,
        };
        let brief = answer_brief(&outcome);
        self.close_question(id, outcome);
        let meta = LogMeta { turn_req: q.parent, ..LogMeta::message(id, USER_NAME) };
        self.log_with(asker, LogKind::ReplyIn, format!("← {USER_NAME} 답장 (req {id}): {brief}"), meta);
        if !keeps_default {
            let content = self.requests.get(&id).and_then(|q| q.ask.as_ref()).map(answer_body).unwrap_or_default();
            if let Some(n) = self.nodes.get_mut(&asker) {
                n.inbox.push_back(InboxItem::Reply { child: id, from: 0, content, error: false, notice: false });
            }
        }
        // Days may have passed: the requests above don't hit their deadline right away.
        let mut at = q.parent;
        let mut seen = std::collections::HashSet::new();
        while let Some(p) = at.filter(|p| seen.insert(*p)) {
            let Some(r) = self.requests.get_mut(&p) else { break };
            r.waited_ms = 0;
            at = r.parent;
        }
        self.refresh_status(asker);
    }

    /// Starts the turn counts over for an answer or a new request that comes while the graph
    /// waits only for the user (2.4): other agents keep their error state. Not while paused.
    pub(super) fn restart_counts_for_user(&mut self, node: u64) {
        if self.paused || !super::outside::waits_only_for_user(self) {
            return;
        }
        if self.total_turns > 0 {
            let used = self.total_turns;
            self.log(node, LogKind::System, format!("↺ 새 작업이라 턴 예산을 다시 0부터 세요 (지난 작업 {used}턴)"));
        }
        self.total_turns = 0;
        self.group_turns.clear();
        for n in self.nodes.values_mut() {
            n.turns = 0;
        }
    }

    /// An answer to a question asked for `request` that waits, unread, in `node`'s inbox (1.5):
    /// the question and who answered. Status notices are no answers.
    pub(super) fn unread_answer(&self, node: u64, request: ReqId) -> Option<(ReqId, u64)> {
        let n = self.nodes.get(&node)?;
        n.inbox.iter().filter(|item| !item.is_notice()).flat_map(InboxItem::replies).find_map(|r| {
            let q = self.requests.get(&r.child)?;
            (q.ask.is_some() && q.parent == Some(request)).then_some((r.child, r.from))
        })
    }

    /// The text of `req` sent again (`retry_request`): with what its questions were answered, so
    /// they aren't asked again (2.4).
    pub(super) fn retry_text(&self, req: &Request) -> String {
        let mut answered: Vec<&Request> = self
            .requests
            .values()
            .filter(|q| q.parent == Some(req.id))
            .filter(|q| {
                q.ask
                    .as_ref()
                    .is_some_and(|a| matches!(a.outcome, Some(AskOutcome::Answered { .. } | AskOutcome::Delegated)))
            })
            .collect();
        let mut text = req.content.clone();
        // What the user passed on while it ran (steer spec 3).
        if !req.added.is_empty() {
            text.push_str(&format!("\n\n작업 중에 덧붙인 말:\n{}", req.added.join("\n\n---\n\n")));
        }
        if answered.is_empty() {
            return text;
        }
        answered.sort_unstable_by_key(|q| q.id);
        text.push_str("\n\n앞서 물어서 받은 답:");
        for q in answered {
            text.push('\n');
            text.push_str(&answer_body(q.ask.as_ref().unwrap()));
        }
        text
    }

    /// The blocking questions to the user a chat message to `node` answers (4.6): those of the
    /// request `node` asked for most recently. A separate question is a group of its own.
    pub fn chat_targets(&self, node: u64) -> Vec<ReqId> {
        let mut open: Vec<&Request> =
            self.requests.values().filter(|r| r.is_open_user_wait() && r.from == Party::Node(node)).collect();
        open.sort_unstable_by_key(|r| r.id);
        let Some(last) = open.last() else { return Vec::new() };
        match last.parent {
            None => vec![last.id],
            Some(p) => open.iter().filter(|r| r.parent == Some(p)).map(|r| r.id).collect(),
        }
    }
}

impl AgentRuntime {
    /// `ask` (1): asks the user, or whoever sent the request `node` is handling, without closing
    /// that request.
    pub fn tool_ask(&self, node: u64, args: &Value) -> Result<Value, String> {
        let (mut ask, to_user_asked) = parse_ask(args)?;
        let mut s = self.lock();
        let handled =
            s.nodes.get(&node).and_then(|n| n.active).and_then(|r| s.requests.get(&r)).filter(|r| r.open).cloned();
        // Who gets it (1.2).
        let to = match (&handled, to_user_asked) {
            (_, true) => None,
            (None, false) => {
                return Err("you are not handling an open request; use to:\"user\" to ask the user separately".into());
            }
            (Some(h), false) => match h.from {
                Party::User => None,
                Party::Node(sender) => {
                    if h.ask.is_some() {
                        return Err(format!(
                            "request {} is a question to you; answer it with what you know, or tell them to ask the user",
                            h.id
                        ));
                    }
                    match s.graph.node(sender) {
                        Some(n) if !n.archived => Some(sender),
                        other => {
                            let name = other.map_or_else(|| format!("#{sender}"), |n| n.name.clone());
                            return Err(format!(
                                "\"{name}\" can't answer any more (archived or deleted); use to:\"user\""
                            ));
                        }
                    }
                }
            },
        };
        ask.to_user = to.is_none();
        let parent = handled.as_ref().map(|h| h.id);
        if ask.default.is_some() && (to.is_some() || parent.is_none()) {
            return Err(if parent.is_none() {
                "a separate question can't have a `default`: no request would ever close it. Ask without one".into()
            } else {
                "`default` is only for questions to the user; tell the agent what you are doing with notify instead"
                    .into()
            });
        }
        let blocking = ask.default.is_none();
        let to_label = if ask.to_user { "user" } else { "requester" };
        // The same question again (1.3) comes before every limit.
        let key = normalized(&ask.question);
        let mut same: Vec<&Request> = s
            .requests
            .values()
            .filter(|r| r.from == Party::Node(node) && r.parent == parent)
            .filter(|r| {
                r.ask.as_ref().is_some_and(|a| {
                    a.to_user == ask.to_user && a.default.is_none() == blocking && normalized(&a.question) == key
                }) && (ask.to_user || r.to == to.unwrap_or(0))
            })
            .collect();
        same.sort_unstable_by_key(|r| std::cmp::Reverse(r.id));
        if let Some(q) = same.iter().find(|q| q.open) {
            return Ok(json!({
                "question_id": q.id, "to": to_label, "blocking": blocking, "request_id": parent,
                "note": "You already asked this; it is still open."
            }));
        }
        if let Some((q, outcome)) = same.iter().find_map(|q| {
            let o = q.ask.as_ref()?.outcome.as_ref()?;
            matches!(o, AskOutcome::Answered { .. } | AskOutcome::Delegated).then_some((q, o))
        }) {
            return Ok(json!({
                "question_id": q.id, "to": to_label, "blocking": blocking, "request_id": parent,
                "answer": answer_words(outcome),
                "note": "You asked this before and got this answer; go on with it."
            }));
        }
        // Limits (1.4).
        match parent {
            None => {
                if let Some(q) = s
                    .requests
                    .values()
                    .find(|r| r.open && r.ask.is_some() && r.from == Party::Node(node) && r.parent.is_none())
                {
                    return Err(format!("you already have a separate question open ({}); wait for its answer", q.id));
                }
            }
            Some(p) => {
                if blocking && s.open_questions(p, true).len() >= MAX_OPEN_QUESTIONS {
                    return Err(format!(
                        "request {p} already has {MAX_OPEN_QUESTIONS} open questions; end your turn and wait for the answers"
                    ));
                }
                let asked = s.requests.values().filter(|r| r.parent == Some(p) && r.ask.is_some()).count();
                if asked >= MAX_ASKED {
                    return Err(format!(
                        "you asked {MAX_ASKED} times for this request; decide the rest yourself and say so in your answer"
                    ));
                }
            }
        }
        if ask.to_user && s.requests.values().filter(|r| r.open && r.is_user_question()).count() >= MAX_USER_QUESTIONS {
            return Err(format!(
                "the user already has {MAX_USER_QUESTIONS} open questions from this graph; decide yourself or end your turn"
            ));
        }
        let content = question_text(&ask);
        let id = s.new_request_with(Party::Node(node), to.unwrap_or(0), content.clone(), parent, Some(ask));
        let to_name = to.map_or_else(|| USER_NAME.to_string(), |t| s.name(t));
        let meta = LogMeta { turn_req: parent, ..LogMeta::message(id, to_name.clone()) };
        s.log_with(node, LogKind::SendOut, format!("→ {to_name} (req {id}): {content}"), meta);
        s.refresh_status(node);
        drop(s);
        self.bump();
        let note = match parent {
            None => "You are not handling an open request, so this is a separate question. The answer arrives as a new turn."
                .to_string(),
            Some(_) if !blocking => format!(
                "Keep working with your default \"{}\". You get a new turn only if the user chooses something else before you finish.",
                args["default"].as_str().unwrap_or_default().trim()
            ),
            Some(p) => format!(
                "Request {p} stays open. End your turn now: the answer arrives as a new turn. Do not answer request {p} until then."
            ),
        };
        Ok(json!({ "question_id": id, "to": to_label, "blocking": blocking, "request_id": parent, "note": note }))
    }

    /// The user answers question `question` (3, `POST /question/{id}/answer`). The same answer
    /// again succeeds: it went through and only the response was lost.
    pub fn answer_question(&self, question: ReqId, answer: UserAnswer) -> Result<(), AnswerError> {
        if let Some(b) = &self.remote {
            let body = serde_json::to_value(&answer).unwrap_or_default();
            return match b.post_result(&format!("/question/{question}/answer"), body) {
                Ok(_) => Ok(()),
                Err(e) => Err(match e.downcast_ref::<crate::remote::RemoteApiError>() {
                    Some(api) if api.status == 404 => AnswerError::NotFound,
                    Some(api) if api.status == 409 => {
                        AnswerError::Closed { reason: api.message.clone(), outcome: None }
                    }
                    Some(api) if api.status == 400 => AnswerError::Invalid(api.message.clone()),
                    _ => AnswerError::Invalid(format!("{e:#}")),
                }),
            };
        }
        let mut s = self.lock();
        let q = s.requests.get(&question).filter(|q| q.is_user_question()).ok_or(AnswerError::NotFound)?;
        let ask = q.ask.as_ref().ok_or(AnswerError::NotFound)?;
        let outcome = outcome_of(ask, &answer, false)?;
        if !q.open {
            return if same_answer(ask.outcome.as_ref(), &outcome) {
                Ok(())
            } else {
                Err(AnswerError::Closed { reason: closed_reason(ask.outcome.as_ref()), outcome: ask.outcome.clone() })
            };
        }
        let asker = match q.from {
            Party::Node(n) => n,
            Party::User => 0,
        };
        s.restart_counts_for_user(asker);
        s.give_answer(question, outcome);
        drop(s);
        self.bump();
        Ok(())
    }

    /// A message the user wrote in `node`'s chat (4.6): the answer to its open questions, or a
    /// new request. Only the chat box comes here; every other way of sending makes a new request
    /// ([`Self::user_message`]).
    pub fn chat_message(&self, node: u64, text: String, intent: MessageIntent) -> anyhow::Result<ChatReceipt> {
        if let Some(b) = &self.remote {
            let mut body = json!({ "content": text });
            match &intent {
                MessageIntent::Auto => {}
                MessageIntent::AnswerTo(ids) => body["answer_to"] = json!(ids),
                MessageIntent::NewRequest => body["new_request"] = json!(true),
            }
            return match b.post_result(&format!("/node/{node}/message"), body) {
                Ok(v) => Ok(serde_json::from_value(v)?),
                // Only the closed-question words make it `QuestionClosed`: another 409 is said
                // as the backend put it, and the text stays.
                Err(e) => match (e.downcast_ref::<crate::remote::RemoteApiError>(), &intent) {
                    (Some(api), MessageIntent::AnswerTo(ids)) if api.status == 409 => {
                        match QuestionClosed::from_message(&api.message, ids.first().copied().unwrap_or(0)) {
                            Some(closed) => Err(closed.into()),
                            None => Err(e),
                        }
                    }
                    _ => Err(e),
                },
            };
        }
        let targets = {
            let s = self.lock();
            match &intent {
                MessageIntent::NewRequest => Vec::new(),
                MessageIntent::Auto => s.chat_targets(node),
                MessageIntent::AnswerTo(ids) => {
                    anyhow::ensure!(!ids.is_empty(), "답할 질문을 골라 주세요");
                    ids.clone()
                }
            }
        };
        if targets.is_empty() {
            let receipt = self.user_message(node, text)?;
            return Ok(ChatReceipt { request_id: receipt.request_id, queued: receipt.queued, answered: Vec::new() });
        }
        anyhow::ensure!(!text.trim().is_empty(), "메시지를 입력해 주세요");
        let mut s = self.lock();
        let answer = AskOutcome::Answered { choice: None, text: Some(text.trim().to_string()), chat: true };
        let mut open = Vec::new();
        for &id in &targets {
            let q = s
                .requests
                .get(&id)
                .filter(|q| q.is_user_question() && q.from == Party::Node(node))
                .ok_or_else(|| anyhow::anyhow!("이 에이전트의 질문이 아니에요 (#{id})"))?;
            let outcome = q.ask.as_ref().and_then(|a| a.outcome.as_ref());
            if q.open {
                open.push(id);
            } else if !same_answer(outcome, &answer) {
                return Err(
                    QuestionClosed { question: id, reason: closed_reason(outcome), outcome: outcome.cloned() }.into()
                );
            }
        }
        let st = s.nodes.get(&node).ok_or_else(|| anyhow::anyhow!("대상 에이전트의 실행 상태가 없어요"))?;
        let queued = s.paused || st.status == super::Status::Running || st.active.is_some() || !st.inbox.is_empty();
        if !open.is_empty() {
            s.restart_counts_for_user(node);
        }
        for &id in &open {
            s.give_answer(id, answer.clone());
        }
        drop(s);
        self.bump();
        Ok(ChatReceipt { request_id: targets[0], queued, answered: targets })
    }
}
