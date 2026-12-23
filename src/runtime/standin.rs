//! Another CLI runs an agent while a long usage limit holds its own back
//! (`docs/quota-routing-spec.md` 5): which CLIs may, and what an agent's run on one keeps.
//!
//! Only permissions the stand-in CLI enforces as the agent's own does are allowed: no choice ever
//! gives an agent more than it had (5.2).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::health::{GuardState, Guards, LoginState, RuntimeHealth};
use super::types::{ClaudeCostBaseline, PeerList, ReqId, Usage};
use crate::model::{AgentNode, AgentStandin, Graph, Limits, Runtime};
use crate::quota::QuotaScope;

/// The CLI that would stand in and what it would run without; else why each candidate can't.
pub type Choice = Result<(Runtime, Vec<Lost>), Vec<(Runtime, Refusal)>>;

/// How ready a CLI is to run an agent, from the backend's CLI check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    Yes,
    /// The check has not finished yet (the backend just started).
    Checking,
    NotInstalled,
    LoginNeeded,
}

/// What the stand-in rules need from a CLI's check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readiness {
    pub ready: Ready,
    /// Codex's permission checks (`docs/security-gaps-spec.md` 3.4); `None` before they ran.
    pub guards: Option<Guards>,
}

impl Readiness {
    #[cfg(test)]
    pub const READY: Readiness = Readiness { ready: Ready::Yes, guards: None };

    pub fn of(h: &RuntimeHealth) -> Self {
        let ready = match h.status.as_str() {
            "available" if h.login == LoginState::Needed => Ready::LoginNeeded,
            "available" => Ready::Yes,
            "checking" => Ready::Checking,
            _ => Ready::NotInstalled,
        };
        Readiness { ready, guards: h.guards }
    }

    /// From the backend's last CLI check.
    pub(super) fn current(runtime: Runtime) -> Self {
        // Tests never read this machine's CLIs; one that needs a CLI ready says so
        // ([`ReadySource::fixed`]).
        if cfg!(test) {
            return Readiness { ready: Ready::Checking, guards: None };
        }
        let report = super::health::cached();
        let report = report.lock().unwrap_or_else(|e| e.into_inner());
        report
            .runtimes
            .iter()
            .find(|h| h.runtime == runtime)
            .map_or(Readiness { ready: Ready::Checking, guards: None }, Readiness::of)
    }
}

/// Where a graph's runtime reads [`Readiness`]: the backend's CLI check, or fixed values a test
/// gives (fake CLIs are never checked).
#[derive(Clone, Debug, Default)]
pub struct ReadySource(Option<HashMap<Runtime, Readiness>>);

impl ReadySource {
    /// Fixed values; a CLI left out is not installed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn fixed(values: impl IntoIterator<Item = (Runtime, Readiness)>) -> Self {
        Self(Some(values.into_iter().collect()))
    }

    pub fn get(&self, runtime: Runtime) -> Readiness {
        match &self.0 {
            None => Readiness::current(runtime),
            Some(map) => map.get(&runtime).copied().unwrap_or(Readiness { ready: Ready::NotInstalled, guards: None }),
        }
    }
}

/// Why a CLI can't stand in for an agent (5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotInstalled,
    LoginNeeded,
    /// Its check has not finished: asked again at the next chance.
    Checking,
    /// That CLI is held back too.
    Blocked,
    /// The agent's own setting leaves it out (`대신하지 않음`, or another CLI).
    OptedOut,
    /// It can't keep a permission the agent has off.
    Guards,
}

/// The fixed reasons of 5.4 (`… 대신할 수 없어요: {까닭}`); the other two name the CLI.
pub const NOT_INSTALLED: &str = "설치되지 않았어요";
pub const LOGIN_NEEDED: &str = "로그인이 필요해요";
/// The backend's CLI check has not finished (it just started): tried again at the next chance.
pub const CHECKING: &str = "실행 환경을 점검하고 있어요";
pub const OPTED_OUT: &str = "이 에이전트는 대신하지 않도록 설정돼 있어요";

impl Refusal {
    /// The reason after `{target}로 대신할 수 없어요: ` (5.4). The CLIs' names end in a vowel
    /// as read in Korean: 로 and 가.
    pub fn reason(self, target: Runtime) -> String {
        match self {
            Refusal::NotInstalled => NOT_INSTALLED.into(),
            Refusal::LoginNeeded => LOGIN_NEEDED.into(),
            Refusal::Checking => CHECKING.into(),
            Refusal::Blocked => format!("{}도 한도에 걸렸어요", target.label()),
            Refusal::OptedOut => OPTED_OUT.into(),
            Refusal::Guards => format!("이 에이전트의 꺼진 권한을 {}가 지키지 못해요", target.label()),
        }
    }

    /// `Claude로 대신할 수 없어요: …`
    pub fn line(self, target: Runtime) -> String {
        format!("{}로 대신할 수 없어요: {}", target.label(), self.reason(target))
    }
}

/// A permission the agent has on that the stand-in CLI can't give: it runs without it (5.2-4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    Shell,
    Web,
}

impl Lost {
    /// `Antigravity로 대신하는 동안 웹을 쓸 수 없어요`
    pub fn line(self, target: Runtime) -> String {
        let what = match self {
            Lost::Shell => "파일 수정과 명령 실행을",
            Lost::Web => "웹을",
        };
        format!("{}로 대신하는 동안 {what} 쓸 수 없어요", target.label())
    }
}

/// What `target` can give an agent when it is on: (edit and run, web). Every CLI gives both now;
/// a CLI that can't is listed here, and agents keep running on it without that (5.2-4).
fn gives(target: Runtime) -> (bool, bool) {
    match target {
        Runtime::ClaudeCli | Runtime::CodexCli | Runtime::Agy => (true, true),
    }
}

/// Whether `target` keeps each permission `node` has off (5.2-3): Claude and Antigravity always
/// (this backend has `docs/security-gaps-spec.md` 4); Codex only for those its checks found `Ok`.
fn keeps_off(node: &AgentNode, target: Runtime, guards: Option<Guards>) -> bool {
    if target != Runtime::CodexCli {
        return true;
    }
    let ok = |pick: fn(&Guards) -> GuardState| guards.as_ref().is_some_and(|g| pick(g) == GuardState::Ok);
    (node.allow_shell || ok(|g| g.store_read)) && (node.allow_web || (ok(|g| g.web_off) && ok(|g| g.apps_off)))
}

/// The permissions `node` has on that a CLI giving `(shell, web)` takes away.
fn lost_with(node: &AgentNode, (shell, web): (bool, bool)) -> Vec<Lost> {
    let mut lost = Vec::new();
    if node.allow_shell && !shell {
        lost.push(Lost::Shell);
    }
    if node.allow_web && !web {
        lost.push(Lost::Web);
    }
    lost
}

/// Whether `target` may run `node` while `node`'s own CLI is held back (5.2), and the permissions
/// it would run without. `blocked`: `target` is held back too, for the model `node` would use on it.
pub fn check(node: &AgentNode, target: Runtime, ready: Readiness, blocked: bool) -> Result<Vec<Lost>, Refusal> {
    match node.standin {
        AgentStandin::Never => return Err(Refusal::OptedOut),
        AgentStandin::Use(only) if only != target => return Err(Refusal::OptedOut),
        _ => {}
    }
    if target == node.runtime {
        return Err(Refusal::OptedOut);
    }
    match ready.ready {
        Ready::Yes => {}
        Ready::Checking => return Err(Refusal::Checking),
        Ready::NotInstalled => return Err(Refusal::NotInstalled),
        Ready::LoginNeeded => return Err(Refusal::LoginNeeded),
    }
    if blocked {
        return Err(Refusal::Blocked);
    }
    if !keeps_off(node, target, ready.guards) {
        return Err(Refusal::Guards);
    }
    Ok(lost_with(node, gives(target)))
}

/// The CLIs that may stand in for `node`, best first: only its own choice when it made one;
/// else the graph's for its CLI, then the others.
pub fn candidates(limits: &Limits, node: &AgentNode) -> Vec<Runtime> {
    match node.standin {
        AgentStandin::Never => Vec::new(),
        AgentStandin::Use(only) => (only != node.runtime).then_some(only).into_iter().collect(),
        AgentStandin::Graph => {
            let first = limits.standin_for(node.runtime);
            first
                .into_iter()
                .chain(Runtime::ALL.into_iter().filter(|r| *r != node.runtime && Some(*r) != first))
                .collect()
        }
    }
}

/// `node` as `target` runs it: the graph's model for `target`, and its effort when `target` takes
/// that effort (else the default). Name, instructions, folder and permissions stay.
pub fn standin_node(g: &Graph, node: &AgentNode, target: Runtime) -> AgentNode {
    let effort = g.effort_for(node);
    let takes = crate::capabilities::effort_options(target).contains(&effort.as_str());
    AgentNode {
        runtime: target,
        model: String::new(),
        effort: if takes { effort } else { String::new() },
        // A stand-in run is always in its CLI's sandbox: the switch is the user's for the agent's own.
        no_sandbox: false,
        ..node.clone()
    }
}

/// The first CLI in [`candidates`] that may stand in for `node`, with what it would run without.
/// `Err` holds every candidate's refusal, in order (empty: nothing may stand in).
pub fn choose(
    g: &Graph,
    node: &AgentNode,
    ready: impl Fn(Runtime) -> Readiness,
    blocked: impl Fn(&AgentNode) -> bool,
) -> Choice {
    let mut refused = Vec::new();
    for target in candidates(&g.limits, node) {
        let on = standin_node(g, node, target);
        match check(node, target, ready(target), blocked(&on)) {
            Ok(lost) => return Ok((target, lost)),
            Err(why) => refused.push((target, why)),
        }
    }
    if refused.is_empty()
        && let AgentStandin::Never | AgentStandin::Use(_) = node.standin
    {
        // `Use` of its own CLI: nothing else may.
        let target = g.limits.standin_for(node.runtime).unwrap_or(node.runtime);
        refused.push((target, Refusal::OptedOut));
    }
    Err(refused)
}

/// The block an agent's stand-in run lasts for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandinBlock {
    pub runtime: Runtime,
    pub scope: QuotaScope,
    /// When it resets (Unix ms), as known when the run began.
    pub reset_ms: i64,
    /// Which limit it is (5 hours, weekly), for the lines that name it.
    #[serde(default)]
    pub window: crate::quota::QuotaWindow,
    /// It was a block shared by the account's agents: it is over when the block goes, even
    /// before `reset_ms`. Else it is the agent's own wait, over at `reset_ms`.
    #[serde(default)]
    pub shared: bool,
    /// `reset_ms` is when the limit resets (a shared block's, or a known reset of its own), not
    /// a backoff's next try. `false` in an older save.
    #[serde(default)]
    pub known: bool,
}

impl StandinBlock {
    /// Whether `other` is this limit still: the same CLI, account or model family, and kind of
    /// limit (a reset time it learned later doesn't make it another).
    pub(super) fn same_limit(&self, other: &StandinBlock) -> bool {
        use crate::quota::QuotaWindow::Unknown;
        self.runtime == other.runtime
            && self.scope == other.scope
            && (self.window == other.window || self.window == Unknown || other.window == Unknown)
    }
}

/// An agent running on another CLI while its own is held back (5.3). Kept in the node's state
/// and saved per node; its original `session_id` stays as it was.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Standin {
    pub runtime: Runtime,
    /// The model it runs with ("" = that CLI's default).
    pub model: String,
    /// The stand-in CLI's own session; `None` before its first turn.
    #[serde(default)]
    pub session_id: Option<String>,
    pub since_ms: i64,
    pub block: StandinBlock,
    /// The requests it worked on, oldest first.
    #[serde(default)]
    pub requests: Vec<ReqId>,
    /// Its first turn was given the handover text (5.3); a failed turn gives it again.
    #[serde(default)]
    pub handed_over: bool,
    /// Claude's cost baseline for the stand-in session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_cost: Option<ClaudeCostBaseline>,
    /// The peers the stand-in session knows of; `None` before its first turn, whose system
    /// prompt has the list. The agent's own session keeps what it was told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers_seen: Option<PeerList>,
    /// What the stand-in session was told about drawings.
    #[serde(default, skip_serializing_if = "super::DrawingTold::is_empty")]
    pub drawing: super::DrawingTold,
}

/// What one CLI did for an agent: its turns and usage (5.3 `usage_by_runtime`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeUsage {
    pub turns: u32,
    #[serde(flatten)]
    pub usage: Usage,
}

/// The CLI named `name`; `None` for a name a later version added.
fn runtime_named(name: &str) -> Option<Runtime> {
    serde_json::from_value(serde_json::Value::from(name)).ok()
}

/// A saved stand-in state by node (`standin`, `standin_declined`), read so an entry this version
/// can't read is left out alone: one naming a CLI a later version added (its `runtime` or its
/// block's), or a kind or scope of limit one added (`window`, `scope`). That agent has no stand-in
/// state, and the rest of the graph's state still opens (quota-routing spec 5.1).
pub(crate) fn known_standins<'de, D, T>(d: D) -> Result<HashMap<u64, T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(HashMap::<u64, serde_json::Value>::deserialize(d)?
        .into_iter()
        .filter_map(|(id, v)| Some((id, T::deserialize(v).ok()?)))
        .collect())
}

/// `usage_by_runtime` read so a CLI name a later version added is left out, the rest kept (5.1).
pub(crate) fn known_usage_by_runtime<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<HashMap<u64, HashMap<Runtime, RuntimeUsage>>, D::Error> {
    let saved = HashMap::<u64, HashMap<String, RuntimeUsage>>::deserialize(d)?;
    Ok(saved.into_iter().map(|(id, by)| (id, known_runtimes(by))).collect())
}

/// The entries of `by` whose key names a CLI this version knows.
pub(crate) fn known_runtimes<T>(by: HashMap<String, T>) -> HashMap<Runtime, T> {
    by.into_iter().filter_map(|(name, v)| Some((runtime_named(&name)?, v))).collect()
}

impl super::State {
    /// Which CLI would stand in for agent `id` now (5.2): [`choose`] with this backend's CLI
    /// checks and blocks.
    pub(super) fn standin_choice(&self, id: u64) -> Choice {
        let Some(node) = self.graph.node(id) else { return Err(Vec::new()) };
        choose(
            &self.graph,
            node,
            |r| self.ready.get(r),
            |on| self.blocks.blocks.covering(on.runtime, self.family_of(on)).is_some(),
        )
    }
}

/// What the inbox item's `[Claude로 대신하기]` would do for agent `id` of `s` (5.3): the CLI that
/// would stand in, or the line why none may.
pub fn standin_offer(s: &super::State, id: u64) -> Result<Runtime, String> {
    let from = s.graph.node(id).map_or(Runtime::ClaudeCli, |n| n.runtime);
    s.standin_choice(id).map(|(to, _)| to).map_err(|refused| refusal_line(from, &refused))
}

/// The screen's line for why nothing may stand in: the first candidate's refusal.
pub fn refusal_line(from: Runtime, refused: &[(Runtime, Refusal)]) -> String {
    match refused.first() {
        Some((target, why)) => why.line(*target),
        None => Refusal::OptedOut.line(from),
    }
}

#[cfg(test)]
#[path = "standin_tests.rs"]
mod standin_tests;
