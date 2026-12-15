use crate::host::Live;
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{AUTO_CHECK_TOPIC, ID, PROVIDES, REQUIRES, UI_SERVICE, VERSION};

#[derive(Clone, Copy)]
struct WasmHost<'a> {
    live: &'a Live,
    ctx: PluginCtx,
}

#[derive(Default)]
struct AppUpdaterPlugin {
    live: Live,
}

impl Host for WasmHost<'_> {
    fn live(&self) -> &Live {
        self.live
    }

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

impl NachoPlugin for AppUpdaterPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(UI_SERVICE)?;
        for topic in [
            AUTO_CHECK_TOPIC,
            crate::manifest::PERIODIC_TOPIC,
            crate::manifest::RETRY_TOPIC,
            crate::manifest::COMPONENTS_TOPIC,
            nacho_contracts::topics::AGENT_DONE,
        ] {
            let _ = ctx.subscribe(topic)?;
        }
        let _ = ctx.subscribe(nacho_contracts::topics::UPDATES_CHANGED)?;
        let host = WasmHost {
            live: &self.live,
            ctx,
        };
        poll_once(api::mount(&host))?.map_err(plugin_error)
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        poll_once(api::unmount(&WasmHost {
            ctx,
            live: &self.live,
        }))?
        .map_err(plugin_error)
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, payload: Payload) -> Result<(), PluginError> {
        let host = WasmHost {
            live: &self.live,
            ctx,
        };
        poll_once(api::handle_event(
            &host,
            topic,
            payload.parse_json().unwrap_or_default(),
        ))?
        .map_err(plugin_error)
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        let host = WasmHost {
            live: &self.live,
            ctx,
        };
        let input_val = response_json(&input).map_err(plugin_error)?;
        let output =
            poll_once(api::dispatch(&host, service, method, input_val))?.map_err(plugin_error)?;
        Payload::json(&output)
    }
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

nacho_sdk::export_plugin!(AppUpdaterPlugin);
