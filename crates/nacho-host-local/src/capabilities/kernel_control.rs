use super::http_local::{LocalHttpPlugin, WatchStage};
use super::timer_local::{LocalTimerPlugin, TimerStage};
use super::storage_sqlite::{KvStage, SqliteStoragePlugin};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::protocol::{
    PersistedPluginEntry, PersistedPluginsRes, PluginLoadFileReq, PluginLoadReq, PluginReloadReq,
    PluginRevertReq, PluginToggleReq, PluginUnloadReq,
};
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::{CONTRACTS_VERSION, services, topics};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::WasmtimeLoader;
use nacho_kernel::Caller;

mod activation;
pub(crate) use activation::PluginStage;
mod parallel;
mod recovery;

const PLUGIN_ID: &str = "nacho.host.kernel-control";
const VERSION: &str = "0.1.0";
const STORAGE_NAMESPACE: &str = "kernel";
const WASM_NAMESPACE: &str = "kernel_wasm";
const WASM_META_NAMESPACE: &str = "kernel_wasm_meta";
const DISABLED_KEY: &str = "disabled_plugins";

type PersistedCache = Arc<RwLock<Option<BTreeMap<String, PersistedPluginEntry>>>>;
type CompileOutcome = (String, Result<Arc<dyn PluginInstance>, KernelError>);
type StatusStamp = ((u64, usize, usize, usize), usize);

struct CachedStatus {
    stamp: StatusStamp,
    bytes: Arc<[u8]>,
}

#[derive(Serialize)]
struct StatusResponse<'a> {
    #[serde(flatten)]
    kernel: nacho_kernel::KernelStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin_icons: Option<HashMap<String, &'static str>>,
    plugin_recovery: &'a [String],
    contracts_version: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredWasmRecord {
    #[serde(default)]
    contracts_version: Option<String>,
    plugin_id: String,
    wasm_base64: String,
    sha256: String,
    size_bytes: u64,
}

impl StoredWasmRecord {
    fn meta(&self) -> PersistedPluginEntry {
        PersistedPluginEntry {
            plugin_id: self.plugin_id.clone(),
            sha256: self.sha256.clone(),
            size_bytes: self.size_bytes,
        }
    }
}

pub struct KernelControlPlugin {
    kernel: Kernel,
    loader: Option<Arc<WasmtimeLoader>>,
    storage: Option<Arc<SqliteStoragePlugin>>,
    timers: Option<Arc<LocalTimerPlugin>>,
    http: Option<Arc<LocalHttpPlugin>>,
    persisted_cache: PersistedCache,
    status_cache: RwLock<Option<CachedStatus>>,
    recovery: Mutex<Vec<String>>,
    mutation: tokio::sync::Mutex<()>,
}

impl KernelControlPlugin {
    pub fn new(kernel: Kernel) -> Self {
        Self {
            kernel,
            loader: None,
            storage: None,
            timers: None,
            http: None,
            persisted_cache: Arc::new(RwLock::new(None)),
            status_cache: RwLock::new(None),
            recovery: Mutex::default(),
            mutation: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) fn with_loader(
        kernel: Kernel,
        loader: Arc<WasmtimeLoader>,
        storage: Arc<SqliteStoragePlugin>,
        timers: Arc<LocalTimerPlugin>,
        http: Arc<LocalHttpPlugin>,
    ) -> Self {
        Self {
            loader: Some(loader),
            storage: Some(storage),
            timers: Some(timers),
            http: Some(http),
            ..Self::new(kernel)
        }
    }

    fn set_call_progress(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: nacho_contracts::protocol::CallProgressReq = input.parse_json()?;
        let value = request.value.as_ref().map(Payload::json).transpose()?;
        let cleanup = if let Some(topic) = request.on_drop {
            let data = Payload::json(&request.event)?;
            let kernel = self.kernel.clone();
            let handle = tokio::runtime::Handle::try_current()
                .map_err(|err| KernelError::plugin("no_runtime", err.to_string()))?;
            Some(Box::new(move || {
                handle.spawn(async move {
                    let _ = kernel.emit(&topic, data).await;
                });
            }) as nacho_kernel::scope::DisposeFn)
        } else {
            None
        };
        nacho_kernel::dispatch::set_caller_progress(value, cleanup)?;
        Ok(Payload::empty())
    }

    async fn status(&self, input: Payload) -> Result<Payload, KernelError> {
        let include_icons = !input.body.is_empty()
            && input
                .parse_json::<serde_json::Value>()
                .is_ok_and(|request| request["include_icons"] == true);
        let cacheable = !include_icons && !nacho_kernel::dispatch::is_staging();
        let recovery_len = self
            .recovery
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let stamp = (self.kernel.status_stamp(), recovery_len);
        if cacheable {
            let guard = self
                .status_cache
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(cached) = guard.as_ref()
                && cached.stamp == stamp
            {
                return Ok(Payload {
                    content_type: "application/json".to_owned(),
                    body: cached.bytes.to_vec(),
                });
            }
        }
        let recovery = self
            .recovery
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let (kernel, kernel_stamp) = self.kernel.status_with_stamp();
        let response = StatusResponse {
            kernel,
            plugin_icons: include_icons.then(|| self.kernel.plugin_icons()),
            plugin_recovery: &recovery,
            contracts_version: CONTRACTS_VERSION,
        };
        let payload = Payload::json(&response)?;
        if cacheable {
            let mut guard = self
                .status_cache
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = Some(CachedStatus {
                stamp: (kernel_stamp, recovery.len()),
                bytes: Arc::from(payload.body.as_slice()),
            });
        }
        Ok(payload)
    }

    async fn load_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginLoadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        self.load_bytes(bytes, None).await
    }

    async fn load_plugin_file(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginLoadFileReq = input.parse_json()?;
        let trimmed = request.path.trim();
        if trimmed.is_empty() {
            return Err(KernelError::plugin(
                "invalid_path",
                "plugin path is required",
            ));
        }
        let bytes = std::fs::read(trimmed)
            .map_err(|error| KernelError::plugin("read_failed", format!("{trimmed}: {error}")))?;
        self.load_bytes(bytes, None).await
    }

    async fn reload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginReloadReq = input.parse_json()?;
        if !self.kernel.has_plugin(&request.plugin_id) {
            return Err(KernelError::PluginNotFound(request.plugin_id));
        }
        self.load_bytes(decode_wasm(&request.wasm_base64)?, Some(request.plugin_id))
            .await
    }

    async fn enable_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginToggleReq = input.parse_json()?;
        self.kernel.enable(&request.plugin_id).await?;
        set_disabled_flag(&self.kernel, &request.plugin_id, false).await;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "enabled": request.plugin_id }))
    }

    async fn disable_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginToggleReq = input.parse_json()?;
        set_disabled_flag(&self.kernel, &request.plugin_id, true).await;
        self.kernel.disable(&request.plugin_id).await?;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "disabled": request.plugin_id }))
    }

    async fn unload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginUnloadReq = input.parse_json()?;
        set_disabled_flag(&self.kernel, &request.plugin_id, false).await;
        delete_persisted_wasm(&self.kernel, &self.persisted_cache, &request.plugin_id).await;
        self.kernel.unload(&request.plugin_id).await?;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "unloaded": request.plugin_id }))
    }

    async fn revert_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginRevertReq = input.parse_json()?;
        delete_persisted_wasm(&self.kernel, &self.persisted_cache, &request.plugin_id).await;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "reverted": request.plugin_id }))
    }

    async fn list_persisted(&self) -> Result<Payload, KernelError> {
        let plugins =
            read_persisted_entries(&self.kernel, self.storage.as_deref(), &self.persisted_cache)
                .await;
        Payload::json(&PersistedPluginsRes {
            contracts_version: CONTRACTS_VERSION.to_owned(),
            plugins,
        })
    }
}

impl PluginInstance for KernelControlPlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/kernel_control.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::KERNEL_CONTROL.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::KERNEL_CONTROL)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        self.invoke_service_with_caller(&Caller::Host, service, method, input)
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::KERNEL_CONTROL {
                return Err(KernelError::plugin(
                    "unknown_service",
                    format!("unsupported service {service}"),
                ));
            }
            match method {
                "call_progress" => {
                    return Ok(
                        nacho_kernel::dispatch::caller_progress().unwrap_or_else(Payload::empty)
                    );
                }
                "set_call_progress" => return self.set_call_progress(input),
                "status" => return self.status(input).await,
                "call_parallel" => return self.call_parallel(caller, input).await,
                "list_persisted" => return self.list_persisted().await,
                _ => {}
            }
            if nacho_kernel::dispatch::is_staging() {
                return Err(KernelError::plugin(
                    "staging",
                    "cannot mutate plugins while mounting",
                ));
            }
            let _guard = self
                .mutation
                .try_lock()
                .map_err(|_| KernelError::plugin("busy", "plugin update in progress"))?;
            match method {
                "install_batch" => self.install_batch(caller, input).await,
                "load_plugin" => self.load_plugin(input).await,
                "load_plugin_file" => self.load_plugin_file(input).await,
                "reload_plugin" => self.reload_plugin(input).await,
                "schedule_reload_plugin" => self.reload_plugin(input).await,
                "enable_plugin" => self.enable_plugin(input).await,
                "disable_plugin" => self.disable_plugin(input).await,
                "unload_plugin" => self.unload_plugin(input).await,
                "revert_plugin" => self.revert_plugin(input).await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unsupported method kernel_control.{other}"),
                )),
            }
        })
    }
}

async fn load_wasm_instance(
    kernel: &Kernel,
    loader: Option<&Arc<WasmtimeLoader>>,
    bytes: &[u8],
) -> Result<Arc<dyn PluginInstance>, KernelError> {
    if let Some(wasm_loader) = loader {
        let instance = wasm_loader.load_async(bytes).await?;
        return Ok(instance);
    }
    let kernel_clone = kernel.clone();
    let owned = bytes.to_vec();
    tokio::task::spawn_blocking(move || kernel_clone.load_instance_bytes(&owned))
        .await
        .map_err(|error| KernelError::Loader(format!("wasm compile task failed: {error}")))?
}

fn build_dependency_graph(manifests: &[Manifest]) -> (Vec<usize>, Vec<Vec<usize>>) {
    let count = manifests.len();
    let mut provider_idx: HashMap<&str, usize> = HashMap::new();
    for (idx, manifest) in manifests.iter().enumerate() {
        for service in &manifest.provides {
            provider_idx.insert(service.as_str(), idx);
        }
    }
    let mut indegree = vec![0_usize; count];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (idx, manifest) in manifests.iter().enumerate() {
        let mut seen = BTreeSet::new();
        for req in &manifest.requires {
            if let Some(&dep) = provider_idx.get(req.as_str())
                && dep != idx
                && seen.insert(dep)
            {
                dependents[dep].push(idx);
                indegree[idx] += 1;
            }
        }
    }
    (indegree, dependents)
}

fn order_by_dependencies(instances: Vec<Arc<dyn PluginInstance>>) -> Vec<Arc<dyn PluginInstance>> {
    let mut items: Vec<(Manifest, Arc<dyn PluginInstance>)> = instances
        .into_iter()
        .map(|inst| (inst.describe(), inst))
        .collect();
    items.sort_by(|a, b| a.0.id.cmp(&b.0.id));

    let manifests: Vec<Manifest> = items.iter().map(|(m, _)| m.clone()).collect();
    let (mut indegree, dependents) = build_dependency_graph(&manifests);
    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter_map(|(idx, &deg)| (deg == 0).then_some(idx))
        .collect();
    let mut order = Vec::with_capacity(items.len());
    let mut placed = vec![false; items.len()];
    while let Some(idx) = queue.pop_front() {
        placed[idx] = true;
        order.push(idx);
        for &next in &dependents[idx] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                queue.push_back(next);
            }
        }
    }
    for (idx, was_placed) in placed.into_iter().enumerate() {
        if !was_placed {
            order.push(idx);
        }
    }

    let mut slots: Vec<Option<Arc<dyn PluginInstance>>> =
        items.into_iter().map(|(_, inst)| Some(inst)).collect();
    order
        .into_iter()
        .filter_map(|idx| slots[idx].take())
        .collect()
}

fn set_persisted_cache(cache: &PersistedCache, entries: BTreeMap<String, PersistedPluginEntry>) {
    *cache.write().unwrap_or_else(PoisonError::into_inner) = Some(entries);
}

fn upsert_persisted_cache(cache: &PersistedCache, entry: PersistedPluginEntry) {
    let mut guard = cache.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(map) = guard.as_mut() {
        map.insert(entry.plugin_id.clone(), entry);
    }
}

fn remove_persisted_cache(cache: &PersistedCache, plugin_id: &str) {
    let mut guard = cache.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(map) = guard.as_mut() {
        map.remove(plugin_id);
    }
}

async fn read_persisted_entries(
    kernel: &Kernel,
    storage: Option<&SqliteStoragePlugin>,
    cache: &PersistedCache,
) -> Vec<PersistedPluginEntry> {
    let staging = nacho_kernel::dispatch::is_staging();
    if !staging {
        let guard = cache.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(map) = guard.as_ref() {
            return map.values().cloned().collect();
        }
    }
    let meta = load_persisted_meta(kernel).await;
    let map = if meta.is_empty() {
        backfill_persisted_meta(kernel, storage).await
    } else {
        meta
    };
    let entries: Vec<PersistedPluginEntry> = map.values().cloned().collect();
    if !staging {
        set_persisted_cache(cache, map);
    }
    entries
}

async fn sync_persisted_meta_on_boot(
    kernel: &Kernel,
    records: &[StoredWasmRecord],
) -> BTreeMap<String, PersistedPluginEntry> {
    let existing = load_persisted_meta(kernel).await;
    let mut desired = BTreeMap::new();
    for rec in records {
        let meta = rec.meta();
        if existing.get(&meta.plugin_id) != Some(&meta) {
            put_persisted_meta(kernel, &meta).await;
        }
        desired.insert(meta.plugin_id.clone(), meta);
    }
    for stale_id in existing.keys() {
        if !desired.contains_key(stale_id) {
            delete_persisted_meta(kernel, stale_id).await;
        }
    }
    desired
}

async fn backfill_persisted_meta(
    kernel: &Kernel,
    storage: Option<&SqliteStoragePlugin>,
) -> BTreeMap<String, PersistedPluginEntry> {
    let records = load_persisted_records(kernel, storage).await;
    let mut entries = BTreeMap::new();
    for rec in records {
        let meta = rec.meta();
        put_persisted_meta(kernel, &meta).await;
        entries.insert(meta.plugin_id.clone(), meta);
    }
    entries
}

async fn delete_persisted_wasm(kernel: &Kernel, cache: &PersistedCache, plugin_id: &str) {
    if let Ok(input) = Payload::json(&KvDeleteReq {
        namespace: WASM_NAMESPACE.to_owned(),
        key: plugin_id.to_owned(),
    }) {
        let _ = kernel
            .call_service(services::STORAGE, "kv_delete", input)
            .await;
    }
    delete_persisted_meta(kernel, plugin_id).await;
    remove_persisted_cache(cache, plugin_id);
}

async fn put_persisted_meta(kernel: &Kernel, meta: &PersistedPluginEntry) {
    let Ok(value) = serde_json::to_value(meta) else {
        return;
    };
    let Ok(input) = Payload::json(&KvPutReq {
        namespace: WASM_META_NAMESPACE.to_owned(),
        key: meta.plugin_id.clone(),
        value,
    }) else {
        return;
    };
    let _ = kernel
        .call_service(services::STORAGE, "kv_put", input)
        .await;
}

async fn delete_persisted_meta(kernel: &Kernel, plugin_id: &str) {
    let Ok(input) = Payload::json(&KvDeleteReq {
        namespace: WASM_META_NAMESPACE.to_owned(),
        key: plugin_id.to_owned(),
    }) else {
        return;
    };
    let _ = kernel
        .call_service(services::STORAGE, "kv_delete", input)
        .await;
}

async fn load_persisted_meta(kernel: &Kernel) -> BTreeMap<String, PersistedPluginEntry> {
    let Ok(input) = Payload::json(&KvListReq {
        namespace: WASM_META_NAMESPACE.to_owned(),
        prefix: String::new(),
    }) else {
        return BTreeMap::new();
    };
    let Ok(output) = kernel
        .call_service(services::STORAGE, "kv_list", input)
        .await
    else {
        return BTreeMap::new();
    };
    let Ok(res) = output.parse_json::<KvListRes>() else {
        return BTreeMap::new();
    };
    res.entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<PersistedPluginEntry>(entry.value).ok())
        .map(|entry| (entry.plugin_id.clone(), entry))
        .collect()
}

fn wasm_parallelism() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get().clamp(4, 12))
}

fn normalize_stored_record(key: String, mut record: StoredWasmRecord) -> StoredWasmRecord {
    if record.plugin_id != key {
        record.plugin_id = key;
        record.sha256.clear();
    }
    record
}

fn fallback_corrupt_record(key: String) -> StoredWasmRecord {
    StoredWasmRecord {
        plugin_id: key,
        contracts_version: None,
        wasm_base64: String::new(),
        sha256: String::new(),
        size_bytes: 0,
    }
}

async fn load_persisted_records(
    kernel: &Kernel,
    storage: Option<&SqliteStoragePlugin>,
) -> Vec<StoredWasmRecord> {
    if !nacho_kernel::dispatch::is_staging()
        && let Some(sqlite) = storage
        && let Ok(rows) = sqlite.raw_kv_namespace(WASM_NAMESPACE)
    {
        return rows
            .into_iter()
            .map(|(key, raw)| {
                let record = serde_json::from_str::<StoredWasmRecord>(&raw)
                    .unwrap_or_else(|_| fallback_corrupt_record(key.clone()));
                normalize_stored_record(key, record)
            })
            .collect();
    }
    let Ok(input) = Payload::json(&KvListReq {
        namespace: WASM_NAMESPACE.to_owned(),
        prefix: String::new(),
    }) else {
        return Vec::new();
    };
    let Ok(output) = kernel
        .call_service(services::STORAGE, "kv_list", input)
        .await
    else {
        return Vec::new();
    };
    let Ok(res) = output.parse_json::<KvListRes>() else {
        return Vec::new();
    };
    res.entries
        .into_iter()
        .map(|entry| {
            let record = serde_json::from_value::<StoredWasmRecord>(entry.value)
                .unwrap_or_else(|_| fallback_corrupt_record(entry.key.clone()));
            normalize_stored_record(entry.key, record)
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) async fn apply_persisted_disabled(kernel: &Kernel) {
    let disabled = load_disabled_set(kernel).await;
    for plugin_id in disabled {
        let _ = kernel.disable(&plugin_id).await;
    }
}

async fn load_disabled_set(kernel: &Kernel) -> BTreeSet<String> {
    let Ok(input) = Payload::json(&KvGetReq {
        namespace: STORAGE_NAMESPACE.to_owned(),
        key: DISABLED_KEY.to_owned(),
    }) else {
        return BTreeSet::new();
    };
    let Ok(output) = kernel
        .call_service(services::STORAGE, "kv_get", input)
        .await
    else {
        return BTreeSet::new();
    };
    let Ok(res) = output.parse_json::<KvGetRes>() else {
        return BTreeSet::new();
    };
    res.value
        .and_then(|value| serde_json::from_value::<BTreeSet<String>>(value).ok())
        .unwrap_or_default()
}

async fn set_disabled_flag(kernel: &Kernel, plugin_id: &str, disabled: bool) {
    let mut set = load_disabled_set(kernel).await;
    let changed = if disabled {
        set.insert(plugin_id.to_owned())
    } else {
        set.remove(plugin_id)
    };
    if !changed {
        return;
    }
    let Ok(value) = serde_json::to_value(&set) else {
        return;
    };
    let Ok(input) = Payload::json(&KvPutReq {
        namespace: STORAGE_NAMESPACE.to_owned(),
        key: DISABLED_KEY.to_owned(),
        value,
    }) else {
        return;
    };
    let _ = kernel
        .call_service(services::STORAGE, "kv_put", input)
        .await;
}

async fn emit_ui_updated(kernel: &Kernel) {
    if let Ok(payload) = Payload::json(&json!({ "kind": "plugins" })) {
        let update = kernel.emit(topics::UI_UPDATED, payload);
        if tokio::time::timeout(std::time::Duration::from_secs(2), update)
            .await
            .is_err()
        {
            tracing::warn!("Timed out notifying UI subscribers after plugin changes");
        }
    }
}

fn decode_wasm(encoded: &str) -> Result<Vec<u8>, KernelError> {
    STANDARD
        .decode(encoded)
        .map_err(|error| KernelError::plugin("invalid_base64", error.to_string()))
}

#[cfg(test)]
mod turn_safety;
