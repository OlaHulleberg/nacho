use nacho_contracts::sandbox::{
    RecordSandboxUsageReq, SandboxExecReq, SandboxExecRes, SandboxPoolSyncPayload,
    SandboxSessionReq, SandboxUsageDelta, SelectSandboxReq, SelectSandboxRes,
};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wasm_bindgen::JsValue;
use worker::{Env, Headers, Method, Request, RequestInit};

use crate::container_cf::{self, ExecContext};
use crate::stream_cf::StreamHub;

const PLUGIN_ID: &str = "nacho.cf.container-backend";
const VERSION: &str = "0.1.0";
const BACKEND_SERVICE: &str = "service.cf_container_backend";
const SESSION_BINDING: &str = "NACHO_SESSION";
const API_TOKEN_SECRET: &str = "NACHO_API_TOKEN";
const BOAT_KEY_SECRET: &str = "BOAT_API_KEY";
const BOAT_SERVICE: &str = "service.sandbox.boat";
pub(crate) const SANDBOX_POOL_OBJECT: &str = "sandbox-pool";
const MAX_FAILOVER_ATTEMPTS: usize = 4;

pub struct CfContainerBackendPlugin {
    env: Env,
    hub: StreamHub,
}

impl CfContainerBackendPlugin {
    pub fn new(env: Env, hub: StreamHub) -> Self {
        Self { env, hub }
    }

    async fn exec(&self, req: SandboxExecReq) -> Result<SandboxExecRes, KernelError> {
        if !container_cf::is_available(&self.env, &req.exec.session_id).await {
            return Err(KernelError::plugin(
                "sandbox_unavailable",
                "Cloudflare container binding is not available on this Worker.",
            ));
        }
        let start_ms = js_sys::Date::now();
        let exec_ctx = ExecContext {
            cwd: &req.cwd,
            env_vars: &req.env_vars,
            pending_deletes: &req.pending_deletes,
            synced_hashes: &req.synced_hashes,
        };
        let result = container_cf::exec_streaming(&self.env, &self.hub, &req.exec, &exec_ctx)
            .await
            .map_err(|err| KernelError::plugin("cf_container", err))?;
        let elapsed_secs = ((js_sys::Date::now() - start_ms).max(0.0) / 1000.0)
            .ceil()
            .max(1.0) as u64;
        let compute_status = Some(container_cf::status(&self.env, &req.exec.session_id).await);
        Ok(SandboxExecRes {
            result,
            provider_id: "cloudflare".to_owned(),
            usage: SandboxUsageDelta {
                active_seconds: elapsed_secs,
                ..SandboxUsageDelta::default()
            },
            compute_status,
        })
    }
}

async fn dispatch(
    plugin: &CfContainerBackendPlugin,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "is_available" => {
            let available = container_cf::has_container_binding(&plugin.env);
            let detail = if available {
                "Cloudflare Container binding attached"
            } else {
                "Worker deployed in isolate-only mode (no [[containers]] binding)"
            };
            Payload::json(&json!({ "available": available, "detail": detail }))
        }
        "exec" => {
            let req: SandboxExecReq = input.parse_json()?;
            Payload::json(&plugin.exec(req).await?)
        }
        "status" => {
            let req: SandboxSessionReq = input.parse_json()?;
            let status = container_cf::status(&plugin.env, &req.session_id).await;
            Payload::json(&status)
        }
        "sleep" => {
            let req: SandboxSessionReq = input.parse_json()?;
            let status = container_cf::sleep(&plugin.env, &req.session_id)
                .await
                .map_err(|err| KernelError::plugin("cf_container", err))?;
            Payload::json(&status)
        }
        "changes" => {
            let req: SandboxSessionReq = input.parse_json()?;
            let val = container_cf::fetch_changes(&plugin.env, &req.session_id)
                .await
                .map_err(|err| KernelError::plugin("cf_container", err))?;
            Payload::json(&val.unwrap_or(Value::Null))
        }
        other => Err(KernelError::plugin("unknown_method", other)),
    }
}

impl PluginInstance for CfContainerBackendPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![BACKEND_SERVICE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(BACKEND_SERVICE)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(dispatch(self, method, input))
    }
}

pub(crate) async fn seed_boat_secret(kernel: &Kernel, env: &Env) {
    let Ok(secret) = env.secret(BOAT_KEY_SECRET) else {
        return;
    };
    let key = secret.to_string();
    if key.trim().is_empty() {
        return;
    }
    let already = kernel
        .call_service(BOAT_SERVICE, "export_config", Payload::empty())
        .await
        .ok()
        .and_then(|p| p.parse_json::<Value>().ok())
        .is_some_and(|v| !v.is_null());
    if already {
        return;
    }
    if let Ok(payload) = Payload::json(&json!({ "api_key": key.trim() })) {
        let _ = kernel
            .call_service(BOAT_SERVICE, "import_config", payload)
            .await;
    }
}

pub(crate) async fn sync_from_pool(kernel: &Kernel, env: &Env) {
    let (sb_res, acp_res) = futures_util::future::join(
        pool_call::<_, SandboxPoolSyncPayload>(env, "export_sync", &Value::Null),
        pool_service_call::<_, Value>(env, services::ACP_REMOTE, "export_sync", &Value::Null),
    )
    .await;
    if let Ok(sync_payload) = sb_res
        && let Ok(payload) = Payload::json(&sync_payload)
    {
        let _ = kernel
            .call_service(services::SANDBOXES, "import_sync", payload)
            .await;
    }
    if let Ok(acp_payload) = acp_res
        && !acp_payload.is_null()
        && let Ok(payload) = Payload::json(&acp_payload)
    {
        let _ = kernel
            .call_service(services::ACP_REMOTE, "import_sync", payload)
            .await;
    }
}

pub(crate) async fn has_any_sandbox(ctx: &Context, env: &Env) -> bool {
    if let Ok(list) = pool_call::<_, Value>(env, "list", &Value::Null).await
        && list
            .get("providers")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|v| v.get("eligible").and_then(Value::as_bool) == Some(true))
            })
    {
        return true;
    }
    ctx.call_service(services::SANDBOXES, "list", Payload::empty())
        .await
        .ok()
        .and_then(|p| p.parse_json::<Value>().ok())
        .and_then(|v| {
            v.get("providers")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .any(|item| item.get("eligible").and_then(Value::as_bool) == Some(true))
                })
        })
        .unwrap_or(false)
}

pub(crate) async fn exec_via_pool(
    ctx: &Context,
    env: &Env,
    req: &SandboxExecReq,
) -> Result<SandboxExecRes, KernelError> {
    let mut excluded = Vec::new();
    let mut last_err = None;
    for _ in 0..MAX_FAILOVER_ATTEMPTS {
        let pick_req = SelectSandboxReq {
            session_id: req.exec.session_id.clone(),
            exclude_provider_ids: excluded.clone(),
            now_ms: req.now_ms,
        };
        let picked = match select_from_pool_or_local(ctx, env, &pick_req).await {
            Ok(picked) => picked,
            Err(err) => return Err(last_err.unwrap_or(err)),
        };
        let payload = Payload::json(req)?;
        match ctx
            .call_service(&picked.provider.service, "exec", payload)
            .await
        {
            Ok(out) => {
                let mut res: SandboxExecRes = out.parse_json()?;
                if res.provider_id.is_empty() {
                    res.provider_id = picked.provider.id.clone();
                }
                let record = RecordSandboxUsageReq {
                    provider_id: picked.provider.id.clone(),
                    delta: res.usage.clone(),
                    now_ms: req.now_ms,
                    period: None,
                };
                let _ = record_usage_pool_or_local(ctx, env, &record).await;
                return Ok(res);
            }
            Err(err) if is_failover_err(&err) => {
                excluded.push(picked.provider.id);
                last_err = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        KernelError::plugin("sandbox_unavailable", "all sandbox providers failed")
    }))
}

async fn select_from_pool_or_local(
    ctx: &Context,
    env: &Env,
    req: &SelectSandboxReq,
) -> Result<SelectSandboxRes, KernelError> {
    if let Ok(picked) = pool_call::<_, SelectSandboxRes>(env, "select", req).await {
        return Ok(picked);
    }
    let out = ctx
        .call_service(services::SANDBOXES, "select", Payload::json(req)?)
        .await?;
    out.parse_json()
}

async fn record_usage_pool_or_local(
    ctx: &Context,
    env: &Env,
    req: &RecordSandboxUsageReq,
) -> Result<(), KernelError> {
    let mut record = json!(req);
    if let Ok(id) = env
        .durable_object(SESSION_BINDING)
        .and_then(|ns| ns.unique_id().map(|id| id.to_string()))
    {
        record["operation_id"] = id.into();
    }
    if pool_call::<_, Value>(env, "record_usage", &record).await.is_ok() {
        return Ok(());
    }
    let _ = ctx
        .call_service(services::SANDBOXES, "record_usage", Payload::json(req)?)
        .await;
    Ok(())
}

fn is_failover_err(err: &KernelError) -> bool {
    match err {
        KernelError::ServiceNotFound(_) => true,
        KernelError::Plugin { code, .. } => matches!(
            code.as_str(),
            "sandbox_quota_exhausted"
                | "sandbox_rate_limited"
                | "sandbox_unavailable"
                | "sandbox_unconfigured"
                | "service_not_found"
        ),
        _ => false,
    }
}

pub(crate) async fn pool_call<Req, Res>(
    env: &Env,
    method: &str,
    input: &Req,
) -> Result<Res, String>
where
    Req: Serialize,
    Res: DeserializeOwned,
{
    pool_service_call(env, services::SANDBOXES, method, input).await
}

pub(crate) async fn pool_service_call<Req, Res>(
    env: &Env,
    service: &str,
    method: &str,
    input: &Req,
) -> Result<Res, String>
where
    Req: Serialize,
    Res: DeserializeOwned,
{
    let url = format!(
        "https://nacho.internal/sessions/{SANDBOX_POOL_OBJECT}/service/{service}/{method}"
    );
    pool_request(env, &url, input).await
}

pub(crate) async fn pool_request<Req: Serialize, Res: DeserializeOwned>(
    env: &Env,
    url: &str,
    input: &Req,
) -> Result<Res, String> {
    let ns = env
        .durable_object(SESSION_BINDING)
        .map_err(|e| e.to_string())?;
    let stub = ns
        .id_from_name(SANDBOX_POOL_OBJECT)
        .map_err(|e| e.to_string())?
        .get_stub()
        .map_err(|e| e.to_string())?;
    let body = serde_json::to_string(input).map_err(|e| e.to_string())?;
    let headers = Headers::new();
    let _ = headers.set("content-type", "application/json");
    if let Ok(secret) = env.secret(API_TOKEN_SECRET) {
        let token = secret.to_string();
        if !token.trim().is_empty() {
            let _ = headers.set("authorization", &format!("Bearer {token}"));
        }
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_headers(headers);
    init.with_body(Some(JsValue::from_str(&body)));
    let req = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let mut resp = stub
        .fetch_with_request(req)
        .await
        .map_err(|e| e.to_string())?;
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if resp.status_code() >= 400 {
        return Err(text);
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}
