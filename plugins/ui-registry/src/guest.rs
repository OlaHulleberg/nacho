use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::ui::{UiClientContext, UiSnapshot, UiUpdateRes};
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once};
use serde_json::Value;

use crate::api;
use crate::cache::{CompletedBuild, RegistryCache};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::snapshot;
use crate::sync::{
    INVALIDATION_TOPICS, SyncCursor, SyncJournal, SyncOp, classify_event, load_journal,
    save_journal,
};

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

struct GuestState {
    cache: RegistryCache,
    cursor: SyncCursor,
}

impl Default for GuestState {
    fn default() -> Self {
        Self {
            cache: RegistryCache::new(),
            cursor: SyncCursor::default(),
        }
    }
}

#[derive(Default)]
struct UiRegistryPlugin {
    state: Mutex<GuestState>,
}

impl UiRegistryPlugin {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, GuestState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sync_from_storage(
        &self,
        host: &WasmHost,
        since_version: Option<u64>,
    ) -> Result<(), PluginError> {
        let journal = poll_once(load_journal(host))?;
        let floor = {
            let mut state = self.lock_state();
            let GuestState { cache, cursor } = &mut *state;
            match journal {
                Some(journal) => journal.apply_to(cache, cursor),
                None => cache.reset(),
            }
            cache.version_block_floor(since_version)
        };
        if let Some(floor) = floor {
            let block = crate::sync::reserve_version_block(floor)?;
            self.lock_state().cache.start_version_block(block)?;
        }
        Ok(())
    }

    fn record_op(&self, op: SyncOp) -> Result<(), PluginError> {
        let journal = crate::sync::append(&op)?;
        let mut state = self.lock_state();
        let GuestState { cache, cursor } = &mut *state;
        journal.apply_to(cache, cursor);
        Ok(())
    }

    fn build_cached_snapshot(
        &self,
        host: &WasmHost,
        include_surfaces: bool,
        client_context: Option<UiClientContext>,
    ) -> Result<UiSnapshot, PluginError> {
        let plan = self.lock_state().cache.plan_build(client_context);
        let meta = match plan.cached_meta {
            Some(meta) => meta,
            None => poll_once(snapshot::load_meta(host))?.map_err(plugin_error)?,
        };
        let mut providers = plan.cached_providers;
        let rendered = poll_once(snapshot::render_providers_incremental(
            host,
            &meta,
            &mut providers,
            plan.dirty_providers.as_ref(),
            (&plan.render_req, include_surfaces),
        ))?;
        let built = snapshot::assemble_snapshot(&meta, rendered, include_surfaces, plan.version);
        self.lock_state().cache.finish_build(CompletedBuild {
            version: plan.version,
            meta,
            rendered_providers: providers,
            snapshot: std::sync::Arc::new(built.clone()),
            bytes: None,
            include_surfaces,
        });
        Ok(built)
    }

    fn reset_journal(&self, host: &WasmHost) -> Result<(), PluginError> {
        let prev_epoch = poll_once(load_journal(host))?.map_or(0, |j| j.epoch);
        let journal = SyncJournal::reset(prev_epoch);
        {
            let mut state = self.lock_state();
            state.cache.reset();
            state.cursor = SyncCursor {
                epoch: journal.epoch,
                seq: journal.seq,
            };
        }
        poll_once(save_journal(host, &journal))?;
        Ok(())
    }

    fn serve_snapshot(&self, host: &WasmHost, input: &Payload) -> Result<Payload, PluginError> {
        let query = api::query(request_json(input)?).map_err(plugin_error)?;
        let include_surfaces = query.request.include_surfaces.unwrap_or(true);
        if query.request.bypass_cache {
            let built = poll_once(snapshot::build_with_options(
                host,
                include_surfaces,
                query.client_context,
                true,
            ))?
            .map_err(plugin_error)?;
            return Payload::json(&built);
        }
        self.sync_from_storage(host, None)?;
        if let Some(body) = self
            .lock_state()
            .cache
            .try_get_snapshot_bytes(include_surfaces, query.client_context.as_ref())
        {
            return Ok(Payload {
                content_type: Payload::JSON.to_owned(),
                body,
            });
        }
        let built = self.build_cached_snapshot(host, include_surfaces, query.client_context)?;
        Payload::json(&built)
    }

    fn serve_update(&self, host: &WasmHost, input: &Payload) -> Result<Payload, PluginError> {
        let query = api::query(request_json(input)?).map_err(plugin_error)?;
        let include_surfaces = query.request.include_surfaces.unwrap_or(false);
        self.sync_from_storage(host, query.request.since_version)?;
        if let Some(update) = self.lock_state().cache.try_get_update(
            query.request.since_version,
            include_surfaces,
            query.client_context.as_ref(),
        ) {
            return Payload::json(&update);
        }
        let built = self.build_cached_snapshot(host, include_surfaces, query.client_context)?;
        Payload::json(&UiUpdateRes::Snapshot {
            snapshot: Box::new(built),
        })
    }
}

impl Host for WasmHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx;
        Box::pin(async move {
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = ctx
                .call_service(service, method, payload)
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
        let ctx = self.ctx;
        Box::pin(async move {
            let payload = Payload {
                content_type: Payload::JSON.to_owned(),
                body: input,
            };
            ctx.call_service(service, method, payload)
                .map(|response| response.body)
                .map_err(host_error)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx;
        Box::pin(async move {
            let _ = ctx.emit_json(topic, &data).map_err(host_error)?;
            Ok(())
        })
    }

    fn log(&self, level: &str, message: &str) {
        self.ctx.log(level, message);
    }
}

impl NachoPlugin for UiRegistryPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(services::UI)?;
        for topic in INVALIDATION_TOPICS {
            let _ = ctx.subscribe(topic)?;
        }
        let host = WasmHost { ctx };
        self.reset_journal(&host)?;
        Ok(())
    }

    fn unmount(&self, _ctx: PluginCtx) -> Result<(), PluginError> {
        self.lock_state().cache.reset();
        Ok(())
    }

    fn on_event(&self, _ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let Some(op) = classify_event(topic, &data.body) else {
            return Ok(());
        };
        self.record_op(op)
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        let host = WasmHost { ctx };
        if service == services::UI && method == "get_snapshot" {
            return self.serve_snapshot(&host, &input);
        }
        if service == services::UI && method == "get_update" {
            return self.serve_update(&host, &input);
        }
        let value = request_json(&input)?;
        let outcome =
            poll_once(api::dispatch(&host, service, method, value))?.map_err(plugin_error)?;
        if service == services::UI && method != "dispatch_action" && outcome.changed {
            self.reset_journal(&host)?;
        }
        Payload::json(&outcome.value)
    }
}

fn request_json(payload: &Payload) -> Result<Value, PluginError> {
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

fn host_error(error: PluginError) -> HostError {
    HostError::new(error.code, error.message)
}

fn plugin_error(error: HostError) -> PluginError {
    PluginError::new(error.code, error.message)
}

nacho_sdk::export_plugin!(UiRegistryPlugin);
