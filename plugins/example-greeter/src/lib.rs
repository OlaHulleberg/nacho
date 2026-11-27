use nacho_sdk::{
    InterceptOutcome, Manifest, NachoPlugin, Payload, PluginCtx, PluginError,
};
use serde::{Deserialize, Serialize};

#[derive(Default)]
struct GreeterPlugin;

#[derive(Deserialize)]
struct GreetReq {
    name: String,
}

#[derive(Serialize)]
struct GreetRes {
    greeting: String,
    plugin_version: &'static str,
}

#[cfg(feature = "v2")]
const VERSION: &str = "2.0.0";
#[cfg(not(feature = "v2"))]
const VERSION: &str = "1.0.0";

impl NachoPlugin for GreeterPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "example.greeter".into(),
            version: VERSION.into(),
            provides: vec!["service.greeter".into()],
            requires: vec![],
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        ctx.log("info", &format!("example.greeter v{VERSION} mounting"));
        ctx.provide_service("service.greeter")?;
        ctx.subscribe("demo.called")?;
        ctx.intercept("demo.transform", 10)?;

        #[cfg(feature = "fail-mount")]
        {
            return Err(PluginError::new(
                "simulated_failure",
                "broken v2 mount to test atomic rollback",
            ));
        }

        Ok(())
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        ctx.log("info", &format!("example.greeter v{VERSION} unmounting"));
        Ok(())
    }

    fn invoke_service(
        &self,
        _ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        if service == "service.greeter" && method == "greet" {
            let req: GreetReq = input.parse_json()?;
            #[cfg(feature = "v2")]
            let greeting = format!("Meow from Nacho v2 (hot-swapped!), {}!", req.name);
            #[cfg(not(feature = "v2"))]
            let greeting = format!("Hello from Nacho v1, {}!", req.name);

            return Payload::json(&GreetRes {
                greeting,
                plugin_version: VERSION,
            });
        }
        Err(PluginError::new(
            "unknown_method",
            format!("unsupported call {service}.{method}"),
        ))
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let body = String::from_utf8_lossy(&data.body);
        ctx.log(
            "info",
            &format!("example.greeter v{VERSION} observed '{topic}': {body}"),
        );
        Ok(())
    }

    fn on_intercept(
        &self,
        _ctx: PluginCtx,
        _topic: &str,
        data: Payload,
    ) -> Result<InterceptOutcome, PluginError> {
        let text: String = data.parse_json()?;
        let tag = if cfg!(feature = "v2") { "v2" } else { "v1" };
        Ok(InterceptOutcome::Pass(Payload::json(&format!(
            "{text} [intercepted:{tag}]"
        ))?))
    }
}

nacho_sdk::export_plugin!(GreeterPlugin);
