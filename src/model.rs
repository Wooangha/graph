//! Graph data model: agent nodes, directed edges (DAG), save/load.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

mod catalog;
#[cfg(test)]
mod unlimited_tests;
pub use catalog::model_catalog;
use catalog::{ModelCache, queue_initial, queue_refresh};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelList {
    pub models: Vec<(String, String)>,
    pub pending: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub codex: ModelList,
    pub agy: ModelList,
}

pub const NODE_W: f32 = 232.0;
pub const NODE_H: f32 = 64.0;
/// Height of one group member row (members are drawn as compact rows inside the group frame).
pub const MEMBER_H: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Runtime {
    ClaudeCli,
    CodexCli,
    /// Google Antigravity CLI (`agy`), driven over ACP.
    Agy,
}

impl Runtime {
    pub const ALL: [Runtime; 3] = [Runtime::ClaudeCli, Runtime::CodexCli, Runtime::Agy];

    pub fn label(self) -> &'static str {
        match self {
            Runtime::ClaudeCli => "Claude",
            Runtime::CodexCli => "Codex",
            Runtime::Agy => "Antigravity",
        }
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn color(self) -> u32 {
        match self {
            Runtime::ClaudeCli => 0xd9825b,
            Runtime::CodexCli => 0x4fd1a5,
            Runtime::Agy => 0x7ea6f0,
        }
    }

    /// Model used when a node leaves the model field empty.
    pub fn default_model(self) -> &'static str {
        match self {
            Runtime::ClaudeCli | Runtime::Agy => "",
            Runtime::CodexCli => "gpt-6.1-sol",
        }
    }

    /// Selectable models as (value, label). The empty value means the CLI default.
    /// Codex and Antigravity ask their CLIs on the first call and cache the result.
    pub fn model_options(self) -> Vec<(String, String)> {
        match self {
            Runtime::ClaudeCli => {
                [("", "기본값"), ("fable", "Fable"), ("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku")]
                    .into_iter()
                    .map(|(v, l)| (v.to_string(), l.to_string()))
                    .collect()
            }
            Runtime::CodexCli => codex_model_options(&cached_codex_models()),
            Runtime::Agy => cached_agy_models(),
        }
    }

    /// `model_options` for code that must not wait, like rendering: `None` until the Codex or
    /// Antigravity list has been fetched. Claude's list is always ready.
    pub fn model_options_ready(self) -> Option<Vec<(String, String)>> {
        match self {
            Runtime::ClaudeCli => Some(self.model_options()),
            Runtime::CodexCli => CODEX_MODELS.get().as_deref().map(codex_model_options),
            Runtime::Agy => AGY_MODELS.get(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CodexModel {
    slug: String,
    label: String,
    description: Option<String>,
}

static CODEX_MODELS: ModelCache<Vec<CodexModel>> = ModelCache::new();
static CODEX_FETCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn parse_codex_models(input: &str) -> Option<Vec<CodexModel>> {
    let value: serde_json::Value = serde_json::from_str(input).ok()?;
    let models: Vec<_> = value["models"]
        .as_array()?
        .iter()
        .filter(|model| model["visibility"].as_str() != Some("hide"))
        .filter_map(|model| {
            let slug = model["slug"].as_str().filter(|slug| !slug.trim().is_empty())?;
            Some(CodexModel {
                slug: slug.to_string(),
                label: model["display_name"].as_str().unwrap_or(slug).to_string(),
                description: model["description"].as_str().map(String::from),
            })
        })
        .collect();
    (!models.is_empty()).then_some(models)
}

fn select_codex_models(cli: Option<&str>, cache: impl FnOnce() -> Option<String>) -> Vec<CodexModel> {
    cli.and_then(parse_codex_models).or_else(|| cache().as_deref().and_then(parse_codex_models)).unwrap_or_else(|| {
        ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6.1-sol", "gpt-6-luna"]
            .map(|slug| CodexModel { slug: slug.to_string(), label: slug.to_string(), description: None })
            .into()
    })
}

fn read_codex_cache() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| std::path::PathBuf::from(h).join(".codex").join("models_cache.json"))
        .and_then(|p| std::fs::read_to_string(p).ok())
}

fn codex_model_options(models: &[CodexModel]) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), format!("기본값 ({})", Runtime::CodexCli.default_model()))];
    out.extend(models.iter().map(|model| (model.slug.clone(), model.label.clone())));
    out
}

fn codex_models_output() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let _lock = crate::runtime::health::wait_for_cli(Runtime::CodexCli);
    crate::runtime::health::executable(Runtime::CodexCli).and_then(|path| {
        let mut cmd = std::process::Command::new(path);
        cmd.args(["debug", "models"]);
        // The JSON includes full model metadata and is much larger than a health probe.
        crate::runtime::health::stdout_within(cmd, std::time::Duration::from_secs(30), 8 * 1024 * 1024)
    })
}

fn codex_models() -> Vec<CodexModel> {
    let output = codex_models_output();
    select_codex_models(output.as_deref(), read_codex_cache)
}

fn select_refreshed_codex_models(cli: Option<&str>, current: Vec<CodexModel>) -> Vec<CodexModel> {
    cli.and_then(parse_codex_models).unwrap_or(current)
}

fn cached_codex_models() -> Vec<CodexModel> {
    let cached = || CODEX_MODELS.get();
    if let Some(models) = cached() {
        return models;
    }
    let _first = CODEX_FETCH.lock().unwrap_or_else(|e| e.into_inner());
    cached().unwrap_or_else(|| {
        let _pending = CODEX_MODELS.begin();
        let models = codex_models();
        CODEX_MODELS.set(models.clone());
        models
    })
}

/// Asks for the list again if it was asked before: Codex was installed, updated or signed in to.
/// Blocks; until it is done the old list and descriptions stay available.
pub fn refresh_codex_models() {
    let _pending = CODEX_MODELS.begin();
    let _fetch = CODEX_FETCH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(current) = CODEX_MODELS.get() else { return };
    let output = codex_models_output();
    let models = select_refreshed_codex_models(output.as_deref(), current);
    CODEX_MODELS.set(models);
}

/// Starts the first lookup without waiting for a CLI install, update or model query.
pub fn warm_codex_models() {
    queue_initial(&CODEX_MODELS, || {
        cached_codex_models();
    });
}

/// Marks a refresh synchronously before a health report publishes a changed version or login.
pub(crate) fn refresh_models_in_background(runtime: Runtime) {
    match runtime {
        Runtime::CodexCli => queue_refresh(&CODEX_MODELS, refresh_codex_models),
        Runtime::Agy => queue_refresh(&AGY_MODELS, refresh_agy_models),
        Runtime::ClaudeCli => {}
    }
}

/// Descriptions share the selectable model catalog, but callers may hold a graph lock or render.
pub(crate) fn codex_description(slug: &str) -> Option<String> {
    if slug.is_empty() {
        return None;
    }
    if let Some(models) = CODEX_MODELS.get() {
        return models.iter().find(|model| model.slug == slug).and_then(|model| model.description.clone());
    }
    warm_codex_models();
    static FALLBACK: std::sync::OnceLock<Vec<CodexModel>> = std::sync::OnceLock::new();
    FALLBACK
        .get_or_init(|| select_codex_models(None, read_codex_cache))
        .iter()
        .find(|model| model.slug == slug)
        .and_then(|model| model.description.clone())
}

impl Runtime {
    /// Parses a runtime name as agents write it: "claude", "codex", "agy"/"antigravity"/"gemini".
    pub fn parse(s: &str) -> Option<Runtime> {
        match s.trim().to_lowercase().as_str() {
            "claude" | "claude_cli" | "claudecli" => Some(Runtime::ClaudeCli),
            "codex" | "codex_cli" | "codexcli" => Some(Runtime::CodexCli),
            "agy" | "antigravity" | "gemini" => Some(Runtime::Agy),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentNode {
    pub id: u64,
    pub name: String,
    /// What this agent does; shown to agents that can send to it.
    pub description: String,
    pub system_prompt: String,
    pub runtime: Runtime,
    /// Empty = the CLI's default (Codex: `Runtime::default_model`).
    pub model: String,
    /// Reasoning effort (low, medium, high, xhigh, max). Empty = the model's default.
    pub effort: String,
    /// Working folder override. Empty = the project workspace.
    pub workdir: String,
    /// Let the agent edit files and run shell commands in its workspace (on by default).
    pub allow_shell: bool,
    /// Let the agent search and fetch the web (on by default).
    pub allow_web: bool,
    /// Let the agent create child agents with `spawn_node` (SPEC §5).
    pub allow_spawn: bool,
    /// Let the agent read and change this graph with `get_graph` and `edit_graph`
    /// (`docs/graph-edit-mcp-spec.md` 2). Off by default and for every agent an agent makes;
    /// always written, so an older editor that leaves it out doesn't turn it off.
    pub allow_edit_graph: bool,
    /// Run a Codex agent with commands on outside Codex's sandbox (`sandbox_mode="danger-full-access"`):
    /// the GPU, the network and files outside its folder, with the user's own rights
    /// (`docs/security-gaps-spec.md` 8). Off by default; only the user turns it on: `edit_graph`
    /// can't, a child never has it, a pasted agent doesn't keep it, a stand-in run never uses it.
    /// Always written, so an older editor that leaves it out doesn't turn it off; a value this
    /// version can't read is off.
    #[serde(deserialize_with = "lenient")]
    pub no_sandbox: bool,
    /// Retired: kept with its log, receives nothing.
    pub archived: bool,
    /// The agent that created this one, if it was created dynamically.
    pub spawned_by: Option<u64>,
    /// 0 for nodes the user made; parent's depth + 1 for spawned ones.
    pub spawn_depth: u32,
    /// The group this agent belongs to, if any.
    pub group: Option<u64>,
    pub max_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns_before: Option<u32>,
    /// Minutes without output before a running turn is stopped; [`UNLIMITED`] = never.
    pub timeout_min: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_min_before: Option<u32>,
    /// Longest one turn may run in total, even while it keeps producing output (minutes).
    /// 0 = no limit (backends before this rule read 0 as three times `timeout_min`).
    pub max_turn_wall_min: u32,
    /// Wait for every reply to a request's questions and read them in one turn, instead of
    /// starting a turn for each. An error reply still starts one right away. Off by default.
    pub wait_all_replies: bool,
    pub x: f32,
    pub y: f32,
    /// CLI session to resume; kept across app restarts.
    pub session_id: Option<String>,
    /// Which CLI may run this agent while its own is held back by a usage limit
    /// (`docs/quota-routing-spec.md` 5.1). Only the user changes it: `edit_graph` can't.
    #[serde(deserialize_with = "lenient")]
    pub standin: AgentStandin,
}

impl AgentNode {
    /// Its turns run outside Codex's sandbox: [`Self::no_sandbox`] on a Codex agent that may run
    /// commands. A read-only agent keeps its read-only sandbox.
    pub fn runs_without_sandbox(&self) -> bool {
        self.runtime == Runtime::CodexCli && self.allow_shell && self.no_sandbox
    }

    /// The user picks another CLI on the agent settings: its own model goes, and so does
    /// [`Self::no_sandbox`], which no other CLI shows. Left on, it would wait unseen and run
    /// unsandboxed the moment the agent is Codex again (security-gaps spec 8.3).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn switch_runtime(&mut self, runtime: Runtime) {
        if self.runtime != runtime {
            self.runtime = runtime;
            self.model.clear();
            self.no_sandbox = false;
        }
    }
}

/// An agent's own choice of the CLI that stands in for its CLI (quota-routing spec 5.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentStandin {
    /// Never: it waits (it relies on something only its CLI has).
    Never,
    /// Only this CLI.
    Use(Runtime),
    /// The graph's setting ([`Limits::standin_for`]), then the other CLIs. A later choice this
    /// version doesn't know reads as this.
    #[default]
    #[serde(other)]
    Graph,
}

/// What a graph does when a usage limit holds its agents back for long (quota-routing spec 5.1).
/// A short one is always waited out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LongBlock {
    /// Another CLI stands in right away.
    StandIn,
    /// Waits: no stand-in button, and out of the badge.
    Wait,
    /// The inbox item offers to stand in; nothing starts without the user. A later mode reads as
    /// this.
    #[default]
    #[serde(other)]
    Ask,
}

impl Default for AgentNode {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            description: String::new(),
            system_prompt: String::new(),
            runtime: Runtime::ClaudeCli,
            model: String::new(),
            effort: String::new(),
            workdir: String::new(),
            allow_shell: true,
            allow_web: true,
            allow_spawn: false,
            allow_edit_graph: false,
            no_sandbox: false,
            archived: false,
            spawned_by: None,
            spawn_depth: 0,
            group: None,
            max_turns: UNLIMITED,
            max_turns_before: None,
            timeout_min: UNLIMITED,
            timeout_min_before: None,
            max_turn_wall_min: 0,
            wait_all_replies: false,
            x: 0.0,
            y: 0.0,
            session_id: None,
            standin: AgentStandin::Graph,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Edge {
    pub from: u64,
    pub to: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupKind {
    /// Fixed size: only the user changes the member list.
    Array,
    /// Variable size: members may add members with `add_member`, up to `max_members`.
    Vector,
}

impl GroupKind {
    pub fn label(self) -> &'static str {
        match self {
            GroupKind::Array => "array",
            GroupKind::Vector => "vector",
        }
    }
}

/// A group of agents. Outside the group it acts as one node whose leader (`members[0]`)
/// receives every incoming request and is the only one that sends out. Inside, members talk
/// freely: any member can send to any other, and `post_group` reaches all of them.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub id: u64,
    pub kind: GroupKind,
    pub name: String,
    pub description: String,
    /// Agent ids; the first is the leader.
    pub members: Vec<u64>,
    /// Vector groups: the most members `add_member` may reach.
    pub max_members: u32,
    /// Turns all members together may take per user task.
    pub max_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns_before: Option<u32>,
}

impl Default for Group {
    fn default() -> Self {
        Self {
            id: 0,
            kind: GroupKind::Array,
            name: String::new(),
            description: String::new(),
            members: Vec::new(),
            max_members: 6,
            max_turns: UNLIMITED,
            max_turns_before: None,
        }
    }
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl Group {
    pub fn turns_unlimited(&self) -> bool {
        is_unlimited(self.max_turns)
    }

    pub fn set_turns_unlimited(&mut self, on: bool) {
        let restore = self.turns_restore_value();
        toggle_unlimited(&mut self.max_turns, &mut self.max_turns_before, on, restore);
    }

    pub fn turns_restore_value(&self) -> u32 {
        restore_limit(self.max_turns_before, 1, 1_000, GROUP_TURNS_FALLBACK)
    }

    pub fn leader(&self) -> Option<u64> {
        self.members.first().copied()
    }
}

/// Stored sentinel for any cap whose finite value has been disabled. Every cap starts here.
pub const UNLIMITED: u32 = u32::MAX;

/// The numbers a cap goes back to when "no limit" is turned off and it remembers no earlier
/// number. They were the defaults before every cap started unlimited.
pub const AGENT_TURNS_FALLBACK: u32 = 30;
pub const GROUP_TURNS_FALLBACK: u32 = 60;
pub const TIMEOUT_MIN_FALLBACK: u32 = 30;

pub fn is_unlimited(n: u32) -> bool {
    n == UNLIMITED
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitKind {
    Nodes,
    Children,
    Depth,
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    TotalTurns,
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn restore_limit(before: Option<u32>, min: u32, max: u32, fallback: u32) -> u32 {
    before.filter(|n| (min..=max).contains(n)).unwrap_or(fallback)
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn toggle_unlimited(value: &mut u32, before: &mut Option<u32>, on: bool, restore: u32) {
    if on && !is_unlimited(*value) {
        *before = Some(*value);
        *value = UNLIMITED;
    } else if !on && is_unlimited(*value) {
        *value = restore;
        *before = None;
    }
}

/// Caps on dynamic creation and on total work (SPEC §5).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    /// Agents that are not archived, across the whole graph.
    pub max_nodes: u32,
    /// Live children one agent may have spawned.
    pub max_children: u32,
    /// How deep spawning may go (user-made nodes are depth 0).
    pub max_depth: u32,
    /// Turns across the graph per user task.
    pub max_total_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes_before: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_children_before: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth_before: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_turns_before: Option<u32>,
    /// Cumulative graph token/cost limits, checked before a turn; 0 disables each limit.
    pub max_tokens: u64,
    pub max_cost_usd: f64,
    /// How long a request may wait for its children's replies (minutes, not counting while
    /// paused). `None` = no deadline, except [`WAIT_ALL_DEADLINE_MIN`] for an agent with
    /// `wait_all_replies`.
    #[serde(default)]
    pub max_wait_min: Option<u32>,
    /// When a usage limit holds agents back for long: ask, stand in, or wait (quota-routing spec
    /// 5.1). Here with the other limits so an older editor's save keeps it (graph-edit spec 5.3).
    #[serde(deserialize_with = "lenient")]
    pub long_block: LongBlock,
    /// The CLI that stands in for Claude, Codex and Antigravity while each is held back. A CLI
    /// name a later version added, or a value of the wrong shape, reads as the default (5.1).
    #[serde(deserialize_with = "standin_for_claude")]
    pub standin_for_claude: Runtime,
    #[serde(deserialize_with = "standin_for_other")]
    pub standin_for_codex: Runtime,
    #[serde(deserialize_with = "standin_for_other")]
    pub standin_for_agy: Runtime,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_nodes: UNLIMITED,
            max_children: UNLIMITED,
            max_depth: UNLIMITED,
            max_total_turns: UNLIMITED,
            max_nodes_before: None,
            max_children_before: None,
            max_depth_before: None,
            max_total_turns_before: None,
            max_tokens: 0,
            max_cost_usd: 0.0,
            max_wait_min: None,
            long_block: LongBlock::Ask,
            standin_for_claude: Runtime::CodexCli,
            standin_for_codex: Runtime::ClaudeCli,
            standin_for_agy: Runtime::ClaudeCli,
        }
    }
}

/// A field a later version may write in a way this one can't read (a CLI it added, another
/// shape): read as `T`'s default, so the graph still opens (quota-routing spec 5.1).
fn lenient<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

/// [`lenient`] for a CLI, with its own default.
fn runtime_or<'de, D: serde::Deserializer<'de>>(d: D, default: Runtime) -> Result<Runtime, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or(default))
}

fn standin_for_claude<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Runtime, D::Error> {
    runtime_or(d, Limits::default().standin_for_claude)
}

/// Codex's and Antigravity's default stand-in, Claude.
fn standin_for_other<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Runtime, D::Error> {
    runtime_or(d, Runtime::ClaudeCli)
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl Limits {
    /// The graph's choice of the CLI that stands in for `runtime`; `None` when it names `runtime`
    /// itself.
    pub fn standin_for(&self, runtime: Runtime) -> Option<Runtime> {
        let to = match runtime {
            Runtime::ClaudeCli => self.standin_for_claude,
            Runtime::CodexCli => self.standin_for_codex,
            Runtime::Agy => self.standin_for_agy,
        };
        (to != runtime).then_some(to)
    }

    /// What `kind` goes back to when "no limit" is turned off without an earlier number.
    pub fn fallback(kind: LimitKind) -> u32 {
        match kind {
            LimitKind::Nodes => 16,
            LimitKind::Children => 4,
            LimitKind::Depth => 2,
            LimitKind::TotalTurns => 200,
        }
    }

    pub fn get(&self, kind: LimitKind) -> u32 {
        match kind {
            LimitKind::Nodes => self.max_nodes,
            LimitKind::Children => self.max_children,
            LimitKind::Depth => self.max_depth,
            LimitKind::TotalTurns => self.max_total_turns,
        }
    }

    pub fn is_unlimited(&self, kind: LimitKind) -> bool {
        is_unlimited(self.get(kind))
    }

    fn slot(&mut self, kind: LimitKind) -> (&mut u32, &mut Option<u32>) {
        match kind {
            LimitKind::Nodes => (&mut self.max_nodes, &mut self.max_nodes_before),
            LimitKind::Children => (&mut self.max_children, &mut self.max_children_before),
            LimitKind::Depth => (&mut self.max_depth, &mut self.max_depth_before),
            LimitKind::TotalTurns => (&mut self.max_total_turns, &mut self.max_total_turns_before),
        }
    }

    pub fn set_unlimited(&mut self, kind: LimitKind, on: bool) {
        let restore = self.restore_value(kind);
        let (value, before) = self.slot(kind);
        toggle_unlimited(value, before, on, restore);
    }

    pub fn set_value(&mut self, kind: LimitKind, n: u32) {
        let (value, before) = self.slot(kind);
        *value = n.clamp(if kind == LimitKind::Depth { 0 } else { 1 }, 10_000);
        *before = None;
    }

    pub fn restore_value(&self, kind: LimitKind) -> u32 {
        let before = match kind {
            LimitKind::Nodes => self.max_nodes_before,
            LimitKind::Children => self.max_children_before,
            LimitKind::Depth => self.max_depth_before,
            LimitKind::TotalTurns => self.max_total_turns_before,
        };
        restore_limit(before, if kind == LimitKind::Depth { 0 } else { 1 }, 10_000, Self::fallback(kind))
    }
}

/// The wait deadline of an agent with `wait_all_replies` when the graph sets none: one silent
/// peer must not hold back everyone else's answers forever.
pub const WAIT_ALL_DEADLINE_MIN: u32 = 120;

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl AgentNode {
    pub fn turns_unlimited(&self) -> bool {
        is_unlimited(self.max_turns)
    }

    pub fn set_turns_unlimited(&mut self, on: bool) {
        let restore = self.turns_restore_value();
        toggle_unlimited(&mut self.max_turns, &mut self.max_turns_before, on, restore);
    }

    pub fn turns_restore_value(&self) -> u32 {
        restore_limit(self.max_turns_before, 1, 1_000, AGENT_TURNS_FALLBACK)
    }

    pub fn timeout_unlimited(&self) -> bool {
        is_unlimited(self.timeout_min)
    }

    pub fn set_timeout_unlimited(&mut self, on: bool) {
        let restore = self.timeout_restore_value();
        toggle_unlimited(&mut self.timeout_min, &mut self.timeout_min_before, on, restore);
    }

    pub fn timeout_restore_value(&self) -> u32 {
        restore_limit(self.timeout_min_before, 1, 1_440, TIMEOUT_MIN_FALLBACK)
    }

    /// The wall-clock limit of one turn, in minutes: `max_turn_wall_min`, or none when it is 0.
    /// A turn that stays silent is still stopped after `timeout_min`, unless that is unlimited.
    pub fn wall_limit_min(&self) -> Option<u32> {
        (self.max_turn_wall_min > 0).then_some(self.max_turn_wall_min)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Graph {
    pub nodes: Vec<AgentNode>,
    /// Between endpoints: ungrouped agents and groups (never group members).
    pub edges: Vec<Edge>,
    pub groups: Vec<Group>,
    /// Project workspace: the folder agents work in unless a node overrides it.
    pub workspace: String,
    /// Model used by agents of each runtime whose own model is left empty ("" = the CLI's default).
    pub default_models: HashMap<Runtime, String>,
    /// Reasoning effort used by agents of each runtime whose own effort is left empty.
    pub default_efforts: HashMap<Runtime, String>,
    pub limits: Limits,
    /// Monotonic id watermark so deleted ids are never reused or resurrected by a merge of an old editor's save.
    pub next_id_hint: u64,
    /// Ids an editor holds from the backend (`reserve_ids`) for what it creates, so what it makes
    /// can't take a number an agent makes meanwhile. Not saved; [`Graph::next_id`] gives these first.
    #[serde(skip)]
    pub id_pool: Vec<u64>,
}

/// Fields an agent gives when it creates another agent.
#[derive(Clone, Debug, Default)]
pub struct NewAgent {
    pub name: Option<String>,
    pub description: String,
    pub system_prompt: String,
    pub runtime: Option<Runtime>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub allow_shell: Option<bool>,
    pub allow_web: Option<bool>,
    pub allow_spawn: Option<bool>,
}

/// Fields an agent gives when it creates an array or vector of agents.
#[derive(Clone, Debug)]
pub struct NewGroup {
    pub kind: GroupKind,
    pub name: Option<String>,
    pub description: String,
    /// Empty means two members with inherited runtime and permissions.
    pub members: Vec<NewAgent>,
    pub max_members: Option<u32>,
    pub max_turns: Option<u32>,
}

impl Default for NewGroup {
    fn default() -> Self {
        Self {
            kind: GroupKind::Array,
            name: None,
            description: String::new(),
            members: Vec::new(),
            max_members: None,
            max_turns: None,
        }
    }
}

/// What an agent puts in a graph it creates. Every agent and group has a name of its own here.
#[derive(Clone, Debug, Default)]
pub struct NewGraph {
    pub agents: Vec<NewAgent>,
    pub groups: Vec<NewGroup>,
    /// `(from, to)`, by the names of ungrouped agents and groups.
    pub edges: Vec<(String, String)>,
}

/// Names an agent or group can't have: "user" (any case) is how messages from the user are
/// labelled, and `사용자` is who questions go to (ask-user spec 5.2), so an agent by either name
/// could pass itself off as the user.
pub fn is_reserved(name: &str) -> bool {
    let name = name.trim();
    name.eq_ignore_ascii_case("user") || name == crate::runtime::USER_NAME
}

impl Graph {
    /// Gives a new name to any agent or group saved with a reserved one (from before names were
    /// checked): `user-2`, `user-3`, … (`사용자-2`, … for `사용자`). Returns what was renamed.
    pub fn rename_reserved(&mut self) -> Vec<(u64, String)> {
        let mut renamed = Vec::new();
        let reserved: Vec<u64> = self
            .nodes
            .iter()
            .filter(|n| is_reserved(&n.name))
            .map(|n| n.id)
            .chain(self.groups.iter().filter(|g| is_reserved(&g.name)).map(|g| g.id))
            .collect();
        for id in reserved {
            let used: HashSet<String> =
                self.nodes.iter().map(|n| n.name.clone()).chain(self.groups.iter().map(|g| g.name.clone())).collect();
            let old = self.node(id).map(|n| n.name.trim()).or_else(|| self.group(id).map(|g| g.name.trim()));
            let base = if old == Some(crate::runtime::USER_NAME) { crate::runtime::USER_NAME } else { "user" };
            let name = (2..).map(|i| format!("{base}-{i}")).find(|n| !used.contains(n)).unwrap();
            if let Some(n) = self.node_mut(id) {
                n.name = name.clone();
            } else if let Some(g) = self.group_mut(id) {
                g.name = name.clone();
            }
            renamed.push((id, name));
        }
        renamed
    }

    /// Names share one namespace across agents and groups; `except` is the renamed id.
    pub fn validate_name(&self, name: &str, except: Option<u64>) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("이름을 입력해 주세요".into());
        }
        if is_reserved(name) {
            return Err(format!("'{name}'은(는) 사용자를 가리키는 이름이라 쓸 수 없어요"));
        }
        if let Some(problem) = crate::inbox::name_problem(name) {
            return Err(problem);
        }
        if self.nodes.iter().any(|n| Some(n.id) != except && n.name.trim() == name)
            || self.groups.iter().any(|g| Some(g.id) != except && g.name.trim() == name)
        {
            return Err(format!("이미 사용 중인 이름이에요: {name}"));
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn validate_names(&self) -> Result<(), String> {
        let mut names = HashSet::new();
        for name in self.nodes.iter().map(|n| n.name.trim()).chain(self.groups.iter().map(|g| g.name.trim())) {
            if name.is_empty() {
                return Err("이름을 입력해 주세요".into());
            }
            if !names.insert(name) {
                return Err(format!("이미 사용 중인 이름이에요: {name}"));
            }
        }
        Ok(())
    }

    /// The folder a node works in: its own override, else the project workspace. `None` when
    /// neither is set — never the process's current folder.
    pub fn workdir_for(&self, node: &AgentNode) -> Option<std::path::PathBuf> {
        let pick = if !node.workdir.trim().is_empty() { node.workdir.trim() } else { self.workspace.trim() };
        (!pick.is_empty()).then(|| std::path::PathBuf::from(pick))
    }

    /// The model a node runs with: its own, else the project default for its runtime, else "" (CLI default).
    /// The reasoning effort a node runs with: its own, else the project default for its runtime.
    pub fn effort_for(&self, node: &AgentNode) -> String {
        let own = node.effort.trim();
        if !own.is_empty() {
            return own.to_string();
        }
        self.default_efforts.get(&node.runtime).map(|e| e.trim().to_string()).unwrap_or_default()
    }

    pub fn model_for(&self, node: &AgentNode) -> String {
        let own = node.model.trim();
        if !own.is_empty() {
            return own.to_string();
        }
        self.default_models.get(&node.runtime).map(|m| m.trim().to_string()).unwrap_or_default()
    }

    pub fn node(&self, id: u64) -> Option<&AgentNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: u64) -> Option<&mut AgentNode> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn group(&self, id: u64) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub fn group_mut(&mut self, id: u64) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    /// The group `node` is in.
    pub fn group_of(&self, node: u64) -> Option<&Group> {
        self.node(node).and_then(|n| n.group).and_then(|g| self.group(g))
    }

    pub fn is_leader(&self, node: u64) -> bool {
        self.group_of(node).is_some_and(|g| g.leader() == Some(node))
    }

    /// The id that stands for `node` on edges: its group if it has one, else itself.
    pub fn endpoint_of(&self, node: u64) -> u64 {
        self.node(node).and_then(|n| n.group).unwrap_or(node)
    }

    /// Whether `id` can be an edge endpoint (an ungrouped agent or a group).
    pub fn is_endpoint(&self, id: u64) -> bool {
        self.group(id).is_some() || self.node(id).is_some_and(|n| n.group.is_none())
    }

    /// Ids are shared by agents and groups and increase monotonically.
    pub fn next_free_id(&self) -> u64 {
        let a = self.nodes.iter().map(|n| n.id + 1).max().unwrap_or(1);
        let b = self.groups.iter().map(|g| g.id + 1).max().unwrap_or(1);
        a.max(b).max(self.next_id_hint.max(1))
    }

    /// The id for the next agent or group: one of the reserved ids if the editor holds any,
    /// otherwise the first free one. Whoever takes it calls [`Graph::use_id`].
    pub fn next_id(&self) -> u64 {
        self.id_pool
            .iter()
            .copied()
            .find(|id| self.node(*id).is_none() && self.group(*id).is_none())
            .unwrap_or_else(|| self.next_free_id())
    }

    /// Notes that `id` is taken: the watermark moves past it and it leaves the reserved ids.
    pub fn use_id(&mut self, id: u64) {
        self.next_id_hint = self.next_id_hint.max(id + 1);
        self.id_pool.retain(|p| *p != id);
    }

    fn unique_name(&self, base: &str) -> String {
        // An agent's choice: on one line, with nothing hidden, short enough (ask-user spec 5.2).
        let base = crate::inbox::clean_name(base, crate::inbox::NAME_CHARS - 4);
        let base = base.as_str();
        let names: HashSet<&str> =
            self.nodes.iter().map(|n| n.name.trim()).chain(self.groups.iter().map(|g| g.name.trim())).collect();
        if !base.is_empty() && !names.contains(base) && !is_reserved(base) {
            return base.to_string();
        }
        let base = if base.is_empty() { "agent" } else { base };
        (1..).map(|i| format!("{base}-{i}")).find(|n| !names.contains(n.as_str()) && !is_reserved(n)).unwrap()
    }

    /// `base-1`, `base-2`, … : the first number no agent or group uses yet.
    fn numbered_name(&self, base: &str) -> String {
        let used: HashSet<&str> =
            self.nodes.iter().map(|n| n.name.as_str()).chain(self.groups.iter().map(|g| g.name.as_str())).collect();
        (1..).map(|i| format!("{base}-{i}")).find(|n| !used.contains(n.as_str()) && !is_reserved(n)).unwrap()
    }

    pub fn add_agent(&mut self, runtime: Runtime, x: f32, y: f32) -> u64 {
        let id = self.next_id();
        self.use_id(id);
        let name = self.numbered_name(&runtime.label().to_lowercase());
        self.nodes.push(AgentNode { id, name, runtime, x, y, ..Default::default() });
        id
    }

    /// Makes a group of `size` fresh agents laid out in a column at (x, y). The first is the leader.
    pub fn add_group(&mut self, kind: GroupKind, size: usize, runtime: Runtime, x: f32, y: f32) -> u64 {
        let gid = self.next_id();
        self.use_id(gid);
        let name = self.numbered_name(kind.label());
        self.groups.push(Group { id: gid, kind, name, ..Default::default() });
        for i in 0..size.max(1) {
            self.add_member(gid, runtime, x, y + i as f32 * MEMBER_STEP);
        }
        gid
    }

    /// Adds a fresh agent to a group (user action). Returns its id.
    pub fn add_member(&mut self, gid: u64, runtime: Runtime, x: f32, y: f32) -> u64 {
        let id = self.add_agent(runtime, x, y);
        let n = self.node_mut(id).unwrap();
        n.group = Some(gid);
        if let Some(g) = self.group_mut(gid) {
            g.members.push(id);
        }
        id
    }

    /// Where the next member of a group goes: under the lowest member.
    pub fn next_member_pos(&self, gid: u64) -> (f32, f32) {
        let g = self.group(gid);
        let members = g.map(|g| g.members.as_slice()).unwrap_or_default();
        let x = members.first().and_then(|m| self.node(*m)).map_or(0.0, |n| n.x);
        let y = members.iter().filter_map(|m| self.node(*m)).map(|n| n.y).fold(f32::MIN, f32::max);
        (x, if y == f32::MIN { 0.0 } else { y + MEMBER_STEP })
    }

    /// Removes an agent, or a whole group with its members.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn remove_node(&mut self, id: u64) {
        self.next_id_hint = self.next_free_id();
        if let Some(g) = self.group(id).cloned() {
            for m in &g.members {
                self.nodes.retain(|n| n.id != *m);
            }
            for n in &mut self.nodes {
                if n.spawned_by.is_some_and(|p| g.members.contains(&p)) {
                    n.spawned_by = None;
                }
            }
            self.groups.retain(|x| x.id != id);
            self.edges.retain(|e| e.from != id && e.to != id);
            return;
        }
        let group = self.node(id).and_then(|n| n.group);
        self.nodes.retain(|n| n.id != id);
        self.edges.retain(|e| e.from != id && e.to != id);
        for n in &mut self.nodes {
            if n.spawned_by == Some(id) {
                n.spawned_by = None;
            }
        }
        if let Some(gid) = group {
            let empty = match self.group_mut(gid) {
                Some(g) => {
                    g.members.retain(|m| *m != id);
                    g.members.is_empty()
                }
                None => false,
            };
            if empty {
                self.remove_node(gid);
            }
        }
    }

    /// Whether `to` can reach `from` already (then from → to would close a cycle).
    fn reaches(&self, start: u64, target: u64) -> bool {
        let mut stack = vec![start];
        let mut seen = HashSet::new();
        while let Some(n) = stack.pop() {
            if n == target {
                return true;
            }
            if seen.insert(n) {
                stack.extend(self.edges.iter().filter(|e| e.from == n).map(|e| e.to));
            }
        }
        false
    }

    /// Adds `from → to` between endpoints if it's new and keeps the graph acyclic.
    pub fn add_edge(&mut self, from: u64, to: u64) -> Result<(), &'static str> {
        if from == to {
            return Err("자기 자신과는 연결할 수 없어요");
        }
        if !self.is_endpoint(from) || !self.is_endpoint(to) {
            return Err("그룹 멤버는 그룹 테두리의 점으로 연결해요");
        }
        let e = Edge { from, to };
        if self.edges.contains(&e) {
            return Err("이미 연결돼 있어요");
        }
        if self.reaches(to, from) {
            return Err("순환이 생겨서 연결할 수 없어요 (DAG)");
        }
        self.edges.push(e);
        Ok(())
    }

    /// Who actually receives a message addressed to endpoint `id`: the agent, or the group's leader.
    pub fn recipient(&self, id: u64) -> Option<u64> {
        match self.group(id) {
            Some(g) => g.leader(),
            None => self.node(id).map(|n| n.id),
        }
    }

    /// Whether agent `from` may send a new request to agent `to`.
    /// Group mates always may; across the boundary only ungrouped agents and leaders send,
    /// only along an edge, and a group is reached through its leader.
    pub fn can_send(&self, from: u64, to: u64) -> bool {
        if from == to {
            return false;
        }
        let (Some(a), Some(b)) = (self.node(from), self.node(to)) else { return false };
        if a.group.is_some() && a.group == b.group {
            return true;
        }
        if a.group.is_some() && !self.is_leader(from) {
            return false;
        }
        if b.group.is_some() && !self.is_leader(to) {
            return false;
        }
        self.edges.contains(&Edge { from: self.endpoint_of(from), to: self.endpoint_of(to) })
    }

    /// Agents `from` can send to: group mates, then (for ungrouped agents and leaders)
    /// the recipients of outgoing edges.
    pub fn peers(&self, from: u64) -> Vec<&AgentNode> {
        let mut out: Vec<&AgentNode> = Vec::new();
        if let Some(g) = self.group_of(from) {
            out.extend(g.members.iter().filter(|m| **m != from).filter_map(|m| self.node(*m)));
        }
        if self.node(from).is_some_and(|n| n.group.is_none()) || self.is_leader(from) {
            let src = self.endpoint_of(from);
            out.extend(
                self.edges
                    .iter()
                    .filter(|e| e.from == src)
                    .filter_map(|e| self.recipient(e.to))
                    .filter_map(|id| self.node(id)),
            );
        }
        out
    }

    /// Finds an agent by id or name; a group name or id resolves to its leader.
    pub fn resolve(&self, target: &str) -> Option<&AgentNode> {
        let t = target.trim().trim_start_matches('@');
        let by_id = t.parse::<u64>().ok().and_then(|id| self.recipient(id)).and_then(|id| self.node(id));
        by_id
            .or_else(|| self.nodes.iter().find(|n| n.name == t))
            .or_else(|| self.groups.iter().find(|g| g.name == t).and_then(|g| g.leader()).and_then(|id| self.node(id)))
    }

    /// Agents created by `node`, their children, and so on.
    pub fn spawned_descendants(&self, node: u64) -> Vec<u64> {
        let mut out = Vec::new();
        let mut stack = vec![node];
        while let Some(p) = stack.pop() {
            for n in self.nodes.iter().filter(|n| n.spawned_by == Some(p)) {
                if !out.contains(&n.id) && n.id != node {
                    out.push(n.id);
                    stack.push(n.id);
                }
            }
        }
        out
    }

    fn live_nodes(&self) -> usize {
        self.nodes.iter().filter(|n| !n.archived).count()
    }

    /// A new agent made by `parent`, inheriting at most its permissions. Not placed or linked.
    fn child_of(&self, parent: &AgentNode, spec: NewAgent, depth: u32) -> AgentNode {
        let runtime = spec.runtime.unwrap_or(parent.runtime);
        let model =
            spec.model.unwrap_or_else(|| if runtime == parent.runtime { parent.model.clone() } else { String::new() });
        let effort = spec
            .effort
            .unwrap_or_else(|| if runtime == parent.runtime { parent.effort.clone() } else { String::new() });
        AgentNode {
            id: self.next_id(),
            name: self.unique_name(spec.name.as_deref().map(str::trim).unwrap_or("").replace(' ', "-").as_str()),
            description: spec.description,
            system_prompt: spec.system_prompt,
            runtime,
            model,
            effort,
            workdir: parent.workdir.clone(),
            allow_shell: parent.allow_shell && spec.allow_shell.unwrap_or(true),
            allow_web: parent.allow_web && spec.allow_web.unwrap_or(true),
            allow_spawn: parent.allow_spawn && spec.allow_spawn.unwrap_or(false) && depth < self.limits.max_depth,
            spawned_by: Some(parent.id),
            spawn_depth: depth,
            max_turns: parent.max_turns,
            max_turns_before: parent.max_turns_before,
            timeout_min: parent.timeout_min,
            timeout_min_before: parent.timeout_min_before,
            max_turn_wall_min: parent.max_turn_wall_min,
            ..Default::default()
        }
    }

    /// `spawn_node`: `parent` creates an agent and gets an edge to it (SPEC §5).
    pub fn spawn_child(&mut self, parent: u64, spec: NewAgent) -> Result<u64, String> {
        let p = self.node(parent).cloned().ok_or("unknown parent")?;
        if p.archived {
            return Err("archived agents cannot create agents".into());
        }
        if !p.allow_spawn {
            return Err("you are not allowed to create agents (allow_spawn is off for you)".into());
        }
        if p.group.is_some() && !self.is_leader(parent) {
            return Err(
                "group members other than the leader cannot spawn nodes; in a vector group use add_member".into()
            );
        }
        let depth = p.spawn_depth.checked_add(1).ok_or("creation depth limit reached")?;
        let l = self.limits;
        if depth > l.max_depth {
            return Err(format!("creation depth limit reached (max depth {})", l.max_depth));
        }
        if self.live_nodes() as u32 >= l.max_nodes {
            return Err(format!("agent limit reached ({} live agents)", l.max_nodes));
        }
        let kids = self.nodes.iter().filter(|n| n.spawned_by == Some(parent) && !n.archived).count() as u32;
        if kids >= l.max_children {
            return Err(format!(
                "you already have {kids} live children (max {}); archive one with archive_node first",
                l.max_children
            ));
        }
        let mut child = self.child_of(&p, spec, depth);
        let src = self.endpoint_of(parent);
        let (ax, ay, aw) = match self.group(src) {
            Some(_) => {
                let (x, _) = self.next_member_pos(src);
                (x, p.y, NODE_W)
            }
            None => (p.x, p.y, NODE_W),
        };
        child.x = ax + aw + 90.0;
        child.y = ay + kids as f32 * (NODE_H + 24.0);
        let id = child.id;
        self.next_id_hint = self.next_id_hint.max(id + 1);
        self.nodes.push(child);
        self.add_edge(src, id).map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// `spawn_group`: create a group atomically and connect the parent's endpoint to it.
    pub fn spawn_group(&mut self, parent: u64, spec: NewGroup) -> Result<(u64, Vec<u64>), String> {
        let p = self.node(parent).cloned().ok_or("unknown parent")?;
        if p.archived {
            return Err("archived agents cannot create groups".into());
        }
        if !p.allow_spawn {
            return Err("you are not allowed to create agents (allow_spawn is off for you)".into());
        }
        if p.group.is_some() && !self.is_leader(parent) {
            return Err("group members other than the leader cannot spawn groups".into());
        }
        let depth = p.spawn_depth.checked_add(1).ok_or("creation depth limit reached")?;
        let limits = self.limits;
        if depth > limits.max_depth {
            return Err(format!("creation depth limit reached (max depth {})", limits.max_depth));
        }
        let member_count = if spec.members.is_empty() { 2 } else { spec.members.len() };
        if member_count > (limits.max_nodes as usize).saturating_sub(self.live_nodes()) {
            return Err(format!("agent limit reached ({} live agents)", limits.max_nodes));
        }
        let kids = self.nodes.iter().filter(|n| n.spawned_by == Some(parent) && !n.archived).count();
        if member_count > (limits.max_children as usize).saturating_sub(kids) {
            return Err(format!(
                "creating {member_count} members would exceed your live children limit ({})",
                limits.max_children
            ));
        }

        // All fallible checks precede allocation. A fresh endpoint has no edges, so linking
        // this group cannot create a duplicate edge or a cycle.
        let src = self.endpoint_of(parent);
        let (gid, member_ids) = self.push_group(&p, spec, depth)?;
        for (i, id) in member_ids.iter().enumerate() {
            let child = self.node_mut(*id).unwrap();
            child.x = p.x + NODE_W + 90.0;
            child.y = p.y + (kids + i) as f32 * MEMBER_STEP;
        }
        self.add_edge(src, gid).expect("fresh group and validated parent are valid endpoints");
        Ok((gid, member_ids))
    }

    /// Adds a group with its members, made by `parent`. Not placed or linked. A group over its own
    /// `max_members` is refused before anything is added.
    fn push_group(&mut self, parent: &AgentNode, spec: NewGroup, depth: u32) -> Result<(u64, Vec<u64>), String> {
        let members = if spec.members.is_empty() { vec![NewAgent::default(); 2] } else { spec.members };
        let member_count = members.len();
        let max_members = spec.max_members.unwrap_or_else(|| Group::default().max_members.max(member_count as u32));
        if member_count > max_members as usize {
            return Err(format!("group size {member_count} exceeds max_members {max_members}"));
        }
        let gid = self.next_id();
        self.next_id_hint = gid + 1;
        let name = spec.name.as_deref().map(str::trim).unwrap_or("").replace(' ', "-");
        let name = if name.is_empty() { self.numbered_name(spec.kind.label()) } else { self.unique_name(&name) };
        self.groups.push(Group {
            id: gid,
            kind: spec.kind,
            name,
            description: spec.description,
            max_members,
            max_turns: spec.max_turns.unwrap_or_else(|| Group::default().max_turns),
            ..Default::default()
        });
        let mut member_ids = Vec::with_capacity(member_count);
        for member in members {
            let mut child = self.child_of(parent, member, depth);
            child.allow_spawn = false;
            child.group = Some(gid);
            member_ids.push(child.id);
            self.next_id_hint = child.id + 1;
            self.nodes.push(child);
        }
        self.group_mut(gid).unwrap().members.clone_from(&member_ids);
        Ok((gid, member_ids))
    }

    /// `create_graph`: a separate graph for the same folder, with this graph's limits and default
    /// models. Like spawned agents, its agents get at most `caller`'s permissions (SPEC §5).
    pub fn new_graph(&self, caller: u64, spec: NewGraph) -> Result<Graph, String> {
        let p = self.node(caller).ok_or("unknown caller")?;
        let limits = self.limits;
        if p.spawn_depth >= limits.max_depth {
            return Err(format!("creation depth limit reached (max depth {})", limits.max_depth));
        }
        if spec.groups.iter().any(|g| g.members.is_empty()) {
            return Err("every group needs at least one member".into());
        }
        let count = spec.agents.len() + spec.groups.iter().map(|g| g.members.len()).sum::<usize>();
        if count == 0 {
            return Err("a graph needs at least one agent".into());
        }
        if count > limits.max_nodes as usize {
            return Err(format!("{count} agents are too many for one graph (max {})", limits.max_nodes));
        }
        // Edges go by these names, so a clash is an error here, not a reason to rename one.
        let written = |name: &str| name.trim().replace(' ', "-");
        let mut names = HashSet::new();
        let members = spec.groups.iter().flat_map(|g| &g.members).map(|m| &m.name);
        for name in spec.agents.iter().map(|a| &a.name).chain(spec.groups.iter().map(|g| &g.name)).chain(members) {
            let name = written(name.as_deref().unwrap_or(""));
            if name.is_empty() {
                return Err("every agent and group needs a name".into());
            }
            if is_reserved(&name) {
                return Err(format!("{name:?} stands for the person using the app; choose another name"));
            }
            if let Some(problem) = crate::inbox::name_problem(&name) {
                return Err(format!("{name:?}: {problem}"));
            }
            if !names.insert(name.clone()) {
                return Err(format!("two agents or groups are named {name:?}"));
            }
        }

        let mut g = Graph {
            workspace: self.workspace.clone(),
            default_models: self.default_models.clone(),
            default_efforts: self.default_efforts.clone(),
            limits,
            ..Default::default()
        };
        for agent in spec.agents {
            let child = g.child_of(p, agent, 0);
            g.next_id_hint = child.id + 1;
            g.nodes.push(child);
        }
        for group in spec.groups {
            g.push_group(p, group, 0)?;
        }
        for n in &mut g.nodes {
            n.spawned_by = None; // `caller` is not in this graph, where its id is someone else's
        }
        for (from, to) in &spec.edges {
            let endpoint = |name: &str| {
                let name = written(name);
                let group = g.groups.iter().find(|x| x.name == name).map(|x| x.id);
                let id = group.or_else(|| g.nodes.iter().find(|n| n.name == name).map(|n| n.id));
                match id {
                    None => Err(format!("edge {from} → {to}: no agent or group is named {name:?}")),
                    Some(id) if !g.is_endpoint(id) => Err(format!(
                        "edge {from} → {to}: {name:?} is a group member; connect its group, whose leader takes the requests"
                    )),
                    Some(id) => Ok(id),
                }
            };
            let (a, b) = (endpoint(from)?, endpoint(to)?);
            if g.reaches(b, a) {
                return Err(format!("edge {from} → {to} closes a cycle; a reply needs no edge of its own"));
            }
            g.add_edge(a, b).ok(); // the same edge twice is one edge
        }
        g.auto_layout();
        Ok(g)
    }

    /// `add_member`: a member of a vector group grows the group.
    pub fn grow_group(&mut self, caller: u64, spec: NewAgent) -> Result<u64, String> {
        let p = self.node(caller).cloned().ok_or("unknown caller")?;
        let g = self.group_of(caller).cloned().ok_or("you are not in a group")?;
        if g.kind != GroupKind::Vector {
            return Err(format!("{} is an array group: its size is fixed", g.name));
        }
        if g.members.len() as u32 >= g.max_members {
            return Err(format!("group {} is full ({} members max)", g.name, g.max_members));
        }
        if self.live_nodes() as u32 >= self.limits.max_nodes {
            return Err(format!("agent limit reached ({} live agents)", self.limits.max_nodes));
        }
        let mut child = self.child_of(&p, spec, p.spawn_depth);
        child.allow_spawn = false;
        child.group = Some(g.id);
        let (x, y) = self.next_member_pos(g.id);
        child.x = x;
        child.y = y;
        let id = child.id;
        self.next_id_hint = self.next_id_hint.max(id + 1);
        self.nodes.push(child);
        self.group_mut(g.id).unwrap().members.push(id);
        Ok(id)
    }

    /// Arranges all endpoints (ungrouped agents and groups) left-to-right by DAG depth.
    pub fn auto_layout(&mut self) {
        const COL_GAP: f32 = 120.0;
        const ROW_GAP: f32 = 44.0;
        const GROUP_EXTRA_H: f32 = 46.0; // header + bottom padding

        let mut endpoints: Vec<u64> = self
            .nodes
            .iter()
            .filter(|n| n.group.is_none())
            .map(|n| n.id)
            .chain(self.groups.iter().map(|g| g.id))
            .collect();
        if endpoints.is_empty() {
            return;
        }
        endpoints.sort_unstable();

        // Longest path from any root gives each endpoint's column (DAG guarantees termination).
        let mut depth: HashMap<u64, usize> = endpoints.iter().map(|&id| (id, 0)).collect();
        for _ in 0..endpoints.len() {
            let mut changed = false;
            for e in &self.edges {
                if let (Some(&df), Some(&dt)) = (depth.get(&e.from), depth.get(&e.to))
                    && df + 1 > dt
                {
                    depth.insert(e.to, df + 1);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let max_col = depth.values().copied().max().unwrap_or(0);
        let mut cols: Vec<Vec<u64>> = vec![Vec::new(); max_col + 1];
        for id in endpoints {
            cols[depth[&id]].push(id);
        }

        let ep_height = |graph: &Graph, id: u64| -> f32 {
            match graph.group(id) {
                Some(g) => {
                    let count = g.members.len().max(1) as f32;
                    count * MEMBER_H + (count - 1.0) * GROUP_GAP + GROUP_EXTRA_H
                }
                None => NODE_H,
            }
        };

        let col_heights: Vec<f32> = cols
            .iter()
            .map(|col| {
                if col.is_empty() {
                    0.0
                } else {
                    col.iter().map(|&id| ep_height(self, id)).sum::<f32>()
                        + (col.len().saturating_sub(1) as f32) * ROW_GAP
                }
            })
            .collect();
        let tallest = col_heights.iter().copied().fold(0.0_f32, f32::max);

        for (c, col) in cols.into_iter().enumerate() {
            let x = 40.0 + c as f32 * (NODE_W + COL_GAP);
            let mut y = 40.0 + ((tallest - col_heights[c]) / 2.0).max(0.0);
            for id in col {
                let h = ep_height(self, id);
                if let Some(members) = self.group(id).map(|g| g.members.clone()) {
                    for (i, m) in members.into_iter().enumerate() {
                        if let Some(n) = self.node_mut(m) {
                            n.x = x.round();
                            n.y = (y + 32.0 + i as f32 * MEMBER_STEP).round();
                        }
                    }
                } else if let Some(n) = self.node_mut(id) {
                    n.x = x.round();
                    n.y = y.round();
                }
                y += h + ROW_GAP;
            }
        }
    }

    #[cfg(test)]
    pub fn example() -> Self {
        let mut g = Graph::default();
        let lead = g.add_agent(Runtime::ClaudeCli, 40.0, 190.0);
        let research = g.add_agent(Runtime::ClaudeCli, 400.0, 70.0);
        let review = g.add_agent(Runtime::CodexCli, 400.0, 310.0);
        let n = g.node_mut(lead).unwrap();
        n.name = "lead".into();
        n.description = "사용자 요청을 받아 작업을 나누고 결과를 모아 답하는 리더".into();
        n.system_prompt = "You are the lead. Split the user's task, delegate parts to your peers with send_message, wait for their replies, then give the user one combined answer.".into();
        n.allow_spawn = true;
        let n = g.node_mut(research).unwrap();
        n.name = "researcher".into();
        n.description = "질문에 대한 사실과 근거를 조사해 요약".into();
        let n = g.node_mut(review).unwrap();
        n.name = "reviewer".into();
        n.description = "주어진 내용의 문제점과 개선점을 비판적으로 검토".into();
        g.add_edge(lead, research).unwrap();
        g.add_edge(lead, review).unwrap();
        g
    }
}

/// Vertical gap between members inside a group frame.
pub const GROUP_GAP: f32 = 4.0;
/// Distance from one member row to the next.
pub const MEMBER_STEP: f32 = MEMBER_H + GROUP_GAP;

/// What gets written to disk: the graph plus each node's log and the request timeline.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Project {
    pub graph: Graph,
    #[serde(default)]
    pub rev: u64,
    /// Empty in a backend's state files: there each node's log has a file of its own.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub logs: HashMap<u64, Vec<crate::runtime::LogEntry>>,
    /// The seq each node's next log entry gets, so clients can go on reading after a restart.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub next_seq: HashMap<u64, u64>,
    #[serde(default)]
    pub requests: Vec<crate::runtime::Request>,
    /// The last request id given out, which a pruned request may have had.
    #[serde(default)]
    pub next_req: u64,
    /// Unfinished work per node (inbox and the item a running turn was handling), so a
    /// restarted backend continues where it stopped.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub queues: HashMap<u64, crate::runtime::SavedQueue>,
    /// Unread notices per node. Not unfinished work, so not in `queues`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub notices: HashMap<u64, Vec<crate::runtime::Notice>>,
    /// The peers each node's session knows about.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub peers_seen: HashMap<u64, crate::runtime::PeerList>,
    /// The name, role and instructions each node's session was told, as a hash (graph-edit
    /// spec 4.1).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub setup_seen: HashMap<u64, u64>,
    /// What each node's session was told about drawings (drawing spec 6.6). A session without it
    /// began before agents were told of them.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub drawing_told: HashMap<u64, crate::runtime::DrawingTold>,
    /// Graph-wide turn count of the task in progress.
    #[serde(default)]
    pub total_turns: u32,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub group_turns: HashMap<u64, u32>,
    #[serde(default)]
    pub total_usage: crate::runtime::Usage,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub usage: HashMap<u64, crate::runtime::Usage>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub claude_cost: HashMap<u64, crate::runtime::ClaudeCostBaseline>,
    /// Agents another CLI runs while their own is held back, by node (quota-routing spec 5.3). A
    /// run this version can't read (a CLI or a limit a later version added) is left out (5.1).
    #[serde(default, skip_serializing_if = "HashMap::is_empty", deserialize_with = "crate::runtime::known_standins")]
    pub standin: HashMap<u64, crate::runtime::Standin>,
    /// Turns and usage of each agent by the CLI that ran them; a CLI a later version added is left
    /// out (5.1).
    #[serde(
        default,
        skip_serializing_if = "HashMap::is_empty",
        deserialize_with = "crate::runtime::known_usage_by_runtime"
    )]
    pub usage_by_runtime: HashMap<u64, HashMap<Runtime, crate::runtime::RuntimeUsage>>,
    /// What an agent's own CLI is told at its next turn after a stand-in run.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub standin_return: HashMap<u64, String>,
    /// The limits whose stand-in run the user stopped (`대신하기 그만`), by node: not started
    /// again on its own until that limit is over. One this version can't read is left out.
    #[serde(default, skip_serializing_if = "HashMap::is_empty", deserialize_with = "crate::runtime::known_standins")]
    pub standin_declined: HashMap<u64, crate::runtime::StandinBlock>,
    /// The user's words an agent's next turn reads (`지금 전하기`), by node (steer spec 3, 7b).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub steer: HashMap<u64, crate::runtime::SavedSteer>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub dropped_entries: HashMap<u64, u64>,
    /// What the node log files held when this was read from a store.
    #[serde(skip)]
    pub log_files: HashMap<u64, crate::runtime::LogFileInfo>,
}

/// Filled by the first `model_options` call for Antigravity; that call blocks until it is.
static AGY_MODELS: ModelCache<Vec<(String, String)>> = ModelCache::new();
static AGY_FETCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn cached_agy_models() -> Vec<(String, String)> {
    if let Some(models) = AGY_MODELS.get() {
        return models;
    }
    let _first = AGY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
    AGY_MODELS.get().unwrap_or_else(|| {
        let _pending = AGY_MODELS.begin();
        let models = agy_models_from_cli().unwrap_or_else(|| vec![(String::new(), "기본값".to_string())]);
        AGY_MODELS.set(models.clone());
        models
    })
}

/// Starts the first Antigravity lookup without waiting for the CLI.
pub fn warm_agy_models() {
    queue_initial(&AGY_MODELS, || {
        cached_agy_models();
    });
}

/// Asks for the list again if it was asked before: Antigravity was installed, updated or signed in
/// to. Blocks; until it is done the old list stays.
pub fn refresh_agy_models() {
    let _pending = AGY_MODELS.begin();
    let _fetch = AGY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
    if AGY_MODELS.get().is_some()
        && let Some(models) = agy_models_from_cli()
    {
        AGY_MODELS.set(models);
    }
}

/// Models from `agy models` (one "id<TAB>name" per line). Not while agy is being updated.
fn agy_models_from_cli() -> Option<Vec<(String, String)>> {
    if cfg!(test) {
        return None;
    }
    let _lock = crate::runtime::health::wait_for_cli(Runtime::Agy);
    // The same file the health check and the turns use.
    let agy = crate::runtime::health::executable(Runtime::Agy)?;
    let mut cmd = std::process::Command::new(agy);
    cmd.arg("models");
    // It asks the network. One that hangs would keep an update waiting.
    let output = crate::runtime::health::stdout_within(cmd, std::time::Duration::from_secs(30), 8 * 1024 * 1024)?;
    parse_agy_models(&output)
}

fn parse_agy_models(output: &str) -> Option<Vec<(String, String)>> {
    let mut models = vec![(String::new(), "기본값".to_string())];
    models.extend(output.lines().filter_map(|line| {
        let (id, name) = line.split_once('\t')?;
        let (id, name) = (id.trim(), name.trim());
        (!id.is_empty() && !name.is_empty()).then(|| (id.to_string(), name.to_string()))
    }));
    (models.len() > 1).then_some(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODEX_CURRENT: &str = r#"{"models":[
        {"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","visibility":"list","description":"Current CLI description"},
        {"slug":"hidden","display_name":"Hidden","visibility":"hide","description":"Hidden description"},
        {"slug":"gpt-6.1-sol","description":"Default description"},
        {"slug":""}, {"display_name":"Missing slug"}
    ]}"#;
    const CODEX_OLD_CACHE: &str = r#"{"models":[
        {"slug":"gpt-6-astra","display_name":"GPT-6-Astra","description":"Old cache description"},
        {"slug":"gpt-5.6-luna","display_name":"GPT-5.6-Luna"}
    ]}"#;

    #[test]
    fn codex_models_parse_visible_models_and_descriptions() {
        let models = parse_codex_models(CODEX_CURRENT).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].slug, "gpt-6.3-astra");
        assert_eq!(models[0].label, "GPT-6.3-Astra");
        assert_eq!(models[0].description.as_deref(), Some("Current CLI description"));
        assert_eq!(models[1].label, "gpt-6.1-sol");
        let options = codex_model_options(&models);
        assert_eq!(options[0], (String::new(), "기본값 (gpt-6.1-sol)".to_string()));
        assert_eq!(options[1], ("gpt-6.3-astra".to_string(), "GPT-6.3-Astra".to_string()));
        assert!(!options.iter().any(|(id, _)| id == "hidden"));
    }

    #[test]
    fn codex_models_reject_broken_json_and_empty_visible_lists() {
        for input in [
            "{broken",
            "{}",
            r#"{"models":{}}"#,
            r#"{"models":[]}"#,
            r#"{"models":[{"slug":"hidden","visibility":"hide"}]}"#,
            r#"{"models":[{"description":"No id"},{"slug":" "}]}"#,
        ] {
            assert_eq!(parse_codex_models(input), None, "{input}");
        }
    }

    #[test]
    fn codex_models_prefer_cli_over_old_cache_then_fall_back() {
        let from_cli = select_codex_models(Some(CODEX_CURRENT), || panic!("CLI success must not read the old cache"));
        assert_eq!(from_cli[0].slug, "gpt-6.3-astra");
        assert_eq!(from_cli[0].description.as_deref(), Some("Current CLI description"));
        for cli in
            [None, Some("{broken"), Some(r#"{"models":[]}"#), Some(r#"{"models":[{"slug":"x","visibility":"hide"}]}"#)]
        {
            let from_cache = select_codex_models(cli, || Some(CODEX_OLD_CACHE.to_string()));
            assert_eq!(from_cache[0].slug, "gpt-6-astra");
            assert_eq!(from_cache[0].description.as_deref(), Some("Old cache description"));
            for cache in [
                None,
                Some("{broken"),
                Some(r#"{"models":[]}"#),
                Some(r#"{"models":[{"slug":"x","visibility":"hide"}]}"#),
            ] {
                let builtin = select_codex_models(cli, || cache.map(String::from));
                assert_eq!(
                    builtin.iter().map(|model| model.slug.as_str()).collect::<Vec<_>>(),
                    ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6.1-sol", "gpt-6-luna"]
                );
            }
        }
    }

    #[test]
    fn codex_models_refresh_keeps_current_catalog_when_cli_fails() {
        let current = parse_codex_models(CODEX_CURRENT).unwrap();
        for cli in [
            None,
            Some("{broken"),
            Some("{}"),
            Some(r#"{"models":[]}"#),
            Some(r#"{"models":[{"slug":"hidden","visibility":"hide"}]}"#),
            Some(r#"{"models":[{"slug":""},{"display_name":"Missing slug"}]}"#),
        ] {
            assert_eq!(select_refreshed_codex_models(cli, current.clone()), current);
        }
    }

    #[test]
    fn codex_models_refresh_replaces_catalog_when_cli_succeeds() {
        let previous = parse_codex_models(CODEX_OLD_CACHE).unwrap();
        let current = parse_codex_models(CODEX_CURRENT).unwrap();
        assert_eq!(select_refreshed_codex_models(Some(CODEX_CURRENT), previous), current);
    }

    #[test]
    fn agy_models_parse_defaults_and_reject_empty_lists() {
        let models =
            parse_agy_models("notice\n gemini-remote \t Remote Gemini \n\tMissing id\nmissing-name\t ").unwrap();
        assert_eq!(models, vec![(String::new(), "기본값".into()), ("gemini-remote".into(), "Remote Gemini".into())]);
        for output in ["", "CLI failed", "\tMissing id\nmissing-name\t "] {
            assert_eq!(parse_agy_models(output), None);
        }
    }

    #[test]
    fn claude_models_include_fable() {
        assert!(Runtime::ClaudeCli.model_options().contains(&("fable".to_string(), "Fable".to_string())));
    }

    #[test]
    fn codex_profile_does_not_wait_for_model_fetch() {
        let fetch = CODEX_FETCH.lock().unwrap_or_else(|e| e.into_inner());
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let profile = crate::capabilities::profile(Runtime::CodexCli, "gpt-6.3-astra", "high");
            #[cfg(feature = "gui")]
            let _ready = Runtime::CodexCli.model_options_ready();
            sender.send(profile).unwrap();
        });
        let profile = receiver.recv_timeout(std::time::Duration::from_secs(1));
        drop(fetch);
        worker.join().unwrap();
        assert!(profile.unwrap().summary.contains("Astra"));
    }

    #[test]
    fn agy_effort_does_not_wait_for_model_fetch() {
        let fetch = AGY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
        let model = "gemini-graph-test-medium";
        let candidate = "gemini-graph-test-high";
        let known = Runtime::Agy.model_options_ready().unwrap_or_default();
        let expected = if known.len() > 1 && !known.iter().any(|(id, _)| id == candidate) { model } else { candidate };
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            sender.send(crate::capabilities::agy_model_with_effort(model, "high")).unwrap();
        });
        let result = receiver.recv_timeout(std::time::Duration::from_secs(1));
        drop(fetch);
        worker.join().unwrap();
        assert_eq!(result.unwrap(), expected);
    }

    #[test]
    fn names_share_a_namespace_and_ignore_outer_whitespace() {
        let mut graph = Graph::default();
        let id = graph.add_agent(Runtime::ClaudeCli, 0., 0.);
        graph.node_mut(id).unwrap().name = "worker".into();
        assert!(graph.validate_name(" worker ", None).is_err());
        assert!(graph.validate_name("worker", Some(id)).is_ok());
        assert!(graph.validate_name(" \n ", None).is_err());
        let group = graph.add_group(GroupKind::Array, 1, Runtime::ClaudeCli, 0., 0.);
        graph.group_mut(group).unwrap().name = "team".into();
        assert!(graph.validate_name("team", Some(id)).is_err());
        graph.node_mut(id).unwrap().name = "team".into();
        assert!(graph.validate_names().is_err());
    }

    #[test]
    fn rejects_cycles_and_duplicates() {
        let mut g = Graph::default();
        let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let b = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let c = g.add_agent(Runtime::CodexCli, 0., 0.);
        assert!(g.add_edge(a, b).is_ok());
        assert!(g.add_edge(b, c).is_ok());
        assert!(g.add_edge(a, b).is_err());
        assert!(g.add_edge(c, a).is_err(), "c → a closes a cycle");
        assert!(g.add_edge(a, a).is_err());
        assert!(g.add_edge(a, c).is_ok(), "a → c is fine");
        assert!(g.can_send(a, b) && !g.can_send(b, a));
    }

    #[test]
    fn workdir_is_the_node_folder_then_the_workspace_and_never_the_current_folder() {
        let mut g = Graph::default();
        let id = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        assert_eq!(g.workdir_for(g.node(id).unwrap()), None);
        g.workspace = "/work".into();
        assert_eq!(g.workdir_for(g.node(id).unwrap()), Some(std::path::PathBuf::from("/work")));
        g.node_mut(id).unwrap().workdir = " /own ".into();
        assert_eq!(g.workdir_for(g.node(id).unwrap()), Some(std::path::PathBuf::from("/own")));
    }

    #[test]
    fn resolves_by_id_or_name() {
        let g = Graph::example();
        assert_eq!(g.resolve("researcher").unwrap().name, "researcher");
        let id = g.resolve("reviewer").unwrap().id;
        assert_eq!(g.resolve(&id.to_string()).unwrap().id, id);
    }

    #[test]
    fn group_boundary_goes_through_the_leader() {
        let mut g = Graph::default();
        let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let gid = g.add_group(GroupKind::Array, 3, Runtime::ClaudeCli, 0., 0.);
        let b = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let m = g.group(gid).unwrap().members.clone();
        let (leader, other) = (m[0], m[1]);
        assert!(g.add_edge(a, other).is_err(), "members are not endpoints");
        g.add_edge(a, gid).unwrap();
        g.add_edge(gid, b).unwrap();
        assert!(g.can_send(a, leader) && !g.can_send(a, other), "incoming goes to the leader only");
        assert!(g.can_send(leader, b) && !g.can_send(other, b), "only the leader sends out");
        assert!(g.can_send(other, m[2]) && g.can_send(leader, other), "members talk freely");
        let gname = g.group(gid).unwrap().name.clone();
        assert_eq!(g.resolve(&gname).unwrap().id, leader);
        assert!(g.add_edge(b, gid).is_err(), "cycle through the group");
    }

    #[test]
    fn spawning_respects_limits_and_inheritance() {
        let mut g = Graph::default();
        let p = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        g.limits = Limits { max_nodes: 4, max_children: 2, max_depth: 1, max_total_turns: 10, ..Default::default() };
        assert!(g.spawn_child(p, NewAgent::default()).is_err(), "allow_spawn is off");
        let n = g.node_mut(p).unwrap();
        n.allow_spawn = true;
        n.allow_shell = false;
        let c = g
            .spawn_child(p, NewAgent { allow_shell: Some(true), allow_spawn: Some(true), ..Default::default() })
            .unwrap();
        let child = g.node(c).unwrap();
        assert!(!child.allow_shell, "cannot exceed the parent's permissions");
        assert!(!child.allow_spawn, "depth limit 1 leaves no room to spawn");
        assert_eq!(child.spawn_depth, 1);
        assert!(g.can_send(p, c), "parent → child edge");
        g.spawn_child(p, NewAgent::default()).unwrap();
        assert!(g.spawn_child(p, NewAgent::default()).is_err(), "children cap");
        assert_eq!(g.spawned_descendants(p).len(), 2);
    }

    #[test]
    fn spawning_groups_inherits_members_and_links_the_group_endpoint() {
        let mut g = Graph::default();
        let parent = g.add_agent(Runtime::CodexCli, 25., 40.);
        let p = g.node_mut(parent).unwrap();
        p.allow_spawn = true;
        p.allow_shell = false;
        p.model = "parent-model".into();
        p.workdir = "workdir".into();
        p.max_turns = 12;
        p.timeout_min = 7;
        let (gid, members) = g
            .spawn_group(
                parent,
                NewGroup {
                    kind: GroupKind::Vector,
                    name: Some("Worker team".into()),
                    description: "Review and implement".into(),
                    members: vec![
                        NewAgent {
                            name: Some("leader".into()),
                            allow_shell: Some(true),
                            allow_spawn: Some(true),
                            ..Default::default()
                        },
                        NewAgent {
                            name: Some("worker".into()),
                            runtime: Some(Runtime::ClaudeCli),
                            ..Default::default()
                        },
                    ],
                    max_members: Some(3),
                    max_turns: Some(24),
                },
            )
            .unwrap();
        let group = g.group(gid).unwrap();
        assert_eq!(group.kind, GroupKind::Vector);
        assert_eq!(group.name, "Worker-team");
        assert_eq!(group.description, "Review and implement");
        assert_eq!(group.members, members);
        assert_eq!(group.leader(), Some(members[0]));
        assert_eq!((group.max_members, group.max_turns), (3, 24));
        for (i, id) in members.iter().enumerate() {
            let member = g.node(*id).unwrap();
            assert_eq!(member.spawned_by, Some(parent));
            assert_eq!(member.group, Some(gid));
            assert_eq!(member.spawn_depth, 1);
            assert!(!member.allow_shell && !member.allow_spawn);
            assert_eq!(member.workdir, "workdir");
            assert_eq!((member.max_turns, member.timeout_min), (12, 7));
            assert_eq!(member.x, 25. + NODE_W + 90.);
            assert_eq!(member.y, 40. + i as f32 * MEMBER_STEP);
        }
        assert_eq!(g.node(members[0]).unwrap().model, "parent-model");
        assert_eq!(g.node(members[1]).unwrap().model, "");
        assert_eq!(g.node(members[1]).unwrap().runtime, Runtime::ClaudeCli);
        assert!(g.edges.contains(&Edge { from: parent, to: gid }));
        assert!(g.can_send(parent, members[0]));
        assert!(!g.can_send(parent, members[1]));
    }

    #[test]
    fn spawning_array_defaults_to_two_and_group_leaders_spawn_from_their_endpoint() {
        let mut g = Graph::default();
        let parent_group = g.add_group(GroupKind::Array, 2, Runtime::ClaudeCli, 0., 0.);
        let parent = g.group(parent_group).unwrap().leader().unwrap();
        g.node_mut(parent).unwrap().allow_spawn = true;
        let (gid, members) = g.spawn_group(parent, NewGroup::default()).unwrap();
        let group = g.group(gid).unwrap();
        assert_eq!(group.kind, GroupKind::Array);
        assert_eq!(members.len(), 2);
        assert_eq!(group.members, members);
        assert_eq!((group.max_members, group.max_turns), (6, UNLIMITED));
        assert!(g.edges.contains(&Edge { from: parent_group, to: gid }));
        assert!(g.can_send(parent, members[0]));
    }

    #[test]
    fn spawning_groups_rejects_permissions_and_caps_without_partial_creation() {
        fn rejected_without_changes(graph: &mut Graph, parent: u64, spec: NewGroup) {
            let before = serde_json::to_value(&*graph).unwrap();
            assert!(graph.spawn_group(parent, spec).is_err());
            assert_eq!(
                serde_json::to_value(&*graph).unwrap(),
                before,
                "rejection must leave ids, nodes, groups and edges unchanged"
            );
        }

        let mut base = Graph::default();
        let parent = base.add_agent(Runtime::ClaudeCli, 0., 0.);
        rejected_without_changes(&mut base, parent, NewGroup::default());
        base.node_mut(parent).unwrap().allow_spawn = true;
        let mut archived = base.clone();
        archived.node_mut(parent).unwrap().archived = true;
        rejected_without_changes(&mut archived, parent, NewGroup::default());
        let mut depth = base.clone();
        depth.limits.max_depth = 0;
        rejected_without_changes(&mut depth, parent, NewGroup::default());
        let mut nodes = base.clone();
        nodes.limits.max_nodes = 2;
        rejected_without_changes(&mut nodes, parent, NewGroup::default());
        let mut children = base.clone();
        children.spawn_child(parent, NewAgent::default()).unwrap();
        children.limits.max_children = 2;
        rejected_without_changes(&mut children, parent, NewGroup::default());
        rejected_without_changes(&mut base, parent, NewGroup { max_members: Some(1), ..Default::default() });
        rejected_without_changes(&mut base, u64::MAX, NewGroup::default());

        let mut grouped = base.clone();
        let gid = grouped.add_group(GroupKind::Vector, 2, Runtime::ClaudeCli, 0., 0.);
        let other = grouped.group(gid).unwrap().members[1];
        grouped.node_mut(other).unwrap().allow_spawn = true;
        rejected_without_changes(&mut grouped, other, NewGroup::default());
    }

    #[test]
    fn spawning_groups_counts_only_live_agents_and_accepts_exact_caps() {
        let mut g = Graph::default();
        let parent = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        g.node_mut(parent).unwrap().allow_spawn = true;
        let archived_child = g.spawn_child(parent, NewAgent::default()).unwrap();
        g.node_mut(archived_child).unwrap().archived = true;
        g.limits.max_nodes = 3;
        g.limits.max_children = 2;
        let (_, members) = g.spawn_group(parent, NewGroup::default()).unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(g.live_nodes(), 3);
    }

    fn agent(name: &str) -> NewAgent {
        NewAgent { name: Some(name.into()), ..Default::default() }
    }

    fn group(name: &str, members: &[&str]) -> NewGroup {
        let members = members.iter().map(|m| agent(m)).collect();
        NewGroup { name: Some(name.into()), members, ..Default::default() }
    }

    fn edges(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn a_new_graph_takes_over_the_project_but_not_its_agents() {
        let mut g = Graph { workspace: "/work".into(), ..Default::default() };
        g.default_models.insert(Runtime::CodexCli, "codex-model".into());
        g.default_efforts.insert(Runtime::CodexCli, "low".into());
        g.limits.max_nodes = 5;
        g.limits.max_cost_usd = 2.5;
        g.add_agent(Runtime::CodexCli, 0., 0.);
        let caller = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let p = g.node_mut(caller).unwrap();
        (p.allow_spawn, p.allow_shell) = (true, false);
        (p.model, p.effort, p.max_turns) = ("opus".into(), "high".into(), 12);

        let all = NewAgent { allow_shell: Some(true), allow_spawn: Some(true), ..Default::default() };
        let spec = NewGraph {
            agents: vec![
                NewAgent { name: Some("dev lead".into()), ..all.clone() },
                NewAgent { runtime: Some(Runtime::CodexCli), allow_web: Some(false), ..agent("docs") },
            ],
            groups: vec![NewGroup {
                kind: GroupKind::Vector,
                max_turns: Some(9),
                members: vec![NewAgent { name: Some("m1".into()), ..all }, agent("m2")],
                ..group("dev", &[])
            }],
            edges: edges(&[("dev lead", "dev"), ("dev", "docs"), ("dev-lead", "docs"), ("dev lead", "dev")]),
        };
        let new = g.new_graph(caller, spec).unwrap();

        assert_eq!(new.workspace, "/work");
        assert_eq!((new.limits.max_nodes, new.limits.max_cost_usd), (5, 2.5));
        assert_eq!(new.nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["dev-lead", "docs", "m1", "m2"]);
        for n in &new.nodes {
            assert!(!n.allow_shell, "never more than the caller may do");
            assert_eq!((n.spawned_by, n.spawn_depth, n.max_turns), (None, 0, 12), "its maker is in another graph");
        }
        let id = |name: &str| new.resolve(name).unwrap().id;
        let (lead, docs, dev) = (id("dev-lead"), id("docs"), new.groups[0].clone());
        assert!(new.node(lead).unwrap().allow_spawn && !new.node(docs).unwrap().allow_spawn, "only if asked for");
        assert!(new.node(lead).unwrap().allow_web && !new.node(docs).unwrap().allow_web);
        assert!(!new.node(id("m1")).unwrap().allow_spawn, "as in a spawned group");
        let runs_on = |id: u64| (new.model_for(new.node(id).unwrap()), new.effort_for(new.node(id).unwrap()));
        assert_eq!(runs_on(lead), ("opus".into(), "high".into()), "the caller's, on the same runtime");
        assert_eq!(runs_on(docs), ("codex-model".into(), "low".into()), "else the project's default");
        assert_eq!((dev.name.as_str(), dev.kind, dev.max_turns), ("dev", GroupKind::Vector, 9));
        assert_eq!(dev.members, [id("m1"), id("m2")]);
        let edge = |from, to| Edge { from, to };
        assert_eq!(new.edges, [edge(lead, dev.id), edge(dev.id, docs), edge(lead, docs)], "each once");
        assert!(new.next_id() > dev.members[1]);
        let x = |id: u64| new.node(id).unwrap().x;
        assert!(x(lead) < x(dev.members[0]) && x(dev.members[0]) < x(docs), "laid out");
    }

    #[test]
    fn a_new_graph_with_a_mistake_is_refused_with_the_reason() {
        let mut g = Graph::default();
        let caller = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        g.node_mut(caller).unwrap().allow_spawn = true;
        g.limits.max_nodes = 4;
        let team = |pairs: &[(&str, &str)]| NewGraph {
            agents: vec![agent("a"), agent("b")],
            groups: vec![group("team", &["m", "n"])],
            edges: edges(pairs),
        };
        assert!(g.new_graph(caller, team(&[("a", "team"), ("team", "b")])).is_ok(), "exactly at the limit");
        let of = |agents: Vec<NewAgent>, groups: Vec<NewGroup>| NewGraph { agents, groups, edges: Vec::new() };
        for (spec, reason) in [
            (of(vec![], vec![]), "at least one agent"),
            (of(vec![agent("a")], vec![group("team", &[])]), "at least one member"),
            (of(vec![agent("a"); 5], vec![]), "5 agents are too many"),
            (of(vec![agent("a"), NewAgent::default()], vec![]), "needs a name"),
            (of(vec![agent("a")], vec![NewGroup { name: None, ..group("", &["m"]) }]), "needs a name"),
            (of(vec![agent("User")], vec![]), "stands for the person"),
            (of(vec![agent("a b"), agent("a-b")], vec![]), "are named \"a-b\""),
            (of(vec![agent("a")], vec![group("a", &["m"])]), "are named \"a\""),
            (
                of(vec![], vec![NewGroup { max_members: Some(1), ..group("team", &["m", "n"]) }]),
                "exceeds max_members 1",
            ),
            (team(&[("a", "nobody")]), "edge a → nobody: no agent or group is named \"nobody\""),
            (team(&[("a", "m")]), "\"m\" is a group member"),
            (team(&[("a", "a")]), "closes a cycle"),
            (team(&[("a", "team"), ("team", "b"), ("b", "a")]), "edge b → a closes a cycle"),
        ] {
            let error = g.new_graph(caller, spec).unwrap_err();
            assert!(error.contains(reason), "{reason:?} not in {error:?}");
        }
        g.node_mut(caller).unwrap().spawn_depth = g.limits.max_depth;
        assert!(g.new_graph(caller, team(&[])).unwrap_err().contains("depth limit"));
    }

    #[test]
    fn empty_model_falls_back_to_the_runtime_default() {
        let mut g = Graph::default();
        let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        assert_eq!(g.model_for(g.node(a).unwrap()), "");
        g.default_models.insert(Runtime::ClaudeCli, "haiku".into());
        assert_eq!(g.model_for(g.node(a).unwrap()), "haiku");
        g.node_mut(a).unwrap().model = "opus".into();
        assert_eq!(g.model_for(g.node(a).unwrap()), "opus");
        let json = serde_json::to_string(&g).unwrap();
        let back: Graph = serde_json::from_str(&json).unwrap();
        assert_eq!(back.default_models.get(&Runtime::ClaudeCli).map(String::as_str), Some("haiku"));
    }

    #[test]
    fn vector_groups_grow_up_to_their_cap() {
        let mut g = Graph::default();
        let gid = g.add_group(GroupKind::Vector, 1, Runtime::ClaudeCli, 0., 0.);
        g.group_mut(gid).unwrap().max_members = 2;
        let leader = g.group(gid).unwrap().members[0];
        let m = g.grow_group(leader, NewAgent::default()).unwrap();
        assert_eq!(g.node(m).unwrap().group, Some(gid));
        assert!(g.grow_group(m, NewAgent::default()).is_err(), "full");
        let arr = g.add_group(GroupKind::Array, 1, Runtime::ClaudeCli, 0., 0.);
        let al = g.group(arr).unwrap().members[0];
        assert!(g.grow_group(al, NewAgent::default()).is_err(), "array is fixed");
    }

    #[test]
    fn group_member_cannot_send_to_itself() {
        let mut g = Graph::default();
        let gid = g.add_group(GroupKind::Array, 2, Runtime::ClaudeCli, 0., 0.);
        let m = g.group(gid).unwrap().members.clone();
        assert!(!g.can_send(m[0], m[0]), "member cannot send to itself");
        assert!(!g.can_send(m[1], m[1]), "member cannot send to itself");
        assert!(g.can_send(m[0], m[1]) && g.can_send(m[1], m[0]));
    }

    #[test]
    fn auto_layout_orders_dag_left_to_right() {
        let mut g = Graph::default();
        let a = g.add_agent(Runtime::ClaudeCli, 500., 500.);
        let gid = g.add_group(GroupKind::Array, 2, Runtime::ClaudeCli, 10., 10.);
        let b = g.add_agent(Runtime::CodexCli, 0., 0.);
        g.add_edge(a, gid).unwrap();
        g.add_edge(gid, b).unwrap();

        g.auto_layout();
        let xa = g.node(a).unwrap().x;
        let gm = g.group(gid).unwrap().members.clone();
        let xg0 = g.node(gm[0]).unwrap().x;
        let xg1 = g.node(gm[1]).unwrap().x;
        let xb = g.node(b).unwrap().x;
        assert!(xa < xg0 && xg0 == xg1 && xg0 < xb, "columns follow DAG depth");
        assert!(g.node(gm[1]).unwrap().y >= g.node(gm[0]).unwrap().y + MEMBER_STEP - 1.0);
    }
}
