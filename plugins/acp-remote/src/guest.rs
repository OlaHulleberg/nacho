use nacho_contracts::{services, topics};
use nacho_sdk::{
    InterceptOutcome, Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once,
};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{
    AUTO_VERSION_CHECK_TOPIC, CLEAR_UPDATE_NOTICE_TOPIC, ID, PROVIDES, REFRESH_CLOUD_LIST_TOPIC,
    REQUIRES, SYNC_STALE_STATUS_TOPIC, UI_SERVICE, VERSION,
};

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

#[derive(Default)]
struct AcpRemotePlugin;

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

impl NachoPlugin for AcpRemotePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(services::ACP_REMOTE)?;
        let _ = ctx.provide_service(UI_SERVICE)?;
        let _ = ctx.provide_service(crate::manifest::UPDATE_SERVICE)?;
        let _ = ctx.intercept(topics::AGENT_PRE_TURN, 100)?;
        let _ = ctx.subscribe(AUTO_VERSION_CHECK_TOPIC)?;
        let _ = ctx.subscribe(CLEAR_UPDATE_NOTICE_TOPIC)?;
        let _ = ctx.subscribe(REFRESH_CLOUD_LIST_TOPIC)?;
        let _ = ctx.subscribe(SYNC_STALE_STATUS_TOPIC)?;
        let _ = ctx.subscribe(topics::UI_UPDATED)?;
        let _ = ctx.intercept(topics::AGENT_CANCEL_REQUESTED, 100)?;
        let host = WasmHost { ctx };
        poll_once(api::mount(&host))?.map_err(plugin_error)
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

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let value = request_json(&data)?;
        let host = WasmHost { ctx };
        poll_once(api::handle_event(&host, topic, value))?.map_err(plugin_error)
    }

    fn on_intercept(
        &self,
        ctx: PluginCtx,
        topic: &str,
        data: Payload,
    ) -> Result<InterceptOutcome, PluginError> {
        if topic == topics::AGENT_CANCEL_REQUESTED
            && let Ok(value) = request_json(&data)
        {
            let _ = poll_once(api::forward_cancel(&WasmHost { ctx }, value));
        }
        if topic != topics::AGENT_PRE_TURN {
            return Ok(InterceptOutcome::Pass(data));
        }
        let value = request_json(&data)?;
        let updated = api::intercept_pre_turn(value).map_err(plugin_error)?;
        Ok(InterceptOutcome::Pass(Payload::json(&updated)?))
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

nacho_sdk::export_plugin!(AcpRemotePlugin);
