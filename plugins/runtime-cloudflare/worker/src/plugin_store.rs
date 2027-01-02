use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::lock::Mutex as AsyncMutex;
use nacho_contracts::plugin_abi::{PluginRecord, PluginScope};
use nacho_contracts::topics;
use nacho_kernel::{
    BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance, PluginState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::send::SendWrapper;
use worker::{Bucket, Env, Method, Request, RequestInit, SqlStorage, State};

use crate::github_authority::internal::INTERNAL_HEADER;
use crate::plugin_cf::CfWasmPlugin;
use crate::plugin_proxy::{self, EventQueue, RemotePlugin};
use crate::storage_do::{ensure_tables, hex_lower, read_kv, write_rows};
use crate::stream_cf::StreamHub;
use crate::worker_app::{Role, SESSION_BINDING, UI_OBJECT, worker_failure};
use crate::{account, deadline};

const CACHE_TTL_MS: u64 = 30_000;
const REGISTRY_MS: u64 = 5_000;
const NAMESPACE: &str = "plugin_hub";
const ID_KEY: &str = "plugin_id";
const RECORD_KEY: &str = "record";
const RESERVED_PREFIXES: [&str; 2] = ["nacho.cf.", "nacho.host."];
const RESERVED_IDS: [&str; 53] = [
    "nacho.accounts",
    "nacho.acp-harness-agy",
    "nacho.acp-harness-claude",
    "nacho.acp-harness-codex",
    "nacho.acp-harness-opencode",
    "nacho.acp-harness-vibe",
    "nacho.acp-host-boat",
    "nacho.acp-host.boat",
    "nacho.acp-remote",
    "nacho.agents-md",
    "nacho.automations",
    "nacho.catalog.models-dev",
    "nacho.channels",
    "nacho.codemode",
    "nacho.commands",
    "nacho.decisions",
    "nacho.durable-loop",
    "nacho.github",
    "nacho.llm",
    "nacho.orchestration",
    "nacho.permissions",
    "nacho.plugin-repos",
    "nacho.projects",
    "nacho.provider.alibaba-token-plan",
    "nacho.provider.anthropic",
    "nacho.provider.deepseek",
    "nacho.provider.gemini",
    "nacho.provider.openai",
    "nacho.provider.opencode-go",
    "nacho.provider.openrouter",
    "nacho.providers",
    "nacho.sandbox-boat",
    "nacho.sandbox-cloudflare",
    "nacho.sandbox-registry",
    "nacho.session-log",
    "nacho.swarm",
    "nacho.thread-titles",
    "nacho.tools.core",
    "nacho.ui-compute",
    "nacho.ui-conversation",
    "nacho.ui-registry",
    "nacho.ui-sidebar",
    "nacho.ui-workbench",
    "nacho.ui.channels",
    "nacho.ui.conversation",
    "nacho.ui.shell",
    "nacho.ui.sidebar",
    "nacho.ui.theme-obsidian",
    "nacho.ui.workbench",
    "nacho.usage",
    "nacho.web-search",
    "nacho.web-search.exa",
    "nacho.web-search.tavily",
];

pub(crate) type Failures = BTreeMap<String, String>;

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn is_reserved(plugin_id: &str) -> bool {
    RESERVED_IDS.binary_search(&plugin_id).is_ok()
        || RESERVED_PREFIXES
            .iter()
            .any(|prefix| plugin_id.starts_with(prefix))
}

pub(crate) fn valid_id(plugin_id: &str) -> bool {
    (1..=128).contains(&plugin_id.len())
        && plugin_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(Sha256::digest(bytes))
}

fn artifact_key(sha256: &str) -> String {
    format!("plugins/{sha256}.wasm")
}

fn artifact_error(error: worker::Error) -> KernelError {
    KernelError::plugin("plugin_artifact", error.to_string())
}

fn bucket(env: &Env) -> Result<Bucket, KernelError> {
    env.bucket("NACHO_STORAGE").map_err(artifact_error)
}

pub(crate) async fn has_wasm(env: &Env, sha256: &str) -> Result<bool, KernelError> {
    let object = bucket(env)?.head(artifact_key(sha256)).await;
    Ok(object.map_err(artifact_error)?.is_some())
}

pub(crate) async fn put_wasm(env: &Env, sha256: &str, bytes: &[u8]) -> Result<(), KernelError> {
    bucket(env)?
        .put(artifact_key(sha256), bytes.to_vec())
        .execute()
        .await
        .map_err(artifact_error)?;
    Ok(())
}

pub(crate) async fn get_wasm(env: &Env, sha256: &str) -> Result<Vec<u8>, KernelError> {
    let missing = || KernelError::plugin("plugin_artifact", format!("Missing artifact {sha256}"));
    let object = bucket(env)?
        .get(artifact_key(sha256))
        .execute()
        .await
        .map_err(artifact_error)?
        .ok_or_else(missing)?;
    let bytes = object
        .body()
        .ok_or_else(missing)?
        .bytes()
        .await
        .map_err(artifact_error)?;
    if sha256_hex(&bytes) != sha256 {
        return Err(KernelError::plugin("checksum_mismatch", sha256));
    }
    Ok(bytes)
}

pub(crate) async fn delete_wasm(env: &Env, sha256: &str) -> Result<(), KernelError> {
    bucket(env)?
        .delete(artifact_key(sha256))
        .await
        .map_err(artifact_error)
}

#[derive(Clone, Default, Deserialize)]
pub(crate) struct Registry {
    pub rev: u64,
    #[serde(default)]
    pub plugins: Vec<PluginRecord>,
    #[serde(default)]
    pub unchanged: bool,
}

impl Registry {
    pub(crate) fn find(&self, plugin_id: &str) -> Option<&PluginRecord> {
        self.plugins
            .iter()
            .find(|record| record.plugin_id == plugin_id)
    }
}

async fn account_call(
    env: &Env,
    method: Method,
    path: &str,
    body: Option<String>,
) -> Result<Value, KernelError> {
    let mut init = RequestInit::new();
    init.with_method(method);
    init.headers
        .set(INTERNAL_HEADER, "1")
        .map_err(worker_failure)?;
    init.with_body(body.map(Into::into));
    let url = format!("https://nacho.internal/sync/internal/plugins{path}");
    let req = Request::new_with_init(&url, &init).map_err(worker_failure)?;
    let stub = env
        .durable_object(SESSION_BINDING)
        .and_then(|ns| {
            ns.id_from_name(account::edge::OBJECT)
                .and_then(|id| id.get_stub())
        })
        .map_err(worker_failure)?;
    let send = async {
        let mut res = stub.fetch_with_request(req).await.map_err(worker_failure)?;
        let value: Value = res.json().await.map_err(worker_failure)?;
        Ok((res.status_code(), value))
    };
    let (status, value) = deadline::within(REGISTRY_MS, send).await.unwrap_or_else(|| {
        Err(KernelError::plugin(
            "plugin_registry",
            "Plugin registry timed out",
        ))
    })?;
    if status >= 400 {
        let code = value["error"].as_str().unwrap_or("plugin_registry");
        return Err(KernelError::plugin(
            code,
            format!("Plugin registry returned {status}"),
        ));
    }
    Ok(value)
}

async fn fetch_registry(env: &Env, known: Option<u64>) -> Result<Registry, KernelError> {
    let query = known.map_or_else(String::new, |rev| format!("?rev={rev}"));
    let value = account_call(env, Method::Get, &query, None).await?;
    serde_json::from_value(value).map_err(|e| KernelError::Serialization(e.to_string()))
}

pub(crate) async fn mutate(env: &Env, action: &str, body: &Value) -> Result<(), KernelError> {
    account_call(
        env,
        Method::Post,
        &format!("/{action}"),
        Some(body.to_string()),
    )
    .await
    .map(|_| ())
}

pub(crate) fn plugin_object(sql: &SqlStorage) -> Option<String> {
    read_kv::<String>(sql, NAMESPACE, ID_KEY).ok().flatten()
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ReconcileBody {
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub record: Option<PluginRecord>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct ReconcileReply {
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub failures: Failures,
}

#[derive(Default)]
struct Cache {
    registry: Registry,
    fetched_ms: u64,
    loaded: bool,
}

struct Applied {
    record: PluginRecord,
    guest: Option<Arc<CfWasmPlugin>>,
    error: Option<String>,
}

struct DisabledPlugin(Manifest);

impl PluginInstance for DisabledPlugin {
    fn describe(&self) -> Manifest {
        self.0.clone()
    }

    fn mount<'a>(&'a self, _: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async { Ok(()) })
    }
}

pub(crate) struct DynamicPlugins {
    env: Env,
    state: SendWrapper<Arc<State>>,
    role: SendWrapper<Rc<Cell<Role>>>,
    hub: StreamHub,
    cache: Mutex<Cache>,
    applied: Mutex<BTreeMap<String, Applied>>,
    gate: AsyncMutex<()>,
}

impl DynamicPlugins {
    pub(crate) fn new(
        state: Arc<State>,
        env: Env,
        role: Rc<Cell<Role>>,
        hub: StreamHub,
    ) -> Self {
        Self {
            env,
            state: SendWrapper::new(state),
            role: SendWrapper::new(role),
            hub,
            cache: Mutex::default(),
            applied: Mutex::default(),
            gate: AsyncMutex::new(()),
        }
    }

    pub(crate) fn env(&self) -> &Env {
        &self.env
    }

    pub(crate) fn busy(&self) -> bool {
        self.hub.active_turns() > 0
    }

    fn sql(&self) -> SqlStorage {
        self.state.storage().sql()
    }

    pub(crate) fn owns(&self, plugin_id: &str) -> bool {
        self.env
            .durable_object(SESSION_BINDING)
            .and_then(|ns| {
                ns.id_from_name(&plugin_proxy::object(plugin_id))
                    .map(|id| id == self.state.id())
            })
            .unwrap_or(false)
    }

    pub(crate) fn adopt(&self, plugin_id: &str) -> Result<(), KernelError> {
        if !valid_id(plugin_id) || is_reserved(plugin_id) || !self.owns(plugin_id) {
            return Err(KernelError::PluginNotFound(plugin_id.to_owned()));
        }
        self.role.set(Role::Plugin);
        let sql = self.sql();
        ensure_tables(&sql)?;
        if plugin_object(&sql).as_deref() != Some(plugin_id) {
            write_rows(&sql, &[(NAMESPACE, ID_KEY, json!(plugin_id))])?;
        }
        Ok(())
    }

    pub(crate) async fn registry(&self, force: bool) -> Result<(Registry, bool), KernelError> {
        let now = js_sys::Date::now() as u64;
        let known = {
            let cache = lock(&self.cache);
            if cache.loaded && !force && now.saturating_sub(cache.fetched_ms) < CACHE_TTL_MS {
                return Ok((cache.registry.clone(), false));
            }
            cache.loaded.then_some(cache.registry.rev)
        };
        let fetched = fetch_registry(&self.env, known).await?;
        let mut cache = lock(&self.cache);
        if !fetched.unchanged && (!cache.loaded || fetched.rev >= cache.registry.rev) {
            cache.registry = fetched;
        }
        cache.loaded = true;
        cache.fetched_ms = now;
        Ok((cache.registry.clone(), true))
    }

    pub(crate) fn expire(&self) {
        lock(&self.cache).fetched_ms = 0;
    }

    fn wants(&self, scope: PluginScope) -> bool {
        match self.role.get() {
            Role::Session => scope != PluginScope::Ui,
            Role::Ui => scope != PluginScope::Session,
            Role::Plugin => scope == PluginScope::Singleton,
            Role::Account | Role::Zone | Role::Pool => false,
        }
    }

    fn hosts(&self, scope: PluginScope) -> bool {
        matches!(
            (self.role.get(), scope),
            (Role::Session, PluginScope::Session)
                | (Role::Ui, PluginScope::Ui)
                | (Role::Plugin, PluginScope::Singleton)
        )
    }

    pub(crate) async fn reconcile(
        &self,
        kernel: &Kernel,
        force: bool,
    ) -> Result<Failures, KernelError> {
        let _gate = self.gate.lock().await;
        let (desired, retry) = match self.role.get() {
            Role::Session | Role::Ui => {
                let (registry, refreshed) = self.registry(force).await?;
                (registry.plugins, refreshed)
            }
            Role::Plugin => (self.stored_record().into_iter().collect(), true),
            Role::Account | Role::Zone | Role::Pool => return Ok(Failures::new()),
        };
        Ok(self.apply(kernel, desired, retry).await)
    }

    pub(crate) async fn reconcile_on_boot(&self, kernel: &Kernel) {
        match self.reconcile(kernel, true).await {
            Ok(failures) => report(&failures),
            Err(error) => worker::console_warn!("Dynamic plugins unavailable: {}", error),
        }
    }

    pub(crate) async fn before_turn(&self, kernel: &Kernel) {
        if self.role.get() != Role::Session {
            return;
        }
        if self.hub.active_turns() > 1 {
            drop(self.gate.lock().await);
            return;
        }
        match self.reconcile(kernel, false).await {
            Ok(failures) => report(&failures),
            Err(error) => worker::console_warn!("Plugin reconcile skipped: {}", error),
        }
    }

    async fn apply(
        &self,
        kernel: &Kernel,
        desired: Vec<PluginRecord>,
        retry: bool,
    ) -> Failures {
        let desired: BTreeMap<String, PluginRecord> = desired
            .into_iter()
            .filter(|record| self.wants(record.scope) && !is_reserved(&record.plugin_id))
            .map(|record| (record.plugin_id.clone(), record))
            .collect();
        let stale: Vec<String> = lock(&self.applied)
            .keys()
            .filter(|id| !desired.contains_key(*id))
            .cloned()
            .collect();
        for id in stale {
            if let Err(error) = kernel.unload(&id).await {
                worker::console_warn!("Plugin {} unload failed: {}", id, error);
            }
            lock(&self.applied).remove(&id);
        }
        let mut failures = Failures::new();
        for (id, record) in desired {
            if let Some(error) = self.apply_one(kernel, record, retry).await {
                failures.insert(id, error);
            }
        }
        failures
    }

    async fn apply_one(
        &self,
        kernel: &Kernel,
        record: PluginRecord,
        retry: bool,
    ) -> Option<String> {
        let id = record.plugin_id.clone();
        let (owned, previous_error) = match lock(&self.applied).get(&id) {
            Some(applied) if applied.record == record => match &applied.error {
                Some(error) if retry => (true, Some(error.clone())),
                error => return error.clone(),
            },
            Some(_) => (true, None),
            None => (false, None),
        };
        if !owned && kernel.has_plugin(&id) {
            return Some("Plugin id belongs to a bundled plugin".to_owned());
        }
        if previous_error.is_some() {
            worker::console_log!("Retrying plugin {}", id);
        }
        let guest = (record.enabled && self.hosts(record.scope)).then(|| Arc::new(self.guest(&record)));
        let result = self.install(kernel, &record, guest.clone()).await;
        let error = result
            .err()
            .map(|error| error.to_string())
            .or_else(|| mount_failure(kernel, &id));
        if kernel.has_plugin(&id) {
            lock(&self.applied).insert(
                id,
                Applied {
                    record,
                    guest,
                    error: error.clone(),
                },
            );
        }
        error
    }

    fn guest(&self, record: &PluginRecord) -> CfWasmPlugin {
        let events = EventQueue::new(self.state.0.clone());
        let remote = self.role.get() == Role::Plugin;
        CfWasmPlugin::new(self.env.clone(), record, events, remote)
    }

    async fn install(
        &self,
        kernel: &Kernel,
        record: &PluginRecord,
        guest: Option<Arc<CfWasmPlugin>>,
    ) -> Result<(), KernelError> {
        let id = &record.plugin_id;
        if !record.enabled {
            if !kernel.has_plugin(id) {
                let manifest = Manifest {
                    id: id.clone(),
                    version: record.version.clone(),
                    provides: record.provides.clone(),
                    requires: Vec::new(),
                };
                let plugin = Arc::new(DisabledPlugin(manifest));
                kernel.register_plugin(plugin, Payload::empty()).await?;
            }
            return kernel.disable(id).await;
        }
        let instance: Arc<dyn PluginInstance> = match guest {
            Some(guest) => guest,
            None => Arc::new(RemotePlugin::new(
                self.env.clone(),
                record.clone(),
                EventQueue::new(self.state.0.clone()),
            )),
        };
        if kernel.has_plugin(id) {
            kernel.reload_plugin(id, instance, None).await
        } else {
            kernel
                .register_plugin(instance, Payload::empty())
                .await
                .map(|_| ())
        }
    }

    fn stored_record(&self) -> Option<PluginRecord> {
        read_kv::<Option<PluginRecord>>(&self.sql(), NAMESPACE, RECORD_KEY)
            .ok()
            .flatten()
            .flatten()
    }

    fn mounted(&self, sha256: &str) -> bool {
        lock(&self.applied).values().any(|applied| {
            applied.record.enabled && applied.error.is_none() && applied.record.sha256 == sha256
        })
    }

    pub(crate) async fn ensure_singleton(
        &self,
        kernel: &Kernel,
        plugin_id: &str,
        sha256: &str,
    ) -> Result<(), KernelError> {
        if !self.mounted(sha256) {
            self.adopt_record(kernel, plugin_id, None).await?;
        }
        Ok(())
    }

    pub(crate) async fn adopt_record(
        &self,
        kernel: &Kernel,
        plugin_id: &str,
        candidate: Option<PluginRecord>,
    ) -> Result<Vec<String>, KernelError> {
        let _gate = self.gate.lock().await;
        let record = match candidate {
            Some(record) => Some(record),
            None => self.registry(true).await?.0.find(plugin_id).cloned(),
        };
        let record = record.filter(|record| {
            record.plugin_id == plugin_id && record.scope == PluginScope::Singleton
        });
        let previous = self.stored_record();
        let mut failures = self
            .apply(kernel, record.clone().into_iter().collect(), true)
            .await;
        if let Some(error) = failures.remove(plugin_id) {
            self.apply(kernel, previous.into_iter().collect(), true)
                .await;
            return Err(KernelError::plugin("mount_failed", error));
        }
        write_rows(&self.sql(), &[(NAMESPACE, RECORD_KEY, json!(record))])?;
        Ok(lock(&self.applied)
            .get(plugin_id)
            .and_then(|applied| applied.guest.as_ref())
            .map(|guest| guest.topics())
            .unwrap_or_default())
    }

    pub(crate) async fn sync_singleton(
        &self,
        kernel: &Kernel,
        plugin_id: &str,
        record: Option<PluginRecord>,
    ) -> Result<Vec<String>, KernelError> {
        if self.role.get() == Role::Plugin && self.owns(plugin_id) {
            return self.adopt_record(kernel, plugin_id, record).await;
        }
        let body = ReconcileBody {
            plugin_id: Some(plugin_id.to_owned()),
            record,
        };
        let target = plugin_proxy::object(plugin_id);
        let reply: ReconcileReply =
            plugin_proxy::post(&self.env, &target, plugin_proxy::RECONCILE_PATH, &body).await?;
        Ok(reply.events)
    }

    pub(crate) async fn publish(&self, kernel: &Kernel) -> Result<Failures, KernelError> {
        self.expire();
        let mut failures = Failures::new();
        if self.role.get() != Role::Ui {
            let body = ReconcileBody {
                plugin_id: None,
                record: None,
            };
            let reply: ReconcileReply =
                plugin_proxy::post(&self.env, UI_OBJECT, plugin_proxy::RECONCILE_PATH, &body)
                    .await?;
            failures = reply.failures;
        }
        if matches!(self.role.get(), Role::Ui | Role::Session) && !self.busy() {
            failures.extend(self.reconcile(kernel, true).await?);
        }
        emit_updated(kernel).await;
        Ok(failures)
    }
}

fn report(failures: &Failures) {
    for (id, error) in failures {
        worker::console_warn!("Plugin {} failed: {}", id, error);
    }
}

fn mount_failure(kernel: &Kernel, plugin_id: &str) -> Option<String> {
    kernel
        .status()
        .plugins
        .into_iter()
        .find(|plugin| plugin.id == plugin_id)
        .and_then(|plugin| match plugin.state {
            PluginState::Failed(error) => Some(error),
            _ => None,
        })
}

pub(crate) async fn emit_updated(kernel: &Kernel) {
    if let Ok(payload) = Payload::json(&json!({ "kind": "plugins" })) {
        let _ = kernel.emit(topics::UI_UPDATED, payload).await;
    }
}
