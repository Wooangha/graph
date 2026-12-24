//! One [`PhoneCard`] for each computer this window has shown, so that nothing of one is ever taken
//! for another's: not its state or its code, not an answer that comes late, and not a command that
//! waits its turn. What is sent carries the card it is for and the backend it goes to.

use std::collections::HashMap;
use std::time::Instant;

use super::{Answer, Command, Pairing, PhoneCard};
use crate::client::Backend;
use crate::editor::toast::{Severity, ToastSpec};
use crate::machines::MachineId;

/// Which computer a card is about, in the words the card needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) struct Place {
    /// What the user calls it; `None` for this PC.
    pub name: Option<String>,
    /// The backend's system, as [`std::env::consts::OS`] has it. Empty: not known.
    pub os: String,
    /// Where its backend keeps the access token.
    pub token: String,
    /// The app can open a terminal there.
    pub terminal: bool,
    /// It is the one the window shows.
    pub on_screen: bool,
}

impl Place {
    /// `이 PC`, or what the app calls any other.
    pub(super) fn pc(&self) -> &'static str {
        if self.name.is_some() { "원격 PC" } else { "이 PC" }
    }

    /// Its own name, where it matters most which one it is.
    pub(super) fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("이 PC")
    }

    /// A toast is seen whatever is on screen by then, so it says whose it is.
    fn names(&self, card: u64, mut toast: ToastSpec) -> ToastSpec {
        if self.name.is_some() || !self.on_screen {
            toast.message = format!("{}: {}", self.name(), toast.message);
        }
        toast.key = toast.key.map(|key| format!("{key}-{card}"));
        toast
    }
}

/// One request to a backend.
pub(in crate::editor) struct Call {
    pub(super) card: u64,
    pub(super) command: Command,
    shown: bool,
    backend: Backend,
}

impl Call {
    /// Waits for the backend: not for the screen's thread.
    pub(super) fn run(&self) -> anyhow::Result<Answer> {
        let backend = &self.backend;
        match &self.command {
            Command::Poll => backend.phone_status(self.shown, false).map(Answer::Status),
            Command::Again | Command::Install | Command::Terminal => {
                backend.phone_status(true, true).map(Answer::Status)
            }
            Command::Enable(on) => backend.phone_enable(*on).map(Answer::Status),
            Command::SaveAgain => backend.phone_save_again().map(Answer::Status),
            Command::NewCode => backend.phone_code().map(Answer::Code),
            Command::DropCode => backend.phone_drop_code().map(Answer::Status),
            Command::Disconnect(id) => backend.phone_disconnect(id).map(Answer::Status),
        }
    }
}

fn same(a: &Backend, b: &Backend) -> bool {
    (a.info.port, &a.info.token) == (b.info.port, &b.info.token)
}

#[derive(Default)]
pub(in crate::editor) struct Phones {
    cards: HashMap<u64, PhoneCard>,
    /// Whose card is whose. One that isn't here any more only ends what it began.
    of: HashMap<MachineId, u64>,
    last: u64,
    /// The one the user looks at.
    open: Option<u64>,
}

impl Phones {
    pub(super) fn card(&self, machine: &MachineId) -> Option<(u64, &PhoneCard)> {
        let id = *self.of.get(machine)?;
        Some((id, self.cards.get(&id)?))
    }

    /// The card with this number, while it is some computer's.
    pub(super) fn card_mut(&mut self, id: u64) -> Option<&mut PhoneCard> {
        self.of.values().any(|of| *of == id).then(|| self.cards.get_mut(&id))?
    }

    pub(super) fn knows(&self, machine: &MachineId) -> bool {
        self.of.contains_key(machine)
    }

    /// How `machine` is reached now. `None`: it isn't.
    pub(super) fn reach(&mut self, machine: &MachineId, place: Place, backend: Option<Backend>) -> u64 {
        let id = *self.of.entry(machine.clone()).or_insert_with(|| {
            self.last += 1;
            self.last
        });
        let card = self.cards.entry(id).or_default();
        card.id = id;
        // Of the others only this PC goes on being asked, as nothing between them holds that up.
        card.asks = place.on_screen || place.name.is_none();
        card.place = place;
        card.connected = backend.is_some();
        if !card.connected {
            // It doesn't come back with the connection: see `owes_drop`.
            card.pairing = None;
        }
        if let Some(backend) = backend
            && card.backend.as_ref().is_none_or(|old| !same(old, &backend))
        {
            // Another one may answer there now.
            card.unread = None;
            card.asked_at = None;
            card.backend = Some(backend);
        }
        id
    }

    /// The user looks at the card of `machine`, or at none. The code on the one they leave is
    /// dropped where it was made.
    pub(super) fn look(&mut self, machine: Option<&MachineId>) -> Option<Call> {
        let open = machine.and_then(|m| self.of.get(m).copied());
        if open == self.open {
            return None;
        }
        let left = std::mem::replace(&mut self.open, open);
        if let Some(card) = open.and_then(|id| self.cards.get_mut(&id)) {
            card.shown = true;
            card.asked_at = None;
        }
        let id = left?;
        let card = self.cards.get_mut(&id)?;
        card.shown = false;
        card.error = None;
        card.expired = false;
        card.pairing.is_some().then(|| self.send(id, Command::DropCode))?
    }

    /// What is due on the card of `machine`, and whether it is to be drawn again.
    pub(super) fn tick(&mut self, machine: &MachineId, now: Instant) -> (Vec<Call>, bool) {
        let mut calls = Vec::new();
        let Some(&id) = self.of.get(machine) else { return (calls, false) };
        if let Some(card) = self.cards.get(&id).filter(|card| card.poll_due(now)) {
            // The answer to either says how things are.
            let command = if card.owes_drop(now) { Command::DropCode } else { Command::Poll };
            if card.asks || command == Command::DropCode {
                calls.extend(self.send(id, command));
            }
        }
        let Some(card) = self.cards.get_mut(&id) else { return (calls, false) };
        let Some(left) = card.pairing.as_ref().map(Pairing::left) else { return (calls, false) };
        if left.is_zero() {
            calls.extend(self.send(id, Command::DropCode));
            if let Some(card) = self.cards.get_mut(&id) {
                card.expired = true;
            }
            return (calls, true);
        }
        let ticked = card.second != left.as_secs();
        card.second = left.as_secs();
        (calls, ticked)
    }

    /// `command` for the card it was pressed on. `None`: it waits its turn there, or is dropped.
    pub(super) fn send(&mut self, id: u64, command: Command) -> Option<Call> {
        let card = self.cards.get_mut(&id).filter(|card| card.backend.is_some())?;
        card.take(&command).then(|| self.launch(id, command))?
    }

    /// `command` goes out now: it was just pressed, or it was its turn.
    fn launch(&mut self, id: u64, command: Command) -> Option<Call> {
        let card = self.cards.get_mut(&id)?;
        let backend = card.backend.clone()?;
        card.start(&command);
        Some(Call { card: id, command, shown: card.shown, backend })
    }

    /// Takes in what came back. Returns what to tell the user, and what goes out next.
    pub(super) fn finish(&mut self, call: &Call, answer: anyhow::Result<Answer>) -> (Vec<ToastSpec>, Option<Call>) {
        let id = call.card;
        let Some(card) = self.cards.get_mut(&id) else { return Default::default() };
        // Reached another way by now: what it said was true of before.
        let late = card.backend.as_ref().is_none_or(|now| !same(now, &call.backend));
        let (news, next) = card.finish(&call.command, answer, late);
        let news = news.into_iter().map(|toast| card.place.names(id, toast)).collect();
        let next = next.and_then(|command| self.launch(id, command));
        if !self.of.values().any(|of| *of == id) && self.cards.get(&id).is_some_and(|card| !card.busy()) {
            self.cards.remove(&id);
        }
        (news, next)
    }

    /// The connection to `machine` is given up: by the user, or as the name is to mean another
    /// computer. What was pressed ends with the old backend, never with what comes after it.
    /// Returns that backend if it may still hold a code that was on the card.
    pub(super) fn forget(&mut self, machine: &MachineId) -> Option<Backend> {
        let id = self.of.remove(machine)?;
        if self.open == Some(id) {
            self.open = None;
        }
        let card = self.cards.get_mut(&id)?;
        card.shown = false;
        card.pairing = None;
        let backend = card.backend.clone().filter(|_| card.connected && card.owes_drop(Instant::now()));
        if !card.busy() {
            self.cards.remove(&id);
        }
        backend
    }
}

/// [끊기] on a toast of a computer that isn't connected any more.
pub(super) fn gone() -> ToastSpec {
    let said = "그 PC와 연결이 끊겨서 휴대폰을 끊지 못했어요. 다시 연결한 뒤 설정의 휴대폰에서 보기에서 끊어 주세요";
    ToastSpec::new(Severity::Error, said)
}
