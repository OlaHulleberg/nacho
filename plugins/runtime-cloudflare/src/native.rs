use std::sync::Mutex;

use nacho_contracts::runtime::{ComputeSessionReq, RemoteGitDiffReq};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::cache::RemoteCache;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};

pub struct RuntimeCloudflareNativePlugin {
    ctx: Mutex<Option<Context>>,
    cache: RemoteCache,
}

impl RuntimeCloudflareNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            cache: RemoteCache::default(),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| {
                KernelError::plugin("not_mounted", "runtime-cloudflare plugin is not mounted")
            })
    }
}

impl Default for RuntimeCloudflareNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct ContextHost {
    ctx: Context,
}

impl ContextHost {
    pub(crate) fn new(ctx: Context) -> Self {
        Self { ctx }
    }
}

impl Host for ContextHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            response_json(&response)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&data).map_err(host_error)?;
            let _ = ctx.emit(topic, payload).await.map_err(host_error)?;
            Ok(())
        })
    }
}

impl PluginInstance for RuntimeCloudflareNativePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let _ = ctx.provide_service(SERVICE)?;
            let host = ContextHost { ctx: ctx.clone() };
            api::mount(&host).await.map_err(kernel_error)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let ctx = self
                .ctx
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(ctx) = ctx {
                let host = ContextHost { ctx };
                let _ = api::unmount(&host).await;
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let value = request_json(&input)?;
            if service == SERVICE
                && let Some(cached) = self.try_cached(ctx.clone(), method, &value).await?
            {
                return Ok(cached);
            }
            let session_to_clear = session_for_invalidation(method, &value);
            let clear_all = method == "sign_out" || method == "sleep_all";
            let host = ContextHost { ctx };
            let output = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            if clear_all {
                self.cache.clear();
            } else if let Some(sid) = session_to_clear {
                self.cache.invalidate(&sid);
            }
            Payload::json(&output)
        })
    }
}

impl RuntimeCloudflareNativePlugin {
    async fn try_cached(
        &self,
        ctx: Context,
        method: &str,
        value: &Value,
    ) -> Result<Option<Payload>, KernelError> {
        match method {
            "compute_status" => {
                let req: ComputeSessionReq = serde_json::from_value(value.clone())
                    .map_err(|e| KernelError::Serialization(e.to_string()))?;
                let res = self
                    .cache
                    .compute_status(ctx, &req.session_id)
                    .await
                    .map_err(|msg| KernelError::plugin("cloudflare_cache", msg))?;
                Ok(Some(Payload::json(&res)?))
            }
            "remote_git_status" => {
                let req: ComputeSessionReq = serde_json::from_value(value.clone())
                    .map_err(|e| KernelError::Serialization(e.to_string()))?;
                let res = self
                    .cache
                    .remote_git_status(ctx, &req.session_id)
                    .await
                    .map_err(|msg| KernelError::plugin("cloudflare_cache", msg))?;
                Ok(Some(Payload::json(&res)?))
            }
            "remote_git_diff" => {
                let req: RemoteGitDiffReq = serde_json::from_value(value.clone())
                    .map_err(|e| KernelError::Serialization(e.to_string()))?;
                let res = self
                    .cache
                    .remote_git_diff(ctx, &req.session_id, req.path.as_deref())
                    .await
                    .map_err(|msg| KernelError::plugin("cloudflare_cache", msg))?;
                Ok(Some(Payload::json(&res)?))
            }
            _ => Ok(None),
        }
    }
}

fn session_for_invalidation(method: &str, value: &Value) -> Option<String> {
    if !matches!(
        method,
        "run_turn" | "resume" | "sleep_compute" | "pull_changes"
    ) {
        return None;
    }
    value
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn request_json(payload: &Payload) -> Result<Value, KernelError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json()
}

fn response_json(payload: &Payload) -> Result<Value, HostError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json().map_err(host_error)
}

fn host_error(error: KernelError) -> HostError {
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}