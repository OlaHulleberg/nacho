use nacho_contracts::{
    services::{STORAGE, VOICE, VOICE_INTERACTIVE},
    topics,
    voice::VoiceMode,
};
use nacho_kernel::{Context, KernelError, Payload};
use serde_json::{Value, json};

use crate::{ID, SURFACE, ui};

const SHELL: &str = "service.ui.shell";
const SLOT: &str = "settings:voice";

pub async fn register(ctx: &Context) -> Result<(), KernelError> {
    let provider = json!({
        "id":SURFACE, "plugin_id":ID, "service":VOICE, "slot":SLOT,
        "priority":100, "scoped_invalidation":true
    });
    let section = json!({
        "id":"voice", "plugin_id":ID, "label":"Voice", "icon":"mic", "slot":SLOT, "order":56
    });
    if ctx
        .call_service(SHELL, "register_slot_provider", Payload::json(&provider)?)
        .await
        .is_ok()
    {
        let _ = ctx
            .call_service(SHELL, "register_settings_section", Payload::json(&section)?)
            .await;
    }
    Ok(())
}

pub async fn unregister(ctx: &Context) {
    if let Ok(req) = Payload::json(&json!({"plugin_id":ID})) {
        let _ = ctx.call_service(SHELL, "unregister_plugin", req).await;
    }
}

fn key() -> Value {
    json!({"namespace":"voice","key":"mode"})
}

pub async fn mode(ctx: &Context) -> Result<VoiceMode, KernelError> {
    let res = ctx
        .call_service(STORAGE, "kv_get", Payload::json(&key())?)
        .await?;
    let value = res.parse_json::<Value>()?;
    Ok(serde_json::from_value(value["value"].clone()).unwrap_or_default())
}

pub async fn save(ctx: &Context, payload: Value) -> Result<(), KernelError> {
    let mode: VoiceMode = serde_json::from_value(payload)
        .map_err(|_| KernelError::plugin("invalid_input", "Unknown voice input mode"))?;
    let mut write = key();
    write["value"] = json!(mode);
    ctx.call_service(STORAGE, "kv_put", Payload::json(&write)?)
        .await?;
    ctx.emit(
        topics::UI_UPDATED,
        Payload::json(&json!({"kind":"voice","plugin_id":ID}))?,
    )
    .await?;
    Ok(())
}

pub async fn render(ctx: &Context) -> Result<Payload, KernelError> {
    let mode = mode(ctx).await?;
    let label = ctx
        .call_service(VOICE_INTERACTIVE, "label", Payload::empty())
        .await
        .ok()
        .and_then(|data| data.parse_json::<String>().ok());
    let available = mode != VoiceMode::Interactive || crate::status(ctx).await?.dictation.is_some();
    Payload::json(&ui::surface(mode, label.as_deref(), available))
}
