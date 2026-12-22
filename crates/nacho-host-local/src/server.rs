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
use nacho_contracts::protocol::{RpcError, RpcNotification, RpcRequest, RpcResponse};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_contracts::{services, topics};
use nacho_kernel::{CallClass, DispatchPolicy, Kernel, KernelError, KernelStatus, Payload};
use rpc_acp::RpcAcpPlugin;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio::sync::mpsc;

use crate::WasmtimeLoader;
use crate::auth::WsTicketStore;
use crate::capabilities::{
    KernelControlPlugin, LocalAppUpdatePlugin, LocalBrowserAuthPlugin, LocalEnvPlugin,
    LocalHttpPlugin, LocalTimerPlugin, LocalWasmExecPlugin, LocalWorkspacePlugin,
    SqliteStoragePlugin,
};

const PARSE_ERROR: i32 = -32700;
const INTERNAL_ERROR: i32 = -32603;
const DOWNSTREAM_ERROR: i32 = -32000;
const OUTBOX_CAPACITY: usize = 512;
const UI_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);
const INTERACTIVE_CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn default_host_dispatch_policy() -> DispatchPolicy {
    let mut policy = DispatchPolicy::default()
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
        .with_method_class(services::PROVIDERS, "refresh_models", CallClass::LongRunning)
        .with_method_class(services::PROVIDERS, "sync_stale_models", CallClass::LongRunning)
        .with_method_class(services::PROVIDERS, "save_provider", CallClass::LongRunning)
        .with_method_class(services::PROVIDERS, "test_provider", CallClass::LongRunning)
        .with_method_class(services::RPC, "handle", CallClass::Stream);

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
        "pull_changes",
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
    let turns = &["send_prompt", "send_quick_prompt", "resume"];
    policy
        .with_stream_selector("ui_action", "action_id", turns)
        .with_stream_selector("dispatch_action", "action_id", turns)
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

pub async fn boot_full_kernel(
    db_path: Option<&Path>,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    boot_full_kernel_with_options(db_path, false).await
}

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
    pub http_plugin: Option<(Arc<LocalHttpPlugin>, Arc<dyn nacho_kernel::PluginInstance>)>,
    pub env_plugin: Option<Arc<dyn nacho_kernel::PluginInstance>>,
    pub workspace_plugin: Option<Arc<dyn nacho_kernel::PluginInstance>>,
    pub file_store_dirs: Option<FileStoreDirs>,
    pub disable_file_store: bool,
}

pub async fn boot_full_kernel_with_policy(
    db_path: Option<&Path>,
    safe_mode: bool,
    policy: DispatchPolicy,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    boot_full_kernel_with_overrides(db_path, safe_mode, policy, HostBootOverrides::default()).await
}

pub async fn boot_full_kernel_with_overrides(
    db_path: Option<&Path>,
    safe_mode: bool,
    policy: DispatchPolicy,
    overrides: HostBootOverrides,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), KernelError> {
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader_and_policy(
        Arc::clone(&loader) as Arc<dyn nacho_kernel::PluginLoader>,
        policy,
    );
    let kernel_control = mount_host_capabilities(&kernel, db_path, loader, overrides).await?;
    mount_standard_plugins(&kernel).await?;
    let rpc = Arc::new(RpcAcpPlugin::new());
    kernel
        .register_plugin(
            Arc::clone(&rpc) as Arc<dyn nacho_kernel::PluginInstance>,
            Payload::empty(),
        )
        .await?;
    if !safe_mode {
        kernel_control.apply_persisted_wasm().await;
        crate::capabilities::kernel_control::apply_persisted_disabled(&kernel).await;
    }
    Ok((kernel, rpc))
}

async fn mount_storage(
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

async fn mount_host_capabilities(
    kernel: &Kernel,
    db_path: Option<&Path>,
    loader: Arc<WasmtimeLoader>,
    overrides: HostBootOverrides,
) -> Result<Arc<KernelControlPlugin>, KernelError> {
    let storage = mount_storage(kernel, db_path).await?;
    if !overrides.disable_file_store {
        mount_file_store(kernel, db_path, overrides.file_store_dirs.clone()).await?;
    }
    let (http, http_instance): (Arc<LocalHttpPlugin>, Arc<dyn nacho_kernel::PluginInstance>) =
        match overrides.http_plugin {
            Some(pair) => pair,
            None => {
                let plugin = Arc::new(LocalHttpPlugin::new());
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
    let workspace_plugin = overrides
        .workspace_plugin
        .unwrap_or_else(|| Arc::new(LocalWorkspacePlugin::new()));
    kernel
        .register_plugin(workspace_plugin, Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(LocalBrowserAuthPlugin::new()), Payload::empty())
        .await?;
    let timers = Arc::new(LocalTimerPlugin::new(kernel.clone()));
    kernel
        .register_plugin(timers.clone(), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(LocalAppUpdatePlugin::new()), Payload::empty())
        .await?;
    let kernel_control = Arc::new(KernelControlPlugin::with_loader(
        kernel.clone(),
        loader,
        storage,
        timers,
        http,
    ));
    kernel
        .register_plugin(
            Arc::clone(&kernel_control) as Arc<dyn nacho_kernel::PluginInstance>,
            Payload::empty(),
        )
        .await?;
    Ok(kernel_control)
}

async fn mount_standard_plugins(kernel: &Kernel) -> Result<(), KernelError> {
    let core_plugins: Vec<Arc<dyn nacho_kernel::PluginInstance>> = vec![
        Arc::new(session_log::SessionLogNativePlugin::new()),
        Arc::new(llm::LlmNativePlugin::new()),
        Arc::new(nacho_codemode::CodeModeNativePlugin::new()),
        Arc::new(nacho_projects::ProjectsNativePlugin::new()),
        Arc::new(nacho_tools_core::ToolsCoreNativePlugin::new()),
        Arc::new(nacho_web_search_exa::WebSearchExaNativePlugin::new()),
        Arc::new(nacho_web_search_tavily::WebSearchTavilyNativePlugin::new()),
        Arc::new(nacho_web_search::WebSearchNativePlugin::new()),
        Arc::new(nacho_commands::CommandsNativePlugin::new()),
        Arc::new(nacho_durable_loop::DurableLoopNativePlugin::new()),
        Arc::new(nacho_orchestration::OrchestrationNativePlugin::new()),
        Arc::new(nacho_automations::AutomationsNativePlugin::new()),
        Arc::new(nacho_swarm::SwarmNativePlugin::new()),
        Arc::new(nacho_ui_registry::UiRegistryNativePlugin::new()),
        Arc::new(nacho_providers::ProvidersNativePlugin::new()),
        Arc::new(nacho_catalog_models_dev::CatalogModelsDevNativePlugin::new()),
        Arc::new(nacho_provider_anthropic::ProviderAnthropicNativePlugin::new()),
        Arc::new(nacho_provider_deepseek::ProviderDeepseekNativePlugin::new()),
        Arc::new(nacho_provider_openai::ProviderOpenaiNativePlugin::new()),
        Arc::new(nacho_provider_openrouter::ProviderOpenrouterNativePlugin::new()),
        Arc::new(nacho_provider_gemini::ProviderGeminiNativePlugin::new()),
        Arc::new(nacho_provider_ollama::ProviderOllamaNativePlugin::new()),
        Arc::new(nacho_provider_alibaba_token_plan::ProviderAlibabaTokenPlanNativePlugin::new()),
        Arc::new(nacho_provider_opencode_go::ProviderOpencodeGoNativePlugin::new()),
        Arc::new(nacho_accounts::AccountsNativePlugin::new()),
        Arc::new(nacho_plugin_repos::PluginReposNativePlugin::for_startup()),
        Arc::new(nacho_plugin_devtools::PluginDevtoolsNativePlugin::new()),
        Arc::new(nacho_runtime_registry::RuntimeRegistryNativePlugin::new()),
        Arc::new(nacho_runtime_local::RuntimeLocalNativePlugin::new()),
        Arc::new(nacho_ui_theme_obsidian::ThemeObsidianNativePlugin::new()),
        Arc::new(nacho_ui_shell::ShellNativePlugin::new()),
        Arc::new(nacho_decisions::DecisionsNativePlugin::new()),
        Arc::new(nacho_github::GithubNativePlugin::new()),
        Arc::new(nacho_runtime_cloudflare::RuntimeCloudflareNativePlugin::new()),
        Arc::new(nacho_sandbox_registry::SandboxRegistryNativePlugin::new()),
        Arc::new(nacho_sandbox_cloudflare::SandboxCloudflareNativePlugin::new()),
        Arc::new(nacho_sandbox_boat::SandboxBoatNativePlugin::new()),
        Arc::new(nacho_acp_remote::AcpRemoteNativePlugin::new()),
        Arc::new(nacho_acp_host_boat::AcpHostBoatNativePlugin::new()),
        Arc::new(nacho_acp_harness_claude::AcpHarnessClaudePlugin::new()),
        Arc::new(nacho_acp_harness_codex::AcpHarnessCodexPlugin::new()),
        Arc::new(nacho_acp_harness_opencode::AcpHarnessOpencodePlugin::new()),
        Arc::new(nacho_acp_harness_vibe::AcpHarnessVibePlugin::new()),
        Arc::new(nacho_thread_titles::ThreadTitlesNativePlugin::new()),
        Arc::new(nacho_ui_compute::UiComputeNativePlugin::new()),
        Arc::new(nacho_ui_onboarding::UiOnboardingNativePlugin::new()),
        Arc::new(nacho_ui_sidebar::SidebarNativePlugin::new()),
        Arc::new(nacho_ui_conversation::ConversationNativePlugin::new()),
        Arc::new(nacho_ui_workbench::WorkbenchNativePlugin::new()),
        Arc::new(nacho_plugin_usage::UsageNativePlugin::new()),
        Arc::new(nacho_app_updater::AppUpdaterNativePlugin::new()),
    ];
    for plugin in core_plugins {
        kernel.register_plugin(plugin, Payload::empty()).await?;
    }
    Ok(())
}

pub fn build_router(kernel: Kernel, rpc: Arc<RpcAcpPlugin>) -> Router {
    build_router_with_token(kernel, rpc, None)
}

pub fn build_router_with_token(
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
    token: Option<String>,
) -> Router {
    build_router_with_staging_dir(
        kernel,
        rpc,
        token,
        crate::files::default_file_staging_dir(),
    )
}

pub fn build_router_with_staging_dir(
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
    token: Option<String>,
    file_staging_dir: PathBuf,
) -> Router {
    let token = token
        .filter(|value| !value.trim().is_empty())
        .map(Arc::new);
    let state = AppState {
        kernel,
        rpc,
        token,
        ws_tickets: Arc::new(WsTicketStore::new()),
        file_staging_dir,
    };
    Router::new()
        .route("/status", get(status))
        .route("/rpc", post(rpc_dispatch))
        .route("/ws", get(upgrade))
        .route("/auth/ws-ticket", post(crate::auth::issue_ws_ticket))
        .merge(crate::remote_http::routes())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_auth,
        ))
        .route(
            "/sessions/{session_id}/hooks/{id}",
            post(webhook).layer(axum::extract::DefaultBodyLimit::max(
                nacho_automations::webhook::MAX_BYTES,
            )),
        )
        .merge(crate::web::routes())
        .with_state(state)
}

async fn webhook(
    State(state): State<AppState>,
    axum::extract::Path((session, id)): axum::extract::Path<(String, String)>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::http::StatusCode {
    let header = |name: &str| headers.get(name)?.to_str().ok().map(str::to_owned);
    let status = nacho_automations::webhook::receive(
        &state.kernel, &session, &id, header, body.to_vec(),
    )
    .await;
    axum::http::StatusCode::from_u16(status)
        .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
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
    let input = Payload::json(req)?;
    if req.service.is_empty() || req.service == services::UI {
        return kernel
            .call_service(services::UI, "dispatch_action", input)
            .await;
    }
    let output = kernel.call_service(&req.service, "ui_action", input).await?;
    let _: UiActionRes = output.parse_json()?;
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
    let (outgoing, outbox) = mpsc::channel::<String>(OUTBOX_CAPACITY);
    let writer = tokio::spawn(write_outbox(sender, outbox));
    let forwarder = tokio::spawn(forward_notifications(
        state.rpc.subscribe_notifications(),
        outgoing.clone(),
    ));
    read_requests(state, stream, &outgoing).await;
    forwarder.abort();
    writer.abort();
    let _ = tokio::join!(forwarder, writer);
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

async fn forward_notifications(
    mut notifications: broadcast::Receiver<RpcNotification>,
    outgoing: mpsc::Sender<String>,
) {
    loop {
        match notifications.recv().await {
            Ok(notification) => {
                let Ok(text) = serde_json::to_string(&notification) else {
                    continue;
                };
                if outgoing.send(text).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

async fn read_requests(
    state: AppState,
    mut stream: SplitStream<WebSocket>,
    outgoing: &mpsc::Sender<String>,
) {
    let permits = Arc::new(tokio::sync::Semaphore::new(16));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let incoming = tokio::select! {
            _ = outgoing.closed() => break,
            _ = tasks.join_next(), if !tasks.is_empty() => continue,
            message = stream.next() => message,
        };
        let request = match incoming {
            Some(Ok(Message::Text(text))) => serde_json::from_str::<RpcRequest>(&text),
            Some(Ok(Message::Binary(bytes))) => serde_json::from_slice(&bytes),
            Some(Ok(Message::Close(_)) | Err(_)) | None => break,
            _ => continue,
        };
        let kernel = state.kernel.clone();
        let channel = outgoing.clone();
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            let id = request.ok().and_then(|req| req.id);
            let response = internal_failure(id, "Too many requests in flight");
            if let Ok(text) = serde_json::to_string(&response)
                && outgoing.try_send(text).is_err()
            {
                break;
            }
            continue;
        };
        tasks.spawn(async move {
            let _permit = permit;
            let response = match request {
                Ok(request) => dispatch_via_kernel(&kernel, request).await,
                Err(error) => parse_error_response(&error.to_string()),
            };
            if let Ok(text) = serde_json::to_string(&response) {
                let _ = channel.send(text).await;
            }
        });
    }
    tasks.shutdown().await;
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
