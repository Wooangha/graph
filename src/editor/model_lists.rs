//! Machine-scoped model catalogs. No CLI, network or UI work runs in these state transitions.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::capabilities::{AgyFamily, agy_split};
use crate::machines::MachineId;
use crate::model::{ModelCatalog, ModelList, Runtime};
use crate::runtime::health::{HealthReport, LoginState};

const PENDING_RETRY: Duration = Duration::from_secs(1);
const ERROR_RETRY: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq)]
pub(super) enum ModelSource {
    Local,
    Loading,
    Remote(Vec<(String, String)>),
}

impl ModelSource {
    pub(super) fn options_with(
        self,
        local: impl FnOnce() -> Option<Vec<(String, String)>>,
    ) -> Option<Vec<(String, String)>> {
        match self {
            Self::Local => local(),
            Self::Loading => None,
            Self::Remote(models) => Some(models),
        }
    }
}

pub(super) enum ModelReply {
    Catalog(ModelCatalog),
    Unsupported,
    Failed,
}

impl ModelReply {
    pub(super) fn from_result(result: anyhow::Result<ModelCatalog>) -> Self {
        match result {
            Ok(catalog) => Self::Catalog(catalog),
            Err(e) if e.downcast_ref::<crate::remote::RemoteApiError>().is_some_and(|e| e.status == 404) => {
                Self::Unsupported
            }
            Err(_) => Self::Failed,
        }
    }
}

#[derive(Default)]
pub(super) struct ModelLists(HashMap<MachineId, MachineModels>);

impl ModelLists {
    pub(super) fn machine(&mut self, id: MachineId, epoch: u64) -> &mut MachineModels {
        let state = self.0.entry(id).or_default();
        if state.epoch != Some(epoch) {
            state.epoch = Some(epoch);
            state.unsupported = false;
            state.failed = false;
            state.invalidate();
        }
        state
    }

    pub(super) fn forget(&mut self, id: &MachineId) {
        self.0.remove(id);
    }

    pub(super) fn observe_health(&mut self, id: MachineId, epoch: u64, report: &HealthReport) -> Vec<Runtime> {
        let remote = id != MachineId::Local;
        let state = self.machine(id, epoch);
        let first_report = report
            .runtimes
            .iter()
            .any(|h| h.runtime != Runtime::ClaudeCli && h.status != "checking" && !state.seen.contains_key(&h.runtime));
        let changed = state.observe_health(report);
        // The first model request may have finished before the backend's first health scan.
        if remote && (first_report || !changed.is_empty()) {
            state.invalidate();
        }
        changed
    }

    pub(super) fn source(&self, id: &MachineId, epoch: u64, connected: bool, rt: Runtime) -> ModelSource {
        if *id == MachineId::Local || rt == Runtime::ClaudeCli {
            return ModelSource::Local;
        }
        let Some(state) = self.0.get(id) else {
            return if connected { ModelSource::Loading } else { ModelSource::Local };
        };
        let same_connection = state.epoch == Some(epoch);
        if same_connection && state.unsupported {
            return ModelSource::Local;
        }
        if let Some(catalog) = &state.catalog {
            let list = match rt {
                Runtime::CodexCli => &catalog.codex,
                Runtime::Agy => &catalog.agy,
                Runtime::ClaudeCli => unreachable!(),
            };
            if !list.models.is_empty() {
                return ModelSource::Remote(list.models.clone());
            }
            if !list.pending {
                return ModelSource::Local;
            }
        }
        if !connected || (same_connection && state.failed) { ModelSource::Local } else { ModelSource::Loading }
    }
}

#[derive(Default)]
pub(super) struct MachineModels {
    epoch: Option<u64>,
    catalog: Option<ModelCatalog>,
    unsupported: bool,
    failed: bool,
    needs_fetch: bool,
    serial: u64,
    in_flight: Option<u64>,
    retry_at: Option<Instant>,
    seen: HashMap<Runtime, (Option<String>, LoginState)>,
}

impl MachineModels {
    pub(super) fn invalidate(&mut self) {
        self.serial += 1;
        self.in_flight = None;
        self.retry_at = None;
        self.needs_fetch = true;
    }

    pub(super) fn begin(&mut self, connected: bool, now: Instant) -> Option<u64> {
        if !connected {
            if self.in_flight.is_some() {
                self.invalidate();
            }
            return None;
        }
        if !self.needs_fetch || self.unsupported || self.in_flight.is_some() || self.retry_at.is_some_and(|at| now < at)
        {
            return None;
        }
        self.serial += 1;
        self.in_flight = Some(self.serial);
        Some(self.serial)
    }

    pub(super) fn finish(&mut self, epoch: u64, serial: u64, reply: ModelReply, now: Instant) -> bool {
        if self.epoch != Some(epoch) || self.in_flight != Some(serial) {
            return false;
        }
        self.in_flight = None;
        match reply {
            ModelReply::Catalog(mut catalog) => {
                let pending = catalog.codex.pending || catalog.agy.pending;
                let invalid = [&catalog.codex, &catalog.agy].iter().any(|list| !list.pending && list.models.is_empty());
                if let Some(old) = &self.catalog {
                    keep_previous_models(&mut catalog.codex, &old.codex);
                    keep_previous_models(&mut catalog.agy, &old.agy);
                }
                self.catalog = Some(catalog);
                self.failed = false;
                self.needs_fetch = pending || invalid;
                self.retry_at = if pending { Some(now + PENDING_RETRY) } else { invalid.then_some(now + ERROR_RETRY) };
            }
            ModelReply::Unsupported => {
                self.unsupported = true;
                self.needs_fetch = false;
                self.retry_at = None;
            }
            ModelReply::Failed => {
                self.failed = true;
                self.needs_fetch = true;
                self.retry_at = Some(now + ERROR_RETRY);
            }
        }
        true
    }

    pub(super) fn observe_health(&mut self, report: &HealthReport) -> Vec<Runtime> {
        let mut changed = Vec::new();
        for h in report.runtimes.iter().filter(|h| h.runtime != Runtime::ClaudeCli && h.status != "checking") {
            let now = (h.version.clone(), h.login);
            if self.seen.insert(h.runtime, now.clone()).is_some_and(|old| old != now) {
                changed.push(h.runtime);
            }
        }
        changed
    }
}

fn keep_previous_models(new: &mut ModelList, old: &ModelList) {
    if new.models.is_empty() {
        new.models.clone_from(&old.models);
    }
}

/// Only fold an id into a family if the exact id is selectable in this catalog.
pub(super) fn agy_current<'a>(known: &[(String, String)], model: &'a str) -> (&'a str, Option<&'static str>) {
    if known.iter().any(|(id, _)| id == model) { agy_split(model) } else { (model, None) }
}

pub(super) fn agy_pick(families: &[AgyFamily], base: String, suffix: Option<&str>, current: &str) -> String {
    if base == current {
        return base;
    }
    match families.iter().find(|f| f.base == base) {
        Some(f) if !f.efforts.is_empty() => {
            let e = suffix
                .filter(|s| f.efforts.contains(s))
                .or_else(|| f.efforts.iter().copied().find(|e| *e == "medium"))
                .unwrap_or(f.efforts[0]);
            format!("{base}-{e}")
        }
        _ => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::agy_families;
    use crate::runtime::health::RuntimeHealth;

    fn remote(name: &str) -> MachineId {
        MachineId::Remote(name.into())
    }

    fn options(name: &str) -> Vec<(String, String)> {
        vec![(String::new(), "기본값".into()), (name.into(), name.into())]
    }

    fn catalog(name: &str, pending: bool) -> ModelCatalog {
        ModelCatalog {
            codex: ModelList { models: options(name), pending },
            agy: ModelList { models: options(&format!("{name}-high")), pending },
        }
    }

    fn empty_pending() -> ModelCatalog {
        ModelCatalog {
            codex: ModelList { models: vec![], pending: true },
            agy: ModelList { models: vec![], pending: true },
        }
    }

    fn finish(state: &mut MachineModels, epoch: u64, reply: ModelReply, now: Instant) {
        let serial = state.begin(true, now).unwrap();
        assert!(state.finish(epoch, serial, reply, now));
    }

    fn health(rt: Runtime, version: Option<&str>, login: LoginState) -> HealthReport {
        HealthReport {
            checked_ms: 0,
            runtimes: vec![RuntimeHealth {
                status: "available".into(),
                version: version.map(String::from),
                login,
                ..RuntimeHealth::checking(rt)
            }],
            workdirs: vec![],
            actions: vec![],
        }
    }

    #[test]
    fn local_and_remote_options_use_their_own_catalogs() {
        let now = Instant::now();
        let id = remote("one");
        let mut lists = ModelLists::default();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(catalog("remote", false)), now);
        let local = lists.source(&MachineId::Local, 0, true, Runtime::CodexCli);
        assert_eq!(local.options_with(|| Some(options("local"))), Some(options("local")));
        let remote = lists.source(&id, 1, true, Runtime::CodexCli);
        assert_eq!(remote.options_with(|| panic!("remote must not read local CLI")), Some(options("remote")));
        assert_eq!(lists.source(&id, 1, true, Runtime::ClaudeCli), ModelSource::Local);
        assert_eq!(lists.source(&id, 1, true, Runtime::Agy), ModelSource::Remote(options("remote-high")));
    }

    #[test]
    fn switching_machines_never_shows_another_machines_options() {
        let now = Instant::now();
        let a = remote("a");
        let b = remote("b");
        let mut lists = ModelLists::default();
        let token = lists.machine(a.clone(), 1).begin(true, now).unwrap();
        assert_eq!(lists.source(&b, 2, true, Runtime::CodexCli), ModelSource::Loading);
        finish(lists.machine(b.clone(), 2), 2, ModelReply::Catalog(catalog("b", false)), now);
        assert!(lists.machine(a.clone(), 1).finish(1, token, ModelReply::Catalog(catalog("a", false)), now));
        assert_eq!(lists.source(&b, 2, true, Runtime::CodexCli), ModelSource::Remote(options("b")));
        assert_eq!(lists.source(&a, 1, true, Runtime::CodexCli), ModelSource::Remote(options("a")));
    }

    #[test]
    fn unsupported_catalog_falls_back_once_per_connection() {
        let now = Instant::now();
        let id = remote("old");
        let mut lists = ModelLists::default();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Unsupported, now);
        assert_eq!(lists.source(&id, 1, true, Runtime::CodexCli), ModelSource::Local);
        lists.machine(id.clone(), 1).invalidate();
        assert!(lists.machine(id.clone(), 1).begin(true, now + ERROR_RETRY).is_none());
        assert_eq!(lists.source(&id, 2, true, Runtime::CodexCli), ModelSource::Loading);
        assert!(lists.machine(id, 2).begin(true, now).is_some());
    }

    #[test]
    fn only_http_404_means_unsupported_not_protocol_or_other_http_errors() {
        use crate::remote::RemoteApiError;
        assert!(matches!(
            ModelReply::from_result(Err(RemoteApiError::refused(404, "old").into())),
            ModelReply::Unsupported
        ));
        for status in [401, 403, 500] {
            assert!(matches!(
                ModelReply::from_result(Err(RemoteApiError::refused(status, "error").into())),
                ModelReply::Failed
            ));
        }
        assert!(matches!(ModelReply::from_result(Err(anyhow::anyhow!("broken JSON"))), ModelReply::Failed));
    }

    #[test]
    fn errors_and_disconnects_without_a_catalog_fall_back_with_backoff() {
        let now = Instant::now();
        let id = remote("one");
        let mut lists = ModelLists::default();
        assert_eq!(lists.source(&id, 1, false, Runtime::CodexCli), ModelSource::Local);
        assert_eq!(lists.source(&id, 1, true, Runtime::CodexCli), ModelSource::Loading);
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Failed, now);
        assert_eq!(lists.source(&id, 1, true, Runtime::CodexCli), ModelSource::Local);
        assert!(lists.machine(id.clone(), 1).begin(true, now + PENDING_RETRY).is_none());
        assert!(lists.machine(id.clone(), 1).begin(false, now + ERROR_RETRY).is_none());
        assert!(lists.machine(id, 1).begin(true, now + ERROR_RETRY).is_some());
    }

    #[test]
    fn pending_catalog_retries_after_one_second_and_keeps_previous_models() {
        let now = Instant::now();
        let id = remote("one");
        let mut lists = ModelLists::default();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(empty_pending()), now);
        assert_eq!(lists.source(&id, 1, true, Runtime::CodexCli), ModelSource::Loading);
        assert!(lists.machine(id.clone(), 1).begin(true, now).is_none());
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(catalog("old", false)), now + PENDING_RETRY);
        assert!(lists.machine(id.clone(), 1).begin(true, now + ERROR_RETRY).is_none());
        lists.machine(id.clone(), 1).invalidate();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(empty_pending()), now + ERROR_RETRY);
        assert_eq!(lists.source(&id, 1, true, Runtime::CodexCli), ModelSource::Remote(options("old")));
        assert!(lists.machine(id.clone(), 1).begin(true, now + ERROR_RETRY).is_none());
        assert!(lists.machine(id, 1).begin(true, now + ERROR_RETRY + PENDING_RETRY).is_some());
    }

    #[test]
    fn empty_completed_catalog_falls_back_to_local_with_error_backoff() {
        let now = Instant::now();
        let id = remote("empty");
        let mut lists = ModelLists::default();
        let mut response = empty_pending();
        response.codex.pending = false;
        response.agy.pending = false;
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(response), now);
        for rt in [Runtime::CodexCli, Runtime::Agy] {
            assert_eq!(lists.source(&id, 1, true, rt), ModelSource::Local);
        }
        assert!(lists.machine(id.clone(), 1).begin(true, now + PENDING_RETRY).is_none());
        assert!(lists.machine(id, 1).begin(true, now + ERROR_RETRY).is_some());
    }

    #[test]
    fn empty_completed_list_keeps_previous_models_and_accepts_other_runtimes_new_models() {
        let now = Instant::now();
        for invalid_rt in [Runtime::CodexCli, Runtime::Agy] {
            let id = remote("partial");
            let mut lists = ModelLists::default();
            finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(catalog("old", false)), now);
            lists.machine(id.clone(), 1).invalidate();
            let mut response = catalog("new", false);
            if invalid_rt == Runtime::CodexCli {
                response.codex.models.clear();
            } else {
                response.agy.models.clear();
            }
            finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(response), now);
            let (codex, agy) = if invalid_rt == Runtime::CodexCli { ("old", "new-high") } else { ("new", "old-high") };
            assert_eq!(lists.source(&id, 1, true, Runtime::CodexCli), ModelSource::Remote(options(codex)));
            assert_eq!(lists.source(&id, 1, true, Runtime::Agy), ModelSource::Remote(options(agy)));
            assert!(lists.machine(id.clone(), 1).begin(true, now + PENDING_RETRY).is_none());
            finish(
                lists.machine(id.clone(), 1),
                1,
                ModelReply::Catalog(catalog("recovered", false)),
                now + ERROR_RETRY,
            );
            assert_eq!(lists.source(&id, 1, true, Runtime::CodexCli), ModelSource::Remote(options("recovered")));
            assert_eq!(lists.source(&id, 1, true, Runtime::Agy), ModelSource::Remote(options("recovered-high")));
            assert!(lists.machine(id, 1).begin(true, now + ERROR_RETRY + ERROR_RETRY).is_none());
        }
    }

    #[test]
    fn empty_completed_list_does_not_hide_another_runtimes_pending_state() {
        let now = Instant::now();
        for invalid_rt in [Runtime::CodexCli, Runtime::Agy] {
            let id = remote("partial");
            let mut lists = ModelLists::default();
            let mut response = empty_pending();
            let pending_rt = if invalid_rt == Runtime::CodexCli {
                response.codex.pending = false;
                Runtime::Agy
            } else {
                response.agy.pending = false;
                Runtime::CodexCli
            };
            finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(response), now);
            assert_eq!(lists.source(&id, 1, true, invalid_rt), ModelSource::Local);
            assert_eq!(lists.source(&id, 1, true, pending_rt), ModelSource::Loading);
            assert!(lists.machine(id.clone(), 1).begin(true, now).is_none());
            assert!(lists.machine(id, 1).begin(true, now + PENDING_RETRY).is_some());
        }
    }

    #[test]
    fn a_received_catalog_survives_failure_disconnect_and_reconnect() {
        let now = Instant::now();
        let id = remote("one");
        let mut lists = ModelLists::default();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(catalog("last", false)), now);
        lists.machine(id.clone(), 1).invalidate();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Failed, now);
        for (epoch, connected) in [(1, true), (2, false), (3, true)] {
            assert_eq!(lists.source(&id, epoch, connected, Runtime::CodexCli), ModelSource::Remote(options("last")));
        }
        assert!(lists.machine(id, 3).begin(true, now).is_some());
    }

    #[test]
    fn reconnect_and_health_invalidation_reject_older_responses() {
        let now = Instant::now();
        let id = remote("one");
        let mut lists = ModelLists::default();
        let old = lists.machine(id.clone(), 1).begin(true, now).unwrap();
        let state = lists.machine(id.clone(), 2);
        let new = state.begin(true, now).unwrap();
        assert!(!state.finish(1, old, ModelReply::Catalog(catalog("old", false)), now));
        state.invalidate();
        let latest = state.begin(true, now).unwrap();
        assert!(!state.finish(2, new, ModelReply::Catalog(catalog("old", false)), now));
        assert!(state.finish(2, latest, ModelReply::Catalog(catalog("new", false)), now));
        state.invalidate();
        let another = state.begin(true, now).unwrap();
        assert_ne!(another, latest);
        assert!(!state.finish(2, latest, ModelReply::Catalog(catalog("old", false)), now));
        assert_eq!(lists.source(&id, 2, true, Runtime::CodexCli), ModelSource::Remote(options("new")));
    }

    #[test]
    fn health_changes_refresh_only_that_machines_catalog() {
        let now = Instant::now();
        for rt in [Runtime::CodexCli, Runtime::Agy] {
            let a = remote("a");
            let b = remote("b");
            let mut lists = ModelLists::default();
            let mut report = health(rt, None, LoginState::Needed);
            assert!(lists.observe_health(a.clone(), 1, &report).is_empty());
            assert!(lists.observe_health(b.clone(), 2, &report).is_empty());
            finish(lists.machine(a.clone(), 1), 1, ModelReply::Catalog(catalog("a", false)), now);
            finish(lists.machine(b.clone(), 2), 2, ModelReply::Catalog(catalog("b", false)), now);
            for (version, login) in
                [("1.0", LoginState::Needed), ("2.0", LoginState::Needed), ("2.0", LoginState::Ready)]
            {
                report = health(rt, Some(version), login);
                assert_eq!(lists.observe_health(a.clone(), 1, &report), vec![rt]);
                assert!(lists.machine(b.clone(), 2).begin(true, now).is_none());
                finish(lists.machine(a.clone(), 1), 1, ModelReply::Catalog(catalog("a", false)), now);
                assert!(lists.observe_health(a.clone(), 1, &report).is_empty());
                assert!(lists.machine(a.clone(), 1).begin(true, now).is_none());
            }
        }
    }

    #[test]
    fn first_remote_health_requeries_a_catalog_received_before_the_health_scan() {
        let now = Instant::now();
        let id = remote("one");
        let mut lists = ModelLists::default();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(catalog("before-scan", false)), now);
        assert!(lists.machine(id.clone(), 1).begin(true, now).is_none());
        let report = health(Runtime::CodexCli, Some("1"), LoginState::Ready);
        assert!(lists.observe_health(id.clone(), 1, &report).is_empty());
        assert!(lists.machine(id.clone(), 1).begin(true, now).is_some());
        let updated = health(Runtime::CodexCli, Some("2"), LoginState::Ready);
        assert_eq!(lists.observe_health(id, 2, &updated), vec![Runtime::CodexCli]);
    }

    #[test]
    fn local_health_baselines_and_remote_health_never_mix() {
        let id = remote("one");
        let mut lists = ModelLists::default();
        let initial = health(Runtime::CodexCli, Some("1"), LoginState::Needed);
        assert!(lists.observe_health(MachineId::Local, 0, &initial).is_empty());
        let remote_report = health(Runtime::CodexCli, Some("9"), LoginState::Ready);
        assert!(lists.observe_health(id.clone(), 1, &remote_report).is_empty());
        assert!(lists.observe_health(MachineId::Local, 0, &initial).is_empty());
        let mut checking = initial.clone();
        checking.runtimes[0].status = "checking".into();
        checking.runtimes[0].version = Some("2".into());
        assert!(lists.observe_health(MachineId::Local, 0, &checking).is_empty());
        checking.runtimes[0].status = "available".into();
        assert_eq!(lists.observe_health(MachineId::Local, 0, &checking), vec![Runtime::CodexCli]);
        assert!(lists.observe_health(id, 2, &remote_report).is_empty());
    }

    #[test]
    fn removing_a_machine_forgets_its_catalog() {
        let now = Instant::now();
        let id = remote("one");
        let mut lists = ModelLists::default();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(catalog("last", false)), now);
        lists.forget(&id);
        assert_eq!(lists.source(&id, 2, true, Runtime::CodexCli), ModelSource::Loading);
    }

    #[test]
    fn changing_a_machine_target_discards_old_models_even_when_the_new_target_fails() {
        let now = Instant::now();
        let id = remote("edited");
        let other = remote("unchanged");
        let mut lists = ModelLists::default();
        finish(lists.machine(id.clone(), 1), 1, ModelReply::Catalog(catalog("old-host", false)), now);
        finish(lists.machine(other.clone(), 3), 3, ModelReply::Catalog(catalog("other-host", false)), now);
        lists.forget(&id);
        for rt in [Runtime::CodexCli, Runtime::Agy] {
            assert_eq!(lists.source(&id, 2, false, rt), ModelSource::Local);
            assert_eq!(lists.source(&id, 2, true, rt), ModelSource::Loading);
        }
        finish(lists.machine(id.clone(), 2), 2, ModelReply::Failed, now);
        for rt in [Runtime::CodexCli, Runtime::Agy] {
            assert_eq!(lists.source(&id, 2, true, rt), ModelSource::Local);
        }
        assert_eq!(lists.source(&other, 3, true, Runtime::CodexCli), ModelSource::Remote(options("other-host")));
    }

    #[test]
    fn unlisted_agy_ids_keep_their_suffix_when_displayed_and_selected_again() {
        let known = options("known-high");
        let families = agy_families(&known);
        for unknown in ["unknown-high", "known-xhigh", "custom-id"] {
            let (current, suffix) = agy_current(&known, unknown);
            assert_eq!(current, unknown);
            assert_eq!(suffix, None);
            assert_eq!(agy_pick(&families, current.into(), suffix, unknown), unknown);
        }
        let (current, suffix) = agy_current(&known, "known-high");
        assert_eq!((current, suffix), ("known", Some("high")));
        assert_eq!(agy_pick(&families, current.into(), suffix, "known-high"), "known-high");
        // An unknown id can also be the base of a different listed family.
        let colliding = agy_families(&options("unknown-high-low"));
        assert_eq!(agy_pick(&colliding, "unknown-high".into(), None, "unknown-high"), "unknown-high");
    }
}
