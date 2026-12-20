//! `get_graph` and `edit_graph`: an agent reads and changes its own graph
//! (`docs/graph-edit-mcp-spec.md` 2, 3, 4). Owned by b-dev.
//!
//! An agent with "edit the graph" may add agents, change their name, role, instructions, model and
//! effort, connect and disconnect them, archive and restore them. It can't borrow a stronger
//! agent's permissions through that (2.2): agents with more than it has, or another folder, are
//! the user's to change, and so is anything that leads to one it isn't connected to. A call
//! applies all its changes or none (3.3).

use std::collections::{BTreeSet, HashMap};

use serde_json::{Map, Value, json};

use super::{AgentRuntime, ChangeAuthor, ChangeSource, GraphChange, Party, State, Status};
use crate::model::{AgentNode, Edge, Graph, LimitKind, NODE_H, Runtime as Rt, is_reserved};

/// How many changes one call may carry.
const MAX_CHANGES: usize = 50;
/// Names and roles go into other agents' system prompts, so they stay one short line (rule 5).
/// Names: as every name an agent or group gets (ask-user spec 5.2), not the 60 of rule 5.
const MAX_NAME: usize = crate::inbox::NAME_CHARS;
const MAX_DESCRIPTION: usize = 500;
/// Claude gets the instructions as a command-line argument [추정].
const MAX_SYSTEM_PROMPT: usize = 20_000;

/// How the tools name a runtime (as `spawn_node` takes it).
fn runtime_word(runtime: Rt) -> &'static str {
    match runtime {
        Rt::ClaudeCli => "claude",
        Rt::CodexCli => "codex",
        Rt::Agy => "agy",
    }
}

/// The caller, if it may use `tool` now (checked on every call, 2).
fn caller_node<'g>(g: &'g Graph, caller: u64, tool: &str) -> Result<&'g AgentNode, String> {
    g.node(caller)
        .filter(|n| n.allow_edit_graph && !n.archived)
        .ok_or_else(|| format!("tool {tool} is not available to you"))
}

// ---------------------------------------------------------------------------------------------
// Who is stronger, and who may be changed (2.2)
// ---------------------------------------------------------------------------------------------

/// What another agent may do that the caller may not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Strength {
    /// Its permissions the caller lacks: `files`, `web`, `spawn`.
    pub(super) perms: Vec<&'static str>,
    /// It works in another folder.
    pub(super) other_folder: bool,
}

impl Strength {
    /// For the rule 2 messages: `files, web`, or `another folder`.
    fn what(&self) -> String {
        if !self.perms.is_empty() {
            self.perms.join(", ")
        } else if self.other_folder {
            "another folder".into()
        } else {
            String::new()
        }
    }
}

/// How `other` is stronger than `me` (2.2), if it is: a permission `me` lacks (edit the graph
/// aside: the caller always has it), or another folder.
pub(super) fn stronger(g: &Graph, me: &AgentNode, other: &AgentNode) -> Option<Strength> {
    let perms: Vec<&'static str> = [
        ("files", other.allow_shell && !me.allow_shell),
        ("web", other.allow_web && !me.allow_web),
        ("spawn", other.allow_spawn && !me.allow_spawn),
        ("no_sandbox", other.no_sandbox && !me.no_sandbox),
    ]
    .into_iter()
    .filter(|(_, more)| *more)
    .map(|(name, _)| name)
    .collect();
    let folder = |n: &AgentNode| g.workdir_for(n).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let other_folder = !crate::store::same_workspace(&folder(me), &folder(other));
    (!perms.is_empty() || other_folder).then_some(Strength { perms, other_folder })
}

/// Who can send a request to whom, one step (`can_send`).
pub(super) struct Reach {
    out: HashMap<u64, Vec<u64>>,
    into: HashMap<u64, Vec<u64>>,
}

impl Reach {
    pub(super) fn new(g: &Graph) -> Self {
        let (mut out, mut into) = (HashMap::<u64, Vec<u64>>::new(), HashMap::<u64, Vec<u64>>::new());
        for a in &g.nodes {
            for b in &g.nodes {
                if g.can_send(a.id, b.id) {
                    out.entry(a.id).or_default().push(b.id);
                    into.entry(b.id).or_default().push(a.id);
                }
            }
        }
        Self { out, into }
    }

    /// The agents a chain of requests from `start` leads to (`forward`), or that one leads from to
    /// `start`. Archived agents are neither passed through nor counted; `start` itself may be
    /// archived (its own connections still count).
    pub(super) fn reached(&self, g: &Graph, start: u64, forward: bool) -> BTreeSet<u64> {
        let step = if forward { &self.out } else { &self.into };
        let live = |id: &&u64| g.node(**id).is_some_and(|n| !n.archived);
        let mut seen = BTreeSet::new();
        let mut stack = vec![start];
        while let Some(at) = stack.pop() {
            for next in step.get(&at).into_iter().flatten().filter(live) {
                if *next != start && seen.insert(*next) {
                    stack.push(*next);
                }
            }
        }
        seen
    }
}

/// Whether `me` may change `target` or its connections (rules 1 and 2), judged on `g`, the
/// graph before the call; the reason it may not otherwise. `me` may always change itself.
pub(super) fn may_change(g: &Graph, reach: &Reach, me: &AgentNode, target: &AgentNode) -> Result<(), String> {
    rule_1(g, me, target)?;
    rule_2(g, reach, me, target)
}

/// Rule 1: a stronger agent is the user's to change, with its connections.
fn rule_1(g: &Graph, me: &AgentNode, target: &AgentNode) -> Result<(), String> {
    match stronger(g, me, target).filter(|_| target.id != me.id) {
        None => Ok(()),
        Some(s) if s.perms.is_empty() => {
            Err(format!("{} works in another folder. Only the user can change it or its connections", target.name))
        }
        Some(s) => Err(format!(
            "{} has a permission you don't: {}. Only the user can change it or its connections",
            target.name,
            s.perms.join(", ")
        )),
    }
}

/// Rule 2: nothing that leads to a stronger agent the caller isn't connected to, either way.
fn rule_2(g: &Graph, reach: &Reach, me: &AgentNode, target: &AgentNode) -> Result<(), String> {
    if target.id == me.id {
        return Ok(());
    }
    let mine_down = reach.reached(g, me.id, true);
    let mine_up = reach.reached(g, me.id, false);
    let strong = |id: u64| g.node(id).and_then(|n| stronger(g, me, n).map(|s| (n, s)));
    // Down: through `target`, the caller would use a stronger agent it can't send to itself.
    for id in reach.reached(g, target.id, true) {
        if id != me.id
            && !mine_down.contains(&id)
            && let Some((n, s)) = strong(id)
        {
            return Err(format!(
                "{} can reach {}, which is stronger than you ({}) and not connected to you. Only the user can do this",
                target.name,
                n.name,
                s.what()
            ));
        }
    }
    // Up: the caller would put words in front of a stronger agent it has nothing to do with.
    for id in reach.reached(g, target.id, false) {
        if id != me.id
            && !mine_down.contains(&id)
            && !mine_up.contains(&id)
            && let Some((n, s)) = strong(id)
        {
            return Err(format!(
                "{} can send to {}; it is stronger than you ({}) and not connected to you. Only the user can do this",
                n.name,
                target.name,
                s.what()
            ));
        }
    }
    Ok(())
}

/// Rule 5: one line, no control characters, at most `max` characters.
fn check_line(field: &str, text: &str, max: usize) -> Result<(), String> {
    if text.chars().any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}') {
        return Err("name and description must be one line without control characters".into());
    }
    let n = text.chars().count();
    if n > max {
        return Err(format!("{field} is too long ({n} characters, max {max})"));
    }
    Ok(())
}

fn check_prompt(text: &str) -> Result<(), String> {
    let n = text.chars().count();
    if n > MAX_SYSTEM_PROMPT {
        return Err(format!("system_prompt is too long ({n} characters, max {MAX_SYSTEM_PROMPT})"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The changes as given
// ---------------------------------------------------------------------------------------------

const ADD_AGENT_FIELDS: &[&str] =
    &["name", "description", "system_prompt", "runtime", "model", "effort", "allow_shell", "allow_web", "allow_spawn"];
const UPDATE_AGENT_FIELDS: &[&str] = &["agent", "name", "description", "system_prompt", "model", "effort"];
const AGENT_FIELDS: &[&str] = &["agent"];
const EDGE_FIELDS: &[&str] = &["from", "to"];

/// The fields each `op` takes besides `op`.
fn fields_of(op: &str) -> Option<&'static [&'static str]> {
    match op {
        "add_agent" => Some(ADD_AGENT_FIELDS),
        "update_agent" => Some(UPDATE_AGENT_FIELDS),
        "archive_agent" | "restore_agent" => Some(AGENT_FIELDS),
        "add_edge" | "remove_edge" => Some(EDGE_FIELDS),
        _ => None,
    }
}

/// One item of `changes`. Fields given as `null` count as not given.
struct Item<'a> {
    op: String,
    fields: &'a Map<String, Value>,
}

impl Item<'_> {
    fn given(&self, key: &str) -> Option<&Value> {
        self.fields.get(key).filter(|v| !v.is_null())
    }

    fn text(&self, key: &str) -> Result<Option<String>, String> {
        match self.given(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(format!("{key} must be a string")),
        }
    }

    fn flag(&self, key: &str) -> Result<Option<bool>, String> {
        match self.given(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(format!("{key} must be true or false")),
        }
    }

    /// A name or id as written, for messages.
    fn word(&self, key: &str) -> String {
        match self.given(key) {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(other) => other.to_string(),
            None => String::new(),
        }
    }

    /// How an error message names this change: `add_edge head → qa-docs`.
    fn label(&self) -> String {
        match self.op.as_str() {
            "add_agent" => format!("add_agent {}", self.word("name")),
            "update_agent" | "archive_agent" | "restore_agent" => format!("{} {}", self.op, self.word("agent")),
            "add_edge" | "remove_edge" => format!("{} {} → {}", self.op, self.word("from"), self.word("to")),
            _ => self.op.clone(),
        }
        .trim()
        .to_string()
    }
}

/// What a name or id points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Agent(u64),
    Group(u64),
}

/// The agent or group `v` names in `g`: an id (a number, or digits that are an id), else a name,
/// which must be unique.
fn resolve(g: &Graph, v: Option<&Value>) -> Result<Target, String> {
    let by_id = |id: u64| {
        if g.node(id).is_some() { Some(Target::Agent(id)) } else { g.group(id).map(|_| Target::Group(id)) }
    };
    let word = match v {
        Some(Value::Number(n)) => {
            return n.as_u64().and_then(by_id).ok_or_else(|| format!("unknown agent or group: {n}"));
        }
        Some(Value::String(s)) => s.trim(),
        _ => "",
    };
    if let Some(t) = word.parse::<u64>().ok().and_then(by_id) {
        return Ok(t);
    }
    let mut found = g
        .nodes
        .iter()
        .filter(|n| n.name.trim() == word)
        .map(|n| Target::Agent(n.id))
        .chain(g.groups.iter().filter(|x| x.name.trim() == word).map(|x| Target::Group(x.id)));
    match (found.next(), found.next()) {
        (Some(t), None) if !word.is_empty() => Ok(t),
        (Some(_), Some(_)) => Err(format!("\"{word}\" is ambiguous; use an id")),
        _ => Err(format!("unknown agent or group: {word}")),
    }
}

// ---------------------------------------------------------------------------------------------
// One call
// ---------------------------------------------------------------------------------------------

/// A call being worked out on a copy of the graph. Nothing in the state changes until it is done.
struct Edit<'s> {
    s: &'s State,
    me: AgentNode,
    /// Who can send to whom before the call (rule 2 is judged on that graph only).
    reach: Reach,
    /// The `rev` the caller last saw, and what others changed since (moves aside).
    rev: u64,
    since: Vec<&'s GraphChange>,
    /// The copy the changes go to.
    g: Graph,
    summary: Vec<String>,
    notes: Vec<String>,
    /// Agents that were there before whose settings changed.
    touched: BTreeSet<u64>,
    added: Vec<u64>,
    archived: Vec<u64>,
}

/// Whether `change` changed agent `id`, more than its place.
fn changes_agent(change: &GraphChange, id: u64) -> bool {
    let placed = |n: &AgentNode| {
        let mut n = n.clone();
        (n.x, n.y) = (0.0, 0.0);
        serde_json::to_value(n).ok()
    };
    change
        .diff
        .node_changes()
        .iter()
        .any(|(i, b, a)| *i == id && b.as_ref().and_then(placed) != a.as_ref().and_then(placed))
}

impl<'s> Edit<'s> {
    fn before(&self) -> &'s Graph {
        &self.s.graph
    }

    fn name(&self, id: u64) -> String {
        self.g.node(id).or_else(|| self.before().node(id)).map_or_else(|| format!("#{id}"), |n| n.name.clone())
    }

    fn endpoint_name(&self, id: u64) -> String {
        self.g.group(id).map_or_else(|| self.name(id), |x| x.name.clone())
    }

    /// Refuses when someone else changed what `changed` looks for (named `name`) since the
    /// caller's `rev` (3.3).
    fn unchanged_since(&self, name: &str, changed: impl Fn(&GraphChange) -> bool) -> Result<(), String> {
        let Some(change) = self.since.iter().find(|c| changed(c)) else { return Ok(()) };
        let by = match change.source.by {
            ChangeAuthor::User => "the user".to_string(),
            ChangeAuthor::Agent(id) => self.name(id),
            ChangeAuthor::App => "the app".to_string(),
        };
        Err(format!("{name} was changed by {by} since rev {}. Call get_graph again", self.rev))
    }

    /// The checks before changing agent `id` or one of its connections: not changed since the
    /// caller's `rev`, and rules 1 and 2 on the graph before the call. An agent this call added
    /// needs neither.
    fn may_touch(&self, id: u64) -> Result<(), String> {
        self.may_touch_all(&[id])
    }

    /// [`Self::may_touch`] for several agents (an edge's ends): every one's own checks (rule 1
    /// included) before rule 2, so a strong group member is named as such.
    fn may_touch_all(&self, ids: &[u64]) -> Result<(), String> {
        let before: Vec<&AgentNode> = ids.iter().filter_map(|id| self.before().node(*id)).collect();
        for target in &before {
            self.unchanged_since(&self.name(target.id), |c| changes_agent(c, target.id))?;
            rule_1(self.before(), &self.me, target)?;
        }
        for target in before {
            rule_2(self.before(), &self.reach, &self.me, target)?;
        }
        Ok(())
    }

    fn agent(&self, item: &Item) -> Result<u64, String> {
        match resolve(&self.g, item.given("agent"))? {
            Target::Agent(id) => Ok(id),
            Target::Group(_) => Err(format!("{} is a group; only its agents can be changed", item.word("agent"))),
        }
    }

    /// An edge end: an ungrouped agent or a group.
    fn endpoint(&self, item: &Item, key: &str) -> Result<u64, String> {
        match resolve(&self.g, item.given(key))? {
            Target::Group(id) => Ok(id),
            Target::Agent(id) => match self.g.group_of(id) {
                Some(grp) => {
                    Err(format!("{} is in a group; connect the group \"{}\" instead", self.name(id), grp.name))
                }
                None => Ok(id),
            },
        }
    }

    /// A name for agent `except` (or a new one): one line, not empty, not `user`, not taken.
    fn new_name(&self, raw: &str, except: Option<u64>) -> Result<String, String> {
        let name = raw.trim();
        if name.is_empty() {
            return Err("the name is empty".into());
        }
        check_line("name", name, MAX_NAME)?;
        if is_reserved(name) {
            return Err(format!("\"{name}\" is reserved"));
        }
        if let Some(problem) = crate::inbox::name_problem(name) {
            return Err(problem);
        }
        let taken = self.g.nodes.iter().any(|n| Some(n.id) != except && n.name.trim() == name)
            || self.g.groups.iter().any(|x| x.name.trim() == name);
        if taken {
            return Err(format!("the name \"{name}\" is taken"));
        }
        Ok(name.to_string())
    }

    fn room_for_one(&self) -> Result<(), String> {
        let max = self.g.limits.max_nodes;
        let live = self.g.nodes.iter().filter(|n| !n.archived).count() as u32;
        if live >= max {
            return Err(format!("agent limit reached ({max} live agents)"));
        }
        Ok(())
    }

    fn apply(&mut self, item: &Item) -> Result<(), String> {
        let Some(allowed) = fields_of(&item.op) else { return Err(format!("unknown op \"{}\"", item.op)) };
        let stray =
            item.fields.keys().find(|k| *k != "op" && !allowed.contains(&k.as_str()) && item.given(k).is_some());
        if let Some(key) = stray {
            return Err(format!("{key} doesn't apply to {}", item.op));
        }
        match item.op.as_str() {
            "add_agent" => self.add_agent(item),
            "update_agent" => self.update_agent(item),
            "archive_agent" => self.archive_agent(item),
            "restore_agent" => self.restore_agent(item),
            "add_edge" => self.edge(item, true),
            _ => self.edge(item, false),
        }
    }

    /// `add_agent` (3.2): the caller's runtime, model, effort, folder and turn limits unless
    /// given; its files and web permissions unless given, no spawning unless given; never "edit
    /// the graph"; nobody's child; the caller's creation depth; placed under everything.
    fn add_agent(&mut self, item: &Item) -> Result<(), String> {
        let name = self.new_name(&item.text("name")?.unwrap_or_default(), None)?;
        let description = item.text("description")?.map(|d| d.trim().to_string()).unwrap_or_default();
        if description.is_empty() {
            return Err("description is required".into());
        }
        check_line("description", &description, MAX_DESCRIPTION)?;
        let system_prompt = item.text("system_prompt")?.unwrap_or_default();
        check_prompt(&system_prompt)?;
        let runtime = match item.text("runtime")? {
            Some(r) => Rt::parse(r.trim())
                .ok_or_else(|| format!("unknown runtime `{}` (expected claude, codex, or agy)", r.trim()))?,
            None => self.me.runtime,
        };
        // Rule 3, refused rather than quietly lowered.
        let me = &self.me;
        let asked = [
            ("allow_shell", item.flag("allow_shell")?, me.allow_shell),
            ("allow_web", item.flag("allow_web")?, me.allow_web),
            ("allow_spawn", item.flag("allow_spawn")?, me.allow_spawn),
        ];
        if let Some((key, ..)) = asked.iter().find(|(_, want, mine)| *want == Some(true) && !mine) {
            return Err(format!("you can't give {key}: you don't have it"));
        }
        self.room_for_one()?;
        let inherit = |given: Option<String>, mine: &str| {
            given
                .map(|v| v.trim().to_string())
                .unwrap_or_else(|| if runtime == me.runtime { mine.to_string() } else { String::new() })
        };
        let model = inherit(item.text("model")?, &me.model);
        let effort = inherit(item.text("effort")?, &me.effort);
        let x = self.g.nodes.iter().map(|n| n.x).fold(f32::MAX, f32::min);
        let y = self.g.nodes.iter().map(|n| n.y).fold(f32::MIN, f32::max);
        let (x, y) = if self.g.nodes.is_empty() { (40.0, 40.0) } else { (x, y + NODE_H + 40.0) };
        let id = self.g.next_id();
        self.g.use_id(id);
        let node = AgentNode {
            id,
            name: name.clone(),
            description,
            system_prompt,
            runtime,
            model,
            effort,
            workdir: me.workdir.clone(),
            allow_shell: asked[0].1.unwrap_or(me.allow_shell),
            allow_web: asked[1].1.unwrap_or(me.allow_web),
            allow_spawn: asked[2].1.unwrap_or(false),
            allow_edit_graph: false,
            spawned_by: None,
            spawn_depth: me.spawn_depth,
            max_turns: me.max_turns,
            max_turns_before: me.max_turns_before,
            timeout_min: me.timeout_min,
            timeout_min_before: me.timeout_min_before,
            max_turn_wall_min: me.max_turn_wall_min,
            x,
            y,
            ..AgentNode::default()
        };
        self.g.nodes.push(node);
        self.added.push(id);
        self.summary.push(format!("added {name}"));
        Ok(())
    }

    /// `update_agent` (3.2): only the fields given change; `""` puts model and effort back to the
    /// default.
    fn update_agent(&mut self, item: &Item) -> Result<(), String> {
        let id = self.agent(item)?;
        let given = |k: &str| item.given(k).is_some();
        if !["name", "description", "system_prompt", "model", "effort"].iter().any(|k| given(k)) {
            return Err("nothing to change: give at least one field".into());
        }
        if id == self.me.id && (given("description") || given("system_prompt")) {
            return Err("you can't change your own system_prompt or description. Ask the user".into());
        }
        self.may_touch(id)?;
        let name = match item.text("name")? {
            Some(raw) => Some(self.new_name(&raw, Some(id))?),
            None => None,
        };
        let description = item.text("description")?.map(|d| d.trim().to_string());
        if let Some(d) = &description {
            check_line("description", d, MAX_DESCRIPTION)?;
        }
        let system_prompt = item.text("system_prompt")?;
        if let Some(p) = &system_prompt {
            check_prompt(p)?;
        }
        let model = item.text("model")?.map(|m| m.trim().to_string());
        let effort = item.text("effort")?.map(|e| e.trim().to_string());

        let old = self.g.node(id).cloned().expect("resolved above");
        let node = self.g.node_mut(id).expect("resolved above");
        let mut changed = Vec::new();
        let mut set = |field: &'static str, slot: &mut String, value: Option<String>| {
            if let Some(v) = value.filter(|v| v != slot) {
                *slot = v;
                changed.push(field);
            }
        };
        set("name", &mut node.name, name);
        set("description", &mut node.description, description);
        set("system_prompt", &mut node.system_prompt, system_prompt);
        set("model", &mut node.model, model);
        set("effort", &mut node.effort, effort);
        if changed.is_empty() {
            return Ok(());
        }
        let node = node.clone();
        let renamed = if node.name != old.name { format!(" (now {})", node.name) } else { String::new() };
        self.summary.push(format!("{}: {} changed{renamed}", old.name, changed.join(", ")));
        if self.before().node(id).is_some() {
            self.touched.insert(id);
            self.update_notes(&old, &node, &changed);
        }
        Ok(())
    }

    /// When the change reaches the agent (4).
    fn update_notes(&mut self, old: &AgentNode, node: &AgentNode, changed: &[&str]) {
        let state = self.s.nodes.get(&node.id);
        if state.is_some_and(|n| n.status == Status::Running) {
            self.notes.push(format!(
                "{} is working; the new {} applies from its next turn",
                node.name,
                changed.join(", ")
            ));
        }
        // Codex, Antigravity and `claude.cmd` on Windows read the system prompt in a session's
        // first turn only: their next turn starts with what changed (4.1).
        let prompt: Vec<&str> =
            changed.iter().copied().filter(|f| ["name", "description", "system_prompt"].contains(f)).collect();
        let session = old.session_id.is_some() || state.is_some_and(|n| n.session_id.is_some());
        if !prompt.is_empty() && session && (node.runtime != Rt::ClaudeCli || cfg!(windows)) {
            self.notes.push(format!(
                "{} is a {} agent: its session is told the new {} when its next turn starts; the user can also start a new session",
                node.name,
                runtime_word(node.runtime),
                prompt.join(", ")
            ));
        }
        let effort_set = changed.contains(&"effort") && !node.effort.is_empty();
        if effort_set && node.runtime == Rt::Agy && self.g.model_for(node).is_empty() {
            self.notes.push(format!("{}: effort has no effect on an agy agent without a model", node.name));
        }
        // Nothing is passed for a default, so a session may keep the old one; Codex is always
        // given a model.
        let to_default = |f: &str, v: &str| changed.contains(&f) && v.is_empty();
        let model_reset = to_default("model", &node.model) && node.runtime != Rt::CodexCli;
        if session && (model_reset || to_default("effort", &node.effort)) {
            self.notes.push(format!("{}: the running session may keep the old value until a new session", node.name));
        }
    }

    /// Whether agent `id` is busy (4): running, with an open request to or from it, or with
    /// something to handle in its inbox (a reply not read yet included).
    fn busy(&self, id: u64) -> bool {
        let state = self.s.nodes.get(&id);
        state.is_some_and(|n| n.status == Status::Running || n.inbox.iter().any(|item| !item.is_notice()))
            || self.s.requests.values().any(|r| r.open && (r.to == id || r.from == Party::Node(id)))
    }

    /// `archive_agent` (4): not oneself, not a group's leader, nothing at work, nor in what it
    /// made (archiving stops that too).
    fn archive_agent(&mut self, item: &Item) -> Result<(), String> {
        let id = self.agent(item)?;
        if id == self.me.id {
            return Err("you can't archive yourself".into());
        }
        if self.g.node(id).is_some_and(|n| n.archived) {
            return Err("already archived".into());
        }
        self.may_touch(id)?;
        let name = self.name(id);
        if let Some(grp) = self.g.group_of(id).filter(|grp| grp.leader() == Some(id)) {
            return Err(format!(
                "{name} leads the group \"{}\"; archiving it would cut the group off. Ask the user",
                grp.name
            ));
        }
        if self.busy(id) {
            return Err(format!("{name} is working or has open requests. Archive it when it is done, or ask the user"));
        }
        let before = self.before();
        let busy_descendant = before
            .spawned_descendants(id)
            .into_iter()
            .filter(|d| before.node(*d).is_some_and(|n| !n.archived))
            .find(|d| self.busy(*d));
        if let Some(d) = busy_descendant {
            return Err(format!(
                "{name} made {}, which is working or has open requests. Archive it when it is done, or ask the user",
                self.name(d)
            ));
        }
        self.g.node_mut(id).expect("resolved above").archived = true;
        let unread = self.s.nodes.get(&id).map_or(0, |n| n.unread_notices().len());
        if unread > 0 {
            self.notes.push(format!("{name} had {unread} unread notice(s); they were dropped"));
        }
        self.summary.push(format!("archived {name}"));
        if before.node(id).is_some() {
            self.touched.insert(id);
            self.archived.push(id);
        }
        Ok(())
    }

    /// `restore_agent` (4): back at once, with its conversation; within the agent limit.
    fn restore_agent(&mut self, item: &Item) -> Result<(), String> {
        let id = self.agent(item)?;
        if self.g.node(id).is_some_and(|n| !n.archived) {
            return Err("not archived".into());
        }
        self.may_touch(id)?;
        self.room_for_one()?;
        self.g.node_mut(id).expect("resolved above").archived = false;
        let name = self.name(id);
        self.summary.push(format!("restored {name}"));
        if self.before().node(id).is_some() {
            self.touched.insert(id);
        }
        Ok(())
    }

    /// The agents an edge end stands for: the agent, or every member of the group.
    fn agents_of(&self, endpoint: u64) -> Vec<u64> {
        match self.g.group(endpoint) {
            Some(grp) => grp.members.clone(),
            None => vec![endpoint],
        }
    }

    /// `add_edge` and `remove_edge`: both ends, every member of a group end, must be the caller's
    /// to change, and neither the ends nor the edge changed since its `rev`.
    fn edge(&mut self, item: &Item, add: bool) -> Result<(), String> {
        let from = self.endpoint(item, "from")?;
        let to = self.endpoint(item, "to")?;
        if from == to {
            return Err("an agent can't be connected to itself".into());
        }
        let edge = Edge { from, to };
        let shown = format!("{} → {}", self.endpoint_name(from), self.endpoint_name(to));
        for end in [from, to] {
            if self.before().group(end).is_some() {
                self.unchanged_since(&self.endpoint_name(end), |c| c.diff.touches(end))?;
            }
        }
        self.unchanged_since(&shown, |c| c.diff.edge_changes().iter().any(|(e, ..)| *e == edge))?;
        let ends: Vec<u64> = self.agents_of(from).into_iter().chain(self.agents_of(to)).collect();
        self.may_touch_all(&ends)?;
        if add {
            if self.g.edges.contains(&edge) {
                return Err("already connected".into());
            }
            self.g.add_edge(from, to).map_err(|_| "this would make a cycle".to_string())?;
            self.summary.push(format!("connected {shown}"));
            return Ok(());
        }
        if !self.g.edges.contains(&edge) {
            return Err("not connected".into());
        }
        self.g.edges.retain(|e| *e != edge);
        self.summary.push(format!("disconnected {shown}"));
        let (senders, receivers) = (self.agents_of(from), self.agents_of(to));
        let open = self
            .s
            .requests
            .values()
            .filter(|r| r.open && receivers.contains(&r.to))
            .filter(|r| matches!(r.from, Party::Node(f) if senders.contains(&f)))
            .count();
        if open > 0 {
            self.notes.push(format!(
                "{open} open request(s) along {shown} go on and their replies still arrive; new ones can't be sent"
            ));
        }
        Ok(())
    }
}

/// What a call that passed every check will commit.
struct Plan {
    graph: Graph,
    summary: Vec<String>,
    notes: Vec<String>,
    touched: Vec<u64>,
    archived: Vec<u64>,
}

/// Works out `changes` for `caller` on a copy of the graph; nothing in `s` changes.
fn plan(s: &State, caller: u64, rev: u64, changes: &[Value]) -> Result<Plan, String> {
    let me = caller_node(&s.graph, caller, "edit_graph")?.clone();
    if changes.is_empty() || changes.len() > MAX_CHANGES {
        return Err(format!("changes must have 1 to {MAX_CHANGES} items"));
    }
    if rev > s.graph_rev {
        return Err(format!("rev {rev} is newer than the graph (rev {}). Call get_graph again", s.graph_rev));
    }
    if s.graph_history.is_too_old(rev) {
        return Err(format!("rev {rev} is too old. Call get_graph again"));
    }
    // A move is no change (3.3); nor is what the caller did itself, which it knows.
    let since = s
        .graph_history
        .entries()
        .iter()
        .filter(|c| c.rev > rev && !c.movement && c.source.by != ChangeAuthor::Agent(caller))
        .collect();
    let mut edit = Edit {
        s,
        me,
        reach: Reach::new(&s.graph),
        rev,
        since,
        g: s.graph.clone(),
        summary: Vec::new(),
        notes: Vec::new(),
        touched: BTreeSet::new(),
        added: Vec::new(),
        archived: Vec::new(),
    };
    let empty = Map::new();
    for (i, change) in changes.iter().enumerate() {
        let fields = change.as_object().unwrap_or(&empty);
        let op = fields.get("op").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let item = Item { op, fields };
        let result = if change.is_object() { edit.apply(&item) } else { Err("each change must be an object".into()) };
        result.map_err(|reason| format!("changes[{i}] ({}): {reason}. Nothing was changed.", item.label()))?;
    }
    for &id in &edit.added {
        let linked = edit.g.edges.iter().any(|e| e.from == id || e.to == id);
        if !linked && edit.g.node(id).is_some_and(|n| !n.archived) {
            edit.notes.push(format!("{} has no connections yet; add an edge to send it requests", edit.name(id)));
        }
    }
    Ok(Plan {
        graph: edit.g,
        summary: edit.summary,
        notes: edit.notes,
        touched: edit.touched.into_iter().collect(),
        archived: edit.archived,
    })
}

/// `edit_graph` under the state lock: all of `changes` or nothing (3.3). Returns the answer.
pub(super) fn edit_locked(s: &mut State, caller: u64, args: &Value) -> Result<Value, String> {
    caller_node(&s.graph, caller, "edit_graph")?;
    let rev = args["rev"].as_u64().ok_or("rev must be a whole number: the rev get_graph gave you")?;
    let changes = args["changes"].as_array().map(Vec::as_slice).unwrap_or_default();
    let plan = plan(s, caller, rev, changes)?;
    let before = s.graph_rev;
    let next = plan.graph;
    // One commit: the graph, one rev, one history entry, and the new agents' state.
    s.change_graph(ChangeSource::agent(caller), |g| {
        *g = next;
        Ok::<_, std::convert::Infallible>(())
    })
    .unwrap_or_else(|never| match never {});
    for id in &plan.archived {
        if let Some(n) = s.nodes.get_mut(id) {
            n.notices.clear();
        }
    }
    if s.graph_rev != before {
        let rev = s.graph_rev;
        s.remember_graph_edit(caller, rev, &plan.summary, &plan.touched);
    }
    Ok(json!({
        "ok": true,
        "rev": s.graph_rev,
        "applied": changes.len(),
        "summary": plan.summary,
        "notes": plan.notes,
    }))
}

/// `get_graph` under the state lock (3.1). No tokens, sessions, places, costs, logs or requests.
pub(super) fn graph_locked(s: &State, caller: u64, args: &Value) -> Result<Value, String> {
    let g = &s.graph;
    let me = caller_node(g, caller, "get_graph")?;
    let mut full = BTreeSet::new();
    for v in args["agents"].as_array().map(Vec::as_slice).unwrap_or_default() {
        match resolve(g, Some(v))? {
            Target::Agent(id) => full.insert(id),
            Target::Group(id) => {
                let name = g.group(id).map_or("", |x| x.name.as_str());
                return Err(format!("{name} is a group; name its agents"));
            }
        };
    }
    let reach = Reach::new(g);
    let agents: Vec<Value> = g
        .nodes
        .iter()
        .map(|n| {
            let state = s.nodes.get(&n.id);
            let status = state.map(|st| st.status.label()).unwrap_or(if n.archived { "archived" } else { "idle" });
            let permissions: Vec<&str> = [
                ("files", n.allow_shell),
                ("web", n.allow_web),
                ("spawn", n.allow_spawn),
                ("edit_graph", n.allow_edit_graph),
                ("no_sandbox", n.no_sandbox),
            ]
            .into_iter()
            .filter(|(_, on)| *on)
            .map(|(p, _)| p)
            .collect();
            let verdict = may_change(g, &reach, me, n);
            let mut agent = json!({
                "id": n.id,
                "name": n.name,
                "description": n.description,
                "runtime": runtime_word(n.runtime),
                "model": n.model,
                "effort": n.effort,
                "permissions": permissions,
                "group": g.group_of(n.id).map(|x| x.name.clone()),
                "status": status,
                "system_prompt_chars": n.system_prompt.chars().count(),
                "editable": verdict.is_ok(),
            });
            if n.id == caller {
                agent["you"] = json!(true);
            }
            if let Err(why) = verdict {
                agent["why_not"] = json!(why);
            }
            if full.contains(&n.id) {
                agent["system_prompt"] = json!(n.system_prompt);
            }
            agent
        })
        .collect();
    let endpoint = |id: u64| g.group(id).map(|x| x.name.clone()).or_else(|| g.node(id).map(|n| n.name.clone()));
    let groups: Vec<Value> = g
        .groups
        .iter()
        .map(|x| {
            json!({
                "id": x.id,
                "name": x.name,
                "description": x.description,
                "kind": x.kind.label(),
                "leader": x.leader().and_then(|l| g.node(l)).map(|l| l.name.clone()),
                "members": x.members.iter().filter_map(|m| g.node(*m)).map(|m| m.name.clone()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let edges: Vec<Value> = g.edges.iter().map(|e| json!([endpoint(e.from), endpoint(e.to)])).collect();
    let live = g.nodes.iter().filter(|n| !n.archived).count();
    let max = (!g.limits.is_unlimited(LimitKind::Nodes)).then_some(g.limits.max_nodes);
    Ok(json!({
        "rev": s.graph_rev,
        "agents": agents,
        "groups": groups,
        "edges": edges,
        "live_agents": live,
        "max_live_agents": max,
    }))
}

impl AgentRuntime {
    /// `get_graph` (3.1): the graph as the caller may change it.
    pub fn tool_get_graph(&self, caller: u64, args: &Value) -> Result<Value, String> {
        graph_locked(&self.lock(), caller, args)
    }

    /// `edit_graph` (3.2–3.4): applies every change in `args["changes"]`, or none.
    pub fn tool_edit_graph(&self, caller: u64, args: &Value) -> Result<Value, String> {
        let answer = edit_locked(&mut self.lock(), caller, args)?;
        self.bump();
        Ok(answer)
    }
}
