use nacho_contracts::agent::{SystemPromptPayload, SystemPromptSection};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, decode, encode};
use crate::manifest::ID;
use crate::store::StoredProject;

pub(crate) const PRIORITY: i32 = 10;

pub(crate) async fn on_intercept<H: Host>(host: &H, data: Value) -> Result<Value, HostError> {
    let mut payload: SystemPromptPayload = decode(data)?;
    let Some(project) = api::session_stored_project(host, &payload.session_id).await? else {
        return encode(&payload);
    };
    payload.sections.push(SystemPromptSection {
        plugin_id: ID.to_owned(),
        text: format_project(&project),
    });
    encode(&payload)
}

fn format_project(project: &StoredProject) -> String {
    format!("Active project: {} at {}.", project.name, project.root_path)
}
