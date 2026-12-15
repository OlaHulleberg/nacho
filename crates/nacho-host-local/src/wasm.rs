use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use nacho_kernel::dispatch::{
    DEFAULT_LONG_RUNNING_TIMEOUT, DEFAULT_STANDARD_TIMEOUT, in_plugin_scope,
};
use nacho_kernel::{
    BoxFuture, Caller, CallerPolicy, Context, InterceptOutcome, KernelError, Manifest, Payload,
    PluginInstance, PluginLoader,
};
use tokio::sync::Mutex;
use tracing::{debug, error, info, warn};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Cache, CacheConfig, Config, Engine, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

const EPOCH_TICK_INTERVAL: Duration = Duration::from_millis(10);
const MAX_REENTRANT_POOL: usize = 4;
const MAX_QUEUED_EVENTS: usize = 256;

mod bindings {
    wasmtime::component::bindgen!({
        path: "../nacho-wit/wit",
        world: "plugin",
        imports: { default: async },
        exports: { default: async },
    });
}

use bindings::nacho::kernel::host::Host;
use bindings::nacho::kernel::types as wit;

struct HostState {
    wasi: WasiCtx,
    table: ResourceTable,
    ctx: Option<Context>,
    current_caller: Option<Caller>,
    has_stateful_handlers: bool,
    observes_ui: bool,
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl bindings::nacho::kernel::types::Host for HostState {}

impl Host for HostState {
    async fn provide_service(&mut self, service: String) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.provide_service(service)
            .map(|h| h.0)
            .map_err(kernel_err_to_wit)
    }

    async fn provide_service_scoped(
        &mut self,
        service: String,
        policy: wit::CallerPolicy,
    ) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.provide_service_with_policy(service, wit_to_caller_policy(policy))
            .map(|h| h.0)
            .map_err(kernel_err_to_wit)
    }

    async fn current_caller(&mut self) -> Option<wit::Caller> {
        self.current_caller.clone().map(caller_to_wit)
    }

    async fn call_service(
        &mut self,
        service: String,
        method: String,
        input: wit::Payload,
    ) -> Result<wit::Payload, wit::PluginError> {
        let ctx = self.ctx.clone().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.call_service(&service, &method, wit_to_payload(input))
            .await
            .map(payload_to_wit)
            .map_err(kernel_err_to_wit)
    }

    async fn subscribe(&mut self, topic: String) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        if topic == nacho_contracts::topics::UI_UPDATED {
            self.observes_ui = true;
        } else {
            self.has_stateful_handlers = true;
        }
        ctx.subscribe(topic).map(|h| h.0).map_err(kernel_err_to_wit)
    }

    async fn intercept(&mut self, topic: String, priority: i32) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        self.has_stateful_handlers = true;
        ctx.intercept(topic, priority)
            .map(|h| h.0)
            .map_err(kernel_err_to_wit)
    }

    async fn emit(
        &mut self,
        topic: String,
        data: wit::Payload,
    ) -> Result<wit::Payload, wit::PluginError> {
        let ctx = self.ctx.clone().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.emit(&topic, wit_to_payload(data))
            .await
            .map(payload_to_wit)
            .map_err(kernel_err_to_wit)
    }

    async fn dispose(&mut self, h: u64) {
        if let Some(ctx) = self.ctx.as_ref() {
            ctx.dispose(nacho_kernel::Handle(h));
        }
    }

    async fn log(&mut self, level: String, message: String) {
        let plugin = self
            .ctx
            .as_ref()
            .map(|c| c.owner().to_owned())
            .unwrap_or_else(|| "wasm".into());
        match level.as_str() {
            "error" => error!(%plugin, "{message}"),
            "warn" => warn!(%plugin, "{message}"),
            "debug" => debug!(%plugin, "{message}"),
            _ => info!(%plugin, "{message}"),
        }
    }
}

struct WasmRuntime {
    store: Store<HostState>,
    instance: bindings::Plugin,
}

impl WasmRuntime {
    async fn deliver_event(&mut self, topic: &str, data: Payload) -> Result<(), KernelError> {
        self.store.data_mut().current_caller = None;
        let res = self
            .instance
            .nacho_kernel_lifecycle()
            .call_on_event(&mut self.store, topic, &payload_to_wit(data))
            .await
            .map_err(trap_to_kernel_err)?;
        res.map_err(wit_to_kernel_err)
    }
}

tokio::task_local! {
    static HELD_BY_TASK: Vec<usize>;
}

struct EpochTicker {
    state: Arc<(std::sync::Mutex<bool>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EpochTicker {
    fn start(engine: Engine) -> Result<Self, KernelError> {
        let state = Arc::new((std::sync::Mutex::new(false), Condvar::new()));
        let thread_state = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("nacho-wasm-epoch".to_owned())
            .spawn(move || run_epoch_ticker(engine, thread_state))
            .map_err(|e| KernelError::Loader(format!("failed to start wasm epoch ticker: {e}")))?;
        Ok(Self {
            state,
            thread: Some(thread),
        })
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        cvar.notify_all();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_epoch_ticker(engine: Engine, state: Arc<(std::sync::Mutex<bool>, Condvar)>) {
    let (lock, cvar) = &*state;
    let mut stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while !*stopped {
        let (guard, _) = cvar
            .wait_timeout(stopped, EPOCH_TICK_INTERVAL)
            .unwrap_or_else(PoisonError::into_inner);
        stopped = guard;
        if *stopped {
            break;
        }
        engine.increment_epoch();
    }
}

struct GuestCallGuard<'a> {
    poisoned: &'a AtomicBool,
    completed: bool,
}

impl<'a> GuestCallGuard<'a> {
    fn enter(poisoned: &'a AtomicBool) -> Result<Self, KernelError> {
        if poisoned.load(Ordering::Acquire) {
            return Err(KernelError::plugin(
                "wasm_interrupted",
                "wasm plugin instance was interrupted by timeout or cancellation",
            ));
        }
        Ok(Self {
            poisoned,
            completed: false,
        })
    }

    fn complete(mut self) {
        self.completed = true;
    }
}

impl Drop for GuestCallGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.poisoned.store(true, Ordering::Release);
        }
    }
}

pub struct WasmPluginInstance {
    manifest: Manifest,
    engine: Engine,
    pre: bindings::PluginPre<HostState>,
    runtime: Mutex<WasmRuntime>,
    mounted_ctx: std::sync::Mutex<Option<Context>>,
    parallel_actions: AtomicBool,
    action_locks: std::sync::Mutex<HashMap<String, Weak<Mutex<()>>>>,
    available: tokio::sync::Semaphore,
    reentrant_pool: std::sync::Mutex<Vec<WasmRuntime>>,
    reentrant_events: std::sync::Mutex<VecDeque<(String, Payload)>>,
    poisoned: AtomicBool,
    _epoch_ticker: Arc<EpochTicker>,
}

enum ConcurrentAction {
    PooledOnly,
    Serialized(String),
    Unserialized,
}

fn check_action_key(service: &str, method: &str, input: &Payload) -> String {
    #[derive(serde::Deserialize)]
    struct ItemId {
        id: Option<String>,
    }
    if method == "check"
        && let Some(id) = input
            .parse_json::<ItemId>()
            .ok()
            .and_then(|req| req.id)
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
    {
        return format!("{service}:{method}:{id}");
    }
    format!("{service}:{method}")
}

impl WasmPluginInstance {
    fn key(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    fn held_by_current_task(&self) -> bool {
        HELD_BY_TASK
            .try_with(|held| held.contains(&self.key()))
            .unwrap_or(false)
    }

    fn is_reentrant_call(&self) -> bool {
        self.held_by_current_task()
            || nacho_kernel::dispatch::is_plugin_in_call_stack(&self.manifest.id)
    }

    fn is_reentrant_service_call(&self) -> bool {
        self.held_by_current_task()
            || nacho_kernel::dispatch::plugin_call_depth(&self.manifest.id) >= 2
    }

    fn concurrent_action(
        &self,
        service: &str,
        method: &str,
        input: &Payload,
    ) -> Option<ConcurrentAction> {
        let methods = crate::server::concurrent_wasm_methods(&self.manifest, service);
        if methods.is_empty() {
            return None;
        }
        let update_provider = service.starts_with(nacho_contracts::services::UPDATE_PROVIDER_PREFIX);
        let runtime = service == nacho_contracts::services::RUNTIMES
            || service.starts_with(nacho_contracts::services::RUNTIME_PREFIX);
        if runtime && methods.contains(&method) {
            return Some(if matches!(method, "run_turn" | "resume" | "pool_operation") {
                ConcurrentAction::PooledOnly
            } else {
                ConcurrentAction::Unserialized
            });
        }
        if !update_provider && !self.parallel_actions.load(Ordering::Acquire) {
            return None;
        }
        if !matches!(method, "ui_action" | "dispatch_action") {
            return methods.contains(&method).then(|| {
                let key = if update_provider {
                    check_action_key(service, method, input)
                } else {
                    format!("{service}:{method}")
                };
                ConcurrentAction::Serialized(key)
            });
        }
        #[derive(serde::Deserialize)]
        struct Action {
            action_id: String,
        }
        let id = input.parse_json::<Action>().ok()?.action_id;
        (methods.contains(&method) || methods.contains(&id.as_str()))
            .then_some(ConcurrentAction::Serialized(id))
    }

    fn action_lock(&self, id: String) -> Arc<Mutex<()>> {
        let mut locks = self
            .action_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| lock.strong_count() > 0);
        let slot = locks.entry(id).or_default();
        if let Some(lock) = slot.upgrade() {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        *slot = Arc::downgrade(&lock);
        lock
    }

    fn hold<F: Future>(&self, call: F) -> impl Future<Output = F::Output> {
        let mut held = HELD_BY_TASK.try_with(Clone::clone).unwrap_or_default();
        held.push(self.key());
        in_plugin_scope(&self.manifest.id, HELD_BY_TASK.scope(held, call))
    }

    fn reentrant_events(&self) -> MutexGuard<'_, VecDeque<(String, Payload)>> {
        self.reentrant_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_mounted_ctx(&self, ctx: Option<Context>) {
        *self
            .mounted_ctx
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = ctx;
    }

    fn clone_mounted_ctx(&self) -> Option<Context> {
        self.mounted_ctx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn clear_reentrant_pool(&self) {
        self.reentrant_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    async fn acquire_reentrant_runtime(&self) -> Result<WasmRuntime, KernelError> {
        let pooled = self
            .reentrant_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        if let Some(rt) = pooled {
            return Ok(rt);
        }
        create_runtime(&self.engine, &self.pre).await
    }

    fn release_reentrant_runtime(&self, rt: WasmRuntime) {
        let mut pool = self
            .reentrant_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pool.len() < MAX_REENTRANT_POOL {
            pool.push(rt);
        }
    }

    async fn invoke_reentrant(
        &self,
        caller: &Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let _permit = self
            .available
            .try_acquire()
            .map_err(|_| KernelError::PluginOverloaded {
                plugin: self.manifest.id.clone(),
                service: service.to_owned(),
                method: method.to_owned(),
            })?;
        let mut rt = self.acquire_reentrant_runtime().await?;
        rt.store.data_mut().ctx = self.clone_mounted_ctx();
        rt.store.data_mut().current_caller = Some(caller.clone());
        let res = self
            .hold(async {
                let WasmRuntime { store, instance } = &mut rt;
                instance
                    .nacho_kernel_lifecycle()
                    .call_invoke_service(&mut *store, service, method, &payload_to_wit(input))
                    .await
            })
            .await;
        rt.store.data_mut().current_caller = None;
        rt.store.data_mut().ctx = None;
        let output = res
            .map_err(trap_to_kernel_err)?
            .map(wit_to_payload)
            .map_err(wit_to_kernel_err);
        self.release_reentrant_runtime(rt);
        output
    }

    async fn recover_if_poisoned(&self, rt: &mut WasmRuntime) -> Result<(), KernelError> {
        if !self.poisoned.load(Ordering::Acquire) {
            return Ok(());
        }
        let saved_ctx = rt.store.data().ctx.clone();
        let mut fresh = create_runtime(&self.engine, &self.pre).await?;
        fresh.store.data_mut().ctx = saved_ctx;
        fresh.store.data_mut().observes_ui = rt.store.data().observes_ui;
        fresh.store.data_mut().has_stateful_handlers = rt.store.data().has_stateful_handlers;
        *rt = fresh;
        self.reentrant_events().clear();
        self.clear_reentrant_pool();
        self.poisoned.store(false, Ordering::Release);
        warn!(
            plugin = %self.manifest.id,
            "recovered interrupted wasm plugin instance"
        );
        Ok(())
    }

    async fn event_runtime(&self) -> Result<tokio::sync::MutexGuard<'_, WasmRuntime>, KernelError> {
        tokio::time::timeout(DEFAULT_STANDARD_TIMEOUT, self.runtime.lock())
            .await
            .map_err(|_| {
                KernelError::plugin("event_timeout", "WASM event waited too long for runtime")
            })
    }

    fn enqueue_event(&self, topic: &str, data: Payload) {
        let mut queue = self.reentrant_events();
        if queue
            .back()
            .is_some_and(|(last_topic, last_data)| last_topic == topic && last_data == &data)
        {
            return;
        }
        if queue.len() >= MAX_QUEUED_EVENTS {
            queue.pop_front();
        }
        queue.push_back((topic.to_owned(), data));
    }

    async fn flush_queued_events(&self) {
        loop {
            if self.reentrant_events().is_empty() {
                return;
            }
            let Ok(mut rt) = self.runtime.try_lock() else {
                return;
            };
            if self.recover_if_poisoned(&mut rt).await.is_err() {
                return;
            }
            let Ok(guard) = GuestCallGuard::enter(&self.poisoned) else {
                return;
            };
            self.deliver_reentrant_events(&mut rt).await;
            guard.complete();
        }
    }

    async fn deliver_reentrant_events(&self, rt: &mut WasmRuntime) {
        if tokio::time::timeout(DEFAULT_LONG_RUNNING_TIMEOUT, self.drain_events(rt))
            .await
            .is_err()
        {
            self.poisoned.store(true, Ordering::Release);
            warn!(plugin = %self.manifest.id, "WASM event delivery timed out");
        }
    }

    async fn drain_events(&self, rt: &mut WasmRuntime) {
        loop {
            let Some((topic, data)) = self.reentrant_events().pop_front() else {
                return;
            };
            if let Err(err) = self.hold(rt.deliver_event(&topic, data)).await {
                let plugin = &self.manifest.id;
                warn!(%plugin, %topic, error = %err, "event subscriber returned error");
                if matches!(&err, KernelError::Plugin { code, .. } if code == "wasm_trap") {
                    self.poisoned.store(true, Ordering::Release);
                    return;
                }
            }
        }
    }
}

async fn event_call<T>(
    budget: Duration,
    call: impl Future<Output = Result<T, KernelError>>,
) -> Result<T, KernelError> {
    tokio::time::timeout(budget, call)
        .await
        .map_err(|_| KernelError::plugin("event_timeout", "WASM event handler timed out"))?
}

async fn lifecycle_call(
    call: impl Future<Output = Result<(), KernelError>>,
) -> Result<(), KernelError> {
    tokio::time::timeout(Duration::from_secs(10), call)
        .await
        .map_err(|_| KernelError::plugin("lifecycle_timeout", "WASM lifecycle call timed out"))?
}

impl PluginInstance for WasmPluginInstance {
    fn describe(&self) -> Manifest {
        self.manifest.clone()
    }

    fn isolates_interactive_calls(&self) -> bool {
        true
    }

    fn max_concurrency(&self) -> Option<usize> {
        let concurrent = self.manifest.provides.iter().any(|service| {
            !crate::server::concurrent_wasm_methods(&self.manifest, service).is_empty()
        });
        Some(if concurrent { 1 + MAX_REENTRANT_POOL } else { 1 })
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(lifecycle_call(async move {
            let mut rt = self.runtime.lock().await;
            self.recover_if_poisoned(&mut rt).await?;
            let guard = GuestCallGuard::enter(&self.poisoned)?;
            self.set_mounted_ctx(Some(ctx.clone()));
            rt.store.data_mut().ctx = Some(ctx);
            rt.store.data_mut().current_caller = None;
            let res = self
                .hold(async {
                    let WasmRuntime { store, instance } = &mut *rt;
                    instance
                        .nacho_kernel_lifecycle()
                        .call_mount(&mut *store, &payload_to_wit(config))
                        .await
                })
                .await;
            let res = res.map_err(trap_to_kernel_err)?;
            if res.is_err() {
                self.reentrant_events().clear();
            }
            self.deliver_reentrant_events(&mut rt).await;
            guard.complete();
            if let Err(err) = res {
                rt.store.data_mut().ctx = None;
                self.set_mounted_ctx(None);
                return Err(wit_to_kernel_err(err));
            }
            let state = rt.store.data();
            let ui = self
                .manifest
                .requires
                .iter()
                .any(|key| key == nacho_contracts::services::UI);
            let parallel = !state.has_stateful_handlers && (!state.observes_ui || ui);
            self.parallel_actions.store(parallel, Ordering::Release);
            drop(rt);
            self.flush_queued_events().await;
            Ok(())
        }))
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(lifecycle_call(async move {
            let mut rt = self.runtime.lock().await;
            rt.store.data_mut().current_caller = None;
            self.parallel_actions.store(false, Ordering::Release);
            self.set_mounted_ctx(None);
            self.clear_reentrant_pool();
            if self.poisoned.load(Ordering::Acquire) {
                rt.store.data_mut().ctx = None;
                return Ok(());
            }
            let guard = GuestCallGuard::enter(&self.poisoned)?;
            let res = self
                .hold(async {
                    let WasmRuntime { store, instance } = &mut *rt;
                    instance
                        .nacho_kernel_lifecycle()
                        .call_unmount(&mut *store)
                        .await
                })
                .await;
            let res = res.map_err(trap_to_kernel_err)?;
            self.reentrant_events().clear();
            guard.complete();
            rt.store.data_mut().ctx = None;
            res.map_err(wit_to_kernel_err)
        }))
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
            if nacho_kernel::dispatch::interactive() || self.is_reentrant_service_call() {
                let result = self.invoke_reentrant(caller, service, method, input).await;
                if method == "render_ui"
                    && let Some(stage) = nacho_kernel::dispatch::staging_context::<
                        crate::capabilities::kernel_control::PluginStage,
                    >()
                {
                    stage.check_render(&self.manifest.id, &result);
                }
                return result;
            }
            let concurrent = self.concurrent_action(service, method, &input);
            let _action = match &concurrent {
                Some(ConcurrentAction::Serialized(id)) => {
                    Some(self.action_lock(id.clone()).lock_owned().await)
                }
                Some(ConcurrentAction::PooledOnly) => {
                    return self.invoke_reentrant(caller, service, method, input).await;
                }
                Some(ConcurrentAction::Unserialized) | None => None,
            };
            let mut rt = match self.runtime.try_lock() {
                Ok(rt)
                    if concurrent.is_some()
                        && method == "ui_action"
                        && rt.store.data().observes_ui =>
                {
                    drop(rt);
                    let result = self.invoke_reentrant(caller, service, method, input).await;
                    self.flush_queued_events().await;
                    return result;
                }
                Ok(rt) => rt,
                Err(_) if concurrent.is_some() => {
                    return self.invoke_reentrant(caller, service, method, input).await;
                }
                Err(_) => self.runtime.lock().await,
            };
            self.recover_if_poisoned(&mut rt).await?;
            let guard = GuestCallGuard::enter(&self.poisoned)?;
            rt.store.data_mut().current_caller = Some(caller.clone());
            let res = self
                .hold(async {
                    let WasmRuntime { store, instance } = &mut *rt;
                    instance
                        .nacho_kernel_lifecycle()
                        .call_invoke_service(&mut *store, service, method, &payload_to_wit(input))
                        .await
                })
                .await;
            rt.store.data_mut().current_caller = None;
            let res = res.map_err(trap_to_kernel_err)?;
            self.deliver_reentrant_events(&mut rt).await;
            guard.complete();
            drop(rt);
            self.flush_queued_events().await;
            res.map(wit_to_payload).map_err(wit_to_kernel_err)
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(event_call(DEFAULT_LONG_RUNNING_TIMEOUT, async move {
            if self.is_reentrant_call() {
                self.enqueue_event(topic, data);
                return Ok(());
            }
            let Ok(mut rt) = self.runtime.try_lock() else {
                self.enqueue_event(topic, data);
                self.flush_queued_events().await;
                return Ok(());
            };
            self.recover_if_poisoned(&mut rt).await?;
            let guard = GuestCallGuard::enter(&self.poisoned)?;
            let res = self.hold(rt.deliver_event(topic, data)).await;
            if matches!(&res, Err(KernelError::Plugin { code, .. }) if code == "wasm_trap") {
                return res;
            }
            self.deliver_reentrant_events(&mut rt).await;
            guard.complete();
            drop(rt);
            self.flush_queued_events().await;
            res
        }))
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(event_call(DEFAULT_STANDARD_TIMEOUT, async move {
            let mut rt = self.event_runtime().await?;
            self.recover_if_poisoned(&mut rt).await?;
            let guard = GuestCallGuard::enter(&self.poisoned)?;
            rt.store.data_mut().current_caller = None;
            let res = self
                .hold(async {
                    let WasmRuntime { store, instance } = &mut *rt;
                    instance
                        .nacho_kernel_lifecycle()
                        .call_on_intercept(&mut *store, topic, &payload_to_wit(data))
                        .await
                })
                .await;
            let res = res.map_err(trap_to_kernel_err)?;
            self.deliver_reentrant_events(&mut rt).await;
            guard.complete();
            drop(rt);
            self.flush_queued_events().await;
            res.map(|outcome| match outcome {
                wit::InterceptOutcome::Pass(p) => InterceptOutcome::Pass(wit_to_payload(p)),
                wit::InterceptOutcome::Halt(p) => InterceptOutcome::Halt(wit_to_payload(p)),
            })
            .map_err(wit_to_kernel_err)
        }))
    }
}

pub fn default_wasm_cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("nacho").join("wasmtime");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".cache")
            .join("nacho")
            .join("wasmtime");
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .filter(|v| !v.is_empty())
    {
        return PathBuf::from(dir).join("nacho").join("wasmtime-cache");
    }
    std::env::temp_dir().join("nacho-wasmtime-cache")
}

fn configure_disk_cache(config: &mut Config, cache_dir: Option<PathBuf>) {
    let Some(dir) = cache_dir else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
        warn!(path = %dir.display(), error = %error, "failed to create wasmtime cache dir");
        return;
    }
    let mut cache_config = CacheConfig::new();
    cache_config.with_directory(&dir);
    match Cache::new(cache_config) {
        Ok(cache) => {
            config.cache(Some(cache));
        }
        Err(error) => {
            warn!(path = %dir.display(), error = %error, "failed to initialize wasmtime cache");
        }
    }
}

pub struct WasmtimeLoader {
    engine: Engine,
    linker: Arc<Linker<HostState>>,
    handle: tokio::runtime::Handle,
    epoch_ticker: Arc<EpochTicker>,
}

impl WasmtimeLoader {
    pub fn new(handle: tokio::runtime::Handle) -> Result<Self, KernelError> {
        Self::with_cache_dir(handle, Some(default_wasm_cache_dir()))
    }

    pub fn with_cache_dir(
        handle: tokio::runtime::Handle,
        cache_dir: Option<PathBuf>,
    ) -> Result<Self, KernelError> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.epoch_interruption(true);
        configure_disk_cache(&mut config, cache_dir);

        let engine = Engine::new(&config).map_err(|e| KernelError::Loader(e.to_string()))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(|e| KernelError::Loader(e.to_string()))?;
        bindings::Plugin::add_to_linker::<_, wasmtime::component::HasSelf<_>>(&mut linker, |s| s)
            .map_err(|e| KernelError::Loader(e.to_string()))?;
        let epoch_ticker = Arc::new(EpochTicker::start(engine.clone())?);

        Ok(Self {
            engine,
            linker: Arc::new(linker),
            handle,
            epoch_ticker,
        })
    }

    pub async fn load_async(&self, bytes: &[u8]) -> Result<Arc<WasmPluginInstance>, KernelError> {
        let engine = self.engine.clone();
        let owned = bytes.to_vec();
        let component =
            tokio::task::spawn_blocking(move || Component::from_binary(&engine, &owned))
                .await
                .map_err(|e| KernelError::Loader(format!("wasm compile task failed: {e}")))?
                .map_err(|e| KernelError::Loader(format!("invalid wasm component: {e}")))?;
        tokio::time::timeout(
            Duration::from_secs(10),
            instantiate_component(
                &self.engine,
                &self.linker,
                component,
                Arc::clone(&self.epoch_ticker),
            ),
        )
        .await
        .map_err(|_| KernelError::Loader("component initialization timed out".to_owned()))?
    }
}

impl PluginLoader for WasmtimeLoader {
    fn load(&self, bytes: &[u8]) -> Result<Arc<dyn PluginInstance>, KernelError> {
        let component = Component::from_binary(&self.engine, bytes)
            .map_err(|e| KernelError::Loader(format!("invalid wasm component: {e}")))?;
        let engine = self.engine.clone();
        let linker = Arc::clone(&self.linker);
        let handle = self.handle.clone();
        let epoch_ticker = Arc::clone(&self.epoch_ticker);

        let instance = tokio::task::block_in_place(|| {
            handle.block_on(async move {
                let loaded = tokio::time::timeout(
                    Duration::from_secs(10),
                    instantiate_component(&engine, &linker, component, epoch_ticker),
                )
                .await
                .map_err(|_| {
                    KernelError::Loader("component initialization timed out".to_owned())
                })??;
                Ok::<Arc<dyn PluginInstance>, KernelError>(loaded)
            })
        })?;

        Ok(instance)
    }
}

async fn create_runtime(
    engine: &Engine,
    pre: &bindings::PluginPre<HostState>,
) -> Result<WasmRuntime, KernelError> {
    let wasi = WasiCtxBuilder::new().inherit_stdio().build();
    let mut store = Store::new(
        engine,
        HostState {
            wasi,
            table: ResourceTable::new(),
            ctx: None,
            current_caller: None,
            has_stateful_handlers: false,
            observes_ui: false,
        },
    );
    store.set_epoch_deadline(1);
    store.epoch_deadline_async_yield_and_update(1);

    let instance = pre
        .instantiate_async(&mut store)
        .await
        .map_err(|e| KernelError::Loader(format!("wasm instantiation failed: {e}")))?;
    Ok(WasmRuntime { store, instance })
}

async fn instantiate_component(
    engine: &Engine,
    linker: &Arc<Linker<HostState>>,
    component: Component,
    epoch_ticker: Arc<EpochTicker>,
) -> Result<Arc<WasmPluginInstance>, KernelError> {
    let instance_pre = linker
        .instantiate_pre(&component)
        .map_err(|e| KernelError::Loader(format!("wasm pre-instantiation failed: {e}")))?;
    let pre = bindings::PluginPre::new(instance_pre)
        .map_err(|e| KernelError::Loader(format!("wasm bindings pre-instantiation failed: {e}")))?;
    let mut rt = create_runtime(engine, &pre).await?;

    let wit_manifest = rt
        .instance
        .nacho_kernel_lifecycle()
        .call_describe(&mut rt.store)
        .await
        .map_err(trap_to_kernel_err)?;

    let manifest = Manifest {
        id: wit_manifest.id,
        version: wit_manifest.version,
        provides: wit_manifest.provides,
        requires: wit_manifest.requires,
    };

    Ok(Arc::new(WasmPluginInstance {
        manifest,
        engine: engine.clone(),
        pre,
        runtime: Mutex::new(rt),
        mounted_ctx: std::sync::Mutex::new(None),
        parallel_actions: AtomicBool::new(false),
        action_locks: std::sync::Mutex::default(),
        available: tokio::sync::Semaphore::new(MAX_REENTRANT_POOL),
        reentrant_pool: std::sync::Mutex::new(Vec::new()),
        reentrant_events: std::sync::Mutex::default(),
        poisoned: AtomicBool::new(false),
        _epoch_ticker: epoch_ticker,
    }))
}

fn payload_to_wit(p: Payload) -> wit::Payload {
    wit::Payload {
        content_type: p.content_type,
        body: p.body,
    }
}

fn wit_to_payload(p: wit::Payload) -> Payload {
    Payload {
        content_type: p.content_type,
        body: p.body,
    }
}

fn caller_to_wit(caller: Caller) -> wit::Caller {
    match caller {
        Caller::Host => wit::Caller::Host,
        Caller::Plugin(id) => wit::Caller::Plugin(id),
    }
}

fn wit_to_caller_policy(policy: wit::CallerPolicy) -> CallerPolicy {
    match policy {
        wit::CallerPolicy::AllowAll => CallerPolicy::AllowAll,
        wit::CallerPolicy::AllowList(allowed) => {
            CallerPolicy::allow_list(allowed.allow_host, allowed.plugins)
        }
    }
}

fn kernel_err_to_wit(e: KernelError) -> wit::PluginError {
    match e {
        KernelError::Plugin { code, message } => wit::PluginError { code, message },
        KernelError::AccessDenied { .. } => wit::PluginError {
            code: "access_denied".into(),
            message: e.to_string(),
        },
        KernelError::CallTimeout { .. } => wit::PluginError {
            code: "timeout".into(),
            message: e.to_string(),
        },
        KernelError::PluginOverloaded { .. } => wit::PluginError {
            code: "overloaded".into(),
            message: e.to_string(),
        },
        other => wit::PluginError {
            code: "kernel".into(),
            message: other.to_string(),
        },
    }
}

fn wit_to_kernel_err(e: wit::PluginError) -> KernelError {
    KernelError::Plugin {
        code: e.code,
        message: e.message,
    }
}

fn trap_to_kernel_err(e: impl std::fmt::Display) -> KernelError {
    KernelError::Plugin {
        code: "wasm_trap".into(),
        message: e.to_string(),
    }
}
