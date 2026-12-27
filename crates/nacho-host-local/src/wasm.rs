use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use nacho_kernel::dispatch::{DEFAULT_STANDARD_TIMEOUT, in_plugin_scope};
use nacho_kernel::{
    BoxFuture, Caller, CallerPolicy, Context, InterceptOutcome, KernelError, Manifest, Payload,
    PluginInstance, PluginLoader,
};
use tokio::sync::Semaphore;
use tracing::{debug, error, info, warn};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Cache, CacheConfig, Config, Engine, Store, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

const EPOCH_TICK_INTERVAL: Duration = Duration::from_millis(10);
const MAX_ACTIVE_TICKS: u32 = 500;
const MAX_STORES: usize = 8;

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
    active_ticks: u32,
}

impl HostState {
    async fn host_call<F: Future>(&mut self, call: F) -> F::Output {
        let mut call = std::pin::pin!(call);
        std::future::poll_fn(|cx| {
            let result = call.as_mut().poll(cx);
            if result.is_pending() {
                self.active_ticks = 0;
            }
            result
        })
        .await
    }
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
        self.host_call(ctx.call_service(&service, &method, wit_to_payload(input)))
            .await
            .map(payload_to_wit)
            .map_err(kernel_err_to_wit)
    }

    async fn subscribe(&mut self, topic: String) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.subscribe(topic).map(|h| h.0).map_err(kernel_err_to_wit)
    }

    async fn intercept(&mut self, topic: String, priority: i32) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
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
        self.host_call(ctx.emit(&topic, wit_to_payload(data)))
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

struct Stores {
    idle: Vec<WasmRuntime>,
    context: Option<Context>,
}

struct StorePool {
    engine: Engine,
    pre: bindings::PluginPre<HostState>,
    available: Semaphore,
    stores: Mutex<Stores>,
}

impl StorePool {
    fn lock(&self) -> std::sync::MutexGuard<'_, Stores> {
        self.stores.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn runtime(
        &self,
        idle: Option<WasmRuntime>,
        ctx: Context,
    ) -> Result<WasmRuntime, KernelError> {
        let mut rt = match idle {
            Some(rt) => rt,
            None => create_runtime(&self.engine, &self.pre).await?,
        };
        rt.store.data_mut().ctx = Some(ctx);
        rt.store.data_mut().active_ticks = 0;
        rt.store.set_epoch_deadline(1);
        Ok(rt)
    }

    async fn permit(&self) -> Result<tokio::sync::SemaphorePermit<'_>, KernelError> {
        self.available.acquire().await.map_err(|_| inactive())
    }

    async fn call<T>(
        &self,
        invoke: impl AsyncFnOnce(&mut WasmRuntime) -> Result<T, KernelError>,
    ) -> Result<T, KernelError> {
        let ctx = self.lock().context.clone().ok_or_else(inactive)?;
        let _permit = self.permit().await?;
        let idle = {
            let mut stores = self.lock();
            if stores.context.as_ref().map(Context::scope) != Some(ctx.scope()) {
                return Err(inactive());
            }
            stores.idle.pop()
        };
        let mut rt = self.runtime(idle, ctx.clone()).await?;
        let output = in_plugin_scope(ctx.owner(), invoke(&mut rt)).await?;
        rt.store.data_mut().current_caller = None;
        let mut stores = self.lock();
        if stores.context.as_ref().map(Context::scope) == Some(ctx.scope()) {
            stores.idle.push(rt);
        }
        Ok(output)
    }

    async fn unmount(&self) -> Result<(), KernelError> {
        let (ctx, mut idle) = {
            let mut stores = self.lock();
            (stores.context.take(), std::mem::take(&mut stores.idle))
        };
        let Some(ctx) = ctx else { return Ok(()) };
        let last = idle.pop();
        drop(idle);
        let _permit = self.permit().await?;
        let mut rt = self.runtime(last, ctx.clone()).await?;
        let call = rt
            .instance
            .nacho_kernel_lifecycle()
            .call_unmount(&mut rt.store);
        in_plugin_scope(ctx.owner(), call)
            .await
            .map_err(trap_to_kernel_err)?
            .map_err(wit_to_kernel_err)
    }
}

fn inactive() -> KernelError {
    KernelError::plugin("no_context", "plugin context is not active")
}

pub struct WasmPluginInstance {
    manifest: Manifest,
    pool: StorePool,
    _epoch_ticker: Arc<EpochTicker>,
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

    fn max_concurrency(&self) -> Option<usize> {
        Some(MAX_STORES)
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.pool.lock().context = Some(ctx);
            let mounted = lifecycle_call(self.pool.call(async move |rt| {
                rt.instance
                    .nacho_kernel_lifecycle()
                    .call_mount(&mut rt.store, &payload_to_wit(config))
                    .await
                    .map_err(trap_to_kernel_err)?
                    .map_err(wit_to_kernel_err)
            }))
            .await;
            if mounted.is_err() {
                let mut stores = self.pool.lock();
                stores.context = None;
                stores.idle.clear();
            }
            mounted
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(1), self.pool.unmount())
                .await
                .map_err(|_| KernelError::plugin("lifecycle_timeout", "WASM unmount timed out"))?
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
            let result = self
                .pool
                .call(async move |rt| {
                    rt.store.data_mut().current_caller = Some(caller.clone());
                    rt.instance
                        .nacho_kernel_lifecycle()
                        .call_invoke_service(&mut rt.store, service, method, &payload_to_wit(input))
                        .await
                        .map_err(trap_to_kernel_err)?
                        .map(wit_to_payload)
                        .map_err(wit_to_kernel_err)
                })
                .await;
            if method == "render_ui"
                && let Some(stage) = nacho_kernel::dispatch::staging_context::<
                    crate::capabilities::kernel_control::PluginStage,
                >()
            {
                stage.check_render(&self.manifest.id, &result);
            }
            result
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(
            self.pool
                .call(async move |rt| rt.deliver_event(topic, data).await),
        )
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(event_call(
            DEFAULT_STANDARD_TIMEOUT,
            self.pool.call(async move |rt| {
                rt.instance
                    .nacho_kernel_lifecycle()
                    .call_on_intercept(&mut rt.store, topic, &payload_to_wit(data))
                    .await
                    .map_err(trap_to_kernel_err)?
                    .map(|outcome| match outcome {
                        wit::InterceptOutcome::Pass(p) => InterceptOutcome::Pass(wit_to_payload(p)),
                        wit::InterceptOutcome::Halt(p) => InterceptOutcome::Halt(wit_to_payload(p)),
                    })
                    .map_err(wit_to_kernel_err)
            }),
        ))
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WasmTargetMode {
    #[default]
    Auto,
    Native,
    Pulley,
}

impl WasmTargetMode {
    pub(crate) fn configure(self, config: &mut Config) -> wasmtime::Result<&'static str> {
        if self == Self::Pulley || (self == Self::Auto && !native_available()) {
            config.target("pulley64")?;
            Ok("pulley64")
        } else {
            Ok("native")
        }
    }
}

#[cfg(target_os = "android")]
fn native_available() -> bool {
    static NATIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *NATIVE.get_or_init(|| {
        Engine::new(&Config::new())
            .and_then(|engine| wasmtime::Module::new(&engine, "(module (func (export \"probe\")))"))
            .is_ok()
    })
}

#[cfg(not(target_os = "android"))]
fn native_available() -> bool {
    true
}

pub struct WasmtimeLoader {
    handle: tokio::runtime::Handle,
    cache_dir: Option<PathBuf>,
    mode: WasmTargetMode,
    state: std::sync::OnceLock<Result<WasmState, String>>,
}
struct WasmState {
    engine: Engine,
    linker: Arc<Linker<HostState>>,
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
        Self::with_target_mode(handle, cache_dir, WasmTargetMode::Auto)
    }

    pub fn is_pulley(&self) -> bool {
        self.runtime().is_ok_and(|state| state.engine.is_pulley())
    }

    pub fn with_target_mode(
        handle: tokio::runtime::Handle,
        cache_dir: Option<PathBuf>,
        mode: WasmTargetMode,
    ) -> Result<Self, KernelError> {
        Ok(Self {
            handle,
            cache_dir,
            mode,
            state: Default::default(),
        })
    }

    fn runtime(&self) -> Result<&WasmState, KernelError> {
        self.state
            .get_or_init(|| self.initialize().map_err(|err| err.to_string()))
            .as_ref()
            .map_err(|err| KernelError::Loader(err.clone()))
    }

    fn initialize(&self) -> Result<WasmState, KernelError> {
        let cache_dir = self.cache_dir.clone();
        let mut config = Config::new();
        let target = self
            .mode
            .configure(&mut config)
            .map_err(|e| KernelError::Loader(e.to_string()))?;
        config.wasm_component_model(true);
        config.epoch_interruption(true);
        configure_disk_cache(&mut config, cache_dir.map(|path| path.join(target)));

        let engine = Engine::new(&config).map_err(|e| KernelError::Loader(e.to_string()))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(|e| KernelError::Loader(e.to_string()))?;
        bindings::Plugin::add_to_linker::<_, wasmtime::component::HasSelf<_>>(&mut linker, |s| s)
            .map_err(|e| KernelError::Loader(e.to_string()))?;
        let epoch_ticker = Arc::new(EpochTicker::start(engine.clone())?);

        Ok(WasmState {
            engine,
            linker: Arc::new(linker),
            epoch_ticker,
        })
    }

    pub async fn load_async(&self, bytes: &[u8]) -> Result<Arc<WasmPluginInstance>, KernelError> {
        let state = self.runtime()?;
        let engine = state.engine.clone();
        let owned = bytes.to_vec();
        let component =
            tokio::task::spawn_blocking(move || Component::from_binary(&engine, &owned))
                .await
                .map_err(|e| KernelError::Loader(format!("wasm compile task failed: {e}")))?
                .map_err(|e| KernelError::Loader(format!("invalid wasm component: {e}")))?;
        tokio::time::timeout(
            Duration::from_secs(10),
            instantiate_component(
                &state.engine,
                &state.linker,
                component,
                Arc::clone(&state.epoch_ticker),
            ),
        )
        .await
        .map_err(|_| KernelError::Loader("component initialization timed out".to_owned()))?
    }
}

impl PluginLoader for WasmtimeLoader {
    fn load(&self, bytes: &[u8]) -> Result<Arc<dyn PluginInstance>, KernelError> {
        let state = self.runtime()?;
        let component = Component::from_binary(&state.engine, bytes)
            .map_err(|e| KernelError::Loader(format!("invalid wasm component: {e}")))?;
        let engine = state.engine.clone();
        let linker = Arc::clone(&state.linker);
        let handle = self.handle.clone();
        let epoch_ticker = Arc::clone(&state.epoch_ticker);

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
            active_ticks: 0,
        },
    );
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(|mut store| {
        let ticks = &mut store.data_mut().active_ticks;
        *ticks += 1;
        if *ticks >= MAX_ACTIVE_TICKS {
            return Ok(UpdateDeadline::Interrupt);
        }
        Ok(UpdateDeadline::Yield(1))
    });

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
        pool: StorePool {
            engine: engine.clone(),
            pre,
            available: Semaphore::new(MAX_STORES),
            stores: Mutex::new(Stores {
                idle: vec![rt],
                context: None,
            }),
        },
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

fn trap_to_kernel_err(e: wasmtime::Error) -> KernelError {
    if matches!(
        e.downcast_ref::<wasmtime::Trap>(),
        Some(wasmtime::Trap::Interrupt)
    ) {
        return KernelError::plugin("wasm_cpu_limit", "continuous guest CPU limit exceeded");
    }
    KernelError::Plugin {
        code: "wasm_trap".into(),
        message: e.to_string(),
    }
}

#[cfg(all(test, feature = "mobile"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pulley_component_runs_with_isolated_cache() -> wasmtime::Result<()> {
        let dir = std::env::temp_dir().join(format!("pulley-{}", std::process::id()));
        let loader = WasmtimeLoader::with_target_mode(
            tokio::runtime::Handle::current(),
            Some(dir.clone()),
            WasmTargetMode::Pulley,
        )
        .map_err(wasmtime::Error::new)?;
        assert!(loader.state.get().is_none());
        assert!(loader.is_pulley());
        let engine = &loader.runtime().map_err(wasmtime::Error::new)?.engine;
        let component = Component::new(
            engine,
            r#"
            (component
                (core module $m (func (export "answer") (result i32) i32.const 42))
                (core instance $i (instantiate $m))
                (func (export "answer") (result u32) (canon lift (core func $i "answer"))))
        "#,
        )?;
        let mut store = Store::new(engine, ());
        store.set_epoch_deadline(500);
        let instance = Linker::new(engine).instantiate(&mut store, &component)?;
        let answer = instance.get_typed_func::<(), (u32,)>(&mut store, "answer")?;
        assert_eq!(answer.call(&mut store, ())?, (42,));
        assert!(dir.join("pulley64").is_dir());
        assert!(!dir.join("native").exists());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
