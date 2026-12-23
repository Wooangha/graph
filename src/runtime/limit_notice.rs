//! What agents are told about usage limits (quota-routing spec 2.1–2.3): a peer's `limit` in
//! `list_peers`, the warning when they send work to a peer that can't start it, and the status
//! notice turn for the sender of a request that a long limit holds back.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};

use crate::model::Runtime;
use crate::quota::QuotaWindow;

use super::types::{LogMeta, ReplyItem};
use super::{InboxItem, LogKind, NodeState, Party, ReqId, State, Status};

/// A limit that resets further away than this is a long one: whoever waits on it hears of it.
pub const LONG_BLOCK_MS: i64 = 60 * 60_000;
/// A limit whose reset is unknown counts as long once it has lasted this long.
pub(super) const UNKNOWN_LONG_AFTER_MS: i64 = 30 * 60_000;

/// What keeps a peer from working, as agents are told.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PeerLimit {
    pub runtime: Runtime,
    /// Unix ms when it can work again: the limit's reset, or its next try when that is unknown.
    pub until_ms: i64,
    /// The reset time is known (not a backoff).
    pub known: bool,
    pub window: QuotaWindow,
}

/// Waits for a usage limit, without a turn running.
pub fn quota_waiting(n: &NodeState) -> bool {
    n.status != Status::Running && n.quota_retry_at_ms.is_some()
}

/// The limit that keeps `node` from working at `now_ms`: a block of its CLI (and model family), or
/// its own quota wait. `None` when it can work. A block whose time has passed, and a wait that is
/// over or only follows such a block, are no limit any more: the agent is about to try again.
pub(super) fn peer_limit(s: &State, node: u64, now_ms: i64) -> Option<PeerLimit> {
    // An agent another CLI runs is limited by that CLI's limits (quota-routing spec 5.3).
    let cfg = &s.run_cfg(node)?;
    let family = s.family_of(cfg);
    if let Some(b) = s.blocks.blocks.covering_at(cfg.runtime, family, now_ms) {
        return Some(PeerLimit { runtime: cfg.runtime, until_ms: b.reset_ms, known: true, window: b.window });
    }
    let n = s.nodes.get(&node).filter(|n| quota_waiting(n) && !n.held_by_block)?;
    let until_ms = n.quota_retry_at_ms.filter(|at| *at > now_ms)?;
    Some(PeerLimit { runtime: cfg.runtime, until_ms, known: n.quota_known, window: QuotaWindow::Unknown })
}

/// Whether `node` waits for a long limit ("오래 막힘"): its reset is more than an hour away, or
/// unknown and the wait has lasted half an hour.
pub(super) fn long_blocked(s: &State, node: u64, now_ms: i64) -> bool {
    s.nodes.get(&node).is_some_and(|n| waits_long(n, now_ms))
}

/// [`long_blocked`] for one agent's state, as the app has it too (`N 한도`, the card's text).
pub fn waits_long(n: &NodeState, now_ms: i64) -> bool {
    if !quota_waiting(n) {
        return false;
    }
    if n.quota_known {
        n.quota_retry_at_ms.is_some_and(|at| at - now_ms > LONG_BLOCK_MS)
    } else {
        n.quota_since_ms.is_some_and(|since| now_ms - since >= UNKNOWN_LONG_AFTER_MS)
    }
}

/// When the limit `node` waits for began: a notice older than this was about an earlier one.
fn limit_began_ms(s: &State, node: u64) -> i64 {
    let block = s.run_cfg(node).and_then(|cfg| {
        let family = s.family_of(&cfg);
        s.blocks.blocks.covering(cfg.runtime, family)
    });
    match block {
        Some(b) => b.observed_ms,
        None => s.nodes.get(&node).and_then(|n| n.quota_since_ms).unwrap_or(0),
    }
}

/// A sender that can't work for long itself hears nothing yet: it waits too, or would be held at
/// once by a long block of its own CLI.
fn sender_blocked(s: &State, node: u64, now_ms: i64) -> bool {
    long_blocked(s, node, now_ms)
        || s.run_cfg(node).is_some_and(|cfg| {
            let family = s.family_of(&cfg);
            s.blocks.blocks.covering(cfg.runtime, family).is_some_and(|b| b.wake_ms() - now_ms > LONG_BLOCK_MS)
        })
}

/// Queues a status notice for every agent whose open request waits on a peer's long limit and
/// hasn't heard of that limit yet (spec 2.3). Not for the user's requests, nor when the request
/// it was sent for is closed. Returns whether it queued any.
pub(super) fn queue_limit_notices(s: &mut State, now_ms: i64) -> bool {
    if s.paused {
        return false;
    }
    let ids: Vec<u64> = s.nodes.keys().copied().filter(|id| long_blocked(s, *id, now_ms)).collect();
    if ids.is_empty() {
        return false;
    }
    let began: HashMap<u64, i64> = ids.into_iter().map(|id| (id, limit_began_ms(s, id))).collect();
    let mut due: BTreeMap<u64, Vec<ReqId>> = BTreeMap::new();
    for r in s.requests.values().filter(|r| r.open) {
        let (Some(&began), Party::Node(sender)) = (began.get(&r.to), r.from) else { continue };
        if sender == r.to || r.limit_notice_ms.is_some_and(|told| told >= began) {
            continue;
        }
        // Its answer would come late: the work it was sent for is over.
        if r.parent.is_some_and(|p| !s.requests.get(&p).is_some_and(|p| p.open)) {
            continue;
        }
        due.entry(sender).or_default().push(r.id);
    }
    let mut queued = false;
    for (sender, mut requests) in due {
        let live = s.graph.node(sender).is_some_and(|n| !n.archived) && s.nodes.contains_key(&sender);
        if !live || sender_blocked(s, sender, now_ms) {
            continue;
        }
        requests.sort_unstable();
        for child in requests {
            let to = s.requests[&child].to;
            let Some(limit) = peer_limit(s, to, now_ms) else { continue };
            let content = notice_text(&s.name(to), limit, now_ms);
            if let Some(r) = s.requests.get_mut(&child) {
                r.limit_notice_ms = Some(now_ms);
            }
            let n = s.nodes.get_mut(&sender).unwrap();
            // A newer notice replaces one about the same request that is still unread.
            n.inbox.retain(|item| !(item.is_notice() && item.reply_child() == Some(child)));
            n.inbox.push_back(InboxItem::Reply { child, from: to, content, error: false, notice: true });
            queued = true;
        }
    }
    queued
}

/// Whether a status notice about request `child` is old news: the request is closed, the request
/// it was sent for is closed (that work is over), its receiver started it after the notice, or the
/// receiver no longer waits for a limit.
pub(super) fn notice_is_stale(s: &State, child: ReqId) -> bool {
    let Some(r) = s.requests.get(&child) else { return true };
    !r.open
        || r.parent.is_some_and(|p| !s.requests.get(&p).is_some_and(|p| p.open))
        || r.started_ms.zip(r.limit_notice_ms).is_some_and(|(started, told)| started > told)
        || !s.nodes.get(&r.to).is_some_and(quota_waiting)
}

/// Takes the status notices in `id`'s inbox that are old news out, with a log line each. Returns
/// whether it took any.
pub(super) fn drop_stale_notices(s: &mut State, id: u64) -> bool {
    let Some(n) = s.nodes.get(&id) else { return false };
    if !n.inbox.iter().any(|item| item.is_notice() && item.replies().iter().any(|r| notice_is_stale(s, r.child))) {
        return false;
    }
    let mut kept = std::collections::VecDeque::new();
    let mut dropped = Vec::new();
    let mut first_gone = false;
    for (pos, item) in n.inbox.iter().enumerate() {
        if !item.is_notice() {
            kept.push_back(item.clone());
            continue;
        }
        let (stale, fresh): (Vec<ReplyItem>, Vec<ReplyItem>) =
            item.replies().into_iter().partition(|r| notice_is_stale(s, r.child));
        dropped.extend(stale);
        match InboxItem::from_replies(fresh) {
            Some(item) => kept.push_back(item),
            None => first_gone |= pos == 0,
        }
    }
    let n = s.nodes.get_mut(&id).unwrap();
    n.inbox = kept;
    // The marker belonged to the dropped item.
    if first_gone {
        n.resumed = false;
    }
    for r in &dropped {
        let who = s.name(r.from);
        let line = format!("지난 상태 알림 (req {}, {who})이라 건너뛰었어요: {}", r.child, r.content);
        s.log_with(id, LogKind::System, line, LogMeta::message(r.child, who));
    }
    finish_parents(s, &dropped);
    true
}

/// The requests the dropped notices' requests were sent for: one that waits for nothing now
/// gets a turn to finish it.
fn finish_parents(s: &mut State, dropped: &[ReplyItem]) {
    let parents: BTreeSet<ReqId> =
        dropped.iter().filter_map(|r| s.requests.get(&r.child).and_then(|c| c.parent)).collect();
    for parent in parents {
        super::tools::give_parent_a_turn(s, parent);
    }
}

/// A status notice that can't get its turn (a turn cap, a budget): dropped, with a log line only.
/// The request it was about stays as it is, and so does the one it was sent for.
pub(super) fn drop_notice(s: &mut State, id: u64, item: &InboxItem, reason: &str) {
    for r in item.replies() {
        let who = s.name(r.from);
        let line = format!("상태 알림 (req {}, {who})을 전하지 못했어요 — {reason}: {}", r.child, r.content);
        s.log_with(id, LogKind::System, line, LogMeta::message(r.child, who));
    }
    finish_parents(s, &item.replies());
}

/// The message of a status notice turn (spec 2.3), and the request it works on: the one the
/// first notice's request was sent for.
pub(super) fn notice_prompt(
    s: &mut State,
    id: u64,
    item: &InboxItem,
    nonce: &str,
    turn_id: Option<u64>,
) -> (Option<ReqId>, String) {
    let notices = item.replies();
    let parent_of = |s: &State, child: ReqId| s.requests.get(&child).and_then(|r| r.parent);
    let active = notices.first().and_then(|r| parent_of(s, r.child));
    let mut prompt = String::new();
    if notices.len() > 1 {
        prompt.push_str(&format!(
            "{} of your requests are held back by usage limits; here is the status of each.\n\n",
            notices.len()
        ));
    }
    let mut parents = BTreeSet::new();
    let mut alone = Vec::new();
    for r in &notices {
        let who = s.name(r.from);
        s.log_with(
            id,
            LogKind::System,
            format!("⏳ {who} 한도 대기 (req {}): {}", r.child, r.content),
            LogMeta { turn_id, turn_req: active, ..LogMeta::message(r.child, &who) },
        );
        let sent_for = match parent_of(s, r.child) {
            Some(p) => {
                parents.insert(p);
                format!(" (you sent it to {who} while handling request {p})")
            }
            None => {
                alone.push(r.child);
                String::new()
            }
        };
        prompt.push_str(&format!(
            "[status of your request {}, from system · #{nonce}]{sent_for}\n{}\n--- end #{nonce}\n\n",
            r.child, r.content
        ));
    }
    let cancel = match notices.as_slice() {
        [one] => format!("cancel_request({})", one.child),
        all => format!(
            "cancel_request for each ({})",
            all.iter().map(|r| r.child.to_string()).collect::<Vec<_>>().join(", ")
        ),
    };
    prompt.push_str(&format!(
        "Choose one:\n\
         - Wait: just end your turn.\n\
         - Hand it to someone else: {cancel}, then send the work to another peer (list_peers shows who can work now).\n\
         - If only the user can decide, ask them."
    ));
    for p in parents {
        prompt.push_str(&format!("\nRequest {p} is still open; don't answer it until the work is done."));
    }
    if notices.len() == 1 && alone.len() == 1 {
        prompt.push_str("\nNobody is waiting on you for this; decide whether it still matters.");
    } else {
        for child in alone {
            prompt
                .push_str(&format!("\nNobody is waiting on you for request {child}; decide whether it still matters."));
        }
    }
    (active, prompt)
}

/// "dev-core can't start your request until Dec 20 02:24 (Codex weekly limit, 2d 9h from now). …"
fn notice_text(name: &str, limit: PeerLimit, now_ms: i64) -> String {
    format!(
        "{name} can't start your request until {} ({}, {} from now). It is still queued and will run then.",
        clock(limit.until_ms),
        limit_words(limit),
        span(now_ms, limit.until_ms)
    )
}

/// The `warning` of a request sent to a peer that a limit keeps from working (spec 2.2).
pub(super) fn send_warning(name: &str, limit: PeerLimit, request: ReqId, now_ms: i64) -> String {
    format!(
        "{name} can't start until {} ({}, {}). It will do this then. To get it sooner, cancel it with cancel_request({request}) and ask another peer.",
        clock(limit.until_ms),
        limit_words(limit),
        span(now_ms, limit.until_ms)
    )
}

/// A peer's `limit` in `list_peers` (spec 2.1).
pub(super) fn limit_json(limit: PeerLimit, now_ms: i64) -> Value {
    json!({
        "until": rfc3339(limit.until_ms),
        "in": span(now_ms, limit.until_ms),
        "window": limit.window,
        "runtime": super::health::program(limit.runtime),
        "known": limit.known,
        "standing_in": Value::Null,
    })
}

/// The top-level `runtimes` of `list_peers`: each CLI that a block holds back, until when. A CLI
/// with a model-family block names the family too. Only blocks whose time is still to come.
pub(super) fn runtimes_json(s: &State, now_ms: i64) -> Value {
    let mut out = serde_json::Map::new();
    let mut blocks = s.blocks.blocks.current(now_ms);
    // The account's block first, then the one that ends last.
    blocks.sort_by_key(|b| (b.scope != crate::quota::QuotaScope::Account, -b.reset_ms));
    for b in blocks {
        let key = super::health::program(b.runtime);
        if out.contains_key(key) {
            continue;
        }
        let mut v = json!({ "blocked_until": rfc3339(b.reset_ms), "window": b.window });
        if b.scope != crate::quota::QuotaScope::Account {
            v["scope"] = json!(b.scope);
        }
        out.insert(key.to_string(), v);
    }
    // How much of the week each account used, and whether it lasts at this pace (spec 6).
    for runtime in [Runtime::ClaudeCli, Runtime::CodexCli, Runtime::Agy] {
        if let Some(usage) = crate::quota_ahead::runtime_usage(runtime, now_ms.div_euclid(1000)) {
            let entry = out.entry(super::health::program(runtime)).or_insert_with(|| json!({}));
            if let Some(entry) = entry.as_object_mut() {
                entry.extend(usage);
            }
        }
    }
    Value::Object(out)
}

fn limit_words(limit: PeerLimit) -> String {
    let runtime = limit.runtime.label();
    match (limit.known, limit.window) {
        (false, _) => format!("{runtime} limit, reset time unknown"),
        (true, QuotaWindow::Weekly) => format!("{runtime} weekly limit"),
        (true, QuotaWindow::FiveHour) => format!("{runtime} 5-hour limit"),
        (true, QuotaWindow::Unknown) => format!("{runtime} limit"),
    }
}

fn local_time(ms: i64) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::from_timestamp_millis(ms).map(|at| at.with_timezone(&chrono::Local))
}

/// "Dec 20 02:24", in local time.
pub(super) fn clock(ms: i64) -> String {
    local_time(ms).map(|at| at.format("%b %-d %H:%M").to_string()).unwrap_or_default()
}

/// "2026-12-20T02:24:00+09:00".
fn rfc3339(ms: i64) -> String {
    local_time(ms).map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, false)).unwrap_or_default()
}

/// How long from `from_ms` to `to_ms`: "2d 9h", "3h 5m", "45m", or "now".
pub(super) fn span(from_ms: i64, to_ms: i64) -> String {
    let left = to_ms - from_ms;
    if left <= 0 {
        return "now".into();
    }
    let mins = (left + 59_999) / 60_000;
    let (d, h, m) = (mins / 1440, mins % 1440 / 60, mins % 60);
    match (d, h, m) {
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}
