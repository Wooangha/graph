//! Which model each Claude setting really ran as on this machine (`docs/model-version-spec.md` 2):
//! the CLI names it with every answer. Shared by every graph of the backend, so one agent's turn
//! tells the version of every agent with the same setting.
//!
//! Locks: a graph's `State` may be held while the table is looked at, never while a row is noted:
//! [`ModelsSeen::note`] can write the file. A write takes `writing`, then the table only to copy
//! it: nothing is written while the table or a graph is locked.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::scheduler::Ev;
use super::state::State;
use crate::capabilities::{SeenModel, claude_label_or_id, ran_as};
use crate::model::{AgentNode, Runtime};

/// The file in the store folder that keeps the table over a restart.
pub const MODELS_SEEN_FILE: &str = "models-seen.json";

/// A row not seen for this long is forgotten.
const FORGET_AFTER_MS: i64 = 180 * 86_400_000;
/// The rows last seen longest ago go when there are more.
const MAX_ROWS: usize = 64;
/// A row whose time in the file is older than this is written again when it is seen.
const SAVE_AFTER_MS: i64 = 3_600_000;

#[derive(Default, Serialize, Deserialize)]
struct SavedModels {
    #[serde(default)]
    models: Vec<SeenModel>,
}

struct Row {
    seen: SeenModel,
    /// Its time in the file; `None` while the file doesn't have it.
    saved_ms: Option<i64>,
}

#[derive(Default)]
struct Table {
    /// The one seen last is at the end.
    rows: Vec<Row>,
    /// Counts the changes the file should have, and the last of them it has.
    change: u64,
    saved: u64,
}

impl Table {
    fn list(&self) -> Vec<SeenModel> {
        self.rows.iter().map(|r| r.seen.clone()).collect()
    }

    /// Drops the rows that are too old or too many. Returns whether there were any.
    fn prune(&mut self, now_ms: i64) -> bool {
        let before = self.rows.len();
        self.rows.retain(|r| now_ms.saturating_sub(r.seen.ms) <= FORGET_AFTER_MS);
        let over = self.rows.len().saturating_sub(MAX_ROWS);
        self.rows.drain(..over);
        self.rows.len() != before
    }
}

type Writer = dyn Fn(&Path, &[u8]) -> anyhow::Result<()> + Send + Sync;

/// Shared by the runtimes of every loaded graph, like [`super::RuntimeBlocks`].
pub struct ModelsSeen {
    table: Mutex<Table>,
    /// Held while the file is written: one writer at a time, each with the table as it is then.
    writing: Mutex<()>,
    /// Where the table is saved; `None` keeps it in memory only.
    file: Option<PathBuf>,
    write: Box<Writer>,
}

impl Default for ModelsSeen {
    fn default() -> Self {
        Self {
            table: Mutex::default(),
            writing: Mutex::default(),
            file: None,
            write: Box::new(crate::store::write_atomic),
        }
    }
}

impl ModelsSeen {
    /// Reads the table saved in `file`; a missing file is an empty table, and so is a broken one.
    pub fn open(file: PathBuf, now_ms: i64) -> Self {
        let mut models = read_file(&file).unwrap_or_else(|e| {
            crate::daemon_log::line(&format!("{MODELS_SEEN_FILE} 을 읽지 못해서 빈 표로 시작해요: {e}"));
            Vec::new()
        });
        for m in &mut models {
            // From a clock that ran ahead: it would stay the newest, and never grow old.
            m.ms = m.ms.min(now_ms);
        }
        models.sort_by_key(|m| m.ms);
        let mut table = Table::default();
        table.rows = models.into_iter().map(|seen| Row { saved_ms: Some(seen.ms), seen }).collect();
        table.change = u64::from(table.prune(now_ms));
        let pruned = table.change;
        let seen = Self { table: Mutex::new(table), file: Some(file), ..Self::default() };
        seen.save(pruned);
        seen
    }

    /// Writes with `write` instead of the store's own way.
    #[cfg(test)]
    pub(super) fn writing_with(
        mut self,
        write: impl Fn(&Path, &[u8]) -> anyhow::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.write = Box::new(write);
        self
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every row, the one seen last at the end.
    pub fn list(&self) -> Vec<SeenModel> {
        self.table().list()
    }

    /// What `asked` last ran as.
    pub fn ran_as(&self, asked: &str) -> Option<SeenModel> {
        ran_as(&self.list(), asked).cloned()
    }

    /// `asked` ran as `id` at `now_ms`. Writes the file when it should have that; a failed write
    /// is logged and tried again with the next row noted. Call it holding no graph's state.
    pub(crate) fn note(&self, asked: &str, id: &str, now_ms: i64) {
        if let Some(change) = self.add(asked, id, now_ms) {
            self.save(change);
        }
    }

    /// Notes the row in memory. Returns the change the file still has to get, if any.
    fn add(&self, asked: &str, id: &str, now_ms: i64) -> Option<u64> {
        let mut table = self.table();
        let newest = ran_as(&table.list(), asked).cloned();
        // Never before what is there: a clock set back must not leave the older version on top.
        let ms = newest.as_ref().map_or(now_ms, |n| now_ms.max(n.ms));
        let known = table.rows.iter().position(|r| r.seen.asked == asked && r.seen.id == id);
        let saved_ms = known.and_then(|i| table.rows.remove(i).saved_ms);
        table.rows.push(Row { seen: SeenModel { asked: asked.to_string(), id: id.to_string(), ms }, saved_ms });
        table.prune(now_ms);
        if newest.is_none_or(|n| n.id != id) || saved_ms.is_none_or(|t| ms.saturating_sub(t) > SAVE_AFTER_MS) {
            table.change += 1;
        }
        (table.change > table.saved).then_some(table.change)
    }

    /// Makes the file have `change`. Two turns can come here at once: the copy is taken only once
    /// it is this writer's turn, so the last write always has the newest table, and a writer whose
    /// change went with the one before writes nothing.
    fn save(&self, change: u64) {
        let Some(file) = &self.file else { return };
        let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let (models, copied) = {
            let table = self.table();
            if table.saved >= change {
                return;
            }
            (table.list(), table.change)
        };
        let saved = SavedModels { models };
        let written =
            serde_json::to_vec_pretty(&saved).map_err(anyhow::Error::from).and_then(|b| (self.write)(file, &b));
        if let Err(e) = written {
            crate::daemon_log::line(&format!("{MODELS_SEEN_FILE} 저장 실패: {e:#}"));
            return;
        }
        let mut table = self.table();
        table.saved = copied;
        for row in &mut table.rows {
            if let Some(s) = saved.models.iter().find(|s| s.asked == row.seen.asked && s.id == row.seen.id) {
                row.saved_ms = Some(s.ms);
            }
        }
    }
}

fn read_file(file: &Path) -> Result<Vec<SeenModel>, String> {
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice::<SavedModels>(&bytes).map(|s| s.models).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// A model a turn just named, to note once the graph's state is unlocked.
pub(super) struct Sighting {
    models: Arc<ModelsSeen>,
    asked: String,
    id: String,
}

impl Sighting {
    pub(super) fn note(self) {
        self.models.note(&self.asked, &self.id, chrono::Utc::now().timestamp_millis());
    }
}

impl State {
    /// What `cfg`'s CLI is asked to run: its own model, the project's, or the one its settings
    /// name; "" when none does. A folder the snapshot doesn't have (a stand-in's: it is read for
    /// the agents' own CLIs) goes by the machine's settings.
    fn asked_model(&self, cfg: &AgentNode) -> String {
        let cli = self.cli_defaults(cfg).or_else(|| self.defaults.get(cfg.runtime, None));
        super::defaults::agent_model(&self.graph, cfg, cli.as_ref()).0
    }

    /// A turn of `id` starts on `cfg`: fixes what it asked for, as the settings can change while
    /// it runs.
    pub(super) fn begin_model(&mut self, id: u64, cfg: &AgentNode) {
        let asked = self.asked_model(cfg);
        if let Some(n) = self.nodes.get_mut(&id) {
            (n.turn_asked, n.turn_model) = (asked, None);
        }
    }

    /// Takes the model `id`'s turn named out of `events`, and returns it if the turn didn't name
    /// it just before.
    pub(super) fn take_model(&mut self, id: u64, events: &mut Vec<Ev>) -> Option<Sighting> {
        let mut named = None;
        events.retain_mut(|event| match event {
            Ev::Model(model) => {
                named = Some(std::mem::take(model));
                false
            }
            _ => true,
        });
        let n = self.nodes.get_mut(&id)?;
        let model = named.filter(|m| n.turn_model.as_ref() != Some(m))?;
        n.turn_model = Some(model.clone());
        Some(Sighting { models: self.models.clone(), asked: n.turn_asked.clone(), id: model })
    }

    /// The version `node`'s model last ran as on this machine, for `list_peers` (spec 5): Claude
    /// only, as the other CLIs' model names have it.
    pub(super) fn model_version(&self, node: &AgentNode) -> Option<String> {
        if node.runtime != Runtime::ClaudeCli {
            return None;
        }
        Some(claude_label_or_id(&self.models.ran_as(&self.asked_model(node))?.id))
    }
}

/// The line that ends a Claude turn (spec 4.5): the model that answered last, if it was named, and
/// the cost.
pub(super) fn turn_end_line(model: Option<&str>, cost: Option<f64>) -> String {
    let model = model.map(|id| format!("{} · ", claude_label_or_id(id))).unwrap_or_default();
    let cost = cost.map_or_else(|| "비용을 확인하지 못했어요".to_string(), |cost| format!("비용 ${cost:.4}"));
    format!("턴 종료 · {model}{cost}")
}
