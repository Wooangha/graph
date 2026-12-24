//! What a phone uploads, over real HTTP (mobile spec 4.8 and 11.9 나): the pieces, the limits,
//! where the files are and when they go, and `지금 전하기`.

use super::phone::{HOST, MOMENT, Phones, Reply, heads, off_phones, open_phones, phones, read_reply, wait_until};
use super::*;
use crate::attachments;
use crate::runtime::Status;

const KB: usize = 1024;
const MB: u64 = 1024 * 1024;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const GONE: &str = "첨부한 파일이 PC에 없어요. 다시 붙여 주세요";
const FULL: &str = "보내지 않은 첨부가 많아요. 쓰지 않는 첨부를 빼고 다시 해 주세요";

fn at_path(id: &str, at: u64) -> String {
    format!("/api/uploads/{id}?at={at}")
}

fn error(r: &Reply) -> (u16, String, String) {
    let text = r.json()["error"].as_str().unwrap().to_string();
    (r.no().0, r.no().1, text)
}

fn no(status: u16, code: &str, text: &str) -> (u16, String, String) {
    (status, code.into(), text.into())
}

fn gone() -> (u16, String) {
    (409, "upload_gone".into())
}

fn missing() -> (u16, String) {
    (404, "missing".into())
}

/// The files in `dir`, in any folder of it, by their path in it.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), PathBuf::from(entry.file_name()));
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => out.extend(files_in(&path).into_iter().map(|f| name.join(f))),
            Ok(_) => out.push(name),
            // Deleted meanwhile.
            Err(_) => {}
        }
    }
    out.sort();
    out
}

impl Phones {
    fn uploads(&self) -> &super::super::uploads::Uploads {
        &self.f.hub.phone.uploads
    }

    fn own(&self) -> PathBuf {
        self.uploads().folders()[0].to_path_buf()
    }

    /// Those that wait, and those that went out with a message.
    fn files(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        files_in(&self.own()).into_iter().partition(|path| path.starts_with("uploads"))
    }

    fn create(&self, name: &str, size: u64) -> Reply {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = format!("file-{}", SEQ.fetch_add(1, Ordering::Relaxed));
        self.ask("POST", "/api/uploads", json!({ "client_id": id, "name": name, "size": size }))
    }

    fn put_as(&self, token: &str, id: &str, at: u64, bytes: &[u8]) -> Reply {
        let mut wire = self.start_piece(token, id, at, bytes.len());
        wire.write_all(bytes).ok();
        read_reply(wire)
    }

    fn put(&self, id: &str, at: u64, bytes: &[u8]) -> Reply {
        self.put_as(&self.token, id, at, bytes)
    }

    /// The head of a piece of `len` bytes.
    fn start_piece(&self, token: &str, id: &str, at: u64, len: usize) -> TcpStream {
        let heads = heads(token).replace("application/json", "application/octet-stream");
        let mut wire = self.wire();
        let path = at_path(id, at);
        write!(wire, "PUT {path} HTTP/1.1\r\n{heads}Content-Length: {len}\r\nConnection: close\r\n\r\n").unwrap();
        wire
    }

    /// A file that is all there: its number.
    fn upload(&self, name: &str, bytes: &[u8]) -> String {
        let new = self.create(name, bytes.len() as u64);
        assert_eq!(new.status, 200, "{}", new.body);
        let id = new.json()["upload"].as_str().unwrap().to_string();
        let mut at = 0;
        for piece in bytes.chunks(256 * KB) {
            let r = self.put(&id, at, piece);
            at += piece.len() as u64;
            assert_eq!((r.status, r.json()), (200, json!({ "offset": at })));
        }
        id
    }

    fn send(&self, client_id: &str, content: &str, ids: &[&str]) -> Reply {
        let body = json!({ "client_id": client_id, "content": content, "attachments": ids, "new_request": true });
        self.ask("POST", &self.message(), body)
    }

    fn drop_upload(&self, id: &str) -> Reply {
        self.ask("DELETE", &format!("/api/uploads/{id}"), Value::Null)
    }

    fn cut_off(&self) {
        self.app("DELETE", &format!("/api/phone/device/{}", self.device), None);
    }

    fn content(&self, sent: &Reply) -> String {
        assert_eq!(sent.status, 200, "{}", sent.body);
        self.f.rt.lock().requests[&sent.json()["request_id"].as_u64().unwrap()].content.clone()
    }

    /// The agent works on a request, and another message of the user's waits: their numbers.
    fn working(&self) -> (u64, u64) {
        let (rt, node) = (&self.f.rt, self.f.node);
        rt.lock().nodes.get_mut(&node).unwrap().status = Status::Running;
        let working = rt.user_message(node, "the task".into()).unwrap().request_id;
        let waiting = rt.user_message(node, "use tabs".into()).unwrap().request_id;
        let mut s = rt.lock();
        s.requests.get_mut(&working).unwrap().started_ms = Some(1);
        let n = s.nodes.get_mut(&node).unwrap();
        n.active = Some(working);
        n.inbox.retain(|item| *item != InboxItem::Request(working));
        (working, waiting)
    }

    fn steer(&self, body: Value) -> Reply {
        self.ask("POST", &self.graph(&format!("node/{}/steer", self.f.node)), body)
    }
}

/// Bytes that show it if a piece is missing, doubled or in another place.
fn bytes(len: usize) -> Vec<u8> {
    (0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
}

fn quickly(what: &str, act: impl FnOnce()) {
    let began = Instant::now();
    act();
    assert!(began.elapsed() < MOMENT, "{what}: {:?}", began.elapsed());
}

// ───── 나.1: whose they are ─────

#[test]
fn uploads_are_a_devices_own_and_only_on_the_phones_port() {
    let p = phones();
    let id = p.upload("a.txt", b"mine");
    let new = json!({ "client_id": "x", "name": "x", "size": 1 });
    let (other, token) = p.connect("another");
    p.app("DELETE", &format!("/api/phone/device/{other}"), None);
    for token in ["", &token] {
        for (method, path) in [("POST", "/api/uploads"), ("PUT", &at_path(&id, 0)), ("DELETE", &at_path(&id, 0))] {
            assert_eq!(p.json(token, method, path, &new).no(), (401, "disconnected".into()), "{method} {path}");
        }
    }
    // The other port has nothing of it.
    let here = client(&p.f);
    for (method, path) in [("POST", "/api/uploads"), ("PUT", &at_path(&id, 0)), ("DELETE", &at_path(&id, 0))] {
        assert_eq!(here.request_raw(method, path, Some(&json!({}))).unwrap().0, 404, "{method} {path}");
    }
    // Another device: the same answers as for a number that never was.
    let (_, token) = p.connect("a third");
    let unknown = "0".repeat(32);
    let ask = |id: &str| {
        let body = json!({ "content": "x", "attachments": [id] });
        let message = p.json(&token, "POST", &p.message(), &body);
        assert_eq!(message.json()["uploads"], json!([id]));
        let others = [p.put_as(&token, id, 0, b"evil"), p.json(&token, "DELETE", &at_path(id, 0), &Value::Null)];
        let message = (message.status, message.body.replace(id, "_"));
        [vec![message], others.map(|r| (r.status, r.body)).to_vec()].concat()
    };
    let before = p.requests();
    assert_eq!(ask(&id), ask(&unknown));
    assert_eq!((ask(&id)[0].0, ask(&id)[1].0, ask(&id)[2].0), (409, 404, 404));
    assert_eq!(p.requests(), before);
    assert_eq!(std::fs::read(p.own().join("uploads").join(&id)).unwrap(), b"mine");
    let sent = p.send("m", "", &[&id]);
    assert_eq!(p.content(&sent).matches("a.txt").count(), 2, "its name and where it is");
}

// ───── 나.2: the pieces ─────

#[test]
fn a_file_is_the_same_however_its_pieces_come() {
    let p = phones();
    let all = bytes(20 * MB as usize);
    let id = p.create("big.bin", 20 * MB).json()["upload"].as_str().unwrap().to_string();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let mut at = 0;
    for (n, piece) in all.chunks(256 * KB).enumerate() {
        let next = at + piece.len() as u64;
        match n % 8 {
            // One that is ahead, and one that was there: neither goes in, and both hear where it is.
            0 => {
                assert_eq!(p.put(&id, next, piece).json(), json!({ "offset": at }));
                if at > 0 {
                    assert_eq!(p.put(&id, 0, piece).json(), json!({ "offset": at }));
                }
            }
            // Two at once.
            1 => std::thread::scope(|s| {
                let both = [(); 2].map(|()| s.spawn(|| p.put(&id, at, piece).json()));
                for one in both {
                    assert_eq!(one.join().unwrap(), json!({ "offset": next }));
                }
            }),
            _ => {}
        }
        assert_eq!(p.put(&id, at, piece).json(), json!({ "offset": next }));
        at = next;
    }
    assert!(std::fs::read(p.own().join("uploads").join(&id)).unwrap() == all);
    let sent = p.send("big", "", &[&id]);
    assert_eq!(sent.status, 200, "{}", sent.body);
    let (waiting, there) = p.files();
    assert!(waiting.is_empty() && there.len() == 1);
    assert!(std::fs::read(p.own().join(&there[0])).unwrap() == all);
}

#[test]
fn a_piece_that_is_wrong_adds_no_byte() {
    let p = phones();
    let id = p.create("a", 300 * KB as u64).json()["upload"].as_str().unwrap().to_string();
    assert_eq!(p.put(&id, 0, &[1; 100]).status, 200);
    let unreadable = (400, "unreadable".to_string());
    // Cut off on the way.
    let mut short = p.start_piece(&p.token, &id, 100, 5000);
    short.write_all(&[2; 4000]).unwrap();
    short.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(read_reply(short).no(), unreadable);
    // Too long, for a piece and for the file.
    assert_eq!(p.put(&id, 100, &vec![2; 256 * KB + 1]).no(), (413, "too_long".into()));
    assert_eq!(p.put(&id, 100, &vec![2; 200 * KB]).status, 200);
    assert_eq!(p.put(&id, 100 + 200 * KB as u64, &vec![2; 100 * KB]).no(), unreadable);
    // Of another kind, of no length, and nowhere.
    let kind = p.ask("PUT", &at_path(&id, 100), json!([1]));
    assert_eq!(kind.no(), (415, "not_json".into()));
    let heads = heads(&p.token).replace("application/json", "application/octet-stream");
    let chunked = format!("{heads}Transfer-Encoding: chunked\r\n");
    let mut wire = p.wire();
    let path = at_path(&id, 100);
    write!(wire, "PUT {path} HTTP/1.1\r\n{chunked}Connection: close\r\n\r\n1\r\nx\r\n0\r\n\r\n").unwrap();
    assert_eq!(read_reply(wire).no(), unreadable);
    for at in ["", "?at=", "?at=-1", "?at=x", "?at=1.5"] {
        assert_eq!(p.raw("PUT", &format!("/api/uploads/{id}{at}"), &heads, "x").no(), unreadable, "{at}");
    }
    let there = std::fs::read(p.own().join("uploads").join(&id)).unwrap();
    assert!(there.len() == 100 + 200 * KB && there[..100] == [1; 100] && there[100..].iter().all(|b| *b == 2));
    // Not whole, so it can't go.
    let refused = p.send("m", "x", &[&id]);
    assert_eq!((refused.no(), refused.json()["uploads"].clone()), (gone(), json!([id])));
}

#[test]
fn an_upload_made_again_is_the_same_one_and_an_empty_file_is_one() {
    let p = phones();
    let make = |name: &str, size: Value| {
        p.ask("POST", "/api/uploads", json!({ "client_id": "one", "name": name, "size": size }))
    };
    let first = make("a.txt", json!(3)).json();
    let id = first["upload"].as_str().unwrap();
    assert_eq!(first, json!({ "upload": id, "offset": 0, "size": 3 }));
    p.put(id, 0, b"ab");
    assert_eq!(make("a.txt", json!(3)).json(), json!({ "upload": id, "offset": 2, "size": 3 }));
    for (name, size) in [("b.txt", json!(3)), ("a.txt", json!(4)), ("a.txt", json!("3")), ("a.txt", json!(-1))] {
        assert_eq!(make(name, size).no().0, 400, "{name}");
    }
    for body in [json!({}), json!({ "client_id": "", "name": "x", "size": 1 }), json!({ "client_id": "x", "size": 1 })]
    {
        assert_eq!(p.ask("POST", "/api/uploads", body).no().0, 400);
    }
    assert_eq!(p.files().0.len(), 1);
    assert_eq!(p.drop_upload(id).json(), json!({ "ok": true }));
    assert_eq!(p.drop_upload(id).no(), missing());
    let empty = p.create("empty.txt", 0).json()["upload"].as_str().unwrap().to_string();
    assert_eq!(p.send("m", "", &[&empty]).status, 200);
    let (waiting, sent) = p.files();
    assert!(waiting.is_empty() && std::fs::read(p.own().join(&sent[0])).unwrap().is_empty());
}

// ───── 나.3: how much ─────

#[test]
fn what_is_too_much_is_said_and_there_is_room_again_after() {
    let p = phones();
    let big = p.create("a", 20 * MB + 1);
    assert_eq!(error(&big), no(413, "too_long", "20MB보다 큰 파일은 첨부할 수 없어요"));
    // Twenty that wait.
    let mut ids: Vec<String> = (0..20).map(|i| p.upload(&format!("{i}"), b"x")).collect();
    assert_eq!(error(&p.create("a", 1)), no(409, "upload_full", FULL));
    // Each of them another message.
    let of = |ids: &[String]| p.send(&ids[0], "x", &ids.iter().map(String::as_str).collect::<Vec<_>>());
    let too_much = no(400, "unreadable", "한 번에 10개, 50MB까지 첨부할 수 있어요");
    assert_eq!(error(&of(&ids[..11])), too_much);
    assert_eq!(of(&ids[..10]).status, 200);
    for id in ids.drain(..).skip(10) {
        assert_eq!(p.drop_upload(&id).status, 200);
    }
    // A hundred megabytes of them.
    let whole = bytes(20 * MB as usize);
    let three: Vec<String> = (0..3).map(|_| p.upload("big", &whole)).collect();
    assert_eq!(error(&of(&three)), too_much);
    for _ in 0..2 {
        ids.push(p.create("big", 20 * MB).json()["upload"].as_str().unwrap().to_string());
    }
    assert_eq!(error(&p.create("a", 1)), no(409, "upload_full", FULL));
    assert_eq!(p.create("empty", 0).status, 200);
    p.drop_upload(&ids[0]);
    assert_eq!(p.create("a", 1).status, 200);
}

#[test]
fn a_day_has_a_gigabyte_whatever_became_of_it() {
    let p = phones();
    for _ in 0..51 {
        let new = p.create("a", 20 * MB);
        assert_eq!(new.status, 200, "{}", new.body);
        p.drop_upload(new.json()["upload"].as_str().unwrap());
    }
    let text = "하루에 올릴 수 있는 양을 다 썼어요. 내일 다시 하거나 PC에서 보내 주세요";
    assert_eq!(error(&p.create("a", 20 * MB)), no(409, "upload_full", text));
    assert_eq!(p.create("a", MB).status, 200, "what is left");
    *p.uploads().hold.later.lock().unwrap() = DAY;
    assert_eq!(p.create("a", 20 * MB).status, 200, "the next day");
}

// ───── 나.4: names ─────

#[test]
fn no_name_leads_out_of_the_months_folder_and_no_answer_has_a_path() {
    let p = phones();
    let here = p.own().parent().unwrap().display().to_string();
    let tell = |r: &Reply| assert!(!r.body.contains(&here) && !r.body.contains("attachments/"), "{}", r.body);
    let names = ["../../x", "C:\\x", "", "/etc/passwd", "..", ".", "a\u{202e}b\u{200b}.txt", "a/b\0c", "uploads"];
    let long = "가".repeat(300);
    for (n, name) in names.into_iter().chain([long.as_str()]).enumerate() {
        let new = p.create(name, 1);
        tell(&new);
        let id = new.json()["upload"].as_str().unwrap().to_string();
        for r in [p.put(&id, 0, b"xy"), p.put(&id, 0, b"x"), p.put(&id, 9, b"x")] {
            tell(&r);
        }
        let sent = p.send(&format!("m{n}"), "x", &[&id]);
        assert_eq!(sent.status, 200, "{name:?}: {}", sent.body);
        tell(&sent);
        tell(&p.send("again", "x", &[&id]));
    }
    let month = chrono::Local::now().format("%Y-%m").to_string();
    let (waiting, sent) = p.files();
    assert!(waiting.is_empty() && sent.len() == 10, "{sent:?}");
    for path in &sent {
        assert!(path.starts_with(&month) && path.components().count() == 2, "{path:?}");
    }
    // Nothing beside it either.
    let mut beside: Vec<PathBuf> = std::fs::read_dir(p.own()).unwrap().map(|e| e.unwrap().file_name().into()).collect();
    beside.sort();
    assert_eq!(beside, [PathBuf::from(month), PathBuf::from("uploads")]);
}

// ───── 나.5: with a message ─────

#[test]
fn a_message_takes_its_files_along_as_the_app_writes_them_and_once() {
    let p = phones();
    let (text, picture) = (p.upload("보고서 (최종).pdf", b"%PDF"), p.upload("사진.png", b"PNG"));
    let sent = std::thread::scope(|s| {
        let both = [(); 2].map(|()| s.spawn(|| p.send("one", "이거 봐 줘", &[&text, &picture])));
        let [a, b] = both.map(|one| one.join().unwrap());
        assert_eq!((a.status, &a.body), (200, &b.body));
        a
    });
    assert_eq!(p.send("one", "이거 봐 줘", &[&text, &picture]).body, sent.body, "and later");
    assert_eq!(p.requests(), 1);
    let (waiting, there) = p.files();
    assert!(waiting.is_empty() && there.len() == 2, "{there:?}");
    let path = |end: &str| {
        let ends = |path: &&PathBuf| path.to_string_lossy().ends_with(end);
        vec![p.own().join(there.iter().find(ends).unwrap())]
    };
    let composed = attachments::compose_message("이거 봐 줘", &path("-사진.png"), &path("-보고서 (최종).pdf"));
    assert_eq!(p.content(&sent), composed);
    // They are gone from the table: another message can't have them.
    assert_eq!(p.send("two", "x", &[&text]).no(), gone());
    // Nothing at all to say, and no list of numbers.
    for body in [
        json!({ "content": " ", "attachments": [] }),
        json!({ "content": "x", "attachments": "x" }),
        json!({ "content": "x", "attachments": [7] }),
        json!({ "content": "x", "attachments": ["x", "x"] }),
    ] {
        assert_eq!(p.ask("POST", &p.message(), body.clone()).no().0, 400, "{body}");
    }
    assert_eq!(p.requests(), 1);
}

/// The backend's own folder, which the agent's block goes by (attachments spec 3.6).
#[test]
fn the_agent_is_told_of_the_files() {
    let uploads = super::super::uploads::Uploads::new(&crate::store::test_store_root());
    let body = json!({ "client_id": "x", "name": "notes.txt", "size": 2 });
    let connected = |put: &mut dyn FnMut()| {
        put();
        Ok(())
    };
    let number = || Some("0123456789abcdef".repeat(2));
    let made = uploads.create("phone", &body, number, connected).ok().unwrap();
    let id = made["upload"].as_str().unwrap().to_string();
    assert!(uploads.chunk("phone", &id, 0, b"hi", || Ok(())).is_ok());
    let taken = uploads.take("phone", vec![id]).ok().unwrap();
    let text = taken.compose("Look.").ok().unwrap();
    taken.sent();
    let files = attachments::extract_attachment_paths(&text);
    let block = attachments::files_block(&files).unwrap();
    assert!(block.starts_with("[Attached local files]") && block.contains(&files[0].display().to_string()), "{block}");
    std::fs::remove_file(&files[0]).unwrap();
}

#[test]
fn a_message_that_was_refused_leaves_its_files_for_the_next() {
    let p = phones();
    boss_asks(&p.f, 900, 901, &[]);
    let id = p.upload("a.txt", b"hello");
    // The question it would answer is closed.
    let closed = json!({ "client_id": "m", "content": "x", "attachments": [id], "answer_to": [777] });
    let refused = p.ask("POST", &p.message(), closed);
    assert_eq!(refused.status, 409, "{}", refused.body);
    let (waiting, sent) = p.files();
    assert!(sent.is_empty() && waiting == [PathBuf::from("uploads").join(&id)], "{sent:?}");
    // One that isn't there: the other isn't touched, and is told apart.
    let refused = p.send("m2", "x", &[&id, "nothing"]);
    assert_eq!(
        (error(&refused), refused.json()["uploads"].clone()),
        (no(409, "upload_gone", GONE), json!(["nothing"]))
    );
    assert_eq!(p.requests(), 2, "those of the question");
    assert_eq!(p.send("m", "x", &[&id]).status, 200);
    let (waiting, sent) = p.files();
    assert!(waiting.is_empty() && std::fs::read(p.own().join(&sent[0])).unwrap() == b"hello");
}

#[test]
fn of_two_messages_with_one_file_only_one_goes() {
    let p = phones();
    let id = p.upload("a.txt", b"x");
    let mut both: Vec<Reply> = std::thread::scope(|s| {
        let both = ["one", "two"].map(|c| s.spawn(|| p.send(c, "x", &[&id])));
        both.map(|one| one.join().unwrap()).into()
    });
    both.sort_by_key(|r| r.status);
    assert_eq!((both[0].status, both[1].no()), (200, gone()));
    assert_eq!((p.requests(), p.files().1.len()), (1, 1));
}

/// Whatever ends an upload while its message is on the way: it is done in a moment, the message
/// doesn't go in, and no file stays.
#[test]
fn what_is_ended_while_its_message_is_on_the_way_goes_nowhere() {
    type End = fn(&Phones, &str);
    let ends: [(&str, End, (u16, &str)); 4] = [
        ("disconnect", |p, _| p.cut_off(), (401, "disconnected")),
        ("off", |p, _| drop(p.turn(false)), (0, "")),
        ("delete", |p, id| assert_eq!(p.drop_upload(id).status, 200), (409, "upload_gone")),
        (
            "a day",
            |p, _| {
                *p.uploads().hold.later.lock().unwrap() = DAY;
                p.f.hub.phone.tidy();
            },
            (409, "upload_gone"),
        ),
    ];
    for (what, end, answer) in ends {
        let p = phones();
        let ids = [p.upload("a.txt", b"x"), p.upload("b.txt", b"y")];
        std::thread::scope(|s| {
            let held = p.uploads().hold.moving.lock().unwrap();
            let message = s.spawn(|| {
                let sent =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.send("m", "x", &[&ids[0], &ids[1]])));
                // Turned off, the connection is closed: there may be no answer.
                sent.ok().map(|r| r.no())
            });
            wait_until("on the way", || p.uploads().in_message(&ids[0]));
            quickly(what, || end(&p, &ids[0]));
            assert_eq!(p.files().0.len(), 2, "{what}: not touched meanwhile");
            drop(held);
            let got = message.join().unwrap();
            if what != "off" {
                assert_eq!(got, Some((answer.0, answer.1.to_string())), "{what}");
            }
        });
        assert_eq!(p.requests(), 0, "{what}");
        if what == "delete" {
            // Only the one that was asked for; the other waits for the next message.
            assert_eq!(p.files(), (vec![PathBuf::from("uploads").join(&ids[1])], vec![]));
        } else {
            wait_until(what, || p.files() == (vec![], vec![]));
        }
    }
}

#[test]
fn a_way_open_to_all_stops_the_message_and_keeps_its_file() {
    let p = phones();
    let id = p.upload("a.txt", b"x");
    std::thread::scope(|s| {
        let held = p.uploads().hold.moving.lock().unwrap();
        let message = s.spawn(|| p.send("m", "x", &[&id]));
        wait_until("on the way", || p.uploads().in_message(&id));
        p.raw("GET", "/", &format!("{}Tailscale-Funnel-Request: ?1\r\n", heads("")), "");
        drop(held);
        assert_eq!(message.join().unwrap().no(), (403, "stopped".into()));
    });
    assert_eq!((p.requests(), p.files().0.len(), p.files().1.len()), (0, 1, 0));
    p.f.hub.phone.tidy();
    p.ready();
    assert_eq!(p.send("m", "x", &[&id]).status, 200);
}

#[test]
fn nothing_deletes_a_file_that_was_sent() {
    let p = phones();
    let send = |p: &Phones, n: usize| {
        let id = p.upload("a.txt", b"sent");
        assert_eq!(p.send(&format!("m{n}"), "x", &[&id]).status, 200);
        id
    };
    let id = send(&p, 0);
    assert_eq!(p.drop_upload(&id).no(), missing());
    send(&p, 1);
    *p.uploads().hold.later.lock().unwrap() = DAY;
    p.f.hub.phone.tidy();
    *p.uploads().hold.later.lock().unwrap() = Duration::ZERO;
    // Between the last look at the marks and the message: `rt` is held, so it stands right there.
    let id = p.upload("a.txt", b"sent");
    p.uploads().hold.wanted.store(false, Ordering::Relaxed);
    std::thread::scope(|s| {
        let held = p.f.rt.lock();
        let message = s.spawn(|| p.send("m2", "x", &[&id]));
        wait_until("about to go", || p.uploads().hold.wanted.load(Ordering::Relaxed));
        assert!(p.uploads().delete(&p.device, &id));
        drop(held);
        assert_eq!(message.join().unwrap().status, 200);
    });
    send(&p, 3);
    p.cut_off();
    assert_eq!(p.files().1.len(), 4);
    let (_, token) = p.connect("again");
    let p = Phones { token, ..p };
    send(&p, 4);
    p.turn(false);
    p.uploads().sweep();
    let (waiting, sent) = p.files();
    assert!(waiting.is_empty() && sent.len() == 5, "{waiting:?} {sent:?}");
    for path in sent {
        assert_eq!(std::fs::read(p.own().join(path)).unwrap(), b"sent");
    }
}

/// The app puts files there too: one of the same name stays as it is.
#[test]
fn a_file_that_is_there_already_is_not_written_over() {
    let dir = std::env::temp_dir().join(format!("wovi-over-{}", std::process::id()));
    let (own, shared) = (dir.join("own"), dir.join("shared"));
    let upload = |id: &str| {
        let (root, path) = attachments::new_upload(&own, &shared, id).unwrap();
        std::fs::write(&path, id).unwrap();
        (root, path)
    };
    let (root, path) = upload("1");
    let first = attachments::send_upload(&root, &path, "a.txt", 1).unwrap();
    let month = first.parent().unwrap();
    // The names of the next moments, with the first number.
    let name = first.file_name().unwrap().to_str().unwrap();
    let ms: u128 = name.split('-').next().unwrap().parse().unwrap();
    for ms in ms..ms + 3000 {
        std::fs::write(month.join(format!("{ms}-0-a.txt")), "the app's").unwrap();
    }
    let (root, path) = upload("2");
    let second = attachments::send_upload(&root, &path, "a.txt", 1).unwrap();
    assert!(second.file_name().unwrap().to_str().unwrap().ends_with("-1-a.txt"), "{second:?}");
    assert_eq!(std::fs::read(&second).unwrap(), b"2");
    for ms in ms..ms + 3000 {
        assert_eq!(std::fs::read(month.join(format!("{ms}-0-a.txt"))).unwrap(), b"the app's");
    }
    // What is gone, or lost a part, isn't taken for the file, and leaves no name behind.
    let count = || std::fs::read_dir(month).unwrap().count();
    let before = count();
    let (root, path) = upload("3");
    for size in [2, 1] {
        let sent = attachments::send_upload(&root, &path, "b.txt", size);
        if size == 1 {
            assert!(sent.is_ok());
        } else {
            assert_eq!(sent.unwrap_err().kind(), std::io::ErrorKind::NotFound);
            assert_eq!(count(), before);
        }
    }
    assert_eq!(attachments::send_upload(&root, &path, "b.txt", 1).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    std::fs::remove_dir_all(&dir).ok();
}

// ───── 나.6: when they go ─────

#[test]
fn an_upload_ends_with_its_day_its_device_and_the_link() {
    let p = phones();
    p.upload("a.txt", b"x");
    // A piece puts the day off.
    let half = p.create("half", 2).json()["upload"].as_str().unwrap().to_string();
    let later = |by: Duration| *p.uploads().hold.later.lock().unwrap() = by;
    later(DAY / 2);
    p.put(&half, 0, b"x");
    later(DAY);
    p.f.hub.phone.tidy();
    assert_eq!(p.files().0, [PathBuf::from("uploads").join(&half)]);
    later(DAY + DAY / 2);
    p.f.hub.phone.tidy();
    assert_eq!(p.files().0.len(), 0);
    assert_eq!(p.put(&half, 1, b"x").no(), missing());

    // Another device's stay.
    let mine = p.upload("a.txt", b"x");
    let (_, token) = p.connect("another");
    let new = json!({ "client_id": "x", "name": "x", "size": 1 });
    let other = p.json(&token, "POST", "/api/uploads", &new).json()["upload"].as_str().unwrap().to_string();
    p.cut_off();
    assert_eq!(p.files().0, [PathBuf::from("uploads").join(&other)]);
    // Gone in a way that nobody told of, as when its token runs out.
    let p = Phones { token, ..p };
    let devices = p.app("GET", "/api/phone", None)["devices"].clone();
    p.f.hub.phone.link().disconnect(devices[0]["id"].as_str().unwrap()).unwrap();
    p.f.hub.phone.tidy();
    assert_eq!(p.files().0.len(), 0);

    let (_, token) = p.connect("a third");
    let p = Phones { token, ..p };
    p.upload("a.txt", b"x");
    p.turn(false);
    assert_eq!(p.files().0.len(), 0);
    assert!(!p.uploads().delete(&p.device, &mine));
}

/// `[끊기]` waits for no disk: the file goes as soon as the piece is written.
#[test]
fn a_disconnect_waits_for_no_piece() {
    let p = phones();
    let id = p.create("a", 100).json()["upload"].as_str().unwrap().to_string();
    std::thread::scope(|s| {
        let held = p.uploads().hold.writing.lock().unwrap();
        let piece = s.spawn(|| p.put(&id, 0, &[1; 100]));
        // Until it is at the disk: it can't be seen, and either order has to come out right.
        std::thread::sleep(Duration::from_millis(200));
        quickly("disconnect", || p.cut_off());
        drop(held);
        assert_eq!(piece.join().unwrap().no(), (401, "disconnected".into()));
    });
    assert_eq!(p.files(), (vec![], vec![]));
}

/// The next backend, with the phone link off: it empties its own folder, and leaves what may be
/// another backend's in the shared one for a day.
#[test]
fn a_backend_that_starts_clears_what_the_last_one_left() {
    let p = off_phones();
    let [own, shared] = p.uploads().folders().map(Path::to_path_buf);
    let old = std::time::SystemTime::now() - DAY - Duration::from_secs(60);
    for root in [&own, &shared] {
        for name in ["new", "old"] {
            let (_, path) = attachments::new_upload(root, root, name).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(if name == "old" { old } else { std::time::SystemTime::now() }).unwrap();
        }
    }
    let month = own.join("2020-01");
    std::fs::create_dir_all(&month).unwrap();
    std::fs::write(month.join("sent.txt"), "x").unwrap();
    p.f.hub.phone.end();
    p.f.hub.shutdown();
    let next = open_phones(crate::store::Store::in_dir(p.f.dir.clone()), &p.tailscale);
    next.phone.start(&next);
    wait_until("cleared", || files_in(&own.join("uploads")).is_empty() && files_in(&shared.join("uploads")).len() == 1);
    assert_eq!(files_in(&shared.join("uploads")), [PathBuf::from("new")]);
    assert!(month.join("sent.txt").exists());
    assert_eq!(next.phone.number(), None, "it is off");
    next.phone.end();
    next.shutdown();
}

#[cfg(unix)]
#[test]
fn links_are_followed_nowhere_and_nobody_else_can_read_the_files() {
    use std::os::unix::fs::{MetadataExt as _, symlink};
    let p = phones();
    let [own, shared] = p.uploads().folders().map(Path::to_path_buf);
    let theirs = p.f.dir.join("theirs");
    std::fs::create_dir_all(theirs.join("uploads")).unwrap();
    std::fs::write(theirs.join("uploads/keep"), "x").unwrap();
    let kept = || theirs.join("uploads/keep").exists() && files_in(&theirs).len() == 1;
    // The attachments folder is a link: uploads go to the shared one.
    symlink(&theirs, &own).unwrap();
    p.uploads().sweep();
    let id = p.upload("a.txt", b"x");
    assert!(kept() && files_in(&shared) == [PathBuf::from("uploads").join(&id)]);
    let mode = |path: &Path| path.symlink_metadata().unwrap().mode() & 0o777;
    assert_eq!([mode(&shared), mode(&shared.join("uploads"))], [0o700; 2]);
    assert_eq!(mode(&shared.join("uploads").join(&id)), 0o600);
    // Back in order meanwhile, but it goes to the month of the folder it is in.
    std::fs::remove_file(&own).unwrap();
    let sent = p.content(&p.send("m", "x", &[&id]));
    assert!(sent.contains("-attachments.shared") || sent.contains(".shared/"), "{sent}");
    assert!(p.files() == (vec![], vec![]) && files_in(&shared).len() == 1);
    let file = shared.join(&files_in(&shared)[0]);
    assert_eq!((mode(&file), mode(file.parent().unwrap())), (0o600, 0o700));
    // The folder in it is a link.
    std::fs::create_dir_all(&own).unwrap();
    symlink(theirs.join("uploads"), own.join("uploads")).unwrap();
    p.uploads().sweep();
    p.upload("b.txt", b"x");
    assert!(kept());
    assert_eq!(files_in(&shared.join("uploads")).len(), 1);
}

/// `첨부 폴더 비우기` right after: a file that was uploaded minutes ago counts from when it went.
#[test]
fn emptying_the_folder_leaves_what_was_just_sent() {
    let p = phones();
    let id = p.upload("a.txt", b"x");
    let file = std::fs::File::options().write(true).open(p.own().join("uploads").join(&id)).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(600)).unwrap();
    drop(file);
    p.upload("still waiting", b"x");
    assert_eq!(p.send("m", "x", &[&id]).status, 200);
    attachments::empty_folder(&p.own(), &[]).unwrap();
    let (waiting, sent) = p.files();
    assert_eq!((waiting.len(), sent.len()), (1, 1));
}

/// Somebody emptied `uploads/` by hand.
#[test]
fn a_file_that_vanished_is_uploaded_again() {
    let p = phones();
    let there = |id: &str| p.own().join("uploads").join(id);
    let (id, half) = (p.upload("a.txt", b"x"), p.create("half", 2).json()["upload"].as_str().unwrap().to_string());
    let other = p.upload("b.txt", b"y");
    std::fs::remove_file(there(&id)).unwrap();
    std::fs::remove_file(there(&half)).unwrap();
    let refused = p.send("m", "x", &[&other, &id]);
    assert_eq!((refused.no(), refused.json()["uploads"].clone()), (gone(), json!([id])));
    assert_eq!(p.files(), (vec![PathBuf::from("uploads").join(&other)], vec![]));
    assert_eq!(p.put(&half, 0, b"x").no(), missing());
    assert_eq!(p.drop_upload(&half).no(), missing());
    assert_eq!(p.requests(), 0);
}

// ───── 나.7: the bodies ─────

#[test]
fn slow_pieces_take_two_places_and_ten_seconds_at_most() {
    let p = off_phones();
    let limits = crate::phone::limits();
    assert_eq!(limits.body, Duration::from_secs(10));
    p.f.hub.phone.set_limits(tiny_http::Limits { body: Duration::from_secs(3), ..limits });
    p.turn(true);
    p.ready();
    let (device, token) = p.connect("slow");
    let (_, other) = p.connect("other");
    let p = Phones { token, device, ..p };
    let id = p.create("a", 2000).json()["upload"].as_str().unwrap().to_string();
    // Longer than what is read with the head.
    let mut slow: Vec<TcpStream> = (0..2).map(|_| p.start_piece(&p.token, &id, 0, 2000)).collect();
    for wire in &mut slow {
        wire.write_all(b"x").unwrap();
    }
    let began = Instant::now();
    // Counted, not asked for: a piece to find out would take a place of its own.
    wait_until("the two are in", || p.uploads().pieces(&p.device) == 2);
    assert_eq!(p.put(&id, 0, b"").status, 503);
    let more: Vec<TcpStream> = (0..14)
        .map(|_| {
            let mut wire = p.start_piece(&p.token, &id, 0, 2000);
            wire.write_all(b"x").unwrap();
            wire
        })
        .collect();
    for mut wire in more {
        // Not to the end of the connection: what is left of the piece is waited for.
        let mut status = [0; 12];
        wire.read_exact(&mut status).unwrap();
        assert_eq!(&status, b"HTTP/1.1 503");
        assert_eq!(p.app("GET", "/api/ping", None)["ok"], true);
        assert_eq!(p.json(&other, "GET", &p.graph("brief"), &Value::Null).status, 200);
    }
    // None of these waited for the slow ones.
    let asked = began.elapsed();
    let late: Vec<_> = slow.into_iter().map(|wire| read_reply(wire).no()).collect();
    assert_eq!(late, [(408, "late".to_string()), (408, "late".to_string())]);
    assert!(asked < MOMENT, "{asked:?}");
    wait_until("free again", || p.put(&id, 0, b"").status == 200);
    assert_eq!(p.put(&id, 0, &[1; 2000]).json(), json!({ "offset": 2000 }));
    // What isn't a piece keeps its own limit.
    let long = json!({ "client_id": "x", "name": "a".repeat(64 * KB), "size": 1 });
    assert_eq!(p.ask("POST", "/api/uploads", long).no(), (413, "too_long".into()));
}

#[test]
fn a_full_disk_says_so_and_the_upload_goes_on_when_there_is_room() {
    let p = phones();
    let id = p.create("a", 200).json()["upload"].as_str().unwrap().to_string();
    assert_eq!(p.put(&id, 0, &[1; 100]).status, 200);
    p.uploads().hold.full.store(true, Ordering::Relaxed);
    let text = "PC에 파일을 저장하지 못했어요. PC의 디스크가 찼는지 확인해 주세요";
    assert_eq!(error(&p.put(&id, 100, &[2; 100])), no(500, "storage", text));
    let path = p.own().join("uploads").join(&id);
    assert_eq!(std::fs::read(&path).unwrap(), [1; 100]);
    p.uploads().hold.full.store(false, Ordering::Relaxed);
    assert_eq!(p.put(&id, 100, &[2; 100]).json(), json!({ "offset": 200 }));
    // The month's folder can't be made: the message says it, and the file waits on.
    let month = p.own().join(chrono::Local::now().format("%Y-%m").to_string());
    std::fs::write(&month, "in the way").unwrap();
    let refused = p.send("m", "x", &[&id]);
    assert_eq!(error(&refused), no(500, "storage", text));
    assert!(!refused.body.contains(HOST) && p.requests() == 0 && path.exists());
    std::fs::remove_file(&month).unwrap();
    assert_eq!(p.send("m", "x", &[&id]).status, 200);
    assert_eq!(std::fs::read(p.own().join(&p.files().1[0])).unwrap(), [[1; 100], [2; 100]].concat());
}

// ───── 나.8: `지금 전하기` ─────

#[test]
fn a_steer_goes_once_into_the_request_that_was_seen() {
    let p = phones();
    let conflict = |text: &str| no(409, "conflict", text);
    let words = |working: u64| json!({ "text": "words", "working_on": working });
    // It worked when the phone looked, and doesn't now.
    let ended = p.steer(words(1)).json();
    assert_eq!(ended, json!({ "queued": ended["queued"].as_u64().unwrap() }));
    let (working, waiting) = p.working();
    let chat = || p.ask("GET", &p.graph(&format!("brief?node={}", p.f.node)), Value::Null).json()["node"].clone();
    let shown = chat();
    assert_eq!((&shown["steer"], &shown["working_on"]), (&json!("ready"), &json!(working)));
    assert!(shown.get("working_for").is_none() && shown.get("steering").is_none(), "{shown}");
    // Which request it saw has to be told, and either words or a waiting message.
    for body in [
        json!({ "text": "words" }),
        json!({ "text": "words", "working_on": null }),
        json!({ "text": "words", "working_on": "7" }),
        json!({ "text": "words", "request": waiting, "working_on": working }),
        json!({ "attachments": ["x"], "request": waiting, "working_on": working }),
        json!({ "text": " ", "working_on": working }),
        json!({ "text": "words", "attachments": [1], "working_on": working }),
    ] {
        assert_eq!(p.steer(body.clone()).no(), (400, "unreadable".into()), "{body}");
    }
    let of =
        |request: u64| p.steer(json!({ "text": "", "attachments": [], "request": request, "working_on": working }));
    assert_eq!(error(&of(working)), conflict("이미 시작한 요청이에요"));
    assert_eq!(error(&of(9999)), conflict("대기 중인 내 메시지만 전할 수 있어요"));

    let added = || p.f.rt.lock().requests[&working].added.clone();
    let id = p.upload("a.txt", b"x");
    let body = json!({ "client_id": "s", "text": "use tabs", "attachments": [id], "working_on": working });
    let sent = p.steer(body.clone());
    assert_eq!((sent.status, sent.json()), (200, json!({ "joined": working })));
    assert_eq!(p.steer(body).body, sent.body);
    assert_eq!(added().len(), 1);
    let file = vec![p.own().join(&p.files().1[0])];
    assert_eq!(added()[0], attachments::compose_message("use tabs", &[], &file));
    assert_eq!(chat()["steering"], true);
    assert_eq!(of(waiting).json(), json!({ "joined": working }));
    assert_eq!(added().len(), 2);
    // The one it saw has ended: the words wait, and join no other.
    let late = p.steer(json!({ "text": "late", "working_on": 9999 })).json();
    let new = late["queued"].as_u64().unwrap();
    assert_eq!((late, added().len()), (json!({ "queued": new }), 2));
    assert_eq!(p.f.rt.lock().requests[&new].content, "late");

    p.cut_off();
    assert_eq!(p.steer(words(working)).no(), (401, "disconnected".into()));
    assert_eq!(added().len(), 2);
}

#[test]
fn the_open_chat_says_what_a_steer_would_do() {
    use crate::runtime::steer_allowed;
    let p = phones();
    let (working, _) = p.working();
    let chat = || p.ask("GET", &p.graph(&format!("brief?node={}", p.f.node)), Value::Null).json()["node"].clone();
    let with = |change: &dyn Fn(&mut crate::runtime::State)| {
        change(&mut p.f.rt.lock());
        let shown = chat();
        let s = p.f.rt.lock();
        let allowed = steer_allowed(p.f.node, &s.nodes[&p.f.node], &s.requests, None);
        assert_eq!(shown["steer"] == "ready", allowed.is_ok());
        shown
    };
    let other = p.others[0];
    let shown = with(&|s| s.requests.get_mut(&working).unwrap().from = Party::Node(other));
    assert_eq!((&shown["steer"], &shown["working_for"]), (&json!("ready"), &json!("agent-0")));
    let block = json!({ "runtime": Runtime::ClaudeCli, "scope": crate::quota::QuotaScope::Account, "reset_ms": 9 });
    let standin = json!({ "runtime": Runtime::CodexCli, "model": "", "since_ms": 1, "block": block });
    let standin: crate::runtime::Standin = serde_json::from_value(standin).unwrap();
    let shown = with(&|s| s.nodes.get_mut(&p.f.node).unwrap().standin = Some(standin.clone()));
    assert_eq!(shown["steer"], "standin");
    let shown = with(&|s| {
        let n = s.nodes.get_mut(&p.f.node).unwrap();
        (n.standin, n.status) = (None, Status::Idle);
    });
    assert!(shown.get("steer").is_none() && shown.get("working_on").is_none(), "{shown}");
}
