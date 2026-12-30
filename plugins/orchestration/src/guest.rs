use nacho_contracts::{services, topics};
use nacho_sdk::{InterceptOutcome, Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::tasks;

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

#[derive(Default)]
struct OrchestrationPlugin;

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

impl NachoPlugin for OrchestrationPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(services::ORCHESTRATION)?;
        let _ = ctx.intercept(topics::AGENT_MODEL_NOTICES, 0)?;
        let _ = ctx.subscribe(topics::AGENT_DONE)?;
        let _ = ctx.subscribe(tasks::timers::WAKE)?;
        let _ = ctx.subscribe(tasks::timers::RECONCILE)?;
        let _ = ctx.subscribe(topics::SESSION_EVENT)?;
        let host = WasmHost { ctx };
        poll_once(api::mount(&host))?.map_err(plugin_error)?;
        Ok(())
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        poll_once(api::unmount(&WasmHost { ctx }))?.map_err(plugin_error)
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        if !ctx
            .current_caller()
            .is_some_and(|c| api::authorized(c.plugin_id(), method))
        {
            return Err(PluginError::new("forbidden", "Unauthorized service caller"));
        }
        let value = request_json(&input)?;
        let host = WasmHost { ctx };
        let output =
            poll_once(api::dispatch(&host, service, method, value))?.map_err(plugin_error)?;
        Payload::json(&output)
    }

    fn on_intercept(
        &self,
        ctx: PluginCtx,
        topic: &str,
        data: Payload,
    ) -> Result<InterceptOutcome, PluginError> {
        if topic == topics::AGENT_MODEL_NOTICES
            && let Ok(input) = request_json(&data)
            && let Ok(value) = poll_once(crate::mailbox::add_notice(&WasmHost { ctx }, input))?
        {
            return Ok(InterceptOutcome::Pass(Payload::json(&value)?));
        }
        Ok(InterceptOutcome::Pass(data))
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        if !matches!(
            topic,
            topics::AGENT_DONE
                | topics::SESSION_EVENT
                | tasks::timers::WAKE
                | tasks::timers::RECONCILE
        ) {
            return Ok(());
        }
        let Ok(value) = request_json(&data) else {
            return Ok(());
        };
        let host = WasmHost { ctx };
        poll_once(async {
            if tasks::timers::handle(&host, topic, &value).await {
                return;
            }
            if topic == topics::SESSION_EVENT {
                tasks::ingest_session_event(&host, &value).await;
            } else if let Some(session_id) = value.get("session_id").and_then(Value::as_str) {
                tasks::sync_task_on_session_done(&host, session_id, &value).await;
                tasks::on_session_done(&host, session_id).await;
            }
        })?;
        Ok(())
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

nacho_sdk::export_plugin!(OrchestrationPlugin);
