//! Reading the CLIs' settings files for their defaults (`docs/runtime-defaults-spec.md` 2.2, 2.3).
//! Only the keys named there are read; nothing else from a file, nor a parser's message, leaves.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::capabilities::cli_effort;
use crate::model::Runtime;

use super::defaults::{CliDefaults, Found, Origin};

const ANTHROPIC_MODEL: &str = "ANTHROPIC_MODEL";
const CLAUDE_EFFORT: &str = "CLAUDE_CODE_EFFORT_LEVEL";
const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";
const CODEX_HOME: &str = "CODEX_HOME";

/// Where to look: the home folder, the backend's environment, and the managed settings file.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub home: Option<PathBuf>,
    /// Only the variables the reading uses: `ANTHROPIC_MODEL`, `CLAUDE_CODE_EFFORT_LEVEL`,
    /// `CLAUDE_CONFIG_DIR`, `CODEX_HOME`.
    pub env: HashMap<String, String>,
    /// Claude's `managed-settings.json` for this OS.
    pub managed: Option<PathBuf>,
}

impl Sources {
    /// This machine's: its home folder, the four variables above, and the managed settings path.
    /// Nothing under `cfg(test)`, so a developer's own settings stay out of tests (2.3).
    pub fn real() -> Self {
        if cfg!(test) {
            return Self::default();
        }
        let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = std::env::var_os(home_var).filter(|h| !h.is_empty()).map(PathBuf::from);
        let env = [ANTHROPIC_MODEL, CLAUDE_EFFORT, CLAUDE_CONFIG_DIR, CODEX_HOME]
            .into_iter()
            .filter_map(|name| std::env::var(name).ok().map(|v| (name.to_string(), v)))
            .collect();
        let managed = if cfg!(target_os = "macos") {
            "/Library/Application Support/ClaudeCode/managed-settings.json"
        } else if cfg!(windows) {
            r"C:\Program Files\ClaudeCode\managed-settings.json"
        } else {
            "/etc/claude-code/managed-settings.json"
        };
        Self { home, env, managed: Some(PathBuf::from(managed)) }
    }

    /// A variable's value, `None` when unset or blank.
    fn var(&self, name: &str) -> Option<&str> {
        self.env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
    }
}

/// What was read from each settings file, kept while its (modified time, size) stays the same
/// (2.3). Only the keys the reading uses are kept, so a file's other values (API keys) don't stay
/// in memory. No `Debug`, so nothing here can reach a log by accident.
#[derive(Default)]
pub struct FileCache {
    files: HashMap<PathBuf, Cached>,
    /// How many times a file was parsed, for the cache test.
    #[cfg(test)]
    parses: usize,
}

struct Cached {
    modified: Option<SystemTime>,
    len: u64,
    keys: Keys,
}

#[derive(Clone)]
enum Keys {
    Claude(ClaudeKeys),
    Codex(CodexKeys),
    /// Not valid JSON or TOML: the line and column where the parser stopped, if known.
    Broken(Option<(usize, usize)>),
}

impl Keys {
    fn is(&self, format: Format) -> bool {
        match self {
            Keys::Claude(_) => format == Format::Json,
            Keys::Codex(_) => format == Format::Toml,
            Keys::Broken(_) => true,
        }
    }
}

/// A key's value as far as the reading cares.
#[derive(Clone, Default, PartialEq)]
enum Field {
    #[default]
    Absent,
    Text(String),
    /// There, but not a string.
    Other,
}

impl Field {
    fn json(value: Option<&serde_json::Value>) -> Self {
        match value {
            None | Some(serde_json::Value::Null) => Field::Absent,
            Some(serde_json::Value::String(s)) => Self::text(s),
            Some(_) => Field::Other,
        }
    }

    fn toml(item: Option<&toml_edit::Item>) -> Self {
        match item {
            None | Some(toml_edit::Item::None) => Field::Absent,
            Some(item) => item.as_str().map_or(Field::Other, Self::text),
        }
    }

    fn text(s: &str) -> Self {
        let s = s.trim();
        if s.is_empty() { Field::Absent } else { Field::Text(s.to_string()) }
    }
}

#[derive(Clone)]
struct ClaudeKeys {
    env_model: Field,
    model: Field,
    env_effort: Field,
    effort: Field,
}

#[derive(Clone)]
struct CodexKeys {
    /// The top-level `profile`, and that profile's `model_reasoning_effort`.
    profile: Option<(String, Field)>,
    effort: Field,
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Json,
    Toml,
}

/// One settings file, as the reading sees it.
enum Loaded {
    /// Not there: the next one is looked at, and it is not a problem.
    Missing,
    /// Broken or unreadable: the `problems` line.
    Failed(String),
    Read(Keys),
}

impl FileCache {
    fn load(&mut self, path: &Path, format: Format, home: Option<&Path>) -> Loaded {
        let shown = shorten(path, home);
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.files.remove(path);
                return Loaded::Missing;
            }
            Err(e) => return Loaded::Failed(unreadable(&shown, &e)),
        };
        let (modified, len) = (meta.modified().ok(), meta.len());
        let keys = match self.files.get(path) {
            Some(c) if c.modified == modified && c.len == len && c.keys.is(format) => c.keys.clone(),
            _ => {
                let bytes = match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        self.files.remove(path);
                        return Loaded::Missing;
                    }
                    Err(e) => return Loaded::Failed(unreadable(&shown, &e)),
                };
                #[cfg(test)]
                {
                    self.parses += 1;
                }
                let keys = match format {
                    Format::Json => claude_keys(&bytes),
                    Format::Toml => codex_keys(&bytes),
                };
                self.files.insert(path.to_path_buf(), Cached { modified, len, keys: keys.clone() });
                keys
            }
        };
        match keys {
            Keys::Broken(Some((line, col))) => Loaded::Failed(format!("{shown}: 형식이 잘못됐어요 ({line}:{col})")),
            Keys::Broken(None) => Loaded::Failed(format!("{shown}: 형식이 잘못됐어요")),
            keys => Loaded::Read(keys),
        }
    }
}

fn unreadable(shown: &str, e: &io::Error) -> String {
    format!("{shown}: 읽을 수 없어요 ({:?})", e.kind())
}

/// The keys of a Claude settings file. Only the position is kept from a parser's error.
fn claude_keys(bytes: &[u8]) -> Keys {
    let value: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(e) => return Keys::Broken((e.line() > 0).then(|| (e.line(), e.column()))),
    };
    let env = value.get("env").filter(|e| e.is_object());
    Keys::Claude(ClaudeKeys {
        env_model: Field::json(env.and_then(|e| e.get(ANTHROPIC_MODEL))),
        model: Field::json(value.get("model")),
        env_effort: Field::json(env.and_then(|e| e.get(CLAUDE_EFFORT))),
        effort: Field::json(value.get("effortLevel")),
    })
}

/// The keys of Codex's `config.toml`. Only the position is kept from a parser's error.
fn codex_keys(bytes: &[u8]) -> Keys {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => return Keys::Broken(Some(line_col(bytes, e.valid_up_to()))),
    };
    let doc: toml_edit::DocumentMut = match text.parse() {
        Ok(doc) => doc,
        Err(e) => return Keys::Broken(e.span().map(|span| line_col(bytes, span.start))),
    };
    let profile = doc.get("profile").and_then(|p| p.as_str()).map(str::trim).filter(|p| !p.is_empty());
    let profile = profile.map(|name| {
        let item = doc.get("profiles").and_then(|all| all.get(name)).and_then(|p| p.get("model_reasoning_effort"));
        (name.to_string(), Field::toml(item))
    });
    Keys::Codex(CodexKeys { profile, effort: Field::toml(doc.get("model_reasoning_effort")) })
}

/// The 1-based line and column (in characters) of byte `at` of `bytes`.
fn line_col(bytes: &[u8], at: usize) -> (usize, usize) {
    let before = &bytes[..at.min(bytes.len())];
    let line_start = before.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let line = before.iter().filter(|b| **b == b'\n').count() + 1;
    let col = String::from_utf8_lossy(&before[line_start..]).chars().count() + 1;
    (line, col)
}

/// `path` with the home folder written `~`.
fn shorten(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// `runtime`'s defaults in `workdir` (`None`: the machine's own, without working-folder files).
pub fn read(runtime: Runtime, workdir: Option<&Path>, sources: &Sources, cache: &mut FileCache) -> CliDefaults {
    match runtime {
        Runtime::ClaudeCli => read_claude(workdir, sources, cache),
        Runtime::CodexCli => read_codex(sources, cache),
        // No command tells Antigravity's defaults (2.2).
        Runtime::Agy => CliDefaults::default(),
    }
}

/// One value being looked for down the order: still looking, or settled (`None`: not known).
enum Search {
    Looking,
    Done(Option<Found>),
}

impl Search {
    fn looking(&self) -> bool {
        matches!(self, Search::Looking)
    }

    fn found(self) -> Option<Found> {
        match self {
            Search::Looking => None,
            Search::Done(found) => found,
        }
    }
}

/// `field` as an effort the app knows (`Ok(None)`: not there), or `Err` when it doesn't know it.
fn known_effort(runtime: Runtime, field: &Field) -> Result<Option<&'static str>, ()> {
    match field {
        Field::Absent => Ok(None),
        Field::Text(v) => cli_effort(runtime, v).map(Some).ok_or(()),
        Field::Other => Err(()),
    }
}

/// The `problems` line for an effort the app doesn't know. Never the value itself.
fn unknown_effort(place: &str) -> String {
    format!("{place} 값을 앱이 몰라요")
}

fn read_claude(workdir: Option<&Path>, sources: &Sources, cache: &mut FileCache) -> CliDefaults {
    let home = sources.home.as_deref();
    let mut problems = Vec::new();
    let mut model = Search::Looking;
    let mut effort = Search::Looking;

    if let Some(v) = sources.var(ANTHROPIC_MODEL) {
        model = Search::Done(Some(Found::new(v, Origin::Env { name: ANTHROPIC_MODEL.into() })));
    }
    if let Some(v) = sources.var(CLAUDE_EFFORT) {
        effort = Search::Done(match cli_effort(Runtime::ClaudeCli, v) {
            Some(e) => Some(Found::new(e, Origin::Env { name: CLAUDE_EFFORT.into() })),
            None => {
                problems.push(unknown_effort(&format!("환경 변수 {CLAUDE_EFFORT}")));
                None
            }
        });
    }

    let mut files: Vec<PathBuf> = sources.managed.iter().cloned().collect();
    if let Some(dir) = workdir {
        files.push(dir.join(".claude").join("settings.local.json"));
        files.push(dir.join(".claude").join("settings.json"));
    }
    let user_dir = match sources.var(CLAUDE_CONFIG_DIR) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home.map(|h| h.join(".claude")),
    };
    files.extend(user_dir.map(|d| d.join("settings.json")));

    for path in files {
        if !model.looking() && !effort.looking() {
            break;
        }
        let keys = match cache.load(&path, Format::Json, home) {
            Loaded::Missing => continue,
            // What the CLI does with a broken file isn't known, so neither value still looked
            // for is taken from further down (2.3).
            Loaded::Failed(problem) => {
                problems.push(problem);
                break;
            }
            Loaded::Read(Keys::Claude(keys)) => keys,
            Loaded::Read(_) => continue,
        };
        let shown = shorten(&path, home);
        let from = |key: &str| Origin::File { path: shown.clone(), key: key.into() };
        if model.looking() {
            let first = [(&keys.env_model, "env.ANTHROPIC_MODEL"), (&keys.model, "model")].into_iter().find_map(
                |(field, key)| match field {
                    Field::Text(v) => Some(Found::new(v.as_str(), from(key))),
                    _ => None,
                },
            );
            if first.is_some() {
                model = Search::Done(first);
            }
        }
        if effort.looking() {
            for (field, key) in [(&keys.env_effort, "env.CLAUDE_CODE_EFFORT_LEVEL"), (&keys.effort, "effortLevel")] {
                match known_effort(Runtime::ClaudeCli, field) {
                    Ok(None) => continue,
                    Ok(Some(e)) => effort = Search::Done(Some(Found::new(e, from(key)))),
                    // The CLI uses or refuses this one: one further down would show what isn't.
                    Err(()) => {
                        problems.push(unknown_effort(&format!("{shown}: \"{key}\"")));
                        effort = Search::Done(None);
                    }
                }
                break;
            }
        }
    }
    CliDefaults { model: model.found(), effort: effort.found(), problems }
}

fn read_codex(sources: &Sources, cache: &mut FileCache) -> CliDefaults {
    let home = sources.home.as_deref();
    // The app passes its own model when an agent's is empty (4).
    let mut out = CliDefaults {
        model: Some(Found::new(Runtime::CodexCli.default_model(), Origin::App)),
        ..CliDefaults::default()
    };
    let dir = match sources.var(CODEX_HOME) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home.map(|h| h.join(".codex")),
    };
    let Some(path) = dir.map(|d| d.join("config.toml")) else {
        return out;
    };
    let keys = match cache.load(&path, Format::Toml, home) {
        Loaded::Read(Keys::Codex(keys)) => keys,
        Loaded::Failed(problem) => {
            out.problems.push(problem);
            return out;
        }
        Loaded::Missing | Loaded::Read(_) => return out,
    };
    // The profile's value when it has one, and then even one the app doesn't know.
    let (field, key) = match &keys.profile {
        Some((name, field)) if *field != Field::Absent => (field, format!("profiles.{name}.model_reasoning_effort")),
        _ => (&keys.effort, "model_reasoning_effort".to_string()),
    };
    let shown = shorten(&path, home);
    match known_effort(Runtime::CodexCli, field) {
        Ok(found) => out.effort = found.map(|e| Found::new(e, Origin::File { path: shown, key })),
        Err(()) => out.problems.push(unknown_effort(&format!("{shown}: \"{key}\""))),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{MAIN_SEPARATOR as SEP, MAIN_SEPARATOR_STR};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("ai-graph-defaults-read-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn shown(&self, rel: &str) -> String {
            rel.split('/').fold(self.0.clone(), |path, part| path.join(part)).display().to_string()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A temporary home (`<t>/home`), a managed path of its own (`<t>/etc`, absent until
    /// written) and the given variables. Nothing from the real environment.
    fn sources(t: &TempDir, env: &[(&str, &str)]) -> Sources {
        Sources {
            home: Some(t.0.join("home")),
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            managed: Some(t.0.join("etc").join("managed-settings.json")),
        }
    }

    /// How a path under the home folder is shown.
    fn tilde(parts: &[&str]) -> String {
        format!("~{SEP}{}", parts.join(MAIN_SEPARATOR_STR))
    }

    fn file(path: String, key: &str) -> Origin {
        Origin::File { path, key: key.into() }
    }

    fn claude(dir: Option<&Path>, src: &Sources) -> CliDefaults {
        read(Runtime::ClaudeCli, dir, src, &mut FileCache::default())
    }

    fn codex(src: &Sources) -> CliDefaults {
        read(Runtime::CodexCli, None, src, &mut FileCache::default())
    }

    fn value(found: &Option<Found>) -> Option<&str> {
        found.as_ref().map(|f| f.value.as_str())
    }

    /// Test 1: environment > managed > the working folder's local, then shared settings > the
    /// user's; in one file `env.ANTHROPIC_MODEL` before `model`; working folder only for a node.
    #[test]
    fn claude_reads_in_order() {
        let t = TempDir::new();
        let work = t.0.join("work");
        let src = sources(&t, &[]);
        assert_eq!(claude(Some(&work), &src), CliDefaults::default(), "nothing there: not known, no problem");

        let user = tilde(&[".claude", "settings.json"]);
        t.write("home/.claude/settings.json", r#"{"model":"haiku","effortLevel":"low","env":{"OTHER":"x"}}"#);
        let d = claude(Some(&work), &src);
        assert_eq!(d.model, Some(Found::new("haiku", file(user.clone(), "model"))));
        assert_eq!(d.effort, Some(Found::new("low", file(user, "effortLevel"))));

        let shared = t.shown("work/.claude/settings.json");
        t.write("work/.claude/settings.json", r#"{"model":"sonnet","effortLevel":"HIGH"}"#);
        let d = claude(Some(&work), &src);
        assert_eq!(d.model, Some(Found::new("sonnet", file(shared.clone(), "model"))));
        assert_eq!(d.effort, Some(Found::new("high", file(shared, "effortLevel"))), "as the CLI takes it");
        assert_eq!(value(&claude(None, &src).model), Some("haiku"), "the machine's own skips the working folder");

        let local = t.shown("work/.claude/settings.local.json");
        t.write("work/.claude/settings.local.json", r#"{"model":"opus","env":{"ANTHROPIC_MODEL":"opusplan"}}"#);
        let d = claude(Some(&work), &src);
        assert_eq!(d.model, Some(Found::new("opusplan", file(local, "env.ANTHROPIC_MODEL"))));
        assert_eq!(value(&d.effort), Some("high"), "each value is looked for on its own");

        let managed = t.shown("etc/managed-settings.json");
        t.write(
            "etc/managed-settings.json",
            r#"{"model":"claude-opus-9","env":{"CLAUDE_CODE_EFFORT_LEVEL":"xhigh"},"effortLevel":"low"}"#,
        );
        let d = claude(Some(&work), &src);
        assert_eq!(d.model, Some(Found::new("claude-opus-9", file(managed.clone(), "model"))));
        assert_eq!(d.effort, Some(Found::new("xhigh", file(managed, "env.CLAUDE_CODE_EFFORT_LEVEL"))));

        let src = sources(&t, &[("ANTHROPIC_MODEL", "sonnet[1m]"), ("CLAUDE_CODE_EFFORT_LEVEL", "max")]);
        let d = claude(Some(&work), &src);
        assert_eq!(d.model, Some(Found::new("sonnet[1m]", Origin::Env { name: "ANTHROPIC_MODEL".into() })));
        assert_eq!(d.effort, Some(Found::new("max", Origin::Env { name: "CLAUDE_CODE_EFFORT_LEVEL".into() })));
        assert!(d.problems.is_empty());
    }

    /// Test 2: `CLAUDE_CONFIG_DIR` takes the place of `~/.claude`.
    #[test]
    fn claude_config_dir_replaces_the_home_folder() {
        let t = TempDir::new();
        t.write("home/.claude/settings.json", r#"{"model":"haiku"}"#);
        t.write("config/settings.json", r#"{"model":"opus","effortLevel":"medium"}"#);
        let src = sources(&t, &[("CLAUDE_CONFIG_DIR", &t.shown("config"))]);
        let d = claude(None, &src);
        assert_eq!(d.model, Some(Found::new("opus", file(t.shown("config/settings.json"), "model"))));
        assert_eq!(value(&d.effort), Some("medium"));

        let src = sources(&t, &[("CLAUDE_CONFIG_DIR", &t.shown("empty"))]);
        assert_eq!(claude(None, &src), CliDefaults::default(), "its settings.json missing: not the home one");
    }

    /// Test 3: a broken file ends the search, with its position only; a missing one is passed
    /// over quietly; an effort the app doesn't know ends the effort's search, without its value.
    #[test]
    fn broken_files_and_unknown_values_stop_the_search() {
        let t = TempDir::new();
        let work = t.0.join("work");
        let src = sources(&t, &[]);
        let shared = t.shown("work/.claude/settings.json");
        t.write("home/.claude/settings.json", r#"{"model":"haiku","effortLevel":"medium"}"#);
        t.write("work/.claude/settings.json", "{\n  \"model\": \"opus\",\n  x\n}");
        let d = claude(Some(&work), &src);
        assert_eq!((d.model, d.effort), (None, None), "nothing below the broken file is used");
        assert_eq!(d.problems, [format!("{shared}: 형식이 잘못됐어요 (3:3)")]);

        let d = claude(None, &src);
        assert_eq!((value(&d.model), value(&d.effort)), (Some("haiku"), Some("medium")));
        assert!(d.problems.is_empty(), "missing managed settings are no problem");

        t.write("work/.claude/settings.json", r#"{"model":"opus","effortLevel":"turbo"}"#);
        let d = claude(Some(&work), &src);
        assert_eq!(value(&d.model), Some("opus"));
        assert_eq!(d.effort, None, "not the medium further down");
        assert_eq!(d.problems, [format!("{shared}: \"effortLevel\" 값을 앱이 몰라요")]);

        t.write("work/.claude/settings.json", r#"{"env":{"CLAUDE_CODE_EFFORT_LEVEL":"turbo"},"effortLevel":"low"}"#);
        let d = claude(Some(&work), &src);
        assert_eq!(d.effort, None);
        assert_eq!(d.problems, [format!("{shared}: \"env.CLAUDE_CODE_EFFORT_LEVEL\" 값을 앱이 몰라요")]);

        let d = claude(None, &sources(&t, &[("CLAUDE_CODE_EFFORT_LEVEL", "turbo")]));
        assert_eq!((value(&d.model), &d.effort), (Some("haiku"), &None));
        assert_eq!(d.problems, ["환경 변수 CLAUDE_CODE_EFFORT_LEVEL 값을 앱이 몰라요"]);
        assert!(!format!("{d:?}").contains("turbo"));

        t.write(
            "home/.codex/config.toml",
            "profile = \"deep\"\nmodel_reasoning_effort = \"low\"\n\n[profiles.deep]\nmodel_reasoning_effort = \"turbo\"\n",
        );
        let d = codex(&src);
        assert_eq!(d.effort, None, "not the top-level low");
        let config = tilde(&[".codex", "config.toml"]);
        assert_eq!(d.problems, [format!("{config}: \"profiles.deep.model_reasoning_effort\" 값을 앱이 몰라요")]);
        assert!(!format!("{d:?}").contains("turbo"));

        t.write("home/.codex/config.toml", "model_reasoning_effort = \"turbo\"\n");
        assert_eq!(codex(&src).problems, [format!("{config}: \"model_reasoning_effort\" 값을 앱이 몰라요")]);
    }

    /// Test 4: Codex's model is always the app's; its effort from the profile, else the top.
    #[test]
    fn codex_effort_from_profile_top_or_codex_home() {
        let t = TempDir::new();
        let src = sources(&t, &[]);
        let app = Some(Found::new(Runtime::CodexCli.default_model(), Origin::App));
        let d = read(Runtime::CodexCli, Some(&t.0.join("work")), &src, &mut FileCache::default());
        assert_eq!(d, CliDefaults { model: app.clone(), ..CliDefaults::default() });

        let config = tilde(&[".codex", "config.toml"]);
        t.write("home/.codex/config.toml", "model = \"gpt-5.6-terra\"\nmodel_reasoning_effort = \"medium\"\n");
        let d = codex(&src);
        assert_eq!(d.model, app, "config.toml's model is not what runs");
        assert_eq!(d.effort, Some(Found::new("medium", file(config.clone(), "model_reasoning_effort"))));

        t.write(
            "home/.codex/config.toml",
            "profile = \"deep\"\nmodel_reasoning_effort = \"medium\"\n[profiles.deep]\nmodel_reasoning_effort = \"xhigh\"\n\
             [profiles.fast]\nmodel_reasoning_effort = \"low\"\n",
        );
        let key = "profiles.deep.model_reasoning_effort";
        assert_eq!(codex(&src).effort, Some(Found::new("xhigh", file(config.clone(), key))));

        t.write(
            "home/.codex/config.toml",
            "profile = \"plain\"\nmodel_reasoning_effort = \"high\"\n[profiles.plain]\nmodel = \"x\"\n",
        );
        let top = Some(Found::new("high", file(config.clone(), "model_reasoning_effort")));
        assert_eq!(codex(&src).effort, top, "a profile without one");
        t.write("home/.codex/config.toml", "profile = \"gone\"\nmodel_reasoning_effort = \"high\"\n");
        assert_eq!(codex(&src).effort, top, "a profile not written");

        t.write("elsewhere/config.toml", "model_reasoning_effort = \"low\"\n");
        let d = codex(&sources(&t, &[("CODEX_HOME", &t.shown("elsewhere"))]));
        assert_eq!(d.effort, Some(Found::new("low", file(t.shown("elsewhere/config.toml"), "model_reasoning_effort"))));
        assert_eq!(d.model, app);
    }

    /// Test 5: nothing tells Antigravity's defaults.
    #[test]
    fn antigravity_is_not_known() {
        let t = TempDir::new();
        t.write("home/.claude/settings.json", r#"{"model":"opus"}"#);
        let src = sources(&t, &[("ANTHROPIC_MODEL", "opus")]);
        assert_eq!(read(Runtime::Agy, Some(&t.0), &src, &mut FileCache::default()), CliDefaults::default());
    }

    /// Test 6: nothing but the keys read leaves, not even from beside a broken spot.
    #[test]
    fn secrets_never_leave() {
        let t = TempDir::new();
        let src = sources(&t, &[]);
        let check = |d: &CliDefaults| {
            let json = serde_json::to_string(d).unwrap();
            assert!(!json.contains("SECRET") && !json.contains("ANTHROPIC_API_KEY"), "{json}");
            assert!(!format!("{d:?}").contains("SECRET"));
        };

        t.write("home/.claude/settings.json", r#"{"model":"opus","env":{"ANTHROPIC_API_KEY":"sk-test-SECRET"}}"#);
        let d = claude(None, &src);
        assert_eq!(value(&d.model), Some("opus"));
        check(&d);

        t.write("home/.claude/settings.json", r#"{"env":{"ANTHROPIC_API_KEY":"sk-test-SECRET" x}}"#);
        let d = claude(None, &src);
        assert_eq!(d.model, None);
        assert_eq!(d.problems, [format!("{}: 형식이 잘못됐어요 (1:46)", tilde(&[".claude", "settings.json"]))]);
        check(&d);

        t.write("home/.codex/config.toml", "model_reasoning_effort = \"low\"\napi_key = \"sk-test-SECRET\" x\n");
        let d = codex(&src);
        assert_eq!(d.effort, None);
        assert_eq!(d.problems, [format!("{}: 형식이 잘못됐어요 (2:28)", tilde(&[".codex", "config.toml"]))]);
        check(&d);
    }

    /// A file that can't be read ends the search like a broken one, with the kind of error only.
    #[test]
    fn unreadable_file_is_a_problem() {
        let t = TempDir::new();
        let src = sources(&t, &[]);
        t.write("home/.claude/settings.json", r#"{"model":"haiku"}"#);
        fs::create_dir_all(t.0.join("work/.claude/settings.json")).unwrap();
        let d = claude(Some(&t.0.join("work")), &src);
        assert_eq!(d.model, None);
        let shared = t.shown("work/.claude/settings.json");
        assert!(
            matches!(&d.problems[..], [p] if p.starts_with(&format!("{shared}: 읽을 수 없어요 ("))),
            "{:?}",
            d.problems
        );
    }

    /// Test 12: an unchanged file is not parsed again; a new modified time or size is.
    #[test]
    fn cache_reparses_only_changed_files() {
        let t = TempDir::new();
        let src = sources(&t, &[]);
        let path = t.write("home/.claude/settings.json", r#"{"model":"opus"}"#);
        let mut cache = FileCache::default();
        let model = |cache: &mut FileCache| read(Runtime::ClaudeCli, None, &src, cache).model.map(|f| f.value);

        assert_eq!(model(&mut cache).as_deref(), Some("opus"));
        assert_eq!(model(&mut cache).as_deref(), Some("opus"));
        assert_eq!(cache.parses, 1, "the second read used the cache");

        // Same size, an older time: only the time tells.
        let stamp = fs::metadata(&path).unwrap().modified().unwrap() - Duration::from_secs(3600);
        fs::write(&path, r#"{"model":"haik"}"#).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
        assert_eq!(model(&mut cache).as_deref(), Some("haik"));
        assert_eq!(cache.parses, 2);

        // The same time, a new size: the size tells.
        fs::write(&path, r#"{"model":"sonnet"}"#).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
        assert_eq!(model(&mut cache).as_deref(), Some("sonnet"));
        assert_eq!(model(&mut cache).as_deref(), Some("sonnet"));
        assert_eq!(cache.parses, 3);

        fs::remove_file(&path).unwrap();
        assert_eq!(model(&mut cache), None);
        assert!(cache.files.is_empty(), "a file gone is forgotten");
    }

    /// Under `cfg(test)` the machine's own settings are never read (2.3, test 14).
    #[test]
    fn real_sources_are_empty_in_tests() {
        let src = Sources::real();
        assert!(src.home.is_none() && src.env.is_empty() && src.managed.is_none());
        assert_eq!(read(Runtime::ClaudeCli, None, &src, &mut FileCache::default()), CliDefaults::default());
    }
}
