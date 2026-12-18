//! What the CLIs use when an agent leaves its model or effort empty (`docs/runtime-defaults-spec.md`
//! 2, 5): read from their settings files outside every lock, kept as a snapshot that `list_peers`,
//! profiles and usage-limit checks look at, and sent to editors in `/api/health`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::model::{AgentNode, Graph, Runtime};

pub use super::defaults_read::{FileCache, Sources};

/// One CLI's own defaults on one machine, for one working folder or none (2.1). `None`: not known.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CliDefaults {
    pub model: Option<Found>,
    pub effort: Option<Found>,
    /// Files that couldn't be read and why, for the editor's tooltip. Never a file's contents.
    pub problems: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub value: String,
    #[serde(default)]
    pub from: Origin,
}

/// Where a default was read (the spec's `From`; named so it doesn't hide `std::convert::From`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// The app's fixed value (the Codex model).
    App,
    /// The backend's environment, or a settings file's `env` block.
    Env { name: String },
    /// `path` with the home folder written `~`.
    File { path: String, key: String },
    /// A kind a newer backend added.
    #[default]
    #[serde(other)]
    Unknown,
}

impl Found {
    pub fn new(value: impl Into<String>, from: Origin) -> Self {
        Self { value: value.into(), from }
    }
}

type Key = (Runtime, Option<PathBuf>);
type Reader = dyn Fn(Runtime, Option<&Path>, &Sources, &mut FileCache) -> CliDefaults + Send + Sync;

/// The defaults of every CLI on this machine, shared by the runtimes of all loaded graphs like
/// [`super::RuntimeBlocks`]. Its snapshot lock is the last one: taken after a graph's state and
/// the blocks, and nothing is read or locked while holding it (2.3).
pub struct RuntimeDefaults {
    snapshot: Mutex<HashMap<Key, CliDefaults>>,
    /// Held while reading files, never together with a graph's state or the snapshot.
    reading: Mutex<(Sources, FileCache)>,
    read: Box<Reader>,
}

impl Default for RuntimeDefaults {
    /// Empty, reading this machine's files when refreshed (none under `cfg(test)`).
    fn default() -> Self {
        Self::new(Sources::real())
    }
}

impl RuntimeDefaults {
    pub fn new(sources: Sources) -> Self {
        Self {
            snapshot: Mutex::default(),
            reading: Mutex::new((sources, FileCache::default())),
            read: Box::new(super::defaults_read::read),
        }
    }

    /// A snapshot set by hand, whose reader fails the test if anything asks it to read.
    #[cfg(test)]
    pub fn with(entries: impl IntoIterator<Item = (Runtime, Option<PathBuf>, CliDefaults)>) -> Self {
        let me = Self {
            snapshot: Mutex::default(),
            reading: Mutex::new((Sources::default(), FileCache::default())),
            read: Box::new(|_, _, _, _| panic!("the snapshot was read while it should only be looked at")),
        };
        me.snapshot.lock().unwrap().extend(entries.into_iter().map(|(rt, dir, d)| ((rt, dir), d)));
        me
    }

    /// Where the files are read from from now on (tests: a temporary home).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_sources(&self, sources: Sources) {
        *self.reading.lock().unwrap_or_else(|e| e.into_inner()) = (sources, FileCache::default());
    }

    /// The snapshot's value for `runtime` in `workdir` (`None`: the machine's own). Not there yet
    /// (an agent just added, a folder just changed): not known.
    pub fn get(&self, runtime: Runtime, workdir: Option<&Path>) -> Option<CliDefaults> {
        let key = (runtime, workdir.map(Path::to_path_buf));
        self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned()
    }

    /// The snapshot's value for `node` in `graph`.
    pub fn for_node(&self, graph: &Graph, node: &AgentNode) -> Option<CliDefaults> {
        self.get(node.runtime, graph.workdir_for(node).as_deref())
    }

    /// Reads the machine's defaults of every CLI and those of `nodes` (runtime, working folder),
    /// and makes them the snapshot. Call it holding no lock.
    pub fn refresh(&self, nodes: impl IntoIterator<Item = (Runtime, Option<PathBuf>)>) {
        let mut keys: Vec<Key> = Runtime::ALL.iter().map(|rt| (*rt, None)).collect();
        for key in nodes {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        let mut reading = self.reading.lock().unwrap_or_else(|e| e.into_inner());
        let (sources, cache) = &mut *reading;
        let fresh: HashMap<Key, CliDefaults> = keys
            .into_iter()
            .map(|(rt, dir)| {
                let found = (self.read)(rt, dir.as_deref(), sources, cache);
                ((rt, dir), found)
            })
            .collect();
        // Still holding `reading`: a refresh that began earlier with older keys can't land after.
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
    }
}

/// Where an agent's model or effort comes from, for `list_peers` (5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Agent,
    Graph,
    Cli,
    App,
    Unknown,
}

impl Pick {
    pub fn as_str(self) -> &'static str {
        match self {
            Pick::Agent => "agent",
            Pick::Graph => "graph",
            Pick::Cli => "cli",
            Pick::App => "app",
            Pick::Unknown => "unknown",
        }
    }
}

/// The model an agent runs with and where it comes from: its own, else the project's, else its
/// CLI's (`""` and `Unknown` when not known). With `cli` `None` it is [`Graph::model_for`].
pub fn agent_model(graph: &Graph, node: &AgentNode, cli: Option<&CliDefaults>) -> (String, Pick) {
    let project = graph.default_models.get(&node.runtime).map(|m| m.trim()).unwrap_or_default();
    pick(node.model.trim(), project, cli.and_then(|c| c.model.as_ref()))
}

/// The effort an agent runs with and where it comes from, like [`agent_model`].
pub fn agent_effort(graph: &Graph, node: &AgentNode, cli: Option<&CliDefaults>) -> (String, Pick) {
    let project = graph.default_efforts.get(&node.runtime).map(|e| e.trim()).unwrap_or_default();
    pick(node.effort.trim(), project, cli.and_then(|c| c.effort.as_ref()))
}

fn pick(own: &str, project: &str, cli: Option<&Found>) -> (String, Pick) {
    if !own.is_empty() {
        (own.to_string(), Pick::Agent)
    } else if !project.is_empty() {
        (project.to_string(), Pick::Graph)
    } else if let Some(found) = cli {
        let from = if found.from == Origin::App { Pick::App } else { Pick::Cli };
        (found.value.clone(), from)
    } else {
        (String::new(), Pick::Unknown)
    }
}
