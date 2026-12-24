//! 휴대폰에서 보기 (docs/mobile-spec.md 6): this PC's phone link, whatever machine is on screen.
//! What the card says comes from [`PhoneStatus`] alone, so every state can be tested and seen
//! without a backend: `WOVI_PHONE_PREVIEW=<state>` in a debug build shows one of [`example`].

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, FocusHandle, FontWeight, SharedString, div, prelude::*, px, relative, rgb,
};
use qrcodegen::{QrCode, QrCodeEcc};

use super::components::{card, copy_button, ghost, section_label};
use super::remote_panel::mono_box;
use super::theme::{AMBER, FAINT, GREEN, MONO, MUTED, RED, TEXT};
use super::toast::{Severity, ToastAction, ToastSpec};
use super::update_check::card_button;
use super::{GraphEditor, OverviewTab};
use crate::client::PHONE_TOO_OLD;
use crate::phone::{CodeState, Link, NewCode, PhoneStatus, Unsaved};

const WARNING: &str = "연결한 휴대폰은 에이전트를 통해 이 PC의 파일을 보고 명령을 실행할 수 있어요";
const DOWNLOAD: &str = "https://tailscale.com/download";
const MAX_DEVICES: usize = 10;
/// How often the backend is asked while the card is on screen, and otherwise: then only for what
/// the user has to be told.
const ASK_EVERY: Duration = Duration::from_secs(3);
const ASK_HIDDEN_EVERY: Duration = Duration::from_secs(60);
/// The least the QR code is wide, and the empty edge around it in modules.
const QR_SIDE: i32 = 200;
const QR_EDGE: i32 = 4;

const HELP: &[(&str, &str)] = &[
    (
        "휴대폰을 잃어버렸을 때",
        "여기서 그 기기를 끊어 주세요. PC에 갈 수 없으면 Tailscale 관리 화면에서 그 휴대폰을 빼 주세요. 끊은 뒤에도 그 기기가 넣은 대기 메시지는 남아서 실행돼요. 에이전트의 대화와 대기 메시지에 내가 보내지 않은 말이 있으면 모두 중지하고, 그 메시지를 취소하고, 접속 토큰을 새로 만든 뒤에 모르는 기기를 끊어 주세요. 확실하지 않으면 모두 끊어 주세요. Tailscale의 Serve 설정과 에이전트가 한 일도 살펴 주세요",
    ),
    ("끊기로 되돌릴 수 없는 일", "끊기는 앞으로의 접속만 막아요. 그 휴대폰으로 이미 한 일은 되돌리지 않아요"),
    (
        "접속 토큰을 새로 만들기",
        "백엔드를 종료하고, {토큰} 파일을 지운 뒤 Wovi를 다시 여세요. 다른 PC와 웹 콘솔은 새 토큰으로 다시 연결해야 해요",
    ),
    (
        "백엔드가 꺼진 동안",
        "Tailscale로 연 길은 백엔드가 꺼져도 남아요. 그때 같은 포트를 쓰는 다른 프로그램이 있으면 tailnet에 열리고, 휴대폰의 연결 정보를 받을 수도 있어요. 오래 쓰지 않을 때는 휴대폰 연결을 끄고 길도 닫아 주세요",
    ),
    ("PC 절전", "PC가 절전이면 휴대폰에서 열리지 않아요"),
];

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

/// The state of the way in (spec 6.2), without what is shown for the code and the devices.
/// `pairing`: a code is on the card, so there is nothing to press for one.
fn way_items(s: &PhoneStatus, pairing: bool) -> Vec<Item> {
    let mut items = Vec::new();
    if !s.enabled {
        items.push(text("휴대폰에서 에이전트를 보고, 말하고, 질문에 답할 수 있어요", MUTED));
        items.push(text(WARNING, AMBER));
        items.push(Item::Buttons(vec![("켜기", Command::Enable(true))]));
        if let Some(command) = &s.close_command {
            items.push(text("이 명령으로 길도 닫아 주세요", TEXT));
            items.push(Item::Copy("phone-close-command", command.clone()));
            items.push(text("길을 닫지 않으면 이 포트를 쓰는 다른 프로그램이 tailnet에 열려요", AMBER));
        }
        return items;
    }
    let (said, color) = match s.link {
        Link::Checking => ("Tailscale을 확인하는 중…", MUTED),
        Link::OpeningPort => ("휴대폰 포트를 여는 중이에요…", MUTED),
        Link::Missing => (
            "밖에서도 안전하게 연결하려면 Tailscale이 필요해요. PC와 휴대폰에 설치하고 같은 계정으로 로그인해 주세요",
            TEXT,
        ),
        Link::Stopped => ("Tailscale이 꺼져 있어요. Tailscale을 켜 주세요", TEXT),
        Link::LoggedOut => ("Tailscale에 로그인해 주세요", TEXT),
        Link::NeedsApproval => ("Tailscale 관리자가 이 PC를 승인해야 해요", TEXT),
        Link::Starting => ("Tailscale이 켜지는 중이에요…", MUTED),
        Link::HttpsOff | Link::NoRoute => ("이 명령을 한 번 실행해 주세요", TEXT),
        Link::PortMoved => ("휴대폰 연결의 포트가 바뀌었어요. 명령을 다시 실행해 주세요", AMBER),
        Link::NoRoom => ("Tailscale의 443, 8443, 10443이 모두 쓰이고 있어요. 하나를 비워 주세요", TEXT),
        Link::Public => (public_text(s), RED),
        Link::Ready => ("준비됐어요", GREEN),
        Link::Unknown => ("Tailscale 상태를 읽지 못했어요", TEXT),
    };
    items.push(text(said, color));
    let other_paths = s.other_paths.join(", ");
    match s.link {
        Link::Public if s.command.is_some() => {
            items.push(text("이 명령으로 공개를 꺼 주세요", TEXT));
            if !other_paths.is_empty() {
                items.push(text(format!("같은 포트의 {other_paths}도 함께 비공개가 돼요"), AMBER));
            }
        }
        Link::Public => match &s.look_command {
            Some(look) => {
                items.push(text("Wovi가 바꿀 수 없는 설정이에요. 이 명령으로 어디가 열려 있는지 확인해 주세요", TEXT));
                items.push(Item::Copy("phone-look-command", look.clone()));
            }
            None => {
                let said = "비공개인 것을 두 번 이어서 확인하면 저절로 다시 열려요. Tailscale이 꺼져 있으면 켜 주세요";
                items.push(text(said, TEXT));
                items.push(Item::Buttons(vec![("다시 확인", Command::Again)]));
            }
        },
        Link::Unknown => items.extend(s.reason.as_ref().map(|why| text(why, FAINT))),
        _ => {}
    }
    items.extend(s.command.as_ref().map(|c| Item::Copy("phone-command", c.clone())));
    if matches!(s.link, Link::HttpsOff | Link::NoRoute) {
        let name = s.name.as_ref().map(|name| format!("({name})")).unwrap_or_default();
        items.push(text(format!("이 PC의 이름{name}이 공개 인증서 기록에 남아요"), AMBER));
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
    match s.link {
        Link::Missing => items.push(Item::Buttons(vec![("설치 페이지 열기", Command::Install), again])),
        Link::Stopped
        | Link::LoggedOut
        | Link::NeedsApproval
        | Link::HttpsOff
        | Link::NoRoute
        | Link::NoRoom
        | Link::Unknown => items.push(Item::Buttons(vec![again])),
        // These change by themselves, or with the command.
        Link::Checking | Link::OpeningPort | Link::Starting | Link::PortMoved | Link::Public | Link::Ready => {}
    }
    items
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
fn news(old: Option<&PhoneStatus>, new: &PhoneStatus) -> Vec<ToastSpec> {
    let is = |s: &PhoneStatus, link| s.enabled && s.link == link;
    let begins = |link| is(new, link) && old.is_none_or(|old| !is(old, link));
    let mut out = Vec::new();
    if begins(Link::Public) {
        out.push(ToastSpec::new(Severity::Error, public_text(new)).with_key("phone-public"));
    }
    if begins(Link::PortMoved) {
        let said = "휴대폰 연결의 포트가 바뀌었어요. 명령을 다시 실행해 주세요";
        out.push(ToastSpec::new(Severity::Warn, said).with_key("phone-port"));
    }
    if let Some(old) = old {
        for d in new.devices.iter().filter(|d| old.devices.iter().all(|o| o.id != d.id)) {
            let particle = crate::runtime::object_particle(&d.name);
            out.push(
                ToastSpec::new(Severity::Info, format!("{}{particle} 연결했어요", d.name))
                    .with_action("끊기", ToastAction::DisconnectPhone(d.id.clone())),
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

#[derive(Default)]
pub(super) struct PhoneCard {
    /// The last answer. `None`: none yet.
    status: Option<PhoneStatus>,
    pairing: Option<Pairing>,
    /// The code on the card ran out.
    expired: bool,
    help: bool,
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
    /// Why the backend couldn't be asked: goes with the next answer.
    unread: Option<String>,
    shown: bool,
    /// The second that was drawn last.
    second: u64,
    focus: RefCell<HashMap<SharedString, FocusHandle>>,
}

/// Whether the card is there. Until the backend answers `/api/phone` (the next part of 2a) only as a
/// preview.
pub(super) fn phone_card_there() -> bool {
    preview().is_some()
}

/// Which example to show instead of asking a backend: debug builds only.
fn preview() -> Option<&'static str> {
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
        let news = news(self.status.as_ref(), &new);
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
        !self.polling
            && self.running.is_none()
            && self.urgent.is_empty()
            && (self.shown || !too_old)
            && self.asked_at.is_none_or(|at| now.saturating_duration_since(at) >= every)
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
        if matches!(command, Command::DropCode | Command::Enable(false)) {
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

    /// Marks it as sent.
    fn start(&mut self, command: &Command) {
        self.hide_code(command); // one that came in while this waited
        match command {
            Command::Poll => self.polling = true,
            Command::Disconnect(_) | Command::Enable(false) => self.urgent.push(command.clone()),
            _ => self.running = Some(command.clone()),
        }
        self.asked_at = Some(Instant::now());
    }

    /// Takes in what came back for `command`. Returns what to tell the user, and what to do next.
    fn finish(&mut self, command: &Command, answer: anyhow::Result<Answer>) -> (Vec<ToastSpec>, Option<Command>) {
        match command {
            Command::Poll => self.polling = false,
            Command::Disconnect(_) | Command::Enable(false) => self.urgent.retain(|c| c != command),
            _ => self.running = None,
        }
        let mut news = Vec::new();
        match answer {
            Ok(Answer::Status(status)) => {
                let unsaved = status.unsaved.filter(|_| *command != Command::Poll);
                news = self.answered(status);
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
                // Turned off or used up meanwhile, or not looked at any more: it is not to be shown.
                let gone = |s: &PhoneStatus| new.stamp.before(s.stamp) && !(s.enabled && s.code == CodeState::Waiting);
                let wanted = self.shown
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
            Err(e) if *command == Command::Poll => self.unread = Some(e.to_string()),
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
    /// A button was pressed.
    pub(super) fn phone_command(&mut self, command: Command, cx: &mut Context<Self>) {
        self.phone.error = None;
        self.send_phone(command, cx);
    }

    fn send_phone(&mut self, command: Command, cx: &mut Context<Self>) {
        cx.notify();
        if command == Command::Install {
            return self.open_web_link(DOWNLOAD, true, cx);
        }
        if self.phone.take(&command) {
            self.launch_phone(command, cx);
        }
    }

    /// `command` goes out now: it was just pressed, or it was its turn.
    fn launch_phone(&mut self, command: Command, cx: &mut Context<Self>) {
        if let Some(state) = preview() {
            return self.pretend(state, command);
        }
        self.phone.start(&command);
        let (shown, backend) = (self.phone.shown, self.local_backend().clone());
        cx.spawn(async move |this, cx| {
            let asked = command.clone();
            let answer = cx.background_executor().spawn(async move {
                match asked {
                    Command::Poll => backend.phone_status(shown, false).map(Answer::Status),
                    Command::Again | Command::Install => backend.phone_status(true, true).map(Answer::Status),
                    Command::Enable(on) => backend.phone_enable(on).map(Answer::Status),
                    Command::SaveAgain => backend.phone_save_again().map(Answer::Status),
                    Command::NewCode => backend.phone_code().map(Answer::Code),
                    Command::DropCode => backend.phone_drop_code().map(Answer::Status),
                    Command::Disconnect(id) => backend.phone_disconnect(&id).map(Answer::Status),
                }
            });
            let answer = answer.await;
            this.update(cx, |this, cx| {
                let (news, next) = this.phone.finish(&command, answer);
                for toast in news {
                    this.notice_spec(toast);
                }
                if let Some(next) = next {
                    this.launch_phone(next, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Esc. Whether there was a code to close.
    pub(super) fn close_phone_code(&mut self, cx: &mut Context<Self>) -> bool {
        let there = self.phone.pairing.is_some();
        if there {
            self.phone_command(Command::DropCode, cx);
        }
        there
    }

    /// Called several times a second.
    pub(super) fn poll_phone(&mut self, cx: &mut Context<Self>) {
        if !phone_card_there() {
            return;
        }
        let shown = self.selected.is_none() && self.overview_tab == OverviewTab::Settings;
        if shown != self.phone.shown {
            self.phone.shown = shown;
            if shown {
                self.phone.asked_at = None;
            } else {
                self.phone.error = None;
                self.phone.expired = false;
                self.close_phone_code(cx);
            }
        }
        if let Some(state) = preview().filter(|_| self.phone.status.is_none() && self.phone.unread.is_none()) {
            self.start_preview(state);
            cx.notify();
        } else if preview().is_none() && self.phone.poll_due(Instant::now()) {
            self.send_phone(Command::Poll, cx);
        }
        let Some(left) = self.phone.pairing.as_ref().map(Pairing::left) else { return };
        if left.is_zero() {
            self.send_phone(Command::DropCode, cx);
            self.phone.expired = true;
        } else if self.phone.second != left.as_secs() {
            self.phone.second = left.as_secs();
            cx.notify();
        }
    }

    /// A button of this card: Tab reaches it, Enter and Space press it.
    fn phone_button(
        &self,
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
        let running = self.phone.is_running(&command) || self.phone.queue.contains(&command);
        let label = match (&command, running) {
            (Command::NewCode, true) => "만드는 중…",
            (Command::Again, true) => "확인하는 중…",
            _ => label,
        };
        card_button(id, label, first)
            .track_focus(&focus)
            .when(running, |d| d.opacity(0.6))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.phone_command(command.clone(), cx)))
            .into_any_element()
    }

    fn phone_item(&self, item: Item, cx: &mut Context<Self>) -> AnyElement {
        match item {
            Item::Text(said, color) => line(said, color).into_any_element(),
            Item::Copy(key, what) => {
                let copy = what.clone();
                let copied = self.copied_key.as_deref() == Some(key);
                let button = copy_button(key, copied).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.copy_text(key.into(), copy.clone(), cx);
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
                    row = row.child(self.phone_button(format!("phone-{label}"), label, i == 0, command, cx));
                }
                row.into_any_element()
            }
        }
    }

    fn phone_pairing(&self, pairing: &Pairing, cx: &mut Context<Self>) -> AnyElement {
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
            .child(line(WARNING, AMBER))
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
                "phone-close",
                "닫기",
                false,
                Command::DropCode,
                cx,
            )))
            .into_any_element()
    }

    fn phone_devices(&self, status: &PhoneStatus, cx: &mut Context<Self>) -> AnyElement {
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
            let button = self.phone_button(id, "끊기", false, Command::Disconnect(d.id.clone()), cx);
            list = list.child(div().w_full().flex().items_start().gap_2().child(words).child(button));
        }
        list.into_any_element()
    }

    pub(super) fn render_phone_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !phone_card_there() {
            return None;
        }
        let phone = &self.phone;
        let mut body = card().gap_3();
        if let Some(status) = &phone.status {
            let pairing = phone.pairing.is_some();
            let too_many = status.enabled && status.code == CodeState::TooManyTries;
            // [새 코드] takes the place of [휴대폰 연결].
            let new_code = !pairing && status.link == Link::Ready && (phone.expired || too_many);
            for item in trouble_items(status).into_iter().chain(way_items(status, pairing || new_code)) {
                body = body.child(self.phone_item(item, cx));
            }
            if let Some(pairing) = &phone.pairing {
                body = body.child(self.phone_pairing(pairing, cx));
            } else if new_code {
                let said = if too_many {
                    "여러 번 틀려서 코드를 없앴어요"
                } else {
                    "시간이 지나서 코드를 없앴어요"
                };
                body = body
                    .child(line(said, AMBER))
                    .child(self.phone_item(Item::Buttons(vec![("새 코드", Command::NewCode)]), cx));
            }
            for error in [&phone.error, &phone.unread].into_iter().flatten() {
                body = body.child(line(error, RED));
            }
            if status.enabled {
                body = body.child(self.phone_devices(status, cx)).child(div().flex().child(self.phone_button(
                    "phone-off",
                    "끄기",
                    false,
                    Command::Enable(false),
                    cx,
                )));
            }
        } else {
            // Neither on nor off is known, so there is nothing to press.
            body = body.child(match &phone.unread {
                Some(why) => line(why, if why == PHONE_TOO_OLD { MUTED } else { RED }),
                None => line("확인하는 중…", MUTED),
            });
        }
        let help =
            ghost("phone-help").px_0().text_xs().child(if phone.help { "▾ 도움말" } else { "▸ 도움말" }).on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.phone.help = !this.phone.help;
                    cx.notify();
                }),
            );
        body = body.child(div().flex().child(help));
        if phone.help {
            let token = crate::store::Store::open_default().root().join("daemon-token").display().to_string();
            for (title, said) in HELP {
                body = body.child(
                    div()
                        .w_full()
                        .text_xs()
                        .line_height(relative(1.5))
                        .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(TEXT)).child(*title))
                        .child(div().text_color(rgb(MUTED)).child(said.replace("{토큰}", &token))),
                );
            }
        }
        let card = div().w_full().flex().flex_col().gap_2().child(section_label("휴대폰에서 보기")).child(body);
        Some(card.into_any_element())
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

impl GraphEditor {
    fn start_preview(&mut self, state: &str) {
        match state {
            "loading" => return,
            "old-backend" => return self.phone.unread = Some(PHONE_TOO_OLD.into()),
            _ => {}
        }
        self.phone.status = Some(example(state));
        self.phone.help = state == "help";
        self.phone.expired = state == "expired";
        if state == "code" {
            self.phone.pairing = Pairing::new(example_code());
        }
    }

    /// A preview's buttons work without a backend.
    fn pretend(&mut self, state: &str, command: Command) {
        let mut s = self.phone.status.clone().unwrap_or_else(|| example(state));
        match command {
            Command::Enable(on) => {
                s.enabled = on;
                s.unsaved = None;
                s.link = if on { Link::Ready } else { Link::Checking };
            }
            Command::NewCode => {
                self.phone.pairing = Pairing::new(example_code());
                self.phone.expired = false;
                s.code = CodeState::Waiting;
            }
            Command::SaveAgain => s.unsaved = None,
            Command::DropCode => s.code = CodeState::None,
            Command::Disconnect(id) => s.devices.retain(|d| d.id != id),
            Command::Poll | Command::Again | Command::Install => {}
        }
        self.phone.status = Some(s);
    }
}

#[cfg(test)]
#[path = "phone_card_tests.rs"]
mod tests;
