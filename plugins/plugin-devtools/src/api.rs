use nacho_contracts::ui::{UiActionReq, UiActionRes};

use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::{ID, SERVICE};

use crate::tools;
use crate::tools_ui;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::register_tools(host).await;
    tools_ui::restore_overrides(host).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = host
        .call(
            nacho_contracts::services::PERMISSIONS,
            "unregister_plugin",
            json!({"plugin_id":ID}),
        )
        .await;
    tools::unregister_tools(host).await;
    let _ = host
        .call(
            nacho_contracts::services::UI,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
    Ok(())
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
        "reset_overrides" => tools_ui::reset_overrides(host).await,
        "invoke_tool" => encode(&tools::invoke_tool(host, decode(input)?).await?),
        "ui_action" => encode(&ui_action(host, decode(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<UiActionRes, HostError> {
    match req.action_id.as_str() {
        "reset_overrides" => {
            let data = tools_ui::reset_overrides(host).await?;
            Ok(UiActionRes {
                ok: true,
                message: Some("Live UI overrides cleared.".to_owned()),
                data,
            })
        }
        other => Ok(UiActionRes {
            ok: false,
            message: Some(format!("unsupported devtools action {other}")),
            data: Value::Null,
        }),
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
