//! What each session was told about drawings (docs/drawing-spec.md 6): that the app draws, once,
//! where the system prompt is read only when the session begins; and why a block of the turn before wasn't
//! drawn. Both go in front of the turn's message, and neither shows in the chat.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::log_fold::{Piece, log_pieces, normalize_body, reply_body};
use super::{LogEntry, LogKind, NodeState, USER_NAME};
use crate::drawing::guide;

/// How many failed drawings in a row a session is told of.
const MAX_PROBLEMS: u32 = 3;

/// What one session was told. Saved with it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrawingTold {
    /// Which guide it was given ([`guide::VERSION`]); 0 for one that began before there was any.
    pub version: u32,
    /// How many problems it was told of since it last drew without one.
    pub problems: u32,
    /// Whether it was told that Mermaid's other diagrams stay code.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub other: bool,
    /// What its next turn is told of its last one. Dropped by a restart.
    #[serde(skip)]
    next: Option<Next>,
}

#[derive(Clone, Debug, PartialEq)]
enum Next {
    /// Why a block wasn't drawn.
    Problem(guide::Problem),
    /// It wrote a diagram that is no flowchart.
    Other,
}

/// What a turn's message starts with about drawings.
#[derive(Debug, PartialEq)]
pub(super) enum DrawingNote {
    /// Only for a session that doesn't read the system prompt every turn.
    Guide(String),
    LastTurn(String),
}

impl DrawingTold {
    pub fn is_empty(&self) -> bool {
        (self.version, self.problems) == (0, 0)
    }

    /// What the session's next turn is told, and takes it as told. `first`: the session begins, so
    /// its system prompt has the hint.
    fn next_note(&mut self, first: bool, nonce: &str) -> Option<DrawingNote> {
        if first || !guide::is_enough(self.version) {
            *self = Self { version: guide::VERSION, ..Self::default() };
            return (!first).then(|| DrawingNote::Guide(guide::hint_note(nonce)));
        }
        Some(DrawingNote::LastTurn(match self.next.take()? {
            Next::Problem(problem) => {
                self.problems += 1;
                guide::problem_note(&problem, nonce)
            }
            Next::Other => {
                self.other = true;
                guide::other_note(nonce)
            }
        }))
    }

    /// After a turn that ended well, with the texts it wrote.
    fn turn_ended<'a>(&mut self, texts: impl Iterator<Item = &'a str>) {
        let (mut drawn, mut problem, mut other) = (false, None, false);
        for text in texts {
            let checked = guide::check(text);
            drawn |= checked.drawn;
            problem = problem.or(checked.problem);
            other |= checked.other;
        }
        if problem.is_none() && drawn {
            self.problems = 0;
        }
        let problem = problem.filter(|_| self.problems < MAX_PROBLEMS).map(Next::Problem);
        self.next = problem.or((other && !self.other).then_some(Next::Other));
    }
}

/// The texts turn `turn` wrote that the chat may draw in (spec 1.4), in order and each once: its
/// answer, and what it sent. `log` starts with the turn.
fn written(log: &[LogEntry], turn: u64) -> Vec<&str> {
    let mut texts = Vec::new();
    for piece in log_pieces(log) {
        match piece {
            // The texts between the steps are not drawn.
            Piece::Steps(_) => {}
            Piece::Texts(all) => texts.extend(all.iter().map(|i| (&log[*i], log[*i].text.as_str()))),
            Piece::Line(i) => {
                let e = &log[i];
                // A question to the user is shown in the chat as it is written.
                let sent = e.kind == LogKind::SendOut && e.peer.as_deref() != Some(USER_NAME);
                if sent || e.kind == LogKind::ReplyOut {
                    texts.push((e, reply_body(e)));
                }
            }
        }
    }
    let mut seen = HashSet::new();
    texts
        .into_iter()
        .filter(|(e, text)| e.turn_id == Some(turn) && seen.insert(normalize_body(text)))
        .map(|(_, text)| text)
        .collect()
}

impl NodeState {
    /// What the turn about to start is told about drawings, and marks it told.
    pub(super) fn drawing_note(&mut self, nonce: &str) -> Option<DrawingNote> {
        // As for the peers: a stand-in run's session knows what it was told itself.
        let (told, first) = match self.standin.as_mut() {
            Some(st) => (&mut st.drawing, st.session_id.is_none()),
            None => (&mut self.drawing, !self.first_turn_done),
        };
        let before = told.clone();
        let note = told.next_note(first, nonce)?;
        self.drawing_before = Some(before);
        Some(note)
    }

    /// The running turn's (or the one that just ended): its stand-in run's, or its own. `None`
    /// once that run is over.
    fn turn_drawing(&mut self) -> Option<&mut DrawingTold> {
        if self.turn_run().is_some() {
            return self.turn_run_mut().map(|run| &mut run.drawing);
        }
        (!self.turn_standin).then_some(&mut self.drawing)
    }

    /// The turn may never have read its note: the next one is told it again.
    pub(super) fn drawing_untold(&mut self, before: DrawingTold) {
        if let Some(told) = self.turn_drawing() {
            *told = before;
        }
    }

    /// Looks for drawings that failed in what turn `turn` wrote, once it ended well and its log
    /// lines are all there.
    pub(super) fn check_drawings(&mut self, turn: u64) {
        let Some(start) = self.log.iter().position(|e| e.turn_id == Some(turn)) else { return };
        let Some(mut told) = self.turn_drawing().map(std::mem::take) else { return };
        told.turn_ended(written(&self.log[start..], turn).into_iter());
        if let Some(place) = self.turn_drawing() {
            *place = told;
        }
    }
}
