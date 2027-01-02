use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use nacho_kernel::dispatch::{DEFAULT_STANDARD_TIMEOUT, DispatchScope, in_plugin_scope};
use nacho_kernel::{
    BoxFuture, Caller, CallerPolicy, Context, InterceptOutcome, KernelError, Manifest, Payload,
    PluginInstance, PluginLoader,
};
use tokio::sync::Semaphore;
use tracing::{debug, error, info, warn};
use wasmtime::component::{Linker, ResourceTable};
use wasmtime::{Cache, CacheConfig, Config, Engine, Store, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

const EPOCH_TICK_INTERVAL: Duration = Duration::from_millis(10);
const MAX_ACTIVE_TICKS: u32 = 500;
const MAX_STORES: usize = 8;

mod component;
mod core;

use nacho_contracts::plugin_abi::{
    GuestRequest, PluginDescribe, Reply, is_component_module, is_core_module,
};

type Request = GuestRequest<Caller>;
type Response = (Reply, Vec<u8>);

enum Prepared {
    Component(component::Pre),
    Core(wasmtime::InstancePre<HostState>),
}

enum Instance {
    Component(component::Instance),
    Core(core::Instance),
}

struct HostState {
    wasi: WasiCtx,
    table: ResourceTable,
    ctx: Option<Context>,
    current_caller: Option<Caller>,
    active_ticks: u32,
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl HostState {
    async fn host_call<F>(&mut self, call: F) -> Result<Payload, KernelError>
    where
        F: Future<Output = Result<Payload, KernelError>> + Send + 'static,
    {
        let scope = DispatchScope::capture();
        let mut task = AbortOnDrop(tokio::spawn(scope.run(call)));
        let joined = std::future::poll_fn(|cx| {
            let result = std::pin::Pin::new(&mut task.0).poll(cx);
            if result.is_pending() {
                self.active_ticks = 0;
            }
            result
        })
        .await;
        match joined {
            Ok(result) => result,
            Err(err) => Err(KernelError::plugin("host_call", err.to_string())),
        }
    }
}

impl HostState {
    fn log_message(&self, level: &str, message: &str) {
        let plugin = self
            .ctx
            .as_ref()
            .map(|c| c.owner().to_owned())
            .unwrap_or_else(|| "wasm".into());
        match level {
            "error" => error!(%plugin, "{message}"),
            "warn" => warn!(%plugin, "{message}"),
            "debug" => debug!(%plugin, "{message}"),
            _ => info!(%plugin, "{message}"),
        }
    }
}

struct WasmRuntime {
    store: Store<HostState>,
    instance: Instance,
}

fn invalid_reply() -> KernelError {
    KernelError::plugin("abi", "Unexpected plugin response")
}

impl WasmRuntime {
    async fn call(&mut self, op: Request, body: Vec<u8>) -> Result<Response, KernelError> {
        match &self.instance {
            Instance::Component(i) => component::call(i, &mut self.store, op, body).await,
            Instance::Core(i) => i.call(&mut self.store, op, body).await,
        }
    }

    async fn notify(&mut self, op: Request, body: Vec<u8>) -> Result<(), KernelError> {
        match self.call(op, body).await?.0 {
            Reply::Ok => Ok(()),
            _ => Err(invalid_reply()),
        }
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
    pre: Prepared,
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
        in_plugin_scope(ctx.owner(), rt.notify(Request::Unmount, Vec::new())).await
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
                rt.notify(
                    Request::Mount {
                        content_type: config.content_type,
                    },
                    config.body,
                )
                .await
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
                    let op = Request::Invoke {
                        service: service.into(),
                        method: method.into(),
                        caller: caller.clone(),
                        content_type: input.content_type,
                    };
                    match rt.call(op, input.body).await? {
                        (Reply::Payload { content_type }, body) => {
                            Ok(Payload { content_type, body })
                        }
                        _ => Err(invalid_reply()),
                    }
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
        Box::pin(self.pool.call(async move |rt| {
            rt.notify(
                Request::Event {
                    topic: topic.into(),
                    content_type: data.content_type,
                },
                data.body,
            )
            .await
        }))
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(event_call(
            DEFAULT_STANDARD_TIMEOUT,
            self.pool.call(async move |rt| {
                let op = Request::Intercept {
                    topic: topic.into(),
                    content_type: data.content_type,
                };
                match rt.call(op, data.body).await? {
                    (Reply::Payload { content_type }, body) => {
                        Ok(InterceptOutcome::Pass(Payload { content_type, body }))
                    }
                    (Reply::Halt { content_type }, body) => {
                        Ok(InterceptOutcome::Halt(Payload { content_type, body }))
                    }
                    _ => Err(invalid_reply()),
                }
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
    Pulley,
}

impl WasmTargetMode {
    pub(crate) fn configure(self, config: &mut Config) -> wasmtime::Result<&'static str> {
        if self == Self::Pulley || !native_available() {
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
        let linker = component::linker(&engine).map_err(|e| KernelError::Loader(e.to_string()))?;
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
        let linker = state.linker.clone();
        let owned = bytes.to_vec();
        let pre = tokio::task::spawn_blocking(move || prepare(&engine, &linker, &owned))
            .await
            .map_err(|e| KernelError::Loader(format!("wasm compile task failed: {e}")))??;
        initialize_plugin(state, pre).await
    }
}

impl PluginLoader for WasmtimeLoader {
    fn load(&self, bytes: &[u8]) -> Result<Arc<dyn PluginInstance>, KernelError> {
        let state = self.runtime()?;
        let pre = prepare(&state.engine, &state.linker, bytes)?;
        let loaded =
            tokio::task::block_in_place(|| self.handle.block_on(initialize_plugin(state, pre)))?;
        Ok(loaded)
    }
}

fn prepare(
    engine: &Engine,
    linker: &Linker<HostState>,
    bytes: &[u8],
) -> Result<Prepared, KernelError> {
    if is_core_module(bytes) {
        core::prepare(engine, bytes).map(Prepared::Core)
    } else if is_component_module(bytes) {
        component::prepare(engine, linker, bytes).map(Prepared::Component)
    } else {
        return Err(KernelError::Loader("Invalid WASM header".into()));
    }
    .map_err(|e| KernelError::Loader(format!("invalid wasm plugin: {e}")))
}

async fn initialize_plugin(
    state: &WasmState,
    pre: Prepared,
) -> Result<Arc<WasmPluginInstance>, KernelError> {
    tokio::time::timeout(Duration::from_secs(10), instantiate(state, pre))
        .await
        .map_err(|_| KernelError::Loader("plugin initialization timed out".into()))?
}

async fn create_runtime(engine: &Engine, pre: &Prepared) -> Result<WasmRuntime, KernelError> {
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

    let instance = match pre {
        Prepared::Component(p) => p
            .instantiate_async(&mut store)
            .await
            .map(Instance::Component),
        Prepared::Core(p) => core::Instance::new(p, &mut store).await.map(Instance::Core),
    }
    .map_err(|e| KernelError::Loader(format!("wasm instantiation failed: {e}")))?;
    Ok(WasmRuntime { store, instance })
}

async fn instantiate(
    state: &WasmState,
    pre: Prepared,
) -> Result<Arc<WasmPluginInstance>, KernelError> {
    let engine = &state.engine;
    let mut rt = create_runtime(engine, &pre).await?;
    let Reply::Describe(m) = rt.call(Request::Describe, Vec::new()).await?.0 else {
        return Err(invalid_reply());
    };
    let manifest = Manifest {
        id: m.id,
        version: m.version,
        provides: m.provides,
        requires: m.requires,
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
        _epoch_ticker: state.epoch_ticker.clone(),
    }))
}

fn plugin_error(error: KernelError) -> (String, String) {
    let code = match error {
        KernelError::Plugin { code, message } => return (code, message),
        KernelError::AccessDenied { .. } => "access_denied",
        KernelError::CallTimeout { .. } => "timeout",
        KernelError::PluginOverloaded { .. } => "overloaded",
        _ => "kernel",
    };
    (code.into(), error.to_string())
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

#[cfg(test)]
pub(crate) mod tests;
