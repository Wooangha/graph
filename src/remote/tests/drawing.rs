//! `POST /api/drawing/flow` on both ports (docs/phone-screens-spec.md 12.6, 3 and 4).

use super::phone::{HOST, heads, phones, wait_until};
use super::*;
use crate::drawing::flow;

const PATH: &str = "/api/drawing/flow";
const SMALL: &str = "flowchart TD\na[\"하나\"] --> b[\"둘\"]";

/// As it goes to the app's port: the status and the body.
fn post(p: &super::phone::Phones, token: &str, body: &str) -> (u16, String) {
    let mut wire = TcpStream::connect(("127.0.0.1", p.f.server.port())).unwrap();
    let length = body.len();
    let head = format!("Host: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n");
    write!(wire, "POST {PATH} HTTP/1.1\r\n{head}Content-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
    let reply = super::phone::read_reply(wire);
    (reply.status, reply.body)
}

fn nodes(count: usize) -> String {
    format!("flowchart TD\n{}", (0..count).map(|i| format!("n{i}\n")).collect::<String>())
}

#[test]
fn both_ports_draw_a_flowchart_and_refuse_what_they_cannot() {
    let p = phones();
    let app = p.f.server.token().to_string();
    let both = |body: &Value| {
        let (status, told) = post(&p, &app, &body.to_string());
        let phone = p.ask("POST", PATH, body.clone());
        (status, serde_json::from_str::<Value>(&told).unwrap(), phone)
    };
    let (status, drawn, phone) = both(&json!({ "code": SMALL }));
    assert_eq!((status, phone.status, &phone.json()), (200, 200, &drawn));
    assert_eq!(drawn["nodes"][1]["lines"], json!(["둘"]));
    // The width that isn't told, and what a width is cut to.
    let row = (0..9).map(|i| format!("n{i}[\"할 일 {i}\"]\n")).collect::<String>();
    let row = format!("flowchart TD\n{row}");
    let at = |width: Value| both(&json!({ "code": row, "width": width })).1;
    assert_eq!(both(&json!({ "code": row })).1, at(json!(334)));
    assert_eq!(at(json!(null)), at(json!(334.0)));
    assert!(
        at(json!(1)) == at(json!(200)) && at(json!(-1e300)) == at(json!(200)) && at(json!(1e300)) == at(json!(1200))
    );
    assert_ne!(at(json!(200)), at(json!(334)));

    // What can't be drawn is told in the app's own words.
    let just_too_long = format!("{SMALL}{}", " ".repeat(16_385 - SMALL.len()));
    let edges = "a --> b\n".repeat(81);
    for code in [
        just_too_long.as_str(),
        &nodes(41),
        &format!("flowchart TD\n{edges}"),
        "flowchart TD\na[\"하나\"] ==> b",
        "flowchart TD\na[\"하나\"]\na[\"둘\"]",
        "sequenceDiagram\na->>b: x",
        "",
        "flowchart TD",
    ] {
        let why = flow::read(code, code.len()).unwrap_err().without_source();
        let (status, told, phone) = both(&json!({ "code": code }));
        assert_eq!((status, &told), (422, &json!({ "error": why })), "{code:.60}");
        assert_eq!(phone.status, 422);
        assert_eq!(phone.json(), json!({ "error": why, "code": "not_drawn" }));
    }
    let fits = format!("{SMALL}{}", " ".repeat(16_384 - SMALL.len()));
    let (status, _, phone) = both(&json!({ "code": fits }));
    assert_eq!((status, phone.status), (200, 200));

    // What isn't asked rightly.
    for body in [
        json!({}),
        json!(null),
        json!([]),
        json!({ "code": 1 }),
        json!({ "code": [SMALL] }),
        json!({ "code": SMALL, "width": "334" }),
        json!({ "code": SMALL, "width": true }),
    ] {
        let (status, _, phone) = both(&body);
        assert_eq!((status, phone.no()), (400, (400, "unreadable".into())), "{body}");
    }
    assert_eq!(post(&p, &app, "{\"code\":").0, 400);
    assert_eq!(p.raw("POST", PATH, &heads(&p.token), "{\"code\":").no(), (400, "unreadable".into()));
    // Whom it isn't for.
    let body = json!({ "code": SMALL }).to_string();
    assert_eq!(post(&p, "", &body).0, 401);
    assert_eq!(post(&p, &p.token, &body).0, 401);
    assert_eq!(p.raw("POST", PATH, &heads(""), &body).no(), (401, "disconnected".into()));
    assert_eq!(p.raw("POST", PATH, &heads(&app), &body).no(), (401, "disconnected".into()));
    // The phones' port has its own limits: by the body, the host and the kind.
    let long = json!({ "code": "x".repeat(65 * 1024) });
    let (status, told, phone) = both(&long);
    assert_eq!(phone.no(), (413, "too_long".into()));
    assert_eq!((status, told["error"].as_str()), (422, Some("그림 원문은 16,384바이트까지예요")));
    let bearer = format!("Authorization: Bearer {}\r\n", p.token);
    let elsewhere = format!("Host: evil\r\nContent-Type: application/json\r\n{bearer}");
    assert_eq!(p.raw("POST", PATH, &elsewhere, &body).no(), (421, "host".into()));
    for kind in ["", "Content-Type: text/plain\r\n", "Content-Type: application/x-www-form-urlencoded\r\n"] {
        assert_eq!(
            p.raw("POST", PATH, &format!("Host: {HOST}\r\n{kind}{bearer}"), &body).no(),
            (415, "not_json".into())
        );
    }
}

/// Two of a device at once; another device has two of its own.
#[test]
fn a_phone_has_two_flowcharts_in_work_at_most() {
    let p = phones();
    let body = json!({ "code": format!("{SMALL}{}", " ".repeat(2000)) });
    let mut held: Vec<_> = (0..2).map(|_| p.halfway(PATH, &body)).collect();
    // Their heads may be read a little later than they are sent.
    let third = std::cell::RefCell::new(None);
    wait_until("both are in work", || {
        let r = p.ask("POST", PATH, body.clone());
        let refused = r.status != 200;
        third.replace(Some(r));
        refused
    });
    assert_eq!(third.take().unwrap().no(), (503, "busy".into()));
    let (_, other) = p.connect("another");
    assert_eq!(p.json(&other, "POST", PATH, &body).status, 200);
    // The app's port has no such limit, and nothing else of this phone's waits.
    assert_eq!(post(&p, p.f.server.token(), &body.to_string()).0, 200);
    assert_eq!(p.ask("GET", "/api/ping", Value::Null).status, 200);
    assert_eq!(held.pop().unwrap().finish().status, 200);
    wait_until("a place is free", || p.ask("POST", PATH, body.clone()).status == 200);
    // One that ends without its body gives its place back too, and so does one that is refused.
    drop(held);
    for _ in 0..3 {
        wait_until("refused", || p.ask("POST", PATH, json!({ "code": 1 })).status == 400);
    }
    wait_until("both are free", || {
        let one = p.halfway(PATH, &body);
        let also = p.ask("POST", PATH, body.clone()).status == 200;
        one.finish().status == 200 && also
    });
}

/// It changes nothing, so a backend that is stopping still does it, and it opens and saves nothing.
#[test]
fn a_flowchart_needs_no_graph_and_leaves_nothing() {
    let p = phones();
    let files = || {
        let mut all = Vec::new();
        let mut folders = vec![p.f.dir.clone()];
        while let Some(folder) = folders.pop() {
            for e in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap()) {
                if e.file_type().unwrap().is_dir() { folders.push(e.path()) } else { all.push(e.path()) }
            }
        }
        all.retain(|path| path.extension().is_none_or(|e| e != "tmp"));
        all.sort();
        all
    };
    let before = files();
    let secret = p.f.dir.display().to_string();
    // The runtime's lock is somebody else's all the while.
    let lock = p.f.rt.lock();
    for code in [SMALL, "flowchart TD\na ==> b"] {
        let body = json!({ "code": code });
        let app = post(&p, p.f.server.token(), &body.to_string());
        let phone = p.ask("POST", PATH, body);
        assert_eq!(app.0, phone.status);
        assert!(!app.1.contains(&secret) && !phone.body.contains(&secret), "{} {}", app.1, phone.body);
    }
    drop(lock);
    assert!(p.f.hub.loaded(&p.closed).is_none());
    assert_eq!(files(), before);
    assert!(p.f.hub.gate.close(Duration::ZERO));
    let body = json!({ "code": SMALL });
    assert_eq!(post(&p, p.f.server.token(), &body.to_string()).0, 200);
    assert_eq!(p.ask("POST", PATH, body).status, 200);
    p.f.hub.gate.reopen();
}

/// 16 KB that are nothing but quotes, ends of statements or one long chain end while they are read.
#[test]
fn a_full_block_of_nonsense_is_refused_soon() {
    for (what, piece) in [
        ("quotes", "\""),
        ("ends", ";"),
        ("lines", "-->b;a"),
        ("chain", " --> a"),
        ("boxes", "a[\""),
        ("ands", " & a"),
        ("letters", "가"),
    ] {
        // Ends of statements alone are nothing to draw; after a box they would only be left out.
        let head = if what == "ends" { "flowchart TD\n" } else { "flowchart TD\na" };
        let code = format!("{head}{}", piece.repeat((16_384 - head.len()) / piece.len()));
        let start = Instant::now();
        let told = super::super::drawing::flow(&json!({ "code": code }));
        println!("{what}: {:?}, {:?}", start.elapsed(), told.as_ref().map(|_| ()).map_err(|e| &e.0));
        assert_eq!(told.unwrap_err().0, 422, "{what}");
        assert!(start.elapsed() < Duration::from_secs(10), "{what}: {:?}", start.elapsed());
    }
}
