use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const NAMESPACE: &str = "ui_state";
pub(crate) const KEY: &str = "studio";
pub(crate) const PLUGINS_VIEW_KEY: &str = "plugins_view";
pub(crate) const PINNED_MODELS_KEY: &str = "pinned_models";
pub(crate) const CHANGES: &str = "changes";
pub(crate) const CHAT: &str = "chat";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StudioState {
    pub selected_session_id: Option<String>,
    pub sidebar_open: bool,
    pub active_view: String,
    pub drawer: String,
    pub selected_file: Option<String>,
    pub search_query: String,
    pub selected_provider_id: String,
    pub settings_tab: String,
    pub theme_mode: String,
    #[serde(flatten)]
    pub preferences: serde_json::Map<String, serde_json::Value>,
    pub use_system_titlebar: bool,
    pub status_banner: Option<String>,
}

impl StudioState {
    pub(crate) fn focused(&self) -> bool {
        self.active_view == CHAT
            && self
                .preferences
                .get("focus")
                .and_then(Value::as_bool)
                .unwrap_or(false)
    }
}

impl Default for StudioState {
    fn default() -> Self {
        Self {
            selected_session_id: None,
            sidebar_open: true,
            active_view: CHAT.to_owned(),
            drawer: CHANGES.to_owned(),
            selected_file: None,
            search_query: String::new(),
            selected_provider_id: String::new(),
            settings_tab: "general".to_owned(),
            theme_mode: "dark".to_owned(),
            preferences: Default::default(),
            use_system_titlebar: false,
            status_banner: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PluginsViewState {
    pub query: String,
    pub filter: String,
    pub tab: String,
    pub category: String,
    pub detail: Option<String>,
    pub slide: usize,
    pub picks: usize,
    pub collection: Option<usize>,
    pub confirm_remove: bool,
}

impl Default for PluginsViewState {
    fn default() -> Self {
        Self {
            query: String::new(),
            filter: "all".to_owned(),
            tab: "discover".to_owned(),
            detail: None,
            slide: 0,
            picks: 0,
            collection: None,
            confirm_remove: false,
            category: "all".to_owned(),
        }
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

pub(crate) async fn load_plugins_view<H: Host>(host: &H) -> PluginsViewState {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: PLUGINS_VIEW_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|response| response.value)
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

pub(crate) async fn save_plugins_view<H: Host>(
    host: &H,
    view: &PluginsViewState,
) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: PLUGINS_VIEW_KEY.to_owned(),
        value: encode(view)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) fn model_pin_key(provider_id: &str, model: &str) -> String {
    format!("{provider_id}::{model}")
}

pub(crate) async fn load_pinned_models<H: Host>(host: &H) -> Vec<String> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: PINNED_MODELS_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|response| response.value)
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

pub(crate) async fn toggle_pinned_model<H: Host>(
    host: &H,
    provider_id: &str,
    model: &str,
) -> Result<bool, HostError> {
    let key = model_pin_key(provider_id, model);
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: PINNED_MODELS_KEY.to_owned(),
    };
    for _ in 0..32 {
        let current: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
        let mut pinned: Vec<String> = current
            .value
            .clone()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| HostError::new("decode", error.to_string()))?
            .unwrap_or_default();
        let now_pinned = if let Some(pos) = pinned.iter().position(|item| item == &key) {
            pinned.remove(pos);
            false
        } else {
            pinned.push(key.clone());
            true
        };
        let change = KvComparePutReq {
            expected: current.value,
            write: KvPutReq {
                namespace: request.namespace.clone(),
                key: request.key.clone(),
                value: encode(&pinned)?,
            },
        };
        if call_json(host, services::STORAGE, "kv_compare_put", &change).await? {
            return Ok(now_pinned);
        }
    }
    Err(HostError::new(
        "conflict",
        "Pinned models changed too frequently",
    ))
}

pub(crate) async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(topics::UI_UPDATED, json!({ "kind": "state" }))
        .await
}

pub(crate) async fn emit_center_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "state", "slot": "center_stage" }),
    )
    .await
}

pub(crate) fn payload_string(payload: &Value, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub(crate) fn payload_field(payload: &Value, key: &str) -> Option<String> {
    payload
        .get("fields")
        .and_then(|fields| fields.get(key))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub(crate) fn payload_text(payload: &Value, key: &str) -> Option<String> {
    payload_string(payload, key)
        .or_else(|| payload_string(payload, "value"))
        .or_else(|| payload_string(payload, "text"))
        .filter(|text| !text.trim().is_empty())
}
