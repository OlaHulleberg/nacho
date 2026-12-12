use nacho_contracts::services;
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};

pub mod api;
pub mod codec;
pub mod fault;
mod remote;
pub mod rt;
pub mod store;

#[cfg(feature = "native")]
pub mod native;

#[cfg(test)]
mod tests;

pub const ID: &str = "nacho.session-log";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn manifest() -> Manifest {
    Manifest {
        id: ID.to_owned(),
        version: VERSION.to_owned(),
        provides: vec![services::SESSION.to_owned()],
        requires: vec![services::STORAGE.to_owned()],
    }
}

#[cfg(feature = "native")]
pub fn kernel_manifest() -> nacho_kernel::Manifest {
    let manifest = manifest();
    nacho_kernel::Manifest {
        id: manifest.id,
        version: manifest.version,
        provides: manifest.provides,
        requires: manifest.requires,
    }
}

#[derive(Default)]
pub struct SessionLogPlugin;

impl NachoPlugin for SessionLogPlugin {
    fn describe(&self) -> Manifest {
        manifest()
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        ctx.provide_service(services::SESSION)?;
        Ok(())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        if service != services::SESSION {
            return Err(PluginError::new(
                "unknown_service",
                format!("unsupported service {service}"),
            ));
        }
        let store = store::GuestStore::new(ctx);
        let output = rt::block_on(api::handle(&store, method, &input.body))?;
        Payload::json(&output)
    }
}

#[cfg(feature = "native")]
pub use native::SessionLogNativePlugin;

nacho_sdk::export_plugin!(SessionLogPlugin);