use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpHarnessVersionStatus, AcpHostReadiness, AcpUpdatePhase, ListAcpRemoteRes,
};
use nacho_contracts::managed_updates::{
    ManagedUpdate, ManagedUpdateItemRes, ManagedUpdateOutcome as Outcome, ManagedUpdateReq,
    ManagedUpdateRes, UpdateStatus,
};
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
        if matches!(
            method,
            "list"
                | "check"
                | "apply"
                | "dismiss"
                | "set_policy"
                | "force_pause_update"
                | "cancel_update"
        ) {
            return cloud::forward(host, &runtime, UPDATE_SERVICE, method, input).await;
        }
        return Err(super::unknown(UPDATE_SERVICE, method));
    }
    let items = items(&super::build_snapshot(host).await?);
    if method == "list" {
        return encode(&items);
    }
    let req: ManagedUpdateReq = decode(input)?;
    if method == "check" {
        return check_managed(host, &items, &req).await;
    }
    let item = items
        .iter()
        .find(|item| item.id == req.id)
        .ok_or_else(|| HostError::new("missing_harness", "This CLI is no longer active."))?;
    let payload = json!({"harness_id":req.id, "force":true, "latest_version":item.latest_version});
    let apply_allowed = item.can_apply || item.status == UpdateStatus::Updating;
    match method {
        "apply" if apply_allowed => apply(host, &req.id, req.background).await,
        "dismiss" => updates::dismiss_update_rpc(host, payload).await,
        _ => Err(super::unknown(UPDATE_SERVICE, method)),
    }
}

async fn check_managed<H: Host>(
    host: &H,
    items: &[ManagedUpdate],
    req: &ManagedUpdateReq,
) -> Result<Value, HostError> {
    let batched = req.id == "*" || !req.ids.is_empty();
    let wanted: Vec<String> = if batched {
        if req.ids.is_empty() {
            items.iter().map(|item| item.id.clone()).collect()
        } else {
            items
                .iter()
                .filter(|item| req.ids.iter().any(|id| id == &item.id))
                .map(|item| item.id.clone())
                .collect()
        }
    } else if items.iter().any(|item| item.id == req.id) {
        vec![req.id.clone()]
    } else {
        return Err(HostError::new(
            "missing_harness",
            "This CLI is no longer active.",
        ));
    };
    if wanted.is_empty() {
        return encode(&ManagedUpdateRes {
            ok: true,
            outcome: Outcome::Skipped,
            message: Some("No active CLIs to check.".into()),
            items: Vec::new(),
        });
    }
    let force = !req.background;
    let statuses = match updates::check_versions_batch(host, Some(&wanted), force).await {
        Ok(statuses) => statuses,
        Err(err) => {
            return encode(&ManagedUpdateRes {
                ok: false,
                outcome: Outcome::Failed,
                message: Some(err.message),
                items: Vec::new(),
            });
        }
    };
    encode(&format_check_res(&wanted, &statuses, batched))
}

fn format_check_res(
    wanted: &[String],
    statuses: &[AcpHarnessVersionStatus],
    batched: bool,
) -> ManagedUpdateRes {
    let mut outdated = 0usize;
    let mut item_results = Vec::new();
    for id in wanted {
        let avail = statuses
            .iter()
            .find(|s| &s.harness_id == id)
            .is_some_and(|s| s.update_available);
        if avail {
            outdated += 1;
        }
        if batched {
            item_results.push(ManagedUpdateItemRes {
                id: id.clone(),
                ok: true,
                outcome: if avail {
                    Outcome::Applied
                } else {
                    Outcome::UpToDate
                },
                message: None,
            });
        }
    }
    let message = match outdated {
        0 => "All installed CLIs are up to date".to_owned(),
        1 => "1 CLI update available".to_owned(),
        n => format!("{n} CLI updates available"),
    };
    ManagedUpdateRes {
        ok: true,
        outcome: if outdated > 0 {
            Outcome::Applied
        } else {
            Outcome::UpToDate
        },
        message: Some(message),
        items: item_results,
    }
}

async fn apply<H: Host>(
    host: &H,
    id: &str,
    background: bool,
) -> Result<Value, HostError> {
    let (outcome, message) = match updates::update_harness_with_mode(host, id, background).await {
        Ok(None) => (
            Outcome::Skipped,
            Some("Host is asleep; update skipped.".to_owned()),
        ),
        Err(err) if err.code == "acp_update_busy" => (Outcome::DeferredBusy, Some(err.message)),
        Err(err) => (Outcome::Failed, Some(err.message)),
        Ok(Some(status)) => match status.phase {
            AcpUpdatePhase::Failed | AcpUpdatePhase::Unchanged => (Outcome::Failed, status.message),
            _ => (Outcome::Applied, status.message),
        },
    };
    encode(&ManagedUpdateRes {
        ok: outcome != Outcome::Failed,
        outcome,
        message,
        items: Vec::new(),
    })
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
    let auto_update = harness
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
        auto_update,
        can_apply: auto_update && matches!(status, UpdateStatus::Available | UpdateStatus::Failed),
        message: state.and_then(|s| s.message.clone()),
        ..Default::default()
    }
}
