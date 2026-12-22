//! What a model or effort field left empty really uses (`docs/runtime-defaults-spec.md` 3): the
//! value read by the backend, where it was read, and when to ask the backend again.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::Context;

use crate::capabilities::{SeenModel, claude_label, claude_label_or_id, claude_model_text, ran_as};
use crate::client::Backend;
use crate::model::{AgentNode, Graph, Runtime};
use crate::runtime::defaults::{CliDefaults, Origin};
use crate::runtime::health::HealthReport;

use super::{GraphEditor, OverviewTab, Tab};

/// The most often an event asks the same backend again (3.7).
pub const DEFAULTS_RECHECK_GAP: Duration = Duration::from_secs(10);

/// The overview's `기본 모델` card, or an agent's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Project,
    Agent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Model,
    Effort,
}

/// Where the value of a field comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The agent's own pick.
    Agent,
    /// The project's default, in an agent's field.
    Project,
    /// The CLI's own setting, as the backend read it.
    Cli(Origin),
    /// Antigravity's effort, read off the field's own model id (`gemini-4-neon-high` → `high`).
    ModelId(String),
    /// Antigravity's effort in an agent's field without a model of its own, read off the
    /// project's default model id (3.4).
    ProjectModelId(String),
    /// The backend doesn't know it, and the files it couldn't read.
    NotFound(Vec<String>),
    /// No answer from the backend yet, or one from an older backend.
    Waiting,
}

/// What a field shows (3.1, 3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// The text of the closed field (and of the list's empty item).
    pub text: String,
    /// The value in use, a model by its list name; `None` when not known.
    pub value: Option<String>,
    pub from: Source,
    /// Antigravity effort that only follows the model (3.4).
    pub disabled: bool,
    /// The Claude model in use is a fixed version, not an alias (`docs/model-version-spec.md` 3).
    pub pinned: bool,
    /// What the Claude setting in use last ran as on that machine, and when; `None` when not seen.
    pub ran: Option<SeenModel>,
}

impl Shown {
    /// Antigravity effort that can't be picked for this model (3.4).
    pub fn follow_model(self) -> Self {
        Self { text: "모델에 따름".to_string(), disabled: true, ..self }
    }
}

/// `id` by its name in `names` (`opus` → `Opus`), else as it is.
pub fn list_name(names: &[(String, String)], id: &str) -> String {
    names.iter().find(|(v, _)| !v.is_empty() && v == id).map_or_else(|| id.to_string(), |(_, l)| l.clone())
}

/// What a model or effort field shows (3.1, 3.2). An agent's own pick wins, then (in an agent's
/// field) the project's default, then what `cli` read; the card only looks at `cli`. `names` is
/// the runtime's model list (empty while it loads). `seen`: what each Claude setting last ran as
/// on that machine (`docs/model-version-spec.md` 3), which gives Claude's models their version;
/// the other CLIs' names have theirs, and their texts differ only through what was read (the
/// Codex model is the app's).
#[allow(clippy::too_many_arguments)]
pub fn shown_default(
    scope: Scope,
    runtime: Runtime,
    node_value: &str,
    graph_value: &str,
    cli: Option<&CliDefaults>,
    field: Field,
    names: &[(String, String)],
    seen: &[SeenModel],
) -> Shown {
    let claude = (runtime, field) == (Runtime::ClaudeCli, Field::Model);
    let seen = if claude { seen } else { &[] };
    let name = |v: &str| match field {
        Field::Model if claude => claude_model_text(v, names, seen),
        Field::Model => list_name(names, v),
        Field::Effort => v.to_string(),
    };
    let shown = |text: String, value: Option<String>, from: Source| Shown {
        text,
        value,
        from,
        disabled: false,
        pinned: false,
        ran: None,
    };
    // Of the setting `v`, which `value` names.
    let set = |v: &str, text: String, value: String, from: Source| Shown {
        pinned: claude && claude_label(v).is_some(),
        ran: ran_as(seen, v).cloned(),
        ..shown(text, Some(value), from)
    };
    let (node, graph) = (node_value.trim(), graph_value.trim());
    if scope == Scope::Agent && !node.is_empty() {
        let v = name(node);
        return set(node, v.clone(), v, Source::Agent);
    }
    if scope == Scope::Agent && !graph.is_empty() {
        let v = name(graph);
        let text = match field {
            Field::Model => format!("기본값 · {v}"),
            Field::Effort => format!("기본 · {v}"),
        };
        return set(graph, text, v, Source::Project);
    }
    let Some(cli) = cli else {
        // Waiting, or an older backend: the texts from before (3.6).
        let text = match (scope, field) {
            (Scope::Project, Field::Model) => "CLI 기본값",
            (Scope::Agent, Field::Model) => "기본값",
            (_, Field::Effort) => "기본 강도",
        };
        return shown(text.to_string(), None, Source::Waiting);
    };
    let found = match field {
        Field::Model => cli.model.as_ref(),
        Field::Effort => cli.effort.as_ref(),
    };
    match found {
        Some(f) => {
            let v = name(&f.value);
            let text = match (scope, field) {
                (Scope::Project, Field::Model) if f.from == Origin::App => format!("앱 기본값 · {v}"),
                (Scope::Project, Field::Model) => format!("CLI 설정 · {v}"),
                (Scope::Agent, Field::Model) => format!("기본값 · {v}"),
                (_, Field::Effort) => format!("기본 · {v}"),
            };
            set(&f.value, text, v, Source::Cli(f.from.clone()))
        }
        None => {
            // No model in the CLI's settings: what the CLI's own default last ran as.
            let ran = ran_as(seen, "").cloned();
            let value = ran.as_ref().map(|r| claude_label_or_id(&r.id));
            let text = match (scope, field, &value) {
                (Scope::Project, Field::Model, Some(v)) => format!("CLI가 정함 · {v}"),
                (Scope::Agent, Field::Model, Some(v)) => format!("기본값 · {v}"),
                (Scope::Project, Field::Model, None) => "CLI가 정함".to_string(),
                (Scope::Agent, Field::Model, None) => "기본값 · CLI가 정함".to_string(),
                (_, Field::Effort, _) => "기본 강도".to_string(),
            };
            Shown { ran, ..shown(text, value, Source::NotFound(cli.problems.clone())) }
        }
    }
}

/// Why Antigravity's effort can't be picked (3.3).
pub const AGY_EFFORT_REASON: &str =
    "Antigravity는 모델 이름으로 강도를 정해요. 강도가 나뉜 모델을 고르면 강도도 고를 수 있어요";

/// The end of a `problems` line about an effort value the app doesn't know: such lines only
/// concern the effort (the app doesn't check model values).
const UNKNOWN_VALUE: &str = "값을 앱이 몰라요";

/// The `problems` line a field's tooltip shows (3.3): the first one; the model's skips the lines
/// about unknown effort values. `None`: none left.
pub fn field_problem(problems: &[String], field: Field) -> Option<&str> {
    problems.iter().map(String::as_str).find(|p| field == Field::Effort || !p.ends_with(UNKNOWN_VALUE))
}

/// Where a field's value comes from, in one line (3.3): the closed field's tooltip, the second
/// line of the list's empty item, and a disabled field's reason. `machine`: `None` on this PC.
pub fn source_text(machine: Option<&str>, runtime: Runtime, field: Field, shown: &Shown) -> Option<String> {
    let m = machine.unwrap_or("이 PC");
    if shown.disabled {
        return Some(AGY_EFFORT_REASON.to_string());
    }
    Some(match &shown.from {
        Source::Agent | Source::Waiting => return None,
        Source::ModelId(id) => format!("모델 이름 {id}에 들어 있는 강도예요"),
        Source::ProjectModelId(id) => format!("개요 설정의 기본 모델 {id}에 들어 있는 강도예요"),
        Source::Project => match field {
            Field::Model => "개요 설정의 기본 모델에서 정했어요".to_string(),
            Field::Effort => "개요 설정의 기본 강도에서 정했어요".to_string(),
        },
        Source::Cli(Origin::File { path, key }) => format!("{m}의 {path}에 있는 \"{key}\" 값이에요"),
        Source::Cli(Origin::Env { name }) => format!("{m}에서 백엔드의 환경 변수 {name} 값이에요"),
        Source::Cli(Origin::App) => {
            "모델을 비워 두면 앱이 이 모델을 넘겨요. Codex 설정의 model은 쓰지 않아요".to_string()
        }
        Source::Cli(Origin::Unknown) => format!("{m}의 CLI 설정에서 읽었어요"),
        // Antigravity's effort that can still be picked: no tooltip, as before.
        Source::NotFound(_) if (field, runtime) == (Field::Effort, Runtime::Agy) => return None,
        Source::NotFound(problems) => match (field_problem(problems, field), field, runtime) {
            (Some(problem), ..) => format!("{m}의 {problem}"),
            (None, Field::Model, Runtime::ClaudeCli) => format!("{m}의 Claude 설정에 모델이 없어서 계정 기본값을 써요"),
            (None, Field::Model, Runtime::Agy) => "Antigravity는 기본 모델을 알려 주지 않아요".to_string(),
            (None, Field::Effort, Runtime::ClaudeCli | Runtime::CodexCli) => {
                format!("{m}의 {} 설정에 강도가 없어서 모델 기본값을 써요", runtime.label())
            }
            (None, Field::Model, Runtime::CodexCli) | (None, Field::Effort, Runtime::Agy) => return None,
        },
    })
}

/// The Antigravity effort field (3.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgyEffort {
    /// These efforts can be picked; `suffix`, the effort at the end of the model in use, with
    /// where that id is set ([`Source::ModelId`] or [`Source::ProjectModelId`]).
    Choose { efforts: Vec<&'static str>, suffix: Option<(&'static str, Source)> },
    /// `모델에 따름`: the model in use has no effort variants, or there is none.
    Disabled,
}

impl AgyEffort {
    /// What the field shows (3.2, 3.4): `shown` (from [`shown_default`]), `기본 · {suffix}` when
    /// the model in use ends with an effort, or `모델에 따름`.
    pub fn shown(&self, shown: Shown) -> Shown {
        match self {
            Self::Disabled => shown.follow_model(),
            Self::Choose { suffix: Some((s, from)), .. } => Shown {
                text: format!("기본 · {s}"),
                value: Some(s.to_string()),
                from: from.clone(),
                disabled: false,
                ..shown
            },
            Self::Choose { suffix: None, .. } => shown,
        }
    }

    /// The efforts the list offers.
    pub fn efforts(self) -> Vec<&'static str> {
        match self {
            Self::Choose { efforts, .. } => efforts,
            Self::Disabled => Vec::new(),
        }
    }
}

/// Antigravity's effort field (3.4). `model`: the field's own model (an agent's, or the card's
/// project default); `project_model`: the project default, used by an agent that has none (its
/// efforts are listed, and an effort at the end of its id is what the agent runs with).
/// `known`: the model list, `None` while it loads.
pub fn agy_effort(scope: Scope, model: &str, project_model: &str, known: Option<&[(String, String)]>) -> AgyEffort {
    let model = model.trim();
    let real = if scope == Scope::Agent && model.is_empty() { project_model.trim() } else { model };
    if real.is_empty() {
        return AgyEffort::Disabled;
    }
    let Some(known) = known else {
        // Still loading: as before, without splitting the id.
        return AgyEffort::Choose { efforts: super::sidebar::loading_efforts(Runtime::Agy, model), suffix: None };
    };
    let families = crate::capabilities::agy_families(known);
    let (base, real_suffix) = super::model_lists::agy_current(known, real);
    let efforts = families.iter().find(|f| f.base == base).map(|f| f.efforts.clone()).unwrap_or_default();
    if real_suffix.is_none() && efforts.is_empty() {
        return AgyEffort::Disabled;
    }
    // `real` is the field's own model unless that is empty (then this is an agent's field).
    let from = if model.is_empty() { Source::ProjectModelId } else { Source::ModelId };
    AgyEffort::Choose { efforts, suffix: real_suffix.map(|s| (s, from(real.to_string()))) }
}

/// The text of a canvas card's model (3.5): on the card, then in its tooltip, which also says when
/// it is the default and when it is a fixed version (`docs/model-version-spec.md` 4.2).
pub fn canvas_model_text(runtime: Runtime, shown: &Shown) -> (String, String) {
    match &shown.value {
        Some(v) => {
            let card = format!("{} · {v}", runtime.label());
            let tip = match (shown.from != Source::Agent, shown.pinned) {
                (false, false) => card.clone(),
                (true, false) => format!("{card} (기본값)"),
                (false, true) => format!("{card} (고정)"),
                (true, true) => format!("{card} (기본값, 고정)"),
            };
            (card, tip)
        }
        None => (runtime.label().to_string(), runtime.label().to_string()),
    }
}

/// The defaults of a CLI on the machine, for the card.
pub fn runtime_defaults(report: Option<&HealthReport>, runtime: Runtime) -> Option<&CliDefaults> {
    report?.runtimes.iter().find(|h| h.runtime == runtime)?.defaults.as_ref()
}

/// The defaults of node `node_id` of graph `graph_id`, in its working folder, whatever runtime
/// they were read for (the app uses [`node_defaults_now`]).
#[cfg(test)]
pub fn node_defaults<'a>(report: Option<&'a HealthReport>, graph_id: &str, node_id: u64) -> Option<&'a CliDefaults> {
    report?.workdirs.iter().find(|w| w.graph_id == graph_id && w.node_id == node_id)?.defaults.as_ref()
}

/// The graph and its agents' runtimes a health answer's node defaults were read for.
pub type AskedRuntimes = (String, HashMap<u64, Runtime>);

/// The defaults of a node in a health answer (3.5), only when the answer was for the runtime the
/// node has now. A node the answer doesn't have yet, or whose runtime changed since, waits
/// (`None`), so it never shows the defaults of another CLI.
///
/// The answer says which runtime it read them for: the app's graph has an edit as soon as it is
/// made, the backend's only once it is sent, so an answer can still be for the old runtime when
/// the app asked with the new one. An older backend doesn't say: then `asked`, the runtimes the
/// app had when it asked, decides.
pub fn node_defaults_now<'a>(
    report: Option<&'a HealthReport>,
    asked: &AskedRuntimes,
    graph_id: &str,
    node_id: u64,
    runtime: Runtime,
) -> Option<&'a CliDefaults> {
    let w = report?.workdirs.iter().find(|w| w.graph_id == graph_id && w.node_id == node_id)?;
    let read_for = match w.runtime {
        Some(r) => r,
        None if asked.0 == graph_id => *asked.1.get(&node_id)?,
        None => return None,
    };
    if read_for != runtime {
        return None;
    }
    w.defaults.as_ref()
}

/// Whether an event may ask for health again (3.7): not while a check runs, not during the wait
/// after a failure, and at most every [`DEFAULTS_RECHECK_GAP`] (`last_ask`: of this backend).
pub fn defaults_recheck_due(loading: bool, retry_at: Option<Instant>, last_ask: Option<Instant>, now: Instant) -> bool {
    !loading
        && retry_at.is_none_or(|t| now >= t)
        && last_ask.is_none_or(|t| now.saturating_duration_since(t) >= DEFAULTS_RECHECK_GAP)
}

/// Whether to ask now (3.7), for an `event` or the one kept from before (`kept`), when the ask is
/// `due` ([`defaults_recheck_due`]). An event that can't ask yet isn't lost: one ask is kept, and
/// made once it is due, however many events came meanwhile.
pub fn defaults_ask_now(kept: &mut bool, event: bool, due: bool) -> bool {
    let want = event || *kept;
    *kept = want && !due;
    want && due
}

/// [`defaults_ask_now`] with the mark the editor keeps (`defaults_ask_kept`): the backend
/// (`backend_key`) the kept ask is for, one mark however many events. A mark for another backend
/// isn't asked of this one; `reset_health` sets it to `None`.
pub fn defaults_ask_step(mark: &mut Option<String>, key: &str, event: bool, due: bool) -> bool {
    let mut kept = mark.as_deref() == Some(key);
    let ask = defaults_ask_now(&mut kept, event, due);
    *mark = kept.then(|| key.to_string());
    ask
}

/// What an edit sent to the backend changed that the defaults depend on (3.7): an agent added,
/// an agent's runtime, an agent's or the project's working folder.
pub fn edit_asks_defaults(before: &Graph, after: &Graph) -> bool {
    if before.workspace.trim() != after.workspace.trim() {
        return true;
    }
    let old: HashMap<u64, (&str, Runtime)> =
        before.nodes.iter().map(|n| (n.id, (n.workdir.trim(), n.runtime))).collect();
    after.nodes.iter().any(|n| old.get(&n.id).is_none_or(|w| *w != (n.workdir.trim(), n.runtime)))
}

/// The settings on screen, whose opening asks for health again (3.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsView {
    Overview,
    Agent(u64),
}

impl GraphEditor {
    /// The defaults of `node`, from the last health answer of this backend. `None` until it has
    /// the node, from an older backend, and when the node's runtime changed since it was asked.
    pub(super) fn node_cli_defaults(&self, node: &AgentNode) -> Option<&CliDefaults> {
        node_defaults_now(self.health.as_ref(), &self.health_runtimes, &self.active_graph_id, node.id, node.runtime)
    }

    /// The model `node` is set to run with, for its canvas card and its usage row.
    pub(super) fn node_model_shown(&self, node: &AgentNode) -> Shown {
        let rt = node.runtime;
        shown_default(
            Scope::Agent,
            rt,
            &node.model,
            self.graph.default_models.get(&rt).map_or("", |m| m.as_str()),
            self.node_cli_defaults(node),
            Field::Model,
            &self.model_names(rt),
            self.claude_models().unwrap_or_default(),
        )
    }

    /// A graph opened after the shown health answer was asked: the backend read its agents with
    /// the runtimes the graph was just loaded with, so those are what the answer is for.
    pub(super) fn note_graph_loaded(&mut self) {
        if self.health_runtimes.0 != self.active_graph_id {
            let runtimes = self.graph.nodes.iter().map(|n| (n.id, n.runtime)).collect();
            self.health_runtimes = (self.active_graph_id.clone(), runtimes);
        }
    }

    /// The name tooltips start with: `None` on this PC, else the machine's.
    pub(super) fn source_machine(&self) -> Option<String> {
        self.machine(&self.active_machine).filter(|m| !m.is_local()).map(|m| m.label().to_string())
    }

    /// `rt`'s model list as (id, name), empty while it loads.
    pub(super) fn model_names(&self, rt: Runtime) -> Vec<(String, String)> {
        self.model_options_ready(rt).unwrap_or_default()
    }

    fn settings_view(&self) -> Option<SettingsView> {
        if !self.multi.is_empty() {
            return None;
        }
        match self.selected {
            Some(id) if self.tab == Tab::Settings && self.graph.node(id).is_some() => Some(SettingsView::Agent(id)),
            Some(_) => None,
            None => (self.overview_tab == OverviewTab::Settings).then_some(SettingsView::Overview),
        }
    }

    /// Asks the backend for health again after an event (3.7), if [`defaults_recheck_due`]; else
    /// keeps the ask for when it is.
    pub(super) fn recheck_defaults(&mut self, cx: &mut Context<Self>) {
        self.ask_defaults(true, cx);
    }

    /// Makes the ask an event kept (3.7) once it is due. Called at every redraw and about once a
    /// second, so it goes out without one.
    pub(super) fn ask_kept_defaults(&mut self, cx: &mut Context<Self>) {
        if self.defaults_ask_kept.is_some() {
            self.ask_defaults(false, cx);
        }
    }

    fn ask_defaults(&mut self, event: bool, cx: &mut Context<Self>) {
        if self.backend().is_none() {
            self.defaults_ask_kept = None;
            return;
        }
        let now = Instant::now();
        let key = self.backend_key();
        let last = self.defaults_asked.as_ref().filter(|(k, _)| *k == key).map(|(_, at)| *at);
        let due = defaults_recheck_due(self.health_loading, self.health_retry_at, last, now);
        // An ask kept for another backend doesn't go to this one (`reset_health` drops it too).
        if defaults_ask_step(&mut self.defaults_ask_kept, &key, event, due) {
            self.defaults_asked = Some((key, now));
            self.ask_health(cx, Backend::health);
        }
    }

    /// Called every frame: the window came back to the front, settings were opened, or an edit
    /// added an agent or changed a working folder.
    pub(super) fn watch_defaults_events(&mut self, came_back: bool, cx: &mut Context<Self>) {
        let view = self.settings_view();
        let opened = view.is_some() && view != self.defaults_view;
        self.defaults_view = view;
        let edited = std::mem::take(&mut self.defaults_edit_pending);
        if came_back || opened || edited {
            self.recheck_defaults(cx);
        } else {
            self.ask_kept_defaults(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::defaults::Found;
    use crate::runtime::health::{RuntimeHealth, WorkdirHealth};

    fn seen(asked: &str, id: &str, ms: i64) -> SeenModel {
        SeenModel { asked: asked.into(), id: id.into(), ms }
    }

    /// As when no model was seen to run (or the backend is older): most of these tests.
    fn shown_default(
        scope: Scope,
        runtime: Runtime,
        node_value: &str,
        graph_value: &str,
        cli: Option<&CliDefaults>,
        field: Field,
        names: &[(String, String)],
    ) -> Shown {
        super::shown_default(scope, runtime, node_value, graph_value, cli, field, names, &[])
    }

    fn shown_from(from: Source) -> Shown {
        Shown { text: String::new(), value: None, from, disabled: false, pinned: false, ran: None }
    }

    fn claude_names() -> Vec<(String, String)> {
        Runtime::ClaudeCli.model_options()
    }

    fn codex_names() -> Vec<(String, String)> {
        vec![("".into(), "기본값".into()), ("gpt-6.1-sol".into(), "GPT-6.1 Sol".into())]
    }

    fn cli(model: Option<Found>, effort: Option<Found>) -> CliDefaults {
        CliDefaults { model, effort, problems: vec![] }
    }

    fn file(value: &str, path: &str, key: &str) -> Found {
        Found::new(value, Origin::File { path: path.into(), key: key.into() })
    }

    fn agy_known() -> Vec<(String, String)> {
        [
            ("", "기본값"),
            ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("gemini-4-flash", "Gemini 4 Flash"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
    }

    /// Every cell of the table in 3.2.
    #[test]
    fn rd_t7_shown_default_gives_every_text_of_the_table() {
        use Field::{Effort, Model};
        use Runtime::{Agy, ClaudeCli as Claude, CodexCli as Codex};
        use Scope::{Agent, Project};
        let names = claude_names();
        let claude = cli(
            Some(file("opus", "~/.claude/settings.json", "model")),
            Some(file("xhigh", "~/.claude/settings.json", "effortLevel")),
        );
        let codex = cli(
            Some(Found::new("gpt-6.1-sol", Origin::App)),
            Some(file("xhigh", "~/.codex/config.toml", "model_reasoning_effort")),
        );
        let unknown = cli(None, None);
        let text = |scope, rt, c: &CliDefaults, field, names: &[(String, String)]| {
            shown_default(scope, rt, "", "", Some(c), field, names).text
        };
        // Card, model.
        assert_eq!(text(Project, Claude, &claude, Model, &names), "CLI 설정 · Opus");
        assert_eq!(text(Project, Claude, &unknown, Model, &names), "CLI가 정함");
        // Codex's app default by its list name, the id when the list doesn't have it (or isn't there).
        let codex_names = codex_names();
        assert_eq!(text(Project, Codex, &codex, Model, &codex_names), "앱 기본값 · GPT-6.1 Sol");
        assert_eq!(text(Project, Codex, &codex, Model, &[]), "앱 기본값 · gpt-6.1-sol");
        assert_eq!(text(Project, Agy, &unknown, Model, &agy_known()), "CLI가 정함");
        // Card, effort.
        assert_eq!(text(Project, Claude, &claude, Effort, &names), "기본 · xhigh");
        assert_eq!(text(Project, Codex, &codex, Effort, &[]), "기본 · xhigh");
        assert_eq!(text(Project, Claude, &unknown, Effort, &names), "기본 강도");
        assert_eq!(text(Project, Codex, &unknown, Effort, &[]), "기본 강도");
        // Antigravity effort: as before while it can be picked, else `모델에 따름`.
        let agy = shown_default(Project, Agy, "", "", Some(&unknown), Effort, &[]);
        assert_eq!(agy.text, "기본 강도");
        assert_eq!(agy.follow_model().text, "모델에 따름");
        // Agent, model: every runtime.
        assert_eq!(text(Agent, Claude, &claude, Model, &names), "기본값 · Opus");
        assert_eq!(text(Agent, Codex, &codex, Model, &codex_names), "기본값 · GPT-6.1 Sol");
        assert_eq!(text(Agent, Codex, &codex, Model, &[]), "기본값 · gpt-6.1-sol");
        for rt in Runtime::ALL {
            assert_eq!(text(Agent, rt, &unknown, Model, &[]), "기본값 · CLI가 정함");
        }
        // Agent, effort.
        assert_eq!(text(Agent, Claude, &claude, Effort, &names), "기본 · xhigh");
        assert_eq!(text(Agent, Codex, &codex, Effort, &[]), "기본 · xhigh");
        assert_eq!(text(Agent, Claude, &unknown, Effort, &names), "기본 강도");
        let agy = shown_default(Agent, Agy, "", "", Some(&unknown), Effort, &[]);
        assert_eq!((agy.text.as_str(), agy.clone().follow_model().text.as_str()), ("기본 강도", "모델에 따름"));
        // The project's default comes first in an agent's field, by its list name.
        let project = shown_default(Agent, Claude, "", "sonnet", Some(&claude), Model, &names);
        assert_eq!((project.text.as_str(), project.from), ("기본값 · Sonnet", Source::Project));
        assert_eq!(shown_default(Agent, Claude, "", "high", Some(&claude), Effort, &names).text, "기본 · high");
        let agy = shown_default(Agent, Agy, "", "gemini-4-neon-high", Some(&unknown), Model, &agy_known());
        assert_eq!(agy.text, "기본값 · Gemini 4 Neon (High)");
        // The card only looks at the CLI.
        assert_eq!(
            shown_default(Project, Claude, "haiku", "sonnet", Some(&claude), Model, &names).text,
            "CLI 설정 · Opus"
        );
        // A model not in the list: by its version when its name can be read, else its id.
        let fixed = cli(Some(file("claude-opus-9", "~/.claude/settings.json", "model")), None);
        assert_eq!(text(Project, Claude, &fixed, Model, &names), "CLI 설정 · Opus 9");
        let custom = cli(Some(file("my-proxy/model", "~/.claude/settings.json", "model")), None);
        assert_eq!(text(Project, Claude, &custom, Model, &names), "CLI 설정 · my-proxy/model");
        // Waiting or an older backend: the texts from before.
        for (scope, field, want) in [
            (Project, Model, "CLI 기본값"),
            (Project, Effort, "기본 강도"),
            (Agent, Model, "기본값"),
            (Agent, Effort, "기본 강도"),
        ] {
            let s = shown_default(scope, Claude, "", "", None, field, &names);
            assert_eq!((s.text.as_str(), s.from), (want, Source::Waiting));
        }
    }

    #[test]
    fn rd_t21_source_text_gives_every_line_of_the_table() {
        use Field::{Effort, Model};
        use Runtime::{Agy, ClaudeCli as Claude, CodexCli as Codex};
        let at = shown_from;
        let file = Source::Cli(Origin::File { path: "~/.claude/settings.json".into(), key: "model".into() });
        for (machine, m) in [(None, "이 PC"), (Some("서버"), "서버")] {
            let src = |rt, field, from: Source| source_text(machine, rt, field, &at(from));
            assert_eq!(src(Claude, Model, Source::Project).unwrap(), "개요 설정의 기본 모델에서 정했어요");
            assert_eq!(src(Claude, Effort, Source::Project).unwrap(), "개요 설정의 기본 강도에서 정했어요");
            assert_eq!(
                src(Claude, Model, file.clone()).unwrap(),
                format!("{m}의 ~/.claude/settings.json에 있는 \"model\" 값이에요")
            );
            let env = Source::Cli(Origin::Env { name: "ANTHROPIC_MODEL".into() });
            assert_eq!(
                src(Claude, Model, env).unwrap(),
                format!("{m}에서 백엔드의 환경 변수 ANTHROPIC_MODEL 값이에요")
            );
            assert_eq!(
                src(Codex, Model, Source::Cli(Origin::App)).unwrap(),
                "모델을 비워 두면 앱이 이 모델을 넘겨요. Codex 설정의 model은 쓰지 않아요"
            );
            assert_eq!(
                src(Claude, Model, Source::Cli(Origin::Unknown)).unwrap(),
                format!("{m}의 CLI 설정에서 읽었어요")
            );
            let none = Source::NotFound(vec![]);
            assert_eq!(
                src(Claude, Model, none.clone()).unwrap(),
                format!("{m}의 Claude 설정에 모델이 없어서 계정 기본값을 써요")
            );
            assert_eq!(src(Agy, Model, none.clone()).unwrap(), "Antigravity는 기본 모델을 알려 주지 않아요");
            assert_eq!(
                src(Claude, Effort, none.clone()).unwrap(),
                format!("{m}의 Claude 설정에 강도가 없어서 모델 기본값을 써요")
            );
            assert_eq!(
                src(Codex, Effort, none.clone()).unwrap(),
                format!("{m}의 Codex 설정에 강도가 없어서 모델 기본값을 써요")
            );
            let broken = Source::NotFound(vec!["~/.claude/settings.json: 형식이 잘못됐어요 (3:5)".into()]);
            assert_eq!(
                src(Claude, Model, broken.clone()).unwrap(),
                format!("{m}의 ~/.claude/settings.json: 형식이 잘못됐어요 (3:5)")
            );
            assert_eq!(
                src(Claude, Effort, broken).unwrap(),
                format!("{m}의 ~/.claude/settings.json: 형식이 잘못됐어요 (3:5)")
            );
            // Antigravity's effort that can be picked but isn't known: no tooltip, problems or not.
            assert_eq!(src(Agy, Effort, Source::NotFound(vec![])), None);
            assert_eq!(src(Agy, Effort, Source::NotFound(vec!["x: 형식이 잘못됐어요".into()])), None);
            assert_eq!(
                src(Agy, Effort, Source::ModelId("gemini-4-neon-high".into())).unwrap(),
                "모델 이름 gemini-4-neon-high에 들어 있는 강도예요"
            );
            assert_eq!(
                src(Agy, Effort, Source::ProjectModelId("gemini-4-neon-high".into())).unwrap(),
                "개요 설정의 기본 모델 gemini-4-neon-high에 들어 있는 강도예요"
            );
            let disabled = at(Source::NotFound(vec![])).follow_model();
            assert_eq!(source_text(machine, Agy, Effort, &disabled).unwrap(), AGY_EFFORT_REASON);
            // An older backend, not known yet: no tooltip, as before. Nor for an agent's own pick.
            assert_eq!(src(Claude, Model, Source::Waiting), None);
            assert_eq!(src(Claude, Effort, Source::Waiting), None);
            assert_eq!(src(Claude, Model, Source::Agent), None);
        }
        assert_eq!(
            AGY_EFFORT_REASON,
            "Antigravity는 모델 이름으로 강도를 정해요. 강도가 나뉜 모델을 고르면 강도도 고를 수 있어요"
        );
    }

    #[test]
    fn rd_t15_recheck_waits_for_a_check_a_failure_and_ten_seconds() {
        let now = Instant::now();
        let s = Duration::from_secs;
        assert!(defaults_recheck_due(false, None, None, now));
        assert!(!defaults_recheck_due(true, None, None, now), "a check is running");
        assert!(!defaults_recheck_due(false, Some(now + s(30)), None, now), "waiting after a failure");
        assert!(defaults_recheck_due(false, Some(now), None, now), "the wait is over");
        assert!(!defaults_recheck_due(false, None, Some(now), now + s(9)), "asked 9 seconds ago");
        assert!(defaults_recheck_due(false, None, Some(now), now + s(10)));
        // `reset_health` forgets the last ask (and the failure), so the next event asks at once.
        let (retry_at, last_ask): (Option<Instant>, Option<Instant>) = (None, None);
        assert!(defaults_recheck_due(false, retry_at, last_ask, now + s(1)));
    }

    /// The backend is down: each ask fails and is retried only after `HEALTH_BACKOFF`. Blocked
    /// events are kept, but as one ask.
    #[test]
    fn rd_t23_sixty_events_with_the_backend_down_ask_at_most_three_times() {
        let start = Instant::now();
        let (mut retry_at, mut last_ask, mut asks, mut kept) = (None, None, 0, false);
        for i in 0..60 {
            let now = start + Duration::from_secs(i);
            if defaults_ask_now(&mut kept, true, defaults_recheck_due(false, retry_at, last_ask, now)) {
                asks += 1;
                last_ask = Some(now);
                // The answer: a failure, then the wait before the next try.
                retry_at = Some(now + super::super::health_ui::HEALTH_BACKOFF);
            }
        }
        assert!(asks <= 3, "{asks} asks");
        assert!(asks >= 1);
    }

    /// The editor's state for asking again (3.7): the mark (`defaults_ask_kept`), the last ask of
    /// this backend (`defaults_asked`), and the seconds asks were made at.
    #[derive(Default)]
    struct Asking {
        mark: Option<String>,
        last: Option<Instant>,
        asks: Vec<u64>,
    }

    impl Asking {
        /// Second `t`: an `event` or a tick (a redraw, or the once-a-second check), while a check
        /// runs (`loading`) or until `retry_at`.
        fn at(&mut self, start: Instant, t: u64, event: bool, loading: bool, retry_at: Option<Instant>) {
            let now = start + Duration::from_secs(t);
            let due = defaults_recheck_due(loading, retry_at, self.last, now);
            if defaults_ask_step(&mut self.mark, "local", event, due) {
                self.asks.push(t);
                self.last = Some(now);
            }
        }
    }

    /// 15a (3.7 `걸린 사건은 버리지 않아요`): events held back leave one mark, and one ask is made
    /// when the hold ends: the 10 seconds pass, the running check ends, or the wait after a failure
    /// does. `reset_health` clears the mark.
    #[test]
    fn rd_t15a_held_back_events_leave_one_mark_and_ask_once() {
        let start = Instant::now();
        let mark = || Some("local".to_string());

        // Three events within 10 s of an ask: no ask, one mark; one ask once the 10 s are over.
        let mut s = Asking::default();
        s.at(start, 0, true, false, None);
        for t in 1..10 {
            s.at(start, t, [2, 4, 6].contains(&t), false, None);
            assert_eq!(s.asks, [0], "second {t}");
            assert_eq!(s.mark, if t >= 2 { mark() } else { None }, "second {t}");
        }
        for t in 10..40 {
            s.at(start, t, false, false, None);
        }
        assert_eq!((s.asks.as_slice(), &s.mark), (&[0, 10][..], &None), "one ask for the three");

        // An event while a check runs: asked once, after its answer.
        let mut s = Asking::default();
        for t in 0..20 {
            let loading = (0..5).contains(&t);
            s.at(start, t, t == 2, loading, None);
            assert_eq!(s.mark, if (2..5).contains(&t) { mark() } else { None }, "second {t}");
        }
        assert_eq!(s.asks, [5]);

        // And during the wait after a failure: asked once when it ends.
        let mut s = Asking::default();
        let retry_at = Some(start + Duration::from_secs(30));
        for t in 0..40 {
            s.at(start, t, t == 1 || t == 20, false, retry_at);
        }
        assert_eq!(s.asks, [30]);

        // `reset_health` clears the mark (health_ui.rs): nothing is asked for it afterwards.
        let mut s = Asking::default();
        s.at(start, 0, true, false, None);
        s.at(start, 3, true, false, None);
        assert_eq!(s.mark, mark());
        s.mark = None;
        s.last = None;
        for t in 4..30 {
            s.at(start, t, false, false, None);
        }
        assert_eq!((s.asks.as_slice(), &s.mark), (&[0][..], &None));
        // A mark kept for another backend isn't asked of this one, and goes.
        let mut other = Some("ssh:a:22".to_string());
        assert!(!defaults_ask_step(&mut other, "local", false, true));
        assert_eq!(other, None);

        // Without events nothing is kept, and a kept ask is made once.
        let mut kept = true;
        assert!(!defaults_ask_now(&mut kept, false, false) && kept, "still held back");
        assert!(defaults_ask_now(&mut kept, false, true) && !kept);
        assert!(!defaults_ask_now(&mut kept, false, true), "made once");
    }

    #[test]
    fn rd_t16_antigravity_effort_follows_the_model() {
        use Scope::{Agent, Project};
        let known = agy_known();
        let k = Some(known.as_slice());
        // No model at all: disabled, even while the list loads (an empty model has no effort).
        assert_eq!(agy_effort(Agent, "", "", k), AgyEffort::Disabled);
        assert_eq!(agy_effort(Project, "", "", k), AgyEffort::Disabled);
        assert_eq!(agy_effort(Agent, "", "", None), AgyEffort::Disabled);
        assert_eq!(agy_effort(Project, "", "", None), AgyEffort::Disabled);
        // A model without effort variants.
        assert_eq!(agy_effort(Agent, "gemini-4-flash", "", k), AgyEffort::Disabled);
        assert_eq!(agy_effort(Agent, "", "gemini-4-flash", k), AgyEffort::Disabled);
        assert_eq!(agy_effort(Project, "gemini-4-flash", "", k), AgyEffort::Disabled);
        // A model, and the list still loading: enabled, as before.
        assert_eq!(agy_effort(Agent, "gemini-4-flash", "", None), AgyEffort::Choose { efforts: vec![], suffix: None });
        assert!(matches!(agy_effort(Agent, "", "gemini-4-flash", None), AgyEffort::Choose { .. }));
        // The agent's own model with variants.
        let id = |s: &str| Source::ModelId(s.into());
        assert_eq!(
            agy_effort(Agent, "gemini-4-neon-high", "", k),
            AgyEffort::Choose { efforts: vec!["low", "high"], suffix: Some(("high", id("gemini-4-neon-high"))) }
        );
        // No model of its own: only the efforts of the project default's family (and its effort, 15b).
        assert!(matches!(
            agy_effort(Agent, "", "gemini-4-neon-high", k),
            AgyEffort::Choose { efforts, suffix: Some(("high", Source::ProjectModelId(_))) } if efforts == ["low", "high"]
        ));
        // The card: the project default, as its own model.
        assert_eq!(
            agy_effort(Project, "gemini-4-neon-low", "gemini-4-neon-low", k),
            AgyEffort::Choose { efforts: vec!["low", "high"], suffix: Some(("low", id("gemini-4-neon-low"))) }
        );
    }

    /// 15b (3.2–3.4, qa advice c): an Antigravity agent without a model of its own, and a project
    /// default model id ending with an effort, shows that effort, with where it comes from.
    #[test]
    fn rd_t15b_an_agent_on_a_project_model_with_an_effort_shows_it() {
        use Scope::{Agent, Project};
        let known = agy_known();
        let k = Some(known.as_slice());
        let none = cli(None, None);
        // What `model_effort_dropdowns` shows in an agent's effort field.
        let field = |scope, model: &str, project_model: &str, node_effort: &str, graph_effort: &str| {
            let shown =
                shown_default(scope, Runtime::Agy, node_effort, graph_effort, Some(&none), Field::Effort, &known);
            let shown = agy_effort(scope, model, project_model, k).shown(shown);
            let tip = source_text(None, Runtime::Agy, Field::Effort, &shown);
            (shown.text, tip)
        };
        let project_tip = Some("개요 설정의 기본 모델 gemini-4-neon-high에 들어 있는 강도예요".to_string());
        assert_eq!(field(Agent, "", "gemini-4-neon-high", "", ""), ("기본 · high".to_string(), project_tip.clone()));
        // Not `기본 강도`, even with a project default effort, nor while waiting for the backend.
        assert_eq!(field(Agent, "", "gemini-4-neon-high", "", "low").0, "기본 · high");
        let waiting = shown_default(Agent, Runtime::Agy, "", "", None, Field::Effort, &known);
        let waiting = agy_effort(Agent, "", "gemini-4-neon-high", k).shown(waiting);
        assert_eq!(source_text(Some("서버"), Runtime::Agy, Field::Effort, &waiting), project_tip);
        // The agent's own model with an effort: its own line, as before.
        assert_eq!(
            field(Agent, "gemini-4-neon-low", "gemini-4-neon-high", "", ""),
            ("기본 · low".to_string(), Some("모델 이름 gemini-4-neon-low에 들어 있는 강도예요".to_string()))
        );
        // The card's model is the project default itself: the model line.
        assert_eq!(
            field(Project, "gemini-4-neon-high", "gemini-4-neon-high", "", ""),
            ("기본 · high".to_string(), Some("모델 이름 gemini-4-neon-high에 들어 있는 강도예요".to_string()))
        );
        // A project default without an effort in its id: as before; none at all: `모델에 따름`.
        let family = vec![("".into(), "기본값".into()), ("gemini-4-neon".into(), "Gemini 4 Neon".into())]
            .into_iter()
            .chain(known.iter().skip(1).cloned())
            .collect::<Vec<(String, String)>>();
        let plain = agy_effort(Agent, "", "gemini-4-neon", Some(&family));
        assert!(matches!(plain, AgyEffort::Choose { suffix: None, .. }), "{plain:?}");
        let shown = shown_default(Agent, Runtime::Agy, "", "", Some(&none), Field::Effort, &family);
        assert_eq!(plain.shown(shown).text, "기본 강도");
        assert_eq!(field(Agent, "", "", "", ""), ("모델에 따름".to_string(), Some(AGY_EFFORT_REASON.to_string())));
    }

    #[test]
    fn rd_t17_canvas_card_shows_list_names_and_marks_defaults_only_in_its_tooltip() {
        let names = claude_names();
        let rt = Runtime::ClaudeCli;
        let opus = cli(Some(file("opus", "~/.claude/settings.json", "model")), None);
        let own = shown_default(Scope::Agent, rt, "opus", "", Some(&opus), Field::Model, &names);
        assert_eq!(canvas_model_text(rt, &own), ("Claude · Opus".to_string(), "Claude · Opus".to_string()));
        let from_cli = shown_default(Scope::Agent, rt, "", "", Some(&opus), Field::Model, &names);
        assert_eq!(
            canvas_model_text(rt, &from_cli),
            ("Claude · Opus".to_string(), "Claude · Opus (기본값)".to_string())
        );
        let from_project = shown_default(Scope::Agent, rt, "", "sonnet", Some(&opus), Field::Model, &names);
        assert_eq!(canvas_model_text(rt, &from_project).0, "Claude · Sonnet");
        assert_eq!(canvas_model_text(rt, &from_project).1, "Claude · Sonnet (기본값)");
        // Not known: the runtime alone, as before.
        let agy = shown_default(Scope::Agent, Runtime::Agy, "", "", Some(&cli(None, None)), Field::Model, &[]);
        assert_eq!(canvas_model_text(Runtime::Agy, &agy), ("Antigravity".to_string(), "Antigravity".to_string()));
        let waiting = shown_default(Scope::Agent, rt, "", "", None, Field::Model, &names);
        assert_eq!(canvas_model_text(rt, &waiting).0, "Claude");
        // An id the list doesn't have, or before the list is there: the id.
        let codex = shown_default(Scope::Agent, Runtime::CodexCli, "gpt-9", "", None, Field::Model, &[]);
        assert_eq!(canvas_model_text(Runtime::CodexCli, &codex).0, "Codex · gpt-9");
    }

    /// `docs/model-version-spec.md` V5: the version in every text of a Claude model, whichever
    /// setting it comes from.
    #[test]
    fn v5_defaults_show_the_version_that_ran() {
        use Scope::{Agent, Project};
        let names = claude_names();
        let rows = [seen("opus", "claude-opus-5-6", 5), seen("claude-opus-5-5", "claude-opus-5-5", 3)];
        let opus = cli(Some(file("opus", "~/.claude/settings.json", "model")), None);
        let rt = Runtime::ClaudeCli;
        let shown = |scope, node: &str, graph: &str, c: Option<&CliDefaults>| {
            super::shown_default(scope, rt, node, graph, c, Field::Model, &names, &rows)
        };
        let own = shown(Agent, "opus", "", Some(&opus));
        assert_eq!((own.text.as_str(), own.pinned), ("Opus 5.6", false));
        assert_eq!(own.ran.as_ref().map(|r| (r.id.as_str(), r.ms)), Some(("claude-opus-5-6", 5)));
        assert_eq!(shown(Agent, "", "opus", Some(&opus)).text, "기본값 · Opus 5.6");
        assert_eq!(shown(Agent, "", "", Some(&opus)).text, "기본값 · Opus 5.6");
        assert_eq!(shown(Project, "", "", Some(&opus)).text, "CLI 설정 · Opus 5.6");
        // An alias that never ran, a fixed version, and a default that is one.
        let sonnet = shown(Agent, "sonnet", "", Some(&opus));
        assert_eq!((sonnet.text.as_str(), sonnet.ran), ("Sonnet", None));
        let fixed = shown(Agent, "claude-opus-5-5", "", Some(&opus));
        assert_eq!((fixed.text.as_str(), fixed.pinned), ("Opus 5.5", true));
        let default_fixed = shown(Agent, "", "claude-opus-5-5", Some(&opus));
        assert_eq!((default_fixed.text.as_str(), default_fixed.pinned), ("기본값 · Opus 5.5", true));
        // The setting isn't known yet: no guess.
        assert_eq!(shown(Agent, "", "", None).text, "기본값");
        assert_eq!(shown(Project, "", "", None).text, "CLI 기본값");
        // The effort has no version, nor have the other CLIs' models: Claude's table isn't theirs.
        let effort =
            super::shown_default(Agent, rt, "", "", Some(&cli(None, None)), Field::Effort, &names, &[seen("", "x", 1)]);
        assert_eq!((effort.text.as_str(), effort.ran), ("기본 강도", None));
        for rt in [Runtime::CodexCli, Runtime::Agy] {
            let rows = [seen("", "claude-opus-5-6", 1), seen("gpt-9", "claude-opus-5-6", 1)];
            let of = |node: &str, c: &CliDefaults| {
                super::shown_default(Agent, rt, node, "", Some(c), Field::Model, &names, &rows).text
            };
            assert_eq!(of("gpt-9", &opus), "gpt-9", "{rt:?}");
            assert_eq!(of("", &cli(None, None)), "기본값 · CLI가 정함", "{rt:?}");
        }
    }

    /// V5: no model in Claude's own settings (`asked = ""`), before and after it ran.
    #[test]
    fn v5_the_clis_own_default_shows_what_it_ran_as() {
        use Scope::{Agent, Project};
        let names = claude_names();
        let none = cli(None, None);
        let shown = |scope, rows: &[SeenModel]| {
            super::shown_default(scope, Runtime::ClaudeCli, "", "", Some(&none), Field::Model, &names, rows)
        };
        // Another setting's row says nothing about it.
        let other = [seen("opus", "claude-opus-5-6", 9)];
        assert_eq!(shown(Agent, &other).text, "기본값 · CLI가 정함");
        assert_eq!(shown(Project, &other).text, "CLI가 정함");
        assert_eq!(shown(Agent, &other).value, None);
        let ran = [seen("", "claude-opus-5-6", 9)];
        assert_eq!(shown(Agent, &ran).text, "기본값 · Opus 5.6");
        assert_eq!(shown(Project, &ran).text, "CLI가 정함 · Opus 5.6");
        assert_eq!(shown(Agent, &ran).from, Source::NotFound(vec![]), "the source line stays");
        assert_eq!(
            canvas_model_text(Runtime::ClaudeCli, &shown(Agent, &ran)),
            ("Claude · Opus 5.6".to_string(), "Claude · Opus 5.6 (기본값)".to_string())
        );
        assert_eq!(shown(Project, &[seen("", "my-proxy/model", 1)]).text, "CLI가 정함 · my-proxy/model");
    }

    /// V5 (4.2): the canvas card; whether it is fixed is only in its tooltip.
    #[test]
    fn v5_the_canvas_card_shows_the_version() {
        let names = claude_names();
        let rt = Runtime::ClaudeCli;
        let rows = [seen("opus", "claude-opus-5-6", 1)];
        let opus = cli(Some(file("opus", "~/.claude/settings.json", "model")), None);
        let card = |node: &str, graph: &str| {
            let s = super::shown_default(Scope::Agent, rt, node, graph, Some(&opus), Field::Model, &names, &rows);
            canvas_model_text(rt, &s)
        };
        let both = |card: &str, tip: &str| (card.to_string(), tip.to_string());
        assert_eq!(card("opus", ""), both("Claude · Opus 5.6", "Claude · Opus 5.6"));
        assert_eq!(card("", ""), both("Claude · Opus 5.6", "Claude · Opus 5.6 (기본값)"));
        assert_eq!(card("claude-opus-5-5", ""), both("Claude · Opus 5.5", "Claude · Opus 5.5 (고정)"));
        assert_eq!(card("", "claude-opus-5-5"), both("Claude · Opus 5.5", "Claude · Opus 5.5 (기본값, 고정)"));
        assert_eq!(card("sonnet", ""), both("Claude · Sonnet", "Claude · Sonnet"));
    }

    fn report(key_defaults: Option<CliDefaults>) -> HealthReport {
        HealthReport {
            checked_ms: 0,
            runtimes: vec![RuntimeHealth {
                defaults: key_defaults.clone(),
                ..RuntimeHealth::checking(Runtime::ClaudeCli)
            }],
            workdirs: vec![WorkdirHealth {
                graph_id: "g".into(),
                node_id: 7,
                path: "/w".into(),
                exists: true,
                defaults: key_defaults,
                // An older backend's: the runtimes the app asked with decide (`rd_t22a`).
                runtime: None,
            }],
            actions: vec![],
        }
    }

    /// A machine switch (`reset_health`) forgets the report: the fields read as before until the
    /// new backend answers, and an answer of the backend left behind is not taken.
    #[test]
    fn rd_t20_after_a_machine_switch_the_texts_are_the_old_ones() {
        let names = claude_names();
        let opus = cli(Some(file("opus", "~/.claude/settings.json", "model")), None);
        let before = report(Some(opus));
        let card = |h: Option<&HealthReport>| {
            let d = runtime_defaults(h, Runtime::ClaudeCli);
            shown_default(Scope::Project, Runtime::ClaudeCli, "", "", d, Field::Model, &names).text
        };
        let agent = |h: Option<&HealthReport>| {
            let d = node_defaults(h, "g", 7);
            shown_default(Scope::Agent, Runtime::ClaudeCli, "", "", d, Field::Model, &names).text
        };
        assert_eq!(
            (card(Some(&before)), agent(Some(&before))),
            ("CLI 설정 · Opus".to_string(), "기본값 · Opus".to_string())
        );
        // Another graph's node, or one the report doesn't have yet: not known.
        assert!(node_defaults(Some(&before), "other", 7).is_none() && node_defaults(Some(&before), "g", 8).is_none());
        // `reset_health` sets the report to `None`.
        assert_eq!((card(None), agent(None)), ("CLI 기본값".to_string(), "기본값".to_string()));
        // An older backend's report has no defaults: the same texts.
        let older = report(None);
        assert_eq!((card(Some(&older)), agent(Some(&older))), ("CLI 기본값".to_string(), "기본값".to_string()));
        // An answer is only taken from the backend it was asked of.
        assert!(super::super::health_ui::answer_applies(3, "local", 3, "local"));
        assert!(!super::super::health_ui::answer_applies(3, "ssh:a:1", 3, "ssh:b:1"));
        assert!(!super::super::health_ui::answer_applies(3, "local", 4, "local"));
    }

    #[test]
    fn edits_that_add_an_agent_or_change_a_folder_or_a_runtime_ask_again() {
        let mut before = Graph::default();
        let id = before.add_agent(Runtime::ClaudeCli, 0., 0.);
        let mut after = before.clone();
        assert!(!edit_asks_defaults(&before, &after));
        after.node_mut(id).unwrap().name = "x".into();
        assert!(!edit_asks_defaults(&before, &after), "a rename");
        after.node_mut(id).unwrap().workdir = "/tmp/a".into();
        assert!(edit_asks_defaults(&before, &after), "an agent's folder");
        let mut after = before.clone();
        after.node_mut(id).unwrap().runtime = Runtime::CodexCli;
        assert!(edit_asks_defaults(&before, &after), "an agent's runtime");
        after.node_mut(id).unwrap().model = "gpt-9".into();
        let mut same_runtime = after.clone();
        same_runtime.node_mut(id).unwrap().model = "gpt-10".into();
        assert!(!edit_asks_defaults(&after, &same_runtime), "a model");
        let mut after = before.clone();
        after.workspace = "/tmp/p".into();
        assert!(edit_asks_defaults(&before, &after), "the project's folder");
        let mut after = before.clone();
        after.add_agent(Runtime::CodexCli, 10., 10.);
        assert!(edit_asks_defaults(&before, &after), "an agent added");
        assert!(!edit_asks_defaults(&after, &before), "an agent removed");
    }

    /// 22a: a node the answer doesn't have yet, or whose runtime changed since it was asked, waits:
    /// the texts from before, never `CLI가 정함`, and never the other CLI's values.
    #[test]
    fn rd_t22a_a_new_node_or_a_changed_runtime_waits() {
        use Field::{Effort, Model};
        let claude = cli(
            Some(file("opus", "~/.claude/settings.json", "model")),
            Some(file("xhigh", "~/.claude/settings.json", "effortLevel")),
        );
        let answer = report(Some(claude));
        let asked: AskedRuntimes = ("g".into(), HashMap::from([(7, Runtime::ClaudeCli)]));
        let field = |node_id, rt, field| {
            let d = node_defaults_now(Some(&answer), &asked, "g", node_id, rt);
            shown_default(Scope::Agent, rt, "", "", d, field, &[])
        };
        // Asked with the runtime it has: the answer's values.
        assert_eq!(field(7, Runtime::ClaudeCli, Model).text, "기본값 · opus");
        assert_eq!(field(7, Runtime::ClaudeCli, Effort).text, "기본 · xhigh");
        // The runtime changed since (Claude → Codex): not Claude's `opus` or `xhigh`.
        for rt in [Runtime::CodexCli, Runtime::Agy] {
            let (m, e) = (field(7, rt, Model), field(7, rt, Effort));
            assert_eq!((m.text.as_str(), m.from), ("기본값", Source::Waiting), "{rt:?}");
            assert_eq!((e.text.as_str(), e.from), ("기본 강도", Source::Waiting), "{rt:?}");
        }
        // Just added: the answer doesn't have it (nor was it asked for).
        for rt in Runtime::ALL {
            let (m, e) = (field(8, rt, Model), field(8, rt, Effort));
            assert_eq!((m.text.as_str(), e.text.as_str()), ("기본값", "기본 강도"), "{rt:?}");
            assert_ne!(m.text, "기본값 · CLI가 정함");
        }
        // Asked for another graph: waits too.
        let other: AskedRuntimes = ("other".into(), HashMap::from([(7, Runtime::ClaudeCli)]));
        assert!(node_defaults_now(Some(&answer), &other, "g", 7, Runtime::ClaudeCli).is_none());
        // The canvas card reads as before as well.
        let waiting = field(7, Runtime::CodexCli, Model);
        assert_eq!(canvas_model_text(Runtime::CodexCli, &waiting).0, "Codex");
    }

    /// 22a and 15c (`WorkdirHealth.runtime`), the answer that reached the backend before the edit
    /// did: the app already has the node on Codex (and asked with Codex), but the backend still
    /// read Claude's defaults. The answer says so and waits; one read for Codex is used, whatever
    /// the app asked with; one that doesn't say (an older backend) goes by what the app asked
    /// with, as before.
    #[test]
    fn rd_t22a_health_from_before_the_push_is_not_used() {
        use Field::{Effort, Model};
        let claude = cli(
            Some(file("opus", "~/.claude/settings.json", "model")),
            Some(file("xhigh", "~/.claude/settings.json", "effortLevel")),
        );
        let codex = cli(
            Some(Found::new("gpt-6.1-sol", Origin::App)),
            Some(file("medium", "~/.codex/config.toml", "model_reasoning_effort")),
        );
        let answer = |defaults: &CliDefaults, read_for: Option<Runtime>| {
            let mut r = report(Some(defaults.clone()));
            r.workdirs[0].runtime = read_for;
            r
        };
        let asked_codex: AskedRuntimes = ("g".into(), HashMap::from([(7, Runtime::CodexCli)]));
        let asked_claude: AskedRuntimes = ("g".into(), HashMap::from([(7, Runtime::ClaudeCli)]));
        let shown = |r: &HealthReport, asked: &AskedRuntimes, field| {
            let d = node_defaults_now(Some(r), asked, "g", 7, Runtime::CodexCli);
            shown_default(Scope::Agent, Runtime::CodexCli, "", "", d, field, &codex_names())
        };

        // Read for Claude while the node is on Codex: waits, even though the app asked with Codex.
        let early = answer(&claude, Some(Runtime::ClaudeCli));
        for asked in [&asked_codex, &asked_claude] {
            let (m, e) = (shown(&early, asked, Model), shown(&early, asked, Effort));
            assert_eq!(canvas_model_text(Runtime::CodexCli, &m).0, "Codex", "not `Codex · opus`");
            assert_eq!((m.text.as_str(), m.from), ("기본값", Source::Waiting));
            assert_eq!((e.text.as_str(), e.from), ("기본 강도", Source::Waiting));
            assert!(node_defaults_now(Some(&early), asked, "g", 7, Runtime::CodexCli).is_none());
        }
        // The same answer is the node's own once the node is on Claude.
        assert!(node_defaults_now(Some(&early), &asked_codex, "g", 7, Runtime::ClaudeCli).is_some());

        // Read for Codex: used, even if the app's runtimes were noted before the edit.
        let late = answer(&codex, Some(Runtime::CodexCli));
        for asked in [&asked_codex, &asked_claude] {
            assert_eq!(shown(&late, asked, Model).text, "기본값 · GPT-6.1 Sol");
            assert_eq!(shown(&late, asked, Effort).text, "기본 · medium");
        }
        // Another graph's node is still another node.
        assert!(node_defaults_now(Some(&late), &asked_codex, "other", 7, Runtime::CodexCli).is_none());

        // An older backend doesn't say: what the app asked with decides, as before.
        let older = answer(&codex, None);
        assert_eq!(shown(&older, &asked_codex, Model).text, "기본값 · GPT-6.1 Sol");
        assert_eq!(shown(&older, &asked_claude, Model).text, "기본값");
        let other: AskedRuntimes = ("other".into(), HashMap::from([(7, Runtime::CodexCli)]));
        assert_eq!(shown(&older, &other, Effort).text, "기본 강도");
    }

    /// 22b: the model field skips the `값을 앱이 몰라요` lines (effort only); Antigravity's effort
    /// read off its model id says so.
    #[test]
    fn rd_t22b_model_tooltips_skip_effort_problems_and_agy_suffix_has_its_own() {
        use Field::{Effort, Model};
        use Runtime::{Agy, ClaudeCli as Claude, CodexCli as Codex};
        let at = shown_from;
        let unknown_effort = "~/.claude/settings.json: \"effortLevel\" 값을 앱이 몰라요".to_string();
        let broken = "~/.claude/settings.local.json: 형식이 잘못됐어요 (3:5)".to_string();
        // Only an effort line: the model reads as if there were no problems.
        let only_effort = Source::NotFound(vec![unknown_effort.clone()]);
        assert_eq!(
            source_text(None, Claude, Model, &at(only_effort.clone())).unwrap(),
            "이 PC의 Claude 설정에 모델이 없어서 계정 기본값을 써요"
        );
        assert_eq!(
            source_text(Some("서버"), Claude, Effort, &at(only_effort)).unwrap(),
            format!("서버의 {unknown_effort}")
        );
        // The effort line first: the model takes the next one, the effort the first.
        let both = Source::NotFound(vec![unknown_effort.clone(), broken.clone()]);
        assert_eq!(source_text(None, Claude, Model, &at(both.clone())).unwrap(), format!("이 PC의 {broken}"));
        assert_eq!(source_text(None, Claude, Effort, &at(both)).unwrap(), format!("이 PC의 {unknown_effort}"));
        let codex_effort = "~/.codex/config.toml: \"model_reasoning_effort\" 값을 앱이 몰라요".to_string();
        assert_eq!(
            source_text(None, Codex, Effort, &at(Source::NotFound(vec![codex_effort.clone()]))).unwrap(),
            format!("이 PC의 {codex_effort}")
        );
        assert_eq!(field_problem(&[codex_effort], Model), None);
        // Antigravity's effort read off the model id.
        let suffix = Shown {
            text: "기본 · high".into(),
            value: Some("high".into()),
            ..shown_from(Source::ModelId("gemini-4-neon-high".into()))
        };
        for machine in [None, Some("서버")] {
            assert_eq!(
                source_text(machine, Agy, Effort, &suffix).unwrap(),
                "모델 이름 gemini-4-neon-high에 들어 있는 강도예요"
            );
        }
        // The agent's own pick: no tooltip.
        assert_eq!(source_text(None, Agy, Effort, &at(Source::Agent)), None);
    }
}
