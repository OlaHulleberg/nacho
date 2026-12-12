use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nacho_contracts::runtime::{ComputeSessionReq, RemoteGitDiffReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

use crate::api;
use crate::cache::RemoteCache;
use crate::host::{Host, HostError, HostFuture};
use crate::login_proc::LoginManager;
use crate::manifest::{CLEAR_UPDATE_NOTICE_TOPIC, ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::provision::REQUIRED_WORKER_API;
use crate::update;

pub struct RuntimeCloudflareNativePlugin {
    ctx: Mutex<Option<Context>>,
    cache: RemoteCache,
    login: LoginManager,
    update_lock: Arc<tokio::sync::Mutex<()>>,
    updating: Arc<AtomicBool>,
}

impl RuntimeCloudflareNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            cache: RemoteCache::default(),
            login: LoginManager::default(),
            update_lock: Arc::new(tokio::sync::Mutex::new(())),
            updating: Arc::new(AtomicBool::new(false)),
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
            let _ = ctx.subscribe(CLEAR_UPDATE_NOTICE_TOPIC)?;
            let host = ContextHost { ctx: ctx.clone() };
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx.clone());
            api::mount(&host).await.map_err(kernel_error)?;
            self.spawn_startup_update_if_needed(ctx).await;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.login.shutdown();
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
            if service == SERVICE
                && let Some(login_out) = self.try_login_action(ctx.clone(), method, &value).await?
            {
                return Ok(login_out);
            }
            if service == SERVICE && method == "run_turn" {
                self.wait_for_active_update(&ctx, &value).await;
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

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        _data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let topic = topic.to_owned();
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            api::handle_event(&host, &topic)
                .await
                .map_err(kernel_error)
        })
    }
}

impl RuntimeCloudflareNativePlugin {
    async fn try_login_action(
        &self,
        ctx: Context,
        method: &str,
        value: &Value,
    ) -> Result<Option<Payload>, KernelError> {
        let (action, payload) = if method == "ui_action" {
            let req: UiActionReq = serde_json::from_value(value.clone())
                .map_err(|e| KernelError::Serialization(e.to_string()))?;
            (req.action_id, req.payload)
        } else {
            (method.to_owned(), value.clone())
        };
        if action == "sign_out" {
            self.login.shutdown_and_wait().await;
            return Ok(None);
        }
        let res = match action.as_str() {
            "sign_in" | "confirm_deploy" => self.login.start(ctx).await,
            "submit_auth_callback" => self.login.submit_callback(ctx, payload).await,
            "cancel_auth" => self.login.cancel(ctx).await,
            "update_worker" => self.start_background_update(ctx).await,
            _ => return Ok(None),
        };
        let out = res.map_err(kernel_error)?;
        Ok(Some(Payload::json(&out)?))
    }

    async fn spawn_startup_update_if_needed(&self, ctx: Context) {
        let host = ContextHost::new(ctx.clone());
        let Ok(config) = api::load_config(&host).await else {
            return;
        };
        if config.worker_api >= REQUIRED_WORKER_API {
            return;
        }
        if self.updating.swap(true, Ordering::AcqRel) {
            return;
        }
        let lock = Arc::clone(&self.update_lock);
        let flag = Arc::clone(&self.updating);
        tokio::spawn(async move {
            let _guard = lock.lock().await;
            let bg_host = ContextHost::new(ctx);
            let _ = update::ensure_worker_current(&bg_host, config, None).await;
            flag.store(false, Ordering::Release);
        });
    }

    async fn start_background_update(&self, ctx: Context) -> Result<UiActionRes, HostError> {
        if self.updating.swap(true, Ordering::AcqRel) {
            return Ok(UiActionRes {
                ok: true,
                message: Some("Cloudflare Worker update already in progress.".to_owned()),
                data: json!({ "updating": true }),
            });
        }
        let host = ContextHost::new(ctx.clone());
        update::mark_updating(&host).await;
        if let Err(err) = api::set_setup_phase(&host, "Updating Cloudflare Worker...").await {
            self.updating.store(false, Ordering::Release);
            return Err(err);
        }
        let lock = Arc::clone(&self.update_lock);
        let flag = Arc::clone(&self.updating);
        tokio::spawn(async move {
            let _guard = lock.lock().await;
            let bg_host = ContextHost::new(ctx);
            let _ = update::run_update_worker(&bg_host).await;
            flag.store(false, Ordering::Release);
        });
        Ok(UiActionRes {
            ok: true,
            message: Some("Updating Cloudflare Worker...".to_owned()),
            data: json!({ "updating": true }),
        })
    }

    async fn wait_for_active_update(&self, ctx: &Context, value: &Value) {
        if !self.updating.load(Ordering::Acquire) {
            return;
        }
        if let Some(sid) = value.get("session_id").and_then(Value::as_str) {
            let host = ContextHost::new(ctx.clone());
            api::set_loop_phase(&host, sid, "Updating Cloud worker...").await;
        }
        let _guard = self.update_lock.lock().await;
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
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}