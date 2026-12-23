//! The inbox (docs/ask-user-spec.md 4.1–4.9, 5): the top bar's `수신함` button and its badge, the
//! panel over the canvas with every connected machine's questions, usage limits, default
//! questions, errors and replies, the question cards (also in an agent's chat) and the strip
//! above the chat box. What it decides is in `crate::inbox::{view, cards}`; this draws it and
//! talks to the backends.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    ScrollHandle, SharedString, Subscription, Window, div, prelude::*, px, relative, rgb,
};
use serde_json::Value;

use crate::drawing::figure::Place;
use crate::inbox::cards::{self, Card, CardKey, Choice, Draft, KeyAct, Phase, QuestionKey, StripMode, Vanished};
use crate::inbox::view::{self, Badge, InboxView, MachineInput, ReadMarks, ViewQuestion, ViewReply};
use crate::inbox::{InboxResponse, ReplyKind, display_name, plain_text, shorten};
use crate::machines::MachineId;
use crate::runtime::{Ask, AskOutcome, MessageIntent};
use crate::text_input::{Changed, Submit, TextInput};

use super::GraphEditor;
use super::components::{OneLine, dot, ghost, tip};
use super::markdown::{MarkdownTextCache, render_markdown};
use super::palette::{FocusTarget, pretty_key};
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, FAINT, FS_BODY, FS_BODY_SM, FS_META, GREEN, MUTED, PANEL, RAISED,
    RED, SURFACE, TEXT, alpha,
};
use super::toast::NodeRef;

/// The input's hint (5.4).
const INPUT_HINT: &str = "직접 쓰거나 덧붙이기 (비밀번호나 키는 적지 마세요)";
/// `보내기`'s tooltip (5.3).
const SEND_TIP: &str = "답은 에이전트에게 글로만 전해져요. 앱의 권한은 바뀌지 않아요";
const DISCONNECTED: &str = "연결이 끊겨서 지금은 답할 수 없어요";
const UPSTREAM_CLOSED: &str = "맡긴 요청은 이미 끝났어요. 답하면 이 에이전트만 이어서 일해요";

/// A machine as the inbox and `inbox.json` know it.
pub(super) fn machine_key(id: &MachineId) -> String {
    match id {
        MachineId::Local => "local".into(),
        MachineId::Remote(r) => format!("ssh:{r}"),
    }
}

fn machine_of(key: &str) -> MachineId {
    match key.strip_prefix("ssh:") {
        Some(r) => MachineId::Remote(r.to_string()),
        None => MachineId::Local,
    }
}

/// What the app last read from one machine.
#[derive(Default)]
struct Fetched {
    /// `/api/graphs`, whole.
    graphs: Option<Value>,
    /// `/api/inbox`; `None` from an older backend (or not read yet).
    inbox: Option<InboxResponse>,
    /// The `inbox_rev` and `started_ms` it was read for: read again only when they move.
    asked: Option<(Option<u64>, Option<i64>)>,
    in_flight: bool,
    /// `/api/inbox` failed (not a 404) and never answered yet: the machine's errors still show,
    /// from the graph list, until it does.
    failed: bool,
}

/// The inbox of a machine whose `/api/inbox` fails: nothing but the errors its graph list has.
static NO_INBOX: std::sync::LazyLock<InboxResponse> = std::sync::LazyLock::new(InboxResponse::default);

/// A reply's whole text, as `GET …/request/{id}` gave it.
#[derive(Clone)]
enum FullText {
    Loading,
    Text(String),
    /// 404: pruned; the start in the list is all there is.
    Pruned,
    Failed(String),
}

struct QuestionInput {
    input: Entity<TextInput>,
    _subs: [Subscription; 2],
}

/// The chat strip of one agent: machine, graph, agent.
type StripKey = (MachineId, String, u64);

pub(crate) struct InboxUi {
    pub(super) open: bool,
    pub(super) focus: FocusHandle,
    scroll: ScrollHandle,
    fetched: HashMap<MachineId, Fetched>,
    read: ReadMarks,
    pub(super) view: InboxView,
    /// Errors the user dismissed: machine, graph, agent, failure.
    dismissed: HashSet<(String, String, u64, u64)>,
    /// Per question, in memory like the chat drafts: the input, and what is chosen (4.3).
    inputs: HashMap<QuestionKey, QuestionInput>,
    choices: HashMap<QuestionKey, Choice>,
    phases: HashMap<QuestionKey, Phase>,
    /// The questions listed at the last look, to see which left.
    live: HashMap<QuestionKey, ViewQuestion>,
    /// Questions no longer listed that stay on screen: sent ones until the panel closes, closed
    /// ones the user wrote on until they are sent anew or dismissed.
    ghosts: Vec<ViewQuestion>,
    /// The cards in the order shown since the panel opened (4.2).
    order: Vec<CardKey>,
    focused: Option<CardKey>,
    /// Questions whose `더 보기` is open; replies opened; their whole texts.
    contexts: HashSet<QuestionKey>,
    expanded: HashSet<QuestionKey>,
    full: HashMap<QuestionKey, FullText>,
    /// `[바꾸기]` open on a default question or a reply `기본값으로 정함`.
    changing: HashSet<QuestionKey>,
    md: MarkdownTextCache,
    /// The chat strips set to something else than answering (4.6).
    strips: HashMap<StripKey, StripMode>,
    /// For a strip that is `Closed`: the questions the 409 was for.
    closed_for: HashMap<StripKey, Vec<u64>>,
    /// Questions whose words go as a new request now (`[바꾸기]`, `[새 메시지로 보내기]`): one at
    /// a time.
    sending_new: HashSet<QuestionKey>,
    /// The questions the strip showed at the last frame: what a message sent now answers.
    strip_shown: RefCell<Option<(StripKey, Vec<u64>)>>,
    /// `이어서 요청하기` on an agent of another graph: its chat gets the focus once it is open.
    pub(super) chat_after_open: Option<NodeRef>,
}

impl InboxUi {
    pub(super) fn new(root: &Path, cx: &mut Context<GraphEditor>) -> Self {
        Self {
            open: false,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            fetched: HashMap::new(),
            read: ReadMarks::load(root),
            view: InboxView::default(),
            dismissed: HashSet::new(),
            inputs: HashMap::new(),
            choices: HashMap::new(),
            phases: HashMap::new(),
            live: HashMap::new(),
            ghosts: Vec::new(),
            order: Vec::new(),
            focused: None,
            contexts: HashSet::new(),
            expanded: HashSet::new(),
            full: HashMap::new(),
            changing: HashSet::new(),
            md: MarkdownTextCache::default(),
            strips: HashMap::new(),
            closed_for: HashMap::new(),
            sending_new: HashSet::new(),
            strip_shown: RefCell::new(None),
            chat_after_open: None,
        }
    }

    fn draft(&self, key: &QuestionKey, cx: &App) -> Draft {
        Draft {
            choice: self.choices.get(key).cloned().unwrap_or_default(),
            text: self.inputs.get(key).map(|i| i.input.read(cx).text().to_string()).unwrap_or_default(),
        }
    }

    fn phase(&self, key: &QuestionKey) -> Phase {
        self.phases.get(key).cloned().unwrap_or_default()
    }

    /// Everything kept for a question goes.
    fn forget(&mut self, key: &QuestionKey) {
        self.inputs.remove(key);
        self.choices.remove(key);
        self.phases.remove(key);
        self.contexts.remove(key);
        self.ghosts.retain(|g| qkey(g) != *key);
    }

    /// Whether the user is writing or choosing in the panel: nothing moves then (4.2).
    fn cards_now(&self) -> Vec<Card> {
        let mut all: Vec<ViewQuestion> = self.view.questions.clone();
        for g in &self.ghosts {
            if !all.iter().any(|q| qkey(q) == qkey(g)) {
                all.push(g.clone());
            }
        }
        cards::cards(&all)
    }

    /// The cards in their order on screen.
    fn shown_cards(&self) -> Vec<Card> {
        let cards = self.cards_now();
        let keys: Vec<CardKey> = cards.iter().map(|c| c.key.clone()).collect();
        let order = if self.order.is_empty() { keys } else { view::keep_order(&self.order, &keys) };
        order.into_iter().filter_map(|k| cards.iter().find(|c| c.key == k).cloned()).collect()
    }
}

/// What `/api/inbox` is read again for: the graph list's `inbox_rev` and the backend's start.
fn inbox_key(graphs: &Value) -> (Option<u64>, Option<i64>) {
    (graphs["inbox_rev"].as_u64(), graphs["started_ms"].as_i64())
}

fn qkey(q: &ViewQuestion) -> QuestionKey {
    QuestionKey::new(&q.machine, &q.question.graph, q.question.id)
}

fn reply_key(r: &ViewReply) -> QuestionKey {
    QuestionKey::new(&r.machine, &r.reply.graph, r.reply.id)
}

/// `14:30`, this PC's time.
fn clock(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

fn age(ms: i64) -> String {
    crate::quota::age_text(ms / 1000, chrono::Utc::now().timestamp())
}

/// A thin section title with a rule: `── 질문 2 ──────`.
fn section(title: String, right: Option<AnyElement>) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .pt_1()
        .child(
            div()
                .flex_none()
                .text_size(px(FS_META))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(MUTED))
                .child(title),
        )
        .child(div().flex_1().h(px(1.)).bg(rgb(BORDER)))
        .children(right)
}

fn small_button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    ghost(id)
        .flex_none()
        .px_1p5()
        .py_0p5()
        .text_size(px(FS_META))
        .border_1()
        .border_color(rgb(BORDER))
        .child(label.into())
}

fn link(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex_none()
        .text_size(px(FS_META))
        .text_color(rgb(FAINT))
        .cursor_pointer()
        .hover(|s| s.text_color(rgb(TEXT)))
        .child(label.into())
}

/// The agent's words, always inside this box (5.1) and as plain text (5.2).
fn question_box(
    id: SharedString,
    ask: &Ask,
    show_context: bool,
    cx: &mut Context<GraphEditor>,
    key: QuestionKey,
) -> gpui::Div {
    let question = plain_text(&ask.question);
    let context = plain_text(&ask.context);
    let long = context.chars().count() > 140;
    let shown = if long && !show_context { shorten(&context, 140) } else { context.clone() };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .px_2p5()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .bg(rgb(BG))
        .child(div().text_size(px(FS_META)).text_color(rgb(FAINT)).child("에이전트의 질문"))
        .child(div().text_size(px(FS_BODY)).line_height(relative(1.5)).text_color(rgb(TEXT)).child(question))
        .when(!context.is_empty(), |d| {
            d.child(div().text_size(px(FS_BODY_SM)).line_height(relative(1.45)).text_color(rgb(MUTED)).child(shown))
        })
        .when(long, |d| {
            d.child(link(id, if show_context { "접기" } else { "더 보기" }).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if !this.inbox.contexts.remove(&key) {
                        this.inbox.contexts.insert(key.clone());
                    }
                    cx.notify();
                },
            )))
        })
}

impl GraphEditor {
    // ---- reading the backends ----

    /// Takes in a machine's `/api/graphs` answer: keeps it, and reads `/api/inbox` again when its
    /// `inbox_rev` or start time moved (off the UI thread).
    pub(super) fn inbox_take_graphs(&mut self, id: &MachineId, v: &Value, cx: &mut Context<Self>) {
        let key = inbox_key(v);
        let f = self.inbox.fetched.entry(id.clone()).or_default();
        f.graphs = Some(v.clone());
        let due = f.asked != Some(key) && !f.in_flight;
        if due {
            self.fetch_inbox(id.clone(), key, cx);
        }
        self.inbox_rebuild(cx);
    }

    fn fetch_inbox(&mut self, id: MachineId, key: (Option<u64>, Option<i64>), cx: &mut Context<Self>) {
        let Some(backend) = self.machine(&id).filter(|m| m.connected()).and_then(|m| m.backend.clone()) else {
            return;
        };
        if let Some(f) = self.inbox.fetched.get_mut(&id) {
            f.in_flight = true;
        }
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.inbox() }).await;
            this.update(cx, |this, cx| {
                let Some(f) = this.inbox.fetched.get_mut(&id) else { return };
                f.in_flight = false;
                match got {
                    Ok(inbox) => {
                        f.inbox = inbox;
                        f.asked = Some(key);
                        f.failed = false;
                    }
                    // Asked again at the next poll. Never read yet: its errors show meanwhile.
                    Err(_) if f.asked.is_some() || f.failed => return,
                    Err(_) => f.failed = true,
                }
                this.inbox_rebuild(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A machine left the list: what was read from it goes too.
    pub(super) fn inbox_forget_machine(&mut self, id: &MachineId, cx: &mut Context<Self>) {
        self.inbox.fetched.remove(id);
        self.inbox_rebuild(cx);
    }

    /// Builds the inbox again from what every machine last told, and the read marks; then sees
    /// which questions left the list.
    pub(super) fn inbox_rebuild(&mut self, cx: &mut Context<Self>) {
        let mut read_changed = false;
        for m in &self.machines {
            // Until `/api/inbox` answered once it isn't known whether the backend has it: a first
            // look by the older rule would take the replies it doesn't list as new.
            let Some(f) = self.inbox.fetched.get(&m.id).filter(|f| f.asked.is_some()) else { continue };
            let Some(graphs) = f.graphs.as_ref() else { continue };
            let machine = machine_key(&m.id);
            let all: Vec<String> = view::graphs_of(graphs).into_iter().map(|(id, _)| id).collect();
            // A graph list newer than the inbox in hand: a graph new in it waits for the inbox
            // that has its replies. An older backend's replies come with the list itself.
            let current = f.inbox.is_none() || f.asked == Some(inbox_key(graphs));
            let ids = view::graphs_to_observe(&self.inbox.read, &machine, &all, current);
            let older;
            let replies = match f.inbox.as_ref() {
                Some(inbox) => &inbox.replies,
                None => {
                    older = view::older_backend_inbox(graphs);
                    &older.replies
                }
            };
            read_changed |= self.inbox.read.observe(&machine, &ids, replies, f.inbox.is_none());
        }
        self.inbox.view = self.inbox_build();
        // What the agent on screen answered is read: its chat is open (4.5).
        if let Some(sel) = self.selected {
            read_changed |= self.inbox_mark_agent_read(sel);
        }
        if read_changed {
            self.inbox.read.save(&self.store_root).ok();
            self.inbox.view = self.inbox_build();
        }
        self.inbox_track_vanished(cx);
    }

    /// The inbox of every machine read so far, with the read marks and dismissed errors.
    fn inbox_build(&self) -> InboxView {
        let parts: Vec<(String, &super::machines_ui::MachineConn, &Fetched)> = self
            .machines
            .iter()
            .filter_map(|m| Some((machine_key(&m.id), m, self.inbox.fetched.get(&m.id)?)))
            .filter(|(_, _, f)| f.graphs.is_some() && (f.asked.is_some() || f.failed))
            .collect();
        let inputs: Vec<MachineInput<'_>> = parts
            .iter()
            .map(|(key, m, f)| MachineInput {
                machine: key,
                label: m.label(),
                // `/api/inbox` fails and never answered: no questions or replies are known, but
                // the errors of the graph list are.
                inbox: if f.asked.is_none() { Some(&*NO_INBOX) } else { f.inbox.as_ref() },
                graphs: f.graphs.as_ref(),
                connected: m.connected(),
            })
            .collect();
        view::build(&inputs, &self.inbox.read).without_dismissed(&self.inbox.dismissed)
    }

    /// Questions that left the list since the last look (4.3): a sent one stays in place, one the
    /// user wrote on stays and says how it closed, the rest go.
    fn inbox_track_vanished(&mut self, cx: &mut Context<Self>) {
        let now: HashMap<QuestionKey, ViewQuestion> =
            self.inbox.view.questions.iter().chain(&self.inbox.view.defaults).map(|q| (qkey(q), q.clone())).collect();
        let gone: Vec<(QuestionKey, ViewQuestion)> = self
            .inbox
            .live
            .iter()
            .filter(|(k, _)| !now.contains_key(*k))
            .map(|(k, q)| (k.clone(), q.clone()))
            .collect();
        for (key, q) in gone {
            let phase = self.inbox.phase(&key);
            if !q.question.blocking {
                // A default question goes on as a reply (`기본값으로 정함`), its words with it.
                if !matches!(phase, Phase::Sending) {
                    self.inbox.phases.remove(&key);
                }
                continue;
            }
            match cards::on_vanish(&phase, &self.inbox.draft(&key, cx)) {
                // Sent while the panel was closed (in the chat): nothing to keep in place.
                Vanished::Keep if matches!(phase, Phase::Sent { .. }) && !self.inbox.open => self.inbox.forget(&key),
                Vanished::Keep => self.inbox_keep(q),
                Vanished::AskWhy => {
                    self.inbox_keep(q);
                    self.ask_why_closed(key, cx);
                }
                Vanished::Drop => self.inbox.forget(&key),
            }
        }
        self.inbox.ghosts.retain(|g| !now.contains_key(&qkey(g)));
        self.inbox.live = now;
    }

    fn inbox_keep(&mut self, q: ViewQuestion) {
        if !self.inbox.ghosts.iter().any(|g| qkey(g) == qkey(&q)) {
            self.inbox.ghosts.push(q);
        }
    }

    /// Asks the backend how a question closed, for its card's line.
    fn ask_why_closed(&mut self, key: QuestionKey, cx: &mut Context<Self>) {
        let Some(backend) = self.inbox_backend(&key.machine) else {
            self.inbox.phases.insert(key, cards::phase_of_outcome(None));
            return;
        };
        let (graph, id) = (key.graph.clone(), key.id);
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.request_text(&graph, id) }).await;
            this.update(cx, |this, cx| {
                let outcome = got.ok().flatten().and_then(|t| t.ask).and_then(|a| a.outcome);
                if this.inbox.ghosts.iter().any(|g| qkey(g) == key) {
                    this.inbox.phases.insert(key, cards::phase_of_outcome(outcome.as_ref()));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Whether a machine can be answered now: its connection, as of this frame.
    fn inbox_connected(&self, machine: &str) -> bool {
        self.machine(&machine_of(machine)).is_some_and(|m| m.connected())
    }

    fn inbox_backend(&self, machine: &str) -> Option<crate::client::Backend> {
        self.machine(&machine_of(machine)).filter(|m| m.connected()).and_then(|m| m.backend.clone())
    }

    // ---- read marks (4.5) ----

    /// Marks the replies of agent `sel` (a group: its leader) of the graph on screen read.
    /// Returns whether any was unread (the caller saves).
    fn inbox_mark_agent_read(&mut self, sel: u64) -> bool {
        let node = self.graph.group(sel).and_then(|g| g.leader()).unwrap_or(sel);
        let machine = machine_key(&self.active_machine);
        let ids: Vec<u64> = self
            .inbox
            .view
            .replies
            .iter()
            .filter(|r| {
                !r.read && r.machine == machine && r.reply.graph == self.active_graph_id && r.reply.node == node
            })
            .map(|r| r.reply.id)
            .collect();
        let mut changed = false;
        for id in ids {
            changed |= self.inbox.read.mark_read(&machine, &self.active_graph_id, id);
        }
        changed
    }

    /// An agent was opened: its replies are read (4.5).
    pub(super) fn inbox_agent_opened(&mut self, sel: u64, cx: &mut Context<Self>) {
        if self.inbox_mark_agent_read(sel) {
            self.inbox.read.save(&self.store_root).ok();
            self.inbox_rebuild(cx);
        }
    }

    fn inbox_mark_read(&mut self, key: &QuestionKey, node: u64, cx: &mut Context<Self>) {
        if self.inbox.read.mark_read(&key.machine, &key.graph, key.id) {
            self.inbox.read.save(&self.store_root).ok();
            // The agent's dot on the canvas goes with it.
            if machine_of(&key.machine) == self.active_machine && key.graph == self.active_graph_id {
                self.unread.clear_opened(&key.graph, node, &self.graph);
            }
            self.inbox_rebuild(cx);
        }
    }

    fn inbox_mark_all_read(&mut self, cx: &mut Context<Self>) {
        if self.inbox.read.mark_all_read(&self.inbox.view) {
            self.inbox.read.save(&self.store_root).ok();
            for r in self.inbox.view.replies.clone() {
                if machine_of(&r.machine) == self.active_machine && r.reply.graph == self.active_graph_id {
                    self.unread.clear_opened(&r.reply.graph, r.reply.node, &self.graph);
                }
            }
            self.inbox_rebuild(cx);
        }
    }

    /// The dot of a graph row in the navigator, from the inbox (4.5): unread replies and errors.
    /// `None` for an older backend, which keeps the rule it had.
    pub(super) fn inbox_graph_dot(&self, machine: &MachineId, graph: &str) -> Option<bool> {
        self.inbox.fetched.get(machine)?.inbox.as_ref()?;
        Some(self.inbox.view.graph_dot(&machine_key(machine), graph))
    }

    /// The badge's count of long usage-limit blocks the user hasn't chosen to wait out.
    fn inbox_badge(&self) -> Badge {
        self.inbox.view.badge(self.long_blocks())
    }

    // ---- opening and closing ----

    pub(super) fn toggle_inbox(&mut self, _: &super::ToggleInbox, window: &mut Window, cx: &mut Context<Self>) {
        if self.inbox.open {
            self.close_inbox(cx);
            window.focus(&self.focus, cx);
        } else {
            self.open_inbox(None, cx);
            window.focus(&self.inbox.focus, cx);
        }
    }

    /// Opens the panel with the focus on `card`, else on the first question (4.9).
    pub(super) fn open_inbox(&mut self, card: Option<CardKey>, cx: &mut Context<Self>) {
        if !self.inbox.open {
            self.inbox.open = true;
            self.inbox.order.clear();
        }
        let first = self.inbox.shown_cards().first().map(|c| c.key.clone());
        self.inbox.focused = card.or(first);
        self.overlay.pending_focus = Some(FocusTarget::Inbox);
        // What is in front of the user now is no news.
        self.drop_question_news();
        cx.notify();
    }

    pub(super) fn close_inbox(&mut self, cx: &mut Context<Self>) {
        self.inbox.open = false;
        self.inbox.order.clear();
        self.inbox.focused = None;
        // A sent card kept its place until now; one the user wrote on stays.
        let gone: Vec<QuestionKey> = self
            .inbox
            .ghosts
            .iter()
            .map(qkey)
            .filter(|k| !cards::kept_on_close(&self.inbox.phase(k), &self.inbox.draft(k, cx)))
            .collect();
        for k in gone {
            self.inbox.forget(&k);
        }
        cx.notify();
    }

    /// A toast's `[답하기]`: the inbox, on the card of that agent's question.
    pub(super) fn open_question(&mut self, target: &NodeRef, cx: &mut Context<Self>) {
        let machine = self.machine_for_backend_key(&target.backend_key).map(|m| machine_key(&m));
        let card = self
            .inbox
            .shown_cards()
            .into_iter()
            .find(|c| {
                Some(&c.key.machine) == machine.as_ref()
                    && c.key.graph == target.graph_id
                    && c.first().question.node == target.node_id
            })
            .map(|c| c.key);
        self.open_inbox(card, cx);
    }

    /// Opens agent `node`; with `chat`, its chat box gets the focus (`이어서 요청하기`).
    fn inbox_open_agent(&mut self, machine: &str, graph: String, node: u64, chat: bool, cx: &mut Context<Self>) {
        let mid = machine_of(machine);
        let Some(backend_key) = self.machine(&mid).and_then(|m| m.backend.as_ref()).map(super::backend_key_of) else {
            self.notice_warn("대상 백엔드가 연결되어 있지 않아요.");
            return;
        };
        let target = NodeRef { backend_key, graph_id: graph, node_id: node };
        let here = mid == self.active_machine && target.graph_id == self.active_graph_id;
        if chat && !here {
            self.inbox.chat_after_open = Some(target.clone());
        }
        self.open_or_retry_node_ref(target, false, cx);
        if chat && here {
            self.tab = super::Tab::Activity;
            self.overlay.pending_focus = Some(FocusTarget::Chat);
        }
        cx.notify();
    }

    // ---- answering ----

    /// Makes the inputs the frame draws, for the panel's cards and the chat's questions.
    pub(super) fn inbox_prepare(&mut self, cx: &mut Context<Self>) {
        let mut keys: Vec<QuestionKey> = Vec::new();
        if self.inbox.open {
            let cards = self.inbox.shown_cards();
            self.inbox.order = cards.iter().map(|c| c.key.clone()).collect();
            if self.inbox.focused.as_ref().is_none_or(|f| !self.inbox.order.contains(f)) {
                self.inbox.focused = self.inbox.order.first().cloned();
            }
            keys.extend(cards.iter().flat_map(Card::question_keys));
            keys.extend(self.inbox.changing.iter().cloned());
        }
        keys.extend(self.chat_question_keys());
        for key in keys {
            self.question_input(&key, cx);
        }
        self.settle_closed_strip(cx);
    }

    /// The strip of the agent on screen says `질문이 이미 닫혔어요…` only while it is about the
    /// questions that got the 409 and the text that wasn't sent (4.6): a new question shown, or
    /// an empty box, ends it.
    fn settle_closed_strip(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.selected else { return };
        let node = self.graph.recipient(sel).unwrap_or(sel);
        let key: StripKey = (self.active_machine.clone(), self.active_graph_id.clone(), node);
        if self.inbox.strips.get(&key) != Some(&StripMode::Closed) {
            return;
        }
        let shown = self.runtime.lock().chat_targets(node);
        let closed_for = self.inbox.closed_for.get(&key).cloned().unwrap_or_default();
        let empty = self.chat.read(cx).text().trim().is_empty();
        if !cards::closed_stays(&closed_for, &shown, empty) {
            self.inbox.strips.remove(&key);
            self.inbox.closed_for.remove(&key);
        }
    }

    fn question_input(&mut self, key: &QuestionKey, cx: &mut Context<Self>) -> Entity<TextInput> {
        if let Some(i) = self.inbox.inputs.get(key) {
            return i.input.clone();
        }
        let input = cx.new(|cx| TextInput::new(cx, "", INPUT_HINT).chat());
        let submit_key = key.clone();
        let submit = cx.subscribe(&input, move |this: &mut Self, _, _: &Submit, cx| {
            this.submit_question(&submit_key, cx);
        });
        let changed_key = key.clone();
        let changed = cx.subscribe(&input, move |this: &mut Self, input, _: &Changed, cx| {
            // Writing takes back `알아서 해 주세요`.
            if !input.read(cx).text().trim().is_empty()
                && this.inbox.choices.get(&changed_key) == Some(&Choice::Delegate)
            {
                this.inbox.choices.remove(&changed_key);
            }
            cx.notify();
        });
        self.inbox.inputs.insert(key.clone(), QuestionInput { input: input.clone(), _subs: [submit, changed] });
        input
    }

    /// Locks a question's input while its words go (4.3: `칸은 잠근다`), and opens it again.
    fn lock_question_input(&self, key: &QuestionKey, locked: bool, cx: &mut Context<Self>) {
        if let Some(i) = self.inbox.inputs.get(key) {
            i.input.update(cx, |t, cx| t.set_locked(locked, cx));
        }
    }

    /// Enter in a question's input: its card's `보내기`, or the `[바꾸기]` it belongs to.
    fn submit_question(&mut self, key: &QuestionKey, cx: &mut Context<Self>) {
        if let Some(card) = self.inbox.shown_cards().into_iter().find(|c| c.question_keys().contains(key)) {
            self.send_answers(card.question_keys(), cx);
            return;
        }
        if self.inbox.view.replies.iter().any(|r| reply_key(r) == *key && r.reply.kind == ReplyKind::Default) {
            self.send_change(key.clone(), cx);
            return;
        }
        self.send_answers(vec![key.clone()], cx);
    }

    fn choose(&mut self, key: &QuestionKey, choice: Choice, cx: &mut Context<Self>) {
        if !self.inbox.phase(key).answerable() {
            return;
        }
        if choice == Choice::Delegate {
            // `알아서 해 주세요` is the whole answer: the words go.
            if let Some(i) = self.inbox.inputs.get(key) {
                i.input.update(cx, |t, cx| t.set_text("", cx));
            }
        }
        if self.inbox.choices.get(key) == Some(&choice) {
            self.inbox.choices.remove(key);
        } else {
            self.inbox.choices.insert(key.clone(), choice);
        }
        cx.notify();
    }

    /// Sends what is chosen or written on `keys` (4.3). Each goes on its own; the card says how
    /// each went.
    fn send_answers(&mut self, keys: Vec<QuestionKey>, cx: &mut Context<Self>) {
        for key in keys {
            if !self.inbox.phase(&key).answerable() {
                continue;
            }
            let draft = self.inbox.draft(&key, cx);
            let Some(answer) = draft.answer() else { continue };
            let Some(backend) = self.inbox_backend(&key.machine) else { continue };
            self.inbox.phases.insert(key.clone(), Phase::Sending);
            // `보내는 중…`: the fields are locked (4.3).
            self.lock_question_input(&key, true, cx);
            let (graph, id, sent) = (key.graph.clone(), key.id, answer.clone());
            let written = draft.text;
            cx.spawn(async move |this, cx| {
                let got =
                    cx.background_executor().spawn(async move { backend.answer_question(&graph, id, &sent) }).await;
                this.update(cx, |this, cx| {
                    this.lock_question_input(&key, false, cx);
                    let phase = match got {
                        Ok(paused) => {
                            // What went is cleared; anything written since stays.
                            if let Some(i) = this.inbox.inputs.get(&key)
                                && i.input.read(cx).text() == written
                            {
                                i.input.update(cx, |t, cx| t.set_text("", cx));
                            }
                            this.inbox.choices.remove(&key);
                            Phase::Sent { answer: cards::answer_label(&answer), paused }
                        }
                        Err(e) => phase_of_error(&e),
                    };
                    this.inbox.phases.insert(key, phase);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    /// `[바꾸기]` of `기본값으로 정함`: a new request in words (4.5).
    fn send_change(&mut self, key: QuestionKey, cx: &mut Context<Self>) {
        if self.inbox.sending_new.contains(&key) {
            return;
        }
        let Some(r) = self.inbox.view.replies.iter().find(|r| reply_key(r) == key).cloned() else { return };
        let Some(ask) = r.reply.ask.clone() else { return };
        let draft = self.inbox.draft(&key, cx);
        let Some(answer) = draft.answer().filter(|a| !a.delegate) else { return };
        // The whole of what was chosen and written; `answer_label` is only the screen's line.
        let new = cards::change_value(&answer);
        let message = cards::change_default_message(&ask.question, ask.default.as_deref().unwrap_or_default(), &new);
        self.send_new_request(key, r.reply.node, message, cx);
    }

    /// `[새 메시지로 보내기]` of a closed card: its words as a new request.
    fn send_as_new_message(&mut self, key: QuestionKey, node: u64, cx: &mut Context<Self>) {
        let text = self.inbox.draft(&key, cx).text.trim().to_string();
        if text.is_empty() || self.inbox.sending_new.contains(&key) {
            return;
        }
        self.send_new_request(key, node, text, cx);
    }

    fn send_new_request(&mut self, key: QuestionKey, node: u64, message: String, cx: &mut Context<Self>) {
        let Some(backend) = self.inbox_backend(&key.machine) else {
            self.notice_warn(DISCONNECTED);
            return;
        };
        // One at a time, the words locked while they go.
        if !self.inbox.sending_new.insert(key.clone()) {
            return;
        }
        self.lock_question_input(&key, true, cx);
        let graph = key.graph.clone();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.new_request(&graph, node, &message) }).await;
            this.update(cx, |this, cx| {
                this.inbox.sending_new.remove(&key);
                this.lock_question_input(&key, false, cx);
                match got {
                    Ok(_) => {
                        this.inbox.changing.remove(&key);
                        this.inbox.forget(&key);
                        this.notice("새 요청으로 보냈어요.");
                    }
                    Err(e) => this.notice_error(format!("보내지 못했어요: {}", super::api_message(&e))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- the keyboard (4.9) ----

    fn inbox_key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return;
        }
        let cards = self.inbox.shown_cards();
        let at = self.inbox.focused.as_ref().and_then(|k| cards.iter().position(|c| &c.key == k));
        let card = at.map(|i| &cards[i]);
        // The question the keys act on: the card's first one still open.
        let target = card.and_then(|c| {
            c.questions.iter().find(|q| self.inbox.phase(&qkey(q)).answerable()).map(|q| (qkey(q), q.clone()))
        });
        let focused_input = self.inbox.inputs.values().find(|i| i.input.focus_handle(cx).is_focused(window));
        let composing = focused_input.is_some_and(|i| i.input.read(cx).is_composing());
        let options = target.as_ref().map_or(0, |(_, q)| q.question.ask.options.len());
        let ready = card.is_some_and(|c| c.question_keys().iter().any(|k| self.inbox.draft(k, cx).answer().is_some()));
        let key = if m.shift && e.keystroke.key == "tab" { "shift-tab" } else { e.keystroke.key.as_str() };
        match cards::panel_key(key, focused_input.is_some(), composing, options, ready) {
            KeyAct::Pass => return,
            act @ (KeyAct::Up | KeyAct::Down) => {
                let n = cards.len();
                if n > 0 {
                    let next = match (at, act) {
                        (None, _) => 0,
                        (Some(i), KeyAct::Up) => i.saturating_sub(1),
                        (Some(i), _) => (i + 1).min(n - 1),
                    };
                    self.inbox.focused = Some(cards[next].key.clone());
                }
            }
            KeyAct::Choose(n) => {
                if let Some((k, q)) = target
                    && let Some(o) = q.question.ask.options.get(n)
                {
                    let label = o.label.clone();
                    self.inbox.choices.insert(k, Choice::Option(label));
                }
            }
            KeyAct::FocusInput => {
                if let Some(i) = target.and_then(|(k, _)| self.inbox.inputs.get(&k)) {
                    window.focus(&i.input.focus_handle(cx), cx);
                }
            }
            KeyAct::Send => {
                if let Some(c) = card {
                    self.send_answers(c.question_keys(), cx);
                }
            }
            KeyAct::LeaveInput => window.focus(&self.inbox.focus, cx),
            KeyAct::Close => {
                self.close_inbox(cx);
                window.focus(&self.focus, cx);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    // ---- the top bar ----

    /// `수신함` and its badge, at the right of the top bar (4.1, 4.9).
    pub(super) fn render_inbox_button(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let compact = cards::compact_button(f32::from(window.viewport_size().width));
        let badge = match self.inbox_badge() {
            Badge::None => None,
            Badge::Dot => Some(dot(ACCENT, 7.).into_any_element()),
            Badge::Count { n, red } => {
                let c = if red { RED } else { AMBER };
                Some(
                    div()
                        .flex_none()
                        .min_w(px(16.))
                        .h(px(16.))
                        .px_1()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(c))
                        .text_size(px(FS_META))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(BG))
                        .child(n.to_string())
                        .into_any_element(),
                )
            }
        };
        let key = pretty_key("secondary-i");
        let tooltip =
            if compact { self.inbox.view.tooltip() } else { format!("{} ({key})", self.inbox.view.tooltip()) };
        ghost("inbox-btn")
            .flex_none()
            .px_2()
            .whitespace_nowrap()
            .when(self.inbox.open, |d| d.bg(rgb(RAISED)).text_color(rgb(TEXT)))
            .tooltip(tip(tooltip))
            .child("📥")
            .when(!compact, |d| d.child("수신함"))
            .children(badge)
            .on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_inbox(&super::ToggleInbox, window, cx)),
            )
            .into_any_element()
    }

    // ---- the panel ----

    /// The panel, `width` wide (4.2, 4.9).
    pub(super) fn render_inbox_panel(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        self.inbox.md.begin_frame("inbox".into());
        self.inbox.md.keep_in_view(&self.inbox.scroll);
        let view = &self.inbox.view;
        let cards = self.inbox.shown_cards();
        let limits = self.limit_rows(cx);
        let mut sections: Vec<AnyElement> = Vec::new();
        if !cards.is_empty() {
            let open = cards
                .iter()
                .filter(|c| c.questions.iter().any(|q| !matches!(self.inbox.phase(&qkey(q)), Phase::Sent { .. })))
                .count();
            let title = if open > 0 { format!("질문 {open}") } else { "질문".into() };
            sections.push(section(title, None).into_any_element());
            for (i, card) in cards.iter().enumerate() {
                let focused = self.inbox.focused.as_ref() == Some(&card.key);
                sections.push(self.render_card(i, card, focused, width, cx));
            }
        }
        if !limits.is_empty() {
            sections.push(section(format!("한도 {}", limits.len()), None).into_any_element());
            sections.extend(limits);
        }
        if !view.defaults.is_empty() {
            sections.push(section(format!("기본값으로 진행 중 {}", view.defaults.len()), None).into_any_element());
            for (i, q) in view.defaults.iter().enumerate() {
                sections.push(self.render_default_row(i, q, width, cx));
            }
        }
        if !view.errors.is_empty() {
            sections.push(section(format!("오류 {}", view.errors.len()), None).into_any_element());
            for (i, e) in view.errors.iter().enumerate() {
                sections.push(self.render_error_row(i, e, cx));
            }
        }
        if !view.replies.is_empty() {
            let all_read = link("inbox-all-read", "모두 읽음")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.inbox_mark_all_read(cx)))
                .into_any_element();
            let unread = view.replies.iter().any(|r| !r.read);
            sections.push(section("답장".into(), unread.then_some(all_read)).into_any_element());
            // One column without the panel's gap: 6px above and below each reply and a line
            // between them, none above the first (4.5).
            let mut rows = Vec::with_capacity(view.replies.len());
            for (i, r) in view.replies.iter().enumerate() {
                rows.push(
                    div()
                        .px_1()
                        .py(px(6.))
                        .when(i > 0, |d| d.border_t_1().border_color(rgb(BORDER)))
                        .child(self.render_reply_row(i, r, width, cx)),
                );
            }
            sections.push(div().flex().flex_col().children(rows).into_any_element());
        }
        let empty = sections.is_empty().then(|| {
            div()
                .pt_10()
                .flex()
                .flex_col()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(FS_BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(MUTED))
                        .child("확인할 것이 없어요"),
                )
                .child(
                    div()
                        .text_size(px(FS_BODY_SM))
                        .text_color(rgb(FAINT))
                        .child("에이전트가 묻거나 답하면 여기에 모여요"),
                )
        });
        self.inbox.md.finish_frame();
        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex_1()
                    .text_size(px(FS_BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child("수신함"),
            )
            .child(
                ghost("inbox-close")
                    .flex_none()
                    .px_2()
                    .tooltip(tip(format!("닫기 (Esc, {})", pretty_key("secondary-i"))))
                    .child("×")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_inbox(cx);
                        window.focus(&this.focus, cx);
                    })),
            );
        div()
            .id("inbox-panel")
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(width))
            .occlude()
            .track_focus(&self.inbox.focus)
            .on_key_down(cx.listener(Self::inbox_key_down))
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_l_1()
            .border_color(rgb(BORDER_STRONG))
            .child(header)
            .child(
                div()
                    .id("inbox-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.inbox.scroll)
                    .child(div().p_3().flex().flex_col().gap_2().children(sections).children(empty)),
            )
            .into_any_element()
    }

    /// A question card: who asks and where, the path, then each question with its options and
    /// input, and one `보내기` (4.2, 4.3).
    fn render_card(&self, i: usize, card: &Card, focused: bool, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let first = card.first();
        let q = &first.question;
        let keys = card.question_keys();
        let phases: Vec<Phase> = keys.iter().map(|k| self.inbox.phase(k)).collect();
        // Every one sent: one folded line, in place (4.3).
        if phases.iter().all(|p| matches!(p, Phase::Sent { .. })) {
            let line = folded_line(&phases);
            return div()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(alpha(GREEN, 0x12))
                .text_size(px(FS_BODY_SM))
                .text_color(rgb(GREEN))
                .child(format!("{line} · {} · {}", display_name(&q.name), first.place))
                .into_any_element();
        }
        let connected = self.inbox_connected(&first.machine);
        let (machine, graph, node) = (first.machine.clone(), q.graph.clone(), q.node);
        let head = div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(dot(AMBER, 7.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(TEXT))
                    .child(format!("{} · {} · {}", display_name(&q.name), first.place, age(q.created_ms))),
            )
            .child(link(("inbox-open-agent", i), "에이전트 보기").on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| this.inbox_open_agent(&machine, graph.clone(), node, false, cx),
            )));
        let mut body = div().flex().flex_col().gap_2().child(head);
        if let Some(path) = cards::path_line(q) {
            body = body.child(div().text_size(px(FS_META)).text_color(rgb(FAINT)).child(path));
        }
        if q.upstream_closed {
            body = body.child(div().text_size(px(FS_META)).text_color(rgb(FAINT)).opacity(0.8).child(UPSTREAM_CLOSED));
        }
        if let Some(ms) = q.limit_until_ms {
            body = body.child(
                div()
                    .text_size(px(FS_META))
                    .text_color(rgb(AMBER))
                    .child(format!("한도가 풀리면 이어서 일해요 ({})", clock(ms))),
            );
        }
        if !connected {
            body = body.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(AMBER)).child(DISCONNECTED));
        }
        for (j, vq) in card.questions.iter().enumerate() {
            body = body.child(self.render_question(&format!("c{i}-{j}"), vq, width, cx));
        }
        // One `보내기` for the card.
        let open = phases.iter().filter(|p| p.answerable() || matches!(p, Phase::Sending)).count();
        let sent = phases.iter().filter(|p| matches!(p, Phase::Sent { .. })).count();
        let sending = phases.iter().any(|p| matches!(p, Phase::Sending));
        let ready = keys
            .iter()
            .filter(|k| self.inbox.phase(k).answerable() && self.inbox.draft(k, cx).answer().is_some())
            .count();
        if sent > 0 && open > 0 && !sending {
            body =
                body.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(cards::remaining_line(open)));
        }
        if open > 0 {
            let can = ready > 0 && connected && !sending;
            let send_keys = keys.clone();
            body = body.child(div().flex().items_center().child(div().flex_1()).child(send_button(
                ("inbox-send", i),
                cards::send_label(ready, open, sending),
                can,
                cx.listener(move |this, _: &ClickEvent, _, cx| this.send_answers(send_keys.clone(), cx)),
            )));
        }
        let key = card.key.clone();
        div()
            .id(("inbox-card", i))
            .p_3()
            .rounded_lg()
            .bg(rgb(SURFACE))
            .border_1()
            .border_color(if focused && self.inbox.open { alpha(ACCENT, 0xcc) } else { rgb(BORDER) })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.inbox.focused = Some(key.clone());
                // The keys work on this card now, unless a click went into its input.
                if !this.inbox.inputs.values().any(|i| i.input.focus_handle(cx).is_focused(window)) {
                    window.focus(&this.inbox.focus, cx);
                }
                cx.notify();
            }))
            .child(body)
            .into_any_element()
    }

    /// One question of a card: the box, the options, the input, `알아서 해 주세요`, and what
    /// became of it. Also the chat's card (4.6).
    fn render_question(&self, id: &str, vq: &ViewQuestion, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let key = qkey(vq);
        let phase = self.inbox.phase(&key);
        if let Phase::Sent { .. } = phase {
            return div()
                .text_size(px(FS_BODY_SM))
                .text_color(rgb(GREEN))
                .child(phase.line().unwrap_or_default())
                .into_any_element();
        }
        let ask = &vq.question.ask;
        let show_context = self.inbox.contexts.contains(&key);
        let boxed = question_box(SharedString::from(format!("{id}-more")), ask, show_context, cx, key.clone());
        let over = phase.is_over();
        let mut el = div().flex().flex_col().gap_1p5().when(over, |d| d.opacity(0.6)).child(boxed);
        el = el.child(self.render_answer_fields(id, &key, ask, width, true, cx));
        if let Some(line) = phase.line() {
            let color = if matches!(phase, Phase::Failed(_)) { RED } else { MUTED };
            el = el.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(color)).child(line));
        }
        if over {
            let node = vq.question.node;
            let text = self.inbox.draft(&key, cx).text;
            let (k2, k3) = (key.clone(), key.clone());
            el = el.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(small_button(SharedString::from(format!("{id}-copy")), "복사").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            this.notice("클립보드에 복사했어요.");
                            cx.notify();
                        },
                    )))
                    .child(small_button(SharedString::from(format!("{id}-anew")), "새 메시지로 보내기").on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.send_as_new_message(k2.clone(), node, cx)),
                    ))
                    .child(div().flex_1())
                    .child(link(SharedString::from(format!("{id}-drop")), "×").tooltip(tip("지우기")).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.inbox.forget(&k3);
                            cx.notify();
                        }),
                    )),
            );
        }
        el.into_any_element()
    }

    /// The options (none chosen for the user, the recommended one marked), the input, and
    /// `알아서 해 주세요` (4.2).
    fn render_answer_fields(
        &self,
        id: &str,
        key: &QuestionKey,
        ask: &Ask,
        width: f32,
        delegate_too: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editable = self.inbox.phase(key).answerable();
        let chosen = self.inbox.choices.get(key).cloned().unwrap_or_default();
        let below = cards::detail_below(width);
        let mut el = div().flex().flex_col().gap_1();
        for (n, o) in ask.options.iter().enumerate() {
            let on = chosen == Choice::Option(o.label.clone());
            let recommended = ask.recommend.as_deref() == Some(o.label.as_str());
            let detail = plain_text(&o.detail);
            let label = div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(div().flex_none().text_color(rgb(if on { ACCENT } else { FAINT })).child(if on {
                    "◉"
                } else {
                    "○"
                }))
                .child(div().text_color(rgb(TEXT)).child(display_line(&o.label)))
                .when(recommended, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .bg(alpha(ACCENT, 0x22))
                            .text_size(px(FS_META))
                            .text_color(rgb(ACCENT))
                            .child("추천"),
                    )
                })
                .when(!below && !detail.is_empty(), |d| {
                    d.child(div().min_w_0().text_size(px(FS_META)).text_color(rgb(FAINT)).child(detail.clone()))
                });
            let (k, choice) = (key.clone(), Choice::Option(o.label.clone()));
            el = el.child(
                div()
                    .id(SharedString::from(format!("{id}-opt-{n}")))
                    .flex()
                    .flex_col()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_size(px(FS_BODY_SM))
                    .when(on, |d| d.bg(alpha(ACCENT, 0x18)))
                    .when(editable, |d| d.cursor_pointer().hover(|s| s.bg(rgb(RAISED))))
                    .child(label)
                    .when(below && !detail.is_empty(), |d| {
                        d.child(div().pl_4().text_size(px(FS_META)).text_color(rgb(FAINT)).child(detail))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(&k, choice.clone(), cx))),
            );
        }
        if let Some(input) = self.inbox.inputs.get(key) {
            el = el.child(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .when(!editable, |d| d.opacity(0.6))
                    .max_h(px(120.))
                    .overflow_hidden()
                    .child(input.input.clone()),
            );
        }
        if !delegate_too {
            return el.into_any_element();
        }
        let delegate = chosen == Choice::Delegate;
        let k = key.clone();
        el = el.child(
            div().flex().items_center().child(
                div()
                    .id(SharedString::from(format!("{id}-delegate")))
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(FS_BODY_SM))
                    .text_color(rgb(if delegate { ACCENT } else { MUTED }))
                    .when(editable, |d| d.cursor_pointer().hover(|s| s.text_color(rgb(TEXT))))
                    .child(if delegate { "◉" } else { "○" })
                    .child("알아서 해 주세요")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(&k, Choice::Delegate, cx))),
            ),
        );
        el.into_any_element()
    }

    /// `● docs · 쇼핑몰   파일 이름 → guide.md   [바꾸기]`; `[바꾸기]` opens the question's fields:
    /// another value is an answer to it while it is open (2.3).
    fn render_default_row(&self, i: usize, vq: &ViewQuestion, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let key = qkey(vq);
        let q = &vq.question;
        let default = q.ask.default.clone().unwrap_or_default();
        let changing = self.inbox.changing.contains(&key);
        let phase = self.inbox.phase(&key);
        let k = key.clone();
        let head = div()
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(px(FS_BODY_SM))
            .child(dot(BLUE, 6.5))
            .child(div().flex_none().text_color(rgb(TEXT)).child(format!("{} · {}", display_name(&q.name), vq.place)))
            .child(
                div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_color(rgb(MUTED)).child(format!(
                    "{} → {}",
                    display_line(&q.ask.question),
                    display_line(&default)
                )),
            )
            .child(small_button(("inbox-default-change", i), if changing { "접기" } else { "바꾸기" }).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !this.inbox.changing.remove(&k) {
                        this.inbox.changing.insert(k.clone());
                    }
                    cx.notify();
                }),
            ));
        let mut el = div().flex().flex_col().gap_1p5().px_1().child(head);
        if let Some(line) = phase.line() {
            el = el.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(line));
        }
        if changing && !matches!(phase, Phase::Sent { .. }) {
            let id = format!("d{i}");
            let boxed = question_box(
                SharedString::from(format!("{id}-more")),
                &q.ask,
                self.inbox.contexts.contains(&key),
                cx,
                key.clone(),
            );
            let draft = self.inbox.draft(&key, cx);
            let sending = matches!(phase, Phase::Sending);
            let can = draft.answer().is_some() && self.inbox_connected(&vq.machine) && phase.answerable();
            let send_key = vec![key.clone()];
            el = el.child(boxed).child(self.render_answer_fields(&id, &key, &q.ask, width, true, cx)).child(
                div().flex().items_center().child(div().flex_1()).child(send_button(
                    ("inbox-default-send", i),
                    cards::send_label(1, 1, sending),
                    can,
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.send_answers(send_key.clone(), cx)),
                )),
            );
        }
        el.into_any_element()
    }

    /// `● qa · 서버 작업   로그인이 필요해요  [열기][다시 시도] ×` (4.1, 4.2).
    fn render_error_row(&self, i: usize, e: &view::ViewError, cx: &mut Context<Self>) -> AnyElement {
        let what = match e.failure {
            Some(kind) if kind != crate::runtime::health::FailureKind::Other => kind.hint().to_string(),
            _ => e.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("오류로 멈췄어요").to_string(),
        };
        let (open, retry, drop) = (e.clone(), e.clone(), e.clone());
        div()
            .id(("inbox-error", i))
            .flex()
            .flex_col()
            .gap_1()
            .px_1()
            .py_0p5()
            .tooltip(tip(shorten(&e.text, 600)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(px(FS_BODY_SM))
                    .child(dot(RED, 6.5))
                    .child(div().flex_none().text_color(rgb(TEXT)).child(format!("{} · {}", e.name, e.place)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(rgb(MUTED))
                            .child(what),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl_3()
                    .child(small_button(("inbox-error-open", i), "열기").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.inbox_open_agent(&open.machine, open.graph.clone(), open.node, false, cx);
                        },
                    )))
                    .child(small_button(("inbox-error-retry", i), "다시 시도").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            let mid = machine_of(&retry.machine);
                            let Some(backend_key) =
                                this.machine(&mid).and_then(|m| m.backend.as_ref()).map(super::backend_key_of)
                            else {
                                return;
                            };
                            let target = NodeRef { backend_key, graph_id: retry.graph.clone(), node_id: retry.node };
                            this.open_or_retry_node_ref(target, true, cx);
                            cx.notify();
                        },
                    )))
                    .child(div().flex_1())
                    .child(link(("inbox-error-x", i), "지우기").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.inbox.dismissed.insert((
                                drop.machine.clone(),
                                drop.graph.clone(),
                                drop.node,
                                drop.seq,
                            ));
                            // Its toast and its news go too, as the old list's `×` did: a later
                            // question of that graph isn't said together with it.
                            this.dismiss_error_news(&machine_of(&drop.machine), &drop.graph, drop.node);
                            this.inbox_rebuild(cx);
                            cx.notify();
                        },
                    ))),
            )
            .into_any_element()
    }

    /// A reply: who, where, when, and two lines of its text without markdown; opened in place
    /// with the whole text in markdown and `이어서 요청하기` (4.5 "접힌 답장"). `기본값으로 정함`
    /// has `[바꾸기]`.
    fn render_reply_row(&self, i: usize, r: &ViewReply, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let key = reply_key(r);
        let reply = &r.reply;
        let expanded = self.inbox.expanded.contains(&key);
        let node = reply.node;
        let folded = reply.kind != ReplyKind::Default && !expanded;
        // The name, the place, the time: the place gives way first (its basis is 0), then the
        // name; the time and the arrow never do.
        let head = div()
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(px(FS_BODY_SM))
            .child(if r.read { div().flex_none().w(px(6.5)) } else { dot(ACCENT, 6.5) })
            .child(
                div()
                    .min_w_0()
                    .one_line()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child(display_name(&reply.name)),
            )
            .child(div().flex_1().min_w_0().one_line().text_color(rgb(MUTED)).child(r.place.clone()))
            .child(div().flex_none().text_size(px(FS_META)).text_color(rgb(FAINT)).child(age(reply.finished_ms)));
        let mut el = div()
            .id(("inbox-reply", i))
            .flex()
            .flex_col()
            .when(folded, |d| d.gap(px(2.)))
            .when(!folded, |d| d.gap_1())
            .when(r.read, |d| d.opacity(0.65));
        if reply.kind == ReplyKind::Default {
            let ask = reply.ask.clone().unwrap_or_default();
            let default = ask.default.clone().unwrap_or_default();
            let changing = self.inbox.changing.contains(&key);
            let k = key.clone();
            el = el.child(head).child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .pl_3()
                    .text_size(px(FS_BODY_SM))
                    .child(div().text_color(rgb(FAINT)).child("기본값으로 정함"))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_color(rgb(MUTED)).child(
                        format!("{} → {} (에이전트가 정함)", display_line(&ask.question), display_line(&default)),
                    ))
                    .child(small_button(("inbox-reply-change", i), if changing { "접기" } else { "바꾸기" }).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if !this.inbox.changing.remove(&k) {
                                this.inbox.changing.insert(k.clone());
                            }
                            cx.notify();
                        }),
                    )),
            );
            if changing {
                let id = format!("r{i}");
                let sending = self.inbox.sending_new.contains(&key);
                let can = self.inbox.draft(&key, cx).answer().is_some_and(|a| !a.delegate)
                    && self.inbox_backend(&key.machine).is_some()
                    && !sending;
                let send_key = key.clone();
                el = el.child(div().pl_3().child(self.render_answer_fields(&id, &key, &ask, width, false, cx))).child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl_3()
                        .child(div().flex_1())
                        .child(div().text_size(px(FS_META)).text_color(rgb(FAINT)).child("새 요청으로 보내요"))
                        .child(send_button(
                            ("inbox-reply-change-send", i),
                            if sending { "보내는 중…".to_string() } else { "보내기".to_string() },
                            can,
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.send_change(send_key.clone(), cx)),
                        )),
                );
            }
            return el.into_any_element();
        }
        let older = reply.preview.is_empty();
        let toggle_key = key.clone();
        let truncated = reply.truncated;
        let (machine, graph) = (r.machine.clone(), reply.graph.clone());
        el = el.child(
            div()
                .id(("inbox-reply-head", i))
                .cursor_pointer()
                .child(head.child(div().flex_none().text_color(rgb(FAINT)).child(if expanded { "▾" } else { "▸" })))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if older {
                        // An older backend tells only that it came: its chat has it.
                        this.inbox_mark_read(&toggle_key, node, cx);
                        this.inbox_open_agent(&machine, graph.clone(), node, false, cx);
                        return;
                    }
                    this.toggle_reply(&toggle_key, node, truncated, cx);
                })),
        );
        if !expanded {
            if !older {
                // Two lines at the real width, the second ending in `…` when there is more.
                let toggle_key = key.clone();
                el = el.child(
                    div()
                        .id(("inbox-reply-glance", i))
                        .cursor_pointer()
                        .pl_3()
                        .text_size(px(FS_BODY_SM))
                        .line_height(relative(1.45))
                        .text_color(rgb(MUTED))
                        .at_most_lines(2)
                        .child(r.glance.clone())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_reply(&toggle_key, node, truncated, cx);
                        })),
                );
            }
            return el.into_any_element();
        }
        let md_key = format!("inbox-reply-{}-{}-{}", key.machine, key.graph, key.id);
        let whole = match self.inbox.full.get(&key) {
            _ if !truncated => Some(reply.preview.clone()),
            Some(FullText::Text(t)) => Some(t.clone()),
            _ => None,
        };
        let body: AnyElement = match (whole, self.inbox.full.get(&key)) {
            (Some(text), _) => render_markdown(&md_key, &text, Place::Finished, None, &self.inbox.md, cx),
            (None, Some(FullText::Pruned)) => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(render_markdown(&md_key, &reply.preview, Place::Partial, None, &self.inbox.md, cx))
                .child(
                    div().text_size(px(FS_META)).text_color(rgb(FAINT)).child("정리된 답장이라 앞부분만 남아 있어요"),
                )
                .into_any_element(),
            (None, Some(FullText::Failed(why))) => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(render_markdown(&md_key, &reply.preview, Place::Partial, None, &self.inbox.md, cx))
                .child(div().text_size(px(FS_META)).text_color(rgb(RED)).child(format!("전문을 읽지 못했어요: {why}")))
                .into_any_element(),
            _ => div().text_size(px(FS_META)).text_color(rgb(FAINT)).child("불러오는 중…").into_any_element(),
        };
        let (machine, graph) = (r.machine.clone(), reply.graph.clone());
        el.child(div().pl_3().text_size(px(FS_BODY_SM)).child(body))
            .child(div().pl_3().flex().child(small_button(("inbox-reply-follow", i), "이어서 요청하기").on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.inbox_open_agent(&machine, graph.clone(), node, true, cx)
                }),
            )))
            .into_any_element()
    }

    /// Opens a reply in place, which reads it, or folds it again (4.5).
    fn toggle_reply(&mut self, key: &QuestionKey, node: u64, truncated: bool, cx: &mut Context<Self>) {
        if !self.inbox.expanded.remove(key) {
            self.inbox.expanded.insert(key.clone());
            self.inbox_mark_read(key, node, cx);
            if truncated && !self.inbox.full.contains_key(key) {
                self.fetch_full_reply(key.clone(), cx);
            }
        }
        cx.notify();
    }

    fn fetch_full_reply(&mut self, key: QuestionKey, cx: &mut Context<Self>) {
        let Some(backend) = self.inbox_backend(&key.machine) else {
            self.inbox.full.insert(key, FullText::Failed(DISCONNECTED.into()));
            return;
        };
        self.inbox.full.insert(key.clone(), FullText::Loading);
        let (graph, id) = (key.graph.clone(), key.id);
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { backend.request_text(&graph, id) }).await;
            this.update(cx, |this, cx| {
                let full = match got {
                    Ok(Some(t)) => FullText::Text(t.reply.unwrap_or(t.content)),
                    Ok(None) => FullText::Pruned,
                    Err(e) => FullText::Failed(super::api_message(&e)),
                };
                this.inbox.full.insert(key, full);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- the chat (4.6) ----

    /// The questions of the agent whose chat is open, as the inbox keys them.
    fn chat_question_keys(&self) -> Vec<QuestionKey> {
        let Some(sel) = self.selected else { return Vec::new() };
        let node = self.graph.recipient(sel).unwrap_or(sel);
        let machine = machine_key(&self.active_machine);
        let s = self.runtime.lock();
        s.requests
            .values()
            .filter(|r| r.open && r.is_user_question() && r.from == crate::runtime::Party::Node(node))
            .map(|r| QuestionKey::new(&machine, &self.active_graph_id, r.id))
            .collect()
    }

    /// A question in the chat log, as the same card (4.6, 4.7): open, it can be answered here;
    /// closed, `내 답: …` (or why it closed) stays under it.
    pub(super) fn render_chat_question(
        &self,
        rid: u64,
        ask: &Ask,
        open: bool,
        time: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = QuestionKey::new(&machine_key(&self.active_machine), &self.active_graph_id, rid);
        let phase = self.inbox.phase(&key);
        let id = format!("chat-q{rid}");
        let show_context = self.inbox.contexts.contains(&key);
        let mut el = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1p5()
            .pl_3()
            .border_l_2()
            .border_color(alpha(AMBER, 0xaa))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(px(FS_META))
                    .child(div().text_color(rgb(AMBER)).font_weight(FontWeight::MEDIUM).child(
                        if ask.default.is_some() {
                            "기본값으로 진행 중인 질문"
                        } else {
                            "사용자에게 질문"
                        },
                    ))
                    .child(div().text_color(rgb(FAINT)).child(format!("#{rid} · {time}"))),
            )
            .child(question_box(SharedString::from(format!("{id}-more")), ask, show_context, cx, key.clone()));
        if open && !matches!(phase, Phase::Sent { .. }) {
            let draft = self.inbox.draft(&key, cx);
            let connected = self.machine(&self.active_machine).is_some_and(|m| m.connected());
            let sending = matches!(phase, Phase::Sending);
            let can = draft.answer().is_some() && connected && phase.answerable();
            let keys = vec![key.clone()];
            el = el.child(self.render_answer_fields(&id, &key, ask, f32::MAX, true, cx)).child(
                div().flex().items_center().child(div().flex_1()).child(send_button(
                    SharedString::from(format!("{id}-send")),
                    cards::send_label(1, 1, sending),
                    can,
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.send_answers(keys.clone(), cx)),
                )),
            );
            if let Some(line) = phase.line() {
                el = el.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(RED)).child(line));
            }
        } else if let Some(line) = phase.line().filter(|_| matches!(phase, Phase::Sent { .. })) {
            el = el.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(GREEN)).child(line));
        } else {
            let answer = cards::outcome_answer(ask.outcome.as_ref());
            let line = match (answer, &ask.outcome) {
                (Some(a), _) => format!("내 답: {a}"),
                (None, Some(AskOutcome::Default)) => "기본값으로 정해졌어요".to_string(),
                (None, Some(AskOutcome::Withdrawn)) => "에이전트가 질문을 거뒀어요".to_string(),
                (None, _) => "질문이 닫혔어요".to_string(),
            };
            el = el.child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(line));
        }
        el.into_any_element()
    }

    /// The strip above the chat box (4.6): `질문에 답해요: …  [새 요청으로 보내기]` and back. It
    /// remembers which questions it showed: a message sent now answers those, and only those.
    pub(super) fn render_answer_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sel = self.selected?;
        let node = self.graph.recipient(sel).unwrap_or(sel);
        let key: StripKey = (self.active_machine.clone(), self.active_graph_id.clone(), node);
        // A sent message being rewritten goes as a new request, as its own line says.
        if self.rewrite.is_some() {
            *self.inbox.strip_shown.borrow_mut() = Some((key, Vec::new()));
            return None;
        }
        let shown: Vec<(u64, String)> = {
            let s = self.runtime.lock();
            s.chat_targets(node)
                .into_iter()
                .filter_map(|id| Some((id, s.requests.get(&id)?.ask.as_ref()?.question.clone())))
                .collect()
        };
        let mode = self.inbox.strips.get(&key).copied().unwrap_or_default();
        let strip = cards::strip_text(&shown, mode);
        let answering = matches!(
            cards::chat_intent(&shown.iter().map(|(id, _)| *id).collect::<Vec<_>>(), mode),
            MessageIntent::AnswerTo(_)
        );
        *self.inbox.strip_shown.borrow_mut() = Some((
            key.clone(),
            if answering && strip.is_some() { shown.iter().map(|(id, _)| *id).collect() } else { Vec::new() },
        ));
        let (text, button) = strip?;
        let color = if mode == StripMode::Closed {
            RED
        } else if answering {
            AMBER
        } else {
            MUTED
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(alpha(color, 0x14))
                .border_1()
                .border_color(alpha(color, 0x44))
                .text_size(px(FS_BODY_SM))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_color(rgb(TEXT)).child(text))
                .child(small_button("answer-strip-toggle", button).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let now = this.inbox.strips.get(&key).copied().unwrap_or_default();
                        let next = cards::strip_toggled(now);
                        if next == StripMode::Answer {
                            this.inbox.strips.remove(&key);
                        } else {
                            this.inbox.strips.insert(key.clone(), next);
                        }
                        this.inbox.closed_for.remove(&key);
                        // `새 요청으로 보낼까요?`: the text that wasn't sent goes, as a new request.
                        if now == StripMode::Closed {
                            this.inbox.strips.insert(key.clone(), StripMode::NewRequest);
                            this.send_chat(cx);
                        }
                        cx.notify();
                    },
                )))
                .into_any_element(),
        )
    }

    /// What the chat box sends to `node` now (4.6): what the strip showed at the last frame.
    pub(super) fn chat_intent_for(&self, node: u64) -> MessageIntent {
        let key: StripKey = (self.active_machine.clone(), self.active_graph_id.clone(), node);
        let mode = self.inbox.strips.get(&key).copied().unwrap_or_default();
        let shown = match self.inbox.strip_shown.borrow().as_ref() {
            Some((k, ids)) if *k == key => ids.clone(),
            _ => Vec::new(),
        };
        cards::chat_send_intent(self.rewrite.is_some(), &shown, mode)
    }

    /// After a chat message to `node` went (or not): a sent one ends the strip's choice; a 409 on
    /// an answer keeps the text and says the questions closed. Returns whether it was that.
    pub(super) fn chat_sent(
        &mut self,
        node: (MachineId, String, u64),
        intent: &MessageIntent,
        got: Result<(), bool>,
    ) -> bool {
        match got {
            Ok(()) => {
                self.inbox.strips.remove(&node);
                self.inbox.closed_for.remove(&node);
                false
            }
            Err(conflict) if cards::closed_on_conflict(intent, conflict) => {
                if let MessageIntent::AnswerTo(ids) = intent {
                    self.inbox.closed_for.insert(node.clone(), ids.clone());
                }
                self.inbox.strips.insert(node, StripMode::Closed);
                true
            }
            Err(_) => false,
        }
    }
}

/// One line of an agent's words: plain, no breaks.
fn display_line(text: &str) -> String {
    shorten(&plain_text(text).split_whitespace().collect::<Vec<_>>().join(" "), 80)
}

fn folded_line(phases: &[Phase]) -> String {
    if phases.iter().any(|p| matches!(p, Phase::Sent { paused: true, .. })) {
        return Phase::Sent { answer: String::new(), paused: true }.line().unwrap_or_default();
    }
    let answers: Vec<&str> = phases
        .iter()
        .filter_map(|p| match p {
            Phase::Sent { answer, .. } => Some(answer.as_str()),
            _ => None,
        })
        .collect();
    format!("✓ 답했어요: {}", answers.join(" · "))
}

/// What an answer that failed to go became: a 409 closed it, a 404 it is gone, else it can be
/// sent again.
fn phase_of_error(e: &anyhow::Error) -> Phase {
    match e.downcast_ref::<crate::remote::RemoteApiError>() {
        // Only the closed-question words close it; another 409 is an ordinary failure.
        Some(api) if api.status == 409 && cards::is_closed_message(&api.message) => {
            cards::phase_of_conflict(&api.message)
        }
        Some(api) if api.status == 404 => cards::phase_of_outcome(None),
        _ => Phase::Failed(super::api_message(e)),
    }
}

fn send_button(
    id: impl Into<gpui::ElementId>,
    label: String,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let el = div()
        .id(id.into())
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .text_size(px(FS_BODY_SM))
        .font_weight(FontWeight::SEMIBOLD)
        .tooltip(tip(SEND_TIP))
        .child(label);
    if enabled {
        el.bg(rgb(ACCENT)).text_color(rgb(BG)).cursor_pointer().hover(|s| s.bg(rgb(0xec9578))).on_click(on_click)
    } else {
        el.bg(rgb(RAISED)).text_color(rgb(FAINT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::RemoteApiError;

    #[test]
    fn a_machine_is_keyed_the_same_way_both_ways() {
        for id in [MachineId::Local, MachineId::Remote("lab".into())] {
            assert_eq!(machine_of(&machine_key(&id)), id);
        }
        assert_eq!(machine_key(&MachineId::Remote("lab".into())), "ssh:lab");
    }

    /// What a failed answer becomes (4.3): a 409 says why it closed, a 404 that it is gone, the
    /// rest can be sent again with the backend's own words.
    #[test]
    fn an_answer_that_did_not_go_says_why() {
        let conflict =
            anyhow::Error::new(RemoteApiError::refused(409, "질문이 이미 닫혔어요 (#3): 이미 답했어요 · 앞의 답: a"))
                .context("POST /api/g/g/question/3/answer");
        assert_eq!(phase_of_error(&conflict), Phase::Elsewhere("a".into()));
        let gone = anyhow::Error::new(RemoteApiError::refused(404, "없어요"));
        assert!(phase_of_error(&gone).is_over());
        let other = anyhow::Error::new(RemoteApiError::refused(409, "이 에이전트의 질문이 아니에요 (#3)"));
        assert_eq!(phase_of_error(&other), Phase::Failed("이 에이전트의 질문이 아니에요 (#3)".into()));
        assert!(phase_of_error(&other).answerable(), "another 409: the words stay");
        let down = anyhow::anyhow!("연결이 끊겼어요");
        assert_eq!(phase_of_error(&down), Phase::Failed("연결이 끊겼어요".into()));
        assert!(phase_of_error(&down).answerable(), "the words stay and it can be sent again");
    }

    #[test]
    fn a_card_answered_in_full_folds_to_one_line() {
        let sent = |answer: &str, paused| Phase::Sent { answer: answer.into(), paused };
        assert_eq!(folded_line(&[sent("a", false), sent("b", false)]), "✓ 답했어요: a · b");
        assert_eq!(
            folded_line(&[sent("a", false), sent("b", true)]),
            "✓ 답했어요. 그래프가 멈춰 있어서 이어서 진행하면 전해져요"
        );
    }

    /// The panel's width before the canvas was painted, and after (4.9).
    #[test]
    fn the_panel_fits_the_canvas() {
        assert_eq!(super::super::inbox_ui_width(0., 520., 1400.), (420., false), "guessed from the window");
        assert_eq!(super::super::inbox_ui_width(380., 520., 900.), (380., false));
        assert_eq!(super::super::inbox_ui_width(200., 380., 580.), (420., true));
    }

    #[test]
    fn one_line_of_an_agent_s_words_is_plain() {
        assert_eq!(display_line("**파일**\n이름\u{202e}"), "**파일** 이름");
    }

    /// Spec 4.5 "보이는 모양", 10: a folded reply's two lines, as gpui's text element lays out
    /// `text_ellipsis().line_clamp(2)` (`elements/text.rs`: `truncate_wrapped_line`, then
    /// `shape_text` clamped to two lines), with this PC's real fonts. The cut text ends in `…`
    /// and really wraps in two lines at that width: a third line would be dropped by the clamp
    /// and take the `…` with it. Linux only: there the text system can be had without a window.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_glance_fits_two_lines_and_its_second_ends_in_an_ellipsis() {
        use std::sync::Arc;

        use gpui::{TextRun, TextSystem, TruncateFrom, WindowTextSystem, font, hsla};

        let platform = gpui_platform::current_platform(true);
        let text_system = Arc::new(TextSystem::new(platform.text_system()));
        let window = WindowTextSystem::new(text_system.clone());
        let size = px(FS_BODY_SM);
        let long = view::reply_glance(
            "## 이름 바꾸기 시험\n\nWindows에서 `wovi.exe`를 켜 둔 채로 이름을 바꾸는 시험을 부탁했어요.\n\n\
             보내 주신 결과:\n**모두 통과**였어요.\n실행 중인 앱이 자기 이름을 바꿀 수 있었고, 새 복사본도 \
             *20초 안에* 켜졌어요.\n- 그래서 계획한 방식 그대로 업데이트를 넣을게요.\n- release_notes_draft.md",
            true,
        );
        for family in [super::super::theme::UI_FONT, "Noto Sans CJK KR", "DejaVu Sans"] {
            let font = font(family);
            let runs = |len: usize| {
                vec![TextRun {
                    len,
                    font: font.clone(),
                    color: hsla(0., 0., 0., 1.),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }]
            };
            let lines = |text: &SharedString, width| {
                let shaped = window.shape_text(text.clone(), size, &runs(text.len()), Some(width), None).unwrap();
                shaped.iter().map(|l| l.wrap_boundaries.len() + 1).sum::<usize>()
            };
            let text: SharedString = long.clone().into();
            // The inbox panel is 320–420px; the text has 44px less (paddings and `pl_3`).
            for w in (200..=420).step_by(4) {
                let width = px(w as f32);
                assert!(lines(&text, width) > 2, "{family} {w}: long enough to be cut");
                let mut wrapper = text_system.line_wrapper(font.clone(), size);
                let all = runs(text.len());
                let (cut, cut_runs) =
                    wrapper.truncate_wrapped_line(text.clone(), width, 2, "…", &all, TruncateFrom::End);
                assert!(cut.ends_with('…') && cut.len() < text.len(), "{family} {w}: {cut}");
                assert_eq!(cut_runs.iter().map(|r| r.len).sum::<usize>(), cut.len());
                assert_eq!(lines(&cut, width), 2, "{family} {w}: {cut}");
            }
            // One that fits is left alone: no `…` of gpui's.
            let short: SharedString = view::reply_glance("**짧은** 답장이에요.", false).into();
            let mut wrapper = text_system.line_wrapper(font.clone(), size);
            let (same, _) =
                wrapper.truncate_wrapped_line(short.clone(), px(276.), 2, "…", &runs(short.len()), TruncateFrom::End);
            assert_eq!(same, short, "{family}");
        }
    }
}
