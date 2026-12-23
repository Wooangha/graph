use super::*;
use crate::phone::PhoneDevice;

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
    let again = "다시 확인";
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
        ("https-off", "이 명령을 한 번 실행해 주세요", &[open], &[again]),
        ("no-route", "이 명령을 한 번 실행해 주세요", &[open], &[again]),
        (
            "port-moved",
            "휴대폰 연결의 포트가 바뀌었어요. 명령을 다시 실행해 주세요",
            &["tailscale serve --bg --https=443 http://127.0.0.1:50123"],
            &[],
        ),
        ("public", "이 주소가 공개 인터넷에 열려 있어요. 안전을 위해 휴대폰 연결을 멈췄어요", &[open], &[]),
        (
            "public-other",
            "이 주소가 공개 인터넷에 열려 있어요. 안전을 위해 휴대폰 연결을 멈췄어요",
            &["tailscale serve status"],
            &[],
        ),
        ("no-room", "Tailscale의 443, 8443, 10443이 모두 쓰이고 있어요. 하나를 비워 주세요", &[], &[again]),
        ("ready", "준비됐어요", &["https://wovi-preview.tail1234.ts.net"], &["휴대폰 연결"]),
        ("unknown", "Tailscale 상태를 읽지 못했어요", &[], &[again]),
    ];
    for (state, first, copy, press) in table {
        let items = way_items(&example(state), false);
        assert_eq!(said(&items)[0], *first, "{state}");
        assert_eq!(copies(&items), *copy, "{state}");
        assert_eq!(buttons(&items), *press, "{state}");
    }
    let has = |state: &str, what: &str| {
        let s = example(state);
        assert!(said(&[trouble_items(&s), way_items(&s, false)].concat()).iter().any(|t| t == what), "{state}: {what}");
    };
    has("off", WARNING);
    has("no-route", "이 PC의 이름(wovi-preview)이 공개 인증서 기록에 남아요");
    has("public", "같은 포트의 /foo도 함께 비공개가 돼요");
    has("other-paths", "같은 주소에 다른 앱(/foo, /bar)이 있어요. 그 앱이 휴대폰의 연결 정보를 읽을 수 있어요");
    has("unknown", "답을 5초 동안 기다렸지만 오지 않았어요");
    has("list-lost", "연결한 기기 목록을 읽지 못했어요. 다시 연결해 주세요");
    has("address-changed", "주소가 바뀌었어요. 휴대폰을 다시 연결해 주세요");
    has("ten", "기기를 10개까지 연결할 수 있어요. 쓰지 않는 기기를 끊어 주세요");
    assert!(buttons(&way_items(&example("ten"), false)).is_empty());
    assert!(buttons(&way_items(&example("ready"), true)).is_empty(), "there is a code already");
    let nameless = PhoneStatus { name: None, ..example("no-route") };
    assert!(said(&way_items(&nameless, false)).contains(&"이 PC의 이름이 공개 인증서 기록에 남아요".into()));
}

/// Turned off with the way still open: the command, and why.
#[test]
fn phone_off_with_the_way_open_shows_how_to_close_it() {
    let items = way_items(&example("off-route"), false);
    assert_eq!(copies(&items), ["tailscale serve --https=443 --set-path=/ off"]);
    let at = |what: &str| said(&items).iter().position(|s| s == what).unwrap();
    assert!(
        at("이 명령으로 길도 닫아 주세요") < at("길을 닫지 않으면 이 포트를 쓰는 다른 프로그램이 tailnet에 열려요")
    );
}

/// What couldn't be saved is red, and trying again never changes whether it is on.
#[test]
fn phone_unsaved_changes_are_red_and_retried_as_they_are() {
    for (state, on, words) in [
        ("off-unsaved", false, "지금은 껐지만 저장하지 못했어요. 백엔드를 다시 켜면 다시 열릴 수 있어요"),
        ("unsaved", true, "지금은 끊었지만 저장하지 못했어요. 백엔드를 다시 켜면 되살아날 수 있어요"),
    ] {
        let items = trouble_items(&example(state));
        assert!(items[0] == text(words, RED));
        assert!(items[1] == Item::Buttons(vec![("다시 시도", Command::Enable(on))]));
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
        news(old, new).into_iter().map(|t| t.message).collect()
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
    let action = &news(Some(&ready), &devices)[0].actions[0];
    assert_eq!(action, &("끊기".to_string(), ToastAction::DisconnectPhone(devices.devices[0].id.clone())));
    let stopped = "이 주소가 공개 인터넷에 열려 있어요. 안전을 위해 휴대폰 연결을 멈췄어요";
    assert_eq!(told(None, &public), [stopped], "also at the start");
    assert_eq!(told(Some(&ready), &public), [stopped]);
    assert!(told(Some(&public), &public).is_empty());
    assert_eq!(told(Some(&PhoneStatus { devices: moved.devices.clone(), ..ready }), &moved).len(), 1);
}

fn with_code(devices: Vec<PhoneDevice>) -> PhoneCard {
    PhoneCard {
        status: Some(PhoneStatus { code: CodeState::Waiting, devices, ..example("ready") }),
        pairing: Pairing::new(example_code()),
        shown: true,
        ..Default::default()
    }
}

/// The code goes when a phone used it, when the backend dropped it, and when it all stops.
#[test]
fn phone_a_code_goes_from_the_card_when_it_is_no_use_any_more() {
    let status = |code, devices| PhoneStatus { code, devices, ..example("ready") };
    let devices = example("devices").devices;

    let mut card = with_code(vec![]);
    card.answered(status(CodeState::Waiting, vec![]));
    assert!(card.pairing.is_some());
    assert_eq!(card.answered(status(CodeState::None, devices[..1].to_vec())).len(), 1);
    assert_eq!((card.pairing.is_some(), card.expired), (false, false), "a phone used it");

    for (new, expired) in [
        (status(CodeState::None, vec![]), true),
        (status(CodeState::TooManyTries, vec![]), false),
        (example("public"), false),
        (example("off"), false),
    ] {
        let mut card = with_code(vec![]);
        card.answered(new);
        assert_eq!((card.pairing.is_some(), card.expired), (false, expired));
    }
}

/// [끊기] and [끄기] are never lost behind something slow, and the timer never holds them up.
#[test]
fn phone_a_press_is_never_lost() {
    let mut card = with_code(vec![]);
    card.polling = true;
    assert!(card.take(&Command::Disconnect("a".into())), "the timer's question doesn't count");
    assert!(!card.take(&Command::Poll), "one at a time");
    card.running = Some(Command::NewCode);
    for command in [
        Command::Disconnect("a".into()),
        Command::Poll,
        Command::NewCode,
        Command::Again,
        Command::Disconnect("a".into()),
        Command::Disconnect("b".into()),
    ] {
        assert!(!card.take(&command));
    }
    assert!(card.pairing.is_some());
    assert!(!card.take(&Command::Enable(false)));
    assert!(card.pairing.is_none(), "off the screen at once");
    let waiting = [Command::Disconnect("a".into()), Command::Disconnect("b".into()), Command::Enable(false)];
    assert!(card.queue == waiting);
}

#[test]
fn phone_the_backend_is_asked_often_only_while_the_card_is_seen() {
    let start = Instant::now();
    let after = |card: &PhoneCard, secs| card.poll_due(start + Duration::from_secs(secs));
    let mut card = PhoneCard { shown: true, ..Default::default() };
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
        assert!(!way_items(&s, false).is_empty());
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
