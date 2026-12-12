use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};

const SERVICE: &str = "fixture.spin";

#[derive(Default)]
struct SpinService;

impl NachoPlugin for SpinService {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.spin-service".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![SERVICE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(SERVICE)?;
        ctx.subscribe("fixture.busy")?;
        Ok(())
    }

    fn on_event(&self, ctx: PluginCtx, _topic: &str, data: Payload) -> Result<(), PluginError> {
        self.invoke_service(ctx, SERVICE, "spin", data).map(|_| ())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        _service: &str,
        method: &str,
        _input: Payload,
    ) -> Result<Payload, PluginError> {
        match method {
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
