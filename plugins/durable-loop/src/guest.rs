use nacho_contracts::services;
use nacho_sdk::{
    InterceptOutcome, Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once,
};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::store;

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

#[derive(Default)]
struct DurableLoopPlugin;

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

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx;
        Box::pin(async move {
            let out = ctx.emit_json(topic, &data).map_err(host_error)?;
            response_json(&out)
        })
    }
}

impl NachoPlugin for DurableLoopPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let host = WasmHost { ctx };
        poll_once(store::reset_stale_running(&host))?;
        let _ = ctx.intercept(nacho_contracts::topics::AGENT_INPUT_DELIVERY, 0)?;
        let _ = ctx.subscribe(api::APPROVAL_RESUME_TOPIC);
        let _ = ctx.subscribe(api::FOLLOWUP_RESUME_TOPIC);
        let _ = ctx.subscribe(api::EXTERNAL_RECOVERY_TOPIC)?;
        let _ = ctx.provide_service(services::LOOP)?;
        poll_once(api::mount(&host))?.map_err(plugin_error)?;
        Ok(())
    }

    fn on_intercept(
        &self,
        ctx: PluginCtx,
        topic: &str,
        data: Payload,
    ) -> Result<InterceptOutcome, PluginError> {
        if topic == nacho_contracts::topics::AGENT_INPUT_DELIVERY {
            let input = data.parse_json()?;
            poll_once(crate::followups::steering::receive(
                &WasmHost { ctx },
                input,
            ))?
            .map_err(plugin_error)?;
        }
        Ok(InterceptOutcome::Pass(data))
    }

    fn on_event(
        &self,
        ctx: PluginCtx,
        topic: &str,
        data: Payload,
    ) -> Result<(), PluginError> {
        let value = request_json(&data)?;
        let host = WasmHost { ctx };
        poll_once(api::handle_event(&host, topic, value))?.map_err(plugin_error)?;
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
            poll_once(api::dispatch(&host, service, method, value))?.map_err(plugin_error)?;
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
    payload.parse_json().map_err(host_error)
}

fn host_error(error: PluginError) -> HostError {
    HostError::new(error.code, error.message)
}

fn plugin_error(error: HostError) -> PluginError {
    PluginError::new(error.code, error.message)
}

nacho_sdk::export_plugin!(DurableLoopPlugin);
