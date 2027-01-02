use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use nacho_contracts::protocol::{RpcError, RpcRequest, RpcResponse};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiClientContext};
use nacho_contracts::{services, topics};
use nacho_kernel::{CallClass, DispatchPolicy, Kernel, KernelError, KernelStatus, Payload};
use rpc_acp::RpcAcpPlugin;
use serde_json::Value;
#[cfg(any(feature = "desktop", feature = "mobile"))]
mod plugins;
pub(crate) mod wire;
use tokio::sync::mpsc;

#[cfg(any(feature = "desktop", feature = "mobile"))]
use crate::WasmtimeLoader;
use crate::auth::WsTicketStore;
use crate::capabilities::{LocalHttpPlugin, SqliteStoragePlugin};
#[cfg(any(feature = "desktop", feature = "mobile"))]
use crate::capabilities::{
    KernelControlPlugin, LocalEnvPlugin, LocalTimerPlugin, LocalWasmExecPlugin,
};

#[cfg(feature = "desktop")]
use crate::capabilities::{LocalAppUpdatePlugin, LocalBrowserAuthPlugin, LocalWorkspacePlugin};

const PARSE_ERROR: i32 = -32700;
const INTERNAL_ERROR: i32 = -32603;
const DOWNSTREAM_ERROR: i32 = -32000;
const OUTBOX_CAPACITY: usize = 512;
const UI_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);
const INTERACTIVE_CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn default_host_dispatch_policy() -> DispatchPolicy {
    let policy = DispatchPolicy::default()
        .with_class_timeout(
            CallClass::LongRunning,
            Some(Duration::from_millis(
                nacho_contracts::exec::MAX_COMMAND_TIMEOUT_MS + 60_000,
            )),
        )
        .with_class_timeout(CallClass::Interactive, Some(INTERACTIVE_CALL_TIMEOUT))
        .with_default_method_class("render_ui", CallClass::Interactive)
        .with_default_method_class("list_extensions", CallClass::Interactive)
        .with_default_method_class("ui_action", CallClass::LongRunning)
        .with_default_method_class("ensure_endpoint", CallClass::LongRunning)
        .with_default_method_class("run_turn", CallClass::Stream)
        .with_default_method_class("resume", CallClass::Stream)
        .with_default_method_class("run_external_turn", CallClass::Stream)
        .with_default_method_class("exec", CallClass::Stream)
        .with_method_class(services::UI, "get_snapshot", CallClass::Interactive)
        .with_method_class(services::UI, "get_update", CallClass::Interactive)
        .with_method_timeout(services::UI, "get_snapshot", Some(UI_SNAPSHOT_TIMEOUT))
        .with_method_timeout(services::UI, "get_update", Some(UI_SNAPSHOT_TIMEOUT))
        .with_method_class(services::UI, "dispatch_action", CallClass::LongRunning)
        .with_method_class(services::HTTP, "request_stream", CallClass::Stream)
        .with_method_class(services::LOOP, "run_turn", CallClass::Stream)
        .with_method_class(services::LOOP, "resume", CallClass::Stream)
        .with_method_class(services::RUNTIMES, "run_turn", CallClass::Stream)
        .with_method_class(services::RUNTIMES, "resume", CallClass::Stream)
        .with_method_class(services::SANDBOXES, "exec", CallClass::Stream)
        .with_method_class(services::ACP_REMOTE, "run_external_turn", CallClass::Stream)
        .with_method_class(
            services::PROVIDERS,
            "refresh_models",
            CallClass::LongRunning,
        )
        .with_method_class(
            services::PROVIDERS,
            "sync_stale_models",
            CallClass::LongRunning,
        )
        .with_method_class(services::PROVIDERS, "save_provider", CallClass::LongRunning)
        .with_method_class(services::PROVIDERS, "test_provider", CallClass::LongRunning)
        .with_method_class(services::RPC, "handle", CallClass::Stream);

    service_policy(policy)
}

fn service_policy(mut policy: DispatchPolicy) -> DispatchPolicy {
    for service in [services::LLM, services::ORCHESTRATION, services::SWARM] {
        policy = policy.with_service_class(service, CallClass::Stream);
    }

    for service in [
        services::HTTP,
        services::LOOP,
        services::RUNTIMES,
        services::SANDBOXES,
        services::ACP_REMOTE,
        services::SHELL_LOCAL,
        services::GIT_LOCAL,
        services::EXEC,
        services::CODEMODE,
        services::TOOLS,
        services::WEB_SEARCH,
        services::COMMANDS,
        services::BROWSER_AUTH,
        services::ACCOUNTS,
        services::KERNEL_CONTROL,
        services::PLUGIN_REPOS,
        services::DEVTOOLS,
        services::APP_UPDATE,
    ] {
        policy = policy.with_service_class(service, CallClass::LongRunning);
    }

    for method in ["watch", "unwatch", "stream_state"] {
        policy = policy.with_method_class(services::HTTP, method, CallClass::Interactive);
    }
    protect_turns(update_policy(runtime_prefix_policy(policy)))
}

fn runtime_prefix_policy(mut policy: DispatchPolicy) -> DispatchPolicy {
    for method in [
        "adopt_device",
        "pool_operation",
        "sync_now",
        "discover_account",
        "check_account",
        "deploy_new_account",
        "enroll_existing_account",
        "compute_status",
        "remote_git_status",
        "list_sessions",
        "get_events",
        "sleep_sandboxes",
    ] {
        policy = policy.with_prefix_method_class(
            services::RUNTIME_PREFIX,
            method,
            CallClass::LongRunning,
        );
    }
    policy
}

fn update_policy(policy: DispatchPolicy) -> DispatchPolicy {
    policy
        .with_method_timeout(
            services::APP_UPDATE,
            "install_update",
            Some(Duration::from_secs(900)),
        )
        .with_method_class(services::PLUGIN_REPOS, "operations", CallClass::Interactive)
        .with_default_method_class("check", CallClass::LongRunning)
        .with_default_method_class("check_now", CallClass::LongRunning)
        .with_default_method_class("update_components", CallClass::LongRunning)
        .with_default_method_class("apply", CallClass::LongRunning)
        .with_prefix_method_class(
            services::UPDATE_PROVIDER_PREFIX,
            "list",
            CallClass::Interactive,
        )
        .with_prefix_method_class(
            services::UPDATE_PROVIDER_PREFIX,
            "check",
            CallClass::Standard,
        )
}

fn protect_turns(policy: DispatchPolicy) -> DispatchPolicy {
    let actions = &[
        "send_prompt",
        "send_quick_prompt",
        "resume",
        "install_update",
    ];
    policy
        .with_stream_selector("ui_action", "action_id", actions)
        .with_stream_selector("dispatch_action", "action_id", actions)
        .with_blocking_service_method(services::LOOP, "run_turn")
        .with_blocking_service_method(services::LOOP, "resume")
        .with_blocking_service_method(services::ACP_REMOTE, "run_external_turn")
        .with_blocking_service_method(services::ACP_REMOTE, "resume_external_turn")
        .with_blocking_service_method(services::LLM, "complete")
        .with_blocking_service_method(services::LLM, "chat_stream")
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) kernel: Kernel,
    pub(crate) rpc: Arc<RpcAcpPlugin>,
    pub(crate) token: Option<Arc<String>>,
    pub(crate) ws_tickets: Arc<WsTicketStore>,
    pub(crate) file_staging_dir: PathBuf,
}

#[cfg(feature = "desktop")]
pub async fn boot_full_kernel(
    db_path: Option<&Path>,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    boot_full_kernel_with_options(db_path, false).await
}

#[cfg(feature = "desktop")]
pub async fn boot_full_kernel_with_options(
    db_path: Option<&Path>,
    safe_mode: bool,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    boot_full_kernel_with_policy(db_path, safe_mode, default_host_dispatch_policy()).await
}

#[derive(Debug, Clone)]
pub struct FileStoreDirs {
    pub root: PathBuf,
    pub staging: PathBuf,
}

#[derive(Default)]
pub struct HostBootOverrides {
    pub gate: Arc<crate::BootGate>,
    pub http_plugin: Option<(Arc<LocalHttpPlugin>, Arc<dyn nacho_kernel::PluginInstance>)>,
    pub app_update_plugin: Option<Arc<dyn nacho_kernel::PluginInstance>>,
    pub env_plugin: Option<Arc<dyn nacho_kernel::PluginInstance>>,
    pub workspace_plugin: Option<Arc<dyn nacho_kernel::PluginInstance>>,
    pub file_store_dirs: Option<FileStoreDirs>,
    pub disable_file_store: bool,
}

#[cfg(feature = "desktop")]
pub async fn boot_full_kernel_with_policy(
    db_path: Option<&Path>,
    safe_mode: bool,
    policy: DispatchPolicy,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    boot_full_kernel_with_overrides(db_path, safe_mode, policy, HostBootOverrides::default()).await
}

#[cfg(feature = "desktop")]
pub async fn boot_full_kernel_with_overrides(
    db_path: Option<&Path>,
    safe_mode: bool,
    policy: DispatchPolicy,
    overrides: HostBootOverrides,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    boot_kernel(
        db_path,
        safe_mode,
        policy,
        Profile::Desktop(overrides),
        loader,
    )
    .await
}

#[cfg(feature = "mobile")]
pub async fn boot_cloud_kernel(
    db_path: &Path,
    files_dir: &Path,
    wasm_cache_dir: &Path,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    boot_cloud_kernel_with_app_update(db_path, files_dir, wasm_cache_dir, None).await
}

#[cfg(feature = "mobile")]
pub async fn boot_cloud_kernel_with_app_update(
    db_path: &Path,
    files_dir: &Path,
    wasm_cache_dir: &Path,
    app_update: Option<Arc<dyn nacho_kernel::PluginInstance>>,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    boot_cloud_kernel_with_options(
        db_path,
        files_dir,
        wasm_cache_dir,
        app_update,
        Arc::default(),
    )
    .await
}

#[cfg(feature = "mobile")]
pub async fn boot_cloud_kernel_with_options(
    db_path: &Path,
    files_dir: &Path,
    wasm_cache_dir: &Path,
    app_update: Option<Arc<dyn nacho_kernel::PluginInstance>>,
    gate: Arc<crate::BootGate>,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    let loader = Arc::new(WasmtimeLoader::with_cache_dir(
        tokio::runtime::Handle::current(),
        Some(wasm_cache_dir.to_owned()),
    )?);
    let dirs = FileStoreDirs {
        root: files_dir.to_owned(),
        staging: files_dir.join("staging"),
    };
    boot_kernel(
        Some(db_path),
        false,
        default_host_dispatch_policy(),
        Profile::Cloud(dirs, app_update, gate),
        loader,
    )
    .await
}

#[cfg(feature = "mobile")]
pub async fn restore_cloud_runtime(
    kernel: &Kernel,
    gate: &crate::BootGate,
) -> Result<(), KernelError> {
    let runtime = plugins::cloud_runtime(gate.subscribe());
    let id = runtime.describe().id;
    kernel
        .call_service(
            services::KERNEL_CONTROL,
            "revert_plugin",
            Payload::json(&serde_json::json!({"plugin_id":id}))?,
        )
        .await?;
    kernel.reload_plugin(&id, runtime, None).await
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
enum Profile {
    #[cfg(feature = "desktop")]
    Desktop(HostBootOverrides),
    #[cfg(feature = "mobile")]
    Cloud(
        FileStoreDirs,
        Option<Arc<dyn nacho_kernel::PluginInstance>>,
        Arc<crate::BootGate>,
    ),
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
impl Profile {
    fn into_options(self) -> (bool, HostBootOverrides) {
        match self {
            #[cfg(feature = "desktop")]
            Self::Desktop(overrides) => (true, overrides),
            #[cfg(feature = "mobile")]
            Self::Cloud(dirs, app_update, gate) => (
                false,
                HostBootOverrides {
                    gate,
                    file_store_dirs: Some(dirs),
                    app_update_plugin: app_update,
                    ..Default::default()
                },
            ),
        }
    }
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
async fn boot_kernel(
    db_path: Option<&Path>,
    safe_mode: bool,
    policy: DispatchPolicy,
    profile: Profile,
    loader: Arc<WasmtimeLoader>,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    let kernel = Kernel::with_loader_and_policy(
        Arc::clone(&loader) as Arc<dyn nacho_kernel::PluginLoader>,
        policy,
    );
    let (desktop, overrides) = profile.into_options();
    let gate = overrides.gate.subscribe();
    let kernel_control =
        mount_host_capabilities(&kernel, db_path, loader, overrides, desktop).await?;
    let rpc = Arc::new(RpcAcpPlugin::new());
    mount_standard_plugins(&kernel, desktop, gate, kernel_control.clone(), rpc.clone()).await?;
    if !safe_mode {
        kernel_control.apply_persisted_wasm().await;
        let startup = (!desktop).then_some("nacho.runtime.cloudflare");
        crate::capabilities::kernel_control::apply_persisted_disabled(&kernel, startup).await;
    }
    Ok((kernel, rpc))
}

pub(crate) async fn mount_storage(
    kernel: &Kernel,
    db_path: Option<&Path>,
) -> Result<Arc<SqliteStoragePlugin>, KernelError> {
    let path = db_path.map(Path::to_owned);
    let storage = tokio::task::spawn_blocking(move || match path {
        Some(path) => SqliteStoragePlugin::open(path),
        None => SqliteStoragePlugin::in_memory(),
    })
    .await
    .map_err(|err| KernelError::plugin("storage", err.to_string()))??;
    let storage = Arc::new(storage);
    kernel
        .register_plugin(storage.clone(), Payload::empty())
        .await?;
    Ok(storage)
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
fn default_file_store_dirs(db_path: Option<&Path>) -> FileStoreDirs {
    let root = db_path
        .and_then(Path::parent)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join("files"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("nacho-files-{}", std::process::id()))
        });
    FileStoreDirs {
        root,
        staging: crate::files::default_file_staging_dir(),
    }
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
async fn mount_file_store(
    kernel: &Kernel,
    db_path: Option<&Path>,
    dirs: Option<FileStoreDirs>,
) -> Result<(), KernelError> {
    let dirs = dirs.unwrap_or_else(|| default_file_store_dirs(db_path));
    let store = nacho_file_store_local::FileStoreLocalNativePlugin::new(dirs.root, dirs.staging);
    kernel
        .register_plugin(Arc::new(store), Payload::empty())
        .await
        .map(|_| ())
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
async fn mount_app_update(
    kernel: &Kernel,
    plugin: Option<Arc<dyn nacho_kernel::PluginInstance>>,
    _desktop: bool,
) -> Result<(), KernelError> {
    #[cfg(feature = "desktop")]
    let plugin = plugin.or_else(|| {
        _desktop
            .then(|| Arc::new(LocalAppUpdatePlugin::new()) as Arc<dyn nacho_kernel::PluginInstance>)
    });
    if let Some(plugin) = plugin {
        kernel.register_plugin(plugin, Payload::empty()).await?;
    }
    Ok(())
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
async fn mount_host_capabilities(
    kernel: &Kernel,
    db_path: Option<&Path>,
    loader: Arc<WasmtimeLoader>,
    overrides: HostBootOverrides,
    _desktop: bool,
) -> Result<Arc<KernelControlPlugin>, KernelError> {
    let storage = mount_storage(kernel, db_path).await?;
    if !overrides.disable_file_store {
        mount_file_store(kernel, db_path, overrides.file_store_dirs.clone()).await?;
    }
    let (http, http_instance): (Arc<LocalHttpPlugin>, Arc<dyn nacho_kernel::PluginInstance>) =
        match overrides.http_plugin {
            Some(pair) => pair,
            None => {
                let plugin = Arc::new(LocalHttpPlugin::with_gate(overrides.gate.clone()));
                (plugin.clone(), plugin)
            }
        };
    kernel
        .register_plugin(http_instance, Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(LocalWasmExecPlugin::new()), Payload::empty())
        .await?;
    let env_plugin = overrides
        .env_plugin
        .unwrap_or_else(|| Arc::new(LocalEnvPlugin::new()));
    kernel.register_plugin(env_plugin, Payload::empty()).await?;
    #[cfg(feature = "desktop")]
    if _desktop {
        let workspace_plugin = overrides
            .workspace_plugin
            .unwrap_or_else(|| Arc::new(LocalWorkspacePlugin::new()));
        kernel
            .register_plugin(workspace_plugin, Payload::empty())
            .await?;
        kernel
            .register_plugin(Arc::new(LocalBrowserAuthPlugin::new()), Payload::empty())
            .await?;
    }
    let timers = Arc::new(LocalTimerPlugin::with_gate(kernel.clone(), overrides.gate));
    kernel
        .register_plugin(timers.clone(), Payload::empty())
        .await?;
    mount_app_update(kernel, overrides.app_update_plugin, _desktop).await?;
    let kernel_control = Arc::new(KernelControlPlugin::with_loader(
        kernel.clone(),
        loader,
        storage,
        timers,
        http,
    ));
    Ok(kernel_control)
}

#[cfg(any(feature = "desktop", feature = "mobile"))]
async fn mount_standard_plugins(
    kernel: &Kernel,
    desktop: bool,
    gate: tokio::sync::watch::Receiver<bool>,
    control: Arc<dyn nacho_kernel::PluginInstance>,
    rpc: Arc<dyn nacho_kernel::PluginInstance>,
) -> Result<(), KernelError> {
    let (mut registries, mut extensions): (Vec<_>, Vec<_>) =
        plugins::standard(desktop, gate).into_iter().partition(|p| {
            p.describe().provides.iter().any(|service| {
                matches!(
                    service.as_str(),
                    services::UI
                        | services::PROVIDERS
                        | services::RUNTIMES
                        | services::SANDBOXES
                        | services::ACCOUNTS
                        | services::SESSION
                        | "service.ui.shell"
                )
            })
        });
    registries.push(control);
    extensions.push(rpc);
    kernel.register_plugins(registries).await?;
    kernel.register_plugins(extensions).await
}

pub fn build_router(kernel: Kernel, rpc: Arc<RpcAcpPlugin>) -> Router {
    build_router_with_token(kernel, rpc, None)
}

pub fn build_router_with_token(
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
    token: Option<String>,
) -> Router {
    build_router_with_staging_dir(kernel, rpc, token, crate::files::default_file_staging_dir())
}

pub fn build_router_with_staging_dir(
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
    token: Option<String>,
    file_staging_dir: PathBuf,
) -> Router {
    let token = token.filter(|value| !value.trim().is_empty()).map(Arc::new);
    let state = AppState {
        kernel,
        rpc,
        token,
        ws_tickets: Arc::new(WsTicketStore::new()),
        file_staging_dir,
    };
    Router::new()
        .route("/status", get(status))
        .route(
            "/rpc",
            post(rpc_dispatch).layer(axum::extract::DefaultBodyLimit::max(
                crate::remote_http::MAX_ACTION_BYTES,
            )),
        )
        .route("/ws", get(upgrade))
        .route("/auth/ws-ticket", post(crate::auth::issue_ws_ticket))
        .merge(crate::remote_http::routes())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_auth,
        ))
        .merge(crate::web::routes())
        .with_state(state)
}

pub async fn serve(
    addr: SocketAddr,
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
) -> Result<(), std::io::Error> {
    serve_with_token(addr, kernel, rpc, None).await
}

pub async fn serve_with_token(
    addr: SocketAddr,
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
    token: Option<String>,
) -> Result<(), std::io::Error> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, build_router_with_token(kernel, rpc, token)).await
}

async fn status(State(state): State<AppState>) -> Json<KernelStatus> {
    Json(state.kernel.status())
}

async fn rpc_dispatch(
    State(state): State<AppState>,
    Json(request): Json<RpcRequest>,
) -> Json<RpcResponse> {
    Json(dispatch_via_kernel(&state.kernel, request).await)
}

pub async fn dispatch_ui_action(
    kernel: &Kernel,
    req: &UiActionReq,
) -> Result<Payload, KernelError> {
    dispatch_client_action(kernel, req, None).await
}

pub(crate) async fn dispatch_client_action(
    kernel: &Kernel,
    req: &UiActionReq,
    client: Option<&UiClientContext>,
) -> Result<Payload, KernelError> {
    let input = Payload::json(&crate::ui_client::request(req, client))?;
    if req.service.is_empty() || req.service == services::UI {
        return kernel
            .call_service(services::UI, "dispatch_action", input)
            .await;
    }
    let output = kernel
        .call_service(&req.service, "ui_action", input)
        .await?;
    let response: UiActionRes = output.parse_json()?;
    if response
        .data
        .get("changed")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        return Ok(output);
    }
    if let Ok(payload) = Payload::json(&serde_json::json!({
        "kind": "action",
        "plugin_id": req.plugin_id,
        "action_id": req.action_id,
    })) {
        let _ = kernel.emit(topics::UI_UPDATED, payload).await;
    }
    Ok(output)
}

pub(crate) async fn dispatch_via_kernel(kernel: &Kernel, request: RpcRequest) -> RpcResponse {
    let id = request.id.clone();
    let input = match Payload::json(&request) {
        Ok(payload) => payload,
        Err(error) => return internal_failure(id, &error.to_string()),
    };
    match kernel.call_service(services::RPC, "handle", input).await {
        Ok(output) => match output.parse_json::<RpcResponse>() {
            Ok(response) => response,
            Err(error) => internal_failure(id, &error.to_string()),
        },
        Err(error) => {
            log_kernel_dispatch_error(&request.method, &error);
            RpcResponse {
                jsonrpc: "2.0".to_owned(),
                id,
                result: None,
                error: Some(RpcError {
                    code: DOWNSTREAM_ERROR,
                    message: error.to_string(),
                }),
            }
        }
    }
}

fn log_kernel_dispatch_error(method: &str, error: &KernelError) {
    match error {
        KernelError::CallTimeout { .. } | KernelError::Loader(_) => {
            tracing::error!(rpc_method = method, error = %error, "kernel rpc dispatch failed");
        }
        _ => {
            tracing::warn!(rpc_method = method, error = %error, "kernel rpc dispatch error");
        }
    }
}

async fn upgrade(State(state): State<AppState>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let (sender, stream) = socket.split();
    let (connection, outbox) = wire::Wire::new(state.kernel, state.rpc);
    let writer = tokio::spawn(write_outbox(sender, outbox));
    read_requests(connection, stream).await;
    writer.abort();
    let _ = writer.await;
}

async fn write_outbox(
    mut sender: SplitSink<WebSocket, Message>,
    mut outbox: mpsc::Receiver<String>,
) {
    while let Some(text) = outbox.recv().await {
        if sender.send(Message::Text(text.into())).await.is_err() {
            break;
        }
    }
}

async fn read_requests(mut wire: wire::Wire, mut stream: SplitStream<WebSocket>) {
    let outgoing = wire.outgoing.clone();
    loop {
        let response = tokio::select! {
            _ = outgoing.closed() => break,
            update = wire.progress() => update,
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => wire.receive(text.as_bytes(), Some(16)),
                Some(Ok(Message::Binary(bytes))) => wire.receive(&bytes, Some(16)),
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                _ => continue,
            }
        };
        if let Some(text) = response
            && outgoing.send(text).await.is_err()
        {
            break;
        }
    }
}

fn parse_error_response(detail: &str) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0".to_owned(),
        id: None,
        result: None,
        error: Some(RpcError {
            code: PARSE_ERROR,
            message: format!("parse error: {detail}"),
        }),
    }
}

fn internal_failure(id: Option<Value>, detail: &str) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0".to_owned(),
        id,
        result: None,
        error: Some(RpcError {
            code: INTERNAL_ERROR,
            message: format!("internal error: {detail}"),
        }),
    }
}
