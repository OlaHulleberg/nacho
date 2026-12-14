pub mod backup;
pub mod cloud;
pub mod host;
pub mod http;
mod journal;
pub mod lease;
pub mod lifecycle;
pub mod ownership;
mod pagination;
pub mod store;

use host::{Host, HostError};
use serde::{Deserialize, Serialize};

pub const CONNECTION_NAMESPACE: &str = "sandbox_boat";
pub const CONNECTION_KEY: &str = "config";
pub const CONNECTION_CHANGED: &str = "boat.connection.changed";
pub const ICON_SVG: &str = include_str!("../icon.svg");

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub api_key: String,
    pub api_base: String,
    pub org: Option<String>,
    pub deployment_id: Option<String>,
    pub generation: u64,
    pub lease_active_ttl_secs: Option<u64>,
    pub lease_renew_interval_ms: Option<u64>,
    pub ready_poll_interval_ms: Option<u64>,
    pub ready_timeout_ms: Option<u64>,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            api_base: "https://boat.dev/api/v1".into(),
            org: None,
            deployment_id: None,
            generation: 0,
            lease_active_ttl_secs: None,
            lease_renew_interval_ms: None,
            ready_poll_interval_ms: None,
            ready_timeout_ms: None,
        }
    }
}

impl Connection {
    pub async fn deployment<H: Host>(&self, host: &H) -> Result<String, HostError> {
        match self.deployment_id.as_deref().map(str::trim) {
            Some("") => Err(HostError::new("boat_ownership", "Empty deployment ID")),
            Some(id) => Ok(id.to_owned()),
            None => journal::local_deployment(host).await,
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn random_bytes_32() -> Option<[u8; 32]> {
    let mut buf = [0_u8; 32];
    getrandom::fill(&mut buf).ok()?;
    Some(buf)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn random_bytes_32() -> Option<[u8; 32]> {
    use js_sys::{Array, Function, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};

    let global = js_sys::global();
    let crypto = Reflect::get(&global, &JsValue::from_str("crypto")).ok()?;
    let func = Reflect::get(&crypto, &JsValue::from_str("getRandomValues"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let arr = Uint8Array::new_with_length(32);
    let _ = func.apply(&crypto, &Array::of1(&arr)).ok()?;
    let mut buf = [0_u8; 32];
    arr.copy_to(&mut buf);
    Some(buf)
}
