use nacho_contracts::acp_remote::{AcpAuthState, AcpHostReadiness, ListAcpRemoteRes};
use nacho_contracts::providers::{ProviderPreset, RegisterProviderReq};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api::{emit_updated, preset_for_harness};
use crate::host::{Host, HostError, call_void, decode};
use crate::store;

#[derive(serde::Deserialize, serde::Serialize, PartialEq)]
pub(crate) struct Projection {
    #[serde(flatten)]
    pub snapshot: ListAcpRemoteRes,
    #[serde(default)]
    pub dismissed: std::collections::BTreeMap<String, String>,
}

pub(crate) async fn runtime<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    Ok(store::get::<String, _>(host, "runtimes", "default")
        .await?
        .filter(|id| id != "local"))
}

pub(crate) async fn selected<H: Host>(host: &H) -> Result<bool, HostError> {
    Ok(runtime(host).await?.is_some())
}

pub(crate) async fn cached<H: Host>(
    host: &H,
    runtime: &str,
) -> Result<Option<Projection>, HostError> {
    store::get(
        host,
        crate::manifest::NAMESPACE,
        &format!("projection:{runtime}"),
    )
    .await
}

pub(crate) async fn forward<H: Host>(
    host: &H,
    runtime: &str,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let list = service == services::ACP_REMOTE && method == "list";
    let refresh = !matches!(method, "list" | "read_usage_limits" | "list_models");
    let input = if list {
        json!({"include_catalogs":true})
    } else {
        input
    };
    let request = json!({
        "service":service,"method":method,"input":input,"include_acp_projection":refresh
    });
    let mut result = host
        .call(services::RUNTIMES, "pool_operation", request)
        .await?;
    if list {
        project(host, runtime, &result).await?;
    } else if refresh {
        if let Some(snapshot) = result.get("acp_projection") {
            project(host, runtime, snapshot).await?;
            return Ok(result["result"].take());
        }
        let request = json!({"service":services::ACP_REMOTE,"method":"list","input":{"include_catalogs":true}});
        if let Ok(snapshot) = host
            .call(services::RUNTIMES, "pool_operation", request)
            .await
        {
            project(host, runtime, &snapshot).await?;
        }
    }
    Ok(result)
}

async fn project<H: Host>(host: &H, runtime: &str, result: &Value) -> Result<(), HostError> {
    let projection: Projection = decode(result.clone())?;
    if cached(host, runtime).await?.as_ref() != Some(&projection) {
        store::put(
            host,
            crate::manifest::NAMESPACE,
            &format!("projection:{runtime}"),
            &projection,
        )
        .await?;
        emit_updated(host).await?;
    }
    let snapshot = projection.snapshot;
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
