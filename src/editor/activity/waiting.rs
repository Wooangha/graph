//! What waits at the end of a log (pending-messages spec 3-5): the messages a node has not
//! started on, the line above them, the status strip's head word, the one-second grace before a
//! message counts as waiting, and the run clock. Pure, so the tables of the spec are tested here.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::runtime::{InboxItem, LogEntry, LogKind, NodeState, Party, Request, Status, waiting_inbox};

use super::QueueRow;
use crate::editor::{figure::fold_figures, theme::preview};

/// How long a message sent to an idle node shows as an ordinary bubble first (spec 3).
pub const GRACE: Duration = Duration::from_secs(1);

/// What decides the line above the waiting area and the status strip's head word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Phase {
    /// The graph is paused (after a restart, or stopped as a whole).
    pub paused: bool,
    /// A turn runs, a stand-in's included.
    pub running: bool,
    /// Held by a shared usage-limit block, without a turn (`held_by_block`).
    pub held: bool,
    /// Waits to retry a failed turn (a limit's recovery, the network), not held by a block.
    pub retry: bool,
    /// Gets every reply in one turn, and only replies wait.
    pub replies_held: bool,
}

/// The line above the waiting area (spec 3, "머리 줄"): the first that applies.
pub fn zone_head(p: Phase) -> &'static str {
    if p.paused {
        "멈춰 있어요. 캔버스에서 '이어서 진행'을 누르면 시작해요"
    } else if !p.running && p.held {
        "한도가 풀리면 순서대로 시작해요"
    } else if !p.running && p.retry {
        "앞 작업을 다시 시도한 뒤 순서대로 시작해요"
    } else if p.running {
        "지금 작업이 끝나면 순서대로 시작해요"
    } else if p.replies_held {
        "나머지 답장이 오면 함께 시작해요"
    } else {
        "곧 시작해요"
    }
}

/// The status strip's head word while no turn runs (spec 4.2). `waiting`: messages in the waiting
/// area; `restart`: started work back in the queue; `answers_only`: the queue holds nothing but
/// the user's answers to questions.
pub fn strip_head(p: Phase, waiting: usize, restart: bool, answers_only: bool) -> Option<&'static str> {
    if p.running {
        return None;
    }
    // An answer reaches the agent only once the graph goes on (ask-user spec 4.3).
    if p.paused && (waiting > 0 || restart || answers_only) {
        return Some("멈춤");
    }
    if waiting == 0 && !restart {
        return None;
    }
    if p.held {
        Some("한도 대기")
    } else if p.retry {
        Some("재시도 대기")
    } else if waiting > 0 {
        Some("시작 대기")
    } else {
        None
    }
}

/// When the clock of a running request starts: when it started, else (an older backend) when it
/// was sent. `None` without either (spec 4.3).
pub fn run_clock_ms(created_ms: i64, started_ms: Option<i64>, now_ms: i64) -> Option<u64> {
    let from = clock_start(created_ms, started_ms);
    (from > 0).then(|| (now_ms - from).max(0) as u64)
}

/// Where [`run_clock_ms`] counts from; the canvas card's clock counts from here too.
pub fn clock_start(created_ms: i64, started_ms: Option<i64>) -> i64 {
    started_ms.filter(|&ms| ms > 0).unwrap_or(created_ms)
}

/// Which waiting item a grace entry is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GraceKey {
    /// Machine and graph, as one string.
    pub graph: String,
    pub node: u64,
    /// A request's id, or a reply's child with the top bit set.
    pub item: u64,
}

impl GraceKey {
    pub fn new(graph: String, node: u64, item: &InboxItem) -> Self {
        let item = match item {
            InboxItem::Request(id) => *id,
            other => other.reply_child().unwrap_or(0) | (1 << 63),
        };
        Self { graph, node, item }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Seen {
    Grace(Instant),
    Waiting,
}

/// When the screen first saw each waiting item, by the screen's own clock (spec 3, "시작할 때").
#[derive(Default)]
pub struct Grace {
    seen: HashMap<GraceKey, Seen>,
}

impl Grace {
    /// Whether `key` shows as waiting at `now`. `quiet` is whether it arrived at a node that
    /// would start on it at once (no turn, no pause, retry or block, nothing ahead of it); it only
    /// matters the first time the item is seen. Once waiting, always waiting.
    pub fn waits(&mut self, key: GraceKey, now: Instant, quiet: bool) -> bool {
        match self.seen.get(&key).copied() {
            None => {
                self.seen.insert(key, if quiet { Seen::Grace(now) } else { Seen::Waiting });
                !quiet
            }
            Some(Seen::Grace(at)) if now.saturating_duration_since(at) >= GRACE => {
                self.seen.insert(key, Seen::Waiting);
                true
            }
            Some(Seen::Grace(_)) => false,
            Some(Seen::Waiting) => true,
        }
    }

    /// Turns the items whose grace is over into waiting ones; `true` if there were any: the
    /// screen draws again then even if nothing else changed (spec 8.5).
    pub fn ripen(&mut self, now: Instant) -> bool {
        let mut any = false;
        for seen in self.seen.values_mut() {
            if let Seen::Grace(at) = *seen
                && now.saturating_duration_since(at) >= GRACE
            {
                *seen = Seen::Waiting;
                any = true;
            }
        }
        any
    }

    /// Forgets the items of `graph` that wait no more.
    pub fn keep(&mut self, graph: &str, node: u64, waiting: &[GraceKey]) {
        self.seen.retain(|key, _| key.graph != graph || key.node != node || waiting.contains(key));
    }
}

/// One of the user's messages in the waiting area.
#[derive(Clone, Debug, PartialEq)]
pub struct MyWaiting {
    pub req: u64,
    pub text: String,
    /// When it was sent (`HH:MM:SS`).
    pub sent: String,
    pub created_ms: i64,
}

/// Other agents' requests and replies that wait, summed up in one line (spec 3).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OthersWaiting {
    pub requests: usize,
    pub replies: usize,
    pub errors: usize,
    pub rows: Vec<QueueRow>,
}

impl OthersWaiting {
    /// `다른 에이전트 · 요청 2 · 답장 1` and the error count (drawn red), if any.
    pub fn summary(&self) -> (String, Option<String>) {
        let mut text = "다른 에이전트".to_string();
        for (n, word) in [(self.requests, "요청"), (self.replies, "답장")] {
            if n > 0 {
                text.push_str(&format!(" · {word} {n}"));
            }
        }
        (text, (self.errors > 0).then(|| format!("오류 {}", self.errors)))
    }
}

/// Everything the waiting area, the status strip and the counts read from a node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WaitingView {
    pub mine: Vec<MyWaiting>,
    pub others: OthersWaiting,
    /// The line above the area; `None` without anything waiting.
    pub head: Option<&'static str>,
    /// The status strip's head word while no turn runs.
    pub strip_head: Option<&'static str>,
    /// How many wait (the area's messages plus the others'), what every count shows.
    pub count: usize,
    /// An older backend sent only how many wait: no area, an inert `대기 N`.
    pub counts_only: bool,
    /// What the screen saw for the grace: every waiting item, its grace included.
    pub keys: Vec<GraceKey>,
    /// The user's requests that wait, in their grace or not: what a node is doing goes past
    /// them (spec 8.4).
    pub user_requests: HashSet<u64>,
}

/// What waits at `st`, as the screen shows it. `graph` keys the grace; `paused` is the graph's;
/// `wait_all` is the node's `wait_all_replies`; `name_of` names nodes.
#[allow(clippy::too_many_arguments)]
pub fn waiting_view(
    st: &NodeState,
    requests: &HashMap<u64, Request>,
    graph: &str,
    node: u64,
    paused: bool,
    wait_all: bool,
    grace: &mut Grace,
    now: Instant,
    name_of: &dyn Fn(u64) -> String,
) -> WaitingView {
    let running = st.status == Status::Running;
    let held = st.held_by_block;
    let retry = st.retry.is_some() && !held;
    let user_answer = |item: &InboxItem| {
        item.reply_child().and_then(|child| requests.get(&child)).is_some_and(Request::is_user_question)
    };
    let queue: Vec<InboxItem> =
        st.flat_inbox_with_notices().into_iter().filter(|item| !item.is_notice() && !user_answer(item)).collect();
    let answers_only = queue.is_empty() && st.inbox.iter().any(|item| !item.is_notice());
    let items = waiting_inbox(st, requests);
    let restart = queue.len() > items.len();
    let user_requests: HashSet<u64> = items
        .iter()
        .filter_map(|item| match item {
            InboxItem::Request(id) if requests.get(id).is_some_and(|r| r.from == Party::User) => Some(*id),
            _ => None,
        })
        .collect();
    // An older backend: only a count.
    if st.mirror_queued > 0 && st.inbox.is_empty() {
        grace.keep(graph, node, &[]);
        let phase = Phase { paused, running, held, retry, replies_held: false };
        return WaitingView {
            count: st.mirror_queued,
            counts_only: true,
            strip_head: strip_head(phase, st.mirror_queued, false, false),
            user_requests,
            ..Default::default()
        };
    }
    let quiet = !running && !paused && !held && !retry;
    let mut view = WaitingView { user_requests, ..Default::default() };
    let mut replies_only = true;
    for item in &items {
        let key = GraceKey::new(graph.to_string(), node, item);
        view.keys.push(key.clone());
        if matches!(item, InboxItem::Request(_)) {
            replies_only = false;
        }
        if !grace.waits(key, now, quiet && queue.first() == Some(item)) {
            continue;
        }
        // Counted only where it is drawn, so the count and the area agree.
        match item {
            InboxItem::Request(id) => {
                let Some(req) = requests.get(id) else { continue };
                view.count += 1;
                if req.from == Party::User {
                    view.mine.push(MyWaiting {
                        req: req.id,
                        text: req.content.clone(),
                        sent: req.created_at.clone(),
                        created_ms: req.created_ms,
                    });
                    continue;
                }
                view.others.requests += 1;
                let asked = req.ask.as_ref().is_some_and(|a| !a.to_user);
                let from = match req.from {
                    Party::Node(n) => name_of(n),
                    Party::User => "사용자".into(),
                };
                view.others.rows.push(QueueRow {
                    who: format!("{from} · 요청 #{id}"),
                    preview: format!(
                        "{}{}",
                        if asked { "질문 · " } else { "" },
                        preview(&fold_figures(&req.content), 80)
                    ),
                    time: req.created_at.clone(),
                });
            }
            InboxItem::Reply { child, from, content, error, .. } => {
                view.count += 1;
                if *error {
                    view.others.errors += 1;
                } else {
                    view.others.replies += 1;
                }
                view.others.rows.push(QueueRow {
                    who: format!("{} {} · 요청 #{child}", name_of(*from), if *error { "오류" } else { "답장" }),
                    preview: preview(&fold_figures(content), 80),
                    time: String::new(),
                });
            }
            // `waiting_inbox` flattens reply batches.
            InboxItem::Replies(_) => {}
        }
    }
    grace.keep(graph, node, &view.keys);
    let phase = Phase { paused, running, held, retry, replies_held: wait_all && replies_only };
    view.head = (view.count > 0).then(|| zone_head(phase));
    view.strip_head = strip_head(phase, view.count, restart, answers_only);
    view
}

/// Whether log entry `e` is a message of the user the waiting area shows instead (spec 3). An
/// older entry without its request is found by its text and time, as the message menu finds it.
pub fn hides(e: &LogEntry, mine: &[MyWaiting]) -> bool {
    e.kind == LogKind::UserIn
        && match e.req_id {
            Some(id) => mine.iter().any(|m| m.req == id),
            None => mine.iter().any(|m| e.sent_at(&m.text, m.created_ms)),
        }
}

/// How many lines a waiting message shows folded: up to three while three or fewer wait, one
/// each from four on (spec 3, "내 메시지" 4).
pub fn folded_lines(waiting: usize) -> usize {
    if waiting <= 3 { 3 } else { 1 }
}

/// Whether a message folded to `lines` lines leaves something out: more lines, a long line (a
/// guess at the bubble's width), pictures, or a drawing. Then it gets `전체 보기 ▾`.
pub fn folds(text: &str, lines: usize) -> bool {
    const LINE_CHARS: usize = 40;
    if crate::drawing::figure::has_figure(text) {
        return true;
    }
    let (text, images) = text_and_images(text);
    images > 0 || text.lines().map(|line| line.chars().count().div_ceil(LINE_CHARS).max(1)).sum::<usize>() > lines
}

/// The user's waiting messages as one number: their requests and texts (an edit changes the text).
pub fn mine_hash(mine: &[MyWaiting]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for m in mine {
        (m.req, &m.text).hash(&mut h);
    }
    h.finish()
}

/// A waiting message's text without its attachment links, and how many it has: pictures
/// (`![…](<…>)`) and files (`[…](<file:…>)`). They show as `📎 첨부 N` until the area is opened.
pub fn text_and_images(text: &str) -> (String, usize) {
    let links = crate::attachments::attachment_links(text);
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for link in &links {
        out.push_str(&text[from..link.span.start]);
        from = link.span.end;
    }
    out.push_str(&text[from..]);
    (out.trim().to_string(), links.len())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::runtime::{RetryState, health::FailureKind};

    fn phase(f: impl FnOnce(&mut Phase)) -> Phase {
        let mut p = Phase::default();
        f(&mut p);
        p
    }

    /// U7: the line above the area and the strip's head word (spec 3, 4.2).
    #[test]
    fn u7_heads_follow_the_spec_tables() {
        let cases: [(Phase, &str, Option<&str>); 7] = [
            (phase(|p| p.paused = true), "멈춰 있어요. 캔버스에서 '이어서 진행'을 누르면 시작해요", Some("멈춤")),
            (phase(|p| p.held = true), "한도가 풀리면 순서대로 시작해요", Some("한도 대기")),
            // A block marks `retry` too: the block wins, and no "앞 작업" comes up.
            (phase(|p| (p.held, p.retry) = (true, true)), "한도가 풀리면 순서대로 시작해요", Some("한도 대기")),
            (phase(|p| p.retry = true), "앞 작업을 다시 시도한 뒤 순서대로 시작해요", Some("재시도 대기")),
            // A turn runs: leftover retry or block marks don't count.
            (
                phase(|p| (p.running, p.held, p.retry) = (true, true, true)),
                "지금 작업이 끝나면 순서대로 시작해요",
                None,
            ),
            (phase(|p| p.replies_held = true), "나머지 답장이 오면 함께 시작해요", Some("시작 대기")),
            (Phase::default(), "곧 시작해요", Some("시작 대기")),
        ];
        for (p, head, word) in cases {
            assert_eq!(zone_head(p), head, "{p:?}");
            assert_eq!(strip_head(p, 1, false, false), word, "{p:?}");
        }
        // Started work back in the queue counts for the head word, not as waiting.
        assert_eq!(strip_head(phase(|p| p.retry = true), 0, true, false), Some("재시도 대기"));
        assert_eq!(strip_head(phase(|p| p.held = true), 0, true, false), Some("한도 대기"));
        assert_eq!(strip_head(phase(|p| p.paused = true), 0, true, false), Some("멈춤"));
        assert_eq!(strip_head(Phase::default(), 0, false, false), None);
        // Only the user's answers: no word, unless the graph is paused.
        assert_eq!(strip_head(Phase::default(), 0, false, true), None);
        assert_eq!(strip_head(phase(|p| p.paused = true), 0, false, true), Some("멈춤"));
        // A paused graph doesn't mark agents with nothing to do.
        assert_eq!(strip_head(phase(|p| p.paused = true), 0, false, false), None);
    }

    /// U9: the grace, by an injected clock.
    #[test]
    fn u9_a_message_to_an_idle_node_waits_only_after_a_second() {
        let mut grace = Grace::default();
        let t0 = Instant::now();
        let key = GraceKey { graph: "g".into(), node: 1, item: 7 };
        assert!(!grace.waits(key.clone(), t0, true));
        assert!(!grace.ripen(t0 + Duration::from_millis(500)));
        assert!(!grace.waits(key.clone(), t0 + Duration::from_millis(500), true));
        // The second is over: draw again, with nothing else changed.
        assert!(grace.ripen(t0 + GRACE));
        assert!(!grace.ripen(t0 + GRACE * 2), "once");
        assert!(grace.waits(key.clone(), t0 + GRACE, true));
        // Once waiting, it stays so, quiet or not.
        assert!(grace.waits(key.clone(), t0 + GRACE * 2, true));
        // Held by a block (or anything else that is not quiet): waiting from the start.
        let held = GraceKey { graph: "g".into(), node: 1, item: 8 };
        assert!(grace.waits(held.clone(), t0, false));
        assert!(grace.waits(held.clone(), t0 + Duration::from_millis(1), true));
        grace.keep("g", 1, std::slice::from_ref(&held));
        assert!(!grace.waits(key, t0 + GRACE * 3, true), "forgotten after it left; a new arrival");
    }

    /// U14: the run clock counts from the start.
    #[test]
    fn u14_the_run_clock_starts_when_the_request_started() {
        let now = 1_000_000_000;
        assert_eq!(run_clock_ms(now - 600_000, Some(now), now), Some(0));
        assert_eq!(run_clock_ms(now - 600_000, None, now), Some(600_000));
        assert_eq!(run_clock_ms(0, None, now), None);
    }

    fn node_with(inbox: Vec<InboxItem>) -> NodeState {
        let mut st = NodeState::for_test();
        st.inbox = VecDeque::from(inbox);
        st
    }

    fn request(id: u64, from: Party, text: &str) -> Request {
        Request {
            id,
            from,
            to: 1,
            content: text.into(),
            open: true,
            created_at: "22:08:22".into(),
            created_ms: 1,
            ..Default::default()
        }
    }

    /// A drawing in another agent's message shows as its name, not its source.
    #[test]
    fn a_drawing_in_a_waiting_message_is_named() {
        let flow = "봐 주세요.\n```mermaid\nflowchart TD\na --> b\n```\n끝";
        let chart = "```chart\n{\"type\":\"bar\",\"title\":\"처리\",\"x\":[\"a\"],\"series\":[{\"name\":\"s\",\"values\":[1]}]}\n```";
        let requests = HashMap::from([(2, request(2, Party::Node(5), flow)), (6, request(6, Party::Node(1), "child"))]);
        let reply = InboxItem::Reply { child: 6, from: 5, content: chart.into(), error: false, notice: false };
        let mut st = node_with(vec![InboxItem::Request(2), reply]);
        st.status = Status::Running;
        let name = |n: u64| format!("agent-{n}");
        let view = waiting_view(&st, &requests, "g", 1, false, false, &mut Grace::default(), Instant::now(), &name);
        let shown: Vec<&str> = view.others.rows.iter().map(|r| r.preview.as_str()).collect();
        assert_eq!(shown, ["봐 주세요. (순서도) 끝", "(차트: 처리)"]);
    }

    /// U8, U15: what waits is sorted into the user's messages and one line for the rest; the
    /// count is the same for every place, and the grace leaves an item out of all of them.
    #[test]
    fn u8_u15_others_sum_up_in_one_line_and_every_count_matches() {
        let name = |n: u64| format!("agent-{n}");
        let mut requests = HashMap::new();
        requests.insert(1, request(1, Party::User, "mine"));
        requests.insert(2, request(2, Party::Node(5), "do it"));
        let mut asked = request(3, Party::Node(5), "which file?");
        asked.ask = Some(crate::runtime::Ask { question: "which file?".into(), ..Default::default() });
        requests.insert(3, asked);
        let mut question = request(4, Party::Node(1), "q");
        question.ask = Some(crate::runtime::Ask { to_user: true, question: "q".into(), ..Default::default() });
        requests.insert(4, question);
        requests.insert(6, request(6, Party::Node(1), "child"));
        requests.insert(9, request(9, Party::Node(1), "child 2"));
        let reply = |child, error, notice| InboxItem::Reply { child, from: 5, content: "r".into(), error, notice };
        let mut st = node_with(vec![
            reply(6, false, false),
            reply(9, true, false),
            reply(4, false, false), // the user's answer
            reply(6, false, true),  // a status notice
            InboxItem::Request(2),
            InboxItem::Request(3),
            InboxItem::Request(1),
        ]);
        st.status = Status::Running;
        let mut grace = Grace::default();
        let view = waiting_view(&st, &requests, "g", 1, false, false, &mut grace, Instant::now(), &name);
        assert_eq!(view.count, 5);
        assert_eq!(view.count, view.mine.len() + view.others.rows.len(), "what is counted is drawn");
        assert_eq!(view.user_requests, HashSet::from([1]));
        assert_eq!(view.mine.iter().map(|m| m.req).collect::<Vec<_>>(), vec![1]);
        assert_eq!((view.others.requests, view.others.replies, view.others.errors), (2, 1, 1));
        assert_eq!(view.others.summary(), ("다른 에이전트 · 요청 2 · 답장 1".into(), Some("오류 1".into())));
        assert!(view.others.rows.iter().any(|r| r.preview.starts_with("질문 · which file?")));
        assert!(!view.others.rows.iter().any(|r| r.who.contains("#4")), "no user answer");
        assert_eq!(view.head, Some("지금 작업이 끝나면 순서대로 시작해요"));
        assert_eq!(view.strip_head, None, "a turn runs");

        // Idle: the first item gets a grace and is in no count; the others wait at once.
        st.status = Status::Idle;
        let mut grace = Grace::default();
        let t0 = Instant::now();
        let view = waiting_view(&st, &requests, "g", 1, false, false, &mut grace, t0, &name);
        assert_eq!(view.count, 4);
        assert_eq!(view.count, view.mine.len() + view.others.rows.len());
        assert_eq!(view.user_requests, HashSet::from([1]), "in its grace too: the card goes past it");
        assert_eq!(view.others.replies, 0);
        let later = waiting_view(&st, &requests, "g", 1, false, false, &mut grace, t0 + GRACE, &name);
        assert_eq!(later.count, 5);

        // Only the user's answers: nothing waits, no head word.
        let only = node_with(vec![reply(4, false, false)]);
        let view = waiting_view(&only, &requests, "g", 1, false, false, &mut Grace::default(), t0, &name);
        assert_eq!((view.count, view.head, view.strip_head), (0, None, None));
        let view = waiting_view(&only, &requests, "g", 1, true, false, &mut Grace::default(), t0, &name);
        assert_eq!(view.strip_head, Some("멈춤"));
    }

    /// Replies held for `wait_all_replies`, a retry, a block, and a count-only backend.
    #[test]
    fn the_view_picks_heads_from_the_node_and_reads_count_only_backends() {
        let name = |n: u64| format!("agent-{n}");
        let mut requests = HashMap::new();
        requests.insert(6, request(6, Party::Node(1), "child"));
        requests.insert(1, request(1, Party::User, "mine"));
        let mut st =
            node_with(vec![InboxItem::Reply { child: 6, from: 5, content: "r".into(), error: false, notice: false }]);
        let view = waiting_view(&st, &requests, "g", 1, false, true, &mut Grace::default(), Instant::now(), &name);
        // The first item of an idle node is in its grace: look again after it.
        let mut grace = Grace::default();
        let t0 = Instant::now();
        waiting_view(&st, &requests, "g", 1, false, true, &mut grace, t0, &name);
        let held = waiting_view(&st, &requests, "g", 1, false, true, &mut grace, t0 + GRACE, &name);
        assert_eq!(view.count, 0);
        assert_eq!(held.head, Some("나머지 답장이 오면 함께 시작해요"));
        assert_eq!(held.strip_head, Some("시작 대기"));

        st.inbox = VecDeque::from([InboxItem::Request(1)]);
        st.retry = Some(RetryState { kind: FailureKind::Network, attempt: 1, at_ms: 0 });
        let view = waiting_view(&st, &requests, "g", 1, false, false, &mut Grace::default(), t0, &name);
        assert_eq!(
            (view.count, view.head, view.strip_head),
            (1, Some("앞 작업을 다시 시도한 뒤 순서대로 시작해요"), Some("재시도 대기"))
        );
        st.held_by_block = true;
        let view = waiting_view(&st, &requests, "g", 1, false, false, &mut Grace::default(), t0, &name);
        assert_eq!((view.head, view.strip_head), (Some("한도가 풀리면 순서대로 시작해요"), Some("한도 대기")));

        let mut old = node_with(Vec::new());
        old.mirror_queued = 3;
        let view = waiting_view(&old, &requests, "g", 1, false, false, &mut Grace::default(), t0, &name);
        assert!(view.counts_only && view.mine.is_empty() && view.head.is_none());
        assert_eq!((view.count, view.strip_head), (3, Some("시작 대기")));
    }

    /// U4: three or fewer show three lines each, four or more one; what doesn't fit opens.
    #[test]
    fn u4_messages_fold_by_how_many_wait() {
        assert_eq!((folded_lines(1), folded_lines(3), folded_lines(4), folded_lines(9)), (3, 3, 1, 1));
        assert!(!folds("짧은 글", 1));
        assert!(!folds("하나\n둘\n셋", 3));
        assert!(folds("하나\n둘\n셋", 1));
        assert!(folds("하나\n둘\n셋\n넷", 3));
        assert!(folds(&"긴 글 ".repeat(40), 3), "one long line wraps past three");
        let pictured =
            crate::attachments::compose_message_with_images("봐 줘", &[std::path::PathBuf::from("/tmp/a.png")]);
        assert!(folds(&pictured, 3), "pictures show only when it opens");
        // A drawing is only its name until it opens, however short: also one that can't be read, and
        // among a few words. Other code folds as text does.
        for text in [
            "```chart\n{}\n```",
            "~~~Chart\n~~~",
            "```chart",
            "```chart\n{}\n```\n글",
            "```mermaid\nflowchart TD\n```",
            "```mermaid\ngraph",
        ] {
            assert!(folds(text, 3), "{text:?}");
        }
        for text in ["```rust\na\n```", "- ```chart\n  ```", "```mermaid\npie\n```", "- ```mermaid\n  graph\n  ```"] {
            assert!(!folds(text, 3), "{text:?}");
        }
    }

    /// U13: through a mirror of an older backend. Without the `started_ms` key the waiting area
    /// follows the old rule; a backend that sends only how many wait gets an inert `대기 N`.
    #[test]
    fn u13_older_backends_through_a_fake_mirror() {
        use serde_json::json;
        let mut graph = crate::model::Graph::default();
        let node = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        let request = |id: u64| {
            let mut raw = serde_json::to_value(Request {
                id,
                from: Party::User,
                to: node,
                content: format!("m{id}"),
                open: true,
                created_ms: 1,
                ..Default::default()
            })
            .unwrap();
            raw.as_object_mut().unwrap().remove("started_ms");
            raw
        };
        let name = |n: u64| format!("agent-{n}");
        let mirror = crate::runtime::AgentRuntime::inert();
        mirror.apply_test_mirror(&json!({
            "version": 1, "graph_rev": 1, "graph": graph,
            "requests": [request(1), request(2), request(3)],
            "nodes": [{"id": node, "status": "running", "active": 1, "current": {"Request": 1},
                "inbox": [{"Request": 2}, {"Request": 3}], "resumed": false, "log": []}],
        }));
        {
            let s = mirror.lock();
            assert!(s.requests[&2].started_ms_missing);
            let view = waiting_view(
                &s.nodes[&node],
                &s.requests,
                "m",
                node,
                false,
                false,
                &mut Grace::default(),
                Instant::now(),
                &name,
            );
            assert!(!view.counts_only);
            assert_eq!(view.mine.iter().map(|m| m.req).collect::<Vec<_>>(), [2, 3]);
            assert_eq!(view.count, 2);
        }
        // Only a count.
        mirror.apply_test_mirror(&json!({
            "version": 2, "graph_rev": 1, "graph": graph,
            "requests": [request(1), request(2), request(3)],
            "nodes": [{"id": node, "status": "running", "active": 1, "queued": 2, "log": []}],
        }));
        let s = mirror.lock();
        let view = waiting_view(
            &s.nodes[&node],
            &s.requests,
            "m",
            node,
            false,
            false,
            &mut Grace::default(),
            Instant::now(),
            &name,
        );
        assert!(view.counts_only && view.mine.is_empty() && view.head.is_none());
        assert_eq!(view.count, 2);
    }

    /// Review 460, 1: text in `[ ]` that is not a link stays.
    #[test]
    fn brackets_that_are_not_links_keep_their_text() {
        let file = std::path::PathBuf::from("/tmp/a.pdf");
        let with = |text: &str| crate::attachments::compose_message(text, &[], std::slice::from_ref(&file));
        assert_eq!(text_and_images(&with("[중요] 이 파일 봐 줘")), ("[중요] 이 파일 봐 줘".to_string(), 1));
        assert_eq!(text_and_images(&with("arr[0] 이 왜 0이야?")), ("arr[0] 이 왜 0이야?".to_string(), 1));
        let big = "[".repeat(500 * 1024);
        assert_eq!(text_and_images(&big).1, 0);
    }

    #[test]
    fn image_links_are_counted_and_left_out_of_the_folded_text() {
        let text = crate::attachments::compose_message_with_images(
            "고쳐 줘",
            &[std::path::PathBuf::from("/tmp/a b.png"), std::path::PathBuf::from("/tmp/c.png")],
        );
        assert_eq!(text_and_images(&text), ("고쳐 줘".to_string(), 2));
        assert_eq!(text_and_images("그냥 글 ![x](y)"), ("그냥 글 ![x](y)".to_string(), 0));
    }

    #[test]
    fn file_links_count_with_pictures_and_other_links_stay() {
        let text = crate::attachments::compose_message(
            "봐 줘 [문서](<https://a.b>)",
            &[std::path::PathBuf::from("/tmp/a.png")],
            &[std::path::PathBuf::from("/tmp/보고서 (최종).pdf"), std::path::PathBuf::from("/tmp/b.zip")],
        );
        assert_eq!(text_and_images(&text), ("봐 줘 [문서](<https://a.b>)".to_string(), 3));
    }
}
