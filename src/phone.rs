//! Using Wovi from a phone (docs/mobile-spec.md 4, 5): the connected devices, the codes that
//! connect them, and the way in through Tailscale Serve. No HTTP here: `remote` calls this.

mod code;
mod limits;
#[cfg(test)]
mod limits_tests;
mod link;
mod public;
mod store;
mod tailscale;
mod timing;

use serde::{Deserialize, Serialize};

#[allow(unused_imports)] // the HTTP side takes these three
pub use limits::limits;
#[allow(unused_imports)]
pub use link::{CodeError, HelloError, NotSaved, PairError, Paired, PhoneLink, Refusal, new_token};
#[allow(unused_imports)]
pub use timing::PortStep;

/// Which of two answers is newer, whatever order they were asked for or came in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stamp {
    /// The backend's start: nothing is said about answers of different ones.
    pub boot: u64,
    pub at: u64,
}

impl Stamp {
    pub fn before(self, other: Self) -> bool {
        self.boot == other.boot && self.at < other.at
    }
}

/// What `/api/phone` answers (spec 4.7), and what the app's card shows. Every call that changes
/// something answers with it too. Never a token, its hash or a code.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhoneStatus {
    pub stamp: Stamp,
    pub enabled: bool,
    pub link: Link,
    /// Why the state couldn't be read, in one line: only with [`Link::Unknown`].
    pub reason: Option<String>,
    /// Where the phone opens Wovi, e.g. `https://pc.tail1234.ts.net`.
    pub url: Option<String>,
    /// This computer's name on the tailnet (`{이름}`), which HTTPS makes public.
    pub name: Option<String>,
    /// The command the user is to run now: to open the way, to move it to the new port, or to make
    /// it private again. With [`Link::Public`] and neither this nor `look_command`, it isn't seen to
    /// be public now, and waits to be seen private twice.
    pub command: Option<String>,
    /// Shows what makes it public, where that is not ours to change.
    pub look_command: Option<String>,
    /// Closes the way: there while the phone link is off and the way is still open.
    pub close_command: Option<String>,
    /// The other paths on our HTTPS port: their apps can read what the phone keeps.
    pub other_paths: Vec<String>,
    /// The newest first.
    pub devices: Vec<PhoneDevice>,
    /// `phone.json` couldn't be read: it starts over with no devices.
    pub list_lost: bool,
    /// Every phone has to be connected again.
    pub address_changed: bool,
    pub code: CodeState,
    pub unsaved: Option<Unsaved>,
}

/// How far the way in is (spec 5.2, 5.4, 5.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    /// Tailscale is being looked at for the first time.
    #[default]
    Checking,
    /// The phone port isn't open yet.
    OpeningPort,
    /// No `tailscale` on this computer.
    Missing,
    Stopped,
    LoggedOut,
    NeedsApproval,
    Starting,
    /// A guess: the command can be run all the same.
    HttpsOff,
    NoRoute,
    /// The way leads to a port that was ours before.
    PortMoved,
    /// 443, 8443 and 10443 are all someone else's.
    NoRoom,
    /// Open to the internet: every request is refused.
    Public,
    Ready,
    /// Also a state only a newer backend knows.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhoneDevice {
    /// 16 hex digits, not a secret. Text: a page's numbers don't hold 64 bits.
    pub id: String,
    pub name: String,
    pub created_ms: i64,
    pub last_used_ms: i64,
}

/// The code a phone connects with, without the code itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeState {
    /// Never made, used, over its time, or taken back.
    #[default]
    None,
    Waiting,
    /// Gone after too many wrong tries.
    TooManyTries,
}

/// Done, but not in the file: a restart would undo it. The same call again saves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unsaved {
    TurnedOff,
    Disconnected,
}

/// What `POST /api/phone/code` answers: the only time the code is given.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewCode {
    /// Counts with [`PhoneStatus::stamp`].
    #[serde(default)]
    pub stamp: Stamp,
    /// As it is read out: `K7QM-3XWD`.
    pub code: String,
    /// What the QR has: the address with the code behind `#`.
    pub url: String,
    pub expires_in_ms: u64,
}

impl std::fmt::Debug for NewCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewCode").field("expires_in_ms", &self.expires_in_ms).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_from_another_version_is_still_read() {
        let read = |json: &str| serde_json::from_str::<PhoneStatus>(json).unwrap();
        assert_eq!(read("{}"), PhoneStatus::default());
        assert_eq!(read(r#"{"link":"port_moved","new":1}"#).link, Link::PortMoved);
        assert_eq!(read(r#"{"link":"something_new"}"#).link, Link::Unknown);
    }

    #[test]
    fn a_new_code_is_not_in_its_debug_text() {
        let new = NewCode {
            stamp: Stamp::default(),
            code: "K7QM-3XWD".into(),
            url: "https://pc/#pair=K7QM3XWD".into(),
            expires_in_ms: 1,
        };
        let text = format!("{new:?}");
        assert!(!text.contains("K7QM") && !text.contains("3XWD"), "{text}");
    }
}
