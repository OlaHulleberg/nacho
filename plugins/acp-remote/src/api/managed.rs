use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpHarnessVersionStatus, AcpHostReadiness, AcpUpdatePhase, ListAcpRemoteRes,
};
use nacho_contracts::managed_updates::{ManagedUpdate, ManagedUpdateReq, UpdateStatus};
use serde_json::{Value, json};

use crate::cloud;
use crate::host::{Host, HostError, decode, encode};
use crate::manifest::UPDATE_SERVICE;
use crate::updates;

pub(super) async fn dispatch<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if method == "list" && input["sidebar_only"] == true {
        return Ok(json!([]));
    }
    if let Some(runtime) = cloud::runtime(host).await? {
        if method == "list"
            && let Some(view) = cloud::cached(host, &runtime).await?
        {
            return encode(&items(&view.snapshot));
        }
        return cloud::forward(host, &runtime, UPDATE_SERVICE, method, input).await;
    }
    let items = items(&super::build_snapshot(host).await?);
    if method == "list" {
        return encode(&items);
    }
    let req: ManagedUpdateReq = decode(input)?;
    let item = items
        .iter()
        .find(|item| item.id == req.id)
        .ok_or_else(|| HostError::new("missing_harness", "This CLI is no longer active."))?;
    let payload = json!({"harness_id":req.id, "force":true, "latest_version":item.latest_version});
    match method {
        "check" => encode(&super::action_check_versions(host, &payload).await?),
        "apply" if item.can_apply => encode(&super::action_update_harness(host, &payload).await?),
        "dismiss" => updates::dismiss_update_rpc(host, payload).await,
        _ => Err(super::unknown(UPDATE_SERVICE, method)),
    }
}

fn items(snapshot: &ListAcpRemoteRes) -> Vec<ManagedUpdate> {
    let Some(host) = snapshot.hosts.iter().find(|h| {
        h.id == snapshot.active_host_id && h.enabled && h.readiness == AcpHostReadiness::Ready
    }) else {
        return Vec::new();
    };
    snapshot
        .harnesses
        .iter()
        .filter(|h| h.enabled && h.update.is_some())
        .filter_map(|h| {
            let state = snapshot
                .version_statuses
                .iter()
                .find(|s| s.harness_id == h.id);
            if state.is_some_and(|s| !s.installed) {
                return None;
            }
            Some(item(h, &host.label, state))
        })
        .collect()
}

fn item(
    harness: &AcpHarnessProfile,
    target: &str,
    state: Option<&AcpHarnessVersionStatus>,
) -> ManagedUpdate {
    let status = match state.map(|s| &s.phase) {
        Some(AcpUpdatePhase::Updating) => UpdateStatus::Updating,
        Some(AcpUpdatePhase::Failed | AcpUpdatePhase::Unchanged) => UpdateStatus::Failed,
        _ if state.is_some_and(|s| s.update_available) => UpdateStatus::Available,
        _ if state.is_some_and(|s| s.latest_version.is_some() && s.installed_version.is_some()) => {
            UpdateStatus::Current
        }
        _ => UpdateStatus::Unchecked,
    };
    let can_apply = matches!(status, UpdateStatus::Available | UpdateStatus::Failed)
        && harness
            .update
            .as_ref()
            .and_then(|u| u.update_command.as_deref())
            .is_some_and(|cmd| !cmd.trim().is_empty());
    ManagedUpdate {
        id: harness.id.clone(),
        label: harness.label.clone(),
        category: "CLI".into(),
        target: target.into(),
        current_version: state.and_then(|s| s.installed_version.clone()),
        latest_version: state.and_then(|s| s.latest_version.clone()),
        status,
        can_apply,
        message: state.and_then(|s| s.message.clone()),
        ..Default::default()
    }
}
