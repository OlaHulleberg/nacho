use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once};
use serde_json::Value;

use crate::api;
use crate::catalog::CatalogCache;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REFRESH_TOPIC, REQUIRES, SERVICE, VERSION};

#[derive(Clone, Copy)]
struct WasmHost<'a> {
    ctx: PluginCtx,
    cache: &'a CatalogCache,
}

#[derive(Default)]
struct CatalogModelsDevPlugin;

impl Host for WasmHost<'_> {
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

    fn cache(&self) -> &CatalogCache {
        self.cache
    }
}

impl NachoPlugin for CatalogModelsDevPlugin {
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
        let _ = ctx.subscribe(REFRESH_TOPIC)?;
        Ok(())
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        let host = WasmHost {
            ctx,
            cache: &CatalogCache::default(),
        };
        let _ = poll_once(api::unmount(&host))?;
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
        let host = WasmHost {
            ctx,
            cache: &CatalogCache::default(),
        };
        let output =
            poll_once(api::dispatch(&host, service, method, value))?.map_err(plugin_error)?;
        Payload::json(&output)
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let value = request_json(&data)?;
        let host = WasmHost {
            ctx,
            cache: &CatalogCache::default(),
        };
        poll_once(api::handle_event(&host, topic, value))?.map_err(plugin_error)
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

nacho_sdk::export_plugin!(CatalogModelsDevPlugin);
