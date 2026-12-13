use nacho_contracts::{services, topics, ui::UiActionReq};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode};
use crate::manifest::ID;
use crate::models::Choice;

pub(crate) const FIELD: &str = "thread-title-instructions";

#[derive(Debug, Default, Copy, Clone, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Auto,
    Specific,
    Off,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub mode: Mode,
    pub selection: Option<Choice>,
    pub instructions: String,
}

fn key() -> Value {
    json!({"namespace":"thread_titles","key":"settings"})
}

pub(crate) async fn load(host: &impl Host) -> Result<Settings, HostError> {
    let response = host.call(services::STORAGE, "kv_get", key()).await?;
    Ok(decode::<Option<Settings>>(response["value"].clone())?.unwrap_or_default())
}

pub(crate) async fn apply(host: &impl Host, req: UiActionReq) -> Result<Value, HostError> {
    let mut prefs = load(host).await?;
    let payload = req.payload;
    match req.action_id.as_str() {
        "set_mode" => prefs.mode = decode(payload)?,
        "set_model" => prefs.selection = Some(decode(payload)?),
        "save_instructions" => {
            let text = payload["fields"][FIELD]
                .as_str()
                .or_else(|| payload["value"].as_str())
                .ok_or_else(|| HostError::new("invalid_input", "Missing instructions"))?;
            prefs.instructions = text.trim().into();
        }
        _ => return Err(HostError::new("invalid_action", "Unknown setting")),
    }
    let mut write = key();
    write["value"] = json!(prefs);
    host.call(services::STORAGE, "kv_put", write).await?;
    host.emit(
        topics::UI_UPDATED,
        json!({"kind":"thread_titles","plugin_id":ID}),
    )
    .await?;
    Ok(json!({"ok":true}))
}
