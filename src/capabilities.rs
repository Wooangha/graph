//! What each runtime, model and reasoning effort is good at, so agents can pick whom to ask
//! (and what to spawn) for a job, and the UI can explain the choice to the user.
//!
//! Profiles are short, practical hints, not benchmarks. Codex model descriptions come from Codex's
//! own model cache when it exists, so new models describe themselves.

use serde_json::{Value, json};

use crate::model::{AgentNode, Runtime};

/// Effort levels as the UI offers them ("" = the model's default).
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Efforts a runtime accepts, in increasing order.
pub fn effort_options(rt: Runtime) -> &'static [&'static str] {
    match rt {
        Runtime::ClaudeCli | Runtime::CodexCli => &EFFORTS,
        // Antigravity model ids end in -low/-medium/-high/-xhigh.
        Runtime::Agy => &EFFORTS[..4],
    }
}

/// The effort to pass on the command line, if it is one this runtime accepts.
pub fn cli_effort(rt: Runtime, effort: &str) -> Option<&'static str> {
    let e = effort.trim().to_ascii_lowercase();
    effort_options(rt).iter().copied().find(|o| *o == e)
}

/// Antigravity picks effort through the model id: `gemini-4-neon-medium` + "high" →
/// `gemini-4-neon-high`. A model without an effort suffix (or no effort) is left alone, and so is
/// a combination Antigravity does not list (Gemini 4 Carbon has no xhigh).
pub fn agy_model_with_effort(model: &str, effort: &str) -> String {
    let model = model.trim();
    let Some(effort) = cli_effort(Runtime::Agy, effort) else { return model.to_string() };
    let (base, suffix) = agy_split(model);
    if suffix.is_none() {
        return model.to_string();
    }
    let candidate = format!("{base}-{effort}");
    // Called with the graph locked: it must not wait for an install or update of agy to end.
    let busy = crate::runtime::health::use_cli(Runtime::Agy).is_err();
    let known = if busy { Vec::new() } else { Runtime::Agy.model_options() };
    if known.len() > 1 && !known.iter().any(|(id, _)| *id == candidate) {
        return model.to_string();
    }
    candidate
}

/// `gemini-4-neon-high` → (`gemini-4-neon`, Some("high")); ids without an effort suffix → (id, None).
pub fn agy_split(model: &str) -> (&str, Option<&'static str>) {
    for suffix in effort_options(Runtime::Agy) {
        if let Some(base) = model.strip_suffix(suffix).and_then(|b| b.strip_suffix('-')) {
            return (base, Some(suffix));
        }
    }
    (model, None)
}

/// One Antigravity model family and the efforts it comes in (in increasing order).
#[cfg(any(feature = "gui", test))]
#[derive(Clone, Debug, PartialEq)]
pub struct AgyFamily {
    pub base: String,
    pub label: String,
    pub efforts: Vec<&'static str>,
}

/// Antigravity's model list folded by family: "Gemini 4 Neon (High)", "(Low)", … → "Gemini 4 Neon".
/// Keeps the list's order; the empty "default" id is skipped.
#[cfg(any(feature = "gui", test))]
pub fn agy_families(options: &[(String, String)]) -> Vec<AgyFamily> {
    let mut out: Vec<AgyFamily> = Vec::new();
    for (id, label) in options {
        if id.is_empty() {
            continue;
        }
        let (base, effort) = agy_split(id);
        let label = match effort {
            Some(_) => label.rsplit_once(" (").map(|(l, _)| l).unwrap_or(label).to_string(),
            None => label.clone(),
        };
        match out.iter_mut().find(|f| f.base == base) {
            Some(f) => f.efforts.extend(effort),
            None => out.push(AgyFamily { base: base.to_string(), label, efforts: effort.into_iter().collect() }),
        }
    }
    for f in &mut out {
        f.efforts.sort_by_key(|e| EFFORTS.iter().position(|x| x == e));
        f.efforts.dedup();
    }
    out
}

/// One profile: what the agent is good at, what to avoid, and relative speed/cost.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub summary: String,
    pub strengths: Vec<&'static str>,
    pub weaknesses: Vec<&'static str>,
    /// 1 (slow) .. 3 (fast).
    pub speed: u8,
    /// 1 (cheap) .. 3 (expensive).
    pub cost: u8,
}

fn runtime_base(rt: Runtime) -> (Vec<&'static str>, Vec<&'static str>) {
    match rt {
        Runtime::ClaudeCli => (
            vec![
                "careful multi-file reasoning and refactors",
                "architecture, planning and splitting work",
                "code review and explaining trade-offs",
                "writing docs and clear prose",
            ],
            vec!["costs more per turn than the others on large codebases"],
        ),
        Runtime::CodexCli => (
            vec![
                "precise, focused code edits",
                "running builds/tests and fixing failures",
                "terminal-heavy chores and scripts",
            ],
            vec!["less suited to open-ended design discussion"],
        ),
        Runtime::Agy => (
            vec![
                "very large context: reading many files or long logs at once",
                "broad research and repo-wide search",
                "second opinions and cross-checking other agents' work",
            ],
            vec!["edits can be broader than asked; give exact file scopes"],
        ),
    }
}

/// Model family hints: (needle in the model id, summary, speed, cost).
const MODEL_HINTS: &[(&str, &str, u8, u8)] = &[
    ("fable", "Claude Fable: frontier model for the hardest reasoning and long autonomous work", 1, 3),
    ("opus", "Claude Opus: strongest Claude for deep reasoning, design and review", 1, 3),
    ("sonnet", "Claude Sonnet: balanced quality and speed for everyday coding", 2, 2),
    ("haiku", "Claude Haiku: fast and cheap for simple, well-scoped tasks", 3, 1),
    ("astra", "Codex Astra: most capable Codex model for complex coding", 1, 3),
    ("sol", "Codex Sol: fast go-to model for coding and everyday work", 2, 2),
    ("terra", "Codex Terra: efficient, good at visual understanding and computer use", 2, 1),
    ("luna", "Codex Luna: fast and affordable for easier tasks", 3, 1),
    ("reserve", "Codex Reserve: fast and affordable agentic coding", 3, 1),
    ("orchestrator", "Gemini Orchestrator: plans and coordinates multi-step work", 2, 2),
    ("hydrogen", "Gemini Hydrogen: Gemini's top tier for hard problems", 1, 3),
    ("carbon", "Gemini Carbon: balanced Gemini model", 2, 2),
    ("neon", "Gemini Neon: fast Gemini model with a very large context", 3, 1),
    ("gemini", "Gemini: large-context Google model", 2, 2),
];

fn effort_note(effort: &str) -> Option<&'static str> {
    Some(match effort {
        "low" => "low effort: quick answers, little deliberation; best for lookups and small edits",
        "medium" => "medium effort: balanced depth for everyday tasks",
        "high" => "high effort: deeper reasoning for tricky bugs and design",
        "xhigh" => "xhigh effort: very deep reasoning; slower and costlier",
        "max" => "max effort: the most thorough reasoning; reserve for the hardest problems",
        _ => return None,
    })
}

/// The profile of an agent running `model` (already resolved: own or default) at `effort`.
pub fn profile(rt: Runtime, model: &str, effort: &str) -> Profile {
    let (strengths, weaknesses) = runtime_base(rt);
    let id = model.trim().to_ascii_lowercase();
    let (mut summary, mut speed, mut cost) = match rt {
        Runtime::ClaudeCli => ("Claude (CLI default model)".to_string(), 2, 2),
        Runtime::CodexCli => ("Codex (default model)".to_string(), 2, 2),
        Runtime::Agy => ("Antigravity (default model)".to_string(), 2, 2),
    };
    if let Some(desc) = codex_description(&id).filter(|_| rt == Runtime::CodexCli) {
        summary = format!("Codex {model}: {desc}");
    }
    if let Some((_, hint, s, c)) = MODEL_HINTS.iter().find(|(needle, ..)| !id.is_empty() && id.contains(needle)) {
        if !summary.contains(':') {
            summary = hint.to_string();
        }
        speed = *s;
        cost = *c;
    }
    // Effort: from the field, or from an Antigravity model suffix.
    let effort = cli_effort(rt, effort)
        .or_else(|| effort_options(Runtime::Agy).iter().copied().find(|e| id.ends_with(&format!("-{e}"))));
    if let Some(e) = effort {
        if let Some(note) = effort_note(e) {
            summary = format!("{summary}; {note}");
        }
        match e {
            "low" => speed = (speed + 1).min(3),
            "xhigh" | "max" => {
                speed = speed.saturating_sub(1).max(1);
                cost = (cost + 1).min(3);
            }
            _ => {}
        }
    }
    Profile { summary, strengths, weaknesses, speed, cost }
}

/// The profile of a configured node, with project defaults applied.
pub fn node_profile(graph: &crate::model::Graph, node: &AgentNode) -> Profile {
    profile(node.runtime, &graph.model_for(node), &graph.effort_for(node))
}

impl Profile {
    pub fn to_json(&self) -> Value {
        let scale = |v: u8| ["", "low", "medium", "high"][v.min(3) as usize];
        json!({
            "summary": self.summary,
            "good_at": self.strengths,
            "watch_out": self.weaknesses,
            "speed": scale(self.speed),
            "cost": scale(self.cost),
        })
    }

    /// One line for system prompts and peer lists.
    pub fn one_line(&self) -> String {
        let scale = |v: u8| ["", "low", "medium", "high"][v.min(3) as usize];
        format!(
            "{} — good at: {}. Speed {}, cost {}.",
            self.summary,
            self.strengths.join("; "),
            scale(self.speed),
            scale(self.cost)
        )
    }
}

/// Guidance for agents on matching work to peers (appended to every system prompt).
pub const DELEGATION_GUIDE: &str = "Choosing whom to ask: every peer in list_peers has a `profile` (runtime, model, effort, \
what it is good at, speed and cost). Match the job to the profile: send design, review and tricky reasoning to \
high-effort Claude/Opus-class peers; precise edits, builds and test fixing to Codex peers; reading many files, long \
logs, broad search and cross-checks to Antigravity/Gemini peers; small lookups to fast, cheap (low-effort or \
Haiku/Luna/Neon) peers. Ask for help when a task is outside your own strengths (see your profile below) instead of \
struggling alone, and say exactly what you need back. When you spawn agents, pick runtime, model and effort the same way.";

/// Codex's own description of a model, from `~/.codex/models_cache.json`.
fn codex_description(slug: &str) -> Option<String> {
    static CACHE: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    let list = CACHE.get_or_init(|| {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(|h| std::path::PathBuf::from(h).join(".codex").join("models_cache.json"))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["models"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|m| Some((m["slug"].as_str()?.to_string(), m["description"].as_str()?.to_string())))
            .collect()
    });
    list.iter().find(|(s, _)| s == slug).map(|(_, d)| d.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_is_validated_per_runtime() {
        assert_eq!(cli_effort(Runtime::ClaudeCli, "High"), Some("high"));
        assert_eq!(cli_effort(Runtime::CodexCli, "max"), Some("max"));
        assert_eq!(cli_effort(Runtime::Agy, "max"), None);
        assert_eq!(cli_effort(Runtime::ClaudeCli, ""), None);
        assert_eq!(cli_effort(Runtime::ClaudeCli, "turbo"), None);
    }

    #[test]
    fn agy_effort_rewrites_model_suffix() {
        assert_eq!(agy_model_with_effort("gemini-4-neon-medium", "high"), "gemini-4-neon-high");
        assert_eq!(agy_model_with_effort("gemini-4-neon-medium", ""), "gemini-4-neon-medium");
        assert_eq!(agy_model_with_effort("gemini-pro-orchestrator", "high"), "gemini-pro-orchestrator");
        assert_eq!(agy_model_with_effort("", "high"), "");
        assert_eq!(agy_split("gemini-4-neon-xhigh"), ("gemini-4-neon", Some("xhigh")));
        assert_eq!(agy_split("gemini-pro-orchestrator"), ("gemini-pro-orchestrator", None));
        let opts: Vec<(String, String)> = [
            ("", "기본값"),
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
            ("gemini-4-carbon-medium", "Gemini 4 Carbon (Medium)"),
            ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let fams = agy_families(&opts);
        assert_eq!(fams.len(), 3);
        assert_eq!(fams[0].label, "Gemini 4 Neon");
        assert_eq!(fams[0].efforts, vec!["low", "high"]);
        assert_eq!(fams[2].label, "Orchestrator (Carbon)");
        assert!(fams[2].efforts.is_empty());
    }

    #[test]
    fn profiles_reflect_model_and_effort() {
        let haiku = profile(Runtime::ClaudeCli, "haiku", "low");
        let opus = profile(Runtime::ClaudeCli, "opus", "max");
        assert!(haiku.summary.contains("Haiku") && haiku.summary.contains("low effort"));
        assert!(haiku.speed > opus.speed);
        assert!(haiku.cost < opus.cost);
        let neon = profile(Runtime::Agy, "gemini-4-neon-xhigh", "");
        assert!(neon.summary.contains("xhigh effort"), "{}", neon.summary);
        assert!(profile(Runtime::CodexCli, "", "").one_line().contains("precise"));
    }
}
