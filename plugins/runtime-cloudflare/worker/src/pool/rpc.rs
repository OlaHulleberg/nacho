use futures_util::FutureExt;
use nacho_contracts::acp_remote::AcpRemoteConfig;
use nacho_contracts::sandbox::{RecordSandboxUsageReq, SandboxUsageSnapshot};
use nacho_contracts::services;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Request, Response, SqlStorage, State};

use super::ledger::{self, ACP, POLICY, Receipt};
use super::{Edit, fingerprint, projection};
use crate::alarm::Owner;
use crate::worker_app::{json_failure, json_response, worker_failure};

#[derive(Deserialize)]
struct Usage {
    operation_id: String,
    #[serde(flatten)]
    record: RecordSandboxUsageReq,
}

pub(crate) async fn dispatch(
    kernel: &Kernel,
    state: &State,
    owner: &Owner,
    method: &str,
    req: &mut Request,
) -> Result<Response, KernelError> {
    match (req.method().as_ref(), method) {
        ("GET", "projection") => {
            let url = req.url().map_err(worker_failure)?;
            let now_ms = url
                .query_pairs()
                .find(|(k, _)| k == "now_ms")
                .map(|(_, v)| v.parse());
            let Ok(now_ms) = now_ms.transpose() else {
                return invalid();
            };
            let sql = state.storage().sql();
            if !active(kernel, services::STORAGE) {
                return unavailable();
            }
            json_response(&projection::snapshot(kernel, &sql, now_ms).await?, 200)
        }
        ("POST", "manage") => {
            let body = req.text().await.map_err(worker_failure)?;
            super::management::manage(
                kernel,
                &state.storage().sql(),
                owner,
                serde_json::from_str(&body).map_err(json_failure)?,
            )
            .await
        }
        ("POST", "apply") => {
            let body = req.text().await.map_err(worker_failure)?;
            match serde_json::from_str::<Edit>(&body) {
                Ok(edit) if edit.patch.valid() => apply(&state.storage().sql(), kernel, edit),
                _ => invalid(),
            }
        }
        ("POST", "record_usage") => {
            let body = req.text().await.map_err(worker_failure)?;
            match serde_json::from_str(&body) {
                Ok(value) => usage_request(kernel, state, value),
                Err(_) => invalid(),
            }
        }
        _ => json_response(&json!({"error":"not_found"}), 404),
    }
}

fn active(kernel: &Kernel, service: &str) -> bool {
    !kernel
        .providers_for_services(&[service.to_owned()])
        .is_empty()
}

fn unavailable() -> Result<Response, KernelError> {
    json_response(&json!({"error":"pool_service_unavailable"}), 503)
}

pub(crate) fn usage_request(
    kernel: &Kernel,
    state: &State,
    value: Value,
) -> Result<Response, KernelError> {
    if !active(kernel, services::STORAGE) {
        return unavailable();
    }
    match serde_json::from_value(value) {
        Ok(usage) => record_usage(&state.storage().sql(), kernel, usage),
        Err(_) => invalid(),
    }
}

fn invalid() -> Result<Response, KernelError> {
    json_response(&json!({"error":"invalid_pool_request"}), 400)
}

fn replay(sql: &SqlStorage, id: &str, digest: &str) -> Result<Option<Response>, KernelError> {
    if id.trim().is_empty() || id.len() > 256 {
        return invalid().map(Some);
    }
    let Some(receipt) = ledger::receipt(sql, id)? else {
        return Ok(None);
    };
    if receipt.digest != digest {
        return json_response(&json!({"error":"operation_id_reused"}), 409).map(Some);
    }
    json_response(&receipt.result, 200).map(Some)
}

pub(super) fn apply(
    sql: &SqlStorage,
    kernel: &Kernel,
    edit: Edit,
) -> Result<Response, KernelError> {
    if !active(kernel, services::STORAGE) {
        return unavailable();
    }
    let digest = fingerprint("apply", &edit).map_err(json_failure)?;
    let id = &edit.operation_id;
    if let Some(response) = replay(sql, id, &digest)? {
        return Ok(response);
    }
    let revision = ledger::revision(sql)?;
    if revision != edit.expected_revision {
        return json_response(
            &json!({"error":"revision_conflict","revision":revision}),
            409,
        );
    }
    let patch = edit.patch;
    if (patch.sandbox() && !active(kernel, services::SANDBOXES))
        || (patch.acp() && !active(kernel, services::ACP_REMOTE))
    {
        return unavailable();
    }
    let mut rows = vec![ledger::revision_row(revision + 1)];
    if patch.acp() {
        let config = ledger::read(sql, ACP)?.unwrap_or_else(|| json!({}));
        serde_json::from_value::<AcpRemoteConfig>(config.clone()).map_err(json_failure)?;
        rows.push((ACP.0, ACP.1, patch.update_acp(config)));
    }
    if patch.sandbox() {
        let policy = ledger::read(sql, POLICY)?.unwrap_or_default();
        rows.push((POLICY.0, POLICY.1, json!(patch.update_pool(policy))));
    }
    let result = json!({"revision":revision + 1});
    json_response(
        &ledger::commit(sql, id, Receipt { digest, result }, rows)?,
        200,
    )
}

fn record_usage(sql: &SqlStorage, kernel: &Kernel, usage: Usage) -> Result<Response, KernelError> {
    let id = &usage.operation_id;
    let record = usage.record;
    if record.provider_id.trim().is_empty()
        || record
            .period
            .as_ref()
            .is_some_and(|p| p.is_empty() || p.contains(':'))
    {
        return invalid();
    }
    let digest = fingerprint("record_usage", &record).map_err(json_failure)?;
    if let Some(response) = replay(sql, id, &digest)? {
        return Ok(response);
    }
    if !active(kernel, services::SANDBOXES) {
        return unavailable();
    }
    let preview = kernel.call_service(
        services::SANDBOXES,
        "preview_usage",
        Payload::json(&record)?,
    );
    let snapshot: SandboxUsageSnapshot = preview
        .now_or_never()
        .ok_or_else(|| KernelError::plugin("pool", "Usage preview must be synchronous"))??
        .parse_json()?;
    let key = format!("{}:{}", snapshot.period, record.provider_id);
    let result = json!(snapshot);
    let rows = vec![("sandbox_usage", key.as_str(), result.clone())];
    json_response(
        &ledger::commit(sql, id, Receipt { digest, result }, rows)?,
        200,
    )
}
