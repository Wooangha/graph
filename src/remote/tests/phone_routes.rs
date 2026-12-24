//! 2a.2: every route there is, asked for with a phone's token over real HTTP. What
//! docs/mobile-spec.md 4.4 doesn't name is a 403 and changes nothing, and what it names tells
//! nothing private.

use super::phone::{HOST, Phones, heads, phones};
use super::*;
use crate::runtime::{LogEntry, Status};

/// The routes as the source has them, and what to ask for to get there: after `/api/`, for the
/// graph-less form and that of a graph alike. **A new route has to be written here too**: it is
/// closed to phones (4.4) until it is in `Asked::of`, and this proves it.
const ROUTES: &[(&str, &[&str])] = &[
    // `route`, for the whole backend.
    (r#"Get ["api", "models"]"#, &["GET models"]),
    (r#"Get ["api", "ping"]"#, &["GET ping"]),
    (r#"Get ["api", "health"]"#, &["GET health"]),
    (r#"Post ["api", "health", "refresh"]"#, &["POST health/refresh"]),
    (
        r#"Post ["api", "runtime", cli, op @ ("install" | "update" | "cancel")]"#,
        &["POST runtime/claude/install", "POST runtime/codex/update", "POST runtime/agy/cancel"],
    ),
    (r#"Get ["api", "fs", "list"]"#, &["GET fs/list?path=/"]),
    (r#"Post ["api", "fs", "mkdir"]"#, &["POST fs/mkdir"]),
    (
        r#"_ ["api", "phone", rest @ ..]"#,
        &[
            "GET phone",
            "GET phone?card=1&again=1",
            "PUT phone",
            "POST phone/code",
            "DELETE phone/code",
            "DELETE phone/device/{device}",
            "DELETE phone/devices",
        ],
    ),
    (r#"Get ["api", "daemon", "log"]"#, &["GET daemon/log"]),
    (r#"Get ["api", "quota", "claude"]"#, &["GET quota/claude"]),
    (r#"Post ["api", "drawing", "flow"]"#, &["POST drawing/flow"]),
    (r#"Post ["api", "attachments"]"#, &["POST attachments"]),
    (r#"Get ["api", "graphs"]"#, &["GET graphs"]),
    (r#"Get ["api", "inbox"]"#, &["GET inbox"]),
    (r#"Get ["api", "g", gid, "request", id]"#, &["GET request/900"]),
    (r#"Get ["api", "g", gid, "request", id, "flow"]"#, &["GET request/900/flow"]),
    (r#"Get ["api", "g", gid, "brief"]"#, &["GET brief?node={node}"]),
    (r#"Get ["api", "g", gid, "map"]"#, &["GET map"]),
    (r#"Post ["api", "g", gid, "open"]"#, &["POST open"]),
    (r#"Post ["api", "blocks", runtime, scope, "wait"]"#, &["POST blocks/claude/account/wait"]),
    (r#"Post ["api", "blocks", runtime, scope, "standin"]"#, &["POST blocks/claude/account/standin"]),
    (r#"Get ["api", "quota"]"#, &["GET quota"]),
    (
        r#"Post ["api", "store", op]"#,
        &[
            "POST store/ensure_workspace",
            "POST store/open_workspace",
            "POST store/create_graph",
            "POST store/rename_graph",
            "POST store/move_graph_workspace",
            "POST store/delete_graph",
            "POST store/toggle_workspace_collapsed",
            "POST store/remove_workspace",
            "POST store/set_active",
        ],
    ),
    (r#"Get ["api", "settings"]"#, &["GET settings"]),
    (r#"Put ["api", "settings"]"#, &["PUT settings"]),
    (r#"Post ["api", "shutdown"]"#, &["POST shutdown"]),
    (r#"Get ["api", "terminal"]"#, &["GET terminal"]),
    (r#"Post ["api", "terminal", "run"]"#, &["POST terminal/run"]),
    (r#"Post ["api", "terminal", "stop"]"#, &["POST terminal/stop"]),
    // Those of a graph.
    (r#" ["api", "g", gid, rest @ ..]"#, &["GET g/{g}", "POST g/{g}/none"]),
    (r#" ["api", "state"]"#, &["GET state"]),
    (r#"Get ["api", "state"]"#, &["GET state"]),
    (r#"Post ["api", "mirror"]"#, &["POST mirror"]),
    (r#"Put ["api", "graph"]"#, &["PUT graph"]),
    (r#"Post ["api", "reserve_ids"]"#, &["POST reserve_ids"]),
    (
        r#"Get ["api", "node", id, "log"]"#,
        &[
            "GET node/{node}/log",
            "GET node/{node}/log?since=0",
            "GET node/{node}/log?last=100&max_text=2000",
            "GET node/{node}/log?before=99&limit=5",
            "GET node/{node}/log?only=11",
        ],
    ),
    (r#"Get ["api", "requests"]"#, &["GET requests", "GET requests?before=950&limit=2"]),
    (r#"Get ["api", "node", id, "full_log"]"#, &["GET node/{node}/full_log", "GET node/{node}/full_log?before=9"]),
    (r#"Post ["api", "node", id, "message"]"#, &["POST node/{node}/message"]),
    (r#"Post ["api", "question", id, "answer"]"#, &["POST question/901/answer"]),
    (r#"Post ["api", "request", id, "retry"]"#, &["POST request/900/retry"]),
    (
        r#"Post ["api", "node", id, action]"#,
        &[
            "POST node/{node}/message",
            "POST node/{node}/stop",
            "POST node/{node}/steer",
            "POST node/{node}/standin",
            "POST node/{node}/retry_now",
            "POST node/{node}/reset",
            "POST node/{node}/clear_log",
            "POST node/{node}/archive",
        ],
    ),
    (r#"Post ["api", "request", id, "cancel"]"#, &["POST request/900/cancel"]),
    (r#"Post ["api", "request", id, "edit"]"#, &["POST request/900/edit"]),
    (r#"Post ["api", "stop_all"]"#, &["POST stop_all"]),
    (r#"Post ["api", "continue"]"#, &["POST continue"]),
    (r#"Post ["api", "discard"]"#, &["POST discard"]),
    (r#"Post ["api", "reset_all_sessions"]"#, &["POST reset_all_sessions"]),
    (r#"Post ["api", "reset_usage"]"#, &["POST reset_usage"]),
    (r#"Post ["api", "clear_completed_requests"]"#, &["POST clear_completed_requests"]),
    (r#"Post ["api", "graph_undo"]"#, &["POST graph_undo"]),
    (r#"Post ["api", "agent"]"#, &["POST agent"]),
    (r#"Post ["api", "edge"]"#, &["POST edge"]),
    (r#"Delete ["api", "edge"]"#, &["DELETE edge"]),
    // `handle_http`, before `route`.
    (r#"path == "/api/attachments/raw""#, &["GET attachments/raw?path={dir}/private.png"]),
    (r#"path == "/api/attachments/file""#, &["POST attachments/file?name=x.txt"]),
];

/// Spec 4.4 word for word; `DELETE /api/phone/me` is asked last, as it ends the connection.
const ALLOWED: &[&str] = &[
    "GET /api/ping",
    "GET /api/graphs",
    "GET /api/inbox",
    "POST /api/g/{g}/open",
    "GET /api/g/{g}/brief",
    "GET /api/g/{g}/map",
    "GET /api/g/{g}/requests",
    "GET /api/g/{g}/request/900",
    "GET /api/g/{g}/request/900/flow",
    "GET /api/g/{g}/node/{node}/log",
    "POST /api/g/{g}/node/{node}/message",
    "POST /api/g/{g}/node/{node}/steer",
    "POST /api/g/{g}/node/{node}/stop",
    "POST /api/g/{g}/question/901/answer",
    "POST /api/g/{g}/request/900/cancel",
    "POST /api/g/{g}/request/900/retry",
    "POST /api/g/{g}/stop_all",
    "POST /api/g/{g}/continue",
    "POST /api/uploads",
    "PUT /api/uploads/{id}",
    "DELETE /api/uploads/{id}",
    "POST /api/drawing/flow",
    "DELETE /api/phone/me",
];

/// `src` from the line that starts with `from` to the end of that function.
fn function<'a>(src: &'a str, from: &str) -> &'a str {
    let start = src.find(from).unwrap_or_else(|| panic!("no `{from}`"));
    let body = &src[start..];
    let ends = ["\n}\n", "\n    }\n"].iter().filter(|end| from.starts_with(' ') == end.starts_with("\n "));
    &body[..ends.filter_map(|end| body.find(end)).min().unwrap()]
}

/// The routes in the source, as [`ROUTES`] writes them.
fn routes_in_the_source() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let route = function(include_str!("../routes.rs"), "pub(super) fn route<'a>(");
    for (at, _) in route.match_indices("[\"api\"") {
        let mut depth = 0;
        let end = route[at..].find(|c| {
            depth += i32::from(c == '[') - i32::from(c == ']');
            depth == 0
        });
        let pieces = route[at..=at + end.unwrap()].split_whitespace().collect::<Vec<_>>().join(" ");
        // `(Get, [` or, where every method goes there, only the path.
        let before = route[..at].trim_end();
        let method = before.strip_suffix(',').and_then(|m| m.rsplit(['(', ' ']).next()).unwrap_or_default();
        let method = method.rsplit("::").next().unwrap_or_default();
        out.push(format!("{method} {}", pieces.replace(",]", "]")));
    }
    let http = function(include_str!("../server.rs"), "pub(super) fn handle_http(");
    out.extend(http.match_indices("path == \"/api/").map(|(at, found)| {
        let rest = &http[at + found.len()..];
        format!("{found}{}\"", &rest[..rest.find('"').unwrap()])
    }));
    out.sort();
    out.dedup();
    out
}

#[test]
fn a_new_route_is_written_in_the_table_and_the_allow_list_is_the_specs() {
    let mut table: Vec<&str> = ROUTES.iter().map(|(route, _)| *route).collect();
    table.sort();
    assert_eq!(routes_in_the_source(), table, "add the route to `ROUTES`, and think about phones (mobile spec 4.4)");
    // Routes that have more routes in them.
    let inside = |src: &str, from: &str, prefix: &str| {
        let body = function(src, from);
        for (at, _) in body.match_indices("\" =>") {
            let name = body[..at].rsplit('"').next().unwrap();
            let path = format!("POST {prefix}{name}");
            assert!(ROUTES.iter().any(|(_, asks)| asks.contains(&path.as_str())), "{path} is not in the table");
        }
    };
    inside(include_str!("../routes.rs"), "pub(super) fn node_action(", "node/{node}/");
    inside(include_str!("../../daemon.rs"), "    pub fn store_op(", "store/");
    // What the app asks of the phone link: every one of them is asked for above.
    let app = function(include_str!("../phone_port.rs"), "    pub(super) fn app_api(");
    assert_eq!(app.matches("(Get, [").count() + app.matches("(Put, [").count(), 2);
    assert_eq!(app.matches("(Post, [").count() + app.matches("(Delete, [").count(), 3);
    // The spec's table, as it is written there.
    let spec = include_str!("../../../docs/mobile-spec.md");
    let table = spec.split("### 4.4 ").nth(1).unwrap().split("| 방법 | 길 |").nth(1).unwrap();
    let mut told: Vec<String> = Vec::new();
    for line in table.lines().skip(2).take_while(|line| line.starts_with('|')) {
        let method = line.split('|').nth(1).unwrap().trim();
        told.extend(line.split('`').skip(1).step_by(2).map(|path| format!("{method} {path}")));
    }
    let mut allowed: Vec<String> = ALLOWED
        .iter()
        .map(|a| a.replace("node/{node}", "node/{id}").replace("request/900", "request/{id}").replace("901", "{id}"))
        .collect();
    allowed.sort();
    told.sort();
    assert_eq!(allowed, told);
}

const SECRET: &str = "M4RKER";

/// Marks what must not leave this PC by a phone, wherever the backend has it.
fn mark(p: &Phones) {
    let f = &p.f;
    boss_asks(f, 900, 901, &["yes", "no"]);
    let mut s = f.rt.lock();
    s.graph.workspace = format!("/{SECRET}/workspace");
    for id in [f.node, p.others[0]] {
        let n = s.graph.node_mut(id).unwrap();
        n.system_prompt = format!("{SECRET} instructions");
        n.description = format!("{SECRET} role");
        n.workdir = format!("/{SECRET}/folder");
        let st = s.nodes.get_mut(&id).unwrap();
        st.session_id = Some(format!("{SECRET}-session"));
        let edit = |seq, text: &str| LogEntry {
            seq,
            kind: LogKind::System,
            text: text.into(),
            details: Some(format!("{SECRET} instructions before and after")),
            ..Default::default()
        };
        st.log.push(edit(11, "edited an agent"));
        st.log.push(LogEntry { kind: LogKind::ToolResult, ..edit(12, "edited another") });
    }
    // A group of one, with settings of its own, and an edge to it.
    let group = crate::model::Group {
        id: 77,
        name: "team".into(),
        description: format!("{SECRET} what the group is for"),
        members: vec![p.others[0]],
        max_members: 4321,
        ..Default::default()
    };
    s.graph.groups.push(group);
    s.graph.node_mut(p.others[0]).unwrap().group = Some(77);
    s.graph.edges.push(crate::model::Edge { from: f.node, to: 77 });
    // The app's list of graphs has the error's text, for its notice.
    let st = s.nodes.get_mut(&p.others[0]).unwrap();
    st.status = Status::Error;
    let text = format!("no folder /{SECRET}/folder");
    st.log.push(LogEntry { seq: 13, kind: LogKind::Error, text, ..Default::default() });
    drop(s);
    f.hub.set_save_error(&f.hub.active().unwrap().id, &format!("/{SECRET}/store: disk full"));
    std::fs::write(f.dir.join("private.png"), "x").unwrap();
}

struct Ask {
    method: String,
    path: String,
}

fn asks(p: &Phones) -> Vec<Ask> {
    let g = p.f.hub.active().unwrap().id.clone();
    let fill = |s: &str| {
        s.replace("{g}", &g)
            .replace("{node}", &p.f.node.to_string())
            .replace("{device}", &p.device)
            .replace("{dir}", &p.f.dir.display().to_string())
    };
    let mut out = Vec::new();
    for (_, asks) in ROUTES {
        for ask in *asks {
            let (method, path) = ask.split_once(' ').unwrap();
            for path in [format!("/api/{path}"), format!("/api/g/{{g}}/{path}")] {
                out.push(Ask { method: method.into(), path: fill(&path) });
            }
        }
    }
    out
}

fn is_allowed(p: &Phones, method: &str, path: &str) -> bool {
    let g = p.f.hub.active().unwrap().id.clone();
    let path = path.split('?').next().unwrap();
    ALLOWED.iter().any(|a| a.replace("{g}", &g).replace("{node}", &p.f.node.to_string()) == format!("{method} {path}"))
}

/// All that a request could have changed, as the app sees it.
fn all(p: &Phones) -> Value {
    let mut state = p.app("GET", "/api/state", None);
    state["version"] = Value::Null;
    // It only passes.
    for r in state["requests"].as_array_mut().unwrap() {
        r["waited_ms"] = Value::Null;
    }
    let graphs = p.app("GET", "/api/graphs", None);
    let mut phone = p.app("GET", "/api/phone", None);
    // It counts the answers.
    phone["stamp"] = Value::Null;
    for d in phone["devices"].as_array_mut().unwrap() {
        d["last_used_ms"] = Value::Null;
    }
    let mut files: Vec<String> = std::fs::read_dir(&p.f.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| !name.ends_with(".tmp"))
        .collect();
    files.sort();
    json!([state, graphs, phone, p.app("GET", "/api/settings", None), p.app("GET", "/api/terminal", None), files])
}

#[test]
fn a_phone_is_refused_whatever_the_spec_does_not_name_and_nothing_changes() {
    let p = phones();
    mark(&p);
    let before = all(&p);
    let mut refused = 0;
    // Bodies that would do something if they got through.
    let body = json!({
        "enabled": false, "command": "true", "name": "x", "content": "x", "text": "x", "on": true, "id": 1,
        "parent": p.f.dir, "path": p.f.dir.join("made"), "from": 1, "to": 2, "archived": true, "force": true,
    });
    for Ask { method, path } in asks(&p) {
        if is_allowed(&p, &method, &path) {
            continue;
        }
        let r = p.ask(&method, &path, body.clone());
        assert_eq!(r.no(), (403, "not_allowed".into()), "{method} {path}");
        assert!(!r.body.contains(SECRET), "{method} {path}: {}", r.body);
        refused += 1;
        // Written another way it is no other route.
        let plain = path.split('?').next().unwrap();
        let rest = plain.strip_prefix("/api/").unwrap();
        for other in [
            format!("//api/{rest}"),
            format!("/api//{rest}"),
            format!("{plain}/"),
            format!("/api%2F{rest}"),
            format!("/api/ping/../{rest}"),
            format!("/api/{}", rest.replacen('/', "%2F", 1)),
            format!("/./api/{rest}"),
            format!("http://{HOST}{plain}"),
        ] {
            let r = p.ask(&method, &other, Value::Null);
            assert_eq!(r.no(), (403, "not_allowed".into()), "{method} {other}");
        }
    }
    assert!(refused > 80, "{refused}");
    // The allowed paths with another method.
    let g = p.f.hub.active().unwrap().id.clone();
    for allowed in ALLOWED {
        let (method, path) = allowed.split_once(' ').unwrap();
        let path = path.replace("{g}", &g).replace("{node}", &p.f.node.to_string());
        let others = ["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"].into_iter();
        for other in others.filter(|m| *m != method && !is_allowed(&p, m, &path)) {
            assert_eq!(p.ask(other, &path, Value::Null).no(), (403, "not_allowed".into()), "{other} {path}");
        }
        // Without a body in the answer, so only its status.
        assert_eq!(p.raw("HEAD", &path, &heads(&p.token), "").status, 403, "HEAD {path}");
    }
    let after = all(&p);
    assert!(before == after, "{before}\n{after}");
    assert!(before.to_string().contains(SECRET), "the marks are there to be found");
}

#[test]
fn what_a_phone_gets_has_nothing_private_in_it() {
    let p = phones();
    mark(&p);
    let g = p.f.hub.active().unwrap().id.clone();
    let mut seen = Vec::new();
    // The reading first: stopping everything ends what there is to see.
    let mut asks = asks(&p);
    asks.sort_by_key(|a| a.method != "GET");
    for Ask { method, path } in asks.iter().filter(|a| is_allowed(&p, &a.method, &a.path)) {
        let body = json!({ "content": "x", "text": "yes", "working_on": 900, "code": "flowchart TD\na --> b" });
        let r = p.ask(method, path, if method == "GET" { Value::Null } else { body });
        assert!(matches!(r.status, 200 | 409), "{method} {path}: {} {}", r.status, r.body);
        assert!(!r.body.contains(SECRET) && !r.head.contains(SECRET), "{method} {path}: {}", r.body);
        assert!(!r.body.contains(&p.f.dir.display().to_string()), "{method} {path}: {}", r.body);
        seen.push((format!("{method} {path}"), r));
    }
    let of = |what: &str| {
        let what = what.replace("{g}", &g).replace("{node}", &p.f.node.to_string());
        seen.iter().find(|(asked, _)| *asked == what).unwrap_or_else(|| panic!("{what}")).1.json()
    };
    // Sorted: with the app, `serde_json` keeps them as they were put in.
    let keys = |v: &Value| {
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&of("GET /api/ping")), ["access", "app_version", "build_id", "ok", "started_ms"]);
    let graphs = of("GET /api/graphs");
    assert_eq!(keys(&graphs), ["inbox_rev", "index", "started_ms", "status"]);
    assert_eq!(keys(&graphs["index"]), ["graphs"]);
    assert_eq!(
        graphs["index"]["graphs"],
        json!([{ "id": g, "name": "test" }, { "id": p.closed, "name": "closed one" }])
    );
    assert_eq!(keys(&graphs["status"]), [g.as_str()]);
    assert_eq!(keys(&graphs["status"][&g]), ["errors", "limited", "paused", "questions", "retrying", "running"]);
    // The map by the spec's own words (11.2): what it has besides a number is a group's name.
    let map = of("GET /api/g/{g}/map");
    assert_eq!(keys(&map), ["edges", "groups", "places", "rev"]);
    assert_eq!(map["groups"], json!([{ "id": 77, "name": "team", "members": [p.others[0]] }]));
    assert_eq!(map["edges"], json!([[p.f.node, 77]]));
    assert!(map["places"].as_array().unwrap().iter().flat_map(|p| p.as_array().unwrap()).all(Value::is_i64));
    assert_eq!(map["rev"], of("GET /api/g/{g}/brief?node={node}")["map"]);
    // An error is told by its state, never in its words.
    let brief = of("GET /api/g/{g}/brief?node={node}");
    assert_eq!(brief["nodes"][1]["status"], "error");
    assert!(["asks", "now", "says", "last"].iter().all(|line| brief["nodes"][1].get(line).is_none()), "{brief}");
    let inbox = of("GET /api/inbox");
    assert_eq!(keys(&inbox), ["questions", "replies"]);
    assert_eq!(
        (&inbox["questions"][0]["id"], &inbox["questions"][0]["ask"]["options"][1]),
        (&json!(901), &json!({ "label": "no" }))
    );
    // `details` are left out, and that isn't told as something cut.
    for query in ["", "?since=0", "?last=100&max_text=2000"] {
        let log = of(&format!("GET /api/g/{{g}}/node/{{node}}/log{query}"));
        let line = log["entries"].as_array().unwrap().iter().find(|e| e["seq"] == 12).unwrap().clone();
        assert_eq!(line["text"], "edited another");
        assert!(line.get("cut").is_none() && line.get("details").is_none(), "{line}");
    }
    assert_eq!(of("GET /api/g/{g}/node/{node}/log?only=11")["entries"].as_array().unwrap().len(), 1);
    // The app's own token still gets them.
    let mine = p.app("GET", &format!("/api/g/{g}/node/{}/log?only=11", p.f.node), None);
    assert!(mine.to_string().contains(SECRET), "{mine}");
}

/// What the page reads is there, with the same values as on the other port.
#[test]
fn a_phone_reads_the_same_brief_requests_and_questions_as_the_console() {
    let p = phones();
    boss_asks(&p.f, 900, 901, &["yes"]);
    {
        let mut s = p.f.rt.lock();
        s.requests.get_mut(&900).unwrap().reply = Some("reply".into());
        s.requests.get_mut(&900).unwrap().finished_ms = Some(7);
        s.requests.get_mut(&900).unwrap().added = vec!["added".into()];
        let st = s.nodes.get_mut(&p.f.node).unwrap();
        st.turns = 3;
        st.failure_kind = Some(crate::runtime::health::FailureKind::Network);
        (st.status, st.active) = (Status::Running, Some(900));
        // One with a last answer, and a request that is open between two.
        let other = p.others[0];
        let answer = LogEntry { ms: 5, kind: LogKind::Assistant, text: "done".into(), ..Default::default() };
        s.nodes.get_mut(&other).unwrap().log.push(answer);
        s.requests.insert(
            950,
            crate::runtime::Request {
                id: 950,
                from: Party::Node(other),
                to: p.f.node,
                open: true,
                content: "x".into(),
                ..Default::default()
            },
        );
    }
    // The agent is taking the user's words.
    p.f.rt.steer(p.f.node, "words".into(), None, Some(900)).unwrap();
    let b = p.app("GET", &p.graph("brief"), None);
    assert!(b["nodes"][0]["asks"].is_string() && b["nodes"][1]["last"] == "done" && b["live"].is_array(), "{b}");
    assert!(b["jobs"].is_array() && b["talk"] == p.f.node && b["nodes"][0]["does"].is_string(), "{b}");
    for path in ["brief", "map", &format!("brief?node={}", p.f.node), "requests", "request/900", "request/900/flow"] {
        let (mine, phone) = (p.app("GET", &p.graph(path), None), p.ask("GET", &p.graph(path), Value::Null).json());
        let (mut mine, mut phone) = (mine, phone);
        // The questions in full have more in the app: which question it is asked to, and how it ended.
        for v in [&mut mine, &mut phone] {
            if let Some(ask) = v.get_mut("ask").and_then(Value::as_object_mut) {
                ask.remove("to_user");
            }
        }
        // The only field of a brief that phones don't get (phone-screens spec 2.6).
        for n in mine.get_mut("nodes").and_then(Value::as_array_mut).into_iter().flatten() {
            n.as_object_mut().unwrap().remove("now");
        }
        assert_eq!(phone, mine, "{path}: a field the page may use is missing");
    }
    // A line with everything a line can have. Left out on purpose: what only the app shows.
    let whole = LogEntry {
        time: "10:00:00".into(),
        ms: 1,
        sent_time: Some("09:59:00".into()),
        kind: LogKind::UserIn,
        text: "words that joined".into(),
        seq: 40,
        req_id: Some(900),
        peer: Some("boss".into()),
        tool_name: Some("Bash".into()),
        call_id: Some("call".into()),
        note: Some("why".into()),
        turn_id: Some(3),
        turn_req: Some(900),
        usage: Some(Default::default()),
        // With `details` the app's line says it is cut, a phone's doesn't (see the test above).
        details: None,
        graph_edit: Some(1),
        graph_edit_kind: Some(crate::runtime::GraphEditLine::Caller),
        joined: true,
    };
    p.f.rt.lock().nodes.get_mut(&p.f.node).unwrap().log.push(whole);
    let path = p.graph(&format!("node/{}/log?last=100&max_text=2000", p.f.node));
    let (mut mine, phone) = (p.app("GET", &path, None), p.ask("GET", &path, Value::Null).json());
    // Only the app counts the lines.
    mine.as_object_mut().unwrap().remove("log_len");
    for line in mine["entries"].as_array_mut().unwrap() {
        let line = line.as_object_mut().unwrap();
        for own in ["sent_time", "turn_req", "usage", "graph_edit", "graph_edit_kind"] {
            line.remove(own);
        }
    }
    assert_eq!(mine["entries"].as_array().unwrap().last().unwrap()["joined"], true);
    assert_eq!(phone, mine, "log: a field the page may use is missing");
    let tag = p.ask("GET", &p.graph("brief"), Value::Null).json()["tag"].as_str().unwrap().to_string();
    let same = p.ask("GET", &p.graph(&format!("brief?tag={tag}")), Value::Null);
    assert_eq!(same.json(), json!({ "same": true }));
}

/// A graph that isn't open says so everywhere, and only `open` opens it.
#[test]
fn a_closed_graph_is_opened_by_its_button_only() {
    let p = phones();
    let g = |rest: &str| format!("/api/g/{}/{rest}", p.closed);
    let brief = p.ask("GET", &g("brief"), Value::Null).json();
    assert_eq!(brief, json!({ "open": false, "name": "closed one", "auto_resume": brief["auto_resume"] }));
    for (method, path) in [
        ("GET", "map"),
        ("GET", "requests"),
        ("GET", "request/1"),
        ("GET", "request/1/flow"),
        ("GET", "node/1/log"),
        ("POST", "node/1/message"),
        ("POST", "node/1/steer"),
        ("POST", "node/1/stop"),
        ("POST", "question/1/answer"),
        ("POST", "request/1/cancel"),
        ("POST", "request/1/retry"),
        ("POST", "stop_all"),
        ("POST", "continue"),
    ] {
        let r = p.ask(method, &g(path), if method == "GET" { Value::Null } else { json!({ "content": "x" }) });
        assert_eq!(r.no(), (409, "graph_closed".into()), "{method} {path}");
    }
    assert!(p.f.hub.loaded(&p.closed).is_none());
    assert_eq!(p.ask("POST", &g("open"), json!({})).status, 200);
    assert_eq!(p.ask("GET", &g("requests"), Value::Null).status, 200);
}

/// 404 and 500 have words of their own, never what went wrong.
#[test]
fn errors_name_no_folder() {
    let p = phones();
    for path in ["/api/g/none/brief", "/api/g/none/requests", "/api/g/..%2F..%2Fetc/brief", &p.graph("request/7")] {
        let r = p.ask("GET", path, Value::Null);
        assert_eq!((r.status, r.json()["error"].as_str()), (404, Some("찾을 수 없어요")), "{path}");
    }
    assert_eq!(p.ask("GET", &p.graph("node/77/log"), Value::Null).status, 404);
    assert_eq!(p.ask("POST", &p.graph("question/77/answer"), json!({ "text": "x" })).status, 404);
    assert_eq!(p.ask("POST", "/api/g/none/open", json!({})).status, 404);
    // Words for developers stay here.
    for (method, path) in
        [("GET", "node/x/log"), ("GET", "requests?limit=0"), ("GET", "brief?node=x"), ("POST", "node/x/stop")]
    {
        let r = p.ask(method, &p.graph(path), Value::Null);
        assert_eq!((r.status, r.json()["error"].as_str()), (400, Some("요청을 읽지 못했어요")), "{path}");
    }
    // A graph file that is broken: the reason has the folder in it.
    std::fs::write(p.f.hub.store.graph_path(&p.closed), "{").unwrap();
    let r = p.ask("POST", &format!("/api/g/{}/open", p.closed), json!({}));
    assert_eq!((r.status, r.json()["error"].as_str()), (500, Some("백엔드에서 오류가 났어요")));
    assert!(!r.body.contains(&p.f.dir.display().to_string()));
}
