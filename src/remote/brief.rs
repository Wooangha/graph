//! What a phone's screen and the web console ask for every few seconds (docs/mobile-spec.md 3):
//! `GET /api/g/{graph}/brief`, one short answer about a graph and its agents, and
//! `GET /api/g/{graph}/requests`, the timeline a page at a time.

use std::collections::HashSet;

use super::*;
use crate::inbox::{plain_text, shorten};
use crate::runtime::{JoinedMessages, LogKind, NodeState, Request, State};

/// The running turn's last line, in characters.
const NOW_CHARS: usize = 80;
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
/// instructions, folder or session, nor a request's text but the user's own waiting messages in
/// the chat that is open.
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
        });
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
    // Once for all of them, not once for each.
    let asking: HashSet<u64> = s
        .requests
        .values()
        .filter(|r| r.open && r.is_user_question() && r.is_blocking_question())
        .filter_map(|r| match r.from {
            Party::Node(id) => Some(id),
            Party::User => None,
        })
        .collect();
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
        for (key, is) in [("waiting_for_user", asking.contains(&n.id)), ("archived", n.archived), ("limited", limited)]
        {
            if is {
                v[key] = true.into();
            }
        }
        let Some(st) = st else { return v };
        for (key, count) in [("queued", st.queued() as u64), ("turns", st.turns as u64)] {
            if count > 0 {
                v[key] = count.into();
            }
        }
        if let Some(kind) = st.failure_kind {
            v["failure_kind"] = json!(kind);
        }
        let retry_at_ms = retry_at_ms(st);
        // A limit whose reset nobody knows says so.
        if limited || retry_at_ms.is_some() {
            v["retry_at_ms"] = json!(retry_at_ms);
        }
        if let Some(now) = doing(st) {
            v["now"] = now.into();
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

/// What the running turn does now, in a few words; never what a tool was given or returned.
/// `None` when no turn runs, or it has done nothing yet.
fn doing(st: &NodeState) -> Option<String> {
    let turn = st.running_turn()?;
    const WRITING: &str = "답을 쓰는 중";
    if st.draft.as_ref().is_some_and(|d| !d.text.trim().is_empty()) {
        return Some(WRITING.into());
    }
    // Lines of no turn (a message that came meanwhile) are in between.
    let last = st.log.iter().rev().filter(|e| e.turn_id == Some(turn)).find_map(|e| match e.kind {
        LogKind::Tool => Some(e.note.as_ref().or(e.tool_name.as_ref()).map_or("도구 사용 중", String::as_str)),
        LogKind::Thinking => Some("생각 중"),
        LogKind::Assistant => Some(WRITING),
        _ => None,
    })?;
    let line = plain_text(last).split_whitespace().collect::<Vec<_>>().join(" ");
    Some(shorten(&line, NOW_CHARS))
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
    json!({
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
    })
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
