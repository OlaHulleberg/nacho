use std::sync::{Arc, Mutex};

use nacho_contracts::services;
use nacho_contracts::ui::{UiClientContext, UiSnapshot, UiSurface, UiUpdateRes};
use nacho_kernel::{
    BoxFuture, Caller, Context, KernelError, Manifest, NativeInvoke, NativeValue, Payload,
    PluginInstance, ServiceOutput,
};
use serde_json::Value;

use crate::api;
use crate::cache::{CompletedBuild, RegistryCache};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::snapshot;
use crate::sync::{INVALIDATION_TOPICS, classify_event};

pub struct UiRegistryNativePlugin {
    ctx: Mutex<Option<Context>>,
    cache: Mutex<RegistryCache>,
}

impl UiRegistryNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            cache: Mutex::new(RegistryCache::new()),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "ui-registry plugin is not mounted"))
    }

    fn handle_event(&self, topic: &str, payload: &Payload) {
        let Some(op) = classify_event(topic, &payload.body) else {
            return;
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.apply_sync_op(&op);
    }

    async fn build_cached_snapshot_native(
        &self,
        host: &ContextHost,
        include_surfaces: bool,
        client_context: Option<UiClientContext>,
    ) -> Result<Arc<UiSnapshot>, KernelError> {
        let plan = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.plan_build(client_context)
        };
        let meta = match plan.cached_meta {
            Some(meta) => meta,
            None => snapshot::load_meta(host).await.map_err(kernel_error)?,
        };
        let mut providers = plan.cached_providers;
        let rendered = snapshot::render_providers_incremental(
            host,
            &meta,
            &mut providers,
            plan.dirty_providers.as_ref(),
            (&plan.render_req, include_surfaces),
        )
        .await;
        let built = Arc::new(snapshot::assemble_snapshot(
            &meta,
            rendered,
            include_surfaces,
            plan.version,
        ));
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.finish_build(CompletedBuild {
            version: plan.version,
            meta,
            rendered_providers: providers,
            snapshot: Arc::clone(&built),
            bytes: None,
            include_surfaces,
        });
        Ok(built)
    }

    async fn build_cached_snapshot_bytes(
        &self,
        host: &ContextHost,
        include_surfaces: bool,
        client_context: Option<UiClientContext>,
    ) -> Result<Vec<u8>, KernelError> {
        let plan = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.plan_build(client_context)
        };
        let meta = match plan.cached_meta {
            Some(meta) => meta,
            None => snapshot::load_meta(host).await.map_err(kernel_error)?,
        };
        let mut providers = plan.cached_providers;
        let rendered = snapshot::render_providers_incremental(
            host,
            &meta,
            &mut providers,
            plan.dirty_providers.as_ref(),
            (&plan.render_req, include_surfaces),
        )
        .await;
        let built = Arc::new(snapshot::assemble_snapshot(
            &meta,
            rendered,
            include_surfaces,
            plan.version,
        ));
        let serialized = serde_json::to_vec(built.as_ref())
            .map_err(|e| KernelError::Serialization(e.to_string()))?;
        let arc_bytes: Arc<[u8]> = Arc::from(serialized.as_slice());
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.finish_build(CompletedBuild {
            version: plan.version,
            meta,
            rendered_providers: providers,
            snapshot: built,
            bytes: Some(arc_bytes),
            include_surfaces,
        });
        Ok(serialized)
    }

    async fn serve_snapshot(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        let query = api::query(request_json(input)?).map_err(kernel_error)?;
        let include_surfaces = query.request.include_surfaces.unwrap_or(true);
        if query.request.bypass_cache {
            let built = snapshot::build_with_options(
                host,
                include_surfaces,
                query.client_context,
                true,
            )
            .await
            .map_err(kernel_error)?;
            return Payload::json(&built);
        }
        let hit = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.try_get_snapshot_bytes(include_surfaces, query.client_context.as_ref())
        };
        if let Some(body) = hit {
            return Ok(json_payload(body));
        }
        let body = self
            .build_cached_snapshot_bytes(host, include_surfaces, query.client_context)
            .await?;
        Ok(json_payload(body))
    }

    async fn serve_update(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        let query = api::query(request_json(input)?).map_err(kernel_error)?;
        let include_surfaces = query.request.include_surfaces.unwrap_or(false);
        let hit = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.try_get_update_bytes(
                query.request.since_version,
                include_surfaces,
                query.client_context.as_ref(),
            )
        };
        if let Some(body) = hit {
            return Ok(json_payload(body));
        }
        let raw = self
            .build_cached_snapshot_bytes(host, include_surfaces, query.client_context)
            .await?;
        let mut out = Vec::with_capacity(raw.len() + 32);
        out.extend_from_slice(br#"{"kind":"snapshot","snapshot":"#);
        out.extend_from_slice(&raw);
        out.push(b'}');
        Ok(json_payload(out))
    }

    fn try_serve_cached(
        &self,
        method: &str,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        if nacho_kernel::dispatch::is_staging() {
            return Err(input);
        }
        let query = match request_json(&input).and_then(|v| api::query(v).map_err(kernel_error)) {
            Ok(q) => q,
            Err(err) => return Ok(Err(err)),
        };
        if method == "get_snapshot" && query.request.bypass_cache {
            return Err(input);
        }
        let include_surfaces = query
            .request
            .include_surfaces
            .unwrap_or(method == "get_snapshot");
        let hit = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if method == "get_snapshot" {
                cache.try_get_snapshot_bytes(include_surfaces, query.client_context.as_ref())
            } else {
                cache.try_get_update_bytes(
                    query.request.since_version,
                    include_surfaces,
                    query.client_context.as_ref(),
                )
            }
        };
        match hit {
            Some(body) => Ok(Ok(json_payload(body))),
            None => Err(input),
        }
    }

    fn serve_native<'a>(&'a self, method: &'a str, input: Payload) -> NativeInvoke<'a> {
        if nacho_kernel::dispatch::is_staging() {
            return NativeInvoke::Unsupported(input);
        }
        let query = match request_json(&input).and_then(|v| api::query(v).map_err(kernel_error)) {
            Ok(q) => q,
            Err(err) => return NativeInvoke::Ready(Err(err)),
        };
        let include_surfaces = query
            .request
            .include_surfaces
            .unwrap_or(method == "get_snapshot");
        if method == "get_snapshot" && !query.request.bypass_cache {
            let hit = self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_get_snapshot(include_surfaces, query.client_context.as_ref());
            if let Some(snap) = hit {
                return NativeInvoke::Ready(Ok(snap as NativeValue));
            }
        } else if method == "get_update" {
            let hit = self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_get_update(
                    query.request.since_version,
                    include_surfaces,
                    query.client_context.as_ref(),
                );
            if let Some(update) = hit {
                return NativeInvoke::Ready(Ok(Arc::new(update) as NativeValue));
            }
        }
        let is_snapshot = method == "get_snapshot";
        NativeInvoke::Pending(Box::pin(self.serve_native_miss(
            is_snapshot,
            include_surfaces,
            query.request.bypass_cache,
            query.client_context,
        )))
    }

    async fn serve_native_miss(
        &self,
        is_snapshot: bool,
        include_surfaces: bool,
        bypass_cache: bool,
        client_context: Option<UiClientContext>,
    ) -> Result<NativeValue, KernelError> {
        let ctx = self.context()?;
        let host = ContextHost { ctx };
        if is_snapshot {
            let snap = if bypass_cache {
                Arc::new(
                    snapshot::build_with_options(&host, include_surfaces, client_context, true)
                        .await
                        .map_err(kernel_error)?,
                )
            } else {
                self.build_cached_snapshot_native(&host, include_surfaces, client_context)
                    .await?
            };
            return Ok(snap as NativeValue);
        }
        let snap = self
            .build_cached_snapshot_native(&host, include_surfaces, client_context)
            .await?;
        let update = UiUpdateRes::Snapshot {
            snapshot: Box::new((*snap).clone()),
        };
        Ok(Arc::new(update) as NativeValue)
    }
}

impl Default for UiRegistryNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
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

    fn call_bytes<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<Vec<u8>, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload {
                content_type: "application/json".to_owned(),
                body: input,
            };
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            Ok(response.body)
        })
    }

    fn call_surface<'a>(
        &'a self,
        service: &'a str,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<UiSurface, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload {
                content_type: "application/json".to_owned(),
                body: input,
            };
            match ctx
                .call_service_native(service, "render_ui", payload)
                .await
                .map_err(host_error)?
            {
                ServiceOutput::Native(val) => match val.downcast::<UiSurface>() {
                    Ok(arc) => Ok(Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())),
                    Err(_) => Err(HostError::new("deserialize", "unexpected native surface type")),
                },
                ServiceOutput::Payload(resp) => {
                    if resp.body.is_empty() {
                        serde_json::from_value(Value::Null)
                            .map_err(|error| HostError::new("deserialize", error.to_string()))
                    } else {
                        serde_json::from_slice(&resp.body)
                            .map_err(|error| HostError::new("deserialize", error.to_string()))
                    }
                }
            }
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

impl PluginInstance for UiRegistryNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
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
            let _ = ctx.provide_service(services::UI)?;
            for topic in INVALIDATION_TOPICS {
                let _ = ctx.subscribe(topic)?;
            }
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset();
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn try_on_event_sync(&self, topic: &str, payload: &Payload) -> bool {
        self.handle_event(topic, payload);
        true
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        self.handle_event(topic, &payload);
        Box::pin(async { Ok(()) })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = None;
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset();
            Ok(())
        })
    }

    fn invoke_native<'a>(
        &'a self,
        _caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> NativeInvoke<'a> {
        if service == services::UI && matches!(method, "get_snapshot" | "get_update") {
            return self.serve_native(method, input);
        }
        NativeInvoke::Unsupported(input)
    }

    fn try_invoke_sync(
        &self,
        _caller: &Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        if service == services::UI && matches!(method, "get_snapshot" | "get_update") {
            return self.try_serve_cached(method, input);
        }
        Err(input)
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            if nacho_kernel::dispatch::is_staging() {
                let value = request_json(&input)?;
                let outcome = api::dispatch(&host, service, method, value)
                    .await
                    .map_err(kernel_error)?;
                return Payload::json(&outcome.value);
            }
            if service == services::UI && method == "get_snapshot" {
                return self.serve_snapshot(&host, &input).await;
            }
            if service == services::UI && method == "get_update" {
                return self.serve_update(&host, &input).await;
            }
            let value = request_json(&input)?;
            let action_id = value["action_id"].as_str().map(str::to_owned);
            let skip_invalidation = method == "dispatch_action"
                && matches!(action_id.as_deref(), Some("download_file" | "load_older_history"));
            let outcome = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            if skip_invalidation
                || !outcome.changed
                || (method == "dispatch_action"
                    && outcome.value["ok"] == true
                    && outcome.value["data"]["changed"] == false)
            {
                return Payload::json(&outcome.value);
            }
            let refresh_meta = method != "dispatch_action";
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_domain_invalidation(refresh_meta);
            Payload::json(&outcome.value)
        })
    }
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

fn json_payload(body: Vec<u8>) -> Payload {
    Payload {
        content_type: "application/json".to_owned(),
        body,
    }
}
