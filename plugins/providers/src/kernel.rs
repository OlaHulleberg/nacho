use std::collections::BTreeSet;

use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::Value;

use crate::host::{Host, call_json};

#[derive(Debug, Default, Deserialize)]
struct KernelStatus {
    #[serde(default)]
    active_services: Vec<String>,
    #[serde(default)]
    plugins: Vec<PluginEntry>,
}

#[derive(Debug, Default, Deserialize)]
struct PluginEntry {
    #[serde(default)]
    id: String,
}

pub(crate) async fn visible<H: Host>(
    host: &H,
    presets: Vec<ProviderPreset>,
) -> Vec<ProviderPreset> {
    match active_keys(host).await {
        Some(keys) => presets
            .into_iter()
            .filter(|preset| is_visible(preset, &keys))
            .collect(),
        None => presets,
    }
}

async fn active_keys<H: Host>(host: &H) -> Option<BTreeSet<String>> {
    let status: KernelStatus = call_json(host, services::KERNEL_CONTROL, "status", &Value::Null)
        .await
        .ok()?;
    let mut keys: BTreeSet<String> = status.active_services.into_iter().collect();
    keys.extend(status.plugins.into_iter().map(|plugin| plugin.id));
    Some(keys)
}

fn is_visible(preset: &ProviderPreset, keys: &BTreeSet<String>) -> bool {
    if preset.plugin_id.is_empty() {
        return true;
    }
    if keys.contains(&preset.plugin_id) {
        return true;
    }
    !preset.service.is_empty() && keys.contains(&preset.service)
}