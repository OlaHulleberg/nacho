use nacho_contracts::protocol::PluginLoadReq;
use nacho_contracts::services;
use serde::Deserialize;

use super::batch_fetch::Prepared;
use super::{IndexFetch, IndexFetchSpec, read_kernel_status};
use crate::catalog::synthesize_wasm_index;
use crate::crypto;
use crate::host::{Host, HostError, call_json};
use crate::model::InstalledRecord;
use crate::store;

#[derive(Deserialize)]
struct LoadedPlugin {
    plugin_id: String,
}

pub(super) async fn load_index<H: Host>(
    host: &H,
    spec: &IndexFetchSpec<'_>,
) -> Result<IndexFetch, HostError> {
    let stored = match spec.repo_id {
        Some(id) => store::load_index(host, id).await?,
        None => None,
    };
    let index = stored
        .filter(|index| index.repo.url == spec.repo_url)
        .unwrap_or_else(|| synthesize_wasm_index(spec.repo_url));
    let (pub_hex, fp) = crypto::verify_index(&index, spec.pinned_key, spec.expected_fp)?;
    Ok(IndexFetch::Verified {
        index: Box::new(index),
        pub_hex,
        fp,
        etag: None,
    })
}

pub(super) async fn activate<H: Host>(
    host: &H,
    prepared: Prepared,
) -> Result<(String, String), HostError> {
    let Prepared {
        artifact,
        mut record,
        ..
    } = prepared;
    let request = PluginLoadReq {
        wasm_base64: artifact.wasm_base64,
    };
    let loaded: LoadedPlugin =
        call_json(host, services::KERNEL_CONTROL, "load_plugin", &request).await?;
    let live_version = read_kernel_status(host)
        .await
        .plugins
        .into_iter()
        .find(|plugin| plugin.id == loaded.plugin_id)
        .map(|plugin| plugin.version);
    if let Some(version) = live_version {
        record.version = version;
    }
    record.plugin_id = loaded.plugin_id;
    remember_manifest(host, &record, &artifact.plugin_id).await?;
    let receipt = (record.plugin_id.clone(), record.version.clone());
    let mut installed = store::load_installed(host).await?;
    installed.insert(record.plugin_id.clone(), record);
    store::save_installed(host, &installed).await?;
    Ok(receipt)
}

async fn remember_manifest<H: Host>(
    host: &H,
    record: &InstalledRecord,
    listed_id: &str,
) -> Result<(), HostError> {
    let Some(mut index) = store::load_index(host, &record.repo_id).await? else {
        return Ok(());
    };
    for entry in index.plugins.iter_mut().filter(|e| e.id == listed_id) {
        entry.id = record.plugin_id.clone();
        entry.version = record.version.clone();
    }
    store::save_index(host, &record.repo_id, &index).await
}
