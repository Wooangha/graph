//! What each runtime, model and reasoning effort is good at, so agents can pick whom to ask
//! (and what to spawn) for a job, and the UI can explain the choice to the user.
//!
//! Profiles are short, practical hints, not benchmarks. Codex model descriptions come from Codex's
//! own model catalog when it exists, so new models describe themselves.

use serde::{Deserialize, Serialize};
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
    // Called with the graph locked: only consult models that are already available.
    let busy = crate::runtime::health::use_cli(Runtime::Agy).is_err();
    let known = Runtime::Agy.model_options_ready().unwrap_or_else(|| {
        crate::model::warm_agy_models();
        Vec::new()
    });
    let known = if busy { Vec::new() } else { known };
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

/// A model Claude's CLI said it really ran (`id`, "claude-opus-5-6") for what it was asked to run
/// (`asked`: an alias, a full name, or "" for its own default), and when that was last seen
/// (`docs/model-version-spec.md` 2). Saved by the backend and sent in `/api/graphs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenModel {
    pub asked: String,
    pub id: String,
    /// Unix ms.
    pub ms: i64,
}

/// What `asked` last ran as: the newest row for it (the later one of two at the same time).
pub fn ran_as<'a>(seen: &'a [SeenModel], asked: &str) -> Option<&'a SeenModel> {
    seen.iter().filter(|s| s.asked == asked).max_by_key(|s| s.ms)
}

/// A Claude model name taken apart (spec 3).
struct ClaudeName<'a> {
    words: Vec<&'a str>,
    /// One or two numbers, the major one first.
    version: Vec<&'a str>,
    /// Asked for with the long context (`[1m]`).
    long: bool,
}

/// Reads a Claude model name by its shape alone, so new models read without a change here. `None`:
/// another shape.
fn parse_claude_name(lower: &str) -> Option<ClaudeName<'_>> {
    let (_, rest) = lower.trim().split_once("claude-")?;
    let (rest, long) = rest.strip_suffix("[1m]").map_or((rest, false), |r| (r, true));
    let rest = strip_bedrock_version(rest);
    let rest = strip_date(rest);
    let rest = rest.strip_suffix("-latest").unwrap_or(rest);
    let parts: Vec<&str> = rest.split('-').collect();
    let is_word = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase());
    let is_number = |p: &&str| (1..=2).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    // The numbers stand together, after the words or before them.
    let numbers_first = parts.first().is_some_and(is_number);
    let split = parts.iter().position(|p| is_number(p) != numbers_first)?;
    let (head, tail) = parts.split_at(split);
    let (version, words) = if numbers_first { (head, tail) } else { (tail, head) };
    let fits = words.iter().all(is_word) && version.iter().all(is_number) && version.len() <= 2;
    fits.then(|| ClaudeName { words: words.to_vec(), version: version.to_vec(), long })
}

/// `…-v1:0` and `…-v1` → `…`.
fn strip_bedrock_version(name: &str) -> &str {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match name.rsplit_once("-v") {
        Some((base, v)) if v.split_once(':').map_or(digits(v), |(a, b)| digits(a) && digits(b)) => base,
        _ => name,
    }
}

/// `…-20251001` and `…@20251001` → `…`.
fn strip_date(name: &str) -> &str {
    match name.rsplit_once(['-', '@']) {
        Some((base, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => name,
    }
}

/// How a Claude model name is shown: `claude-opus-5-6` → `Opus 5.6` (spec 3). `None` for an alias
/// and for a name of another shape: show it as it is, never a guess.
pub fn claude_label(id: &str) -> Option<String> {
    let lower = id.to_ascii_lowercase();
    let name = parse_claude_name(&lower)?;
    let words: Vec<String> = name
        .words
        .iter()
        .map(|w| {
            let (first, rest) = w.split_at(1);
            first.to_ascii_uppercase() + rest
        })
        .collect();
    let long = if name.long { " (1M)" } else { "" };
    Some(format!("{} {}{long}", words.join(" "), name.version.join(".")))
}

/// Which family and version a Claude model name says, to group and sort names.
#[cfg(any(feature = "gui", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeVersion {
    /// Lower case, as the aliases are: `opus`.
    pub family: String,
    /// Major then minor, as numbers: 5.10 is above 5.9.
    pub version: Vec<u32>,
    /// Asked for with the long context (`[1m]`).
    pub long: bool,
}

/// [`ClaudeVersion`] of the names [`claude_label`] reads; `None` for the others.
#[cfg(any(feature = "gui", test))]
pub fn claude_version(id: &str) -> Option<ClaudeVersion> {
    let lower = id.to_ascii_lowercase();
    let name = parse_claude_name(&lower)?;
    let version = name.version.iter().map(|n| n.parse()).collect::<Result<_, _>>().ok()?;
    Some(ClaudeVersion { family: name.words.join(" "), version, long: name.long })
}

/// [`claude_label`], or the name itself when it can't be read.
pub fn claude_label_or_id(id: &str) -> String {
    claude_label(id).unwrap_or_else(|| id.to_string())
}

/// What a Claude model setting shows (spec 3): the version it names, else the version it last ran
/// as (`seen`: that machine's), else its name in the model list `names`, else itself. A version of
/// another family than the setting says is shown with it: `opusplan · Opus 5.6`.
#[cfg(any(feature = "gui", test))]
pub fn claude_model_text(value: &str, names: &[(String, String)], seen: &[SeenModel]) -> String {
    if let Some(label) = claude_label(value) {
        return label;
    }
    let name = names.iter().find(|(id, _)| !id.is_empty() && id == value).map_or(value, |(_, label)| label.as_str());
    let Some(ran) = ran_as(seen, value) else { return name.to_string() };
    let text = claude_label_or_id(&ran.id);
    let same = name.is_empty() || text.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
    if same { text } else { format!("{name} · {text}") }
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
    if let Some(desc) = (rt == Runtime::CodexCli).then(|| crate::model::codex_description(&id)).flatten() {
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

/// The profile of a configured node, with project defaults applied and then `cli`, its CLI's own
/// (`docs/runtime-defaults-spec.md` 5; `None`: not known). Reads no file.
pub fn node_profile(
    graph: &crate::model::Graph,
    node: &AgentNode,
    cli: Option<&crate::runtime::defaults::CliDefaults>,
) -> Profile {
    let (model, _) = crate::runtime::defaults::agent_model(graph, node, cli);
    let (effort, _) = crate::runtime::defaults::agent_effort(graph, node, cli);
    profile(node.runtime, &model, &effort)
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

    fn seen(asked: &str, id: &str, ms: i64) -> SeenModel {
        SeenModel { asked: asked.into(), id: id.into(), ms }
    }

    /// `docs/model-version-spec.md` V1: every row of the table in 3, and what must not be read.
    #[test]
    fn v1_claude_names_read_by_their_shape() {
        for (id, label) in [
            ("claude-opus-5-6", "Opus 5.6"),
            ("claude-opus-5", "Opus 5"),
            ("claude-3-5-haiku-20241022", "Haiku 3.5"),
            ("claude-opus-4-8[1m]", "Opus 4.8 (1M)"),
            ("us.anthropic.claude-opus-4-1-20250805-v1:0", "Opus 4.1"),
            ("claude-newname-7-1", "Newname 7.1"),
            // The other endings the rules name, and more than one word.
            ("claude-opus-4-1@20250805", "Opus 4.1"),
            ("anthropic.claude-opus-4-6-v1", "Opus 4.6"),
            ("claude-3-5-haiku-latest", "Haiku 3.5"),
            ("Claude-Opus-5-10", "Opus 5.10"),
            ("claude-new-name-7", "New Name 7"),
        ] {
            assert_eq!(claude_label(id).as_deref(), Some(label), "{id}");
        }
        for id in [
            "opus",
            "claude-opus",
            "my-proxy/model",
            "",
            "claude-",
            "claude-5-6",
            "claude-opus-5-6-1",
            "claude-opus-5-fast-1",
            "claude-opus-5-fast",
            "claude-opus-123",
            "claude-오퍼스-5-6",
            "클로드-opus-5",
            "claude-opus--5",
            "claude-opus-20250805",
            "gpt-6.1-sol",
        ] {
            assert_eq!(claude_label(id), None, "{id}");
        }
    }

    /// V6 (the order): versions compare as numbers, and whatever is around a name doesn't count.
    #[test]
    fn v6_versions_compare_as_numbers() {
        let v = |id: &str| claude_version(id).unwrap();
        assert!(v("claude-opus-5-10").version > v("claude-opus-5-9").version);
        assert!(v("claude-opus-5-1").version > v("claude-opus-5").version);
        assert!(v("claude-opus-10").version > v("claude-opus-9-9").version);
        assert_eq!(v("claude-3-5-haiku-20241022"), v("us.anthropic.Claude-Haiku-3-5-v1:0"));
        let long = v("claude-new-name-4-8[1m]");
        assert_eq!((long.family.as_str(), long.version, long.long), ("new name", vec![4, 8], true));
        assert_eq!(claude_version("opus"), None);
    }

    /// V3 (the lookup): the newest row of that setting; of two at one time, the later one.
    #[test]
    fn v3_ran_as_is_the_newest_row_of_what_was_asked() {
        let rows =
            [seen("opus", "claude-opus-5-6", 20), seen("opus", "claude-opus-5-5", 10), seen("", "claude-opus-9", 30)];
        assert_eq!(ran_as(&rows, "opus").unwrap().id, "claude-opus-5-6");
        assert_eq!(ran_as(&rows, "").unwrap().id, "claude-opus-9");
        assert_eq!(ran_as(&rows, "sonnet"), None);
        assert_eq!(ran_as(&[seen("a", "x", 1), seen("a", "y", 1)], "a").unwrap().id, "y");
    }

    /// V5, the pure part: what one setting shows.
    #[test]
    fn v5_a_model_setting_shows_its_version() {
        let names = Runtime::ClaudeCli.model_options();
        let rows = [
            seen("opus", "claude-opus-5-6", 1),
            seen("sonnet", "claude-opus-5-6", 1),
            seen("opusplan", "claude-opus-5-6", 1),
            seen("haiku", "my-proxy/model", 1),
            seen("my-proxy/model", "my-proxy/model", 1),
            seen("claude-opus-5-5", "claude-opus-5-6", 1),
            seen("", "claude-opus-5-6", 1),
        ];
        let text = |value: &str| claude_model_text(value, &names, &rows);
        assert_eq!(text("claude-opus-5-5"), "Opus 5.5", "pinned: the version it names");
        assert_eq!(text("opus"), "Opus 5.6");
        assert_eq!(text("fable"), "Fable", "never ran here");
        assert_eq!(text("sonnet"), "Sonnet · Opus 5.6", "an alias that runs another family");
        assert_eq!(text("opusplan"), "opusplan · Opus 5.6");
        assert_eq!(text("haiku"), "Haiku · my-proxy/model", "a name that can't be read is shown as it is");
        assert_eq!(text("my-proxy/model"), "my-proxy/model");
        assert_eq!(text("other/model"), "other/model");
        assert_eq!(text(""), "Opus 5.6", "the caller says whose default it is");
        // Without a table: as before the versions.
        assert_eq!(claude_model_text("opus", &names, &[]), "Opus");
        assert_eq!(claude_model_text("opus", &[], &rows), "opus · Opus 5.6");
    }

    /// V11: no table of Claude versions. Covers the alias list the app offers and, in every source
    /// file, the lines that aren't comments or tests: none may name a numbered Claude model. It
    /// can't see a table that writes a family and its number apart.
    #[test]
    fn v11_no_claude_version_is_written_in_the_code() {
        for (id, label) in Runtime::ClaudeCli.model_options() {
            assert!(!format!("{id}{label}").contains(|c: char| c.is_ascii_digit()), "{id}: {label}");
        }
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        /// A family of the alias list with a number after it: `opus-5`, `Opus 5`.
        fn names_a_version(line: &str) -> bool {
            let line = line.to_ascii_lowercase();
            ["fable", "opus", "sonnet", "haiku"].iter().any(|family| {
                line.match_indices(family).any(|(at, _)| {
                    let mut after = line[at + family.len()..].chars();
                    after.next().is_some_and(|c| matches!(c, '-' | ' '))
                        && after.next().is_some_and(|c| c.is_ascii_digit())
                })
            })
        }
        assert!(names_a_version("(\"claude-opus-5-6\", x)") && names_a_version("\"Opus 5.6\""));
        let mut files = Vec::new();
        rust_files(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        assert!(files.len() > 50, "the sources are where they are looked for");
        for path in files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name == "tests.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            // Without the bodies of `mod tests {`, `mod layout_tests {`.
            let mut in_tests = false;
            let code = text.lines().filter(|l| {
                in_tests = if in_tests { *l != "}" } else { l.starts_with("mod ") && l.ends_with("tests {") };
                !in_tests
            });
            for line in code.filter(|l| !l.trim_start().starts_with("//")) {
                assert!(!names_a_version(line), "{}: {line}", path.display());
            }
        }
    }
}
