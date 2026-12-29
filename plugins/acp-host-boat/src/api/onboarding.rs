use super::*;
use nacho_boat_client::http::boat_json;
use nacho_boat_client::{CONNECTION_KEY, CONNECTION_NAMESPACE};

pub(super) async fn register(host: &impl Host) {
    let step = json!({
        "id": "nacho.acp-host-boat.onboarding", "slot":"onboarding:step",
        "plugin_id":ID, "service":SERVICE, "priority":20, "scoped_invalidation":true,
        "metadata":{"kind":"compute","label":"Boat.dev","icon":nacho_boat_client::ICON_SVG,
            "probe_service":"service.sandbox.boat","requires":services::ACP_REMOTE}
    });
    let _ = host
        .call("service.ui.shell", "register_slot_provider", step)
        .await;
}

async fn local_connection(host: &impl Host) -> Result<Connection, HostError> {
    let result = host
        .call("service.sandbox.boat", "detect_cli_token", Value::Null)
        .await?;
    if result["ok"] == true
        && let Some(connection) = store::get(host, CONNECTION_NAMESPACE, CONNECTION_KEY).await?
    {
        return Ok(connection);
    }
    Err(HostError::new(
        "boat_cli",
        "Could not use the local Boat CLI. Paste an API key instead.",
    ))
}

pub(super) async fn connect(host: &impl Host, input: &Value) -> Result<Value, HostError> {
    let connection = if input["use_cli"] == true {
        local_connection(host).await?
    } else {
        let key = input["api_key"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| HostError::new("boat_key", "Enter a Boat.dev API key."))?;
        Connection {
            api_key: key.into(),
            ..Default::default()
        }
    };
    boat_json(host, &connection, "GET", "/limits", None)
        .await
        .map_err(|_| HostError::new("boat_key", "Could not verify the Boat.dev API key."))?;
    let service = "service.runtime.cloudflare";
    let request = json!({"surface_id":"startup","plugin_id":"nacho.runtime.cloudflare","service":service,
        "action_id":"set_worker_secret","payload":{"name":"BOAT_API_KEY","value":connection.api_key}});
    let result = host.call(service, "ui_action", request).await?;
    if result["ok"] != true || result["data"]["ok"] != true {
        return Err(HostError::new(
            "worker_secret",
            "Could not set the Worker secret. Check your CLI sign-in.",
        ));
    }
    let list = host
        .call(services::ACP_REMOTE, "list", json!({"force":true}))
        .await?;
    let ready = list["hosts"].as_array().is_some_and(|hosts| {
        hosts
            .iter()
            .any(|h| h["id"] == HOST_ID && h["readiness"] == "ready")
    });
    Ok(
        json!({"ok":ready,"message":if ready {None} else {Some("The Worker has not confirmed the connection yet.")},"data":{"connected":ready}}),
    )
}
