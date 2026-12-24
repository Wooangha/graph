//! Two computers with a backend each, over HTTP: what is meant for one never gets to the other.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::super::computers::{Call, Phones, gone};
use super::*;
use crate::remote::RemoteClient;

/// A computer with only `/api/phone`.
struct Computer {
    machine: MachineId,
    backend: Backend,
    now: Arc<Mutex<PhoneStatus>>,
    asked: Arc<Mutex<Vec<String>>>,
}

/// The status line and the body.
fn answer(now: &mut PhoneStatus, request: &str, body: &str) -> (&'static str, String) {
    now.stamp.at += 1;
    match request {
        "PUT /api/phone" if body.contains("enabled") => {
            now.enabled = body.contains("true");
            now.code = CodeState::None;
            now.link = if now.enabled { Link::Ready } else { Link::Checking };
        }
        "POST /api/phone/code" if !now.enabled => {
            return ("409 Conflict", r#"{"error":"아직 휴대폰을 연결할 준비가 되지 않았어요"}"#.into());
        }
        "POST /api/phone/code" => {
            now.code = CodeState::Waiting;
            let new = NewCode { stamp: now.stamp, ..example_code() };
            return ("200 OK", serde_json::to_string(&new).unwrap());
        }
        "DELETE /api/phone/code" => now.code = CodeState::None,
        _ => {
            if let Some(id) = request.strip_prefix("DELETE /api/phone/device/") {
                now.devices.retain(|d| d.id != id);
            }
        }
    }
    ("200 OK", serde_json::to_string(now).unwrap())
}

impl Computer {
    /// `boot` also marks its devices: no two computers have one with the same number.
    fn new(machine: MachineId, boot: u64) -> Self {
        let mut start = PhoneStatus { stamp: Stamp { boot, at: 1 }, ..example("devices") };
        start.devices.iter_mut().for_each(|d| d.id = format!("{boot}{}", &d.id[1..]));
        let (now, asked) = (Arc::new(Mutex::new(start)), Arc::new(Mutex::new(Vec::new())));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (state, log) = (now.clone(), asked.clone());
        // Ends with the test's process.
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = std::io::BufReader::new(socket.unwrap());
                let (mut head, mut byte) = (Vec::new(), [0]);
                while !head.ends_with(b"\r\n\r\n") && socket.read(&mut byte).is_ok_and(|n| n > 0) {
                    head.push(byte[0]);
                }
                let head = String::from_utf8(head).unwrap();
                let length = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
                let mut body = vec![0; length.unwrap_or(0)];
                socket.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                let request = head.lines().next().unwrap_or_default().trim_end_matches(" HTTP/1.1");
                let request = request.split('?').next().unwrap();
                let (status, said) = answer(&mut state.lock().unwrap(), request, &body);
                log.lock().unwrap().push(format!("{request} {body}").trim().to_string());
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", said.len());
                socket.get_mut().write_all((head + &said).as_bytes()).ok();
            }
        });
        let token = format!("token-{boot}");
        let info = crate::daemon::DaemonInfo { port, token: token.clone(), ..Default::default() };
        let client = RemoteClient::new(port, token);
        Self { machine, backend: Backend { client, remote_label: None, info, features: vec![] }, now, asked }
    }

    fn place(&self, on_screen: bool) -> Place {
        match &self.machine {
            MachineId::Local => Place { on_screen, ..here() },
            MachineId::Remote(name) => Place { name: Some(name.clone()), on_screen, ..example_place() },
        }
    }

    fn reach(&self, phones: &mut Phones, on_screen: bool) -> u64 {
        phones.reach(&self.machine, self.place(on_screen), Some(self.backend.clone()))
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    fn code(&self) -> CodeState {
        self.now.lock().unwrap().code
    }
}

fn two() -> (Computer, Computer) {
    (Computer::new(MachineId::Local, 1), Computer::new(MachineId::Remote("서버".into()), 2))
}

/// Runs it and what follows from it. Returns what the user is told.
fn through(phones: &mut Phones, call: Option<Call>) -> Vec<String> {
    let mut told = Vec::new();
    let mut next = call;
    while let Some(call) = next {
        let answer = call.run();
        let (news, then) = phones.finish(&call, answer);
        told.extend(news.into_iter().map(|t| t.message));
        next = then;
    }
    told
}

/// As `poll_phone` does it `later`: on the card of `on`, and all that is due. `away` isn't on screen.
fn show_later(phones: &mut Phones, on: &Computer, away: &[&Computer], later: Duration) -> u64 {
    let id = on.reach(phones, true);
    for computer in
        away.iter().filter(|c| c.machine == MachineId::Local || phones.knows(&c.machine)).collect::<Vec<_>>()
    {
        computer.reach(phones, false);
    }
    let left = phones.look(Some(&on.machine));
    through(phones, left);
    for computer in std::iter::once(&on).chain(away) {
        for call in phones.tick(&computer.machine, Instant::now() + later).0 {
            through(phones, Some(call));
        }
    }
    id
}

fn show(phones: &mut Phones, on: &Computer, away: &[&Computer]) -> u64 {
    show_later(phones, on, away, Duration::ZERO)
}

const CODE: &str = "POST /api/phone/code";
const DROP: &str = "DELETE /api/phone/code";
const OFF: &str = r#"PUT /api/phone {"enabled":false}"#;
const ON: &str = r#"PUT /api/phone {"enabled":true}"#;

#[test]
fn phone_only_the_computer_on_screen_is_asked() {
    let (local, remote) = two();
    let mut phones = Phones::default();
    let here = show(&mut phones, &local, &[&remote]);
    assert_eq!(local.asked(), ["GET /api/phone"]);
    let there = show(&mut phones, &remote, &[&local]);
    assert_ne!(here, there);
    let device = remote.now.lock().unwrap().devices[0].id.clone();
    for command in [
        Command::Again,
        Command::Enable(false),
        Command::Enable(true),
        Command::SaveAgain,
        Command::NewCode,
        Command::DropCode,
        Command::Disconnect(device.clone()),
    ] {
        let call = phones.send(there, command);
        assert!(call.is_some());
        through(&mut phones, call);
    }
    let cut = format!("DELETE /api/phone/device/{device}");
    let all = ["GET /api/phone", "GET /api/phone", OFF, ON, "PUT /api/phone {}", CODE, DROP, &cut];
    assert_eq!(remote.asked(), all);
    assert!(local.asked().is_empty());
    // This PC is still asked how it is, seldom, for what has to be told; the other one isn't.
    show_later(&mut phones, &remote, &[&local], Duration::from_secs(59));
    assert!(local.asked().is_empty());
    let mut public = local.now.lock().unwrap().clone();
    public.link = Link::Public;
    *local.now.lock().unwrap() = public;
    local.reach(&mut phones, false);
    let call = phones.tick(&local.machine, Instant::now() + Duration::from_secs(61)).0.pop();
    assert!(through(&mut phones, call)[0].starts_with("이 PC: 이 주소가 공개 인터넷에"));
    assert_eq!(local.asked(), ["GET /api/phone"]);
    show(&mut phones, &local, &[&remote]);
    remote.asked();
    show_later(&mut phones, &local, &[&remote], Duration::from_secs(3600));
    assert!(remote.asked().is_empty());
    // And each card has its own.
    let devices = |c: &Computer| phones.card(&c.machine).unwrap().1.status.clone().unwrap().devices;
    assert_eq!((devices(&local).len(), devices(&remote).len()), (3, 2));
    assert!(devices(&local).iter().all(|d| d.id.starts_with('1')));
    assert!(devices(&remote).iter().all(|d| d.id.starts_with('2')));
}

/// Another computer comes on the screen: the code goes at once, there where it was made.
#[test]
fn phone_a_code_is_dropped_where_it_was_made_when_another_computer_is_shown() {
    let (local, remote) = two();
    let mut phones = Phones::default();
    let there = show(&mut phones, &remote, &[&local]);
    let call = phones.send(there, Command::NewCode);
    through(&mut phones, call);
    assert!(phones.card(&remote.machine).unwrap().1.pairing.is_some() && remote.code() == CodeState::Waiting);
    local.asked();
    remote.asked();
    show(&mut phones, &local, &[&remote]);
    assert_eq!((remote.asked(), remote.code()), (vec![DROP.to_string()], CodeState::None));
    assert_eq!(local.asked(), ["GET /api/phone"]);
    assert!([&local, &remote].iter().all(|c| phones.card(&c.machine).unwrap().1.pairing.is_none()));

    // It was still being made: it is never shown, and dropped there.
    show(&mut phones, &remote, &[&local]);
    let making = phones.send(there, Command::NewCode).unwrap();
    let made = making.run();
    show(&mut phones, &local, &[&remote]);
    local.asked();
    remote.asked();
    let (_, next) = phones.finish(&making, made);
    assert!([&local, &remote].iter().all(|c| phones.card(&c.machine).unwrap().1.pairing.is_none()));
    through(&mut phones, next);
    assert_eq!((remote.asked(), remote.code()), (vec![DROP.to_string()], CodeState::None));
    assert!(local.asked().is_empty());
}

/// What was pressed on one goes there, whichever is on screen when it is its turn or is answered.
#[test]
fn phone_late_answers_and_waiting_commands_stay_with_their_computer() {
    let (local, remote) = two();
    let mut phones = Phones::default();
    let here = show(&mut phones, &local, &[&remote]);
    let there = show(&mut phones, &remote, &[&local]);
    let device = remote.now.lock().unwrap().devices[0].id.clone();
    let on = phones.send(there, Command::Enable(true)).unwrap();
    assert!(phones.send(there, Command::Enable(false)).is_none(), "waits for the one before");
    let cut = phones.send(there, Command::Disconnect(device.clone())).unwrap();
    show(&mut phones, &local, &[&remote]);
    local.asked();
    remote.asked();

    let before = phones.card(&local.machine).unwrap().1.status.clone();
    assert_eq!(through(&mut phones, Some(cut)), ["서버: 끊었어요"]);
    through(&mut phones, Some(on));
    assert_eq!(remote.asked(), [format!("DELETE /api/phone/device/{device}"), ON.into(), OFF.into()]);
    assert!(local.asked().is_empty());
    assert_eq!(phones.card(&local.machine).unwrap().1.status, before);
    assert!(!phones.card(&remote.machine).unwrap().1.status.as_ref().unwrap().enabled);

    // A phone connects to each: the toast's [끊기] is for the one it says.
    for (computer, other, id, name) in [(&remote, &local, there, "서버: "), (&local, &remote, here, "")] {
        show(&mut phones, computer, &[other]);
        let mut new = computer.now.lock().unwrap().devices[0].clone();
        new.id = format!("{id}-new");
        computer.now.lock().unwrap().devices.push(new);
        let call = phones.send(id, Command::Again).unwrap();
        let answer = call.run();
        let (news, _) = phones.finish(&call, answer);
        assert_eq!(news.len(), 1);
        assert!(news[0].message.starts_with(name) && news[0].message.ends_with("연결했어요"));
        assert_eq!(news[0].actions[0].1, ToastAction::DisconnectPhone(id, format!("{id}-new")));
    }
}

/// The saved machine is made to mean another computer, with what was pressed still under way.
#[test]
fn phone_a_name_that_means_another_computer_now_gets_nothing_of_the_old_one() {
    let (_, old) = two();
    let new = Computer::new(old.machine.clone(), 3);
    let mut phones = Phones::default();
    let before = show(&mut phones, &old, &[]);
    let call = phones.send(before, Command::NewCode);
    through(&mut phones, call);
    let on = phones.send(before, Command::Enable(true)).unwrap();
    assert!(phones.send(before, Command::Enable(false)).is_none());
    // [끄기] hides the code, but hasn't got there yet: it is dropped the old way too.
    assert_eq!(phones.forget(&old.machine).unwrap().info.port, old.backend.info.port);
    old.asked();
    let after = show(&mut phones, &new, &[]);
    assert_ne!(before, after);
    assert!(phones.card_mut(before).is_none(), "its buttons and toasts are of no use any more");
    through(&mut phones, Some(on));
    assert_eq!(old.asked(), [ON, OFF]);
    assert_eq!(new.asked(), ["GET /api/phone"]);
    assert!(phones.send(before, Command::Enable(false)).is_none(), "the old card is gone with its last answer");
    assert!(phones.card(&new.machine).unwrap().1.status.as_ref().unwrap().enabled);

    // A code on the card is dropped before the connection goes.
    let call = phones.send(after, Command::NewCode);
    through(&mut phones, call);
    let backend = phones.forget(&new.machine).unwrap();
    assert_eq!(backend.info.port, new.backend.info.port);
    assert!(phones.card(&new.machine).is_none());
    assert_eq!(gone().severity, Severity::Error);
}

/// The connection drops and comes back on another port, to the same computer.
#[test]
fn phone_a_connection_that_comes_back_goes_on_with_the_same_card() {
    let (_, remote) = two();
    let mut phones = Phones::default();
    let id = show(&mut phones, &remote, &[]);
    let again = phones.send(id, Command::Again).unwrap();
    assert!(phones.send(id, Command::NewCode).is_none());
    let old = again.run();

    phones.reach(&remote.machine, remote.place(true), None);
    assert!(!phones.card(&remote.machine).unwrap().1.connected);
    assert!(phones.tick(&remote.machine, Instant::now() + Duration::from_secs(600)).0.is_empty(), "nobody to ask");

    // The same one by another way: its answers from before aren't taken for news.
    let mut by = Computer::new(remote.machine.clone(), 2);
    by.now = remote.now.clone();
    assert_eq!(by.reach(&mut phones, true), id);
    let before = phones.card(&remote.machine).unwrap().1.status.clone();
    let (_, next) = phones.finish(&again, old);
    assert_eq!(phones.card(&remote.machine).unwrap().1.status, before);
    remote.asked();
    through(&mut phones, next);
    assert_eq!((by.asked(), remote.asked().len()), (vec![CODE.to_string()], 0), "what waited goes the new way");
    // Again, with nothing waiting: it is asked at once, by dropping the code that isn't seen now.
    phones.reach(&remote.machine, remote.place(true), None);
    remote.reach(&mut phones, true);
    for call in phones.tick(&remote.machine, Instant::now()).0 {
        through(&mut phones, Some(call));
    }
    assert_eq!(remote.asked(), [DROP]);
}

/// The backend can't be told that a code is of no use: it is, as soon as it can be reached.
#[test]
fn phone_a_code_left_behind_is_dropped_when_the_connection_is_back() {
    let (local, remote) = two();
    for leaves in [false, true] {
        let mut phones = Phones::default();
        let id = show(&mut phones, &remote, &[&local]);
        let call = phones.send(id, Command::NewCode);
        through(&mut phones, call);
        phones.reach(&remote.machine, remote.place(true), None);
        assert!(phones.card(&remote.machine).unwrap().1.pairing.is_none(), "not to be seen again");
        if leaves {
            show(&mut phones, &local, &[]);
        }
        assert_eq!(remote.code(), CodeState::Waiting);
        remote.asked();
        // Back on another port, on screen or not.
        let mut by = Computer::new(remote.machine.clone(), 2);
        by.now = remote.now.clone();
        by.backend = Backend { client: remote.backend.client.clone(), ..by.backend };
        by.reach(&mut phones, !leaves);
        for call in phones.tick(&remote.machine, Instant::now()).0 {
            through(&mut phones, Some(call));
        }
        assert_eq!((remote.asked(), remote.code()), (vec![DROP.to_string()], CodeState::None), "{leaves}");
        for call in phones.tick(&remote.machine, Instant::now() + Duration::from_secs(61)).0 {
            through(&mut phones, Some(call));
        }
        assert!(!remote.asked().contains(&DROP.to_string()), "once");
    }
}

/// Anything pressed at any time while the computers come and go on the screen.
#[test]
fn phone_no_order_of_anything_takes_one_computer_for_another() {
    let mut seed = 7u64;
    let mut pick = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let (a, b) = two();
    let computers = [&a, &b];
    for round in 0..120 {
        for (c, boot) in [(&a, 1), (&b, 2)] {
            let mut start = PhoneStatus { stamp: Stamp { boot, at: 1 }, ..example("devices") };
            start.devices.iter_mut().for_each(|d| d.id = format!("{boot}{}", &d.id[1..]));
            *c.now.lock().unwrap() = start;
            c.asked();
        }
        let mut phones = Phones::default();
        let ids = computers.map(|c| c.reach(&mut phones, true));
        let mut on_screen = 0;
        let mut on = [true; 2];
        let mut cut: Vec<String> = Vec::new();
        // On the way there, or on the way back with the answer.
        type UnderWay = (Call, Option<anyhow::Result<Answer>>);
        let mut under_way: Vec<UnderWay> = Vec::new();
        for step in 0.. {
            if step >= 40 && under_way.is_empty() {
                break;
            }
            match pick(4) {
                0 if step < 40 => on_screen = pick(2),
                1 if step < 40 => {
                    let id = format!("{}{:015x}", on_screen + 1, pick(3));
                    let commands = [
                        Command::Again,
                        Command::Enable(true),
                        Command::Enable(false),
                        Command::NewCode,
                        Command::NewCode,
                    ];
                    let command = commands.get(pick(6)).cloned().unwrap_or(Command::Disconnect(id));
                    match &command {
                        Command::Enable(to) => on[on_screen] = *to,
                        Command::Disconnect(id) => cut.push(id.clone()),
                        _ => {}
                    }
                    under_way.extend(phones.send(ids[on_screen], command).map(|call| (call, None)));
                }
                _ if !under_way.is_empty() => {
                    let i = pick(under_way.len());
                    if under_way[i].1.is_none() {
                        under_way[i].1 = Some(under_way[i].0.run());
                    } else {
                        let (call, answer) = under_way.remove(i);
                        let next = phones.finish(&call, answer.unwrap()).1;
                        under_way.extend(next.map(|call| (call, None)));
                    }
                }
                _ => {}
            }
            under_way.extend(phones.look(Some(&computers[on_screen].machine)).map(|call| (call, None)));
            for (i, c) in computers.iter().enumerate() {
                let (_, card) = phones.card(&c.machine).unwrap();
                assert!(i == on_screen || card.pairing.is_none(), "round {round}: a code of the one not on screen");
                let mark = (i + 1).to_string();
                let devices = card.status.iter().flat_map(|s| &s.devices);
                assert!(devices.into_iter().all(|d| d.id.starts_with(&mark)), "round {round}: another's devices");
            }
        }
        for (i, c) in computers.iter().enumerate() {
            let now = c.now.lock().unwrap().clone();
            assert_eq!(now.enabled, on[i], "round {round}: the last press on this one");
            let left = 3 - (0..3).filter(|n| cut.contains(&format!("{}{n:015x}", i + 1))).count();
            assert_eq!(now.devices.len(), left, "round {round}: what was disconnected here, and nothing else");
            let shown = phones.card(&c.machine).unwrap().1.pairing.is_some();
            assert_eq!(now.code == CodeState::Waiting, shown, "round {round}: no code is left where none is seen");
            let mark = format!("DELETE /api/phone/device/{}", 2 - i);
            assert!(c.asked().iter().all(|request| !request.starts_with(&mark)), "round {round}: another's phone");
        }
    }
}
