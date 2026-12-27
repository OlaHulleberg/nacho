use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};

const SERVICE: &str = "service.runtime.cloudflare";

#[derive(Default)]
struct LegacyRuntime;

impl NachoPlugin for LegacyRuntime {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.runtime.cloudflare".into(),
            version: "0.1.0".into(),
            provides: vec![SERVICE.into()],
            requires: Vec::new(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _: Payload) -> Result<(), PluginError> {
        ctx.provide_service(SERVICE)?;
        Ok(())
    }

    fn invoke_service(
        &self,
        _: PluginCtx,
        _: &str,
        method: &str,
        _: Payload,
    ) -> Result<Payload, PluginError> {
        Err(PluginError::new("unknown_method", method))
    }
}

nacho_sdk::export_plugin!(LegacyRuntime);
