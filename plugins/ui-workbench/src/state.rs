use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const NAMESPACE: &str = "ui_state";
pub(crate) const KEY: &str = "studio";
pub(crate) const CLOSED: &str = "closed";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StudioState {
    pub selected_session_id: Option<String>,
    pub sidebar_open: bool,
    pub drawer: String,
    pub selected_file: Option<String>,
    pub search_query: String,
    pub model_provider: String,
    pub model_name: String,
    pub theme_mode: String,
}

impl Default for StudioState {
    fn default() -> Self {
        Self {
            selected_session_id: None,
            sidebar_open: true,
            drawer: CLOSED.to_owned(),
            selected_file: None,
            search_query: String::new(),
            model_provider: "mock".to_owned(),
            model_name: "mock-v1".to_owned(),
            theme_mode: "dark".to_owned(),
        }
    }
}

impl StudioState {
    pub(crate) fn drawer_is(&self, name: &str) -> bool {
        self.drawer == name
    }
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<StudioState, HostError> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: KEY.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| HostError::new("decode", error.to_string())),
        None => Ok(StudioState::default()),
    }
}

pub(crate) async fn save<H: Host>(host: &H, state: &StudioState) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: KEY.to_owned(),
        value: encode(state)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(topics::UI_UPDATED, json!({ "kind": "state" }))
        .await
}

pub(crate) fn payload_string(payload: &Value, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_owned)
}
