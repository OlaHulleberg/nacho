use std::sync::Mutex;

use nacho_sdk::{Caller, CallerPolicy, Manifest, NachoPlugin, Payload, PluginCtx, PluginError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const OPEN_SERVICE: &str = "fixture.open";
const SCOPED_SERVICE: &str = "fixture.scoped";
const HOST_ONLY_SERVICE: &str = "fixture.host_only";

#[derive(Serialize)]
struct WhoamiRes {
    caller: Option<Caller>,
    mount_caller: Option<Caller>,
}

#[derive(Deserialize)]
struct ForwardReq {
    service: String,
    method: String,
    input: Value,
}

#[derive(Default)]
struct CallerIdentityFixture {
    mount_caller: Mutex<Option<Caller>>,
}

impl NachoPlugin for CallerIdentityFixture {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.wasm-caller".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![
                OPEN_SERVICE.to_owned(),
                SCOPED_SERVICE.to_owned(),
                HOST_ONLY_SERVICE.to_owned(),
            ],
            requires: Vec::new(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        *self.mount_caller.lock().unwrap_or_else(|e| e.into_inner()) = ctx.current_caller();
        let _ = ctx.provide_service(OPEN_SERVICE)?;
        let _ = ctx.provide_service_with_policy(
            SCOPED_SERVICE,
            &CallerPolicy::allow_plugins(["test.allowed-native"]),
        )?;
        let _ = ctx.provide_service_with_policy(HOST_ONLY_SERVICE, &CallerPolicy::host_only())?;
        Ok(())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        _service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        match method {
            "whoami" => {
                let mount_caller = self
                    .mount_caller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                Payload::json(&WhoamiRes {
                    caller: ctx.current_caller(),
                    mount_caller,
                })
            }
            "forward" => {
                let req: ForwardReq = input.parse_json()?;
                let payload = Payload::json(&req.input)?;
                ctx.call_service(&req.service, &req.method, payload)
            }
            other => Err(PluginError::new("unknown_method", other)),
        }
    }
}

nacho_sdk::export_plugin!(CallerIdentityFixture);
