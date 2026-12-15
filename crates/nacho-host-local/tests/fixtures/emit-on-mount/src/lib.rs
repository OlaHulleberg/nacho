use nacho_sdk::ephemeral::Ephemeral;
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};

const SERVICE: &str = "fixture.events";
const TOPIC: &str = "fixture.ping";

#[derive(Default)]
struct EmitOnMount;

const COUNTS: Ephemeral = Ephemeral("fixture_events");

impl NachoPlugin for EmitOnMount {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.emit-on-mount".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            provides: vec![SERVICE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(SERVICE)?;
        COUNTS.put("received", 0)?;
        let _ = ctx.subscribe(TOPIC)?;
        let _ = ctx.emit(TOPIC, Payload::empty())?;
        Ok(())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        _service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        if method == "forward" {
            let target: String = input.parse_json()?;
            return ctx.call_service(&target, "emit_ping", Payload::empty());
        }
        if method == "emit_ping" {
            ctx.emit(TOPIC, Payload::empty())?;
        }
        if method == "bounce" {
            return ctx.call_service("fixture.open", "forward", input);
        }
        Payload::json(&COUNTS.get::<u32>("received")?.unwrap_or_default())
    }

    fn on_event(&self, _ctx: PluginCtx, topic: &str, _data: Payload) -> Result<(), PluginError> {
        if topic == TOPIC {
            COUNTS.increment("received", 0)?;
        }
        Ok(())
    }
}

nacho_sdk::export_plugin!(EmitOnMount);
