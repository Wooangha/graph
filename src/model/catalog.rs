use std::sync::RwLock;

use super::{ModelCatalog, ModelList};

/// Returns this backend's lists immediately, starting missing lookups in the background.
pub fn model_catalog() -> ModelCatalog {
    super::warm_codex_models();
    super::warm_agy_models();
    ModelCatalog {
        codex: super::CODEX_MODELS.snapshot(|models| super::codex_model_options(models)),
        agy: super::AGY_MODELS.snapshot(Clone::clone),
    }
}

struct State<T> {
    models: Option<T>,
    pending: usize,
    initial: bool,
}

pub(super) struct ModelCache<T> {
    state: RwLock<State<T>>,
}

impl<T: Clone> ModelCache<T> {
    pub(super) const fn new() -> Self {
        Self { state: RwLock::new(State { models: None, pending: 0, initial: false }) }
    }

    pub(super) fn get(&self) -> Option<T> {
        self.state.read().unwrap_or_else(|e| e.into_inner()).models.clone()
    }

    pub(super) fn set(&self, models: T) {
        self.state.write().unwrap_or_else(|e| e.into_inner()).models = Some(models);
    }

    pub(super) fn snapshot(&self, options: impl FnOnce(&T) -> Vec<(String, String)>) -> ModelList {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        // Keep a missing first result pollable after an unqueried refresh finishes.
        ModelList {
            models: state.models.as_ref().map(options).unwrap_or_default(),
            pending: state.pending > 0 || state.models.is_none(),
        }
    }

    pub(super) fn begin(&self) -> Pending<'_, T> {
        self.state.write().unwrap_or_else(|e| e.into_inner()).pending += 1;
        Pending { cache: self, initial: false }
    }

    fn begin_initial(&self) -> Option<Pending<'_, T>> {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if state.models.is_some() || state.initial {
            return None;
        }
        state.pending += 1;
        state.initial = true;
        Some(Pending { cache: self, initial: true })
    }
}

pub(super) struct Pending<'a, T> {
    cache: &'a ModelCache<T>,
    initial: bool,
}

impl<T> Drop for Pending<'_, T> {
    fn drop(&mut self) {
        let mut state = self.cache.state.write().unwrap_or_else(|e| e.into_inner());
        state.pending -= 1;
        if self.initial {
            state.initial = false;
        }
    }
}

pub(super) fn queue_initial<T: Clone + Send + Sync + 'static>(
    cache: &'static ModelCache<T>,
    load: impl FnOnce() + Send + 'static,
) -> bool {
    let Some(pending) = cache.begin_initial() else { return false };
    std::thread::spawn(move || {
        let _pending = pending;
        load();
    });
    true
}

pub(super) fn queue_refresh<T: Clone + Send + Sync + 'static>(
    cache: &'static ModelCache<T>,
    refresh: impl FnOnce() + Send + 'static,
) {
    // Register before spawning so a newly published health report cannot expose stale, idle lists.
    let pending = cache.begin();
    std::thread::spawn(move || {
        let _pending = pending;
        refresh();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    type Options = Vec<(String, String)>;

    fn options(id: &str) -> Options {
        vec![(String::new(), "기본값".into()), (id.into(), id.into())]
    }

    fn wait_until_idle(cache: &ModelCache<Options>) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while cache.state.read().unwrap_or_else(|e| e.into_inner()).pending > 0 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[test]
    fn model_catalog_initial_lookup_is_nonblocking_and_started_once() {
        let cache: &'static ModelCache<Options> = Box::leak(Box::new(ModelCache::new()));
        let (release, gate) = mpsc::channel();
        let started = Instant::now();
        assert!(queue_initial(cache, move || {
            gate.recv().unwrap();
            cache.set(options("remote-model"));
        }));
        assert!(!queue_initial(cache, || panic!("duplicate initial lookup")));
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: Vec::new(), pending: true });
        assert!(started.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        wait_until_idle(cache);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("remote-model"), pending: false });
    }

    #[test]
    fn model_catalog_pending_covers_overlapping_refreshes_and_keeps_old_models() {
        let cache = ModelCache::new();
        cache.set(options("old"));
        let first = cache.begin();
        let second = cache.begin();
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("old"), pending: true });
        cache.set(options("new"));
        drop(first);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("new"), pending: true });
        drop(second);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("new"), pending: false });
    }

    #[test]
    fn model_catalog_refresh_of_an_unqueried_runtime_does_not_stay_pending() {
        let cache: &'static ModelCache<Options> = Box::leak(Box::new(ModelCache::new()));
        let (release, gate) = mpsc::channel();
        queue_refresh(cache, move || gate.recv().unwrap());
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: Vec::new(), pending: true });
        release.send(()).unwrap();
        wait_until_idle(cache);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: Vec::new(), pending: true });
        assert!(queue_initial(cache, move || cache.set(options("first"))));
        wait_until_idle(cache);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("first"), pending: false });
    }

    #[test]
    fn model_catalog_failed_refresh_clears_pending_and_retains_the_previous_list() {
        let cache: &'static ModelCache<Options> = Box::leak(Box::new(ModelCache::new()));
        cache.set(options("previous"));
        let (release, gate) = mpsc::channel();
        queue_refresh(cache, move || gate.recv().unwrap());
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("previous"), pending: true });
        release.send(()).unwrap();
        wait_until_idle(cache);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("previous"), pending: false });
    }

    #[test]
    fn model_catalog_initial_lookup_is_not_lost_behind_an_unqueried_refresh() {
        let cache: &'static ModelCache<Options> = Box::leak(Box::new(ModelCache::new()));
        let refresh = cache.begin();
        let (release, gate) = mpsc::channel();
        assert!(queue_initial(cache, move || {
            gate.recv().unwrap();
            cache.set(options("first"));
        }));
        assert!(!queue_initial(cache, || panic!("duplicate initial lookup")));
        drop(refresh);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: Vec::new(), pending: true });
        release.send(()).unwrap();
        wait_until_idle(cache);
        assert_eq!(cache.snapshot(Clone::clone), ModelList { models: options("first"), pending: false });
    }
}
