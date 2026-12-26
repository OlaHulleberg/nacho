use super::*;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Device {
    device_id: String,
    name: String,
    hydrated: bool,
    created_at_ms: i64,
    last_seen_ms: i64,
    revoked_at_ms: Option<i64>,
    current: bool,
}

#[derive(Deserialize)]
pub(super) struct List {
    devices: Vec<Device>,
}

pub(crate) fn valid_device_id(id: &str) -> bool {
    id.strip_prefix("dev_").is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn changed() -> HostError {
    HostError::new(
        "device_changed",
        "This desktop's enrollment changed. Reopen Devices and try again.",
    )
}

pub(super) async fn desktop(
    host: &impl Host,
    input: &Value,
) -> Result<CloudflareConfig, HostError> {
    let c = api::load_config(host)
        .await
        .map_err(|_| HostError::new("cloudflare_unconfigured", api::ENROLLMENT_REQUIRED))?;
    let id = c
        .device_id
        .as_deref()
        .filter(|id| valid_device_id(id))
        .ok_or_else(changed)?;
    if input
        .get("current_device_id")
        .is_some_and(|expected| expected != id)
    {
        return Err(changed());
    }
    Ok(c)
}

pub(super) async fn verified_devices(
    host: &impl Host,
    c: &CloudflareConfig,
) -> Result<List, HostError> {
    let rows = request(host, c, "/sync/devices", None).await?;
    let list: List = serde_json::from_value(rows).map_err(|_| invalid())?;
    let id = c.device_id.as_deref().ok_or_else(changed)?;
    let mut current = list.devices.iter().filter(|d| d.current);
    if !current.next().is_some_and(|d| d.revoked_at_ms.is_none())
        || current.next().is_some()
        || list
            .devices
            .iter()
            .any(|d| !valid_device_id(&d.device_id) || d.current != (d.device_id == id))
    {
        return Err(changed());
    }
    Ok(list)
}

pub(super) async fn list(host: &impl Host, input: &Value) -> Result<Value, HostError> {
    let c = desktop(host, input).await?;
    let list = verified_devices(host, &c).await?;
    Ok(json!({"current_device_id": c.device_id, "devices": list.devices}))
}

pub(super) async fn revoke(host: &impl Host, input: &Value) -> Result<Value, HostError> {
    let id = input["device_id"]
        .as_str()
        .filter(|id| valid_device_id(id))
        .ok_or_else(invalid)?;
    let c = desktop(host, input).await?;
    let body = json!({"device_id": id});
    let result = request(host, &c, "/sync/devices/revoke", Some(body)).await?;
    if result["ok"] != true {
        return Err(invalid());
    }
    Ok(json!({"ok": true}))
}
