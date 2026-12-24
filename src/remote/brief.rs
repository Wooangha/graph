//! What a phone's screen and the web console ask for every few seconds (docs/mobile-spec.md 3):
//! `GET /api/g/{graph}/brief`, one short answer about a graph and its agents, and
//! `GET /api/g/{graph}/requests`, the timeline a page at a time. And how the graph is laid out,
//! `GET /api/g/{graph}/map`, asked for only when `brief` says it changed (11.2).

use std::collections::{BTreeSet, HashMap, HashSet};

use super::*;
use crate::inbox::{plain_text, shorten};
use crate::model::Graph;
use crate::runtime::{JoinedMessages, LogEntry, LogKind, NodeState, Request, State, first_line, title_of};

/// The running turn's last line, in characters.
const NOW_CHARS: usize = 80;
/// The first line of an agent's question, its last answer or what it said last in its turn.
const LINE_CHARS: usize = 60;
/// How many agents have `says`: those who spoke last (phone-screens spec 2.3).
const SAYING: usize = 8;
/// How much of a tool's note is cleaned.
const NOTE_SEEN: usize = 400;
/// The end of the text being written that the open chat gets.
const DRAFT_CHARS: usize = 2000;
/// How much of a waiting message and of a question the open chat gets.
const WAITING_CHARS: usize = 200;
const QUESTION_CHARS: usize = 80;
/// A request card's texts, as long as the console shows them.
const CONTENT_CHARS: usize = 600;
const REPLY_CHARS: usize = 800;
/// Requests in one page, and the most a client gets when it asks for more.
const PAGE: usize = 30;
const MAX_PAGE: usize = 200;

/// `GET /api/g/{graph}/brief?tag=T&node=N` (spec 3.1). It never opens a graph: opening one can
/// start its agents, and a screen that only looks must not do that. Nothing here is an agent's
/// instructions, folder or session; of a request's text there is its title, and the user's own
/// waiting messages in the chat that is open.
pub(super) fn brief(hub: &Hub, gid: &str, query: &[(String, String)]) -> ApiResult {
    let asked = query_get(query, "node").map(parse_id).transpose()?;
    let index = hub.index();
    let name = &index.graph(gid).ok_or_else(|| api_err(404, format!("unknown graph {gid:?}")))?.name;
    let Some(loaded) = hub.loaded(gid) else {
        return Ok(json!({ "open": false, "name": name, "auto_resume": hub.settings().auto_resume }));
    };
    // Locks every open graph in turn: done before this one is locked.
    let (questions, inbox_rev) = hub.blocking_questions();
    let out = {
        let s = loaded.rt.lock();
        let mut out = json!({
            "open": true,
            "build": crate::client::build_id(),
            "started_ms": hub.started_ms,
            "name": name,
            "paused": s.paused,
            "total_turns": s.total_turns,
            "max_total_turns": s.max_total_turns,
            "questions": questions,
            "inbox_rev": inbox_rev,
            "nodes": brief_nodes(&s),
            "map": rev(&map_parts(&s.graph)),
        });
        let live = live_edges(&s);
        if !live.is_empty() {
            out["live"] = json!(live);
        }
        super::jobs::add_jobs(&mut out, &s);
        if let Some(id) = asked {
            out["node"] = brief_chat(&s, id);
        }
        out
    };
    let tag = format!("{:016x}", crate::daemon::hash(out.to_string().as_bytes()));
    if query_get(query, "tag") == Some(tag.as_str()) {
        return Ok(json!({ "same": true }));
    }
    let mut out = out;
    out["tag"] = tag.into();
    Ok(out)
}

/// The agents as a list shows them.
fn brief_nodes(s: &State) -> Vec<Value> {
    // Once for all of them, not once for each. An agent's oldest question that holds it up.
    let mut asking: HashMap<u64, &Request> = HashMap::new();
    for r in s.requests.values().filter(|r| r.open && r.is_user_question() && r.is_blocking_question()) {
        if let Party::Node(id) = r.from {
            asking.entry(id).and_modify(|q| *q = if r.id < q.id { r } else { *q }).or_insert(r);
        }
    }
    let mut saying: Vec<(u64, u64, String)> =
        s.graph.nodes.iter().filter_map(|n| says(s.nodes.get(&n.id)?).map(|(ms, text)| (ms, n.id, text))).collect();
    // The larger number where two spoke at once: the same ones each time.
    saying.sort_unstable_by_key(|(ms, id, _)| std::cmp::Reverse((*ms, *id)));
    saying.truncate(SAYING);
    let row = |n: &crate::model::AgentNode| {
        let st = s.nodes.get(&n.id);
        // Whatever its length; `/api/graphs` counts only the long ones.
        let limited = st.is_some_and(crate::runtime::quota_waiting);
        let mut v = json!({
            "id": n.id,
            "name": n.name,
            "runtime_label": n.runtime.label(),
            "status": st.map_or(if n.archived { "archived" } else { "idle" }, |st| st.status.label()),
        });
        // What isn't so is left out: 20 agents' names and doings fill the answer already.
        for (key, is) in
            [("waiting_for_user", asking.contains_key(&n.id)), ("archived", n.archived), ("limited", limited)]
        {
            if is {
                v[key] = true.into();
            }
        }
        let Some(st) = st else { return v };
        // One line about it, the first of these there is.
        let line = if let Some(q) = asking.get(&n.id) {
            q.ask
                .as_ref()
                .and_then(|ask| first_line(&ask.question, LINE_CHARS))
                .map(|text| ("asks", text, q.created_ms))
        } else if let Some(now) = doing(st) {
            Some(("now", now, 0))
        } else {
            last_answer(st).map(|(text, ms)| ("last", text, ms))
        };
        if let Some((key, text, ms)) = line {
            v[key] = text.into();
            if ms > 0 {
                v["line_ms"] = ms.into();
            }
        }
        if let Some(does) = does(st) {
            v["does"] = does.into();
        }
        if let Some((_, _, says)) = saying.iter().find(|(_, id, _)| *id == n.id) {
            v["says"] = says.as_str().into();
        }
        for (key, count) in [("queued", st.queued() as u64), ("turns", st.turns as u64)] {
            if count > 0 {
                v[key] = count.into();
            }
        }
        if let Some(kind) = st.failure_kind {
            v["failure_kind"] = json!(kind);
        }
        // The phone's home offers it without opening the chat (phone screens spec 8.3).
        if st.status == crate::runtime::Status::Error
            && let Some((request, _)) = crate::runtime::retryable_request(n.id, s.requests.values())
        {
            v["retry_request"] = request.into();
        }
        let retry_at_ms = retry_at_ms(st);
        // A limit whose reset nobody knows says so.
        if limited || retry_at_ms.is_some() {
            v["retry_at_ms"] = json!(retry_at_ms);
        }
        v
    };
    s.graph.nodes.iter().map(row).collect()
}

/// When an agent goes on by itself. A limit that doesn't tell its reset has none: what the state
/// holds then is only when it is tried again, and a screen would call that the reset.
fn retry_at_ms(st: &NodeState) -> Option<i64> {
    match (st.quota_retry_at_ms, st.retry) {
        (Some(at), _) => st.quota_known.then_some(at),
        (None, Some(retry)) if retry.kind != crate::runtime::health::FailureKind::Quota => Some(retry.at_ms),
        _ => None,
    }
}

/// The lines of turn `turn`, the newest first. Lines of no turn (a message that came meanwhile)
/// are in between; before its first line nothing is looked at.
fn lines_of(st: &NodeState, turn: u64) -> impl Iterator<Item = &LogEntry> {
    let lines = st.log.iter().rev().take_while(move |e| e.turn_id.is_none_or(|of| of >= turn));
    lines.filter(move |e| e.turn_id == Some(turn))
}

fn is_writing(st: &NodeState) -> bool {
    st.draft.as_ref().is_some_and(|d| !d.text.trim().is_empty())
}

/// What the running turn does now, in a few words of the CLI's; never what a tool was given or
/// returned. `None` when no turn runs, or it has done nothing yet. For the wide console: phones
/// have [`does`].
fn doing(st: &NodeState) -> Option<String> {
    let turn = st.running_turn()?;
    const WRITING: &str = "답을 쓰는 중";
    if is_writing(st) {
        return Some(WRITING.into());
    }
    let last = lines_of(st, turn).find_map(|e| match e.kind {
        LogKind::Tool => Some(e.note.as_ref().or(e.tool_name.as_ref()).map_or("도구 사용 중", String::as_str)),
        LogKind::Thinking => Some("생각 중"),
        LogKind::Assistant => Some(WRITING),
        _ => None,
    })?;
    let line = plain_text(cut(last, NOTE_SEEN).0).split_whitespace().collect::<Vec<_>>().join(" ");
    Some(shorten(&line, NOW_CHARS))
}

/// The same in the app's own words (phone-screens spec 2.3): nothing an agent or a CLI wrote.
fn does(st: &NodeState) -> Option<&'static str> {
    let turn = st.running_turn()?;
    const WRITING: &str = "답 쓰는 중";
    if is_writing(st) {
        return Some(WRITING);
    }
    let last = lines_of(st, turn).find_map(|e| match e.kind {
        LogKind::Tool => Some(use_of(e.tool_name.as_deref().unwrap_or_default())),
        LogKind::Thinking => Some(THINKING),
        LogKind::Assistant => Some(WRITING),
        _ => None,
    });
    Some(last.unwrap_or(THINKING))
}

const THINKING: &str = "생각하는 중";

/// What a tool is for, by its name. Antigravity puts an address after some.
fn use_of(tool: &str) -> &'static str {
    let name = tool.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
    match name.strip_prefix("mcp__graph__").unwrap_or(&name) {
        "bash" | "powershell" | "shell" | "run_command" | "command" | "exec_command" => "명령 실행 중",
        "read" | "read_file" | "view_file" | "notebookread" => "파일 읽는 중",
        "grep" | "glob" | "ls" | "grep_search" | "find_by_name" | "list_dir" => "파일 찾는 중",
        "edit"
        | "write"
        | "write_file"
        | "edit_file"
        | "multiedit"
        | "notebookedit"
        | "replace_file_content"
        | "apply_patch"
        | "write_to_file" => "파일 고치는 중",
        "send_message" | "post_group" => "일 맡기는 중",
        "notify" => "소식 전하는 중",
        "reply_message" => "답 보내는 중",
        "ask" => "물어보는 중",
        "spawn_node" | "spawn_group" | "add_member" | "archive_node" | "archive_group" | "create_graph"
        | "edit_graph" => "그래프 고치는 중",
        "websearch" | "webfetch" | "web_search" => "웹에서 찾는 중",
        name if crate::runtime::names_web_tool(name) => "웹에서 찾는 중",
        _ => "도구 쓰는 중",
    }
}

/// When the agent said something in its running turn, and the first line of it: the last such.
fn says(st: &NodeState) -> Option<(u64, String)> {
    let said = lines_of(st, st.running_turn()?).filter(|e| e.kind == LogKind::Assistant);
    said.filter_map(|e| Some((e.ms, first_line(&e.text, LINE_CHARS)?))).next()
}

/// The first line of what the agent said last, to whom it answers or in its chat, and when (0: an
/// old line that doesn't tell). A line that folds into another isn't one of its own. An error's
/// words are never here: they can name folders (spec 4.4).
fn last_answer(st: &NodeState) -> Option<(String, i64)> {
    let mut folded: Option<HashSet<u64>> = None;
    st.log.iter().rev().filter(|e| matches!(e.kind, LogKind::ReplyOut | LogKind::Assistant)).find_map(|e| {
        let folded = folded.get_or_insert_with(|| {
            crate::runtime::fold_marks(&st.log, st.running_turn()).iter().map(|mark| mark.seq).collect()
        });
        if folded.contains(&e.seq) {
            return None;
        }
        let body = if e.kind == LogKind::ReplyOut { crate::runtime::reply_body(e) } else { &e.text };
        Some((first_line(body, LINE_CHARS)?, i64::try_from(e.ms).unwrap_or_default()))
    })
}

/// The edges with a request that is open, as pairs of what they connect: the app draws the same
/// ones lit (`active_edges`). Requests between members of one group have no edge, nor have
/// questions to the user.
fn live_edges(s: &State) -> BTreeSet<(u64, u64)> {
    let open = s.requests.values().filter(|r| r.open && !r.is_user_question());
    let ends = open.filter_map(|r| match r.from {
        Party::Node(from) => Some((s.graph.endpoint_of(from), s.graph.endpoint_of(r.to))),
        Party::User => None,
    });
    ends.filter(|(from, to)| from != to).collect()
}

/// `GET /api/g/{graph}/map` (spec 11.2): what a phone lays the graph out by.
pub(super) fn map(s: &State) -> Value {
    let mut map = map_parts(&s.graph);
    map["rev"] = rev(&map).into();
    map
}

/// Groups, edges and places. Names, states and who is archived are in `brief`; an agent's role and
/// a group's settings are nowhere.
fn map_parts(graph: &Graph) -> Value {
    let groups: Vec<Value> =
        graph.groups.iter().map(|g| json!({ "id": g.id, "name": g.name, "members": g.members })).collect();
    let edges: BTreeSet<(u64, u64)> = graph.edges.iter().map(|e| (e.from, e.to)).collect();
    let place = |id: u64, x: f32, y: f32| json!([id, x.round() as i64, y.round() as i64]);
    let loose = graph.nodes.iter().filter(|n| n.group.is_none()).map(|n| place(n.id, n.x, n.y));
    // Where the app puts a group's frame while it hides the archived (`member_origin`). One with
    // nobody left has no place, and isn't shown.
    let framed = graph.groups.iter().filter_map(|g| {
        let members = g.members.iter().filter_map(|id| graph.node(*id)).filter(|n| !n.archived);
        let (x, y) = members.map(|n| (n.x, n.y)).reduce(|a, b| (a.0.min(b.0), a.1.min(b.1)))?;
        Some(place(g.id, x, y))
    });
    json!({ "groups": groups, "edges": edges, "places": loose.chain(framed).collect::<Vec<_>>() })
}

/// What `brief` and the map itself are compared by.
fn rev(parts: &Value) -> String {
    format!("{:016x}", crate::daemon::hash(parts.to_string().as_bytes()))[..8].to_string()
}

/// What the open chat needs besides; `null` for an agent that isn't there.
fn brief_chat(s: &State, id: u64) -> Value {
    let Some(st) = s.graph.node(id).and(s.nodes.get(&id)) else { return Value::Null };
    let waiting: Vec<Value> = crate::runtime::waiting_inbox(st, &s.requests)
        .iter()
        .filter_map(|item| match item {
            InboxItem::Request(id) => s.requests.get(id).filter(|r| r.from == Party::User),
            _ => None,
        })
        .map(|r| json!({ "id": r.id, "text": cut(&r.content, WAITING_CHARS).0 }))
        .collect();
    // Those a chat message answers, as in the app (ask-user spec 4.6).
    let questions: Vec<Value> = s
        .chat_targets(id)
        .iter()
        .filter_map(|q| s.requests.get(q))
        .map(|q| {
            let text = plain_text(q.ask.as_ref().map_or("", |ask| ask.question.as_str()));
            json!({ "id": q.id, "text": cut(&text, QUESTION_CHARS).0 })
        })
        .collect();
    let draft = st.draft.as_ref().map(|d| {
        let skip = d.text.chars().count().saturating_sub(DRAFT_CHARS);
        d.text.chars().skip(skip).collect::<String>()
    });
    let mut out = json!({
        "id": id,
        "log_next_seq": st.log_next_seq(),
        "running_from": running_from(st),
        "usage": {
            "input_tokens": st.usage.input_tokens,
            "output_tokens": st.usage.output_tokens,
            "cost_usd": st.usage.cost_usd,
            "has_usage": st.usage.has_usage,
            "has_cost": st.usage.has_cost,
        },
        "draft": draft,
        "waiting": waiting,
        "questions": questions,
        "retry_request": crate::runtime::retryable_request(id, s.requests.values()).map(|(request, _)| request),
    });
    // `지금 전하기` (steer spec 3): whether, into which request, and whose that is.
    use crate::runtime::{SteerRefusal, steer_allowed};
    match steer_allowed(id, st, &s.requests, None) {
        Ok(()) => out["steer"] = "ready".into(),
        Err(SteerRefusal::StandingIn) => out["steer"] = "standin".into(),
        Err(_) => {}
    }
    if let Some(working_on) = st.active.filter(|_| st.status == crate::runtime::Status::Running) {
        out["working_on"] = working_on.into();
        if let Some(Party::Node(from)) = s.requests.get(&working_on).map(|r| r.from) {
            out["working_for"] = s.graph.node(from).map_or_else(|| format!("#{from}"), |n| n.name.clone()).into();
        }
    }
    if st.steering() {
        out["steering"] = true.into();
    }
    out
}

/// `text` within `max` characters, and whether some of it is left out.
pub(super) fn cut(text: &str, max: usize) -> (&str, bool) {
    match text.char_indices().nth(max) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
    }
}

/// `key` of a query as a number: `None` when it isn't there, 400 when it is no number.
pub(super) fn query_number(query: &[(String, String)], key: &str) -> Result<Option<u64>, (u16, String)> {
    let number = |v: &str| v.parse().map_err(|_| api_err(400, format!("`{key}` is a number")));
    query_get(query, key).map(number).transpose()
}

/// The same for a number of lines or requests: 0 is none a client can mean.
pub(super) fn query_count(query: &[(String, String)], key: &str) -> Result<Option<usize>, (u16, String)> {
    match query_number(query, key)? {
        Some(0) => Err(api_err(400, format!("`{key}` is at least 1"))),
        n => Ok(n.map(|n| usize::try_from(n).unwrap_or(usize::MAX))),
    }
}

/// `GET /api/g/{graph}/requests?before=ID&limit=30` (spec 3.2): the newest requests, or those
/// before `before`, newest first and cut short; `/request/{id}` has a card's whole texts.
pub(super) fn requests_page(rt: &AgentRuntime, query: &[(String, String)]) -> ApiResult {
    let before = query_number(query, "before")?.unwrap_or(u64::MAX);
    let limit = query_count(query, "limit")?.unwrap_or(PAGE).min(MAX_PAGE);
    let s = rt.lock();
    // Judged among all requests and on their whole texts: a message that joined a request of
    // another page must not show here as well (steer spec 4).
    let joined = JoinedMessages::of(s.requests.values());
    let mut cards: Vec<&Request> =
        s.requests.values().filter(|r| r.id < before && joined.shown_in(r.id).is_none()).collect();
    cards.sort_unstable_by_key(|r| std::cmp::Reverse(r.id));
    let older = cards.len() > limit;
    cards.truncate(limit);
    let requests: Vec<Value> = cards.into_iter().map(|r| request_card(&s, &joined, r)).collect();
    Ok(json!({ "requests": requests, "older": older }))
}

fn request_card(s: &State, joined: &JoinedMessages, r: &Request) -> Value {
    let (content, content_cut) = cut(&r.content, CONTENT_CHARS);
    let mut v = json!({
        "id": r.id,
        "from_name": party_name(s, r.from),
        "to": r.to,
        // A question to the user goes to `사용자`, never `#0` (ask-user spec 2.1).
        "to_name": s.request_to_name(r),
        "status": r.status,
        "created_at": r.created_at,
        "created_ms": r.created_ms,
        "content": content,
    });
    if let Party::Node(id) = r.from {
        v["from_id"] = id.into();
    }
    if let Some(title) = title_of(&s.graph, r) {
        v["title"] = title.into();
    }
    if let Some(parent) = r.parent.filter(|p| s.requests.contains_key(p)) {
        v["parent"] = parent.into();
    }
    if let Some(ms) = r.finished_ms {
        v["finished_ms"] = ms.into();
    }
    if let Some(into) = r.joined_into {
        v["joined_into"] = into.into();
    }
    if let Some(reply) = &r.reply {
        let (reply, reply_cut) = cut(reply, REPLY_CHARS);
        v["reply"] = reply.into();
        if reply_cut {
            v["reply_cut"] = true.into();
        }
    }
    if !r.added.is_empty() {
        let added: Vec<(&str, bool)> = r.added.iter().map(|words| cut(words, CONTENT_CHARS)).collect();
        v["added"] = added.iter().map(|(words, _)| *words).collect();
        v["added_from"] = json!(joined.added_from(r));
        if added.iter().any(|(_, cut)| *cut) {
            v["added_cut"] = true.into();
        }
    }
    if content_cut {
        v["content_cut"] = true.into();
    }
    if r.is_user_question() {
        v["ask_user"] = true.into();
    }
    v
}
