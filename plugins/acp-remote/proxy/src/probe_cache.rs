use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpHarnessProfile, AcpProxyInstalledVersion, AcpProxyUsageLimitsRes,
};
use tokio::sync::{Mutex, watch};
use tokio::time::Instant;

use crate::probe_pool::{BinaryFingerprint, binary_fingerprint, env_fingerprint};

pub(crate) const USAGE_FRESH_TTL: Duration = Duration::from_secs(30);
pub(crate) const USAGE_SWR_TTL: Duration = Duration::from_secs(180);
pub(crate) const MODELS_FRESH_TTL: Duration = Duration::from_secs(120);
pub(crate) const MODELS_SWR_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct VersionCacheKey {
    pub harness_id: String,
    pub binary: BinaryFingerprint,
    pub args: Vec<String>,
}

pub(crate) struct CacheLookup {
    pub key: String,
    pub harness_id: String,
    pub force: bool,
}

pub(crate) struct OpportunisticUpdate<V> {
    pub key: String,
    pub harness_id: String,
    pub expected_epoch: u64,
    pub value: V,
    pub observed_at: Instant,
}

pub(crate) struct ObservedCatalog {
    pub expected_epoch: u64,
    pub catalog: AcpDiscoveredCatalog,
    pub observed_at: Instant,
}

struct CacheEntry<V> {
    harness_id: String,
    value: V,
    stored_at: Instant,
}

struct InflightEntry<V> {
    harness_id: String,
    run_id: u64,
    rx: watch::Receiver<Option<Result<V, String>>>,
}

struct InflightTask<V> {
    key: String,
    harness_id: String,
    epoch: u64,
    run_id: u64,
    tx: watch::Sender<Option<Result<V, String>>>,
    rx: watch::Receiver<Option<Result<V, String>>>,
}

enum FetchDecision<V> {
    Hit(V),
    StaleHit(V, Option<InflightTask<V>>),
    Join(watch::Receiver<Option<Result<V, String>>>),
    Lead(InflightTask<V>),
}

struct SwrInner<V> {
    entries: HashMap<String, CacheEntry<V>>,
    inflight: HashMap<String, InflightEntry<V>>,
    epochs: HashMap<String, u64>,
    next_run_id: u64,
}

impl<V> Default for SwrInner<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            inflight: HashMap::new(),
            epochs: HashMap::new(),
            next_run_id: 1,
        }
    }
}

impl<V> SwrInner<V> {
    fn epoch_of(&self, harness_id: &str) -> u64 {
        self.epochs.get(harness_id).copied().unwrap_or(0)
    }

    fn begin_inflight(&mut self, key: &str, harness_id: &str) -> InflightTask<V> {
        let run_id = self.next_run_id;
        self.next_run_id += 1;
        let epoch = self.epoch_of(harness_id);
        let (tx, rx) = watch::channel(None);
        self.inflight.insert(
            key.to_owned(),
            InflightEntry {
                harness_id: harness_id.to_owned(),
                run_id,
                rx: rx.clone(),
            },
        );
        InflightTask {
            key: key.to_owned(),
            harness_id: harness_id.to_owned(),
            epoch,
            run_id,
            tx,
            rx,
        }
    }

    fn ensure_inflight(&mut self, key: &str, harness_id: &str) -> Option<InflightTask<V>> {
        if self.inflight.contains_key(key) {
            return None;
        }
        Some(self.begin_inflight(key, harness_id))
    }
}

#[derive(Clone)]
pub(crate) struct SwrCache<V> {
    fresh_ttl: Duration,
    swr_ttl: Duration,
    inner: Arc<Mutex<SwrInner<V>>>,
}

impl<V: Clone + Send + Sync + 'static> SwrCache<V> {
    pub(crate) fn new(fresh_ttl: Duration, swr_ttl: Duration) -> Self {
        Self {
            fresh_ttl,
            swr_ttl,
            inner: Arc::new(Mutex::new(SwrInner::default())),
        }
    }

    pub(crate) async fn get_or_fetch<F, Fut>(
        &self,
        lookup: CacheLookup,
        fetcher: F,
    ) -> Result<V, String>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<V, String>> + Send + 'static,
    {
        let decision = self.decide(&lookup).await;
        match decision {
            FetchDecision::Hit(value) => Ok(value),
            FetchDecision::StaleHit(value, maybe_task) => {
                if let Some(task) = maybe_task {
                    self.spawn_inflight(task, fetcher);
                }
                Ok(value)
            }
            FetchDecision::Join(rx) => wait_inflight(rx).await,
            FetchDecision::Lead(task) => {
                let rx = task.rx.clone();
                self.spawn_inflight(task, fetcher);
                wait_inflight(rx).await
            }
        }
    }

    async fn decide(&self, lookup: &CacheLookup) -> FetchDecision<V> {
        let mut inner = self.inner.lock().await;
        let now = Instant::now();
        if !lookup.force
            && let Some(entry) = inner.entries.get(&lookup.key)
        {
            let age = now.saturating_duration_since(entry.stored_at);
            if age < self.fresh_ttl {
                return FetchDecision::Hit(entry.value.clone());
            }
            if age < self.swr_ttl {
                let value = entry.value.clone();
                let task = inner.ensure_inflight(&lookup.key, &lookup.harness_id);
                return FetchDecision::StaleHit(value, task);
            }
        }
        if let Some(existing) = inner.inflight.get(&lookup.key) {
            return FetchDecision::Join(existing.rx.clone());
        }
        FetchDecision::Lead(inner.begin_inflight(&lookup.key, &lookup.harness_id))
    }

    fn spawn_inflight<F, Fut>(&self, task: InflightTask<V>, fetcher: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<V, String>> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move {
            let result = fetcher().await;
            let stored_at = Instant::now();
            {
                let mut guard = inner.lock().await;
                if guard.epoch_of(&task.harness_id) == task.epoch
                    && let Ok(ref value) = result
                {
                    guard.entries.insert(
                        task.key.clone(),
                        CacheEntry {
                            harness_id: task.harness_id.clone(),
                            value: value.clone(),
                            stored_at,
                        },
                    );
                }
                if guard
                    .inflight
                    .get(&task.key)
                    .is_some_and(|e| e.run_id == task.run_id)
                {
                    guard.inflight.remove(&task.key);
                }
            }
            let _ = task.tx.send(Some(result));
        });
    }

    pub(crate) async fn epoch_of(&self, harness_id: &str) -> u64 {
        self.inner.lock().await.epoch_of(harness_id)
    }

    pub(crate) async fn populate_if_fresher(&self, update: OpportunisticUpdate<V>) {
        let mut inner = self.inner.lock().await;
        if inner.epoch_of(&update.harness_id) != update.expected_epoch {
            return;
        }
        if let Some(existing) = inner.entries.get(&update.key)
            && existing.stored_at >= update.observed_at
        {
            return;
        }
        inner.entries.insert(
            update.key,
            CacheEntry {
                harness_id: update.harness_id,
                value: update.value,
                stored_at: update.observed_at,
            },
        );
    }

    pub(crate) async fn evict_harness(&self, harness_id: &str) {
        let mut inner = self.inner.lock().await;
        let next = inner.epoch_of(harness_id).saturating_add(1);
        inner.epochs.insert(harness_id.to_owned(), next);
        inner.entries.retain(|_, e| e.harness_id != harness_id);
        inner.inflight.retain(|_, e| e.harness_id != harness_id);
    }
}

async fn wait_inflight<V: Clone>(
    mut rx: watch::Receiver<Option<Result<V, String>>>,
) -> Result<V, String> {
    loop {
        if let Some(res) = rx.borrow().clone() {
            return res;
        }
        if rx.changed().await.is_err() {
            return Err("probe singleflight cancelled".to_owned());
        }
    }
}

#[derive(Clone)]
pub(crate) struct ProbeCache {
    usage: SwrCache<AcpProxyUsageLimitsRes>,
    models: SwrCache<AcpDiscoveredCatalog>,
    versions: Arc<Mutex<HashMap<VersionCacheKey, AcpProxyInstalledVersion>>>,
}

impl Default for ProbeCache {
    fn default() -> Self {
        Self {
            usage: SwrCache::new(USAGE_FRESH_TTL, USAGE_SWR_TTL),
            models: SwrCache::new(MODELS_FRESH_TTL, MODELS_SWR_TTL),
            versions: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl ProbeCache {
    pub(crate) async fn get_or_fetch_usage<F, Fut>(
        &self,
        harness: &AcpHarnessProfile,
        force: bool,
        fetcher: F,
    ) -> Result<AcpProxyUsageLimitsRes, String>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<AcpProxyUsageLimitsRes, String>> + Send + 'static,
    {
        let lookup = CacheLookup {
            key: usage_cache_key(harness),
            harness_id: harness.id.clone(),
            force,
        };
        self.usage.get_or_fetch(lookup, fetcher).await
    }

    pub(crate) async fn get_or_fetch_models<F, Fut>(
        &self,
        harness: &AcpHarnessProfile,
        force: bool,
        fetcher: F,
    ) -> Result<AcpDiscoveredCatalog, String>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<AcpDiscoveredCatalog, String>> + Send + 'static,
    {
        let lookup = CacheLookup {
            key: models_cache_key(harness),
            harness_id: harness.id.clone(),
            force,
        };
        self.models.get_or_fetch(lookup, fetcher).await
    }

    pub(crate) async fn models_epoch(&self, harness_id: &str) -> u64 {
        self.models.epoch_of(harness_id).await
    }

    pub(crate) async fn populate_models_opportunistic(
        &self,
        harness: &AcpHarnessProfile,
        observed: ObservedCatalog,
    ) {
        if observed.catalog.models.is_empty() {
            return;
        }
        self.models
            .populate_if_fresher(OpportunisticUpdate {
                key: models_cache_key(harness),
                harness_id: harness.id.clone(),
                expected_epoch: observed.expected_epoch,
                value: observed.catalog,
                observed_at: observed.observed_at,
            })
            .await;
    }

    pub(crate) async fn get_version(
        &self,
        key: &VersionCacheKey,
    ) -> Option<AcpProxyInstalledVersion> {
        self.versions.lock().await.get(key).cloned()
    }

    pub(crate) async fn put_version(
        &self,
        key: VersionCacheKey,
        value: AcpProxyInstalledVersion,
    ) {
        if value.version.is_some() {
            self.versions.lock().await.insert(key, value);
        }
    }

    pub(crate) async fn evict_harness(&self, harness_id: &str) {
        self.usage.evict_harness(harness_id).await;
        self.models.evict_harness(harness_id).await;
        self.versions
            .lock()
            .await
            .retain(|k, _| k.harness_id != harness_id);
    }
}

pub(crate) fn usage_cache_key(harness: &AcpHarnessProfile) -> String {
    let fp = binary_fingerprint(&harness.command, &harness.launch.extra_path_dirs);
    let probe = serde_json::to_string(&harness.launch.usage_limits_probe).unwrap_or_default();
    let env = env_fingerprint(harness);
    format!(
        "u|{}|{}|{}|{}|{}|{:?}|{:?}|{:?}",
        harness.id,
        fp.resolved_path,
        fp.mtime_ns,
        fp.size,
        probe,
        harness.launch.base_args,
        harness.args,
        env
    )
}

pub(crate) fn models_cache_key(harness: &AcpHarnessProfile) -> String {
    let fp = binary_fingerprint(&harness.command, &harness.launch.extra_path_dirs);
    let disc = serde_json::to_string(&harness.launch.model_discovery).unwrap_or_default();
    let env = env_fingerprint(harness);
    format!(
        "m|{}|{}|{}|{}|{}|{:?}|{:?}|{:?}",
        harness.id,
        fp.resolved_path,
        fp.mtime_ns,
        fp.size,
        disc,
        harness.launch.base_args,
        harness.args,
        env
    )
}
