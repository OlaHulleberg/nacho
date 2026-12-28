use nacho_contracts::sandbox::{
    RecordSandboxUsageReq, SandboxExecReq, SandboxExecRes, SandboxSessionReq, SandboxUsageDelta,
    SelectSandboxReq, SelectSandboxRes,
};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wasm_bindgen::JsValue;
use worker::{Env, Headers, Method, Request, RequestInit};

use crate::container_cf::{self, ExecContext, GitExecContext};
use crate::stream_cf::StreamHub;

const PLUGIN_ID: &str = "nacho.cf.container-backend";
const VERSION: &str = "0.1.0";
const BACKEND_SERVICE: &str = "service.cf_container_backend";
const SESSION_BINDING: &str = "NACHO_SESSION";
pub(crate) const SANDBOX_POOL_OBJECT: &str = "sandbox-pool";
const MAX_FAILOVER_ATTEMPTS: usize = 4;

pub struct CfContainerBackendPlugin {
    broker: crate::workspace_broker::Store,
    gates: crate::exec_cf::SessionGates,
    env: Env,
    hub: StreamHub,
    ctx: std::sync::Mutex<Option<Context>>,
}

impl CfContainerBackendPlugin {
    pub fn new(
        state: &worker::State,
        env: Env,
        hub: StreamHub,
        gates: crate::exec_cf::SessionGates,
    ) -> Self {
        Self {
            broker: crate::workspace_broker::Store::new(state.storage())
                .with_owner(state.id().to_string()),
            gates,
            env,
            hub,
            ctx: std::sync::Mutex::new(None),
        }
    }

    fn mounted_ctx(&self) -> Option<Context> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn exec(&self, req: SandboxExecReq) -> Result<SandboxExecRes, KernelError> {
        if !container_cf::is_available(&self.env, &req.exec.session_id).await {
            return Err(KernelError::plugin(
                "sandbox_unavailable",
                "Cloudflare container binding is not available on this Worker.",
            ));
        }
        let start_ms = js_sys::Date::now();
        let ctx = self.mounted_ctx();
        let handle = req.git_handle.as_deref().or(req.exec.git_handle.as_deref());
        let git = ctx.as_ref().map(|ctx| GitExecContext {
            ctx,
            session_id: &req.exec.session_id,
            logical_session_id: req.exec.logical_session_id.as_deref(),
            invocation: req.exec.invocation.as_ref(),
            handle,
        });
        let exec_ctx = ExecContext {
            broker: &self.broker,
            gates: &self.gates,
            cwd: &req.cwd,
            env_vars: &req.env_vars,
            git,
        };
        let result = container_cf::exec_streaming(
            &self.env,
            &self.hub,
            &req.exec,
            &exec_ctx,
            req.exec
                .logical_session_id
                .as_deref()
                .unwrap_or(&req.exec.session_id),
        )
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
        "read_bytes" => {
            let data = container_cf::read_bytes(&plugin.env, &input.parse_json()?)
                .await
                .map_err(|err| KernelError::plugin("cf_container", err))?;
            Payload::json(&data)
        }
        "changes" => Payload::json(&Value::Null),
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
            *self
                .ctx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ctx);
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

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.ctx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            Ok(())
        })
    }
}

pub(crate) async fn has_any_sandbox(env: &Env) -> bool {
    pool_call::<_, Value>(env, "list", &Value::Null)
        .await
        .ok()
        .and_then(|v| {
            v["providers"]
                .as_array()
                .map(|items| items.iter().any(|p| p["eligible"] == true))
        })
        .unwrap_or(false)
}

pub(crate) async fn exec_via_pool(
    ctx: &Context,
    env: &Env,
    req: &SandboxExecReq,
    router: &crate::exec_cf::CfExecRouterPlugin,
) -> Result<SandboxExecRes, KernelError> {
    let mut excluded = Vec::new();
    let mut last_err = None;
    for _ in 0..MAX_FAILOVER_ATTEMPTS {
        let pick_req = SelectSandboxReq {
            session_id: req.exec.session_id.clone(),
            exclude_provider_ids: excluded.clone(),
            now_ms: req.now_ms,
        };
        let picked = match pool_call::<_, SelectSandboxRes>(env, "select", &pick_req)
            .await
            .map_err(pool_error)
        {
            Ok(picked) => picked,
            Err(err) => return Err(last_err.unwrap_or(err)),
        };
        match run_pick(router, ctx, env, req, &picked.provider).await {
            Ok(mut res) => {
                if res.provider_id.is_empty() {
                    res.provider_id = picked.provider.id.clone();
                }
                let record = RecordSandboxUsageReq {
                    provider_id: picked.provider.id.clone(),
                    delta: res.usage.clone(),
                    now_ms: req.now_ms,
                    period: None,
                };
                record_usage(env, &record).await?;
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

async fn run_pick(
    router: &crate::exec_cf::CfExecRouterPlugin,
    ctx: &Context,
    env: &Env,
    req: &SandboxExecReq,
    provider: &nacho_contracts::sandbox::SandboxProvider,
) -> Result<SandboxExecRes, KernelError> {
    let _command = if provider.id == "boat" {
        Some(router.gates().execution(&req.exec.session_id).await)
    } else {
        None
    };
    let mut dispatch_req = req.clone();
    if provider.id == "boat" {
        let _gate = router.lock_session(&req.exec.session_id).await;
        dispatch_req.exec.workspace_epoch = None;
        crate::workspace_broker::prepare_boat(env, &router.broker, ctx, &mut dispatch_req.exec)
            .await?;
    }
    let minted = prepare_access(router, &mut dispatch_req).await;
    let output = ctx
        .call_service(&provider.service, "exec", Payload::json(&dispatch_req)?)
        .await;
    let pending = match minted.as_deref() {
        Some(handle) => router.finish_git_handle(handle).await,
        None => None,
    };
    let mut res: SandboxExecRes = output
        .map_err(|e| dispatch_error(e, &provider.service))?
        .parse_json()?;
    if minted.is_some() {
        res.result.pending = pending;
    }
    if provider.id == "boat" {
        let _gate = router.lock_session(&req.exec.session_id).await;
        crate::workspace_broker::record_boat(
            &router.broker,
            ctx,
            &req.exec.session_id,
            &mut res.result,
        )
        .await
        .map_err(|e| KernelError::plugin("workspace_owner", e))?;
    }
    Ok(res)
}

async fn prepare_access(
    router: &crate::exec_cf::CfExecRouterPlugin,
    dispatch_req: &mut SandboxExecReq,
) -> Option<String> {
    let logical_id = dispatch_req
        .exec
        .logical_session_id
        .clone()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| dispatch_req.exec.session_id.clone());
    let minted = if dispatch_req.git_handle.is_none() && dispatch_req.exec.git_handle.is_none() {
        router
            .mint_git_handle(
                &dispatch_req.exec,
                &logical_id,
                &dispatch_req.exec.session_id,
            )
            .await
    } else {
        None
    };
    if let Some(ref handle) = minted {
        dispatch_req.git_handle = Some(handle.clone());
        dispatch_req.exec.git_handle = Some(handle.clone());
    }
    minted
}

fn dispatch_error(error: KernelError, service: &str) -> KernelError {
    match error {
        KernelError::ServiceNotFound(ref name) if name == service => error,
        other => KernelError::plugin("sandbox_dispatch", other.to_string()),
    }
}

fn pool_error(message: String) -> KernelError {
    if serde_json::from_str::<Value>(&message)
        .is_ok_and(|v| v["code"] == "no_sandboxes" || v["error"] == "no_sandboxes")
    {
        return KernelError::plugin("no_sandboxes", message);
    }
    KernelError::plugin("pool_unavailable", message)
}

async fn record_usage(env: &Env, req: &RecordSandboxUsageReq) -> Result<(), KernelError> {
    let mut record = json!(req);
    let id = env
        .durable_object(SESSION_BINDING)
        .and_then(|ns| ns.unique_id().map(|id| id.to_string()))
        .map_err(crate::worker_app::worker_failure)?;
    record["operation_id"] = id.into();
    pool_call::<_, Value>(env, "record_usage", &record)
        .await
        .map_err(|err| KernelError::plugin("sandbox_usage", err))?;
    Ok(())
}

fn is_failover_err(err: &KernelError) -> bool {
    matches!(err, KernelError::ServiceNotFound(_))
}

pub(crate) async fn pool_call<Req, Res>(env: &Env, method: &str, input: &Req) -> Result<Res, String>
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
    let url =
        format!("https://nacho.internal/sessions/{SANDBOX_POOL_OBJECT}/service/{service}/{method}");
    pool_request(env, &url, input).await
}

pub(crate) async fn pool_request<Req: Serialize, Res: DeserializeOwned>(
    env: &Env,
    url: &str,
    input: &Req,
) -> Result<Res, String> {
    object_request(env, SANDBOX_POOL_OBJECT, url, input).await
}
pub(crate) async fn object_request<Req: Serialize, Res: DeserializeOwned>(
    env: &Env,
    name: &str,
    url: &str,
    input: &Req,
) -> Result<Res, String> {
    let ns = env
        .durable_object(SESSION_BINDING)
        .map_err(|e| e.to_string())?;
    let stub = ns
        .id_from_name(name)
        .map_err(|e| e.to_string())?
        .get_stub()
        .map_err(|e| e.to_string())?;
    let body = serde_json::to_string(input).map_err(|e| e.to_string())?;
    let headers = Headers::new();
    let _ = headers.set("content-type", "application/json");
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_headers(headers);
    init.with_body(Some(JsValue::from_str(&body)));
    let req = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let work = async {
        let mut resp = stub
            .fetch_with_request(req)
            .await
            .map_err(|e| e.to_string())?;
        let text = resp.text().await.map_err(|e| e.to_string())?;
        if resp.status_code() >= 400 {
            return Err(text);
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    };
    crate::deadline::within(900_000, work)
        .await
        .ok_or_else(|| "Pool request timed out".to_owned())?
}
