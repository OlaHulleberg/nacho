use std::sync::Arc;
use std::time::Duration;

use crate::{
    alarm, container_cf, exec_cf, http_cf, kernel_control_cf, mcp_cf, sandbox_cf, storage_do, stream_cf,
    workspace_cache_cf,
};

use futures_channel::oneshot;
use futures_util::future::{Either, select};
use futures_util::lock::Mutex;
use futures_util::pin_mut;
use llm::LlmNativePlugin;
use nacho_accounts::AccountsNativePlugin;
use nacho_codemode::CodeModeNativePlugin;
use nacho_commands::CommandsNativePlugin;
use nacho_contracts::agent::{ResumeReq, RunTurnReq};
use nacho_contracts::exec::RepoHydration;
use nacho_contracts::runtime::ComputeState;
use nacho_contracts::sandbox::SandboxSessionReq;
use nacho_contracts::services;
use nacho_contracts::session::GetEventsReq;
use nacho_contracts::storage::KvPutReq;
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use nacho_durable_loop::DurableLoopNativePlugin;
use nacho_github::GithubNativePlugin;
use nacho_kernel::{Kernel, KernelError, Payload, PluginInstance};
use nacho_orchestration::OrchestrationNativePlugin;
use nacho_projects::ProjectsNativePlugin;
use nacho_provider_alibaba_token_plan::ProviderAlibabaTokenPlanNativePlugin;
use nacho_provider_anthropic::ProviderAnthropicNativePlugin;
use nacho_provider_deepseek::ProviderDeepseekNativePlugin;
use nacho_provider_gemini::ProviderGeminiNativePlugin;
use nacho_provider_openai::ProviderOpenaiNativePlugin;
use nacho_provider_opencode_go::ProviderOpencodeGoNativePlugin;
use nacho_provider_openrouter::ProviderOpenrouterNativePlugin;
use nacho_providers::ProvidersNativePlugin;
use nacho_acp_host_boat::AcpHostBoatNativePlugin;
use nacho_acp_remote::AcpRemoteNativePlugin;
use nacho_sandbox_boat::SandboxBoatNativePlugin;
use nacho_sandbox_cloudflare::SandboxCloudflareNativePlugin;
use nacho_sandbox_registry::SandboxRegistryNativePlugin;
use nacho_catalog_models_dev::CatalogModelsDevNativePlugin;
use nacho_swarm::SwarmNativePlugin;
use nacho_tools_core::ToolsCoreNativePlugin;
use nacho_ui_conversation::ConversationNativePlugin;
use nacho_ui_registry::UiRegistryNativePlugin;
use nacho_ui_shell::ShellNativePlugin;
use nacho_ui_sidebar::SidebarNativePlugin;
use nacho_ui_theme_obsidian::ThemeObsidianNativePlugin;
use nacho_ui_workbench::WorkbenchNativePlugin;
use session_log::SessionLogNativePlugin;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use worker::{
    durable_object, event, Context as WorkerContext, DurableObject, Env, Request, Response, State,
};

pub use exec_cf::CfExecRouterPlugin;
pub use http_cf::CfHttpPlugin;
pub use storage_do::DoSqliteStoragePlugin;
use stream_cf::{CfStreamBridgePlugin, StreamHub, sse_frame};

const SESSION_BINDING: &str = "NACHO_SESSION";
const API_TOKEN_SECRET: &str = "NACHO_API_TOKEN";
const NOT_FOUND: &str = "not_found";
const UI_OBJECT: &str = "ui";
const WORKER_API_VERSION: u32 = 5;
const SSE_KEEPALIVE_SECS: u64 = 15;

fn release() -> Value {
    let sequence = option_env!("GITHUB_RUN_NUMBER")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_default();
    let sha = option_env!("GITHUB_SHA").unwrap_or("local");
    json!({
        "worker_api": WORKER_API_VERSION,
        "min_api": WORKER_API_VERSION,
        "max_api": WORKER_API_VERSION,
        "do_schema": storage_do::SCHEMA_VERSION,
        "tag": option_env!("NACHO_CF_RELEASE_TAG").unwrap_or("cf-worker-latest"),
        "sequence": sequence,
        "git_sha": sha,
        "build_id": format!("cf-{sequence}-{sha}"),
    })
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn check_auth(req: &Request, env: &Env) -> Option<worker::Result<Response>> {
    let expected = env
        .secret(API_TOKEN_SECRET)
        .ok()
        .map(|secret| secret.to_string())
        .filter(|token| !token.trim().is_empty());
    let Some(expected) = expected else {
        return Some(
            Response::from_json(&json!({ "error": "auth_unconfigured" }))
                .map(|response| response.with_status(503)),
        );
    };
    let provided = req
        .headers()
        .get("authorization")
        .ok()
        .flatten()
        .and_then(|header| header.strip_prefix("Bearer ").map(str::to_owned));
    match provided {
        Some(token) if constant_time_eq(token.as_bytes(), expected.as_bytes()) => None,
        _ => Some(
            Response::from_json(&json!({ "error": "unauthorized" }))
                .map(|response| response.with_status(401)),
        ),
    }
}

fn worker_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("worker", error.to_string())
}

fn json_failure(error: serde_json::Error) -> KernelError {
    KernelError::Serialization(error.to_string())
}

fn json_response<T: Serialize>(value: &T, status: u16) -> Result<Response, KernelError> {
    Response::from_json(value)
        .map(|response| response.with_status(status))
        .map_err(worker_failure)
}

fn error_response(error: &KernelError) -> worker::Result<Response> {
    let status = match error {
        KernelError::ServiceNotFound(_) | KernelError::PluginNotFound(_) => 404,
        _ => 500,
    };
    Response::from_json(&json!({ "error": error.to_string() }))
        .map(|response| response.with_status(status))
}

fn payload_response(payload: Payload) -> Result<Response, KernelError> {
    let mut response = Response::from_bytes(payload.body).map_err(worker_failure)?;
    response
        .headers_mut()
        .set("content-type", &payload.content_type)
        .map_err(worker_failure)?;
    Ok(response)
}

fn not_found_response() -> worker::Result<Response> {
    Response::from_json(&json!({ "error": NOT_FOUND })).map(|response| response.with_status(404))
}

fn split_session_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/sessions/")?;
    let (session, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if session.is_empty() {
        return None;
    }
    Some((session, tail))
}

fn split_service_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("service/")?;
    let (service, method) = rest.split_once('/')?;
    if service.is_empty() || method.is_empty() || method.contains('/') {
        return None;
    }
    Some((service, method))
}

fn is_ui_path(path: &str) -> bool {
    matches!(path, "/ui" | "/ui/action")
}

fn object_name(path: &str) -> Option<&str> {
    if is_ui_path(path) {
        return Some(UI_OBJECT);
    }
    split_session_path(path).map(|(session_id, _)| session_id)
}

fn query_u64(url: &worker::Url, key: &str) -> u64 {
    url.query_pairs()
        .find(|(name, _)| name.as_ref() == key)
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or_default()
}

fn query_usize(url: &worker::Url, key: &str) -> Option<usize> {
    url.query_pairs()
        .find(|(name, _)| name.as_ref() == key)
        .and_then(|(_, value)| value.parse().ok())
}

async fn body_payload(req: &mut Request) -> Result<Payload, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    let value = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).map_err(json_failure)?
    };
    Payload::json(&value)
}

async fn read_json<T: DeserializeOwned>(req: &mut Request) -> Result<T, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    serde_json::from_str(&text).map_err(json_failure)
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: WorkerContext) -> worker::Result<Response> {
    let path = req.path();
    let is_post_mcp = req.method().as_ref() == "POST" && mcp_cf::is_mcp_path(&path);
    if !is_post_mcp
        && let Some(denied) = check_auth(&req, &env)
    {
        return denied;
    }
    if req.method().as_ref() == "GET" && path == "/health" {
        return Response::from_json(&json!({
            "ok": true,
            "worker_api": WORKER_API_VERSION,
            "release": release(),
            "version": env!("CARGO_PKG_VERSION"),
        }));
    }
    let Some(name) = object_name(&path) else {
        return not_found_response();
    };
    let namespace = env.durable_object(SESSION_BINDING)?;
    let stub = namespace.id_from_name(name)?.get_stub()?;
    stub.fetch_with_request(req).await
}

#[durable_object(alarm)]
pub struct NachoSessionDo {
    kernel: Mutex<Option<Kernel>>,
    alarms: Arc<alarm::Owner>,
    hub: StreamHub,
    state: State,
    env: Env,
}

fn ui_plugins() -> Vec<Arc<dyn PluginInstance>> {
    vec![
        Arc::new(UiRegistryNativePlugin::new()),
        Arc::new(AccountsNativePlugin::new()),
        Arc::new(CatalogModelsDevNativePlugin::new()),
        Arc::new(ProviderAnthropicNativePlugin::new()),
        Arc::new(ProviderDeepseekNativePlugin::new()),
        Arc::new(ProviderOpenaiNativePlugin::new()),
        Arc::new(ProviderOpenrouterNativePlugin::new()),
        Arc::new(ProviderGeminiNativePlugin::new()),
        Arc::new(ProviderAlibabaTokenPlanNativePlugin::new()),
        Arc::new(ProviderOpencodeGoNativePlugin::new()),
        Arc::new(ThemeObsidianNativePlugin::new()),
        Arc::new(ShellNativePlugin::new()),
        Arc::new(nacho_ui_compute::UiComputeNativePlugin::new()),
        Arc::new(SidebarNativePlugin::new()),
        Arc::new(ConversationNativePlugin::new()),
        Arc::new(WorkbenchNativePlugin::new()),
        Arc::new(nacho_plugin_usage::UsageNativePlugin::new()),
    ]
}

impl NachoSessionDo {
    async fn boot_kernel(&self, object_name: &str, restoring: bool) -> Result<Kernel, KernelError> {
        let kernel = Kernel::new();
        let storage = DoSqliteStoragePlugin::new(self.state.storage().sql(), self.hub.clone());
        let bridge = CfStreamBridgePlugin::new(kernel.clone(), self.hub.clone());
        let mut plugins: Vec<Arc<dyn PluginInstance>> = vec![
            Arc::new(storage),
            Arc::new(CfHttpPlugin::new(self.alarms.clone())),
            Arc::new(sandbox_cf::CfContainerBackendPlugin::new(
                self.env.clone(),
                self.hub.clone(),
            )),
            Arc::new(CfExecRouterPlugin::new(self.env.clone(), self.hub.clone())),
            Arc::new(bridge),
            Arc::new(kernel_control_cf::CfKernelControlPlugin::new(kernel.clone())),
            Arc::new(SessionLogNativePlugin::new()),
            Arc::new(LlmNativePlugin::new()),
            Arc::new(CodeModeNativePlugin::new()),
            Arc::new(ProjectsNativePlugin::new()),
            Arc::new(ToolsCoreNativePlugin::new()),
            Arc::new(CommandsNativePlugin::new()),
            Arc::new(DurableLoopNativePlugin::new()),
            Arc::new(OrchestrationNativePlugin::new()),
            Arc::new(SwarmNativePlugin::new()),
            Arc::new(GithubNativePlugin::new()),
            Arc::new(ProvidersNativePlugin::new()),
            Arc::new(SandboxRegistryNativePlugin::new()),
            Arc::new(SandboxCloudflareNativePlugin::new()),
            Arc::new(SandboxBoatNativePlugin::new()),
            Arc::new(AcpRemoteNativePlugin::new()),
            Arc::new(AcpHostBoatNativePlugin::new()),
            Arc::new(nacho_acp_harness_claude::AcpHarnessClaudePlugin::new()),
            Arc::new(nacho_acp_harness_codex::AcpHarnessCodexPlugin::new()),
            Arc::new(nacho_acp_harness_opencode::AcpHarnessOpencodePlugin::new()),
            Arc::new(nacho_acp_harness_vibe::AcpHarnessVibePlugin::new()),
        ];
        if object_name == sandbox_cf::SANDBOX_POOL_OBJECT {
            let timer = Arc::new(alarm::TimerPlugin(self.alarms.clone()));
            if restoring {
                plugins.push(timer);
            } else {
                plugins.insert(0, timer);
            }
        }
        if object_name == UI_OBJECT {
            plugins.extend(ui_plugins());
        }
        for plugin in plugins {
            kernel.register_plugin(plugin, Payload::empty()).await?;
        }
        sandbox_cf::seed_boat_secret(&kernel, &self.env).await;
        sandbox_cf::sync_from_pool_if_needed(&kernel, &self.env, object_name).await;
        kernel_control_cf::apply_persisted_disabled(&kernel).await;
        tracing::debug!("cloud kernel booted");
        Ok(kernel)
    }

    async fn kernel(&self, object_name: &str) -> Result<Kernel, KernelError> {
        self.load_kernel(object_name, false).await
    }

    async fn load_kernel(&self, object_name: &str, restoring: bool) -> Result<Kernel, KernelError> {
        let mut slot = self.kernel.lock().await;
        if let Some(kernel) = slot.as_ref() {
            return Ok(kernel.clone());
        }
        let kernel = self.boot_kernel(object_name, restoring).await?;
        *slot = Some(kernel.clone());
        Ok(kernel)
    }

    fn status(&self, kernel: &Kernel) -> Result<Response, KernelError> {
        let mut value = serde_json::to_value(kernel.status()).map_err(json_failure)?;
        value["release"] = release();
        json_response(&value, 200)
    }

    async fn call_service(
        &self,
        kernel: &Kernel,
        path: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let Some((service, method)) = split_service_path(path) else {
            return json_response(&json!({ "error": "invalid_service_path" }), 400);
        };
        let input = body_payload(req).await?;
        payload_response(kernel.call_service(service, method, input).await?)
    }

    async fn run_turn(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let mut turn: RunTurnReq = read_json(req).await?;
        turn.session_id = session_id.to_owned();
        let _guard = self.hub.begin_turn(session_id);
        let output = kernel
            .call_service(services::LOOP, "run_turn", Payload::json(&turn)?)
            .await?;
        payload_response(output)
    }

    async fn stream_loop_call(
        &self,
        kernel: &Kernel,
        session_id: &str,
        method: &'static str,
        payload: Result<Payload, KernelError>,
    ) -> Result<Response, KernelError> {
        let (sink_id, tx, rx) = self.hub.open(session_id);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        spawn_sse_keepalive(tx.clone(), stop_rx);
        let kernel = kernel.clone();
        let hub = self.hub.clone();
        let sid = session_id.to_owned();
        self.state.wait_until(async move {
            let _guard = hub.begin_turn(&sid);
            let frame = run_loop_frame(&kernel, method, payload).await;
            let _ = tx.unbounded_send(Ok(sse_frame(&frame)));
            hub.close(sink_id);
            let _ = stop_tx.send(());
            drop(tx);
        });
        let mut response = Response::from_stream(rx).map_err(worker_failure)?;
        response
            .headers_mut()
            .set("content-type", "text/event-stream; charset=utf-8")
            .map_err(worker_failure)?;
        response
            .headers_mut()
            .set("cache-control", "no-cache")
            .map_err(worker_failure)?;
        Ok(response)
    }

    async fn run_turn_stream(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let mut turn: RunTurnReq = read_json(req).await?;
        turn.session_id = session_id.to_owned();
        self.stream_loop_call(kernel, session_id, "run_turn", Payload::json(&turn))
            .await
    }

    async fn resume_stream(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let mut resume: ResumeReq = read_json(req).await?;
        resume.session_id = session_id.to_owned();
        self.stream_loop_call(kernel, session_id, "resume", Payload::json(&resume))
            .await
    }

    async fn resume(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let mut resume: ResumeReq = read_json(req).await?;
        resume.session_id = session_id.to_owned();
        let _guard = self.hub.begin_turn(session_id);
        let output = kernel
            .call_service(services::LOOP, "resume", Payload::json(&resume)?)
            .await?;
        payload_response(output)
    }

    async fn turn_status(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let req = TurnStatusReq {
            session_id: session_id.to_owned(),
        };
        let mut status = kernel
            .call_service(services::LOOP, "turn_status", Payload::json(&req)?)
            .await
            .ok()
            .and_then(|out| out.parse_json::<TurnStatusRes>().ok())
            .unwrap_or_else(|| TurnStatusRes {
                session_id: session_id.to_owned(),
                ..TurnStatusRes::default()
            });
        if status.running && !self.hub.is_turn_active(session_id) {
            clear_stale_loop_status(kernel, session_id).await;
            status.running = false;
            status.detail = None;
        }
        json_response(&status, 200)
    }

    async fn get_events(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &Request,
    ) -> Result<Response, KernelError> {
        let url = req.url().map_err(worker_failure)?;
        let events = GetEventsReq {
            session_id: session_id.to_owned(),
            after_seq: query_u64(&url, "after_seq"),
            limit: query_usize(&url, "limit"),
        };
        let output = kernel
            .call_service(services::SESSION, "get_events", Payload::json(&events)?)
            .await?;
        payload_response(output)
    }

    async fn sync_workspace(
        &self,
        _kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let body: serde_json::Value = read_json(req).await?;
        let mut files = std::collections::BTreeMap::new();
        if let Some(map) = body.get("files").and_then(Value::as_object) {
            for (path, content) in map {
                if let Some(text) = content.as_str() {
                    files.insert(path.clone(), text.to_owned());
                }
            }
        }
        let sql = self.state.storage().sql();
        let count = workspace_cache_cf::write_vfs_batch(&sql, session_id, &files)?;
        json_response(&json!({ "synced": count }), 200)
    }

    async fn restore_workspace_cache(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let body: Value = read_json(req).await?;
        let key = body
            .get("cache_key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let sql = self.state.storage().sql();
        let hit =
            workspace_cache_cf::restore_cache(&self.env, &sql, kernel, session_id, key).await?;
        json_response(&json!({ "hit": hit }), 200)
    }

    async fn save_workspace_cache(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let body: Value = read_json(req).await?;
        let key = body
            .get("cache_key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if key.trim().is_empty() {
            return json_response(&json!({ "saved": false }), 200);
        }
        let env = self.env.clone();
        let kernel = kernel.clone();
        let sid = session_id.to_owned();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = workspace_cache_cf::save_cache(&env, &kernel, &sid, &key).await;
        });
        json_response(&json!({ "saved": true }), 200)
    }

    async fn set_hydration(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let hydration: RepoHydration = read_json(req).await?;
        let payload = json!({
            "session_id": session_id,
            "hydration": hydration,
        });
        let _ = kernel
            .call_service(
                services::WORKSPACE,
                "set_hydration",
                Payload::json(&payload)?,
            )
            .await?;
        json_response(&json!({ "ok": true }), 200)
    }

    async fn compute_status(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let req = SandboxSessionReq {
            session_id: session_id.to_owned(),
        };
        if let Ok(out) = kernel
            .call_service(services::SANDBOXES, "compute_status", Payload::json(&req)?)
            .await
            && let Ok(status) = out.parse_json::<nacho_contracts::runtime::ComputeStatus>()
            && status.state != ComputeState::None
        {
            return json_response(&status, 200);
        }
        let status = container_cf::status(&self.env, session_id).await;
        json_response(&status, 200)
    }

    async fn compute_sleep(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let req = SandboxSessionReq {
            session_id: session_id.to_owned(),
        };
        if let Ok(out) = kernel
            .call_service(services::SANDBOXES, "sleep_compute", Payload::json(&req)?)
            .await
        {
            return payload_response(out);
        }
        match container_cf::sleep(&self.env, session_id).await {
            Ok(status) => json_response(&status, 200),
            Err(err) => json_response(&json!({ "error": err }), 400),
        }
    }

    async fn remote_changes(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let req = SandboxSessionReq {
            session_id: session_id.to_owned(),
        };
        if let Ok(out) = kernel
            .call_service(services::SANDBOXES, "remote_changes", Payload::json(&req)?)
            .await
            && let Ok(val) = out.parse_json::<Value>()
            && !val.is_null()
        {
            return json_response(&val, 200);
        }
        if let Ok(Some(container_changes)) = container_cf::fetch_changes(&self.env, session_id).await
        {
            return json_response(&container_changes, 200);
        }
        let snapshot_req = SnapshotReq {
            session_id: session_id.to_owned(),
        };
        let out = kernel
            .call_service(
                services::WORKSPACE,
                "snapshot",
                Payload::json(&snapshot_req)?,
            )
            .await?;
        let snap: SnapshotRes = out.parse_json()?;
        json_response(
            &json!({
                "source": "isolate_vfs",
                "files": snap.files,
                "deleted_files": [],
                "status": {
                    "is_repo": false,
                    "branch": null,
                    "files": [],
                    "total_additions": 0,
                    "total_deletions": 0
                },
                "diffs": {}
            }),
            200,
        )
    }

    async fn get_workspace(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let snapshot = SnapshotReq {
            session_id: session_id.to_owned(),
        };
        let output = kernel
            .call_service(
                services::WORKSPACE,
                "snapshot",
                Payload::json(&snapshot)?,
            )
            .await?;
        payload_response(output)
    }

    async fn ui_snapshot(&self, kernel: &Kernel) -> Result<Response, KernelError> {
        let output = kernel
            .call_service(services::UI, "get_snapshot", Payload::empty())
            .await?;
        payload_response(output)
    }

    async fn ui_action(
        &self,
        kernel: &Kernel,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let input = body_payload(req).await?;
        let output = kernel
            .call_service(services::UI, "dispatch_action", input)
            .await?;
        payload_response(output)
    }

    async fn dispatch_ui(&self, path: &str, req: &mut Request) -> Result<Response, KernelError> {
        let kernel = self.kernel(UI_OBJECT).await?;
        match (req.method().as_ref(), path) {
            ("GET", "/ui") => self.ui_snapshot(&kernel).await,
            ("POST", "/ui/action") => self.ui_action(&kernel, req).await,
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }

    async fn dispatch(&self, req: &mut Request) -> Result<Response, KernelError> {
        let path = req.path();
        if path == alarm::INTERNAL_PATH && req.method().as_ref() == "POST" {
            let cmd = read_json(req).await?;
            return json_response(&self.alarms.apply(cmd).await?, 200);
        }
        if is_ui_path(&path) {
            return self.dispatch_ui(&path, req).await;
        }
        let Some((session_id, endpoint)) = split_session_path(&path) else {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        };
        let kernel = self.kernel(session_id).await?;
        self.dispatch_session(&kernel, session_id, endpoint, req)
            .await
    }

    async fn handle_mcp(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        if !mcp_cf::authorize_mcp(req, &self.env, kernel, session_id).await {
            return json_response(&json!({ "error": "unauthorized" }), 401);
        }
        let body: Value = read_json(req).await?;
        mcp_cf::handle_mcp(kernel, session_id, body).await
    }

    async fn dispatch_session(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        match req.method().as_ref() {
            "GET" => self.dispatch_session_get(kernel, session_id, endpoint, req).await,
            "POST" => self.dispatch_session_post(kernel, session_id, endpoint, req).await,
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }

    async fn dispatch_session_get(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &Request,
    ) -> Result<Response, KernelError> {
        match endpoint {
            "status" => self.status(kernel),
            "turn/status" => self.turn_status(kernel, session_id).await,
            "events" => self.get_events(kernel, session_id, req).await,
            "workspace" => self.get_workspace(kernel, session_id).await,
            "compute/status" => self.compute_status(kernel, session_id).await,
            "changes" => self.remote_changes(kernel, session_id).await,
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }

    async fn dispatch_session_post(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        match endpoint {
            "turn" => self.run_turn(kernel, session_id, req).await,
            "turn/stream" => self.run_turn_stream(kernel, session_id, req).await,
            "resume" => self.resume(kernel, session_id, req).await,
            "resume/stream" => self.resume_stream(kernel, session_id, req).await,
            "workspace" => self.sync_workspace(kernel, session_id, req).await,
            "workspace/restore-cache" => self.restore_workspace_cache(kernel, session_id, req).await,
            "workspace/save-cache" => self.save_workspace_cache(kernel, session_id, req).await,
            "hydrate" => self.set_hydration(kernel, session_id, req).await,
            "compute/sleep" => self.compute_sleep(kernel, session_id).await,
            "mcp" => self.handle_mcp(kernel, session_id, req).await,
            service_path if service_path.starts_with("service/") => {
                self.call_service(kernel, service_path, req).await
            }
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }
}

impl DurableObject for NachoSessionDo {
    fn new(state: State, env: Env) -> Self {
        Self {
            kernel: Mutex::new(None),
            alarms: Arc::new(alarm::Owner::new(&state, &env)),
            hub: StreamHub::default(),
            state,
            env,
        }
    }

    async fn alarm(&self) -> worker::Result<Response> {
        let timers = self.alarms.fire().await.map_err(|e| worker::Error::RustError(e.to_string()))?;
        if !timers.is_empty() {
            let kernel = self.load_kernel(sandbox_cf::SANDBOX_POOL_OBJECT, true).await
                .map_err(|e| worker::Error::RustError(e.to_string()))?;
            self.state.wait_until(async move {
                for timer in timers {
                    let active = kernel.status().plugins.into_iter().any(|plugin| {
                        plugin.id == timer.owner_plugin_id && plugin.state == nacho_kernel::PluginState::Active
                    });
                    if active && let Ok(data) = Payload::json(&timer.payload) {
                        let _ = kernel.emit(&timer.topic, data).await;
                    }
                }
            });
        }
        Response::empty()
    }

    async fn fetch(&self, mut req: Request) -> worker::Result<Response> {
        match self.dispatch(&mut req).await {
            Ok(response) => Ok(response),
            Err(error) => error_response(&error),
        }
    }
}

async fn run_loop_frame(
    kernel: &Kernel,
    method: &'static str,
    payload: Result<Payload, KernelError>,
) -> Value {
    match payload {
        Ok(input) => match kernel.call_service(services::LOOP, method, input).await {
            Ok(out) => match out.parse_json::<Value>() {
                Ok(val) => json!({ "type": "done", "turn": val }),
                Err(err) => json!({ "type": "error", "message": err.to_string() }),
            },
            Err(err) => json!({ "type": "error", "message": err.to_string() }),
        },
        Err(err) => json!({ "type": "error", "message": err.to_string() }),
    }
}

fn spawn_sse_keepalive(
    tx: futures_channel::mpsc::UnboundedSender<stream_cf::SseChunk>,
    mut stop_rx: oneshot::Receiver<()>,
) {
    wasm_bindgen_futures::spawn_local(async move {
        loop {
            let delay = worker::Delay::from(Duration::from_secs(SSE_KEEPALIVE_SECS));
            pin_mut!(delay);
            match select(&mut stop_rx, delay).await {
                Either::Left(_) => break,
                Either::Right(_) => {
                    if tx.unbounded_send(Ok(b": keepalive\n\n".to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

async fn clear_stale_loop_status(kernel: &Kernel, session_id: &str) {
    let req = KvPutReq {
        namespace: "loop_status".to_owned(),
        key: session_id.to_owned(),
        value: json!({
            "running": false,
            "step": 0,
            "detail": Value::Null,
        }),
    };
    if let Ok(payload) = Payload::json(&req) {
        let _ = kernel
            .call_service(services::STORAGE, "kv_put", payload)
            .await;
    }
}