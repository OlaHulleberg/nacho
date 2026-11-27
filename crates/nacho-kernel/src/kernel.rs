use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::context::Context;
use crate::plugin::{PluginInstance, PluginLoader};
use crate::scope::{DisposeFn, ScopeId, ScopeTree};
use crate::types::{Handle, InterceptOutcome, KernelError, Manifest, Payload, PluginId, PluginState};

struct ServiceEntry {
    handle: Handle,
    owner: PluginId,
    instance: Arc<dyn PluginInstance>,
}

struct SubscriptionEntry {
    handle: Handle,
    #[allow(dead_code)]
    owner: PluginId,
    instance: Arc<dyn PluginInstance>,
}

struct InterceptorEntry {
    handle: Handle,
    #[allow(dead_code)]
    owner: PluginId,
    priority: i32,
    instance: Arc<dyn PluginInstance>,
}

struct PluginSlot {
    manifest: Manifest,
    instance: Arc<dyn PluginInstance>,
    config: Payload,
    state: PluginState,
    active_scope: Option<ScopeId>,
}

struct Registry {
    scopes: ScopeTree,
    plugins: HashMap<PluginId, PluginSlot>,
    services: HashMap<String, ServiceEntry>,
    subscriptions: HashMap<String, Vec<SubscriptionEntry>>,
    interceptors: HashMap<String, Vec<InterceptorEntry>>,
}

impl Registry {
    fn new() -> Self {
        Self {
            scopes: ScopeTree::new(),
            plugins: HashMap::new(),
            services: HashMap::new(),
            subscriptions: HashMap::new(),
            interceptors: HashMap::new(),
        }
    }

    fn missing_requires(&self, manifest: &Manifest) -> Vec<String> {
        manifest
            .requires
            .iter()
            .filter(|req| !self.services.contains_key(req.as_str()))
            .cloned()
            .collect()
    }
}

pub(crate) struct KernelInner {
    reg: RwLock<Registry>,
    loader: Option<Arc<dyn PluginLoader>>,
}

impl KernelInner {
    pub(crate) fn fork_scope(&self, parent: ScopeId) -> Result<ScopeId, KernelError> {
        let mut reg = self.reg.write().expect("kernel lock poisoned");
        reg.scopes.fork(parent)
    }

    pub(crate) fn track_custom_disposable(
        &self,
        scope: ScopeId,
        cleanup: DisposeFn,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.reg.write().expect("kernel lock poisoned");
        let handle = reg.scopes.alloc_handle();
        reg.scopes.track(scope, handle, cleanup)
    }

    pub(crate) fn provide_service(
        self: &Arc<Self>,
        scope: ScopeId,
        owner: &str,
        service: String,
        instance: Arc<dyn PluginInstance>,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.reg.write().expect("kernel lock poisoned");
        if let Some(existing) = reg.services.get(&service) {
            return Err(KernelError::ServiceAlreadyProvided(
                service,
                existing.owner.clone(),
            ));
        }
        let handle = reg.scopes.alloc_handle();
        let service_key = service.clone();
        let weak_inner = Arc::downgrade(self);
        reg.scopes.track(
            scope,
            handle,
            Box::new(move || {
                if let Some(inner) = weak_inner.upgrade() {
                    let mut r = inner.reg.write().expect("kernel lock poisoned");
                    if r.services
                        .get(&service_key)
                        .is_some_and(|e| e.handle == handle)
                    {
                        r.services.remove(&service_key);
                        debug!(service = %service_key, "service unregistered via LIFO disposable");
                    }
                }
            }),
        )?;
        reg.services.insert(
            service.clone(),
            ServiceEntry {
                handle,
                owner: owner.to_owned(),
                instance,
            },
        );
        debug!(plugin = owner, service = %service, "service registered");
        Ok(handle)
    }

    pub(crate) fn subscribe(
        self: &Arc<Self>,
        scope: ScopeId,
        owner: &str,
        topic: String,
        instance: Arc<dyn PluginInstance>,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.reg.write().expect("kernel lock poisoned");
        let handle = reg.scopes.alloc_handle();
        let topic_key = topic.clone();
        let weak_inner = Arc::downgrade(self);
        reg.scopes.track(
            scope,
            handle,
            Box::new(move || {
                if let Some(inner) = weak_inner.upgrade() {
                    let mut r = inner.reg.write().expect("kernel lock poisoned");
                    if let Some(list) = r.subscriptions.get_mut(&topic_key) {
                        list.retain(|e| e.handle != handle);
                        if list.is_empty() {
                            r.subscriptions.remove(&topic_key);
                        }
                    }
                }
            }),
        )?;
        reg.subscriptions
            .entry(topic)
            .or_default()
            .push(SubscriptionEntry {
                handle,
                owner: owner.to_owned(),
                instance,
            });
        Ok(handle)
    }

    pub(crate) fn intercept(
        self: &Arc<Self>,
        scope: ScopeId,
        owner: &str,
        topic: String,
        priority: i32,
        instance: Arc<dyn PluginInstance>,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.reg.write().expect("kernel lock poisoned");
        let handle = reg.scopes.alloc_handle();
        let topic_key = topic.clone();
        let weak_inner = Arc::downgrade(self);
        reg.scopes.track(
            scope,
            handle,
            Box::new(move || {
                if let Some(inner) = weak_inner.upgrade() {
                    let mut r = inner.reg.write().expect("kernel lock poisoned");
                    if let Some(list) = r.interceptors.get_mut(&topic_key) {
                        list.retain(|e| e.handle != handle);
                        if list.is_empty() {
                            r.interceptors.remove(&topic_key);
                        }
                    }
                }
            }),
        )?;
        let list = reg.interceptors.entry(topic).or_default();
        list.push(InterceptorEntry {
            handle,
            owner: owner.to_owned(),
            priority,
            instance,
        });
        list.sort_by_key(|e| (e.priority, e.handle));
        Ok(handle)
    }

    pub(crate) fn dispose_handle(&self, handle: Handle) {
        let cleanup = {
            let mut reg = self.reg.write().expect("kernel lock poisoned");
            reg.scopes.take_handle(handle)
        };
        if let Some(f) = cleanup {
            f();
        }
    }

    pub(crate) fn dispose_scope(&self, scope: ScopeId) {
        let cleanups = {
            let mut reg = self.reg.write().expect("kernel lock poisoned");
            reg.scopes.take_scope_cleanups(scope)
        };
        for cleanup in cleanups {
            cleanup();
        }
    }

    pub(crate) async fn call_service(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let instance = {
            let reg = self.reg.read().expect("kernel lock poisoned");
            reg.services
                .get(service)
                .map(|e| Arc::clone(&e.instance))
                .ok_or_else(|| KernelError::ServiceNotFound(service.to_owned()))?
        };
        instance.invoke_service(service, method, input).await
    }

    pub(crate) async fn emit(
        &self,
        topic: &str,
        mut payload: Payload,
    ) -> Result<Payload, KernelError> {
        let interceptors: Vec<Arc<dyn PluginInstance>> = {
            let reg = self.reg.read().expect("kernel lock poisoned");
            reg.interceptors
                .get(topic)
                .map(|list| list.iter().map(|e| Arc::clone(&e.instance)).collect())
                .unwrap_or_default()
        };

        for interceptor in interceptors {
            match interceptor.on_intercept(topic, payload).await? {
                InterceptOutcome::Pass(next) => payload = next,
                InterceptOutcome::Halt(final_payload) => return Ok(final_payload),
            }
        }

        let subscribers: Vec<Arc<dyn PluginInstance>> = {
            let reg = self.reg.read().expect("kernel lock poisoned");
            reg.subscriptions
                .get(topic)
                .map(|list| list.iter().map(|e| Arc::clone(&e.instance)).collect())
                .unwrap_or_default()
        };

        for subscriber in subscribers {
            if let Err(err) = subscriber.on_event(topic, payload.clone()).await {
                warn!(topic, error = %err, "event subscriber returned error");
            }
        }

        Ok(payload)
    }
}

/// Point-in-time snapshot of a single plugin for observability & diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSnapshot {
    pub id: PluginId,
    pub version: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    pub state: PluginState,
}

/// Point-in-time diagnostic snapshot of the entire kernel (useful for zero-leak verification).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelStatus {
    pub plugins: Vec<PluginSnapshot>,
    pub active_services: Vec<String>,
    pub active_subscriptions: usize,
    pub active_interceptors: usize,
    pub active_scopes: usize,
    pub active_handles: usize,
}

/// The pure Cordis microkernel host.
#[derive(Clone)]
pub struct Kernel {
    inner: Arc<KernelInner>,
}

impl Default for Kernel {
    fn default() -> Self {
        Self::new()
    }
}

impl Kernel {
    /// Create a kernel with no binary loader (supports native/static `PluginInstance`s).
    pub fn new() -> Self {
        Self {
            inner: Arc::new(KernelInner {
                reg: RwLock::new(Registry::new()),
                loader: None,
            }),
        }
    }

    /// Create a kernel backed by a [`PluginLoader`] (e.g., Wasmtime `.wasm` component loader).
    pub fn with_loader(loader: Arc<dyn PluginLoader>) -> Self {
        Self {
            inner: Arc::new(KernelInner {
                reg: RwLock::new(Registry::new()),
                loader: Some(loader),
            }),
        }
    }

    /// Load a plugin from raw artifact bytes (e.g., `.wasm` component) via the configured loader.
    pub async fn load_bytes(
        &self,
        bytes: &[u8],
        config: Payload,
    ) -> Result<PluginId, KernelError> {
        let loader = self.inner.loader.as_ref().ok_or(KernelError::NoLoader)?;
        let instance = loader.load(bytes)?;
        self.register_plugin(instance, config).await
    }

    /// Register any [`PluginInstance`] and reconcile reactive dependencies.
    pub async fn register_plugin(
        &self,
        instance: Arc<dyn PluginInstance>,
        config: Payload,
    ) -> Result<PluginId, KernelError> {
        let manifest = instance.describe();
        let id = manifest.id.clone();

        {
            let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
            if reg.plugins.contains_key(&id) {
                return Err(KernelError::AlreadyRegistered(id));
            }
            let missing = reg.missing_requires(&manifest);
            reg.plugins.insert(
                id.clone(),
                PluginSlot {
                    manifest,
                    instance,
                    config,
                    state: PluginState::Pending { missing },
                    active_scope: None,
                },
            );
        }

        self.reconcile().await;
        Ok(id)
    }

    /// Unload a plugin, unwinding its EffectScope in LIFO order and suspending any dependents.
    pub async fn unload(&self, plugin_id: &str) -> Result<(), KernelError> {
        let (instance, scope) = {
            let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
            let slot = reg
                .plugins
                .remove(plugin_id)
                .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
            (slot.instance, slot.active_scope)
        };

        if let Some(scope_id) = scope {
            if let Err(err) = instance.unmount().await {
                warn!(plugin = plugin_id, error = %err, "plugin unmount error during unload");
            }
            self.inner.dispose_scope(scope_id);
        }

        info!(plugin = plugin_id, "plugin unloaded");
        self.reconcile().await;
        Ok(())
    }

    /// Atomically hot-swap a plugin from new artifact bytes, rolling back if mount fails.
    pub async fn reload_bytes(
        &self,
        plugin_id: &str,
        bytes: &[u8],
        new_config: Option<Payload>,
    ) -> Result<(), KernelError> {
        let loader = self.inner.loader.as_ref().ok_or(KernelError::NoLoader)?;
        let new_instance = loader.load(bytes)?;
        self.reload_plugin(plugin_id, new_instance, new_config).await
    }

    /// Atomically hot-swap an existing plugin instance with rollback on mount failure.
    pub async fn reload_plugin(
        &self,
        plugin_id: &str,
        new_instance: Arc<dyn PluginInstance>,
        new_config: Option<Payload>,
    ) -> Result<(), KernelError> {
        let new_manifest = new_instance.describe();
        if new_manifest.id != plugin_id {
            return Err(KernelError::PluginIdMismatch {
                expected: plugin_id.to_owned(),
                actual: new_manifest.id,
            });
        }

        // Snapshot previous state before making any mutations.
        let (old_instance, old_manifest, old_config, old_scope) = {
            let reg = self.inner.reg.read().expect("kernel lock poisoned");
            let slot = reg
                .plugins
                .get(plugin_id)
                .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
            (
                Arc::clone(&slot.instance),
                slot.manifest.clone(),
                slot.config.clone(),
                slot.active_scope,
            )
        };

        let target_config = new_config.unwrap_or_else(|| old_config.clone());

        // 1. Gracefully unmount old plugin & unwind its LIFO scope (retracting old services/hooks).
        if let Some(scope_id) = old_scope {
            if let Err(err) = old_instance.unmount().await {
                warn!(plugin = plugin_id, error = %err, "old plugin unmount error during reload");
            }
            self.inner.dispose_scope(scope_id);
        }

        // 2. Install new plugin into the slot and attempt to mount if dependencies are satisfied.
        let mount_attempt = {
            let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
            let missing = reg.missing_requires(&new_manifest);
            let root = reg.scopes.root();
            let maybe_scope = if missing.is_empty() {
                Some(reg.scopes.fork(root)?)
            } else {
                None
            };
            let slot = reg
                .plugins
                .get_mut(plugin_id)
                .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
            slot.manifest = new_manifest.clone();
            slot.instance = Arc::clone(&new_instance);
            slot.config = target_config.clone();
            slot.active_scope = maybe_scope;

            if let Some(scope_id) = maybe_scope {
                slot.state = PluginState::Active;
                Some(scope_id)
            } else {
                slot.state = PluginState::Pending { missing };
                None
            }
        };

        if let Some(new_scope) = mount_attempt {
            let ctx = Context {
                inner: Arc::clone(&self.inner),
                scope: new_scope,
                owner: plugin_id.to_owned(),
                instance: Arc::clone(&new_instance),
            };
            if let Err(mount_err) = new_instance.mount(ctx, target_config).await {
                // Rollback: unwind any partial effects from the failed new plugin.
                warn!(plugin = plugin_id, error = %mount_err, "hot-swap mount failed; rolling back");
                self.inner.dispose_scope(new_scope);

                // Restore old plugin slot and re-mount it if it was previously active.
                let rollback_scope = {
                    let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
                    let root = reg.scopes.root();
                    let missing = reg.missing_requires(&old_manifest);
                    let maybe_scope = if old_scope.is_some() && missing.is_empty() {
                        Some(reg.scopes.fork(root)?)
                    } else {
                        None
                    };
                    if let Some(slot) = reg.plugins.get_mut(plugin_id) {
                        slot.manifest = old_manifest;
                        slot.instance = Arc::clone(&old_instance);
                        slot.config = old_config.clone();
                        slot.active_scope = maybe_scope;
                        if maybe_scope.is_some() {
                            slot.state = PluginState::Active;
                        } else {
                            slot.state = PluginState::Pending { missing };
                        }
                        maybe_scope
                    } else {
                        None
                    }
                };

                if let Some(rb_scope) = rollback_scope {
                    let rb_ctx = Context {
                        inner: Arc::clone(&self.inner),
                        scope: rb_scope,
                        owner: plugin_id.to_owned(),
                        instance: Arc::clone(&old_instance),
                    };
                    if let Err(rb_err) = old_instance.mount(rb_ctx, old_config).await {
                        self.inner.dispose_scope(rb_scope);
                        let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
                        if let Some(slot) = reg.plugins.get_mut(plugin_id) {
                            slot.active_scope = None;
                            slot.state = PluginState::Failed(rb_err.to_string());
                        }
                    }
                }

                self.reconcile().await;
                return Err(mount_err);
            }
        }

        info!(
            plugin = plugin_id,
            version = %new_manifest.version,
            "plugin hot-swapped"
        );
        self.reconcile().await;
        Ok(())
    }

    /// Reconcile Cordis spatial dependencies (activate ready plugins, suspend deprived plugins).
    async fn reconcile(&self) {
        loop {
            let mut changed = false;

            // Pass 1: Suspend any Active plugin that lost a required service.
            let to_suspend: Vec<(PluginId, Arc<dyn PluginInstance>, ScopeId, Vec<String>)> = {
                let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
                let mut list = Vec::new();
                let ids: Vec<PluginId> = reg.plugins.keys().cloned().collect();
                for id in ids {
                    let missing = {
                        let slot = &reg.plugins[&id];
                        if slot.active_scope.is_none() {
                            continue;
                        }
                        reg.missing_requires(&slot.manifest)
                    };
                    if !missing.is_empty() {
                        let slot = reg.plugins.get_mut(&id).unwrap();
                        if let Some(scope_id) = slot.active_scope.take() {
                            slot.state = PluginState::Pending {
                                missing: missing.clone(),
                            };
                            list.push((id, Arc::clone(&slot.instance), scope_id, missing));
                        }
                    }
                }
                list
            };

            if !to_suspend.is_empty() {
                for (id, instance, scope_id, missing) in to_suspend {
                    debug!(plugin = %id, ?missing, "suspending plugin (missing dependencies)");
                    if let Err(err) = instance.unmount().await {
                        warn!(plugin = %id, error = %err, "unmount error while suspending");
                    }
                    self.inner.dispose_scope(scope_id);
                }
                // Re-check cascading suspensions before activating anything.
                continue;
            }

            // Pass 2: Activate any Pending plugin whose requirements are now all satisfied.
            let to_activate: Vec<(PluginId, Arc<dyn PluginInstance>, Payload, ScopeId)> = {
                let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
                let root = reg.scopes.root();
                let mut list = Vec::new();
                let mut ids: Vec<PluginId> = reg.plugins.keys().cloned().collect();
                ids.sort();
                for id in ids {
                    let ready = {
                        let slot = &reg.plugins[&id];
                        if !matches!(slot.state, PluginState::Pending { .. }) {
                            continue;
                        }
                        let missing = reg.missing_requires(&slot.manifest);
                        if !missing.is_empty() {
                            // Refresh missing list for accurate diagnostics.
                            if let Some(slot_mut) = reg.plugins.get_mut(&id) {
                                slot_mut.state = PluginState::Pending { missing };
                            }
                            false
                        } else {
                            true
                        }
                    };
                    if ready {
                        if let Ok(scope_id) = reg.scopes.fork(root) {
                            let slot = reg.plugins.get_mut(&id).unwrap();
                            slot.active_scope = Some(scope_id);
                            slot.state = PluginState::Active;
                            list.push((
                                id,
                                Arc::clone(&slot.instance),
                                slot.config.clone(),
                                scope_id,
                            ));
                        }
                    }
                }
                list
            };

            if !to_activate.is_empty() {
                changed = true;
                for (id, instance, config, scope_id) in to_activate {
                    let ctx = Context {
                        inner: Arc::clone(&self.inner),
                        scope: scope_id,
                        owner: id.clone(),
                        instance: Arc::clone(&instance),
                    };
                    match instance.mount(ctx, config).await {
                        Ok(()) => {
                            info!(plugin = %id, "plugin mounted");
                        }
                        Err(err) => {
                            warn!(plugin = %id, error = %err, "plugin mount failed");
                            self.inner.dispose_scope(scope_id);
                            let mut reg = self.inner.reg.write().expect("kernel lock poisoned");
                            if let Some(slot) = reg.plugins.get_mut(&id) {
                                slot.active_scope = None;
                                slot.state = PluginState::Failed(err.to_string());
                            }
                        }
                    }
                }
            }

            if !changed {
                break;
            }
        }
    }

    /// Invoke any currently active service.
    pub async fn call_service(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        self.inner.call_service(service, method, input).await
    }

    /// Emit an event into the kernel bus.
    pub async fn emit(&self, topic: &str, data: Payload) -> Result<Payload, KernelError> {
        self.inner.emit(topic, data).await
    }

    /// Return a full diagnostic snapshot of active plugins, services, hooks, and scopes.
    pub fn status(&self) -> KernelStatus {
        let reg = self.inner.reg.read().expect("kernel lock poisoned");
        let mut plugins: Vec<PluginSnapshot> = reg
            .plugins
            .values()
            .map(|slot| PluginSnapshot {
                id: slot.manifest.id.clone(),
                version: slot.manifest.version.clone(),
                provides: slot.manifest.provides.clone(),
                requires: slot.manifest.requires.clone(),
                state: slot.state.clone(),
            })
            .collect();
        plugins.sort_by(|a, b| a.id.cmp(&b.id));

        let mut active_services: Vec<String> = reg.services.keys().cloned().collect();
        active_services.sort();

        KernelStatus {
            plugins,
            active_services,
            active_subscriptions: reg.subscriptions.values().map(Vec::len).sum(),
            active_interceptors: reg.interceptors.values().map(Vec::len).sum(),
            active_scopes: reg.scopes.active_scope_count(),
            active_handles: reg.scopes.active_handle_count(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct ProviderPlugin {
        version: String,
        prefix: String,
        fail_mount: bool,
        dispose_log: Arc<Mutex<Vec<String>>>,
    }

    impl PluginInstance for ProviderPlugin {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.provider".into(),
                version: self.version.clone(),
                provides: vec!["service.greet".into()],
                requires: vec![],
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _config: Payload,
        ) -> crate::BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                let log = Arc::clone(&self.dispose_log);
                let v = self.version.clone();
                ctx.on_dispose(Box::new(move || {
                    log.lock().unwrap().push(format!("{v}:first"));
                }))?;

                ctx.provide_service("service.greet")?;
                ctx.subscribe("events.ping")?;

                // Fork a child scope and verify it unwinds BEFORE parent disposables (LIFO).
                let child = ctx.fork()?;
                let log_child = Arc::clone(&self.dispose_log);
                let v_child = self.version.clone();
                child.on_dispose(Box::new(move || {
                    log_child.lock().unwrap().push(format!("{v_child}:child"));
                }))?;

                let log2 = Arc::clone(&self.dispose_log);
                let v2 = self.version.clone();
                ctx.on_dispose(Box::new(move || {
                    log2.lock().unwrap().push(format!("{v2}:second"));
                }))?;

                if self.fail_mount {
                    return Err(KernelError::plugin("boom", "simulated mount failure"));
                }
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _service: &'a str,
            _method: &'a str,
            input: Payload,
        ) -> crate::BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                let name: String = input.parse_json()?;
                Payload::json(&format!("{}: {name}", self.prefix))
            })
        }
    }

    struct ConsumerPlugin {
        ctx_cell: Mutex<Option<Context>>,
    }

    impl ConsumerPlugin {
        fn new() -> Self {
            Self {
                ctx_cell: Mutex::new(None),
            }
        }
    }

    impl PluginInstance for ConsumerPlugin {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.consumer".into(),
                version: "0.1.0".into(),
                provides: vec!["service.shout".into()],
                requires: vec!["service.greet".into()],
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _config: Payload,
        ) -> crate::BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service("service.shout")?;
                *self.ctx_cell.lock().unwrap() = Some(ctx);
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _service: &'a str,
            _method: &'a str,
            input: Payload,
        ) -> crate::BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                let ctx = self.ctx_cell.lock().unwrap().clone().unwrap();
                let res = ctx.call_service("service.greet", "greet", input).await?;
                let text: String = res.parse_json()?;
                Payload::json(&text.to_uppercase())
            })
        }
    }

    struct InterceptorPlugin {
        id: String,
        priority: i32,
        suffix: String,
        halt: bool,
    }

    impl PluginInstance for InterceptorPlugin {
        fn describe(&self) -> Manifest {
            Manifest {
                id: self.id.clone(),
                version: "0.1.0".into(),
                provides: vec![],
                requires: vec![],
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _config: Payload,
        ) -> crate::BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.intercept("msg.pipe", self.priority)?;
                Ok(())
            })
        }

        fn on_intercept<'a>(
            &'a self,
            _topic: &'a str,
            data: Payload,
        ) -> crate::BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
            Box::pin(async move {
                let mut s: String = data.parse_json()?;
                s.push_str(&self.suffix);
                let out = Payload::json(&s)?;
                if self.halt {
                    Ok(InterceptOutcome::Halt(out))
                } else {
                    Ok(InterceptOutcome::Pass(out))
                }
            })
        }
    }

    #[tokio::test]
    async fn reactive_di_lifo_disposal_and_hot_swap_with_rollback() {
        let kernel = Kernel::new();
        let dispose_log = Arc::new(Mutex::new(Vec::new()));

        // 1. Register consumer BEFORE provider -> must remain Pending.
        kernel
            .register_plugin(Arc::new(ConsumerPlugin::new()), Payload::empty())
            .await
            .unwrap();
        let st = kernel.status();
        assert_eq!(
            st.plugins[0].state,
            PluginState::Pending {
                missing: vec!["service.greet".into()]
            }
        );
        assert!(st.active_services.is_empty());

        // 2. Register provider v1 -> consumer reactively activates!
        kernel
            .register_plugin(
                Arc::new(ProviderPlugin {
                    version: "1.0.0".into(),
                    prefix: "hello".into(),
                    fail_mount: false,
                    dispose_log: Arc::clone(&dispose_log),
                }),
                Payload::empty(),
            )
            .await
            .unwrap();

        let out: String = kernel
            .call_service("service.shout", "go", Payload::json(&"Nacho").unwrap())
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(out, "HELLO: NACHO");

        // 3. Hot-swap provider v1 -> v2 seamlessly.
        kernel
            .reload_plugin(
                "test.provider",
                Arc::new(ProviderPlugin {
                    version: "2.0.0".into(),
                    prefix: "meow".into(),
                    fail_mount: false,
                    dispose_log: Arc::clone(&dispose_log),
                }),
                None,
            )
            .await
            .unwrap();

        // Verify strict LIFO order: child scope unwound first, then second, then first.
        assert_eq!(
            *dispose_log.lock().unwrap(),
            vec!["1.0.0:child", "1.0.0:second", "1.0.0:first"]
        );

        let out2: String = kernel
            .call_service("service.shout", "go", Payload::json(&"Nacho").unwrap())
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(out2, "MEOW: NACHO");

        // 4. Hot-swap to a broken v3 -> fails mount and rolls back cleanly to v2!
        let err = kernel
            .reload_plugin(
                "test.provider",
                Arc::new(ProviderPlugin {
                    version: "3.0.0".into(),
                    prefix: "broken".into(),
                    fail_mount: true,
                    dispose_log: Arc::clone(&dispose_log),
                }),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, KernelError::Plugin { .. }));

        let out_after_rollback: String = kernel
            .call_service("service.shout", "go", Payload::json(&"Nacho").unwrap())
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(out_after_rollback, "MEOW: NACHO");

        // 5. Unload provider -> consumer suspends back to Pending, zero leaked services/scopes/handles!
        kernel.unload("test.provider").await.unwrap();
        let st_after = kernel.status();
        assert_eq!(st_after.active_services.len(), 0);
        assert_eq!(st_after.active_subscriptions, 0);
        assert_eq!(st_after.active_scopes, 0);
        assert_eq!(st_after.active_handles, 0);
        assert_eq!(
            st_after.plugins[0].state,
            PluginState::Pending {
                missing: vec!["service.greet".into()]
            }
        );
    }

    #[tokio::test]
    async fn waterfall_interceptors_order_and_halt() {
        let kernel = Kernel::new();
        kernel
            .register_plugin(
                Arc::new(InterceptorPlugin {
                    id: "int.b".into(),
                    priority: 20,
                    suffix: "->B".into(),
                    halt: false,
                }),
                Payload::empty(),
            )
            .await
            .unwrap();
        kernel
            .register_plugin(
                Arc::new(InterceptorPlugin {
                    id: "int.a".into(),
                    priority: 10,
                    suffix: "->A".into(),
                    halt: false,
                }),
                Payload::empty(),
            )
            .await
            .unwrap();

        let res: String = kernel
            .emit("msg.pipe", Payload::json(&"start").unwrap())
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(res, "start->A->B");

        // Add a halting interceptor at priority 15 -> runs after A, halts before B.
        kernel
            .register_plugin(
                Arc::new(InterceptorPlugin {
                    id: "int.stop".into(),
                    priority: 15,
                    suffix: "->HALT".into(),
                    halt: true,
                }),
                Payload::empty(),
            )
            .await
            .unwrap();

        let halted: String = kernel
            .emit("msg.pipe", Payload::json(&"start").unwrap())
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(halted, "start->A->HALT");

        // Unloading int.stop restores full pipeline.
        kernel.unload("int.stop").await.unwrap();
        let restored: String = kernel
            .emit("msg.pipe", Payload::json(&"start").unwrap())
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(restored, "start->A->B");
    }
}
