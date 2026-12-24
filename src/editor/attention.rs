//! Things that happened out of sight and want the user: an agent that stopped with an error, an
//! answer to the user's own request, or a usage limit that holds agents back for long
//! (quota-routing spec 2.4: one item per limit, not per agent), or a question to the user. Found by
//! comparing each backend's `/api/graphs` polls; shown as one toast per graph (per limit) and as an
//! OS notification while the window is in the background (questions and limits unless turned off,
//! errors and replies opt-in). The list of what is waiting is the inbox (`inbox_ui`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{AnyElement, ClickEvent, Context, SharedString, div, prelude::*, px, rgb};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::machines::MachineId;
use crate::model::Runtime;
use crate::quota::{QuotaScope, QuotaWindow};
use crate::runtime::health::FailureKind;

use super::GraphEditor;
use super::components::{card, dot, ghost, row_actions, section_label, tip, toggle_row};
use super::theme::{ACCENT, AMBER, BORDER, FAINT, FS_BODY_SM, FS_META, MUTED, RAISED, RED, TEXT, alpha};
use super::toast::{NodeRef, Severity, ToastAction, ToastSpec};

/// What to announce, `<store root>/notify.json` on this PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct NotifySettings {
    pub error: bool,
    pub answer: bool,
    /// A usage limit that holds agents back for long.
    pub limit: bool,
    /// An agent asks the user (docs/ask-user-spec.md 4.8); on unless the file says otherwise.
    pub question: bool,
    /// Errors and replies also through the OS while the window is in the background.
    pub os: bool,
    /// Questions and long usage limits through the OS while the window is in the background
    /// (4.8): on unless the file says otherwise; never the question's words.
    pub question_os: bool,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self { error: true, answer: false, limit: true, question: true, os: false, question_os: true }
    }
}

impl NotifySettings {
    fn path(root: &Path) -> PathBuf {
        root.join("notify.json")
    }

    pub fn load(root: &Path) -> Self {
        std::fs::read(Self::path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(self, root: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(root)?;
        Ok(std::fs::write(Self::path(root), serde_json::to_vec_pretty(&self)?)?)
    }

    fn wants(self, kind: Kind) -> bool {
        match kind {
            Kind::Error => self.error,
            Kind::Answer => self.answer,
            Kind::Limit => self.limit,
            Kind::Question => self.question,
        }
    }

    /// Whether `kind` also goes through the OS while the window is in the background.
    fn wants_os(self, kind: Kind) -> bool {
        match kind {
            Kind::Error | Kind::Answer => self.os,
            Kind::Limit | Kind::Question => self.question_os,
        }
    }

    /// How a new item of `kind` is told (4.8). The two question switches are independent: with
    /// `질문` off a question has no toast, yet `창이 뒤에 있을 때 질문과 한도 알리기` still tells
    /// the OS. Errors, replies and limits reach the OS only along with their toast.
    fn announce(self, kind: Kind) -> Announce {
        Announce { toast: self.wants(kind), os_alone: kind == Kind::Question && self.question_os }
    }
}

/// See [`NotifySettings::announce`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Announce {
    toast: bool,
    /// Without a toast, still the OS notice while the window is in the background.
    os_alone: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Error,
    Answer,
    /// A long usage limit: one entry per limit of a machine, whichever agents it holds back.
    Limit,
    /// An agent waits for the user to answer its question.
    Question,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Error => "오류",
            Self::Answer => "답장",
            Self::Limit => "한도",
            Self::Question => "질문",
        }
    }

    fn color(self) -> u32 {
        match self {
            Self::Error => RED,
            Self::Answer => ACCENT,
            Self::Limit | Self::Question => AMBER,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Entry {
    machine: MachineId,
    /// For a limit: the graph of the agent that hit it first.
    graph: String,
    node: u64,
    name: String,
    kind: Kind,
    failure: Option<FailureKind>,
    /// The raw error.
    details: String,
    /// For a limit: the limit as the last poll told it.
    block: Option<LimitBlock>,
}

impl Entry {
    fn limit(machine: &MachineId, block: &LimitBlock) -> Self {
        Self {
            machine: machine.clone(),
            graph: block.graph.clone(),
            node: block.first_agent().map_or(0, |h| h.node),
            // Cleaned like every name the screen says (ask-user spec 5.2).
            name: crate::inbox::display_name(&block.first_node),
            kind: Kind::Limit,
            failure: None,
            details: String::new(),
            block: Some(block.clone()),
        }
    }

    fn limit_key(&self) -> Option<BlockKey> {
        self.block.as_ref().filter(|_| self.kind == Kind::Limit).map(LimitBlock::key)
    }

    /// The same thing to look at: the same agent and kind, or the same limit.
    fn same(&self, other: &Entry) -> bool {
        self.machine == other.machine
            && self.kind == other.kind
            && match self.kind {
                Kind::Limit => self.limit_key() == other.limit_key(),
                _ => (&self.graph, self.node) == (&other.graph, other.node),
            }
    }

    /// The user chose to wait the limit out: shown dimmed, not counted.
    fn waited(&self) -> bool {
        self.block.as_ref().is_some_and(|b| b.waiting)
    }

    /// On the badge: not waited out, and something left to decide (quota-routing spec 5.1).
    fn counted(&self) -> bool {
        !self.waited() && self.block.as_ref().is_none_or(super::standin_ui::item_counted)
    }
}

/// Which limit: one per CLI and scope on a machine.
pub(super) type BlockKey = (Runtime, QuotaScope);

/// One agent a limit holds back, from `/api/graphs` `blocks[].held`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(super) struct HeldAgent {
    pub graph: String,
    pub graph_name: String,
    pub node: u64,
    pub name: String,
    /// The CLI `[Claude로 대신하기]` would run it on (quota-routing spec 5.5); `null` when none
    /// may, and missing from an older backend. Kept raw: a CLI this version doesn't know must
    /// not drop the whole limit.
    pub standin: Option<Value>,
    /// Why no CLI may stand in for it: `Claude로 대신할 수 없어요: 로그인이 필요해요`.
    pub standin_refusal: Option<String>,
}

impl HeldAgent {
    /// The CLI that would stand in for it, as far as this version knows that CLI.
    pub fn offer(&self) -> Option<Runtime> {
        self.standin.clone().and_then(|v| serde_json::from_value(v).ok())
    }
}

/// One agent another CLI runs now because of a limit, from `blocks[].standing` (quota-routing
/// spec 5.5), in any graph of the machine.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(super) struct StandingAgent {
    pub graph: String,
    pub graph_name: String,
    pub node: u64,
    pub name: String,
    /// The CLI that stands in. Kept raw: a CLI this version doesn't know skips only its line.
    pub runtime: Option<Value>,
    /// When it started standing in.
    pub since_ms: Option<i64>,
}

impl StandingAgent {
    /// The CLI that stands in, as far as this version knows that CLI.
    pub fn runtime(&self) -> Option<Runtime> {
        self.runtime.clone().and_then(|v| serde_json::from_value(v).ok())
    }
}

/// A usage limit that holds back a CLI (or one model family of it) in every graph of a machine,
/// from `/api/graphs` `blocks`. An older backend has none.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(super) struct LimitBlock {
    pub runtime: Runtime,
    #[serde(default)]
    pub scope: QuotaScope,
    /// Unix ms when the limit resets, before the wake-up buffer.
    pub reset_ms: i64,
    #[serde(default)]
    pub window: QuotaWindow,
    /// The agent that hit it first, and its graph.
    #[serde(default)]
    pub first_node: String,
    #[serde(default)]
    pub graph: String,
    /// The user chose `[기다리기]`.
    #[serde(default)]
    pub waiting: bool,
    #[serde(default)]
    pub held: Vec<HeldAgent>,
    /// Every agent it holds is in a graph set to `기다리기` (quota-routing spec 5.1, 5.5): no
    /// stand-in button, not on the badge. `None` from a backend without stand-in runs.
    #[serde(default)]
    pub waits_by_setting: Option<bool>,
    /// The agents another CLI runs now because of it, in every graph (5.5). `None` from a backend
    /// that doesn't send them: the item then tells those of the graph on screen.
    #[serde(default, deserialize_with = "standing_list")]
    pub standing: Option<Vec<StandingAgent>>,
}

/// `standing` as sent: an entry this version can't read is left out, not the whole limit; `null`
/// or anything but a list is taken as not sent.
fn standing_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<StandingAgent>>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(list) => Some(list.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect()),
        _ => None,
    })
}

impl LimitBlock {
    pub(super) fn key(&self) -> BlockKey {
        (self.runtime, self.scope)
    }

    /// Long ("오래 막힘"): held agents start more than an hour from `now_ms`.
    fn is_long(&self, now_ms: i64) -> bool {
        self.reset_ms.saturating_add(crate::runtime::WAKE_BUFFER_MS) - now_ms > crate::runtime::LONG_BLOCK_MS
    }

    /// "Codex 주간 한도", "Claude 주간 Opus 한도".
    pub fn name(&self) -> String {
        limit_name(self.runtime, self.scope, self.window)
    }

    /// The agent that hit it first, as `[열기]` opens it; another held one when that is gone.
    fn first_agent(&self) -> Option<&HeldAgent> {
        self.held.iter().find(|h| h.graph == self.graph && h.name == self.first_node).or(self.held.first())
    }

    fn covers(&self, runtime: Runtime, family: Option<QuotaScope>) -> bool {
        self.runtime == runtime && (self.scope == QuotaScope::Account || Some(self.scope) == family)
    }

    /// `POST` this to wait it out (`[기다리기]`).
    fn wait_path(&self) -> String {
        self.path("wait")
    }

    /// `POST` this to run every agent it holds on another CLI (`[Claude로 대신하기]`, 5.5).
    pub(super) fn standin_path(&self) -> String {
        self.path("standin")
    }

    fn path(&self, action: &str) -> String {
        let name =
            |v: serde_json::Result<Value>| v.ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        format!(
            "/api/blocks/{}/{}/{action}",
            name(serde_json::to_value(self.runtime)),
            name(serde_json::to_value(self.scope))
        )
    }

    /// The backend runs agents on another CLI through it (stage 2 of the quota-routing spec).
    pub(super) fn knows_standin(&self) -> bool {
        self.waits_by_setting.is_some()
    }
}

/// The blocks of a `/api/graphs` answer; none from an older backend.
pub(super) fn parse_blocks(graphs: &Value) -> Vec<LimitBlock> {
    let list = graphs["blocks"].as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter().filter_map(|b| serde_json::from_value(b.clone()).ok()).collect()
}

/// The limit that holds back agent `node` of `graph` (its CLI `runtime`, model `family`): the
/// one that lists it, or else one that covers it.
pub(super) fn block_for<'a>(
    blocks: &'a [LimitBlock],
    graph: &str,
    node: u64,
    runtime: Runtime,
    family: Option<QuotaScope>,
) -> Option<&'a LimitBlock> {
    blocks
        .iter()
        .find(|b| b.held.iter().any(|h| h.graph == graph && h.node == node))
        .or_else(|| blocks.iter().filter(|b| b.covers(runtime, family)).max_by_key(|b| b.reset_ms))
}

/// "Codex 주간 한도", "Codex 5시간 한도", "Claude 주간 Opus 한도", or "Codex 한도".
pub(super) fn limit_name(runtime: Runtime, scope: QuotaScope, window: QuotaWindow) -> String {
    let window = match window {
        QuotaWindow::FiveHour => Some("5시간"),
        QuotaWindow::Weekly => Some("주간"),
        QuotaWindow::Unknown => None,
    };
    let family = match scope {
        QuotaScope::Account => None,
        QuotaScope::Opus => Some("Opus"),
        QuotaScope::Sonnet => Some("Sonnet"),
    };
    [Some(runtime.label()), window, family, Some("한도")].into_iter().flatten().collect::<Vec<_>>().join(" ")
}

fn local_time(ms: i64, format: &str) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.with_timezone(&chrono::Local).format(format).to_string())
        .unwrap_or_default()
}

/// "12월 20일 02:24", this PC's time.
pub(super) fn month_day_time(ms: i64) -> String {
    local_time(ms, "%-m월 %-d일 %H:%M")
}

/// `dev-core · 개발팀`: an agent and its graph as the limit item names them. Agents and the user
/// give both names, so they are cleaned (ask-user spec 5.2).
pub(super) fn agent_place(name: &str, graph_name: &str) -> String {
    format!("{} · {}", crate::inbox::display_name(name), crate::inbox::display_name(graph_name))
}

/// The item's lines under its title: until when, and who waits.
fn limit_lines(b: &LimitBlock, now_ms: i64) -> (String, String) {
    let span = crate::quota::remaining_span(b.reset_ms / 1000, now_ms / 1000);
    let mut when = format!("{}까지 ({span})", month_day_time(b.reset_ms));
    if !b.held.is_empty() {
        when.push_str(&format!(" · 에이전트 {}개가 멈춤", b.held.len()));
    }
    // Those no CLI may stand in for have a line of their own, with why (`standin_ui::refused_lines`).
    let refused = super::standin_ui::shows_refusals(b);
    let who = b
        .held
        .iter()
        .filter(|h| !(refused && h.standin_refusal.is_some()))
        .map(|h| agent_place(&h.name, &h.graph_name))
        .collect::<Vec<_>>()
        .join(", ");
    (when, who)
}

/// "Codex 한도로 3개가 12월 20일까지 멈춰요".
fn limit_toast_text(b: &LimitBlock) -> String {
    let day = local_time(b.reset_ms, "%-m월 %-d일");
    match b.held.len() {
        0 => format!("{} 한도로 {day}까지 멈춰요", b.runtime.label()),
        n => format!("{} 한도로 {n}개가 {day}까지 멈춰요", b.runtime.label()),
    }
}

/// The card's line for an agent that waits for a usage limit until `at_ms`. A long wait names the
/// limit and when it ends; a short one counts down as before.
pub(super) fn quota_card_text(
    at_ms: i64,
    long: bool,
    known: bool,
    runtime: Runtime,
    block: Option<&LimitBlock>,
    now_ms: i64,
) -> String {
    match block {
        _ if !long => format!("⏳ {} 복구", crate::quota::format_retry_eta(at_ms / 1000, now_ms / 1000)),
        Some(b) => format!("⏳ {} · {}", b.name(), month_day_time(b.reset_ms)),
        None if known => format!("⏳ {} 한도 · {}", runtime.label(), month_day_time(at_ms)),
        None => format!("⏳ {} 한도 · 풀리는 시각 모름", runtime.label()),
    }
}

/// The activity band's dim line under `⏳ 한도 복구 대기`: which limit, and who else waits for it.
pub(super) fn limit_band_note(b: &LimitBlock, graph: &str, node: u64) -> String {
    let others = b.held.iter().filter(|h| !(h.graph == graph && h.node == node)).count();
    match others {
        0 => format!("{}예요.", b.name()),
        n => format!("{}예요. 다른 에이전트 {n}개도 같이 기다려요.", b.name()),
    }
}

/// An agent that is stopped with an error now, from `/api/graphs`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct ErrorNode {
    id: u64,
    name: String,
    /// Tells one failure of a node from the next.
    seq: u64,
    kind: Option<FailureKind>,
    text: String,
}

/// An agent that waits for the user to answer its question, from `/api/graphs` `question_nodes`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct QuestionNode {
    id: u64,
    name: String,
    request: u64,
}

/// The newest answer to a request of the user.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Answered {
    node: u64,
    name: String,
    ms: i64,
}

struct Seen {
    errors: HashMap<u64, u64>,
    answered_ms: i64,
    /// Open questions to the user: request id → the agent that asks.
    questions: HashMap<u64, u64>,
}

struct MachineSeen {
    /// The connection these were seen on: a new one starts from a new baseline.
    epoch: u64,
    graphs: HashMap<String, Seen>,
    /// The limits already announced or there at the first look.
    blocks: HashSet<BlockKey>,
}

#[derive(Default)]
pub(super) struct Attention {
    seen: HashMap<MachineId, MachineSeen>,
    /// Not looked at yet, oldest first.
    entries: Vec<Entry>,
}

impl Attention {
    /// Compares one machine's poll with the last one and returns what is new. The first look at a
    /// connection or a graph is only remembered, so connecting announces nothing. Agents that will
    /// retry on their own are not in `error_nodes`, so a retry is never reported as an error.
    /// A limit is news once it is long; a short one (a few minutes left) says nothing.
    fn observe(
        &mut self,
        machine: &MachineId,
        epoch: u64,
        status: &Map<String, Value>,
        blocks: &[LimitBlock],
        now_ms: i64,
    ) -> Vec<Entry> {
        let seen = self.seen.remove(machine).filter(|m| m.epoch == epoch);
        let first_look = seen.is_none();
        let (before, blocks_before) = seen.map(|m| (m.graphs, m.blocks)).unwrap_or_default();
        let mut now = MachineSeen { epoch, graphs: HashMap::new(), blocks: HashSet::new() };
        let mut new = Vec::new();
        for b in blocks {
            let known = blocks_before.contains(&b.key());
            if !known && b.is_long(now_ms) {
                if first_look {
                    // There already: no toast, no word, but its item, so it can be waited out or opened.
                    self.add(Entry::limit(machine, b));
                } else {
                    new.push(Entry::limit(machine, b));
                }
            }
            if known || b.is_long(now_ms) {
                now.blocks.insert(b.key());
            }
        }
        for (graph, v) in status {
            let errors: Vec<ErrorNode> = serde_json::from_value(v["error_nodes"].clone()).unwrap_or_default();
            let answered: Answered = serde_json::from_value(v["answered"].clone()).unwrap_or_default();
            let questions: Vec<QuestionNode> = serde_json::from_value(v["question_nodes"].clone()).unwrap_or_default();
            let entry = |node, name: &str, kind, failure, details: &str| Entry {
                machine: machine.clone(),
                graph: graph.clone(),
                node,
                // Agents give their own names: on one line, nothing hidden, cut (5.2). The toast
                // and the OS (a lock screen) say them.
                name: crate::inbox::display_name(name),
                kind,
                failure,
                details: details.to_string(),
                block: None,
            };
            let seen = before.get(graph);
            if let Some(seen) = seen {
                for e in errors.iter().filter(|e| seen.errors.get(&e.id) != Some(&e.seq)) {
                    new.push(entry(e.id, &e.name, Kind::Error, e.kind, &e.text));
                }
                if answered.ms > seen.answered_ms {
                    new.push(entry(answered.node, &answered.name, Kind::Answer, None, ""));
                }
                for q in questions.iter().filter(|q| !seen.questions.contains_key(&q.request)) {
                    new.push(entry(q.id, &q.name, Kind::Question, None, ""));
                }
            }
            let answered_ms = seen.map_or(0, |s| s.answered_ms).max(answered.ms);
            let errors = errors.into_iter().map(|e| (e.id, e.seq)).collect();
            let questions = questions.iter().map(|q| (q.request, q.id)).collect();
            now.graphs.insert(graph.clone(), Seen { errors, answered_ms, questions });
        }
        // What was fixed or deleted meanwhile needs no attention any more; a limit, once it is over.
        self.entries.retain(|e| {
            e.machine != *machine
                || match e.limit_key() {
                    Some(key) => blocks.iter().any(|b| b.key() == key),
                    None => now.graphs.get(&e.graph).is_some_and(|g| match e.kind {
                        Kind::Error => g.errors.contains_key(&e.node),
                        // Answered (or closed) meanwhile.
                        Kind::Question => g.questions.values().any(|node| *node == e.node),
                        _ => true,
                    }),
                }
        });
        self.take_blocks(machine, blocks);
        self.seen.insert(machine.clone(), now);
        new
    }

    /// A limit's item tells what the backend said last: its time, who waits, whether it is
    /// waited out.
    fn take_blocks(&mut self, machine: &MachineId, blocks: &[LimitBlock]) {
        for e in self.entries.iter_mut().filter(|e| e.machine == *machine) {
            let Some(b) = e.limit_key().and_then(|key| blocks.iter().find(|b| b.key() == key)) else { continue };
            let waiting = e.waited();
            *e = Entry {
                block: Some(LimitBlock { waiting: waiting || b.waiting, ..b.clone() }),
                ..Entry::limit(machine, b)
            };
        }
    }

    /// Whether `machine` still has an item for limit `key`.
    pub(super) fn has_limit(&self, machine: &MachineId, key: BlockKey) -> bool {
        self.entries.iter().any(|e| e.machine == *machine && e.limit_key() == Some(key))
    }

    /// Adds an entry, replacing an older one of the same agent and kind (or the same limit).
    fn add(&mut self, entry: Entry) {
        self.entries.retain(|e| !e.same(&entry));
        self.entries.push(entry);
    }

    /// What is counted: a limit the user waits out stays, dimmed, but is not counted.
    #[cfg(test)]
    fn counted(&self) -> usize {
        self.entries.iter().filter(|e| e.counted()).count()
    }

    /// The long limits counted on the inbox's badge (4.1): not those waited out, by the user or
    /// by the graphs' `기다리기` (quota-routing spec 5.1).
    fn counted_limits(&self) -> usize {
        self.entries.iter().filter(|e| e.kind == Kind::Limit && e.counted()).count()
    }

    /// The limit `key` of `machine` is waited out now.
    fn set_waiting(&mut self, machine: &MachineId, key: BlockKey) {
        for e in self.entries.iter_mut().filter(|e| e.machine == *machine && e.limit_key() == Some(key)) {
            if let Some(b) = e.block.as_mut() {
                b.waiting = true;
            }
        }
    }

    /// An agent's entries in a graph (a limit has a toast of its own).
    fn of_graph(&self, machine: &MachineId, graph: &str) -> Vec<&Entry> {
        self.entries.iter().filter(|e| e.machine == *machine && e.graph == graph && e.kind != Kind::Limit).collect()
    }

    /// The error news of agent `node` (what `지우기` in the inbox takes away).
    fn errors_of_agent(&self, machine: &MachineId, graph: &str, node: u64) -> Vec<Entry> {
        self.entries
            .iter()
            .filter(|e| e.kind == Kind::Error && e.machine == *machine && e.graph == graph && e.node == node)
            .cloned()
            .collect()
    }

    pub fn forget_machine(&mut self, machine: &MachineId) {
        self.seen.remove(machine);
        self.entries.retain(|e| e.machine != *machine);
    }
}

/// One line for everything waiting in a graph: what happened, and for a single failure what to do.
fn headline(graph: &str, entries: &[&Entry]) -> String {
    match entries {
        [e] if e.kind == Kind::Answer => format!("'{graph}' · {}: 답장이 왔어요.", e.name),
        [e] if e.kind == Kind::Question => {
            let name = crate::inbox::display_name(&e.name);
            format!("{name}{} 물어봐요 · {graph}", crate::runtime::subject_particle(&name))
        }
        _ if entries.iter().all(|e| e.kind == Kind::Question) => format!("{}명이 물어봐요 · {graph}", entries.len()),
        [e] => {
            let hint = e.failure.unwrap_or(FailureKind::Other).hint();
            format!("'{graph}' · {}: 오류로 멈췄어요. {hint}.", e.name)
        }
        _ => {
            let mut what: Vec<String> =
                entries.iter().rev().take(3).map(|e| format!("{} {}", e.name, e.kind.word())).collect();
            if entries.len() > 3 {
                what.push(format!("외 {}건", entries.len() - 3));
            }
            format!("'{graph}'에 확인할 일이 {}건 있어요: {}", entries.len(), what.join(", "))
        }
    }
}

fn toast_key(machine: &MachineId, graph: &str) -> String {
    format!("attention:{machine:?}:{graph}")
}

fn limit_toast_key(machine: &MachineId, (runtime, scope): BlockKey) -> String {
    format!("attention-limit:{machine:?}:{runtime:?}:{scope:?}")
}

/// A limit's one toast: `[보기]` opens the agent that hit it first.
fn limit_toast(e: &Entry, backend_key: &str) -> Option<ToastSpec> {
    let b = e.block.as_ref().filter(|_| e.kind == Kind::Limit)?;
    let mut spec = ToastSpec::new(Severity::Warn, limit_toast_text(b)).with_key(limit_toast_key(&e.machine, b.key()));
    if let Some(h) = b.first_agent() {
        let target = NodeRef { backend_key: backend_key.to_string(), graph_id: h.graph.clone(), node_id: h.node };
        spec = spec.with_action("보기", ToastAction::Open(target));
    }
    Some(spec)
}

/// The graph's one toast. `None` without entries.
fn toast_for(graph: &str, backend_key: &str, entries: &[&Entry]) -> Option<ToastSpec> {
    // A failure is the more urgent thing to open.
    // Then a question: its agent waits for the user.
    let first = [Kind::Error, Kind::Question]
        .iter()
        .find_map(|kind| entries.iter().rev().find(|e| e.kind == *kind))
        .or(entries.last())?;
    let failed = first.kind == Kind::Error;
    let target = NodeRef { backend_key: backend_key.to_string(), graph_id: first.graph.clone(), node_id: first.node };
    let asks = first.kind == Kind::Question;
    let severity = match (failed, asks) {
        (true, _) => Severity::Error,
        (false, true) => Severity::Warn,
        _ => Severity::Info,
    };
    let mut spec = ToastSpec::new(severity, headline(graph, entries))
        .with_key(toast_key(&first.machine, &first.graph))
        .with_action(
            if asks { "답하기" } else { "열기" },
            // `[답하기]` opens its card in the inbox (4.8).
            if asks { ToastAction::OpenQuestion(target.clone()) } else { ToastAction::Open(target.clone()) },
        );
    if let ([e], true) = (entries, failed) {
        spec = spec.with_action("다시 시도", ToastAction::Retry(target)).with_details(e.details.clone());
    }
    Some(spec)
}

/// Shows an OS notification without holding up the UI. Best effort: the OS may have them off.
fn notify_os(body: String) {
    notify_os_titled("Wovi".to_string(), body);
}

fn notify_os_titled(summary: String, body: String) {
    std::thread::spawn(move || {
        // The sender's name and icon there; the same id as in packaging/macos/Info.plist. Only the first call counts.
        #[cfg(target_os = "macos")]
        notify_rust::set_application("io.github.wooangha.ai-graph").ok();
        notify_rust::Notification::new().appname("Wovi").summary(&summary).body(&body).show().ok();
    });
}

/// What the OS says about a graph's news while the window is in the background (4.8): with errors
/// or replies and `os` on, the toast's words (their names and the graph's cleaned, 5.2); else for
/// questions and `question_os` on, only who asks and where. `None`: nothing.
fn os_notice(s: NotifySettings, headline: &str, graph: &str, news: &[(Kind, String)]) -> Option<(String, String)> {
    let asking: Vec<&str> = news.iter().filter(|(k, _)| *k == Kind::Question).map(|(_, n)| n.as_str()).collect();
    if news.iter().any(|(k, _)| *k != Kind::Question) && s.os {
        let line = crate::inbox::plain_text(headline).split_whitespace().collect::<Vec<_>>().join(" ");
        return Some(("Wovi".to_string(), line));
    }
    question_os_text(graph, &asking).filter(|_| s.question_os)
}

/// Whether the user looks at agent `node`'s activity now: the window in front, that machine and
/// graph on screen, the agent (or the group it leads) selected and its `활동` tab shown.
fn watching(window_active: bool, here: bool, selected: bool, activity_tab: bool) -> bool {
    window_active && here && selected && activity_tab
}

/// The OS notification of the questions new in a graph: who asks and the graph's name, never the
/// question (4.8). `None` without any.
fn question_os_text(graph: &str, asking: &[&str]) -> Option<(String, String)> {
    match asking {
        [] => None,
        [name] => Some(crate::inbox::cards::question_os_text(name, graph)),
        many => Some((format!("{}명이 물어봐요", many.len()), crate::inbox::display_name(graph))),
    }
}

impl GraphEditor {
    /// Takes in one machine's status poll and its usage limits.
    pub(super) fn watch_attention(
        &mut self,
        machine: &MachineId,
        epoch: u64,
        status: &Map<String, Value>,
        blocks: &[LimitBlock],
    ) {
        let active = *machine == self.active_machine;
        let before: HashSet<String> =
            self.attention.entries.iter().filter(|e| e.machine == *machine).map(|e| e.graph.clone()).collect();
        let limits_before: Vec<BlockKey> =
            self.attention.entries.iter().filter(|e| e.machine == *machine).filter_map(Entry::limit_key).collect();
        let backend_key = self.machine(machine).and_then(|m| m.backend.as_ref()).map(super::backend_key_of);
        let now_ms = chrono::Utc::now().timestamp_millis();
        // The graphs with news, and what each got.
        let mut changed: Vec<(String, Vec<(Kind, String)>)> = Vec::new();
        let new = self.attention.observe(machine, epoch, status, blocks, now_ms);
        // The items a first look adds without a word follow the settings too.
        if !self.notify_settings.wants(Kind::Limit) {
            self.attention.entries.retain(|e| e.machine != *machine || e.kind != Kind::Limit);
        }
        // Questions told by the OS alone: their toast is off (4.8).
        let mut os_alone: Vec<(String, Vec<(Kind, String)>)> = Vec::new();
        for e in new {
            if self.is_watching(&e) {
                continue;
            }
            let how = self.notify_settings.announce(e.kind);
            if !how.toast {
                if how.os_alone && !self.window_active {
                    match os_alone.iter_mut().find(|(g, _)| *g == e.graph) {
                        Some((_, news)) => news.push((e.kind, e.name.clone())),
                        None => os_alone.push((e.graph.clone(), vec![(e.kind, e.name.clone())])),
                    }
                }
                continue;
            }
            // What the inbox in front of the user shows is no news.
            let inbox_seen = self.inbox.open && self.window_active;
            if e.kind == Kind::Question && !crate::inbox::cards::question_toast_wanted(inbox_seen, false) {
                continue;
            }
            if e.kind == Kind::Limit {
                if let Some(spec) = backend_key.as_deref().and_then(|key| limit_toast(&e, key)) {
                    if self.notify_settings.wants_os(Kind::Limit) && !self.window_active {
                        notify_os(spec.message.clone());
                    }
                    self.notice_spec(spec);
                }
                self.attention.add(e);
                continue;
            }
            // The graph on screen already says how to log in (see `watch_auth_failures`).
            let said = active && e.graph == self.active_graph_id && e.failure == Some(FailureKind::Auth);
            if !said {
                match changed.iter_mut().find(|(g, _)| *g == e.graph) {
                    Some((_, kinds)) => kinds.push((e.kind, e.name.clone())),
                    None => changed.push((e.graph.clone(), vec![(e.kind, e.name.clone())])),
                }
            }
            self.attention.add(e);
        }
        for (graph, new_kinds) in changed {
            let name = self.attention_graph_name(machine, &graph);
            let Some(key) = self.machine(machine).and_then(|m| m.backend.as_ref()).map(super::backend_key_of) else {
                continue;
            };
            let Some(spec) = toast_for(&name, &key, &self.attention.of_graph(machine, &graph)) else { continue };
            if !self.window_active
                && let Some((summary, body)) = os_notice(self.notify_settings, &spec.message, &name, &new_kinds)
            {
                notify_os_titled(summary, body);
            }
            self.notice_spec(spec);
        }
        for (graph, news) in os_alone {
            let name = self.attention_graph_name(machine, &graph);
            if let Some((summary, body)) = os_notice(self.notify_settings, "", &name, &news) {
                notify_os_titled(summary, body);
            }
        }
        self.clear_handled_toasts(machine, before);
        // What the items' `[Claude로 대신하기]` said goes with the item.
        let attention = &self.attention;
        self.standin_ui.items.retain(|(m, key), _| m != machine || attention.has_limit(m, *key));
        // A limit that is over takes its toast along.
        for key in limits_before {
            if !self.attention.entries.iter().any(|e| e.machine == *machine && e.limit_key() == Some(key)) {
                self.toasts.clear_key(&limit_toast_key(machine, key));
            }
        }
    }

    fn attention_graph_name(&self, machine: &MachineId, graph: &str) -> String {
        let index = if *machine == self.active_machine {
            Some(&self.store_index)
        } else {
            self.machine(machine).map(|m| &m.index)
        };
        // An agent can name a graph too (`create_graph`): cleaned like an agent's name (5.2).
        crate::inbox::display_name(
            &index.and_then(|i| i.graph(graph)).map_or_else(|| graph.to_string(), |g| g.name.clone()),
        )
    }

    /// Whether the user has this agent's activity in front of them. A limit is about more than
    /// one agent, so it never is.
    fn is_watching(&self, e: &Entry) -> bool {
        let leads = |sel: u64| self.graph.group(sel).and_then(|g| g.leader()) == Some(e.node);
        e.kind != Kind::Limit
            && watching(
                self.window_active,
                e.machine == self.active_machine && e.graph == self.active_graph_id,
                self.selected.is_some_and(|sel| sel == e.node || leads(sel)),
                self.tab == super::Tab::Activity,
            )
    }

    /// An error the user dismissed in the inbox (`지우기`): its news and toast go too, as the
    /// old list's `×` did, so the graph's next toast doesn't say it again.
    pub(super) fn dismiss_error_news(&mut self, machine: &MachineId, graph: &str, node: u64) {
        let gone = self.attention.errors_of_agent(machine, graph, node);
        self.drop_entries(&gone);
    }

    /// Drops the entries of the agent that is open now. Returns whether there were any.
    pub(super) fn clear_watched_attention(&mut self) -> bool {
        let seen: Vec<Entry> = self.attention.entries.iter().filter(|e| self.is_watching(e)).cloned().collect();
        self.drop_entries(&seen);
        !seen.is_empty()
    }

    fn drop_entries(&mut self, gone: &[Entry]) {
        self.attention.entries.retain(|e| !gone.iter().any(|g| g.same(e)));
        for e in gone {
            match e.limit_key() {
                Some(key) => self.toasts.clear_key(&limit_toast_key(&e.machine, key)),
                None => self.clear_handled_toasts(&e.machine, HashSet::from([e.graph.clone()])),
            }
        }
    }

    /// `[기다리기]`: the machine's backend keeps the limit waited out, for every screen; until it
    /// is over it stays here dimmed, out of the count.
    fn wait_out_limit(&mut self, e: &Entry, cx: &mut Context<Self>) {
        let Some(block) = e.block.clone() else { return };
        let Some(backend) = self.machine(&e.machine).and_then(|m| m.backend.clone()) else {
            self.notice_warn("대상 백엔드가 연결되어 있지 않아요.");
            return;
        };
        let (machine, path) = (e.machine.clone(), block.wait_path());
        cx.spawn(async move |this, cx| {
            let body = serde_json::json!({});
            let got =
                cx.background_executor().spawn(async move { backend.client.call("POST", &path, Some(&body)) }).await;
            this.update(cx, |this, cx| {
                match got {
                    Ok(_) => {
                        this.attention.set_waiting(&machine, block.key());
                        this.toasts.clear_key(&limit_toast_key(&machine, block.key()));
                    }
                    // Over already.
                    Err(err)
                        if err.downcast_ref::<crate::remote::RemoteApiError>().is_some_and(|a| a.status == 404) =>
                    {
                        let gone = Entry::limit(&machine, &block);
                        this.drop_entries(&[gone]);
                    }
                    Err(err) => {
                        this.notice_error(format!("기다리기를 저장하지 못했어요: {}", crate::remote::plain_error(&err)))
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// `[Claude로 대신하기]`: the machine's backend runs every agent the limit holds that another
    /// CLI may on that CLI (quota-routing spec 5.3, 5.5). The item tells how many, and the rest.
    fn standin_limit(&mut self, e: &Entry, cx: &mut Context<Self>) {
        let Some(block) = e.block.clone() else { return };
        let item = (e.machine.clone(), block.key());
        if self.standin_ui.items.get(&item).is_some_and(|s| s.sending) {
            return;
        }
        let Some(backend) = self.machine(&e.machine).and_then(|m| m.backend.clone()) else {
            self.notice_warn("대상 백엔드가 연결되어 있지 않아요.");
            return;
        };
        self.standin_ui.items.insert(item.clone(), super::standin_ui::Sent { sending: true, ..Default::default() });
        let path = block.standin_path();
        cx.spawn(async move |this, cx| {
            let body = serde_json::json!({});
            let got =
                cx.background_executor().spawn(async move { backend.client.call("POST", &path, Some(&body)) }).await;
            this.update(cx, |this, cx| {
                let machine = item.0.clone();
                let sent = match got {
                    Ok(v) => {
                        // The limit as it is now: who still waits, and why.
                        let blocks = parse_blocks(&v);
                        if v.get("blocks").is_some() {
                            if let Some(m) = this.machine_mut(&machine) {
                                m.blocks = blocks.clone();
                            }
                            this.attention.take_blocks(&machine, &blocks);
                        }
                        super::standin_ui::Sent {
                            note: Some(super::standin_ui::item_result_text(&v)),
                            ..Default::default()
                        }
                    }
                    // Over already.
                    Err(err)
                        if err.downcast_ref::<crate::remote::RemoteApiError>().is_some_and(|a| a.status == 404) =>
                    {
                        this.standin_ui.items.remove(&item);
                        this.drop_entries(&[Entry::limit(&machine, &block)]);
                        this.notice("한도가 이미 풀렸어요.");
                        cx.notify();
                        return;
                    }
                    Err(err) => super::standin_ui::Sent {
                        error: Some(format!("대신 실행을 시작하지 못했어요: {}", crate::remote::plain_error(&err))),
                        ..Default::default()
                    },
                };
                this.standin_ui.items.insert(item, sent);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn open_attention_node(&mut self, machine: &MachineId, graph: String, node: u64, cx: &mut Context<Self>) {
        let backend = self.machine(machine).and_then(|m| m.backend.as_ref());
        let Some(backend_key) = backend.map(super::backend_key_of) else {
            self.notice_warn("대상 백엔드가 연결되어 있지 않아요.");
            return;
        };
        let target = NodeRef { backend_key, graph_id: graph, node_id: node };
        self.open_or_retry_node_ref(target, false, cx);
    }

    /// Takes away the toasts of `graphs` that have nothing left to look at.
    fn clear_handled_toasts(&mut self, machine: &MachineId, graphs: HashSet<String>) {
        for graph in graphs {
            if self.attention.of_graph(machine, &graph).is_empty() {
                self.toasts.clear_key(&toast_key(machine, &graph));
            }
        }
    }

    fn set_notify(&mut self, change: impl FnOnce(&mut NotifySettings), cx: &mut Context<Self>) {
        change(&mut self.notify_settings);
        let settings = self.notify_settings;
        let unwanted: Vec<Entry> = self.attention.entries.iter().filter(|e| !settings.wants(e.kind)).cloned().collect();
        self.drop_entries(&unwanted);
        if let Err(e) = settings.save(&self.store_root) {
            self.notice_error(format!("알림 설정을 저장하지 못했어요: {e:#}"));
        }
        cx.notify();
    }

    /// The settings tab's card: which events to announce.
    pub(super) fn render_notify_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let NotifySettings { error, answer, limit, question, os, question_os } = self.notify_settings;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("알림"))
            .child(
                card()
                    .gap_2()
                    .child(
                        toggle_row(
                            "notify-error",
                            "에이전트가 오류로 멈췄을 때",
                            "자동으로 다시 시도하는 중이면 알리지 않아요.".to_string(),
                            error,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.error = !error, cx);
                        })),
                    )
                    .child(
                        toggle_row(
                            "notify-answer",
                            "내 요청에 답장이 왔을 때",
                            "지금 열어 둔 에이전트는 빼고 알려요.".to_string(),
                            answer,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.answer = !answer, cx);
                        })),
                    )
                    .child(
                        toggle_row(
                            "notify-limit",
                            "사용 한도로 오래 멈췄을 때",
                            "한 시간 넘게 기다려야 할 때만, 한도마다 한 번 알려요.".to_string(),
                            limit,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.limit = !limit, cx);
                        })),
                    )
                    .child(
                        toggle_row(
                            "notify-question",
                            "질문",
                            "에이전트가 물어보면 알려요. 수신함이나 그 에이전트를 보고 있으면 빼요.".to_string(),
                            question,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.question = !question, cx);
                        })),
                    )
                    .child(
                        toggle_row(
                            "notify-question-os",
                            "창이 뒤에 있을 때 질문과 한도 알리기",
                            "OS 알림으로, 누가 묻는지와 그래프 이름만 보여요. 질문 글은 넣지 않아요.".to_string(),
                            question_os,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.question_os = !question_os, cx);
                        })),
                    )
                    .child(
                        toggle_row(
                            "notify-os",
                            "창이 뒤에 있으면 OS 알림도",
                            "위에서 켠 오류와 답장만, 다른 앱을 쓰고 있을 때 알려요.".to_string(),
                            os,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_notify(|s| s.os = !os, cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    /// The inbox's `한도` section (4.2): each long limit with `[기다리기]` and `[열기]`, newest first.
    pub(super) fn limit_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let limits: Vec<&Entry> = self.attention.entries.iter().rev().filter(|e| e.kind == Kind::Limit).collect();
        limits.into_iter().enumerate().map(|(i, e)| self.render_limit_row(i, e, now_ms, cx)).collect()
    }

    /// The long limits the badge counts: not those the user waits out.
    pub(super) fn long_blocks(&self) -> usize {
        self.attention.counted_limits()
    }

    /// The inbox opened: the questions' toasts have nothing more to say.
    pub(super) fn drop_question_news(&mut self) {
        let asked: Vec<Entry> = self.attention.entries.iter().filter(|e| e.kind == Kind::Question).cloned().collect();
        self.drop_entries(&asked);
    }

    /// A limit's item: what and where, until when and who waits, `[기다리기]` and `[열기]`.
    fn render_limit_row(&self, i: usize, e: &Entry, now_ms: i64, cx: &mut Context<Self>) -> AnyElement {
        let Some(b) = e.block.as_ref() else { return div().into_any_element() };
        let group = SharedString::from(format!("nav-attention-{i}"));
        let machine =
            self.machine(&e.machine).map_or_else(|| "?".to_string(), |m| crate::inbox::display_name(m.label()));
        let (when, who) = limit_lines(b, now_ms);
        let text = |s: String| div().overflow_hidden().whitespace_nowrap().child(s);
        let button = |id: &'static str, label: &'static str| {
            ghost((id, i))
                .flex_none()
                .px_1p5()
                .py_0p5()
                .text_size(px(FS_META))
                .border_1()
                .border_color(rgb(BORDER))
                .child(label)
        };
        let (wait, open, dismiss) = (e.clone(), b.first_agent().cloned(), e.clone());
        let machine_id = e.machine.clone();
        // `[Claude로 대신하기]` first (2.4), or why there is none.
        use super::standin_ui::{ItemOffer, NO_RUNTIME, by, item_offer, refused_lines, small_button};
        let sent = self.standin_ui.items.get(&(e.machine.clone(), b.key())).cloned().unwrap_or_default();
        let standin = match item_offer(b) {
            ItemOffer::Button(rt) => {
                let (busy, e) = (sent.sending, e.clone());
                Some(
                    small_button(("nav-limit-standin", i), format!("{} 대신하기", by(rt)), busy)
                        .when(!busy, |d| {
                            d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.standin_limit(&e, cx);
                            }))
                        })
                        .into_any_element(),
                )
            }
            ItemOffer::NoRuntime => Some(
                div()
                    .text_size(px(FS_META))
                    .line_height(gpui::relative(1.4))
                    .text_color(rgb(MUTED))
                    .child(NO_RUNTIME)
                    .into_any_element(),
            ),
            ItemOffer::Hidden => None,
        };
        let mut notes: Vec<(String, u32)> = refused_lines(b).into_iter().map(|l| (l, FAINT)).collect();
        notes.extend(self.standing_lines(&e.machine, b).into_iter().map(|l| (l, FAINT)));
        notes.extend(sent.note.map(|n| (n, MUTED)));
        notes.extend(sent.error.map(|n| (n, RED)));
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .pt_0p5()
            .children(standin)
            .when(!b.waiting, |d| {
                d.child(button("nav-limit-wait", "기다리기").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.wait_out_limit(&wait, cx);
                        cx.notify();
                    },
                )))
            })
            .when_some(open, |d, h| {
                d.child(button("nav-limit-open", "열기").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.open_attention_node(&machine_id, h.graph.clone(), h.node, cx);
                    cx.notify();
                })))
            });
        div()
            .group(group.clone())
            .flex()
            .items_start()
            .gap_1()
            .pl_2()
            .pr_1()
            .py_1()
            .rounded_md()
            .hover(|s| s.bg(alpha(RAISED, 0x80)))
            .when(b.waiting, |d| d.opacity(0.5))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(dot(Kind::Limit.color(), 6.5))
                            .child(
                                text(format!("⏳ {} · {machine}", b.name()))
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(FS_BODY_SM))
                                    .text_color(rgb(TEXT)),
                            )
                            .child(
                                text(Kind::Limit.word().to_string())
                                    .flex_none()
                                    .text_size(px(FS_META))
                                    .text_color(rgb(Kind::Limit.color())),
                            ),
                    )
                    .child(text(when).pl_3().text_size(px(FS_META)).text_color(rgb(MUTED)))
                    .when(!who.is_empty(), |d| d.child(text(who).pl_3().text_size(px(FS_META)).text_color(rgb(FAINT))))
                    .children(notes.into_iter().map(|(note, color)| {
                        div()
                            .pl_3()
                            .text_size(px(FS_META))
                            .line_height(gpui::relative(1.4))
                            .text_color(rgb(color))
                            .child(note)
                    }))
                    .child(actions.pl_3()),
            )
            .child(
                row_actions(group, false).child(
                    div()
                        .id(("nav-limit-x", i))
                        .flex_none()
                        .w(px(18.))
                        .text_size(px(FS_META))
                        .text_color(rgb(FAINT))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(TEXT)))
                        .child("×")
                        .tooltip(tip("목록에서 지우기"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.drop_entries(std::slice::from_ref(&dismiss));
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(errors: &[(u64, u64)], answered_ms: i64, retrying: u64) -> Map<String, Value> {
        let errors: Vec<Value> =
            errors.iter().map(|(id, seq)| json!({ "id": id, "name": format!("a{id}"), "seq": seq })).collect();
        let v = json!({ "g": {
            "errors": errors.len(), "retrying": retrying, "error_nodes": errors,
            "answered": { "node": 9, "name": "boss", "ms": answered_ms },
        }});
        v.as_object().unwrap().clone()
    }

    impl Attention {
        /// A poll without usage limits.
        fn look(&mut self, machine: &MachineId, epoch: u64, status: &Map<String, Value>) -> Vec<Entry> {
            self.observe(machine, epoch, status, &[], 0)
        }
    }

    fn kinds(entries: &[Entry]) -> Vec<(u64, Kind)> {
        entries.iter().map(|e| (e.node, e.kind)).collect()
    }

    #[test]
    fn only_what_happens_after_the_first_look_is_news() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        assert!(a.look(&pc, 1, &status(&[(1, 5)], 100, 0)).is_empty(), "already so when we connected");
        assert!(a.look(&pc, 1, &status(&[(1, 5)], 100, 0)).is_empty(), "nothing changed");
        assert_eq!(kinds(&a.look(&pc, 1, &status(&[(1, 5), (2, 3)], 100, 0))), [(2, Kind::Error)]);
        let again = a.look(&pc, 1, &status(&[(1, 8), (2, 3)], 200, 0));
        assert_eq!(kinds(&again), [(1, Kind::Error), (9, Kind::Answer)], "it failed once more");
        // A new connection (another backend process, a tunnel that came back) starts over.
        assert!(a.look(&pc, 2, &status(&[(1, 1), (3, 1)], 900, 0)).is_empty());
        // So does a graph that is seen for the first time, and another machine.
        let mut two = status(&[(1, 1), (3, 1)], 900, 0);
        two.insert("g2".into(), status(&[(7, 1)], 900, 0)["g"].clone());
        assert!(a.look(&pc, 2, &two).is_empty());
        assert!(a.look(&MachineId::Remote("x".into()), 2, &status(&[(1, 1)], 1, 0)).is_empty());
    }

    #[test]
    fn a_retry_is_not_an_error_but_giving_up_is() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        a.look(&pc, 1, &status(&[], 0, 0));
        assert!(a.look(&pc, 1, &status(&[], 0, 1)).is_empty());
        assert_eq!(kinds(&a.look(&pc, 1, &status(&[(1, 4)], 0, 0))), [(1, Kind::Error)]);
    }

    #[test]
    fn cleared_answers_or_an_older_backend_say_nothing() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        a.look(&pc, 1, &status(&[], 500, 0));
        assert!(a.look(&pc, 1, &status(&[], 0, 0)).is_empty(), "finished requests were cleared");
        assert!(a.look(&pc, 1, &status(&[], 400, 0)).is_empty(), "an older answer surfaced");
        let old = json!({ "g": { "errors": 1 } });
        assert!(a.look(&pc, 1, old.as_object().unwrap()).is_empty());
    }

    #[test]
    fn entries_go_away_once_the_agent_works_again_or_is_gone() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        a.look(&pc, 1, &status(&[], 0, 0));
        for e in a.look(&pc, 1, &status(&[(1, 4)], 50, 0)) {
            a.add(e.clone());
            a.add(e);
        }
        assert_eq!(kinds(&a.entries), [(1, Kind::Error), (9, Kind::Answer)], "one each");
        a.look(&pc, 1, &status(&[], 50, 0));
        assert_eq!(kinds(&a.entries), [(9, Kind::Answer)]);
        a.look(&pc, 1, &Map::new());
        assert!(a.entries.is_empty(), "the graph was deleted");
    }

    #[test]
    fn a_graph_gets_one_toast_that_opens_the_failed_agent() {
        let e = |node: u64, kind| Entry {
            machine: MachineId::Local,
            graph: "g".into(),
            node,
            name: format!("a{node}"),
            kind,
            failure: Some(FailureKind::Network),
            details: "raw".into(),
            block: None,
        };
        let (bad, good) = (e(1, Kind::Error), e(2, Kind::Answer));
        let target = NodeRef { backend_key: "local:1".into(), graph_id: "g".into(), node_id: 1 };
        let one = toast_for("팀", "local:1", &[&bad]).unwrap();
        assert_eq!(one.severity, Severity::Error);
        assert!(one.message.contains("'팀' · a1") && one.message.contains("네트워크"));
        assert_eq!(one.details.as_deref(), Some("raw"));
        let actions: Vec<_> = one.actions.iter().map(|(_, a)| a.clone()).collect();
        assert_eq!(actions, [ToastAction::Open(target.clone()), ToastAction::Retry(target.clone())]);
        let both = toast_for("팀", "local:1", &[&bad, &good]).unwrap();
        assert_eq!(both.key, one.key, "it updates the toast that is there");
        assert!(both.message.contains("2건") && both.message.contains("a1 오류"));
        assert_eq!(both.actions, [("열기".to_string(), ToastAction::Open(target))]);
        assert_eq!(toast_for("팀", "local:1", &[&good]).unwrap().severity, Severity::Info);
        assert!(toast_for("팀", "local:1", &[]).is_none());
    }

    #[test]
    fn a_question_is_news_once_and_its_toast_answers_it_until_it_is_answered() {
        let mut a = Attention::default();
        let m = MachineId::Local;
        let poll = |questions: &[(u64, u64)]| {
            let nodes: Vec<Value> =
                questions.iter().map(|(id, q)| json!({ "id": id, "name": format!("a{id}"), "request": q })).collect();
            json!({ "g": { "questions": nodes.len(), "question_nodes": nodes } }).as_object().unwrap().clone()
        };
        // A question there at the first look is no news.
        assert!(a.look(&m, 1, &poll(&[(1, 10)])).is_empty());
        let new = a.look(&m, 1, &poll(&[(1, 10), (2, 11)]));
        assert_eq!(kinds(&new), [(2, Kind::Question)]);
        new.into_iter().for_each(|e| a.add(e));
        // The same question again says nothing; once it is answered its entry goes.
        assert!(a.look(&m, 1, &poll(&[(1, 10), (2, 11)])).is_empty());
        assert_eq!(a.entries.len(), 1);
        assert!(a.look(&m, 1, &poll(&[(1, 10)])).is_empty());
        assert!(a.entries.is_empty());
        // The toast names who asks and opens that agent.
        let e = |node: u64, kind| Entry {
            machine: MachineId::Local,
            graph: "g".into(),
            node,
            name: format!("a{node}"),
            kind,
            failure: None,
            details: String::new(),
            block: None,
        };
        let (q2, q3) = (e(2, Kind::Question), e(3, Kind::Question));
        let one = toast_for("쇼핑몰", "local:1", &[&q2]).unwrap();
        assert_eq!(one.message, "a2가 물어봐요 · 쇼핑몰");
        assert_eq!(one.severity, Severity::Warn);
        let target = NodeRef { backend_key: "local:1".into(), graph_id: "g".into(), node_id: 2 };
        assert_eq!(one.actions, [("답하기".to_string(), ToastAction::OpenQuestion(target))], "opens its card");
        let two = toast_for("쇼핑몰", "local:1", &[&q2, &q3]).unwrap();
        assert_eq!(two.key, one.key, "one toast for the graph");
        assert_eq!(two.message, "2명이 물어봐요 · 쇼핑몰");
        // A failure comes first.
        let bad = Entry { failure: Some(FailureKind::Network), ..e(1, Kind::Error) };
        assert_eq!(toast_for("쇼핑몰", "local:1", &[&q2, &bad]).unwrap().severity, Severity::Error);
        assert!(NotifySettings::default().question, "on unless the file says otherwise");
        let old: NotifySettings = serde_json::from_str(r#"{"error":false,"os":true}"#).unwrap();
        assert!(old.question && old.os && !old.error);
        // The name is said with its particle, cleaned and cut.
        let mut kim = e(4, Kind::Question);
        kim.name = "리뷰어선생님".into();
        assert_eq!(toast_for("쇼핑몰", "local:1", &[&kim]).unwrap().message, "리뷰어선생님이 물어봐요 · 쇼핑몰");
    }

    /// Stage 2, item 5 (docs/ask-user-spec.md 8): the question switches are on when the file
    /// doesn't have them; a stored `os: false` stays; the OS words never carry the question.
    #[test]
    fn question_notifications_are_on_unless_turned_off_and_the_os_one_names_only_who_and_where() {
        let d = NotifySettings::default();
        assert!(d.question && d.question_os && !d.os);
        assert!(d.wants_os(Kind::Question) && d.wants_os(Kind::Limit));
        assert!(!d.wants_os(Kind::Error) && !d.wants_os(Kind::Answer), "errors and replies stay as they were");
        let stored: NotifySettings =
            serde_json::from_str(r#"{"error":true,"answer":false,"limit":true,"os":false}"#).unwrap();
        assert!(stored.question && stored.question_os && !stored.os, "new switches on, the stored os kept");
        let off: NotifySettings = serde_json::from_str(r#"{"question":false,"question_os":false}"#).unwrap();
        assert!(!off.question && !off.question_os && !off.wants_os(Kind::Limit));
        assert_eq!(question_os_text("쇼핑몰", &["dev-ui"]), Some(("dev-ui가 물어봐요".into(), "쇼핑몰".into())));
        assert_eq!(question_os_text("쇼핑몰", &["a", "b", "c"]), Some(("3명이 물어봐요".into(), "쇼핑몰".into())));
        assert_eq!(question_os_text("쇼핑몰", &[]), None);
    }

    /// Review: the `질문` toast switch and the OS one are independent (4.8).
    #[test]
    fn the_question_toast_switch_leaves_the_os_one_alone() {
        let d = NotifySettings::default();
        assert_eq!(d.announce(Kind::Question), Announce { toast: true, os_alone: true });
        let no_toast = NotifySettings { question: false, ..d };
        assert_eq!(no_toast.announce(Kind::Question), Announce { toast: false, os_alone: true }, "the OS still tells");
        let no_os = NotifySettings { question_os: false, ..d };
        assert_eq!(no_os.announce(Kind::Question), Announce { toast: true, os_alone: false });
        // The others reach the OS only along with their toast.
        let all = NotifySettings { error: false, os: true, ..d };
        assert_eq!(all.announce(Kind::Error), Announce { toast: false, os_alone: false });
        assert!(!all.announce(Kind::Limit).os_alone && !all.announce(Kind::Answer).os_alone);
        // Told alone: who asks and where, never more.
        let asked = [(Kind::Question, "dev-ui".to_string())];
        assert_eq!(os_notice(no_toast, "", "쇼핑몰", &asked), Some(("dev-ui가 물어봐요".into(), "쇼핑몰".into())));
        assert_eq!(os_notice(NotifySettings { question_os: false, ..no_toast }, "", "쇼핑몰", &asked), None);
    }

    /// Review item 8: graph and agent names are cleaned before a toast or the OS says them; an
    /// error and a question in one poll with `os` on say the cleaned headline.
    #[test]
    fn names_are_cleaned_before_the_os_says_them() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        let poll = |err: bool| {
            let errors: Vec<Value> = if err {
                vec![json!({ "id": 1, "name": "qa\u{202E}\n줄바꿈", "seq": 1, "text": "x" })]
            } else {
                Vec::new()
            };
            let asked = if err { vec![json!({ "id": 2, "name": "dev\u{200B}-ui", "request": 7 })] } else { Vec::new() };
            json!({ "g": { "error_nodes": errors, "question_nodes": asked } }).as_object().unwrap().clone()
        };
        a.look(&pc, 1, &poll(false));
        let new = a.look(&pc, 1, &poll(true));
        let names: Vec<&str> = new.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["qa 줄바꿈", "dev-ui"]);
        new.into_iter().for_each(|e| a.add(e));
        let graph = crate::inbox::display_name("쇼핑\u{202E}몰\n2호");
        assert_eq!(graph, "쇼핑몰 2호");
        let spec = toast_for(&graph, "local:1", &a.of_graph(&pc, "g")).unwrap();
        let news = vec![(Kind::Error, "qa 줄바꿈".to_string()), (Kind::Question, "dev-ui".to_string())];
        let on = NotifySettings { os: true, ..NotifySettings::default() };
        let (title, body) = os_notice(on, &spec.message, &graph, &news).unwrap();
        assert_eq!(title, "Wovi");
        assert!(body.contains("쇼핑몰 2호") && body.contains("qa 줄바꿈") && body.contains("dev-ui"), "{body}");
        assert!(!body.chars().any(|c| c == '\n' || c == '\u{202E}' || c == '\u{200B}'), "{body:?}");
        // `os` off: only the question, by who and where.
        let (title, body) = os_notice(NotifySettings::default(), &spec.message, &graph, &news).unwrap();
        assert_eq!((title.as_str(), body.as_str()), ("dev-ui가 물어봐요", "쇼핑몰 2호"));
    }

    /// Review item 5: an error dismissed in the inbox takes its news along; the graph's next
    /// toast is the question's alone.
    #[test]
    fn a_dismissed_error_is_not_said_again_with_a_question() {
        let mut a = Attention::default();
        let pc = MachineId::Local;
        let e = |node: u64, kind| Entry {
            machine: MachineId::Local,
            graph: "g".into(),
            node,
            name: format!("a{node}"),
            kind,
            failure: Some(FailureKind::Network),
            details: String::new(),
            block: None,
        };
        a.add(e(1, Kind::Error));
        a.add(e(1, Kind::Answer));
        let gone = a.errors_of_agent(&pc, "g", 1);
        assert_eq!(kinds(&gone), [(1, Kind::Error)]);
        assert!(a.errors_of_agent(&pc, "g", 2).is_empty() && a.errors_of_agent(&pc, "h", 1).is_empty());
        a.entries.retain(|x| !gone.iter().any(|g| g.same(x)));
        a.add(e(2, Kind::Question));
        let spec = toast_for("쇼핑몰", "local:1", &a.of_graph(&pc, "g")).unwrap();
        assert!(!spec.message.contains("오류"), "{}", spec.message);
    }

    /// Review: watching an agent is having its activity in front: not its settings, not with the
    /// window behind.
    #[test]
    fn only_the_activity_tab_in_front_is_watching() {
        assert!(watching(true, true, true, true));
        assert!(!watching(true, true, true, false), "its settings tab");
        assert!(!watching(false, true, true, true), "the window is behind");
        assert!(!watching(true, false, true, true), "another graph or machine");
        assert!(!watching(true, true, false, true), "another agent");
    }

    #[test]
    fn settings_default_to_errors_only_and_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("aig-notify-{}", std::process::id()));
        let d = NotifySettings::load(&dir);
        assert!(d.wants(Kind::Error) && !d.wants(Kind::Answer) && !d.os);
        assert!(d.wants(Kind::Limit), "a long usage limit is announced unless turned off");
        let set =
            NotifySettings { error: false, answer: true, limit: false, question: false, os: true, question_os: false };
        set.save(&dir).unwrap();
        assert_eq!(NotifySettings::load(&dir), set);
        // Saved before the limit switch existed: on.
        std::fs::write(dir.join("notify.json"), r#"{"error":true,"answer":false,"os":true}"#).unwrap();
        assert!(NotifySettings::load(&dir).limit);
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- usage limits (quota-routing spec 2.4) ----

    const MIN: i64 = 60_000;
    const DAY: i64 = 24 * 60 * MIN;

    fn local_ms(month: u32, day: u32, h: u32, m: u32) -> i64 {
        use chrono::TimeZone;
        chrono::Local.with_ymd_and_hms(2026, month, day, h, m, 0).unwrap().timestamp_millis()
    }

    fn block(runtime: Runtime, scope: QuotaScope, reset_ms: i64, held: &[(&str, u64, &str)]) -> LimitBlock {
        let held: Vec<HeldAgent> = held
            .iter()
            .map(|(graph, node, name)| HeldAgent {
                graph: graph.to_string(),
                graph_name: format!("{graph}팀"),
                node: *node,
                name: name.to_string(),
                ..HeldAgent::default()
            })
            .collect();
        LimitBlock {
            runtime,
            scope,
            reset_ms,
            window: QuotaWindow::Weekly,
            first_node: held.first().map(|h| h.name.clone()).unwrap_or_default(),
            graph: held.first().map(|h| h.graph.clone()).unwrap_or_default(),
            waiting: false,
            held,
            waits_by_setting: None,
            standing: None,
        }
    }

    fn limits(entries: &[Entry]) -> Vec<(Runtime, QuotaScope, usize)> {
        entries
            .iter()
            .filter_map(|e| Some((e.limit_key()?.0, e.limit_key()?.1, e.block.as_ref()?.held.len())))
            .collect()
    }

    #[test]
    fn a_long_limit_is_one_item_for_every_agent_it_holds_back() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        let now = local_ms(12, 17, 17, 0);
        let g = status(&[], 0, 0);
        let opus = block(Runtime::ClaudeCli, QuotaScope::Opus, now + DAY, &[("g", 5, "planner")]);
        // There when we connected: an item without a word (see the test below), not announced.
        assert!(a.observe(&pc, 1, &g, std::slice::from_ref(&opus), now).is_empty());
        a.entries.clear();
        let three = [("g", 1, "dev-core"), ("g", 2, "dev-ui"), ("h", 3, "moderator")];
        let codex = block(Runtime::CodexCli, QuotaScope::Account, now + 2 * DAY, &three);
        let new = a.observe(&pc, 1, &g, &[opus.clone(), codex.clone()], now);
        assert_eq!(limits(&new), [(Runtime::CodexCli, QuotaScope::Account, 3)], "one item, not one per agent");
        assert_eq!((new[0].graph.as_str(), new[0].node, new[0].name.as_str()), ("g", 1, "dev-core"));
        for e in new {
            a.add(e.clone());
            a.add(e);
        }
        assert_eq!(a.entries.len(), 1);

        // Later polls: nothing new, but the item tells who waits now.
        let four = block(
            Runtime::CodexCli,
            QuotaScope::Account,
            now + 2 * DAY,
            &[three[0], three[1], three[2], ("h", 4, "qa")],
        );
        assert!(a.observe(&pc, 1, &g, &[opus.clone(), four.clone()], now).is_empty());
        assert_eq!(limits(&a.entries), [(Runtime::CodexCli, QuotaScope::Account, 4)]);

        // A short limit says nothing and gets no item.
        let short = block(Runtime::ClaudeCli, QuotaScope::Account, now + 30 * MIN, &[("g", 7, "writer")]);
        assert!(a.observe(&pc, 1, &g, &[opus.clone(), four.clone(), short.clone()], now).is_empty());
        assert_eq!(a.entries.len(), 1);
        // Once it is recorded again with a long time, it is news.
        let long_again = LimitBlock { reset_ms: now + 5 * 60 * MIN, ..short };
        assert_eq!(limits(&a.observe(&pc, 1, &g, &[opus.clone(), four.clone(), long_again], now)).len(), 1);

        // Over: the item goes away.
        a.observe(&pc, 1, &g, std::slice::from_ref(&opus), now);
        assert!(a.entries.is_empty());
        // A new connection starts over, and an older backend has no limits at all.
        assert!(a.observe(&pc, 2, &g, &[opus, four], now).is_empty());
        let old = serde_json::json!({ "index": {}, "status": {} });
        assert!(parse_blocks(&old).is_empty());
    }

    /// A long limit that is there at the first look says nothing, but has its item, so that
    /// `[기다리기]` and `[열기]` are there for it.
    #[test]
    fn a_long_limit_there_at_the_first_look_gets_an_item_without_a_word() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        let now = local_ms(12, 17, 17, 0);
        let g = status(&[], 0, 0);
        let codex = block(Runtime::CodexCli, QuotaScope::Account, now + 2 * DAY, &[("g", 1, "dev-core")]);
        let short = block(Runtime::ClaudeCli, QuotaScope::Account, now + 30 * MIN, &[("g", 7, "writer")]);
        assert!(a.observe(&pc, 1, &g, &[codex.clone(), short.clone()], now).is_empty(), "not announced");
        assert_eq!(limits(&a.entries), [(Runtime::CodexCli, QuotaScope::Account, 1)], "a short one has none");
        assert_eq!((a.entries[0].graph.as_str(), a.entries[0].node), ("g", 1));
        assert!(a.observe(&pc, 1, &g, &[codex.clone(), short], now).is_empty());
        assert_eq!(a.entries.len(), 1, "once");
        a.set_waiting(&pc, (Runtime::CodexCli, QuotaScope::Account));
        assert_eq!(a.counted(), 0);
        a.observe(&pc, 1, &g, &[], now);
        assert!(a.entries.is_empty(), "over");
    }

    #[test]
    fn waiting_dims_a_limit_and_takes_it_out_of_the_count() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        let now = local_ms(12, 17, 17, 0);
        let g = status(&[], 0, 0);
        a.observe(&pc, 1, &g, &[], now);
        let codex = block(Runtime::CodexCli, QuotaScope::Account, now + 2 * DAY, &[("g", 1, "dev-core")]);
        for e in a.observe(&pc, 1, &status(&[(9, 1)], 0, 0), std::slice::from_ref(&codex), now) {
            a.add(e);
        }
        assert_eq!((a.entries.len(), a.counted()), (2, 2), "an error and a limit");
        assert_eq!(a.counted_limits(), 1, "the inbox's badge counts the limit (errors come from the inbox)");
        a.set_waiting(&pc, (Runtime::CodexCli, QuotaScope::Account));
        assert_eq!((a.entries.len(), a.counted()), (2, 1), "still there, dimmed, not counted");
        assert_eq!(a.counted_limits(), 0);
        // A poll sent before the answer still says it isn't waited: it stays waited.
        a.observe(&pc, 1, &status(&[(9, 1)], 0, 0), std::slice::from_ref(&codex), now);
        assert_eq!(a.counted(), 1);

        // Waited out on another screen: the backend tells.
        let mut b = Attention::default();
        b.observe(&pc, 1, &g, &[], now);
        let waited = LimitBlock { waiting: true, ..codex };
        for e in b.observe(&pc, 1, &g, std::slice::from_ref(&waited), now) {
            b.add(e);
        }
        assert_eq!((b.entries.len(), b.counted()), (1, 0));
    }

    /// Quota-routing spec 5.1 and 11장 2단계 자 1: a limit whose graphs all wait (`기다리기`) stays
    /// in the inbox but not on its badge, without the stand-in button.
    #[test]
    fn a_limit_its_graphs_wait_out_is_not_on_the_badge() {
        let (mut a, pc) = (Attention::default(), MachineId::Local);
        let now = local_ms(12, 17, 17, 0);
        let g = status(&[], 0, 0);
        a.observe(&pc, 1, &g, &[], now);
        let ask = LimitBlock {
            waits_by_setting: Some(false),
            ..block(Runtime::CodexCli, QuotaScope::Account, now + 2 * DAY, &[("g", 1, "dev-core")])
        };
        let wait = LimitBlock {
            waits_by_setting: Some(true),
            ..block(Runtime::ClaudeCli, QuotaScope::Account, now + 2 * DAY, &[("h", 2, "writer")])
        };
        for e in a.observe(&pc, 1, &g, &[ask.clone(), wait.clone()], now) {
            a.add(e);
        }
        assert_eq!((a.entries.len(), a.counted_limits()), (2, 1), "both listed, the asking one counted");
        let view = crate::inbox::view::InboxView::default();
        assert_eq!(view.badge(a.counted_limits()), crate::inbox::view::Badge::Count { n: 1, red: false });
        // Its graph changed to `묻기`: the next poll counts it.
        let asks_now = LimitBlock { waits_by_setting: Some(false), ..wait };
        a.observe(&pc, 1, &g, &[ask, asks_now], now);
        assert_eq!(a.counted_limits(), 2);
    }

    #[test]
    fn an_agent_no_cli_may_stand_in_for_is_named_with_why_not_in_the_list() {
        let now = local_ms(12, 17, 17, 0);
        let mut b = LimitBlock {
            waits_by_setting: Some(false),
            ..block(Runtime::CodexCli, QuotaScope::Account, now + DAY, &[("g", 1, "dev-core"), ("g", 2, "dev-ui")])
        };
        b.held[1].standin_refusal = Some("Claude로 대신할 수 없어요: 로그인이 필요해요".into());
        assert_eq!(limit_lines(&b, now).1, "dev-core · g팀");
        assert_eq!(
            super::super::standin_ui::refused_lines(&b),
            ["dev-ui · g팀 — Claude로 대신할 수 없어요: 로그인이 필요해요"]
        );
        let old = LimitBlock { waits_by_setting: None, ..b };
        assert_eq!(limit_lines(&old, now).1, "dev-core · g팀, dev-ui · g팀", "an older backend: as before");
    }

    /// Ask-user spec 5.2: every agent and graph name the limit item shows is cleaned: who waits,
    /// who can't be stood in for, who stands in; the item's own name too. Its toast names no one.
    #[test]
    fn the_limit_item_cleans_every_name_it_shows() {
        let now = local_ms(12, 17, 17, 0);
        let long = "가".repeat(50);
        let held = [("g", 1, "dev\u{202E}-core\n2"), ("g", 2, long.as_str())];
        let mut b = LimitBlock {
            waits_by_setting: Some(false),
            ..block(Runtime::CodexCli, QuotaScope::Account, now + DAY, &held)
        };
        b.held[0].graph_name = "개발\u{200B}팀\n\t둘".into();
        b.held[1].graph_name = "쇼핑\u{2066}몰".into();
        b.held[1].standin_refusal = Some("Claude로 대신할 수 없어요: 로그인이 필요해요".into());
        let cut = format!("{}…", "가".repeat(39));
        assert_eq!(limit_lines(&b, now).1, "dev-core 2 · 개발팀 둘");
        assert_eq!(
            super::super::standin_ui::refused_lines(&b),
            [format!("{cut} · 쇼핑몰 — Claude로 대신할 수 없어요: 로그인이 필요해요")]
        );
        let old = LimitBlock { waits_by_setting: None, ..b.clone() };
        assert_eq!(limit_lines(&old, now).1, format!("dev-core 2 · 개발팀 둘, {cut} · 쇼핑몰"));
        assert_eq!(
            super::super::standin_ui::standing_line("qa\u{202E}\n", "회\u{200B}의", Runtime::ClaudeCli),
            "qa · 회의 ↪ Claude로 대신"
        );
        let e = Entry::limit(&MachineId::Local, &b);
        assert_eq!((e.name.as_str(), e.node), ("dev-core 2", 1), "the first agent is still found by its raw name");
        let spec = limit_toast(&e, "local:1").unwrap();
        assert_eq!(spec.message, "Codex 한도로 2개가 12월 18일까지 멈춰요");
    }

    #[test]
    fn a_limit_gets_one_toast_that_shows_the_agent_that_hit_it_first() {
        let reset = local_ms(12, 20, 2, 24);
        let three = [("other", 4, "dev-ui"), ("g", 1, "dev-core"), ("h", 3, "moderator")];
        let b = LimitBlock {
            first_node: "dev-core".into(),
            graph: "g".into(),
            ..block(Runtime::CodexCli, QuotaScope::Account, reset, &three)
        };
        let e = Entry::limit(&MachineId::Local, &b);
        assert_eq!((e.graph.as_str(), e.node), ("g", 1));
        let spec = limit_toast(&e, "local:1").unwrap();
        assert_eq!(spec.message, "Codex 한도로 3개가 12월 20일까지 멈춰요");
        assert_eq!(spec.severity, Severity::Warn);
        let target = NodeRef { backend_key: "local:1".into(), graph_id: "g".into(), node_id: 1 };
        assert_eq!(spec.actions, [("보기".to_string(), ToastAction::Open(target))]);
        assert_ne!(spec.key, Some(toast_key(&MachineId::Local, "g")), "not the graph's toast");
        let alone = LimitBlock { held: Vec::new(), ..b };
        assert_eq!(limit_toast_text(&alone), "Codex 한도로 12월 20일까지 멈춰요");
        assert!(limit_toast(&Entry::limit(&MachineId::Local, &alone), "local:1").unwrap().actions.is_empty());
    }

    #[test]
    fn a_limit_item_names_the_limit_until_when_and_who_waits() {
        let now = local_ms(12, 17, 17, 0);
        let reset = local_ms(12, 20, 2, 24);
        let b = block(Runtime::CodexCli, QuotaScope::Account, reset, &[("g", 1, "dev-core"), ("g", 2, "dev-ui")]);
        assert_eq!(b.name(), "Codex 주간 한도");
        let (when, who) = limit_lines(&b, now);
        assert_eq!(when, "12월 20일 02:24까지 (2일 9시간) · 에이전트 2개가 멈춤");
        assert_eq!(who, "dev-core · g팀, dev-ui · g팀");
        assert_eq!(limit_name(Runtime::CodexCli, QuotaScope::Account, QuotaWindow::FiveHour), "Codex 5시간 한도");
        assert_eq!(limit_name(Runtime::ClaudeCli, QuotaScope::Opus, QuotaWindow::Weekly), "Claude 주간 Opus 한도");
        assert_eq!(limit_name(Runtime::ClaudeCli, QuotaScope::Sonnet, QuotaWindow::Unknown), "Claude Sonnet 한도");
        assert_eq!(limit_name(Runtime::CodexCli, QuotaScope::Account, QuotaWindow::Unknown), "Codex 한도");
        assert_eq!(b.wait_path(), "/api/blocks/CodexCli/account/wait");
        let opus = LimitBlock { scope: QuotaScope::Opus, runtime: Runtime::ClaudeCli, ..b };
        assert_eq!(opus.wait_path(), "/api/blocks/ClaudeCli/opus/wait");
    }

    #[test]
    fn blocks_are_read_from_a_new_backend_with_who_they_hold() {
        let graphs = serde_json::json!({ "index": {}, "status": {}, "blocks": [
            { "runtime": "CodexCli", "scope": "account", "reset_ms": 5, "window": "5h", "first_node": "dev-core",
              "graph": "g", "observed_ms": 1, "waiting": true,
              "held": [{ "graph": "g", "graph_name": "개발팀", "node": 3, "name": "dev-core" }] },
            { "runtime": "ClaudeCli", "scope": "opus", "reset_ms": 9, "window": "weekly", "first_node": "p",
              "graph": "g", "observed_ms": 1, "waiting": false },
        ]});
        let blocks = parse_blocks(&graphs);
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            (blocks[0].window, blocks[0].waiting, blocks[0].held[0].graph_name.as_str()),
            (QuotaWindow::FiveHour, true, "개발팀")
        );
        assert!(blocks[1].held.is_empty(), "a backend without `held`");
        // The agent's own block first, else the one of its CLI and model family.
        assert_eq!(block_for(&blocks, "g", 3, Runtime::CodexCli, None).map(|b| b.reset_ms), Some(5));
        assert_eq!(block_for(&blocks, "x", 8, Runtime::ClaudeCli, Some(QuotaScope::Opus)).map(|b| b.reset_ms), Some(9));
        assert!(block_for(&blocks, "x", 8, Runtime::ClaudeCli, Some(QuotaScope::Sonnet)).is_none());
        assert!(block_for(&blocks, "x", 8, Runtime::Agy, None).is_none());
    }

    #[test]
    fn the_card_and_the_activity_band_name_a_long_limit() {
        let now = local_ms(12, 17, 17, 0);
        let reset = local_ms(12, 20, 2, 24);
        let b = block(
            Runtime::CodexCli,
            QuotaScope::Account,
            reset,
            &[("g", 1, "dev-core"), ("g", 2, "dev-ui"), ("h", 3, "qa")],
        );
        let at = reset + crate::runtime::WAKE_BUFFER_MS;
        assert_eq!(
            quota_card_text(at, true, true, Runtime::CodexCli, Some(&b), now),
            "⏳ Codex 주간 한도 · 12월 20일 02:24"
        );
        assert_eq!(quota_card_text(at, true, true, Runtime::Agy, None, now), "⏳ Antigravity 한도 · 12월 20일 02:24");
        assert_eq!(quota_card_text(at, true, false, Runtime::CodexCli, None, now), "⏳ Codex 한도 · 풀리는 시각 모름");
        let soon = now + 20 * MIN;
        let short = quota_card_text(soon, false, true, Runtime::CodexCli, Some(&b), now);
        assert!(short.starts_with("⏳ ") && short.ends_with("(20분 후) 복구"), "{short}");

        assert_eq!(limit_band_note(&b, "g", 1), "Codex 주간 한도예요. 다른 에이전트 2개도 같이 기다려요.");
        let alone = block(Runtime::CodexCli, QuotaScope::Account, reset, &[("g", 1, "dev-core")]);
        assert_eq!(limit_band_note(&alone, "g", 1), "Codex 주간 한도예요.");
    }
}
