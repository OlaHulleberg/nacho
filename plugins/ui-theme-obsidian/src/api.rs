use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::SERVICE;
use crate::state::{self, mode_is_light};
use crate::theme;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let studio = state::load(host).await?;
    apply(host, &studio.theme_mode).await
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    match request.action_id.as_str() {
        "toggle_mode" => return set_mode(host, None).await,
        "set_mode" => match request.payload["mode"].as_str() {
            Some(mode @ ("light" | "dark")) => return set_mode(host, Some(mode)).await,
            _ => return encode(&failed("Invalid theme mode".to_owned())),
        },
        _ => {}
    }
    encode(&failed(format!("unsupported action {}", request.action_id)))
}

async fn set_mode<H: Host>(host: &H, mode: Option<&str>) -> Result<Value, HostError> {
    let mut studio = state::load(host).await?;
    studio.theme_mode = if let Some(mode) = mode {
        mode.to_owned()
    } else if mode_is_light(&studio.theme_mode) {
        "dark".to_owned()
    } else {
        "light".to_owned()
    };
    state::save(host, &studio).await?;
    apply(host, &studio.theme_mode).await?;
    encode(&UiActionRes {
        ok: true,
        message: Some("theme updated".to_owned()),
        data: json!({ "theme_mode": studio.theme_mode }),
    })
}

async fn apply<H: Host>(host: &H, mode: &str) -> Result<(), HostError> {
    let request = theme::request(mode);
    call_void(host, services::UI, "set_theme_patch", &request).await
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
