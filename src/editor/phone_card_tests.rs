use super::*;
use crate::phone::Stamp;

fn here() -> Place {
    Place { terminal: true, on_screen: true, ..Default::default() }
}

fn said(items: &[Item]) -> Vec<String> {
    items.iter().filter_map(|i| if let Item::Text(s, _) = i { Some(s.clone()) } else { None }).collect()
}

fn copies(items: &[Item]) -> Vec<String> {
    items.iter().filter_map(|i| if let Item::Copy(_, s) = i { Some(s.clone()) } else { None }).collect()
}

fn buttons(items: &[Item]) -> Vec<&'static str> {
    let rows = items.iter().filter_map(|i| if let Item::Buttons(b) = i { Some(b) } else { None });
    rows.flatten().map(|(label, _)| *label).collect()
}

/// 2a.9, the card's side: what table 6.2 says for each state, and nothing of steps 2b and 3.
#[test]
fn phone_each_state_says_what_table_6_2_has() {
    let open = "tailscale serve --bg --https=443 http://127.0.0.1:7879";
    let (open_it, again) = ("터미널 열기", "다시 확인");
    let table: &[(&str, &str, &[&str], &[&str])] = &[
        ("off", "휴대폰에서 에이전트를 보고, 말하고, 질문에 답할 수 있어요", &[], &["켜기"]),
        ("checking", "Tailscale을 확인하는 중…", &[], &[]),
        ("opening", "휴대폰 포트를 여는 중이에요…", &[], &[]),
        (
            "missing",
            "밖에서도 안전하게 연결하려면 Tailscale이 필요해요. PC와 휴대폰에 설치하고 같은 계정으로 로그인해 주세요",
            &[],
            &["설치 페이지 열기", again],
        ),
        ("stopped", "Tailscale이 꺼져 있어요. Tailscale을 켜 주세요", &[], &[again]),
        ("logged-out", "Tailscale에 로그인해 주세요", &[], &[again]),
        ("approval", "Tailscale 관리자가 이 PC를 승인해야 해요", &[], &[again]),
        ("starting", "Tailscale이 켜지는 중이에요…", &[], &[]),
        ("https-off", "이 PC의 터미널에서 이 명령을 한 번 실행해 주세요", &[open], &[open_it, again]),
        ("no-route", "이 PC의 터미널에서 이 명령을 한 번 실행해 주세요", &[open], &[open_it, again]),
        (
            "port-moved",
            "휴대폰 연결의 포트가 바뀌었어요. 이 PC의 터미널에서 명령을 다시 실행해 주세요",
            &["tailscale serve --bg --https=443 http://127.0.0.1:50123"],
            &[open_it],
        ),
        ("public", "이 주소가 공개 인터넷에 열려 있어요. 안전을 위해 휴대폰 연결을 멈췄어요", &[open], &[open_it]),
        (
            "public-other",
            "이 주소가 공개 인터넷에 열려 있어요. 안전을 위해 휴대폰 연결을 멈췄어요",
            &["tailscale serve status"],
            &[open_it],
        ),
        ("public-wait", "이 주소가 공개 인터넷에 열린 것을 보고 휴대폰 연결을 멈췄어요", &[], &[again]),
        ("no-room", "Tailscale의 443, 8443, 10443이 모두 쓰이고 있어요. 하나를 비워 주세요", &[], &[again]),
        ("ready", "준비됐어요", &["https://wovi-preview.tail1234.ts.net"], &["휴대폰 연결"]),
        ("unknown", "Tailscale 상태를 읽지 못했어요", &[], &[again]),
    ];
    for (state, first, copy, press) in table {
        let items = way_items(&example(state), &here(), false);
        assert_eq!(said(&items)[0], *first, "{state}");
        assert_eq!(copies(&items), *copy, "{state}");
        assert_eq!(buttons(&items), *press, "{state}");
    }
    let has = |state: &str, what: &str| {
        let s = example(state);
        assert!(
            said(&[trouble_items(&s), way_items(&s, &here(), false)].concat()).iter().any(|t| t == what),
            "{state}: {what}"
        );
    };
    has("off", "연결한 휴대폰은 에이전트를 통해 이 PC의 파일을 보고 명령을 실행할 수 있어요");
    has("no-route", "이 PC의 이름(wovi-preview)이 공개 인증서 기록에 남아요");
    has("public", "같은 포트의 /foo도 함께 비공개가 돼요");
    has("other-paths", "같은 주소에 다른 앱(/foo, /bar)이 있어요. 그 앱이 휴대폰의 연결 정보를 읽을 수 있어요");
    has("unknown", "답을 5초 동안 기다렸지만 오지 않았어요");
    has("list-lost", "연결한 기기 목록을 읽지 못했어요. 다시 연결해 주세요");
    has("address-changed", "주소가 바뀌었어요. 휴대폰을 다시 연결해 주세요");
    has("ten", "기기를 10개까지 연결할 수 있어요. 쓰지 않는 기기를 끊어 주세요");
    assert!(buttons(&way_items(&example("ten"), &here(), false)).is_empty());
    assert!(buttons(&way_items(&example("ready"), &here(), true)).is_empty(), "there is a code already");
    let nameless = PhoneStatus { name: None, ..example("no-route") };
    assert!(said(&way_items(&nameless, &here(), false)).contains(&"이 PC의 이름이 공개 인증서 기록에 남아요".into()));
}

/// Another computer's card says so wherever this PC's says `이 PC`, and never means this one.
#[test]
fn phone_another_computers_card_says_which_one_it_means() {
    let there = example_place();
    let all = |state: &str| {
        let s = example(state);
        said(&[trouble_items(&s), way_items(&s, &there, false)].concat())
    };
    for (state, what) in [
        ("off", "연결한 휴대폰은 에이전트를 통해 작업실 리눅스의 파일을 보고 명령을 실행할 수 있어요"),
        (
            "missing",
            "밖에서도 안전하게 연결하려면 Tailscale이 필요해요. 원격 PC와 휴대폰에 설치하고 같은 계정으로 로그인해 주세요",
        ),
        ("stopped", "원격 PC의 Tailscale이 꺼져 있어요. Tailscale을 켜 주세요"),
        ("logged-out", "원격 PC에서 Tailscale에 로그인해 주세요"),
        ("approval", "Tailscale 관리자가 원격 PC를 승인해야 해요"),
        ("no-route", "원격 PC의 터미널에서 이 명령을 한 번 실행해 주세요"),
        ("no-route", "원격 PC의 이름(wovi-preview)이 공개 인증서 기록에 남아요"),
        ("port-moved", "휴대폰 연결의 포트가 바뀌었어요. 원격 PC의 터미널에서 명령을 다시 실행해 주세요"),
        ("public", "원격 PC의 터미널에서 이 명령으로 공개를 꺼 주세요"),
        ("off-route", "원격 PC의 터미널에서 이 명령으로 길도 닫아 주세요"),
        (
            "public-other",
            "Wovi가 바꿀 수 없는 설정이에요. 원격 PC의 터미널에서 이 명령으로 어디가 열려 있는지 확인해 주세요",
        ),
        (
            "public-wait",
            "공개가 꺼진 것을 두 번 이어서 확인하면 저절로 다시 열려요. 원격 PC의 Tailscale이 꺼져 있으면 켜 주세요",
        ),
    ] {
        assert!(all(state).iter().any(|t| t == what), "{state}: {what}: {:?}", all(state));
    }
    for state in EXAMPLES {
        assert!(!all(state).concat().contains("이 PC"), "{state}");
    }
    assert!(help(&there).iter().all(|(_, said)| !said.contains("이 PC")));
    assert!(help(&there)[2].1.starts_with("원격 PC의 /home/me/.ai-graph/daemon-token 파일을 지우고"));
    assert!(help(&here()).iter().all(|(title, said)| !title.contains("원격") && !said.contains("원격")));
    assert!(too_old_text(&there).starts_with("원격 PC의 백엔드를 업데이트하면"));
    assert_eq!(too_old_text(&here()), PHONE_TOO_OLD);

    // Tailscale's page only knows the computer it is opened on.
    let page = |name: Option<&str>, os: &str| {
        download_page(&Place { name: name.map(String::from), os: os.into(), ..Default::default() })
    };
    assert_eq!(page(None, "windows"), DOWNLOAD);
    assert_eq!(page(Some("a"), "linux"), "https://tailscale.com/download/linux");
    assert_eq!(page(Some("a"), "macos"), "https://tailscale.com/download/mac");
    assert_eq!(page(Some("a"), "windows"), "https://tailscale.com/download/windows");
    assert_eq!(page(Some("a"), ""), DOWNLOAD);
}

/// One that takes root asks for a password, and there may be no terminal to open there.
#[test]
fn phone_a_command_comes_with_what_it_takes() {
    let sudo = PhoneStatus { command: Some("sudo tailscale serve".into()), ..example("no-route") };
    let password = |place: &Place| said(&way_items(&sudo, place, false))[1].clone();
    assert_eq!(
        password(&here()),
        "비밀번호를 물으면 이 PC의 계정 비밀번호를 넣어 주세요. 입력해도 화면에는 보이지 않아요"
    );
    assert_eq!(
        password(&example_place()),
        "비밀번호를 물으면 원격 PC의 계정 비밀번호를 넣어 주세요. 입력해도 화면에는 보이지 않아요"
    );
    assert!(!said(&way_items(&example("no-route"), &here(), false)).concat().contains("비밀번호"));
    // Where the backend's system may have no app for it, the card has the command.
    for (state, what) in [
        ("stopped", "Tailscale이 꺼져 있어요. 원격 PC의 터미널에서 이 명령으로 켜 주세요"),
        (
            "logged-out",
            "Tailscale에 로그인해야 해요. 원격 PC의 터미널에서 이 명령을 실행하고, 나오는 주소를 열어 주세요",
        ),
    ] {
        let s = PhoneStatus { command: Some("sudo tailscale up".into()), ..example(state) };
        let items = way_items(&s, &example_place(), false);
        assert_eq!((&*said(&items)[0], copies(&items)), (what, vec!["sudo tailscale up".to_string()]));
        assert_eq!(buttons(&items), ["터미널 열기", "다시 확인"]);
    }
    let by_hand = Place { terminal: false, ..example_place() };
    for state in EXAMPLES {
        assert!(!buttons(&way_items(&example(state), &by_hand, false)).contains(&"터미널 열기"), "{state}");
    }
}

/// Turned off with the way still open: the command, and why.
#[test]
fn phone_off_with_the_way_open_shows_how_to_close_it() {
    let items = way_items(&example("off-route"), &here(), false);
    assert_eq!(copies(&items), ["tailscale serve --https=443 --set-path=/ off"]);
    let at = |what: &str| said(&items).iter().position(|s| s == what).unwrap();
    assert!(
        at("이 PC의 터미널에서 이 명령으로 길도 닫아 주세요")
            < at("길을 닫지 않으면 이 포트를 쓰는 다른 프로그램이 tailnet에 열려요")
    );
}

/// What couldn't be saved is red, and trying again only saves.
#[test]
fn phone_unsaved_changes_are_red_and_retrying_never_turns_it_on() {
    for (state, words) in [
        ("off-unsaved", "지금은 껐지만 저장하지 못했어요. 백엔드를 다시 켜면 다시 열릴 수 있어요"),
        ("unsaved", "지금은 끊었지만 저장하지 못했어요. 백엔드를 다시 켜면 되살아날 수 있어요"),
    ] {
        let items = trouble_items(&example(state));
        assert!(items[0] == text(words, RED));
        assert!(items[1] == Item::Buttons(vec![("다시 시도", Command::SaveAgain)]));
    }
}

#[test]
fn phone_the_time_left_is_told_in_minutes_and_seconds() {
    let left = |ms| time_left(Duration::from_millis(ms));
    assert_eq!(
        [left(300_000), left(272_000), left(271_001), left(9_000), left(1), left(0)],
        ["5:00 남음", "4:32 남음", "4:32 남음", "0:09 남음", "0:01 남음", "0:00 남음"]
    );
}

#[test]
fn phone_news_is_told_once_and_old_devices_are_none() {
    let told = |old: Option<&PhoneStatus>, new: &PhoneStatus| -> Vec<String> {
        news(7, old, new).into_iter().map(|t| t.message).collect()
    };
    let (ready, devices, public, moved) =
        (example("ready"), example("devices"), example("public"), example("port-moved"));
    assert!(told(None, &devices).is_empty());
    assert!(told(Some(&devices), &devices).is_empty());
    assert_eq!(
        told(Some(&ready), &devices),
        [
            "iPhone · Safari를 연결했어요",
            "거실에 두고 가족이 함께 쓰는 갤럭시 탭 · 삼성 인터넷을 연결했어요",
            "Android 2 · Chrome를 연결했어요",
        ]
    );
    let action = &news(7, Some(&ready), &devices)[0].actions[0];
    assert_eq!(action, &("끊기".to_string(), ToastAction::DisconnectPhone(7, devices.devices[0].id.clone())));
    let stopped = "이 주소가 공개 인터넷에 열려 있어요. 안전을 위해 휴대폰 연결을 멈췄어요";
    assert_eq!(told(None, &public), [stopped], "also at the start");
    assert_eq!(told(Some(&ready), &public), [stopped]);
    assert!(told(Some(&public), &public).is_empty());
    let waits = "이 주소가 공개 인터넷에 열린 것을 보고 휴대폰 연결을 멈췄어요";
    assert_eq!(told(None, &example("public-wait")), [waits], "it isn't seen to be public now");
    assert_eq!(told(Some(&PhoneStatus { devices: moved.devices.clone(), ..ready }), &moved).len(), 1);
}

fn at(at: u64) -> Stamp {
    Stamp { boot: 1, at }
}

fn code_at(n: u64) -> NewCode {
    NewCode { stamp: at(n), ..example_code() }
}

/// With a code from the time 5 on it.
fn with_code() -> PhoneCard {
    PhoneCard {
        status: Some(PhoneStatus { stamp: at(4), code: CodeState::Waiting, ..example("ready") }),
        pairing: Pairing::new(code_at(5)),
        shown: true,
        ..Default::default()
    }
}

/// The code goes when a phone used it, when the backend dropped it, and when it all stops.
#[test]
fn phone_a_code_goes_from_the_card_when_it_is_no_use_any_more() {
    let status = |n, code, devices| PhoneStatus { stamp: at(n), code, devices, ..example("ready") };
    let devices = example("devices").devices;

    let mut card = with_code();
    card.answered(status(6, CodeState::Waiting, vec![]));
    assert!(card.pairing.is_some());
    assert_eq!(card.answered(status(7, CodeState::None, devices[..1].to_vec())).len(), 1);
    assert_eq!((card.pairing.is_some(), card.expired), (false, false), "a phone used it");

    let mut card = with_code();
    card.answered(status(4, CodeState::None, vec![]));
    assert!(card.pairing.is_some(), "from before the code");

    for (new, expired) in [
        (status(6, CodeState::None, vec![]), true),
        (status(6, CodeState::TooManyTries, vec![]), false),
        (PhoneStatus { stamp: at(6), ..example("public") }, false),
        (PhoneStatus { stamp: at(6), ..example("off") }, false),
    ] {
        let mut card = with_code();
        card.answered(new);
        assert_eq!((card.pairing.is_some(), card.expired), (false, expired));
    }
}

fn sent(card: &mut PhoneCard, command: Command) -> bool {
    let go = card.take(&command);
    if go {
        card.start(&command);
    }
    go
}

/// [끊기] and [끄기] go out at once, whatever slow thing is under way; the others wait their turn.
#[test]
fn phone_a_press_is_never_lost_and_disconnecting_never_waits() {
    let mut card = with_code();
    let cut = |id: &str| Command::Disconnect(id.into());
    assert!(sent(&mut card, Command::Poll));
    assert!(!sent(&mut card, Command::Poll), "one at a time");
    assert!(sent(&mut card, Command::Again), "the timer's question doesn't count");
    assert!(sent(&mut card, cut("a")));
    assert!(!sent(&mut card, cut("a")), "pressed twice");
    assert!(sent(&mut card, cut("b")));
    assert!(!sent(&mut card, Command::DropCode) && !sent(&mut card, Command::NewCode));
    let (_, next) = card.finish(&cut("b"), Err(anyhow::anyhow!("x")), false);
    assert!(next.is_none() && card.queue == [Command::DropCode, Command::NewCode], "in their order");
    assert!(sent(&mut card, Command::Enable(false)));
    assert!(card.queue.is_empty(), "no code once it is off");

    // On and off get there in the order they were pressed, and the last one counts.
    assert!(!sent(&mut card, Command::Enable(true)));
    assert!(!sent(&mut card, Command::Enable(false)));
    assert!(card.queue.is_empty(), "off again: it stays off");
    assert!(!sent(&mut card, Command::Enable(true)));
    card.running = None;
    let (_, next) = card.finish(&Command::Enable(false), Ok(Answer::Status(example("off"))), false);
    assert!(next == Some(Command::Enable(true)));
    assert!(sent(&mut card, Command::Enable(true)));
    assert!(!sent(&mut card, Command::Enable(false)));
    assert!(card.queue == [Command::Enable(false)]);
}

/// The code ran out while something slow was under way: the card says so also after the backend
/// is told, and until another press.
#[test]
fn phone_a_code_that_ran_out_stays_said_whatever_was_under_way() {
    let mut card = with_code();
    assert!(sent(&mut card, Command::Again));
    // As `poll_phone` does it.
    assert!(!sent(&mut card, Command::DropCode));
    card.expired = true;
    let status = |n| PhoneStatus { stamp: at(n), ..example("ready") };
    let (_, next) = card.finish(&Command::Again, Ok(Answer::Status(status(6))), false);
    assert!(next == Some(Command::DropCode));
    card.start(&Command::DropCode);
    assert!(card.expired);
    card.finish(&Command::DropCode, Ok(Answer::Status(status(7))), false);
    assert!(card.expired && card.pairing.is_none());
    assert!(sent(&mut card, Command::Enable(false)));
    assert!(!card.expired);
}

/// A code that comes when it is turned off, used up or not looked at is never shown.
#[test]
fn phone_a_code_that_comes_too_late_is_dropped() {
    let ready = |n, code| PhoneStatus { stamp: at(n), code, ..example("ready") };
    let off = PhoneStatus { stamp: at(6), ..example("off") };
    for (status, shown, wanted) in [
        (ready(4, CodeState::None), true, true),
        (ready(6, CodeState::Waiting), true, true),
        (ready(6, CodeState::None), true, false),
        (ready(4, CodeState::None), false, false),
        (off, true, false),
    ] {
        let mut card = PhoneCard { status: Some(status), shown, ..Default::default() };
        card.error = Some("[끊기] failed".into());
        assert!(sent(&mut card, Command::NewCode));
        let (_, next) = card.finish(&Command::NewCode, Ok(Answer::Code(code_at(5))), false);
        assert_eq!((card.pairing.is_some(), next == Some(Command::DropCode)), (wanted, !wanted));
        assert!(card.error.is_some(), "only another press takes it away");
    }
    let mut card = with_code();
    assert!(sent(&mut card, Command::NewCode) && sent(&mut card, Command::Enable(false)));
    card.finish(&Command::NewCode, Ok(Answer::Code(code_at(6))), false);
    assert!(card.pairing.is_none(), "[끄기] is on its way");
}

/// [끊기] on a toast is pressed where the card isn't seen: what went wrong is told there too.
#[test]
fn phone_what_fails_away_from_the_card_is_told_in_a_toast() {
    let told = |shown: bool, command: Command, answer: anyhow::Result<Answer>| {
        let mut card = PhoneCard { status: Some(example("devices")), shown, ..Default::default() };
        assert!(sent(&mut card, command.clone()));
        let (toasts, _) = card.finish(&command, answer, false);
        toasts.into_iter().map(|t| (t.severity, t.message)).collect::<Vec<_>>()
    };
    let cut = || Command::Disconnect("a".into());
    let failed = || Err(anyhow::anyhow!("백엔드에 닿지 못했어요. 다시 시도해 주세요"));
    let unsaved = || Ok(Answer::Status(PhoneStatus { devices: vec![], ..example("unsaved") }));
    let away = told(false, cut(), failed());
    assert_eq!((away.len(), away[0].0), (1, Severity::Error));
    assert!(away[0].1.starts_with("기기를 끊지 못했어요"));
    assert_eq!(told(false, cut(), unsaved()), [(Severity::Error, unsaved_text(Unsaved::Disconnected).to_string())]);
    assert!(told(true, cut(), failed()).is_empty() && told(true, cut(), unsaved()).is_empty(), "the card says so");
    assert!(told(false, Command::Poll, failed()).is_empty() && told(false, Command::DropCode, failed()).is_empty());
}

/// Buttons pressed at any moment, with the backend getting to them and answering in any order: what
/// was disconnected or turned off stays so, and in the end the card shows what is there.
#[test]
fn phone_no_order_of_answers_misleads_the_card() {
    struct Backend {
        now: PhoneStatus,
        made: u64,
    }
    impl Backend {
        fn does(&mut self, command: &Command) -> anyhow::Result<Answer> {
            self.now.stamp.at += 1;
            match command {
                Command::Enable(on) => {
                    self.now.enabled = *on;
                    self.now.code = CodeState::None;
                    self.now.link = if *on { Link::Ready } else { Link::Checking };
                }
                Command::NewCode if !self.now.enabled => return Err(anyhow::anyhow!("off")),
                Command::NewCode => {
                    self.now.code = CodeState::Waiting;
                    self.made = self.now.stamp.at;
                    return Ok(Answer::Code(code_at(self.made)));
                }
                Command::DropCode => self.now.code = CodeState::None,
                Command::Disconnect(id) => self.now.devices.retain(|d| d.id != *id),
                Command::SaveAgain => self.now.unsaved = None,
                Command::Poll | Command::Again | Command::Install | Command::Terminal => {}
            }
            Ok(Answer::Status(self.now.clone()))
        }
    }
    let mut seed = 1u64;
    let mut pick = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for round in 0..4000 {
        let start = PhoneStatus { stamp: at(1), unsaved: Some(Unsaved::Disconnected), ..example("devices") };
        let mut backend = Backend { now: start.clone(), made: 0 };
        let mut card = PhoneCard { status: Some(start), shown: true, ..Default::default() };
        // Sent, and what came of it once the backend has got to it.
        let mut under_way: Vec<(Command, Option<anyhow::Result<Answer>>)> = Vec::new();
        let (mut on, mut cut) = (true, Vec::new());
        for step in 0.. {
            let pressing = step < 25;
            if !pressing && under_way.is_empty() {
                break;
            }
            let (mut pressed, mut next) = (None, None);
            if pressing && pick(3) == 0 {
                let id = example("devices").devices[pick(3)].id.clone();
                let command = [
                    Command::Poll,
                    Command::Again,
                    Command::Enable(true),
                    Command::Enable(false),
                    Command::SaveAgain,
                    Command::NewCode,
                    Command::DropCode,
                    Command::Disconnect(id),
                ][pick(8)]
                .clone();
                if let Command::Enable(to) = command {
                    on = to;
                }
                pressed = Some(command);
            } else if !under_way.is_empty() {
                let i = pick(under_way.len());
                if under_way[i].1.is_none() {
                    let done = backend.does(&under_way[i].0);
                    under_way[i].1 = Some(done);
                } else {
                    let (command, answer) = under_way.remove(i);
                    next = card.finish(&command, answer.unwrap(), false).1;
                    if let Command::Disconnect(id) = command {
                        cut.push(id);
                    }
                }
            }
            if let Some(next) = &next {
                card.start(next);
            }
            if let Some(command) = next.or(pressed.filter(|command| sent(&mut card, command.clone()))) {
                under_way.push((command, None));
            }
            let status = card.status.as_ref().unwrap();
            assert!(status.devices.iter().all(|d| !cut.contains(&d.id)), "round {round}: it was disconnected");
            assert!(on || card.pairing.is_none(), "round {round}: a code after [끄기]");
        }
        assert!(card.queue.is_empty() && card.running.is_none() && card.urgent.is_empty(), "round {round}");
        let status = card.status.clone().unwrap();
        assert_eq!((backend.now.enabled, status.enabled), (on, on), "round {round}: the last press counts");
        assert_eq!(status.devices, backend.now.devices, "round {round}");
        if let Some(pairing) = &card.pairing {
            assert_eq!((pairing.new.stamp.at, backend.now.code), (backend.made, CodeState::Waiting), "round {round}");
        }
    }
}

#[test]
fn phone_the_backend_is_asked_often_only_while_the_card_is_seen() {
    let start = Instant::now();
    let after = |card: &PhoneCard, secs| card.poll_due(start + Duration::from_secs(secs));
    let mut card = PhoneCard { shown: true, connected: true, asks: true, ..Default::default() };
    assert!(after(&card, 0), "never asked");
    card.asked_at = Some(start);
    assert_eq!((after(&card, 2), after(&card, 3)), (false, true));
    card.shown = false;
    assert_eq!((after(&card, 59), after(&card, 60)), (false, true));
    card.unread = Some(PHONE_TOO_OLD.into());
    assert!(!after(&card, 600), "it can't tell");
    card.shown = true;
    assert!(after(&card, 3));
    card.polling = true;
    assert!(!after(&card, 600));
    card.polling = false;
    card.running = Some(Command::Again);
    assert!(!after(&card, 600));
}

#[test]
fn phone_every_example_is_one_of_a_kind() {
    for state in EXAMPLES {
        let s = example(state);
        assert_eq!(s.enabled, !state.starts_with("off"), "{state}");
        assert!(!way_items(&s, &here(), false).is_empty());
    }
}

/// The QR code read back by hand, module by module: it is the address, and nothing is cut off.
#[test]
fn phone_the_qr_code_says_the_address() {
    let new = example_code();
    let qr = QrCode::encode_text(&new.url, QrCodeEcc::Low).unwrap();
    let n = qr.size();
    // Version 3, all of it in one block: what follows needn't put blocks back together.
    assert_eq!((n, qr.error_correction_level()), (29, QrCodeEcc::Low));
    let pairing = Pairing::new(new.clone()).unwrap();
    assert_eq!(pairing.modules, n + 8);
    let mut dark = vec![false; (n * n) as usize];
    for &(y, from, to) in &pairing.runs {
        assert!(from < to && to <= n);
        (from..to).for_each(|x| dark[(y * n + x) as usize] = true);
    }
    let fixed = |x: i32, y: i32| {
        let near = |c: i32| (c - (n - 7)).abs() <= 2;
        let corner = (x <= 8 && (y <= 8 || y >= n - 8)) || (x >= n - 8 && y <= 8);
        corner || x == 6 || y == 6 || (near(x) && near(y))
    };
    let mask = |x: i32, y: i32| match qr.mask().value() {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (x / 3 + y / 2) % 2 == 0,
        5 => x * y % 2 + x * y % 3 == 0,
        6 => (x * y % 2 + x * y % 3) % 2 == 0,
        _ => ((x + y) % 2 + x * y % 3) % 2 == 0,
    };
    // Up and down in columns of two from the right, leaving out the timing column.
    let mut bits = Vec::new();
    for (turn, right) in (1..n).rev().step_by(2).map(|r| if r <= 6 { r - 1 } else { r }).enumerate() {
        for step in 0..n {
            let y = if turn % 2 == 0 { n - 1 - step } else { step };
            for x in [right, right - 1] {
                if !fixed(x, y) {
                    bits.push(dark[(y * n + x) as usize] ^ mask(x, y));
                }
            }
        }
    }
    let read = |at: usize, len: usize| bits[at..at + len].iter().fold(0, |n, &b| n << 1 | usize::from(b));
    assert_eq!(read(0, 4), 0b0100, "bytes");
    let bytes: Vec<_> = (0..read(4, 8)).map(|i| read(12 + 8 * i, 8) as u8).collect();
    assert_eq!(String::from_utf8(bytes).unwrap(), new.url);
}

#[path = "phone_card_computers_tests.rs"]
mod computers_tests;
