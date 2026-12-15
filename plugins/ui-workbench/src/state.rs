use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode};

pub(crate) const NAMESPACE: &str = "ui_state";
pub(crate) const KEY: &str = "studio";
pub(crate) const CHANGES_EXPANDED_KEY: &str = "workbench_changes_expanded";
pub(crate) const PREV_AGENTS_EXPANDED_KEY: &str = "workbench_prev_agents_expanded";
pub(crate) const PREV_AGENTS_ALL_KEY: &str = "workbench_prev_agents_all";
pub(crate) const LINEAGE_COLLAPSED_KEY: &str = "workbench_lineage_collapsed";
pub(crate) const CHANGES: &str = "changes";
pub(crate) const CHAT: &str = "chat";

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct StudioState {
    pub selected_session_id: Option<String>,
    #[serde(default = "default_drawer")]
    pub drawer: String,
    pub changes_expanded: bool,
    pub selected_file: Option<String>,
    #[serde(skip)]
    original: Option<Value>,
}

fn default_drawer() -> String {
    CHANGES.to_owned()
}

impl StudioState {
    pub(crate) fn drawer_is(&self, name: &str) -> bool {
        self.drawer == name
    }

    pub(crate) fn closed(&self) -> bool {
        self.drawer.is_empty() || self.drawer_is("closed")
    }

    pub(crate) fn accepts(&self, payload: &Value) -> bool {
        !self.closed()
            && payload.get("session_id").is_none_or(|session| {
                session.as_str() == self.selected_session_id.as_deref()
                    && self.original.as_ref().is_none_or(|value| {
                        value["active_view"].as_str().unwrap_or(CHAT) == CHAT
                            && value["focus"] != true
                    })
            })
    }
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<StudioState, HostError> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: KEY.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    let mut studio: StudioState = decode(response.value.clone().unwrap_or_else(|| json!({})))?;
    studio.original = response.value;
    Ok(studio)
}

pub(crate) async fn save<H: Host>(
    host: &H,
    studio: StudioState,
    fields: Value,
) -> Result<bool, HostError> {
    let mut value = studio.original.clone().unwrap_or_else(|| json!({}));
    if let (Some(target), Value::Object(changes)) = (value.as_object_mut(), fields) {
        target.extend(changes);
    }
    let request = KvComparePutReq {
        write: KvPutReq {
            namespace: NAMESPACE.to_owned(),
            key: KEY.to_owned(),
            value,
        },
        expected: studio.original,
    };
    call_json(host, services::STORAGE, "kv_compare_put", &request).await
}

pub(crate) async fn load_changes_expanded<H: Host>(host: &H) -> bool {
    load_flag(host, CHANGES_EXPANDED_KEY).await
}

pub(crate) async fn save_changes_expanded<H: Host>(
    host: &H,
    expanded: bool,
) -> Result<(), HostError> {
    save_flag(host, CHANGES_EXPANDED_KEY, expanded).await
}

pub(crate) async fn load_prev_agents_expanded<H: Host>(host: &H) -> bool {
    load_flag(host, PREV_AGENTS_EXPANDED_KEY).await
}

pub(crate) async fn save_prev_agents_expanded<H: Host>(
    host: &H,
    expanded: bool,
) -> Result<(), HostError> {
    save_flag(host, PREV_AGENTS_EXPANDED_KEY, expanded).await
}

pub(crate) async fn load_prev_agents_all<H: Host>(host: &H) -> bool {
    load_flag(host, PREV_AGENTS_ALL_KEY).await
}

pub(crate) async fn save_prev_agents_all<H: Host>(
    host: &H,
    show_all: bool,
) -> Result<(), HostError> {
    save_flag(host, PREV_AGENTS_ALL_KEY, show_all).await
}

pub(crate) async fn load_lineage_collapsed<H: Host>(host: &H) -> bool {
    load_flag(host, LINEAGE_COLLAPSED_KEY).await
}

pub(crate) async fn save_lineage_collapsed<H: Host>(
    host: &H,
    collapsed: bool,
) -> Result<(), HostError> {
    save_flag(host, LINEAGE_COLLAPSED_KEY, collapsed).await
}

async fn load_flag<H: Host>(host: &H, key: &str) -> bool {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

async fn save_flag<H: Host>(host: &H, key: &str, value: bool) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
        value: json!(value),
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
