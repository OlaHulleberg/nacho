mod selection;
mod workers;
use std::sync::{Arc, Mutex};

use nacho_contracts::runtime::{ComputeSessionReq, RemoteGitDiffReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

use crate::api;
use crate::cache::RemoteCache;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{CLEAR_UPDATE_NOTICE_TOPIC, ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::update;

pub struct RuntimeCloudflareNativePlugin {
    ctx: Mutex<Option<Context>>,
    cache: RemoteCache,
    sync_lock: Arc<tokio::sync::Mutex<()>>,
    workers: Mutex<Option<workers::Workers>>,
    gate: tokio::sync::watch::Receiver<bool>,
}

impl RuntimeCloudflareNativePlugin {
    pub fn new() -> Self {
        Self::with_start_gate(tokio::sync::watch::channel(true).1)
    }

    pub fn with_start_gate(gate: tokio::sync::watch::Receiver<bool>) -> Self {
        Self {
            gate,
            ctx: Mutex::new(None),
            cache: RemoteCache::default(),
            sync_lock: Default::default(),
            workers: Default::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_workers(host: Arc<impl Host + Send + 'static>) -> Self {
        let plugin = Self::new();
        *plugin.workers.lock().unwrap_or_else(|e| e.into_inner()) = Some(workers::Workers::start(
            host,
            plugin.sync_lock.clone(),
            plugin.gate.clone(),
        ));
        plugin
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
    fn independent_selection(&self) -> bool {
        true
    }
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
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../../sandbox-cloudflare/icon.svg"))
    }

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
            let _ = ctx.provide_service(crate::manifest::UPDATE_SERVICE)?;
            let _ = ctx.subscribe(CLEAR_UPDATE_NOTICE_TOPIC)?;
            let _ = ctx.subscribe(crate::profile_sync::watch_topic())?;
            for topic in crate::profile_sync::TOPICS {
                let _ = ctx.subscribe(topic)?;
            }
            let _ = ctx.subscribe(crate::pool::updates::REFRESH)?;
            let host = ContextHost { ctx: ctx.clone() };
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx.clone());
            let _sync = self.sync_lock.lock().await;
            api::mount(&host).await.map_err(kernel_error)?;
            *self.workers.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                workers::Workers::start(Arc::new(host), self.sync_lock.clone(), self.gate.clone()),
            );
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let workers = self
                .workers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(mut workers) = workers {
                workers.stop().await;
            }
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

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a nacho_kernel::Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let value = request_json(&input)?;
            api::authorize_proxy(caller.plugin_id(), method, &value).map_err(kernel_error)?;
            let action = if method == "ui_action" {
                value["action_id"].as_str().unwrap_or_default()
            } else {
                method
            };
            let _sync = if matches!(
                action,
                "sync_now"
                    | "show_pairing_qr"
                    | "revoke_device"
                    | "deploy_new_account"
                    | "enroll_existing_account"
                    | "confirm_deploy"
                    | "reconnect_existing"
                    | "sign_out"
                    | "adopt_device"
            ) {
                Some(self.sync_lock.lock().await)
            } else {
                None
            };
            if service == SERVICE
                && let Some(cached) = self.try_cached(ctx.clone(), method, &value).await?
            {
                return Ok(cached);
            }
            if service == SERVICE
                && let Some(update_out) =
                    self.try_update_action(ctx.clone(), method, &value).await?
            {
                return Ok(update_out);
            }
            let session_to_clear = session_for_invalidation(method, &value);
            let clear_all = matches!(method, "adopt_device" | "sign_out" | "sleep_all");
            let host = ContextHost { ctx };
            let caller = api::caller(caller.is_host(), &input.content_type);
            let output = api::dispatch(&host, service, method, value, caller)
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

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let workers = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = workers.as_ref() {
                w.route(topic, data)?;
            }
            Ok(())
        })
    }
}

impl RuntimeCloudflareNativePlugin {
    async fn try_update_action(
        &self,
        ctx: Context,
        method: &str,
        value: &Value,
    ) -> Result<Option<Payload>, KernelError> {
        let action = if method == "ui_action" {
            let req: UiActionReq = serde_json::from_value(value.clone())
                .map_err(|e| KernelError::Serialization(e.to_string()))?;
            req.action_id
        } else {
            method.to_owned()
        };
        if action != "update_worker" {
            return Ok(None);
        }
        let out = Self::start_background_update(ctx)
            .await
            .map_err(kernel_error)?;
        Ok(Some(Payload::json(&out)?))
    }

    async fn start_background_update(ctx: Context) -> Result<UiActionRes, HostError> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(nacho_kernel::dispatch::in_plugin_scope(ID, async move {
            let host = ContextHost::new(ctx);
            let mut reply = Some(sender);
            let deploy = update::run_with_start(&host, true, || {
                if let Some(sender) = reply.take() {
                    let _ = sender.send(Ok(UiActionRes {
                        ok: true,
                        message: Some("Updating Cloudflare Worker...".to_owned()),
                        data: json!({ "updating": true }),
                    }));
                }
            });
            let limit = std::time::Duration::from_millis(update::UPDATE_TIMEOUT_MS);
            let result = match tokio::time::timeout(limit, deploy).await {
                Ok(result) => result,
                Err(_) => {
                    update::mark_failed(&host, update::TIMEOUT_MESSAGE).await;
                    Err(HostError::new(
                        "cloudflare_timeout",
                        update::TIMEOUT_MESSAGE,
                    ))
                }
            };
            if let Some(sender) = reply {
                let _ = sender.send(result);
            }
        }));
        receiver.await.map_err(|_| {
            HostError::new(
                "cloudflare_update",
                "Worker update interrupted before startup.",
            )
        })?
    }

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
    match error {
        KernelError::Plugin { code, message } => HostError::new(code, message),
        other => HostError::new("kernel", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
