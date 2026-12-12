use nacho_contracts::acp_remote::{AcpAuthState, AcpHostReadiness, ListAcpRemoteRes};
use nacho_contracts::providers::{ProviderPreset, RegisterProviderReq};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api::{emit_updated, preset_for_harness};
use crate::host::{Host, HostError, call_void, decode};
use crate::store;

pub(crate) async fn selected<H: Host>(host: &H) -> Result<bool, HostError> {
    Ok(store::get::<String, _>(host, "runtimes", "default")
        .await?
        .is_some_and(|id| id != "local"))
}

pub(crate) async fn forward<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let snapshot = service == services::ACP_REMOTE && method == "list";
    let input = if snapshot {
        json!({"include_catalogs":true})
    } else {
        input
    };
    let request = json!({"service":service,"method":method,"input":input});
    let result = host
        .call(services::RUNTIMES, "pool_operation", request)
        .await?;
    if snapshot {
        project_presets(host, &result).await?;
    }
    if !matches!(
        method,
        "render_ui" | "list" | "sync_stale_status" | "read_usage_limits" | "list_models"
    ) {
        emit_updated(host).await?;
    }
    Ok(result)
}

async fn project_presets<H: Host>(host: &H, result: &Value) -> Result<(), HostError> {
    let snapshot: ListAcpRemoteRes = decode(result.clone())?;
    let ready = snapshot.hosts.iter().any(|desc| {
        desc.id == snapshot.active_host_id
            && desc.enabled
            && desc.readiness == AcpHostReadiness::Ready
    });
    for harness in snapshot.harnesses {
        let signed_in = harness.auth.is_none()
            || snapshot.auth_statuses.iter().any(|status| {
                status.harness_id == harness.id && status.state == AcpAuthState::SignedIn
            });
        let catalog = decode(result["catalogs"][&harness.id].clone()).ok();
        let preset = preset_for_harness(
            &harness,
            catalog.as_ref(),
            ready && harness.enabled && signed_in,
        );
        if store::get::<ProviderPreset, _>(host, "providers_reg", &preset.id)
            .await?
            .as_ref()
            != Some(&preset)
        {
            let req = RegisterProviderReq { preset };
            let _ = call_void(host, services::PROVIDERS, "register_provider", &req).await;
        }
    }
    Ok(())
}
