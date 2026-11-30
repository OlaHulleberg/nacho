use nacho_contracts::commands::CommandDef;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvListReq, KvListRes, KvPutReq};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const COMMANDS_NS: &str = "commands_ext";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredCommand {
    pub plugin_id: String,
    pub service: String,
    pub def: CommandDef,
}

pub(crate) async fn list_commands<H: Host>(host: &H) -> Result<Vec<StoredCommand>, HostError> {
    let request = KvListReq {
        namespace: COMMANDS_NS.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    Ok(response
        .entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry.value).ok())
        .collect())
}

pub(crate) async fn put_command<H: Host>(
    host: &H,
    command: &StoredCommand,
) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: COMMANDS_NS.to_owned(),
        key: command_key(&command.plugin_id, &command.def.name),
        value: encode(command)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn delete_plugin<H: Host>(host: &H, plugin_id: &str) -> Result<(), HostError> {
    let request = KvListReq {
        namespace: COMMANDS_NS.to_owned(),
        prefix: format!("{plugin_id}::"),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    for entry in response.entries {
        delete_key(host, &entry.key).await?;
    }
    Ok(())
}

async fn delete_key<H: Host>(host: &H, key: &str) -> Result<(), HostError> {
    let request = KvDeleteReq {
        namespace: COMMANDS_NS.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

fn command_key(plugin_id: &str, name: &str) -> String {
    format!("{plugin_id}::{name}")
}
