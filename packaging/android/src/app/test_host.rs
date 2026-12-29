#[path = "app_update_plugin.rs"]
mod app_update_plugin;

use crate::updater::Installed;
use app_update_plugin::AndroidAppUpdatePlugin;
use nacho_contracts::{app_update::CheckUpdateRes, services};
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::json;
use std::sync::Arc;

mod installer {
    use super::Installed;

    pub fn allowed() -> Result<bool, String> {
        Ok(false)
    }

    pub async fn commit(_: &Installed) -> Result<(), String> {
        Err("Unexpected commit".into())
    }
}

async fn mounted(package: &str) -> Result<Kernel, KernelError> {
    let kernel = Kernel::new();
    let local = Arc::new(Installed {
        package: package.into(),
        version_code: 1,
        version_name: "1".into(),
        cache: Default::default(),
    });
    let plugin = Arc::new(AndroidAppUpdatePlugin::new(local));
    kernel.register_plugin(plugin, Payload::empty()).await?;
    Ok(kernel)
}

