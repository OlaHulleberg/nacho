use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};

const PROVIDER: &str = "service.update_provider.fixture";
const RUNTIME_SERVICE: &str = "service.runtime.fixture";
const SERVICE: &str = "fixture.spin";

#[derive(Default)]
struct SpinService;

impl NachoPlugin for SpinService {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.spin-service".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![
                SERVICE.to_owned(),
                PROVIDER.to_owned(),
                RUNTIME_SERVICE.to_owned(),
            ],
            requires: Vec::new(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(SERVICE)?;
        ctx.provide_service(PROVIDER)?;
        ctx.provide_service(RUNTIME_SERVICE)?;
        ctx.subscribe("fixture.timer")?;
        ctx.subscribe("fixture.ack")?;
        ctx.subscribe("fixture.wait")?;
        ctx.subscribe("fixture.busy")?;
        Ok(())
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let method = match topic {
            "fixture.timer" => return ctx.emit("fixture.relay", data).map(|_| ()),
            "fixture.ack" => "pool_operation",
            "fixture.wait" => "apply",
            _ => "spin",
        };
        self.invoke_service(ctx, SERVICE, method, data).map(|_| ())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        _service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        match method {
            "list" => Ok(Payload {
                content_type: "application/json".into(),
                body: br#"[{"id":"sample","label":"Sample","target":"local","category":"Runtime","status":"current"}]"#.to_vec(),
            }),
            "pool_operation" if input.body == br#"{"wait":true}"# => {
                ctx.call_service("fixture.host", "wait", input)
            }
            "pool_operation" => ctx.call_service("fixture.host", "ping", input),
            "ui_action" if input.body.is_empty() => Payload::json(&"ok"),
            "check" | "apply"
                if input.body == br#"{"fast":true}"# || input.body == br#"{"id":"fast"}"# =>
            {
                Payload::json(&method)
            }
            "run_turn" | "resume" | "ui_action" | "check" | "apply" => ctx.call_service("fixture.host", "wait", input),
            "trap" => core::arch::wasm32::unreachable(),
            "render_ui" | "ping" => Payload::json(&"pong"),
            "call_healthy" => ctx.call_service("service.healthy", "ping", Payload::empty()),
            "ping_reentrant" => ctx.call_service("service.reentry_peer", "bounce", Payload::empty()),
            "spin" => {
                let mut counter = 0_u64;
                loop {
                    counter = counter.wrapping_add(1);
                    std::hint::black_box(counter);
                }
            }
            other => Err(PluginError::new("unknown_method", other)),
        }
    }
}

nacho_sdk::export_plugin!(SpinService);
