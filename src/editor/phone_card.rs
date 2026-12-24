//! 휴대폰에서 보기 (docs/mobile-spec.md 6): the phone link of the computer on screen.
//! What the card says comes from [`PhoneStatus`] and [`Place`] alone, so every state can be tested
//! and seen without a backend: `WOVI_PHONE_PREVIEW=<state>` in a debug build shows one of
//! [`example`], and `remote-<state>` the same of another computer.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, FocusHandle, FontWeight, SharedString, div, prelude::*, px, relative, rgb,
};
use qrcodegen::{QrCode, QrCodeEcc};

use super::components::{OneLine, card, copy_button, ghost, section_label};
use super::machines_ui::MachineConn;
use super::remote_panel::mono_box;
use super::theme::{AMBER, FAINT, GREEN, MONO, MUTED, RED, TEXT};
use super::toast::{Severity, ToastAction, ToastSpec};
use super::update_check::card_button;
use super::{GraphEditor, OverviewTab};
use crate::client::{Backend, PHONE_TOO_OLD};
use crate::machines::MachineId;
use crate::phone::{CodeState, Link, NewCode, PhoneStatus, Stamp, Unsaved};

#[path = "phone_card_computers.rs"]
mod computers;
pub(super) use computers::Phones;
use computers::{Call, Place};

const DOWNLOAD: &str = "https://tailscale.com/download";
const MAX_DEVICES: usize = 10;
/// How often the backend is asked while the card is on screen, and otherwise: then only for what
/// the user has to be told.
const ASK_EVERY: Duration = Duration::from_secs(3);
const ASK_HIDDEN_EVERY: Duration = Duration::from_secs(60);
/// The least the QR code is wide, and the empty edge around it in modules.
const QR_SIDE: i32 = 200;
const QR_EDGE: i32 = 4;

/// Each of them a title and what it says.
fn help(place: &Place) -> [(&'static str, String); 5] {
    let there = place.name.is_some();
    let away = if there { "원격 PC에 연결할 수 없으면" } else { "PC에 갈 수 없으면" };
    let token = &place.token;
    [
        (
            "휴대폰을 잃어버렸을 때",
            format!("여기서 그 기기를 끊어 주세요. {away} Tailscale 관리 화면에서 그 휴대폰을 빼 주세요. 끊은 뒤에도 그 기기가 넣은 대기 메시지는 남아서 실행돼요. 에이전트의 대화와 대기 메시지에 내가 보내지 않은 말이 있으면 모두 중지하고, 그 메시지를 취소하고, 접속 토큰을 새로 만든 뒤에 모르는 기기를 끊어 주세요. 확실하지 않으면 모두 끊어 주세요. Tailscale의 Serve 설정과 에이전트가 한 일도 살펴 주세요"),
        ),
        (
            "끊기로 되돌릴 수 없는 일",
            "끊기는 앞으로의 접속만 막아요. 그 휴대폰으로 이미 한 일은 되돌리지 않아요".into(),
        ),
        (
            "접속 토큰을 새로 만들기",
            if there {
                format!("원격 PC의 {token} 파일을 지우고, 위의 '원격 백엔드 종료'를 누른 뒤 다시 연결해 주세요. 웹 콘솔과 다른 PC도 새 토큰으로 다시 연결해야 해요")
            } else {
                format!("백엔드를 종료하고, {token} 파일을 지운 뒤 Wovi를 다시 여세요. 다른 PC와 웹 콘솔은 새 토큰으로 다시 연결해야 해요")
            },
        ),
        (
            "백엔드가 꺼진 동안",
            "Tailscale로 연 길은 백엔드가 꺼져도 남아요. 그때 같은 포트를 쓰는 다른 프로그램이 있으면 tailnet에 열리고, 휴대폰의 연결 정보를 받을 수도 있어요. 오래 쓰지 않을 때는 휴대폰 연결을 끄고 길도 닫아 주세요".into(),
        ),
        if there {
            ("원격 PC 절전", "원격 PC가 절전이면 휴대폰에서 열리지 않아요".into())
        } else {
            ("PC 절전", "PC가 절전이면 휴대폰에서 열리지 않아요".into())
        },
    ]
}

/// What the card's buttons and its timer do. No `Debug`: nothing here should end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Command {
    /// The timer: neither shown nor waited for.
    Poll,
    /// [다시 확인]: has Tailscale read first.
    Again,
    Enable(bool),
    /// [다시 시도]: writes what couldn't be saved. Never turns anything on.
    SaveAgain,
    NewCode,
    DropCode,
    Disconnect(String),
    Install,
    /// [터미널 열기]: the app's own, on the card's computer. Nothing is typed into it.
    Terminal,
}

/// One thing below another on the card.
#[derive(Clone, PartialEq, Eq)]
enum Item {
    Text(String, u32),
    /// With a copy button; the key says which was copied.
    Copy(&'static str, String),
    /// The first is the one to press.
    Buttons(Vec<(&'static str, Command)>),
}

fn text(s: impl Into<String>, color: u32) -> Item {
    Item::Text(s.into(), color)
}

/// What a stop is called: whether it is seen to be public now, or was and waits to be private.
fn public_text(s: &PhoneStatus) -> &'static str {
    if s.command.is_some() || s.look_command.is_some() {
        "이 주소가 공개 인터넷에 열려 있어요. 안전을 위해 휴대폰 연결을 멈췄어요"
    } else {
        "이 주소가 공개 인터넷에 열린 것을 보고 휴대폰 연결을 멈췄어요"
    }
}

/// Always in sight where it is turned on and where a phone is connected.
fn warning(place: &Place) -> String {
    format!("연결한 휴대폰은 에이전트를 통해 {}의 파일을 보고 명령을 실행할 수 있어요", place.name())
}

/// A command, and where it is to be run. On Linux it can take root.
fn command_items(key: &'static str, command: &str, place: &Place) -> Vec<Item> {
    let mut items = vec![Item::Copy(key, command.to_string())];
    if command.starts_with("sudo ") {
        items.push(text(
            format!("비밀번호를 물으면 {}의 계정 비밀번호를 넣어 주세요. 입력해도 화면에는 보이지 않아요", place.pc()),
            FAINT,
        ));
    }
    items
}

/// The state of the way in (spec 6.2), without what is shown for the code and the devices.
/// `pairing`: a code is on the card, so there is nothing to press for one.
fn way_items(s: &PhoneStatus, place: &Place, pairing: bool) -> Vec<Item> {
    let mut items = Vec::new();
    let pc = place.pc();
    let terminal = place.terminal.then_some(("터미널 열기", Command::Terminal));
    if !s.enabled {
        items.push(text("휴대폰에서 에이전트를 보고, 말하고, 질문에 답할 수 있어요", MUTED));
        items.push(text(warning(place), AMBER));
        items.push(Item::Buttons(vec![("켜기", Command::Enable(true))]));
        if let Some(command) = &s.close_command {
            items.push(text(format!("{pc}의 터미널에서 이 명령으로 길도 닫아 주세요"), TEXT));
            items.extend(command_items("phone-close-command", command, place));
            items.push(text("길을 닫지 않으면 이 포트를 쓰는 다른 프로그램이 tailnet에 열려요", AMBER));
            items.extend(terminal.map(|button| Item::Buttons(vec![button])));
        }
        return items;
    }
    let there = place.name.is_some();
    let (said, color) = match s.link {
        Link::Checking => ("Tailscale을 확인하는 중…".into(), MUTED),
        Link::OpeningPort => ("휴대폰 포트를 여는 중이에요…".into(), MUTED),
        Link::Missing => {
            let pc = if there { pc } else { "PC" };
            (
                format!(
                    "밖에서도 안전하게 연결하려면 Tailscale이 필요해요. {pc}와 휴대폰에 설치하고 같은 계정으로 로그인해 주세요"
                ),
                TEXT,
            )
        }
        Link::Stopped if s.command.is_some() => {
            (format!("Tailscale이 꺼져 있어요. {pc}의 터미널에서 이 명령으로 켜 주세요"), TEXT)
        }
        Link::LoggedOut if s.command.is_some() => {
            let said = "Tailscale에 로그인해야 해요";
            (format!("{said}. {pc}의 터미널에서 이 명령을 실행하고, 나오는 주소를 열어 주세요"), TEXT)
        }
        Link::Stopped if there => (format!("{pc}의 Tailscale이 꺼져 있어요. Tailscale을 켜 주세요"), TEXT),
        Link::Stopped => ("Tailscale이 꺼져 있어요. Tailscale을 켜 주세요".into(), TEXT),
        Link::LoggedOut if there => (format!("{pc}에서 Tailscale에 로그인해 주세요"), TEXT),
        Link::LoggedOut => ("Tailscale에 로그인해 주세요".into(), TEXT),
        Link::NeedsApproval => (format!("Tailscale 관리자가 {pc}를 승인해야 해요"), TEXT),
        Link::Starting => ("Tailscale이 켜지는 중이에요…".into(), MUTED),
        Link::HttpsOff | Link::NoRoute => (format!("{pc}의 터미널에서 이 명령을 한 번 실행해 주세요"), TEXT),
        Link::PortMoved => {
            let said = "휴대폰 연결의 포트가 바뀌었어요";
            (format!("{said}. {pc}의 터미널에서 명령을 다시 실행해 주세요"), AMBER)
        }
        Link::NoRoom => ("Tailscale의 443, 8443, 10443이 모두 쓰이고 있어요. 하나를 비워 주세요".into(), TEXT),
        Link::Public => (public_text(s).to_string(), RED),
        Link::Ready => ("준비됐어요".into(), GREEN),
        Link::Unknown => ("Tailscale 상태를 읽지 못했어요".into(), TEXT),
    };
    items.push(text(said, color));
    let other_paths = s.other_paths.join(", ");
    match s.link {
        Link::Public if s.command.is_some() => {
            items.push(text(format!("{pc}의 터미널에서 이 명령으로 공개를 꺼 주세요"), TEXT));
            if !other_paths.is_empty() {
                items.push(text(format!("같은 포트의 {other_paths}도 함께 비공개가 돼요"), AMBER));
            }
        }
        Link::Public => match &s.look_command {
            Some(look) => {
                items.push(text(
                    format!(
                        "Wovi가 바꿀 수 없는 설정이에요. {pc}의 터미널에서 이 명령으로 어디가 열려 있는지 확인해 주세요"
                    ),
                    TEXT,
                ));
                items.extend(command_items("phone-look-command", look, place));
            }
            None => {
                let whose = if there { "원격 PC의 " } else { "" };
                items.push(text(
                    format!("공개가 꺼진 것을 두 번 이어서 확인하면 저절로 다시 열려요. {whose}Tailscale이 꺼져 있으면 켜 주세요"),
                    TEXT,
                ));
                items.push(Item::Buttons(vec![("다시 확인", Command::Again)]));
            }
        },
        Link::Unknown => items.extend(s.reason.as_ref().map(|why| text(why, FAINT))),
        _ => {}
    }
    items.extend(s.command.iter().flat_map(|c| command_items("phone-command", c, place)));
    if matches!(s.link, Link::HttpsOff | Link::NoRoute) {
        let name = s.name.as_ref().map(|name| format!("({name})")).unwrap_or_default();
        items.push(text(format!("{pc}의 이름{name}이 공개 인증서 기록에 남아요"), AMBER));
    }
    if s.link == Link::Ready {
        items.extend(s.url.as_ref().map(|url| Item::Copy("phone-url", url.clone())));
        if !other_paths.is_empty() {
            items.push(text(
                format!("같은 주소에 다른 앱({other_paths})이 있어요. 그 앱이 휴대폰의 연결 정보를 읽을 수 있어요"),
                AMBER,
            ));
        }
        if s.devices.len() >= MAX_DEVICES {
            items.push(text("기기를 10개까지 연결할 수 있어요. 쓰지 않는 기기를 끊어 주세요", AMBER));
        } else if !pairing {
            items.push(Item::Buttons(vec![("휴대폰 연결", Command::NewCode)]));
        }
    }
    let again = ("다시 확인", Command::Again);
    let terminal = terminal.filter(|_| s.command.is_some() || s.look_command.is_some());
    match s.link {
        Link::Missing => items.push(Item::Buttons(vec![("설치 페이지 열기", Command::Install), again])),
        Link::Stopped
        | Link::LoggedOut
        | Link::NeedsApproval
        | Link::HttpsOff
        | Link::NoRoute
        | Link::NoRoom
        | Link::Unknown => items.push(Item::Buttons(terminal.into_iter().chain([again]).collect())),
        // These change by themselves, or with the command.
        Link::Checking | Link::OpeningPort | Link::Starting | Link::PortMoved | Link::Public | Link::Ready => {
            items.extend(terminal.map(|button| Item::Buttons(vec![button])));
        }
    }
    items
}

/// Said for a backend without the phone link.
fn too_old_text(place: &Place) -> String {
    if place.name.is_some() {
        format!("원격 PC의 {PHONE_TOO_OLD}. 위의 '원격 데몬'에서 업데이트해 주세요")
    } else {
        PHONE_TOO_OLD.into()
    }
}

/// Tailscale's page: for another computer that of its system, as the page only knows this one's.
fn download_page(place: &Place) -> String {
    let page = match place.os.as_str() {
        _ if place.name.is_none() => "",
        "linux" => "/linux",
        "macos" => "/mac",
        "windows" => "/windows",
        _ => "",
    };
    format!("{DOWNLOAD}{page}")
}

fn unsaved_text(unsaved: Unsaved) -> &'static str {
    match unsaved {
        Unsaved::TurnedOff => "지금은 껐지만 저장하지 못했어요. 백엔드를 다시 켜면 다시 열릴 수 있어요",
        Unsaved::Disconnected => "지금은 끊었지만 저장하지 못했어요. 백엔드를 다시 켜면 되살아날 수 있어요",
    }
}

/// What went wrong with the list or the file, above everything the user may do next.
fn trouble_items(s: &PhoneStatus) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(unsaved) = s.unsaved {
        items.push(text(unsaved_text(unsaved), RED));
        items.push(Item::Buttons(vec![("다시 시도", Command::SaveAgain)]));
    }
    if s.list_lost {
        items.push(text("연결한 기기 목록을 읽지 못했어요. 다시 연결해 주세요", AMBER));
    }
    if s.address_changed {
        items.push(text("주소가 바뀌었어요. 휴대폰을 다시 연결해 주세요", AMBER));
    }
    items
}

/// `4:32 남음`
fn time_left(left: Duration) -> String {
    let secs = left.as_millis().div_ceil(1000);
    format!("{}:{:02} 남음", secs / 60, secs % 60)
}

/// What the user is told of when `new` came after `old`, in the app and not only on the card.
/// `old` is `None` for the first answer: its devices and a moved port are no news then.
/// `card`: where [끊기] goes.
fn news(card: u64, old: Option<&PhoneStatus>, new: &PhoneStatus) -> Vec<ToastSpec> {
    let is = |s: &PhoneStatus, link| s.enabled && s.link == link;
    let begins = |link| is(new, link) && old.is_none_or(|old| !is(old, link));
    let mut out = Vec::new();
    if begins(Link::Public) {
        out.push(ToastSpec::new(Severity::Error, public_text(new)).with_key("phone-public"));
    }
    if begins(Link::PortMoved) {
        let said = "휴대폰 연결의 포트가 바뀌었어요. 설정의 '휴대폰에서 보기'에서 명령을 다시 실행해 주세요";
        out.push(ToastSpec::new(Severity::Warn, said).with_key("phone-port"));
    }
    if let Some(old) = old {
        for d in new.devices.iter().filter(|d| old.devices.iter().all(|o| o.id != d.id)) {
            let particle = crate::runtime::object_particle(&d.name);
            out.push(
                ToastSpec::new(Severity::Info, format!("{}{particle} 연결했어요", d.name))
                    .with_action("끊기", ToastAction::DisconnectPhone(card, d.id.clone())),
            );
        }
    }
    out
}

/// The code on the card.
struct Pairing {
    new: NewCode,
    ends: Instant,
    /// The dark modules of the QR code, as runs: the row, and from where to where.
    runs: Vec<(i32, i32, i32)>,
    /// Modules on a side, with the edge.
    modules: i32,
}

impl Pairing {
    fn new(new: NewCode) -> Option<Self> {
        let qr = QrCode::encode_text(&new.url, QrCodeEcc::Low).ok()?;
        let ends = Instant::now() + Duration::from_millis(new.expires_in_ms);
        Some(Self { ends, runs: dark_runs(&qr), modules: qr.size() + 2 * QR_EDGE, new })
    }

    fn left(&self) -> Duration {
        self.ends.saturating_duration_since(Instant::now())
    }
}

/// Neighbours in one piece, so that no light shows between them on a screen with a scale like 1.25.
fn dark_runs(qr: &QrCode) -> Vec<(i32, i32, i32)> {
    let mut runs = Vec::new();
    for y in 0..qr.size() {
        let mut from = None;
        // One past the end is light.
        for x in 0..=qr.size() {
            match (qr.get_module(x, y), from) {
                (true, None) => from = Some(x),
                (false, Some(start)) => {
                    runs.push((y, start, x));
                    from = None;
                }
                _ => {}
            }
        }
    }
    runs
}

fn hides_code(command: &Command) -> bool {
    matches!(command, Command::DropCode | Command::Enable(false))
}

#[derive(Default)]
pub(super) struct PhoneCard {
    id: u64,
    place: Place,
    /// The backend it is about: the last one, while there is no connection.
    backend: Option<Backend>,
    connected: bool,
    /// Asked also while nobody looks at the card, for what the user has to be told.
    asks: bool,
    /// The last answer. `None`: none yet.
    status: Option<PhoneStatus>,
    pairing: Option<Pairing>,
    /// The code on the card ran out.
    expired: bool,
    /// What a button started and that isn't answered yet. The others wait in `queue`: none is lost.
    running: Option<Command>,
    queue: VecDeque<Command>,
    /// [끊기] and [끄기] on their way: they wait for nothing that is slow, as nothing in the backend
    /// holds them up either.
    urgent: Vec<Command>,
    /// The timer has asked and waits. Not told apart on the card.
    polling: bool,
    asked_at: Option<Instant>,
    /// Why the last button didn't do it: stays until the next one.
    error: Option<String>,
    /// The last code made there, until it is known to be gone: when it ends, and from when it is.
    made: Option<(Instant, Stamp)>,
    /// Why the backend couldn't be asked: goes with the next answer.
    unread: Option<String>,
    shown: bool,
    /// The second that was drawn last.
    second: u64,
}

/// What the cards of all computers have in common.
#[derive(Default)]
pub(super) struct PhoneUi {
    pub(super) phones: Phones,
    help: bool,
    focus: RefCell<HashMap<SharedString, FocusHandle>>,
}

/// Which example to show instead of asking a backend: debug builds only.
pub(super) fn preview() -> Option<&'static str> {
    static STATE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if !cfg!(debug_assertions) {
        return None;
    }
    STATE.get_or_init(|| std::env::var("WOVI_PHONE_PREVIEW").ok().filter(|s| !s.is_empty())).as_deref()
}

impl PhoneCard {
    /// Takes over an answer, unless there is a newer one. Returns what to tell the user.
    fn answered(&mut self, new: PhoneStatus) -> Vec<ToastSpec> {
        self.unread = None;
        if self.status.as_ref().is_some_and(|s| new.stamp.before(s.stamp)) {
            return Vec::new();
        }
        let news = news(self.id, self.status.as_ref(), &new);
        if self.pairing.as_ref().is_some_and(|p| p.new.stamp.before(new.stamp)) || !new.enabled {
            let connected = self
                .status
                .as_ref()
                .is_some_and(|old| new.devices.iter().any(|d| old.devices.iter().all(|o| o.id != d.id)));
            // Gone there, and not because a phone used it: the time by the backend's clock.
            let ran_out = !connected && new.enabled && new.link == Link::Ready && new.code == CodeState::None;
            if connected || new.code != CodeState::Waiting {
                self.pairing = None;
                self.expired = ran_out;
            }
        }
        if self.made.is_some_and(|(_, made)| new.code != CodeState::Waiting && !new.stamp.before(made)) {
            self.made = None;
        }
        if !new.enabled || new.link != Link::Ready {
            self.expired = false;
        }
        self.status = Some(new);
        news
    }

    /// When the timer is to ask next.
    fn poll_due(&self, now: Instant) -> bool {
        // An older backend has no phone link until it is replaced: then the card asks when it is opened.
        let too_old = self.unread.as_deref() == Some(PHONE_TOO_OLD);
        let every = if self.shown { ASK_EVERY } else { ASK_HIDDEN_EVERY };
        self.connected
            && !self.polling
            && self.running.is_none()
            && self.urgent.is_empty()
            && (self.shown || !too_old)
            && self.asked_at.is_none_or(|at| now.saturating_duration_since(at) >= every)
    }

    /// A code may still be good there that isn't on the card: the backend couldn't be told.
    fn owes_drop(&self, now: Instant) -> bool {
        self.pairing.is_none() && self.made.is_some_and(|(ends, _)| now < ends)
    }

    /// Whether `command` is to be sent now. If not, it waits or is dropped.
    fn take(&mut self, command: &Command) -> bool {
        self.hide_code(command);
        if *command == Command::Poll {
            return !self.polling && self.running.is_none() && self.urgent.is_empty();
        }
        match command {
            // Nothing pressed before may turn it on again, or make a code.
            Command::Enable(false) => self.queue.clear(),
            // Nor off again.
            Command::Enable(true) => self.queue.retain(|c| *c != Command::Enable(false)),
            _ => {}
        }
        if self.is_running(command) || self.queue.contains(command) {
            return false;
        }
        let now = self.can_send(command);
        if !now && *command != Command::Again {
            self.queue.push_back(command.clone());
        }
        now
    }

    /// Off the screen at once, whenever the backend gets to it.
    fn hide_code(&mut self, command: &Command) {
        if hides_code(command) {
            self.pairing = None;
            self.expired = false;
        }
    }

    /// Whether `command` needn't wait for what is under way.
    fn can_send(&self, command: &Command) -> bool {
        // On and off reach the backend one after the other, or the first one could win.
        let is_switch = |c: &Command| matches!(c, Command::Enable(_));
        let switching = self.running.iter().chain(&self.urgent).any(is_switch);
        match command {
            Command::Disconnect(_) => true,
            Command::Enable(false) => !switching,
            _ => self.running.is_none() && !switching,
        }
    }

    fn is_running(&self, command: &Command) -> bool {
        self.running.as_ref() == Some(command) || self.urgent.contains(command)
    }

    /// Something is under way or waits.
    fn busy(&self) -> bool {
        self.running.is_some() || self.polling || !self.urgent.is_empty() || !self.queue.is_empty()
    }

    /// Marks it as sent.
    fn start(&mut self, command: &Command) {
        // One that came in while this waited. That the code ran out stays said.
        if hides_code(command) {
            self.pairing = None;
        }
        match command {
            Command::Poll => self.polling = true,
            Command::Disconnect(_) | Command::Enable(false) => self.urgent.push(command.clone()),
            _ => self.running = Some(command.clone()),
        }
        self.asked_at = Some(Instant::now());
    }

    /// Takes in what came back for `command`. Returns what to tell the user, and what to do next.
    /// `late`: it is from before the backend was reached anew, so it says nothing of now.
    fn finish(
        &mut self,
        command: &Command,
        answer: anyhow::Result<Answer>,
        late: bool,
    ) -> (Vec<ToastSpec>, Option<Command>) {
        match command {
            Command::Poll => self.polling = false,
            Command::Disconnect(_) | Command::Enable(false) => self.urgent.retain(|c| c != command),
            _ => self.running = None,
        }
        let mut news = Vec::new();
        match answer {
            Ok(Answer::Status(status)) => {
                let unsaved = status.unsaved.filter(|_| *command != Command::Poll);
                if !late {
                    news = self.answered(status);
                }
                // [끊기] is on a toast too: then the card may not be there to say what became of it.
                match unsaved {
                    Some(unsaved) if !self.shown => {
                        news.push(ToastSpec::new(Severity::Error, unsaved_text(unsaved)).with_key("phone-unsaved"));
                    }
                    None if matches!(command, Command::Disconnect(_)) => {
                        news.push(ToastSpec::new(Severity::Info, "끊었어요"));
                    }
                    _ => {}
                }
            }
            Ok(Answer::Code(new)) => {
                self.expired = false;
                self.made = Some((Instant::now() + Duration::from_millis(new.expires_in_ms), new.stamp));
                // Turned off or used up meanwhile, or not looked at any more: it is not to be shown.
                let gone = |s: &PhoneStatus| new.stamp.before(s.stamp) && !(s.enabled && s.code == CodeState::Waiting);
                let wanted = self.shown
                    && !late
                    && !self.urgent.contains(&Command::Enable(false))
                    && !self.status.as_ref().is_some_and(gone);
                self.pairing = Pairing::new(new).filter(|_| wanted);
                if self.pairing.is_none() {
                    if wanted {
                        self.error = Some("QR을 만들지 못했어요. 다시 시도해 주세요".into());
                    }
                    // Before a new one that may be waiting to be made.
                    self.queue.push_front(Command::DropCode);
                } else if let Some(status) = &mut self.status {
                    status.code = CodeState::Waiting;
                }
            }
            Err(e) if *command == Command::Poll => {
                if !late {
                    self.unread = Some(e.to_string());
                }
            }
            // A code that isn't seen any more, and that ends by itself.
            Err(_) if *command == Command::DropCode && !self.connected => {}
            Err(e) => {
                let what = match command {
                    Command::Disconnect(_) => Some("기기를 끊지 못했어요"),
                    Command::Enable(false) => Some("휴대폰 연결을 끄지 못했어요"),
                    _ => None,
                };
                if let Some(what) = what.filter(|_| !self.shown) {
                    let toast = ToastSpec::new(
                        Severity::Error,
                        format!("{what}. 설정의 휴대폰에서 보기에서 다시 시도해 주세요"),
                    );
                    news.push(toast.with_details(e.to_string()));
                }
                // No code because it was turned off meanwhile is no news.
                let off = *command == Command::NewCode && self.status.as_ref().is_some_and(|s| !s.enabled);
                if !off {
                    self.error = Some(e.to_string());
                }
            }
        }
        // Only what can go: taken out and put back it would lose its place.
        let next = if self.queue.front().is_some_and(|c| self.can_send(c)) { self.queue.pop_front() } else { None };
        (news, next)
    }
}

impl GraphEditor {
    /// A button of the card with this number was pressed: on the card, or on a toast about it.
    pub(super) fn phone_command(&mut self, id: u64, command: Command, cx: &mut Context<Self>) {
        cx.notify();
        let Some(card) = self.phone.phones.card_mut(id) else {
            return self.notice_spec(computers::gone());
        };
        card.error = None;
        match command {
            Command::Install => {
                let page = download_page(&card.place);
                self.open_web_link(&page, true, cx);
            }
            _ => self.send_phone(id, command, cx),
        }
    }

    fn send_phone(&mut self, id: u64, command: Command, cx: &mut Context<Self>) {
        if let Some(state) = preview() {
            return self.pretend(id, state, command);
        }
        let call = self.phone.phones.send(id, command);
        self.launch_phone(call, cx);
    }

    fn launch_phone(&mut self, call: Option<Call>, cx: &mut Context<Self>) {
        let Some(call) = call else { return };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answered = cx.background_executor().spawn(async move {
                let answer = call.run();
                (call, answer)
            });
            let (call, answer) = answered.await;
            this.update(cx, |this, cx| {
                let (news, next) = this.phone.phones.finish(&call, answer);
                for toast in news {
                    this.notice_spec(toast);
                }
                this.launch_phone(next, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Esc. Whether there was a code to close.
    pub(super) fn close_phone_code(&mut self, cx: &mut Context<Self>) -> bool {
        let card = self.phone.phones.card(&self.active_machine);
        let Some(id) = card.filter(|(_, card)| card.pairing.is_some()).map(|(id, _)| id) else { return false };
        if let Some(card) = self.phone.phones.card_mut(id) {
            card.error = None;
        }
        self.send_phone(id, Command::DropCode, cx);
        true
    }

    /// The connection to `machine` is about to be given up. A code that was on its card is dropped
    /// first: what is returned holds the way there until then.
    pub(super) fn forget_phone(&mut self, machine: &MachineId, cx: &mut Context<Self>) {
        let Some(backend) = self.phone.phones.forget(machine) else { return };
        // Not stopped with the machine, but when this is done with it.
        let tunnel = self.machine_mut(machine).and_then(|m| m.tunnel.take());
        cx.background_executor()
            .spawn(async move {
                backend.phone_drop_code().ok();
                drop(tunnel);
            })
            .detach();
    }

    fn phone_place(&self, m: &MachineConn) -> Place {
        if preview().is_some_and(|state| state.starts_with("remote-")) {
            return example_place();
        }
        let on_screen = m.id == self.active_machine;
        if m.is_local() {
            let token = crate::store::Store::open_default().root().join("daemon-token").display().to_string();
            return Place { name: None, os: std::env::consts::OS.into(), token, terminal: true, on_screen };
        }
        let info = m.info.as_ref();
        let os = if m.remote_os().is_empty() { info.map_or("", |i| i.os.as_str()) } else { m.remote_os() };
        let token = match info.map(|i| i.store_root.as_str()).filter(|root| !root.is_empty()) {
            Some(root) => format!("{root}{}daemon-token", if os == "windows" { '\\' } else { '/' }),
            None => "저장 폴더의 daemon-token".into(),
        };
        let name = Some(m.label().to_string());
        Place { name, os: os.to_string(), token, terminal: m.cfg.manual.is_none(), on_screen }
    }

    /// Called several times a second.
    pub(super) fn poll_phone(&mut self, cx: &mut Context<Self>) {
        let active = self.active_machine.clone();
        let known = |m: &&MachineConn| m.is_local() || m.id == active || self.phone.phones.knows(&m.id);
        let reached: Vec<_> = self
            .machines
            .iter()
            .filter(known)
            .map(|m| {
                let connected = m.connected() && preview() != Some("remote-offline");
                (m.id.clone(), self.phone_place(m), m.backend.clone().filter(|_| connected))
            })
            .collect();
        let mut machines = Vec::new();
        for (machine, place, backend) in reached {
            self.phone.phones.reach(&machine, place, backend);
            machines.push(machine);
        }
        let shown = self.selected.is_none() && self.overview_tab == OverviewTab::Settings;
        if let Some(state) = preview() {
            return self.start_preview(state, cx);
        }
        let left = self.phone.phones.look(shown.then_some(&active));
        self.launch_phone(left, cx);
        for machine in machines {
            let (due, redraw) = self.phone.phones.tick(&machine, Instant::now());
            for call in due {
                self.launch_phone(Some(call), cx);
            }
            if redraw {
                cx.notify();
            }
        }
    }

    /// A button of this card: Tab reaches it, Enter and Space press it.
    fn phone_button(
        &self,
        (number, card): (u64, &PhoneCard),
        id: impl Into<SharedString>,
        label: &'static str,
        first: bool,
        command: Command,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = id.into();
        let focus = {
            let mut all = self.phone.focus.borrow_mut();
            all.entry(id.clone()).or_insert_with(|| cx.focus_handle().tab_stop(true)).clone()
        };
        let running = card.is_running(&command) || card.queue.contains(&command);
        let label = match (&command, running) {
            (Command::NewCode, true) => "만드는 중…",
            (Command::Again, true) => "확인하는 중…",
            _ => label,
        };
        card_button(id, label, first)
            .track_focus(&focus)
            .when(running, |d| d.opacity(0.6))
            // For the computer whose card was drawn, whichever is on screen by now.
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| match &command {
                // The drawer shows the computer on screen: the card's, as long as the card is there.
                Command::Terminal => this.show_terminal(window, cx),
                command => this.phone_command(number, command.clone(), cx),
            }))
            .into_any_element()
    }

    fn phone_item(&self, card: (u64, &PhoneCard), item: Item, cx: &mut Context<Self>) -> AnyElement {
        match item {
            Item::Text(said, color) => line(said, color).into_any_element(),
            Item::Copy(key, what) => {
                let copy = what.clone();
                // Copied from one computer's card is not copied from the next one's.
                let copied_as = format!("{key}-{}", card.0);
                let copied = self.copied_key.as_deref() == Some(&*copied_as);
                let button = copy_button(key, copied).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.copy_text(copied_as.clone(), copy.clone(), cx);
                }));
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap_1p5()
                    .child(div().flex_1().min_w_0().child(mono_box(what)))
                    .child(button)
                    .into_any_element()
            }
            Item::Buttons(buttons) => {
                let mut row = div().w_full().flex().flex_wrap().gap_2();
                for (i, (label, command)) in buttons.into_iter().enumerate() {
                    row = row.child(self.phone_button(card, format!("phone-{label}"), label, i == 0, command, cx));
                }
                row.into_any_element()
            }
        }
    }

    fn phone_pairing(&self, card: (u64, &PhoneCard), pairing: &Pairing, cx: &mut Context<Self>) -> AnyElement {
        let modules = pairing.modules;
        // Whole pixels for a module, and at least the width the spec wants.
        let cell = (QR_SIDE + modules - 1) / modules;
        let side = px((modules * cell) as f32);
        let runs = pairing.runs.clone();
        let qr = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window.paint_quad(gpui::fill(bounds, rgb(0xffffff)));
                let at = |module: i32| px((module * cell) as f32);
                for &(y, from, to) in &runs {
                    let origin = bounds.origin + gpui::point(at(QR_EDGE + from), at(QR_EDGE + y));
                    let size = gpui::size(at(to - from), at(1));
                    window.paint_quad(gpui::fill(gpui::Bounds::new(origin, size), rgb(0x000000)));
                }
            },
        );
        let code = div().text_size(px(26.)).font_family(MONO).font_weight(FontWeight::BOLD).text_color(rgb(TEXT));
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(line(warning(&card.1.place), AMBER))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(qr.w(side).h(side).flex_none())
                    .child(code.child(pairing.new.code.clone()))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(time_left(pairing.left())))
                    .child(div().text_sm().text_color(rgb(MUTED)).child("휴대폰 카메라로 찍어 주세요"))
                    .child(div().text_sm().text_color(rgb(AMBER)).child("화면을 공유 중이면 가려 주세요")),
            )
            .child(div().flex().justify_center().child(self.phone_button(
                card,
                "phone-close",
                "닫기",
                false,
                Command::DropCode,
                cx,
            )))
            .into_any_element()
    }

    fn phone_devices(&self, card: (u64, &PhoneCard), status: &PhoneStatus, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().w_full().flex().flex_col().gap_1p5();
        if status.devices.is_empty() {
            list = list.child(line("연결한 기기가 없어요", FAINT));
        }
        let now = chrono::Utc::now().timestamp();
        for d in &status.devices {
            let used = crate::quota::age_text(d.last_used_ms / 1000, now);
            let words = div()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().text_color(rgb(TEXT)).child(d.name.clone()))
                .child(div().text_xs().text_color(rgb(FAINT)).child(format!("마지막 사용 {used}")));
            let id = format!("phone-disconnect-{}", d.id);
            let button = self.phone_button(card, id, "끊기", false, Command::Disconnect(d.id.clone()), cx);
            list = list.child(div().w_full().flex().items_start().gap_2().child(words).child(button));
        }
        list.into_any_element()
    }

    pub(super) fn render_phone_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut body = card().gap_3();
        if let Some((id, card)) = self.phone.phones.card(&self.active_machine) {
            let whose = match &card.place.name {
                Some(name) => Some(format!("원격 PC · {name}")),
                // There are others it could be taken for.
                None => (self.machines.len() > 1).then(|| "이 PC".to_string()),
            };
            if let Some(whose) = whose {
                body = body.child(div().text_sm().text_color(rgb(TEXT)).one_line().child(whose));
            }
            body = self.phone_body((id, card), body, cx);
            body = self.phone_help(&card.place, body, cx);
        } else {
            body = body.child(line("확인하는 중…", MUTED));
        }
        let card = div().w_full().flex().flex_col().gap_2().child(section_label("휴대폰에서 보기")).child(body);
        card.into_any_element()
    }

    fn phone_body(&self, whose: (u64, &PhoneCard), mut body: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        let phone = whose.1;
        if !phone.connected {
            // What was so before may not be any more, and nothing can be done about it.
            body = body.child(line("원격 PC에 연결되어 있지 않아요. 다시 연결되면 보여요", MUTED));
            return body.children(phone.error.as_ref().map(|error| line(error, RED)));
        }
        let Some(status) = &phone.status else {
            // Neither on nor off is known, so there is nothing to press.
            return body.child(match &phone.unread {
                Some(why) if why == PHONE_TOO_OLD => line(too_old_text(&phone.place), MUTED),
                Some(why) => line(why, RED),
                None => line("확인하는 중…", MUTED),
            });
        };
        let pairing = phone.pairing.is_some();
        let too_many = status.enabled && status.code == CodeState::TooManyTries;
        // [새 코드] takes the place of [휴대폰 연결].
        let new_code = !pairing && status.link == Link::Ready && (phone.expired || too_many);
        for item in trouble_items(status).into_iter().chain(way_items(status, &phone.place, pairing || new_code)) {
            body = body.child(self.phone_item(whose, item, cx));
        }
        if let Some(pairing) = &phone.pairing {
            body = body.child(self.phone_pairing(whose, pairing, cx));
        } else if new_code {
            let said = if too_many {
                "여러 번 틀려서 코드를 없앴어요"
            } else {
                "시간이 지나서 코드를 없앴어요"
            };
            body = body.child(line(said, AMBER)).child(self.phone_item(
                whose,
                Item::Buttons(vec![("새 코드", Command::NewCode)]),
                cx,
            ));
        }
        for error in [&phone.error, &phone.unread].into_iter().flatten() {
            body = body.child(line(error, RED));
        }
        if status.enabled {
            let off = self.phone_button(whose, "phone-off", "끄기", false, Command::Enable(false), cx);
            body = body.child(self.phone_devices(whose, status, cx)).child(div().flex().child(off));
        }
        body
    }

    fn phone_help(&self, place: &Place, mut body: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        let open = self.phone.help;
        let button = ghost("phone-help").px_0().text_xs().child(if open { "▾ 도움말" } else { "▸ 도움말" }).on_click(
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.phone.help = !this.phone.help;
                cx.notify();
            }),
        );
        body = body.child(div().flex().child(button));
        for (title, said) in help(place).into_iter().filter(|_| open) {
            body = body.child(
                div()
                    .w_full()
                    .text_xs()
                    .line_height(relative(1.5))
                    .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(title))
                    .child(div().text_color(rgb(MUTED)).child(said)),
            );
        }
        body
    }
}

enum Answer {
    Status(PhoneStatus),
    Code(NewCode),
}

fn line(said: impl Into<SharedString>, color: u32) -> gpui::Div {
    div().w_full().text_sm().line_height(relative(1.45)).text_color(rgb(color)).child(said.into())
}

// ---- Examples, for the preview and the tests ----

/// Every state there is a picture of.
#[cfg(test)]
const EXAMPLES: &[&str] = &[
    "loading",
    "old-backend",
    "off",
    "off-route",
    "off-unsaved",
    "checking",
    "opening",
    "missing",
    "stopped",
    "logged-out",
    "approval",
    "starting",
    "https-off",
    "no-route",
    "port-moved",
    "public",
    "public-other",
    "public-wait",
    "no-room",
    "ready",
    "other-paths",
    "code",
    "expired",
    "too-many",
    "devices",
    "ten",
    "unsaved",
    "list-lost",
    "address-changed",
    "unknown",
    "help",
];

fn example(state: &str) -> PhoneStatus {
    let device = |i: usize| crate::phone::PhoneDevice {
        id: format!("{i:016x}"),
        name: match i {
            0 => "iPhone · Safari".into(),
            1 => "거실에 두고 가족이 함께 쓰는 갤럭시 탭 · 삼성 인터넷".into(),
            _ => format!("Android {i} · Chrome"),
        },
        created_ms: 0,
        last_used_ms: chrono::Utc::now().timestamp_millis() - [20_000, 180_000, 90_000_000][i.min(2)],
    };
    let url = "https://wovi-preview.tail1234.ts.net";
    let mut s = PhoneStatus {
        enabled: !state.starts_with("off"),
        link: match state {
            "checking" | "off" | "off-route" | "off-unsaved" => Link::Checking,
            "opening" => Link::OpeningPort,
            "missing" => Link::Missing,
            "stopped" => Link::Stopped,
            "logged-out" => Link::LoggedOut,
            "approval" => Link::NeedsApproval,
            "starting" => Link::Starting,
            "https-off" => Link::HttpsOff,
            "no-route" => Link::NoRoute,
            "port-moved" => Link::PortMoved,
            "public" | "public-other" | "public-wait" => Link::Public,
            "no-room" => Link::NoRoom,
            "unknown" => Link::Unknown,
            _ => Link::Ready,
        },
        name: Some("wovi-preview".into()),
        ..Default::default()
    };
    s.url = s.enabled.then(|| url.into());
    match state {
        "https-off" | "no-route" => s.command = Some("tailscale serve --bg --https=443 http://127.0.0.1:7879".into()),
        "port-moved" => {
            s.command = Some("tailscale serve --bg --https=443 http://127.0.0.1:50123".into());
            s.devices = vec![device(0)];
        }
        "public-other" => s.look_command = Some("tailscale serve status".into()),
        "public" => {
            s.command = Some("tailscale serve --bg --https=443 http://127.0.0.1:7879".into());
            s.other_paths = vec!["/foo".into()];
        }
        "off-route" => s.close_command = Some("tailscale serve --https=443 --set-path=/ off".into()),
        "off-unsaved" => s.unsaved = Some(Unsaved::TurnedOff),
        "other-paths" => s.other_paths = vec!["/foo".into(), "/bar".into()],
        "too-many" => s.code = CodeState::TooManyTries,
        "devices" => s.devices = (0..3).map(device).collect(),
        "ten" => s.devices = (0..MAX_DEVICES).map(device).collect(),
        "unsaved" => {
            s.unsaved = Some(Unsaved::Disconnected);
            s.devices = vec![device(0)];
        }
        "list-lost" => s.list_lost = true,
        "address-changed" => {
            s.address_changed = true;
            s.devices = vec![device(0)];
        }
        "unknown" => s.reason = Some("답을 5초 동안 기다렸지만 오지 않았어요".into()),
        _ => {}
    }
    s
}

fn example_code() -> NewCode {
    NewCode {
        stamp: Default::default(),
        code: "K7QM-3XWD".into(),
        url: "https://wovi-preview.tail1234.ts.net/#pair=K7QM3XWD".into(),
        expires_in_ms: 272_000,
    }
}

fn example_place() -> Place {
    Place {
        name: Some("작업실 리눅스".into()),
        os: "linux".into(),
        token: "/home/me/.ai-graph/daemon-token".into(),
        terminal: true,
        on_screen: true,
    }
}

impl GraphEditor {
    fn start_preview(&mut self, state: &str, cx: &mut Context<Self>) {
        let Some((id, _)) = self.phone.phones.card(&self.active_machine) else { return };
        let Some(card) = self.phone.phones.card_mut(id).filter(|c| c.status.is_none() && c.unread.is_none()) else {
            return;
        };
        let (there, state) = state.strip_prefix("remote-").map_or((false, state), |state| (true, state));
        match state {
            "loading" | "offline" => return,
            "old-backend" => return card.unread = Some(PHONE_TOO_OLD.into()),
            _ => {}
        }
        let mut status = example(state);
        if there {
            if matches!(status.link, Link::Stopped | Link::LoggedOut) {
                status.command = Some("tailscale up".into());
            }
            for command in [&mut status.command, &mut status.close_command].into_iter().flatten() {
                command.insert_str(0, "sudo ");
            }
        }
        card.status = Some(status);
        card.expired = state == "expired";
        if state == "code" {
            card.pairing = Pairing::new(example_code());
        }
        self.phone.help = state == "help";
        cx.notify();
    }

    /// A preview's buttons work without a backend.
    fn pretend(&mut self, id: u64, state: &str, command: Command) {
        let Some(card) = self.phone.phones.card_mut(id) else { return };
        let mut s = card.status.clone().unwrap_or_else(|| example(state));
        match command {
            Command::Enable(on) => {
                s.enabled = on;
                s.unsaved = None;
                s.link = if on { Link::Ready } else { Link::Checking };
            }
            Command::NewCode => {
                card.pairing = Pairing::new(example_code());
                card.expired = false;
                s.code = CodeState::Waiting;
            }
            Command::SaveAgain => s.unsaved = None,
            Command::DropCode => {
                card.pairing = None;
                s.code = CodeState::None;
            }
            Command::Disconnect(id) => s.devices.retain(|d| d.id != id),
            Command::Poll | Command::Again | Command::Install | Command::Terminal => {}
        }
        card.status = Some(s);
    }
}

#[cfg(test)]
#[path = "phone_card_tests.rs"]
mod tests;
