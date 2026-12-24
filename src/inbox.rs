//! The inbox (docs/ask-user-spec.md 3, 4.1–4.5, 5): what `GET /api/inbox` answers, shared by
//! the backend that builds it and the screens that read it, and the plain-text rules for what
//! agents write.
#![allow(dead_code)]

use crate::runtime::Ask;
use serde::{Deserialize, Serialize};

pub mod cards;
pub mod view;

/// Replies kept per graph (spec 3: "그래프마다 최근 20개").
pub const REPLIES_PER_GRAPH: usize = 20;
/// The list has the start of a reply; `GET /api/g/{graph}/request/{id}` the whole of it.
pub const PREVIEW_CHARS: usize = 200;
/// Names as screens show them (spec 5.2).
pub const NAME_CHARS: usize = 40;

/// `GET /api/inbox`: the questions and recent replies of every graph of a backend, loaded or not.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InboxResponse {
    /// Goes up whenever a question or a reply in here changes, and only then. `/api/graphs`
    /// has it too, so a screen asks for this list again only when it moved.
    pub inbox_rev: u64,
    /// When the backend started: a new backend starts its `inbox_rev` again.
    pub started_ms: i64,
    /// Open questions to the user, blocking ones and default ones, oldest first.
    pub questions: Vec<InboxQuestion>,
    /// Answers to the user's requests and questions closed with their default, newest first.
    pub replies: Vec<InboxReply>,
    /// The usage-limit blocks as `/api/graphs` has them (quota-routing spec 2.4, 5.5), as of
    /// this answer: they change without `inbox_rev`, so `/api/graphs` stays the live source.
    /// Empty from an older backend.
    #[serde(default)]
    pub blocks: Vec<serde_json::Value>,
}

/// An open question an agent asked the user (spec 3 "질문 하나").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InboxQuestion {
    pub graph: String,
    pub graph_name: String,
    /// The question's request id: `POST /api/g/{graph}/question/{id}/answer` answers it.
    pub id: u64,
    /// The agent that asks, and its name.
    pub node: u64,
    pub name: String,
    pub created_ms: i64,
    pub ask: Ask,
    /// The agent waits for it (no default to go on with).
    pub blocking: bool,
    /// The request the agent was handling when it asked; none for a separate question.
    pub parent: Option<u64>,
    pub path: QuestionPath,
    /// A request above the one asked about is closed already (deadline, stop): an answer only
    /// lets this agent go on (spec 4.2).
    pub upstream_closed: bool,
    /// The asking agent waits for a usage limit that resets then.
    pub limit_until_ms: Option<i64>,
    /// Its graph is paused: an answer is delivered when it goes on (spec 4.3).
    pub paused: bool,
}

/// How the question came about: the first line of the user's request it started from, and the
/// agents that request went through down to the one that asks (spec 4.2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuestionPath {
    /// `None` when the work didn't start from a request of the user.
    pub first_line: Option<String>,
    pub agents: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyKind {
    /// An agent's answer to a request the user sent.
    #[default]
    Reply,
    /// A default question that closed with its default (`기본값으로 정함`).
    Default,
}

/// A reply in the inbox (spec 3 "답장", 4.5).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InboxReply {
    pub graph: String,
    pub graph_name: String,
    /// The request id: the read marks and `GET /api/g/{graph}/request/{id}` use it.
    pub id: u64,
    /// The agent that answered (or asked, for a default).
    pub node: u64,
    pub name: String,
    pub finished_ms: i64,
    pub kind: ReplyKind,
    /// The first `PREVIEW_CHARS` characters of the reply.
    pub preview: String,
    /// The reply is longer than `preview`.
    pub truncated: bool,
    /// For `Default`: the question, with the default it closed with.
    pub ask: Option<Ask>,
    /// What was asked for, as [`crate::runtime::title_of`] has it, and the first line of the reply
    /// (phone-screens spec 2.5). An older backend sends none of these.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first: Option<String>,
    /// When it was asked for.
    pub created_ms: i64,
    /// The requests that came of it, and how many other agents they went to.
    #[serde(skip_serializing_if = "is_zero")]
    pub jobs: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub agents: usize,
    /// The first three of those agents. Only of a graph that is open: a screen has no list of the
    /// names of another.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<u64>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// `GET /api/g/{graph}/request/{id}`: a request with its whole reply. 404 once it is pruned.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestText {
    pub id: u64,
    pub content: String,
    pub reply: Option<String>,
    pub ask: Option<Ask>,
    /// The user's words that joined it while its agent worked on it (steer spec 3).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Whether `c` is left out of text an agent wrote: control characters but the line break,
/// characters that change the writing direction, and zero-width ones (spec 5.2).
fn hidden(c: char) -> bool {
    (c.is_control() && c != '\n')
        || matches!(c,
            '\u{200B}'..='\u{200F}' // zero-width space, joiners, direction marks
            | '\u{202A}'..='\u{202E}' // direction embeddings and overrides
            | '\u{2060}'..='\u{2064}' // word joiner, invisible operators
            | '\u{2066}'..='\u{2069}' // direction isolates
            | '\u{061C}' // Arabic letter mark
            | '\u{FEFF}' // zero-width no-break space
            | '\u{180E}' // Mongolian vowel separator
        )
}

/// Text an agent wrote, as screens show it: line breaks stay; markdown and addresses stay as
/// they were written, for screens show them as plain text (spec 5.2).
pub fn plain_text(text: &str) -> String {
    text.replace("\r\n", "\n").chars().filter(|c| !hidden(*c)).collect()
}

/// A name an agent or the user gave, as screens show it: on one line, at most `NAME_CHARS`.
pub fn display_name(name: &str) -> String {
    let flat: String = plain_text(name).split_whitespace().collect::<Vec<_>>().join(" ");
    shorten(&flat, NAME_CHARS)
}

/// A name made one an agent or group can have: on one line, nothing hidden, at most `max`
/// characters, no `…` (spec 5.2).
pub fn clean_name(name: &str, max: usize) -> String {
    let flat = plain_text(name).split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(max).collect::<String>().trim().to_string()
}

/// `text` cut to `max` characters with `…` when it is longer.
pub fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Why a name can't be given to an agent or group, beyond the graph's own rules (spec 5.2).
pub fn name_problem(name: &str) -> Option<String> {
    if name.contains('\n') || name.contains('\r') {
        return Some("이름에는 줄바꿈을 넣을 수 없어요".into());
    }
    if name.chars().any(hidden) {
        return Some("이름에 보이지 않는 문자나 글 방향을 바꾸는 문자가 있어요".into());
    }
    if name.trim().chars().count() > NAME_CHARS {
        return Some(format!("이름은 {NAME_CHARS}자까지예요"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stage 2 test 4: control and direction characters go; markdown and addresses come through
    /// as they were written; names are one line of at most 40 characters.
    #[test]
    fn hidden_characters_go_and_markdown_and_addresses_stay() {
        let written =
            "**굵게** [누르기](https://example.com/x?a=1)\r\n`코드`\t끝\u{202E}txt.exe\u{2066}\u{200B}\u{7}\u{1b}[31m";
        assert_eq!(plain_text(written), "**굵게** [누르기](https://example.com/x?a=1)\n`코드`끝txt.exe[31m");
        assert_eq!(plain_text("줄\n바꿈은\n\n남아요"), "줄\n바꿈은\n\n남아요");
        for c in [
            '\u{200B}', '\u{200D}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202E}', '\u{2066}', '\u{2069}', '\u{061C}',
            '\u{FEFF}', '\u{2060}', '\u{0}', '\u{7f}', '\u{85}',
        ] {
            assert_eq!(plain_text(&format!("a{c}b")), "ab", "{:?}", c);
        }
        assert_eq!(display_name("dev\n\u{202E}ui  팀"), "dev ui 팀");
        let long = "가".repeat(50);
        assert_eq!(display_name(&long).chars().count(), NAME_CHARS);
        assert!(display_name(&long).ends_with('…'));
        assert_eq!(display_name(&"가".repeat(40)), "가".repeat(40));
        assert_eq!(clean_name(" a\u{202E}b \n c ", 36), "ab c");
        assert_eq!(clean_name(&"n".repeat(50), 36), "n".repeat(36));
    }

    /// Spec 5.2: what a new or changed name may not have.
    #[test]
    fn a_name_is_one_line_without_hidden_characters_and_at_most_forty() {
        assert_eq!(name_problem("dev-ui"), None);
        assert_eq!(name_problem(&"n".repeat(40)), None);
        assert_eq!(name_problem(&"n".repeat(41)).unwrap(), "이름은 40자까지예요");
        assert_eq!(name_problem("a\nb").unwrap(), "이름에는 줄바꿈을 넣을 수 없어요");
        assert!(name_problem("a\u{202E}b").unwrap().contains("보이지 않는 문자"));
        assert!(name_problem("a\u{200B}b").is_some());
    }
}
