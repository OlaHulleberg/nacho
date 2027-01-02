use nacho_sdk::{
    Caller, CallerPolicy, Manifest, NachoPlugin, Payload, PluginCtx, PluginError, PluginScope,
    ephemeral::Ephemeral, now_ms, random_fill,
};

#[derive(Default)]
struct Probe;

const STORAGE: Ephemeral = Ephemeral("core_probe");

impl NachoPlugin for Probe {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "probe".into(),
            version: "1".into(),
            provides: vec!["service.probe".into()],
            requires: vec!["service.storage".into()],
        }
    }

    fn scope(&self) -> PluginScope {
        PluginScope::Singleton
    }

    fn mount(&self, ctx: PluginCtx, _: Payload) -> Result<(), PluginError> {
        ctx.provide_service_with_policy("service.probe", &CallerPolicy::host_only())?;
        ctx.subscribe("probe.update")?;
        let mut random = [0u8; 32];
        random_fill(&mut random);
        STORAGE.put("mounted", now_ms() > 0 && random != [0; 32])
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        _: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        if ctx.current_caller() != Some(Caller::Host)
            || STORAGE.get::<bool>("mounted")? != Some(true)
        {
            return Err(PluginError::new(
                "probe",
                "Invalid caller, clock, entropy or mount",
            ));
        }
        if matches!(method, "emit_remote" | "call_remote") {
            return ctx.call_service("service.relay", method, input);
        }
        if method == "read" {
            return Payload::json(&STORAGE.get::<String>("event")?);
        }
        Ok(input)
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        if ctx.current_caller().is_some() || topic != "probe.update" {
            return Err(PluginError::new("probe", "Unexpected event"));
        }
        STORAGE.put("event", data.parse_json::<String>()?)
    }

    fn unmount(&self, _: PluginCtx) -> Result<(), PluginError> {
        STORAGE.remove("mounted")
    }
}

nacho_sdk::export_plugin!(Probe);
