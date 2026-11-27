use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};
use serde::{Deserialize, Serialize};

#[derive(Default)]
struct CallerPlugin;

#[derive(Serialize, Deserialize)]
struct GreetReq {
    name: String,
}

#[derive(Serialize, Deserialize)]
struct GreetRes {
    greeting: String,
    plugin_version: String,
}

#[derive(Serialize)]
struct CallerRes {
    loud_greeting: String,
    greeter_version: String,
}

impl NachoPlugin for CallerPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "example.caller".into(),
            version: "0.1.0".into(),
            provides: vec!["service.caller".into()],
            requires: vec!["service.greeter".into()],
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        ctx.log("info", "example.caller mounted (service.greeter ready!)");
        ctx.provide_service("service.caller")?;
        Ok(())
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        ctx.log("info", "example.caller unmounting");
        Ok(())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        if service == "service.caller" && method == "say_hi" {
            let req: GreetReq = input.parse_json()?;
            let res: GreetRes = ctx.call_json("service.greeter", "greet", &req)?;
            let _ = ctx.emit_json("demo.called", &res)?;
            return Payload::json(&CallerRes {
                loud_greeting: res.greeting.to_uppercase(),
                greeter_version: res.plugin_version,
            });
        }
        Err(PluginError::new(
            "unknown_method",
            format!("unsupported call {service}.{method}"),
        ))
    }
}

nacho_sdk::export_plugin!(CallerPlugin);
