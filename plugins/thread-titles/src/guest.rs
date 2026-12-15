use std::sync::atomic::{AtomicU64, Ordering};

use nacho_contracts::topics;
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};
use serde_json::Value;

use crate::host::{Host, HostError, HostFuture, block_on};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::{activity, api};

const DEFERRED: &str = "thread_titles.generate";

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

#[derive(Default)]
struct ThreadTitlesPlugin {
    epoch: AtomicU64,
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

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx;
        Box::pin(async move {
            let _ = ctx.emit_json(topic, &data).map_err(host_error)?;
            Ok(())
        })
    }
}

impl NachoPlugin for ThreadTitlesPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        for service in PROVIDES {
            ctx.provide_service(service)?;
        }
        ctx.subscribe(topics::SESSION_EVENT)?;
        ctx.subscribe(activity::EXPIRE)?;
        ctx.subscribe(DEFERRED)?;
        let host = WasmHost { ctx };
        self.epoch
            .store(block_on(activity::reset(&host, None)), Ordering::Release);
        block_on(api::mount(&host));
        Ok(())
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        let host = WasmHost { ctx };
        block_on(activity::reset(
            &host,
            Some(self.epoch.load(Ordering::Acquire)),
        ));
        block_on(api::unmount(&host));
        Ok(())
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let host = WasmHost { ctx };
        if topic == activity::EXPIRE {
            block_on(data.parse_json::<activity::Operation>()?.expire(&host));
        } else if topic == topics::SESSION_EVENT
            && let Some(trigger) = api::trigger(&data.body)
        {
            let epoch = self.epoch.load(Ordering::Acquire);
            let request = serde_json::json!({
                "owner_plugin_id": ID, "delay_ms": 1, "topic": DEFERRED, "payload": [epoch, trigger]
            });
            let _ = block_on(host.call(nacho_contracts::services::TIMER, "schedule", request));
        } else if topic == DEFERRED
            && let Ok((epoch, trigger)) = data.parse_json::<(u64, api::Trigger)>()
            && epoch == self.epoch.load(Ordering::Acquire)
        {
            let _ = block_on(api::automatic(&host, trigger));
        }
        Ok(())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        let value = request_json(&input)?;
        let host = WasmHost { ctx };
        let output =
            block_on(api::dispatch(&host, service, method, value)).map_err(plugin_error)?;
        Payload::json(&output)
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
    payload
        .parse_json()
        .map_err(|error| HostError::new("invalid_response", error.message))
}

fn host_error(error: PluginError) -> HostError {
    HostError::new(error.code, error.message)
}

fn plugin_error(error: HostError) -> PluginError {
    PluginError::new(error.code, error.message)
}

nacho_sdk::export_plugin!(ThreadTitlesPlugin);
