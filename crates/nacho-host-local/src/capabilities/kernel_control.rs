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
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::WasmtimeLoader;

const PLUGIN_ID: &str = "nacho.host.kernel-control";
const VERSION: &str = "0.1.0";
const STORAGE_NAMESPACE: &str = "kernel";
const WASM_NAMESPACE: &str = "kernel_wasm";
const WASM_META_NAMESPACE: &str = "kernel_wasm_meta";
const DISABLED_KEY: &str = "disabled_plugins";

type PersistedCache = Arc<RwLock<Option<BTreeMap<String, PersistedPluginEntry>>>>;
type CompileOutcome = (String, Result<Arc<dyn PluginInstance>, KernelError>);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredWasmRecord {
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

enum ReloadMode {
    LoadOrReload,
    ReloadOnly,
}

struct DeferredReload {
    plugin_id: String,
    instance: Arc<dyn PluginInstance>,
    bytes: Vec<u8>,
    mode: ReloadMode,
    clear_disabled: bool,
}

struct PendingReloadGuard {
    plugin_id: String,
    pending: Arc<Mutex<HashMap<String, usize>>>,
}

impl Drop for PendingReloadGuard {
    fn drop(&mut self) {
        let mut map = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = map.get_mut(&self.plugin_id) {
            if *count <= 1 {
                map.remove(&self.plugin_id);
            } else {
                *count -= 1;
            }
        }
    }
}

pub struct KernelControlPlugin {
    kernel: Kernel,
    loader: Option<Arc<WasmtimeLoader>>,
    persisted_cache: PersistedCache,
    reload_tx: Mutex<Option<mpsc::UnboundedSender<DeferredReload>>>,
    pending_reloads: Arc<Mutex<HashMap<String, usize>>>,
}

impl KernelControlPlugin {
    pub fn new(kernel: Kernel) -> Self {
        Self {
            kernel,
            loader: None,
            persisted_cache: Arc::new(RwLock::new(None)),
            reload_tx: Mutex::new(None),
            pending_reloads: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn with_loader(kernel: Kernel, loader: Arc<WasmtimeLoader>) -> Self {
        Self {
            kernel,
            loader: Some(loader),
            persisted_cache: Arc::new(RwLock::new(None)),
            reload_tx: Mutex::new(None),
            pending_reloads: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) async fn apply_persisted_wasm(&self) {
        let records = load_persisted_records(&self.kernel).await;
        let meta_entries = sync_persisted_meta_on_boot(&self.kernel, &records).await;
        set_persisted_cache(&self.persisted_cache, meta_entries);
        if records.is_empty() {
            return;
        }
        let compiled =
            compile_persisted_concurrently(&self.kernel, self.loader.as_ref(), records).await;
        for instance in order_by_dependencies(compiled) {
            let plugin_id = instance.describe().id;
            if let Err(error) = self
                .kernel
                .load_or_reload_instance(instance, Payload::empty())
                .await
            {
                tracing::warn!(plugin = %plugin_id, error = %error, "failed to restore persisted wasm plugin");
            }
        }
    }

    async fn status(&self) -> Result<Payload, KernelError> {
        let mut value = serde_json::to_value(self.kernel.status())
            .map_err(|error| KernelError::plugin("encode", error.to_string()))?;
        if let Some(map) = value.as_object_mut() {
            map.insert(
                "contracts_version".to_owned(),
                serde_json::Value::String(CONTRACTS_VERSION.to_owned()),
            );
        }
        Payload::json(&value)
    }

    async fn load_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginLoadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        self.load_or_defer_bytes(bytes).await
    }

    async fn load_plugin_file(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginLoadFileReq = input.parse_json()?;
        let trimmed = request.path.trim();
        if trimmed.is_empty() {
            return Err(KernelError::plugin("invalid_path", "plugin path is required"));
        }
        let bytes = std::fs::read(trimmed)
            .map_err(|error| KernelError::plugin("read_failed", format!("{trimmed}: {error}")))?;
        self.load_or_defer_bytes(bytes).await
    }

    async fn load_or_defer_bytes(&self, bytes: Vec<u8>) -> Result<Payload, KernelError> {
        let instance = load_wasm_instance(&self.kernel, self.loader.as_ref(), &bytes).await?;
        let manifest = instance.describe();
        let plugin_id = manifest.id.clone();
        if self.should_defer_reload(&manifest) {
            let reloaded = self.kernel.has_plugin(&plugin_id);
            self.enqueue_reload(DeferredReload {
                plugin_id: plugin_id.clone(),
                instance,
                bytes,
                mode: ReloadMode::LoadOrReload,
                clear_disabled: true,
            });
            return Payload::json(&json!({
                "plugin_id": plugin_id,
                "reloaded": reloaded,
                "scheduled": true,
            }));
        }
        let (plugin_id, reloaded) = self
            .kernel
            .load_or_reload_instance(instance, Payload::empty())
            .await?;
        persist_wasm(&self.kernel, &self.persisted_cache, &plugin_id, &bytes).await;
        set_disabled_flag(&self.kernel, &plugin_id, false).await;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "plugin_id": plugin_id, "reloaded": reloaded }))
    }

    async fn reload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginReloadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        let instance = load_wasm_instance(&self.kernel, self.loader.as_ref(), &bytes).await?;
        let manifest = instance.describe();
        if manifest.id != request.plugin_id {
            return Err(KernelError::PluginIdMismatch {
                expected: request.plugin_id,
                actual: manifest.id,
            });
        }
        if self.should_defer_reload(&manifest) {
            self.enqueue_reload(DeferredReload {
                plugin_id: request.plugin_id.clone(),
                instance,
                bytes,
                mode: ReloadMode::ReloadOnly,
                clear_disabled: false,
            });
            return Payload::json(&json!({
                "reloaded": request.plugin_id,
                "scheduled": true,
            }));
        }
        self.kernel
            .reload_plugin(&request.plugin_id, instance, None)
            .await?;
        persist_wasm(&self.kernel, &self.persisted_cache, &request.plugin_id, &bytes).await;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "reloaded": request.plugin_id }))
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
        let plugins = read_persisted_entries(&self.kernel, &self.persisted_cache).await;
        Payload::json(&PersistedPluginsRes {
            contracts_version: CONTRACTS_VERSION.to_owned(),
            plugins,
        })
    }

    async fn schedule_reload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginReloadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        let instance = load_wasm_instance(&self.kernel, self.loader.as_ref(), &bytes).await?;
        let manifest = instance.describe();
        if manifest.id != request.plugin_id {
            return Err(KernelError::PluginIdMismatch {
                expected: request.plugin_id,
                actual: manifest.id,
            });
        }
        self.enqueue_reload(DeferredReload {
            plugin_id: request.plugin_id.clone(),
            instance,
            bytes,
            mode: ReloadMode::ReloadOnly,
            clear_disabled: false,
        });
        Payload::json(&json!({ "scheduled": true, "plugin_id": request.plugin_id }))
    }

    fn should_defer_reload(&self, manifest: &Manifest) -> bool {
        if is_active_or_pending(&manifest.id, &self.pending_reloads) {
            return true;
        }
        let mut required = manifest.requires.clone();
        for existing in self.kernel.plugin_requires(&manifest.id) {
            if !required.contains(&existing) {
                required.push(existing);
            }
        }
        self.kernel
            .providers_for_services(&required)
            .iter()
            .any(|provider| is_active_or_pending(provider, &self.pending_reloads))
    }

    fn enqueue_reload(&self, job: DeferredReload) {
        let plugin_id = job.plugin_id.clone();
        {
            let mut pending = self
                .pending_reloads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *pending.entry(plugin_id.clone()).or_insert(0) += 1;
        }
        let mut guard = self
            .reload_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let needs_worker = guard.as_ref().is_none_or(mpsc::UnboundedSender::is_closed);
        if needs_worker {
            let (tx, rx) = mpsc::unbounded_channel();
            let kernel = self.kernel.clone();
            let persisted_cache = Arc::clone(&self.persisted_cache);
            let pending = Arc::clone(&self.pending_reloads);
            std::mem::drop(tokio::spawn(run_deferred_reloads(
                kernel,
                persisted_cache,
                pending,
                rx,
            )));
            *guard = Some(tx);
        }
        if let Some(tx) = guard.as_ref()
            && tx.send(job).is_err()
        {
            let _drop_guard = PendingReloadGuard {
                plugin_id,
                pending: Arc::clone(&self.pending_reloads),
            };
            tracing::warn!("deferred plugin reload channel closed");
        }
    }
}

fn is_active_or_pending(plugin_id: &str, pending: &Mutex<HashMap<String, usize>>) -> bool {
    if nacho_kernel::dispatch::is_plugin_in_call_stack(plugin_id) {
        return true;
    }
    pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(plugin_id)
}

async fn run_deferred_reloads(
    kernel: Kernel,
    persisted_cache: PersistedCache,
    pending: Arc<Mutex<HashMap<String, usize>>>,
    mut rx: mpsc::UnboundedReceiver<DeferredReload>,
) {
    while let Some(job) = rx.recv().await {
        let _guard = PendingReloadGuard {
            plugin_id: job.plugin_id.clone(),
            pending: Arc::clone(&pending),
        };
        tokio::task::yield_now().await;
        let result = match job.mode {
            ReloadMode::ReloadOnly => {
                kernel.reload_plugin(&job.plugin_id, job.instance, None).await
            }
            ReloadMode::LoadOrReload => kernel
                .load_or_reload_instance(job.instance, Payload::empty())
                .await
                .map(|_| ()),
        };
        match result {
            Ok(()) => {
                persist_wasm(&kernel, &persisted_cache, &job.plugin_id, &job.bytes).await;
                if job.clear_disabled {
                    set_disabled_flag(&kernel, &job.plugin_id, false).await;
                }
                emit_ui_updated(&kernel).await;
            }
            Err(error) => {
                tracing::warn!(
                    plugin = %job.plugin_id,
                    error = %error,
                    "deferred plugin reload failed"
                );
            }
        }
    }
}

impl PluginInstance for KernelControlPlugin {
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
        Box::pin(async move {
            if service != services::KERNEL_CONTROL {
                return Err(KernelError::plugin(
                    "unknown_service",
                    format!("unsupported service {service}"),
                ));
            }
            match method {
                "status" => self.status().await,
                "load_plugin" => self.load_plugin(input).await,
                "load_plugin_file" => self.load_plugin_file(input).await,
                "reload_plugin" => self.reload_plugin(input).await,
                "schedule_reload_plugin" => self.schedule_reload_plugin(input).await,
                "enable_plugin" => self.enable_plugin(input).await,
                "disable_plugin" => self.disable_plugin(input).await,
                "unload_plugin" => self.unload_plugin(input).await,
                "revert_plugin" => self.revert_plugin(input).await,
                "list_persisted" => self.list_persisted().await,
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

async fn compile_persisted_concurrently(
    kernel: &Kernel,
    loader: Option<&Arc<WasmtimeLoader>>,
    records: Vec<StoredWasmRecord>,
) -> Vec<Arc<dyn PluginInstance>> {
    let parallelism = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 16))
        .unwrap_or(4);
    let permits = Arc::new(Semaphore::new(parallelism));
    let mut tasks: JoinSet<CompileOutcome> = JoinSet::new();

    for rec in records {
        let Ok(bytes) = decode_wasm(&rec.wasm_base64) else {
            tracing::warn!(plugin = %rec.plugin_id, "invalid persisted wasm base64");
            continue;
        };
        if sha256_hex(&bytes) != rec.sha256 {
            tracing::warn!(plugin = %rec.plugin_id, "persisted wasm checksum mismatch");
            continue;
        }
        let permit_pool = Arc::clone(&permits);
        let kernel_clone = kernel.clone();
        let loader_clone = loader.cloned();
        let plugin_id = rec.plugin_id;
        tasks.spawn(async move {
            let Ok(_permit) = permit_pool.acquire_owned().await else {
                return (
                    plugin_id,
                    Err(KernelError::Loader("wasm compile semaphore closed".to_owned())),
                );
            };
            let result = load_wasm_instance(&kernel_clone, loader_clone.as_ref(), &bytes).await;
            (plugin_id, result)
        });
    }

    let mut instances = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok((_, Ok(instance))) => instances.push(instance),
            Ok((plugin_id, Err(error))) => {
                tracing::warn!(plugin = %plugin_id, error = %error, "failed to compile persisted wasm plugin");
            }
            Err(error) => {
                tracing::warn!(error = %error, "persisted wasm compile task panicked");
            }
        }
    }
    instances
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
    cache: &PersistedCache,
) -> Vec<PersistedPluginEntry> {
    {
        let guard = cache.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(map) = guard.as_ref() {
            return map.values().cloned().collect();
        }
    }
    let meta = load_persisted_meta(kernel).await;
    let map = if meta.is_empty() {
        backfill_persisted_meta(kernel).await
    } else {
        meta
    };
    let entries: Vec<PersistedPluginEntry> = map.values().cloned().collect();
    set_persisted_cache(cache, map);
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

async fn backfill_persisted_meta(kernel: &Kernel) -> BTreeMap<String, PersistedPluginEntry> {
    let records = load_persisted_records(kernel).await;
    let mut entries = BTreeMap::new();
    for rec in records {
        let meta = rec.meta();
        put_persisted_meta(kernel, &meta).await;
        entries.insert(meta.plugin_id.clone(), meta);
    }
    entries
}

async fn persist_wasm(kernel: &Kernel, cache: &PersistedCache, plugin_id: &str, bytes: &[u8]) {
    let record = StoredWasmRecord {
        plugin_id: plugin_id.to_owned(),
        wasm_base64: STANDARD.encode(bytes),
        sha256: sha256_hex(bytes),
        size_bytes: bytes.len() as u64,
    };
    let meta = record.meta();
    if let Ok(value) = serde_json::to_value(&record)
        && let Ok(input) = Payload::json(&KvPutReq {
            namespace: WASM_NAMESPACE.to_owned(),
            key: plugin_id.to_owned(),
            value,
        })
    {
        let _ = kernel.call_service(services::STORAGE, "kv_put", input).await;
    }
    put_persisted_meta(kernel, &meta).await;
    upsert_persisted_cache(cache, meta);
}

async fn delete_persisted_wasm(kernel: &Kernel, cache: &PersistedCache, plugin_id: &str) {
    if let Ok(input) = Payload::json(&KvDeleteReq {
        namespace: WASM_NAMESPACE.to_owned(),
        key: plugin_id.to_owned(),
    }) {
        let _ = kernel.call_service(services::STORAGE, "kv_delete", input).await;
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
    let _ = kernel.call_service(services::STORAGE, "kv_put", input).await;
}

async fn delete_persisted_meta(kernel: &Kernel, plugin_id: &str) {
    let Ok(input) = Payload::json(&KvDeleteReq {
        namespace: WASM_META_NAMESPACE.to_owned(),
        key: plugin_id.to_owned(),
    }) else {
        return;
    };
    let _ = kernel.call_service(services::STORAGE, "kv_delete", input).await;
}

async fn load_persisted_meta(kernel: &Kernel) -> BTreeMap<String, PersistedPluginEntry> {
    let Ok(input) = Payload::json(&KvListReq {
        namespace: WASM_META_NAMESPACE.to_owned(),
        prefix: String::new(),
    }) else {
        return BTreeMap::new();
    };
    let Ok(output) = kernel.call_service(services::STORAGE, "kv_list", input).await else {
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

async fn load_persisted_records(kernel: &Kernel) -> Vec<StoredWasmRecord> {
    let Ok(input) = Payload::json(&KvListReq {
        namespace: WASM_NAMESPACE.to_owned(),
        prefix: String::new(),
    }) else {
        return Vec::new();
    };
    let Ok(output) = kernel.call_service(services::STORAGE, "kv_list", input).await else {
        return Vec::new();
    };
    let Ok(res) = output.parse_json::<KvListRes>() else {
        return Vec::new();
    };
    res.entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<StoredWasmRecord>(entry.value).ok())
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
    let Ok(output) = kernel.call_service(services::STORAGE, "kv_get", input).await else {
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
    let _ = kernel.call_service(services::STORAGE, "kv_put", input).await;
}

async fn emit_ui_updated(kernel: &Kernel) {
    if let Ok(payload) = Payload::json(&json!({ "kind": "plugins" })) {
        let _ = kernel.emit(topics::UI_UPDATED, payload).await;
    }
}

fn decode_wasm(encoded: &str) -> Result<Vec<u8>, KernelError> {
    STANDARD
        .decode(encoded)
        .map_err(|error| KernelError::plugin("invalid_base64", error.to_string()))
}
