use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};

use crate::context::Context;
use crate::dispatch::{DispatchCall, DispatchPolicy, PluginLane};
use crate::lock_order::{LockRank, OrderedReadGuard, OrderedRwLock, OrderedWriteGuard};
use crate::plugin::{PluginInstance, PluginLoader, ServiceOutput};
use crate::scope::{DisposeFn, ScopeId, ScopeTree};
use crate::types::{
    Caller, CallerPolicy, Handle, InterceptOutcome, KernelError, Manifest, Payload, PluginId,
    PluginState,
};

pub(crate) struct ServiceRegistration<'a> {
    pub(crate) scope: ScopeId,
    pub(crate) owner: &'a str,
    pub(crate) service: String,
    pub(crate) instance: Arc<dyn PluginInstance>,
    pub(crate) policy: CallerPolicy,
}

pub(crate) struct ServiceCall<'a> {
    pub(crate) caller: &'a Caller,
    pub(crate) service: &'a str,
    pub(crate) method: &'a str,
    pub(crate) input: Payload,
    pub(crate) timeout: Option<Duration>,
}

#[derive(Clone)]
struct ServiceEntry {
    handle: Handle,
    owner: PluginId,
    instance: Arc<dyn PluginInstance>,
    policy: CallerPolicy,
    lane: Arc<PluginLane>,
}

#[derive(Clone)]
struct SubscriptionEntry {
    #[cfg(not(target_arch = "wasm32"))]
    mailbox: Arc<events::Mailbox>,
    handle: Handle,
    instance: Arc<dyn PluginInstance>,
}

#[derive(Clone)]
struct InterceptorEntry {
    handle: Handle,
    priority: i32,
    instance: Arc<dyn PluginInstance>,
}

#[derive(Clone)]
struct PluginSlot {
    manifest: Manifest,
    instance: Arc<dyn PluginInstance>,
    lane: Arc<PluginLane>,
    config: Payload,
    state: PluginState,
    active_scope: Option<ScopeId>,
}

struct PreviousPlugin {
    manifest: Manifest,
    instance: Arc<dyn PluginInstance>,
    config: Payload,
    was_active: bool,
}

struct SlotSpec {
    manifest: Manifest,
    instance: Arc<dyn PluginInstance>,
    config: Payload,
    should_activate: bool,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod events;
#[cfg(not(target_arch = "wasm32"))]
mod staging;
#[cfg(not(target_arch = "wasm32"))]
pub use staging::BatchOptions;

#[derive(Clone, Default)]
struct Routes {
    plugins: HashMap<PluginId, PluginSlot>,
    services: HashMap<String, ServiceEntry>,
    subscriptions: HashMap<String, Vec<SubscriptionEntry>>,
    interceptors: HashMap<String, Vec<InterceptorEntry>>,
}

struct Registry {
    #[cfg(not(target_arch = "wasm32"))]
    mailboxes: HashMap<ScopeId, Arc<events::Mailbox>>,
    scopes: ScopeTree,
    live: Routes,
    staged: Option<Routes>,
    revision: u64,
}

impl std::ops::Deref for Registry {
    type Target = Routes;

    fn deref(&self) -> &Routes {
        if crate::dispatch::is_staging()
            && let Some(staged) = &self.staged
        {
            return staged;
        }
        &self.live
    }
}

impl std::ops::DerefMut for Registry {
    fn deref_mut(&mut self) -> &mut Routes {
        if crate::dispatch::is_staging()
            && let Some(staged) = &mut self.staged
        {
            return staged;
        }
        self.revision = self.revision.wrapping_add(1);
        &mut self.live
    }
}

impl Registry {
    fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            mailboxes: HashMap::new(),
            scopes: ScopeTree::new(),
            live: Routes::default(),
            staged: None,
            revision: 0,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn close_mailbox(&mut self, scope: ScopeId) {
        if let Some(mailbox) = self.mailboxes.remove(&scope) {
            mailbox.close();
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
    #[cfg(not(target_arch = "wasm32"))]
    pending: events::Pending,
    publication: std::sync::Mutex<()>,
    reg: OrderedRwLock<Registry>,
    loader: Option<Arc<dyn PluginLoader>>,
    policy: DispatchPolicy,
    work: crate::work::WorkGate,
}

impl KernelInner {
    fn read_reg(&self) -> OrderedReadGuard<'_, Registry> {
        self.reg.read()
    }

    fn write_reg(&self) -> OrderedWriteGuard<'_, Registry> {
        let _publication = self.publication.lock().unwrap_or_else(|e| e.into_inner());
        self.reg.write()
    }

    fn make_lane(&self, plugin_id: &str, instance: &Arc<dyn PluginInstance>) -> Arc<PluginLane> {
        let queue = self
            .policy
            .resolve_queue(plugin_id, instance.max_concurrency());
        Arc::new(PluginLane::new(plugin_id.to_owned(), queue))
    }

    pub(crate) fn fork_scope(&self, parent: ScopeId) -> Result<ScopeId, KernelError> {
        self.write_reg().scopes.fork(parent)
    }

    pub(crate) fn track_custom_disposable(
        &self,
        scope: ScopeId,
        cleanup: DisposeFn,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.write_reg();
        let handle = reg.scopes.alloc_handle();
        reg.scopes.track(scope, handle, cleanup)
    }

    pub(crate) fn provide_service(
        self: &Arc<Self>,
        spec: ServiceRegistration<'_>,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.write_reg();
        if let Some(existing) = reg.services.get(&spec.service) {
            return Err(KernelError::ServiceAlreadyProvided(
                spec.service,
                existing.owner.clone(),
            ));
        }
        let handle = reg.scopes.alloc_handle();
        let service_key = spec.service.clone();
        let weak_inner = Arc::downgrade(self);
        reg.scopes.track(
            spec.scope,
            handle,
            Box::new(move || {
                if let Some(inner) = weak_inner.upgrade() {
                    let mut r = inner.write_reg();
                    if r.services
                        .get(&service_key)
                        .is_some_and(|e| e.handle == handle)
                    {
                        r.services.remove(&service_key);
                        debug!(service = %service_key, "service unregistered");
                    }
                }
            }),
        )?;
        let lane = reg
            .plugins
            .get(spec.owner)
            .map(|slot| Arc::clone(&slot.lane))
            .unwrap_or_else(|| self.make_lane(spec.owner, &spec.instance));
        reg.services.insert(
            spec.service.clone(),
            ServiceEntry {
                handle,
                owner: spec.owner.to_owned(),
                instance: spec.instance,
                policy: spec.policy,
                lane,
            },
        );
        debug!(plugin = spec.owner, service = %spec.service, "service registered");
        Ok(handle)
    }

    pub(crate) fn subscribe(
        self: &Arc<Self>,
        #[cfg(not(target_arch = "wasm32"))] mailbox: Arc<events::Mailbox>,
        scope: ScopeId,
        topic: String,
        instance: Arc<dyn PluginInstance>,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.write_reg();
        let handle = reg.scopes.alloc_handle();
        let topic_key = topic.clone();
        let weak_inner = Arc::downgrade(self);
        reg.scopes.track(
            scope,
            handle,
            Box::new(move || {
                if let Some(inner) = weak_inner.upgrade() {
                    let mut r = inner.write_reg();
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
                #[cfg(not(target_arch = "wasm32"))]
                mailbox,
                handle,
                instance,
            });
        Ok(handle)
    }

    pub(crate) fn intercept(
        self: &Arc<Self>,
        scope: ScopeId,
        topic: String,
        priority: i32,
        instance: Arc<dyn PluginInstance>,
    ) -> Result<Handle, KernelError> {
        let mut reg = self.write_reg();
        let handle = reg.scopes.alloc_handle();
        let topic_key = topic.clone();
        let weak_inner = Arc::downgrade(self);
        reg.scopes.track(
            scope,
            handle,
            Box::new(move || {
                if let Some(inner) = weak_inner.upgrade() {
                    let mut r = inner.write_reg();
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
            priority,
            instance,
        });
        list.sort_by_key(|e| (e.priority, e.handle));
        Ok(handle)
    }

    pub(crate) fn dispose_handle(&self, handle: Handle) {
        let cleanup = self.write_reg().scopes.take_handle(handle);
        if let Some(f) = cleanup {
            f();
        }
    }

    pub(crate) fn dispose_scope(&self, scope: ScopeId) {
        let cleanups = {
            let mut reg = self.write_reg();
            #[cfg(not(target_arch = "wasm32"))]
            reg.close_mailbox(scope);
            reg.scopes.take_scope_cleanups(scope)
        };
        for cleanup in cleanups {
            cleanup();
        }
    }

    pub(crate) async fn call_service(
        &self,
        caller: &Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let timeout = self.policy.timeout_for_input(service, method, &input);
        self.call_service_with_timeout(ServiceCall {
            caller,
            service,
            method,
            input,
            timeout,
        })
        .await
    }

    async fn prepare_dispatch<'a>(
        &self,
        call: ServiceCall<'a>,
    ) -> Result<(Arc<PluginLane>, DispatchCall<'a>), KernelError> {
        #[cfg(not(target_arch = "wasm32"))]
        if crate::dispatch::RETIRING.try_with(|_| ()).is_ok() {
            return Err(KernelError::plugin("retired", "plugin has been replaced"));
        }
        let work = if self.policy.blocks_hot_swap(call.service, call.method) {
            Some(self.work.enter().await)
        } else {
            None
        };
        let (instance, lane, allowed) = {
            let reg = self.read_reg();
            let entry = reg
                .services
                .get(call.service)
                .ok_or_else(|| KernelError::ServiceNotFound(call.service.to_owned()))?;
            (
                Arc::clone(&entry.instance),
                Arc::clone(&entry.lane),
                entry.policy.allows(call.caller),
            )
        };
        if !allowed {
            warn!(
                service = call.service,
                caller = %call.caller,
                "service call denied by caller policy"
            );
            return Err(KernelError::AccessDenied {
                service: call.service.to_owned(),
                caller: call.caller.clone(),
            });
        }
        Ok((
            lane,
            DispatchCall {
                work,
                caller: call.caller,
                instance,
                service: call.service,
                method: call.method,
                input: call.input,
                timeout: call.timeout,
            },
        ))
    }

    pub(crate) async fn call_service_with_timeout(
        &self,
        call: ServiceCall<'_>,
    ) -> Result<Payload, KernelError> {
        let caller = call.caller;
        let service = call.service;
        let method = call.method;
        let (lane, dispatch) = self.prepare_dispatch(call).await?;
        let result = lane.dispatch(dispatch).await;
        if let Err(ref err) = result {
            log_service_call_error(service, method, caller, err);
        }
        result
    }

    pub(crate) async fn call_service_native(
        &self,
        caller: &Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<ServiceOutput, KernelError> {
        let timeout = self.policy.timeout_for_input(service, method, &input);
        self.call_service_native_with_timeout(ServiceCall {
            caller,
            service,
            method,
            input,
            timeout,
        })
        .await
    }

    pub(crate) async fn call_service_native_with_timeout(
        &self,
        call: ServiceCall<'_>,
    ) -> Result<ServiceOutput, KernelError> {
        let caller = call.caller;
        let service = call.service;
        let method = call.method;
        let (lane, dispatch) = self.prepare_dispatch(call).await?;
        let result = lane.dispatch_native(dispatch).await;
        if let Err(ref err) = result {
            log_service_call_error(service, method, caller, err);
        }
        result
    }

    pub(crate) async fn emit(
        &self,
        topic: &str,
        mut payload: Payload,
    ) -> Result<Payload, KernelError> {
        #[cfg(not(target_arch = "wasm32"))]
        if crate::dispatch::is_staging() || crate::dispatch::RETIRING.try_with(|_| ()).is_ok() {
            return Ok(payload);
        }
        let (interceptors, fast_subscribers) = {
            let reg = self.read_reg();
            let interceptors: Vec<Arc<dyn PluginInstance>> = reg
                .interceptors
                .get(topic)
                .map(|list| list.iter().map(|e| Arc::clone(&e.instance)).collect())
                .unwrap_or_default();
            let subs = if interceptors.is_empty() {
                Some(reg.subscriptions.get(topic).cloned().unwrap_or_default())
            } else {
                None
            };
            (interceptors, subs)
        };

        for interceptor in interceptors {
            match interceptor.on_intercept(topic, payload).await? {
                InterceptOutcome::Pass(next) => payload = next,
                InterceptOutcome::Halt(final_payload) => return Ok(final_payload),
            }
        }

        let subscribers = match fast_subscribers {
            Some(subs) => subs,
            None => self
                .read_reg()
                .subscriptions
                .get(topic)
                .cloned()
                .unwrap_or_default(),
        };
        for entry in subscribers {
            #[cfg(not(target_arch = "wasm32"))]
            if entry
                .mailbox
                .enqueue(&self.pending, &entry.instance, topic, &payload)
            {
                continue;
            }
            if let Err(error) = entry.instance.on_event(topic, payload.clone()).await {
                warn!(topic, %error, "subscriber failed");
            }
        }
        Ok(payload)
    }
}

fn log_service_call_error(service: &str, method: &str, caller: &Caller, err: &KernelError) {
    match err {
        KernelError::CallTimeout { .. } | KernelError::Loader(_) => {
            error!(
                service = service,
                method = method,
                caller = %caller,
                error = %err,
                "kernel service dispatch failed"
            );
        }
        KernelError::PluginOverloaded { .. }
        | KernelError::Plugin { .. }
        | KernelError::Serialization(_) => {
            warn!(
                service = service,
                method = method,
                caller = %caller,
                error = %err,
                "kernel service dispatch returned error"
            );
        }
        _ => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSnapshot {
    pub id: PluginId,
    pub version: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    pub state: PluginState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelStatus {
    #[serde(default)]
    pub active_work_count: usize,
    #[serde(default)]
    pub is_idle: bool,
    pub plugins: Vec<PluginSnapshot>,
    pub active_services: Vec<String>,
    pub active_subscriptions: usize,
    pub active_interceptors: usize,
    pub active_scopes: usize,
    pub active_handles: usize,
}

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
    pub fn new() -> Self {
        Self::with_policy(DispatchPolicy::default())
    }

    pub fn with_policy(policy: DispatchPolicy) -> Self {
        Self {
            inner: Arc::new(KernelInner {
                #[cfg(not(target_arch = "wasm32"))]
                pending: Default::default(),
                publication: Default::default(),
                reg: OrderedRwLock::new(Registry::new(), LockRank::Registry),
                work: Default::default(),
                loader: None,
                policy,
            }),
        }
    }

    pub fn with_loader(loader: Arc<dyn PluginLoader>) -> Self {
        Self::with_loader_and_policy(loader, DispatchPolicy::default())
    }

    pub fn with_loader_and_policy(loader: Arc<dyn PluginLoader>, policy: DispatchPolicy) -> Self {
        Self {
            inner: Arc::new(KernelInner {
                #[cfg(not(target_arch = "wasm32"))]
                pending: Default::default(),
                publication: Default::default(),
                reg: OrderedRwLock::new(Registry::new(), LockRank::Registry),
                work: Default::default(),
                loader: Some(loader),
                policy,
            }),
        }
    }

    pub fn active_work_count(&self) -> usize {
        self.inner.work.count()
    }

    pub fn is_idle(&self) -> bool {
        self.active_work_count() == 0
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn try_hot_swap(&self) -> Option<tokio::sync::RwLockWriteGuard<'_, ()>> {
        self.inner.work.try_exclusive()
    }

    pub fn dispatch_policy(&self) -> &DispatchPolicy {
        &self.inner.policy
    }

    pub fn load_instance_bytes(
        &self,
        bytes: &[u8],
    ) -> Result<Arc<dyn PluginInstance>, KernelError> {
        let loader = self.inner.loader.as_ref().ok_or(KernelError::NoLoader)?;
        loader.load(bytes)
    }

    pub async fn load_bytes(&self, bytes: &[u8], config: Payload) -> Result<PluginId, KernelError> {
        let instance = self.load_instance_bytes(bytes)?;
        self.register_plugin(instance, config).await
    }

    pub async fn register_plugins(
        &self,
        plugins: Vec<Arc<dyn PluginInstance>>,
    ) -> Result<(), KernelError> {
        let entries: Vec<_> = plugins
            .into_iter()
            .map(|plugin| (plugin.describe(), plugin))
            .collect();
        {
            let mut reg = self.inner.write_reg();
            let mut ids = std::collections::HashSet::new();
            for (manifest, _) in &entries {
                if reg.plugins.contains_key(&manifest.id) || !ids.insert(&manifest.id) {
                    return Err(KernelError::AlreadyRegistered(manifest.id.clone()));
                }
            }
            for (manifest, instance) in entries {
                let missing = reg.missing_requires(&manifest);
                let lane = self.inner.make_lane(&manifest.id, &instance);
                reg.plugins.insert(
                    manifest.id.clone(),
                    PluginSlot {
                        manifest,
                        instance,
                        lane,
                        config: Payload::empty(),
                        state: PluginState::Pending { missing },
                        active_scope: None,
                    },
                );
            }
        }
        self.reconcile().await;
        Ok(())
    }

    pub async fn register_plugin(
        &self,
        instance: Arc<dyn PluginInstance>,
        config: Payload,
    ) -> Result<PluginId, KernelError> {
        let manifest = instance.describe();
        let id = manifest.id.clone();

        {
            let mut reg = self.inner.write_reg();
            if reg.plugins.contains_key(&id) {
                return Err(KernelError::AlreadyRegistered(id));
            }
            let missing = reg.missing_requires(&manifest);
            let lane = self.inner.make_lane(&id, &instance);
            reg.plugins.insert(
                id.clone(),
                PluginSlot {
                    manifest,
                    instance,
                    lane,
                    config,
                    state: PluginState::Pending { missing },
                    active_scope: None,
                },
            );
        }

        self.reconcile().await;
        Ok(id)
    }

    pub async fn unload(&self, plugin_id: &str) -> Result<(), KernelError> {
        let (instance, scope) = {
            let mut reg = self.inner.write_reg();
            let slot = reg
                .plugins
                .remove(plugin_id)
                .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(scope) = slot.active_scope {
                reg.close_mailbox(scope);
            }
            (slot.instance, slot.active_scope)
        };

        self.teardown_instance(plugin_id, &instance, scope).await;
        info!(plugin = plugin_id, "plugin unloaded");
        self.reconcile().await;
        Ok(())
    }

    pub async fn disable(&self, plugin_id: &str) -> Result<(), KernelError> {
        let (instance, scope) = {
            let mut reg = self.inner.write_reg();
            let slot = reg
                .plugins
                .get_mut(plugin_id)
                .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
            slot.state = PluginState::Disabled;
            let instance = Arc::clone(&slot.instance);
            let scope = slot.active_scope.take();
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(scope) = scope {
                reg.close_mailbox(scope);
            }
            (instance, scope)
        };

        self.teardown_instance(plugin_id, &instance, scope).await;
        info!(plugin = plugin_id, "plugin disabled");
        self.reconcile().await;
        Ok(())
    }

    pub async fn enable(&self, plugin_id: &str) -> Result<(), KernelError> {
        let needs_reconcile = {
            let mut reg = self.inner.write_reg();
            let missing = {
                let slot = reg
                    .plugins
                    .get(plugin_id)
                    .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
                if matches!(slot.state, PluginState::Active) {
                    return Ok(());
                }
                reg.missing_requires(&slot.manifest)
            };
            if let Some(slot) = reg.plugins.get_mut(plugin_id) {
                slot.state = PluginState::Pending { missing };
            }
            true
        };

        if needs_reconcile {
            info!(plugin = plugin_id, "plugin enabled");
            self.reconcile().await;
        }
        Ok(())
    }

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

        let (prev, old_scope) = self.snapshot_slot(plugin_id)?;
        let target_config = new_config.unwrap_or_else(|| prev.config.clone());

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scope) = old_scope {
            self.inner.write_reg().close_mailbox(scope);
        }
        self.teardown_instance(plugin_id, &prev.instance, old_scope)
            .await;

        let new_scope = self.install_slot(
            plugin_id,
            SlotSpec {
                manifest: new_manifest.clone(),
                instance: Arc::clone(&new_instance),
                config: target_config.clone(),
                should_activate: true,
            },
        )?;

        if let Some(scope_id) = new_scope {
            let ctx = self.make_context(scope_id, plugin_id, &new_instance);
            if let Err(mount_err) = new_instance.mount(ctx, target_config).await {
                warn!(plugin = plugin_id, error = %mount_err, "hot-swap mount failed; rolling back");
                self.inner.dispose_scope(scope_id);
                self.rollback_slot(plugin_id, prev).await?;
                self.reconcile().await;
                return Err(mount_err);
            }
        }

        info!(plugin = plugin_id, version = %new_manifest.version, "plugin hot-swapped");
        self.reconcile().await;
        Ok(())
    }

    pub async fn call_service(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        self.forward_service(&Caller::Host, service, method, input)
            .await
    }

    pub async fn forward_service(
        &self,
        caller: &Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        self.inner
            .call_service(caller, service, method, input)
            .await
    }

    pub async fn call_service_with_timeout(
        &self,
        service: &str,
        method: &str,
        input: Payload,
        timeout: Option<Duration>,
    ) -> Result<Payload, KernelError> {
        self.inner
            .call_service_with_timeout(ServiceCall {
                caller: &Caller::Host,
                service,
                method,
                input,
                timeout,
            })
            .await
    }

    pub async fn call_service_native(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<ServiceOutput, KernelError> {
        self.forward_service_native(&Caller::Host, service, method, input)
            .await
    }

    pub async fn forward_service_native(
        &self,
        caller: &Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<ServiceOutput, KernelError> {
        self.inner
            .call_service_native(caller, service, method, input)
            .await
    }

    pub async fn call_service_native_with_timeout(
        &self,
        service: &str,
        method: &str,
        input: Payload,
        timeout: Option<Duration>,
    ) -> Result<ServiceOutput, KernelError> {
        self.inner
            .call_service_native_with_timeout(ServiceCall {
                caller: &Caller::Host,
                service,
                method,
                input,
                timeout,
            })
            .await
    }

    pub async fn emit(&self, topic: &str, data: Payload) -> Result<Payload, KernelError> {
        self.inner.emit(topic, data).await
    }

    pub fn providers_for_services(&self, services: &[String]) -> Vec<PluginId> {
        let reg = self.inner.read_reg();
        let mut owners = Vec::new();
        for service in services {
            if let Some(entry) = reg.services.get(service)
                && !owners.iter().any(|id| id == &entry.owner)
            {
                owners.push(entry.owner.clone());
            }
        }
        owners
    }

    pub fn has_plugin(&self, plugin_id: &str) -> bool {
        self.inner.read_reg().plugins.contains_key(plugin_id)
    }

    pub fn plugin_icons(&self) -> HashMap<PluginId, &'static str> {
        let instances: Vec<_> = self
            .inner
            .read_reg()
            .plugins
            .iter()
            .map(|(id, slot)| (id.clone(), Arc::clone(&slot.instance)))
            .collect();
        instances
            .into_iter()
            .filter_map(|(id, instance)| instance.icon().map(|icon| (id, icon)))
            .collect()
    }

    pub fn status_stamp(&self) -> (u64, usize, usize, usize) {
        let reg = self.inner.read_reg();
        (
            reg.revision,
            self.active_work_count(),
            reg.scopes.active_scope_count(),
            reg.scopes.active_handle_count(),
        )
    }

    pub async fn drain_events(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.inner.pending.wait().await;
    }

    pub fn status(&self) -> KernelStatus {
        self.status_with_stamp().0
    }

    pub fn status_with_stamp(&self) -> (KernelStatus, (u64, usize, usize, usize)) {
        let reg = self.inner.read_reg();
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

        let active_work_count = self.active_work_count();
        let active_scopes = reg.scopes.active_scope_count();
        let active_handles = reg.scopes.active_handle_count();
        let stamp = (
            reg.revision,
            active_work_count,
            active_scopes,
            active_handles,
        );
        let status = KernelStatus {
            active_work_count,
            is_idle: active_work_count == 0,
            plugins,
            active_services,
            active_subscriptions: reg.subscriptions.values().map(Vec::len).sum(),
            active_interceptors: reg.interceptors.values().map(Vec::len).sum(),
            active_scopes,
            active_handles,
        };
        (status, stamp)
    }

    fn make_context(
        &self,
        scope: ScopeId,
        owner: &str,
        instance: &Arc<dyn PluginInstance>,
    ) -> Context {
        Context {
            #[cfg(not(target_arch = "wasm32"))]
            mailbox: self
                .inner
                .write_reg()
                .mailboxes
                .entry(scope)
                .or_insert_with(|| Arc::new(events::Mailbox::new(owner.to_owned())))
                .clone(),
            inner: Arc::clone(&self.inner),
            scope,
            caller: Arc::new(Caller::Plugin(owner.to_owned())),
            instance: Arc::downgrade(instance),
        }
    }

    fn snapshot_slot(
        &self,
        plugin_id: &str,
    ) -> Result<(PreviousPlugin, Option<ScopeId>), KernelError> {
        let reg = self.inner.read_reg();
        let slot = reg
            .plugins
            .get(plugin_id)
            .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
        let prev = PreviousPlugin {
            manifest: slot.manifest.clone(),
            instance: Arc::clone(&slot.instance),
            config: slot.config.clone(),
            was_active: slot.active_scope.is_some(),
        };
        Ok((prev, slot.active_scope))
    }

    fn install_slot(
        &self,
        plugin_id: &str,
        spec: SlotSpec,
    ) -> Result<Option<ScopeId>, KernelError> {
        let mut reg = self.inner.write_reg();
        let missing = reg.missing_requires(&spec.manifest);
        let root = reg.scopes.root();
        let maybe_scope = if spec.should_activate && missing.is_empty() {
            Some(reg.scopes.fork(root)?)
        } else {
            None
        };
        let lane = self.inner.make_lane(plugin_id, &spec.instance);
        let slot = reg
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_owned()))?;
        slot.manifest = spec.manifest;
        slot.instance = spec.instance;
        slot.lane = lane;
        slot.config = spec.config;
        slot.active_scope = maybe_scope;
        slot.state = if maybe_scope.is_some() {
            PluginState::Active
        } else {
            PluginState::Pending { missing }
        };
        Ok(maybe_scope)
    }

    async fn rollback_slot(
        &self,
        plugin_id: &str,
        prev: PreviousPlugin,
    ) -> Result<(), KernelError> {
        let rb_scope = self.install_slot(
            plugin_id,
            SlotSpec {
                manifest: prev.manifest,
                instance: Arc::clone(&prev.instance),
                config: prev.config.clone(),
                should_activate: prev.was_active,
            },
        )?;
        if let Some(scope_id) = rb_scope {
            let ctx = self.make_context(scope_id, plugin_id, &prev.instance);
            if let Err(rb_err) = prev.instance.mount(ctx, prev.config).await {
                self.inner.dispose_scope(scope_id);
                let mut reg = self.inner.write_reg();
                if let Some(slot) = reg.plugins.get_mut(plugin_id) {
                    slot.active_scope = None;
                    slot.state = PluginState::Failed(rb_err.to_string());
                }
            }
        }
        Ok(())
    }

    async fn teardown_instance(
        &self,
        plugin_id: &str,
        instance: &Arc<dyn PluginInstance>,
        scope: Option<ScopeId>,
    ) {
        if let Some(scope_id) = scope {
            if let Err(err) = instance.unmount().await {
                warn!(plugin = plugin_id, error = %err, "plugin unmount error");
            }
            self.inner.dispose_scope(scope_id);
            if let Ok(payload) = Payload::json(&serde_json::json!({ "plugin_id": plugin_id })) {
                let _ = self.inner.emit("kernel.plugin.deactivated", payload).await;
            }
        }
    }

    async fn reconcile(&self) {
        loop {
            if self.suspend_deprived_plugins().await {
                continue;
            }
            if !self.activate_ready_plugins().await {
                break;
            }
        }
    }

    async fn suspend_deprived_plugins(&self) -> bool {
        let to_suspend = {
            let mut reg = self.inner.write_reg();
            let deprived: Vec<(PluginId, Vec<String>)> = reg
                .plugins
                .iter()
                .filter(|(_, slot)| slot.active_scope.is_some())
                .filter_map(|(id, slot)| {
                    let missing = reg.missing_requires(&slot.manifest);
                    (!missing.is_empty()).then(|| (id.clone(), missing))
                })
                .collect();
            if deprived.is_empty() {
                return false;
            }
            let mut list = Vec::with_capacity(deprived.len());
            for (id, missing) in deprived {
                if let Some(slot) = reg.plugins.get_mut(&id)
                    && let Some(scope_id) = slot.active_scope.take()
                {
                    slot.state = PluginState::Pending {
                        missing: missing.clone(),
                    };
                    list.push((id, Arc::clone(&slot.instance), scope_id, missing));
                    #[cfg(not(target_arch = "wasm32"))]
                    reg.close_mailbox(scope_id);
                }
            }
            list
        };

        if to_suspend.is_empty() {
            return false;
        }
        for (id, instance, scope_id, missing) in to_suspend {
            debug!(plugin = %id, ?missing, "suspending plugin");
            self.teardown_instance(&id, &instance, Some(scope_id)).await;
        }
        true
    }

    async fn activate_ready_plugins(&self) -> bool {
        let to_activate = self.take_ready_plugins();
        if to_activate.is_empty() {
            return false;
        }
        for (id, instance, config, scope_id) in to_activate {
            let ctx = self.make_context(scope_id, &id, &instance);
            match instance.mount(ctx, config).await {
                Ok(()) => info!(plugin = %id, "plugin mounted"),
                Err(err) => {
                    warn!(plugin = %id, error = %err, "plugin mount failed");
                    self.inner.dispose_scope(scope_id);
                    let mut reg = self.inner.write_reg();
                    if let Some(slot) = reg.plugins.get_mut(&id) {
                        slot.active_scope = None;
                        slot.state = PluginState::Failed(err.to_string());
                    }
                }
            }
        }
        true
    }

    fn take_ready_plugins(&self) -> Vec<(PluginId, Arc<dyn PluginInstance>, Payload, ScopeId)> {
        let mut reg = self.inner.write_reg();
        let root = reg.scopes.root();
        let mut ids: Vec<PluginId> = reg
            .plugins
            .iter()
            .filter(|(_, slot)| matches!(slot.state, PluginState::Pending { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        ids.sort();

        let mut list = Vec::new();
        for id in ids {
            let missing = match reg.plugins.get(&id) {
                Some(slot) if matches!(slot.state, PluginState::Pending { .. }) => {
                    reg.missing_requires(&slot.manifest)
                }
                _ => continue,
            };
            if !missing.is_empty() {
                if let Some(slot) = reg.plugins.get_mut(&id) {
                    slot.state = PluginState::Pending { missing };
                }
                continue;
            }
            if let Ok(scope_id) = reg.scopes.fork(root)
                && let Some(slot) = reg.plugins.get_mut(&id)
            {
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
        list
    }
}

