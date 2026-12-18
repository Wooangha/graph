//! Reading the CLIs' settings files for their defaults (`docs/runtime-defaults-spec.md` 2.2, 2.3).
//! Only the keys named there are read; nothing else from a file, nor a parser's message, leaves.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::model::Runtime;

use super::defaults::CliDefaults;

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
    /// This machine's; nothing under `cfg(test)`, so a developer's own settings stay out of tests.
    pub fn real() -> Self {
        if cfg!(test) {
            return Self::default();
        }
        todo!("b-dev")
    }
}

/// What was parsed from each file, kept while its (modified time, size) stays the same.
#[derive(Default)]
pub struct FileCache {
    #[allow(dead_code)]
    files: HashMap<PathBuf, ()>,
}

/// `runtime`'s defaults in `workdir` (`None`: the machine's own, without working-folder files).
pub fn read(runtime: Runtime, workdir: Option<&Path>, sources: &Sources, cache: &mut FileCache) -> CliDefaults {
    let _ = (runtime, workdir, sources, cache);
    CliDefaults::default()
}
