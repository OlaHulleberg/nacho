use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{CLEAR_UPDATE_NOTICE_TOPIC, ID, PROVIDES, REQUIRES, SERVICE, VERSION};

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

#[derive(Default)]
struct RuntimeCloudflarePlugin;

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

impl NachoPlugin for RuntimeCloudflarePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(SERVICE)?;
        let _ = ctx.provide_service(crate::manifest::UPDATE_SERVICE)?;
        let _ = ctx.subscribe(CLEAR_UPDATE_NOTICE_TOPIC)?;
        let _ = ctx.subscribe(&crate::profile_sync::watch_topic())?;
        for topic in crate::profile_sync::TOPICS {
            let _ = ctx.subscribe(topic)?;
        }
        let _ = ctx.subscribe(crate::pool::updates::REFRESH)?;
        let host = WasmHost { ctx };
        poll_once(api::mount(&host))?.map_err(plugin_error)
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        let host = WasmHost { ctx };
        poll_once(api::unmount(&host))?.map_err(plugin_error)
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        let value = request_json(&input)?;
        let caller = ctx.current_caller();
        if method == "integration_settings" {
            api::authorize_proxy(caller.as_ref().and_then(|c| c.plugin_id()), method, &value)
                .map_err(plugin_error)?;
        }
        let host = WasmHost { ctx };
        let local_ui = api::local_ui(
            caller.is_some_and(|caller| caller.is_host()),
            &input.content_type,
        );
        let output = poll_once(api::dispatch(&host, service, method, value, local_ui))?
            .map_err(plugin_error)?;
        Payload::json(&output)
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let host = WasmHost { ctx };
        if topic == crate::pool::updates::REFRESH {
            return poll_once(crate::pool::updates::refresh(&host, data.parse_json()?))?
                .map_err(plugin_error);
        }
        poll_once(api::handle_event(&host, topic, request_json(&data)?))?.map_err(plugin_error)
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

nacho_sdk::export_plugin!(RuntimeCloudflarePlugin);
