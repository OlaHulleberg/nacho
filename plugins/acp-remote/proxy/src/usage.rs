use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpProxyUsageLimitsRes, AcpUsageLimitsProbe,
};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::auth;
use crate::integrations;
use crate::models::{parse_control_initialize_catalog, probe_catalog};
use crate::probe_cache::ObservedCatalog;
use crate::probe_pool::{ProbeError, ProbeProtocol, ProbeSpec};
use crate::state::ProxyState;
use crate::usage_parse::{
    parse_acp_ext_account_read, parse_control_get_usage, parse_integration_usage_limits,
    parse_jsonrpc_rate_limits,
};

const USAGE_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) async fn probe_usage_limits(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    force: bool,
) -> Result<AcpProxyUsageLimitsRes, String> {
    if matches!(harness.launch.usage_limits_probe, AcpUsageLimitsProbe::None) {
        return Ok(AcpProxyUsageLimitsRes {
            banked_resets: None,
            plan: None,
            windows: Vec::new(),
            detail: Some("Usage limits probe not configured".to_owned()),
        });
    }
    let guard = crate::readiness::ready_command(state, harness).await?;
    if !auth::binary_exists_with(&harness.command, &harness.launch.extra_path_dirs) {
        return Ok(AcpProxyUsageLimitsRes {
            banked_resets: None,
            plan: None,
            windows: Vec::new(),
            detail: Some("Not installed".to_owned()),
        });
    }
    let task_state = state.clone();
    let task_harness = harness.clone();
    state
        .probe_cache
        .get_or_fetch_usage(harness, force, move || async move {
            let _guard = guard;
            probe_usage_limits_live(&task_state, &task_harness).await
        })
        .await
}

async fn probe_usage_limits_live(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> Result<AcpProxyUsageLimitsRes, String> {
    match &harness.launch.usage_limits_probe {
        AcpUsageLimitsProbe::None => Ok(AcpProxyUsageLimitsRes {
            banked_resets: None,
            plan: None,
            windows: Vec::new(),
            detail: Some("Usage limits probe not configured".to_owned()),
        }),
        AcpUsageLimitsProbe::JsonRpcRateLimitsRead { args } => {
            probe_jsonrpc_rate_limits(state, harness, args).await
        }
        AcpUsageLimitsProbe::ControlGetUsage { args } => {
            probe_control_get_usage(state, harness, args).await
        }
        AcpUsageLimitsProbe::IntegrationApiGet { path } => {
            probe_integration_api(state, harness, path).await
        }
        AcpUsageLimitsProbe::AcpExtMethod { method } => {
            probe_acp_ext_method(state, harness, method).await
        }
    }
}

async fn probe_jsonrpc_rate_limits(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpProxyUsageLimitsRes, String> {
    let spec = ProbeSpec {
        harness,
        protocol: ProbeProtocol::JsonRpcServer,
        args,
        timeout: USAGE_PROBE_TIMEOUT,
    };
    state
        .probe_pool
        .run(spec, |proc, _reused| {
            Box::pin(async move {
                let req_id = proc.next_id();
                let read_req = json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "account/rateLimits/read",
                    "params": { "excludeResetCreditDetails": true },
                });
                proc.write_line(&read_req).await?;
                let resp = proc
                    .wait_matching(USAGE_PROBE_TIMEOUT, "usage probe", |v| {
                        v.get("id").and_then(Value::as_u64) == Some(req_id)
                    })
                    .await?;
                if let Some(err) = resp.get("error") {
                    let msg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("rateLimits read error");
                    return Err(ProbeError::Application(msg.to_owned()));
                }
                let result = resp.get("result").cloned().unwrap_or(Value::Null);
                Ok(parse_jsonrpc_rate_limits(&result))
            })
        })
        .await
}

async fn probe_control_get_usage(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpProxyUsageLimitsRes, String> {
    let models_epoch = state.probe_cache.models_epoch(&harness.id).await;
    let spec = ProbeSpec {
        harness,
        protocol: ProbeProtocol::ControlStream,
        args,
        timeout: USAGE_PROBE_TIMEOUT,
    };
    state
        .probe_pool
        .run(spec, |proc, reused| {
            let st = state.clone();
            let h = harness.clone();
            Box::pin(async move {
                maybe_cache_control_init_models(&st, &h, models_epoch, proc, reused).await;
                call_control_get_usage(proc).await
            })
        })
        .await
}

async fn maybe_cache_control_init_models(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    models_epoch: u64,
    proc: &crate::probe_pool::WarmProbeProcess,
    reused: bool,
) {
    if reused {
        return;
    }
    if let (Some(init), Some(observed_at)) = (proc.init_payload.as_ref(), proc.init_observed_at) {
        let catalog = parse_control_initialize_catalog(init);
        state
            .probe_cache
            .populate_models_opportunistic(
                harness,
                ObservedCatalog {
                    expected_epoch: models_epoch,
                    catalog,
                    observed_at,
                },
            )
            .await;
    }
}

async fn call_control_get_usage(
    proc: &mut crate::probe_pool::WarmProbeProcess,
) -> Result<AcpProxyUsageLimitsRes, ProbeError> {
    let req_id = format!("nacho-usage-{}", proc.next_id());
    let req = json!({
        "type": "control_request",
        "request_id": req_id,
        "request": { "subtype": "get_usage", "skip_behaviors": true },
    });
    proc.write_line(&req).await?;
    let resp = proc
        .wait_matching(USAGE_PROBE_TIMEOUT, "usage probe", |v| {
            v.get("type").and_then(Value::as_str) == Some("control_response")
                && v.pointer("/response/request_id").and_then(Value::as_str) == Some(req_id.as_str())
        })
        .await?;
    if resp.pointer("/response/subtype").and_then(Value::as_str) == Some("error") {
        let msg = resp
            .pointer("/response/error")
            .and_then(Value::as_str)
            .unwrap_or("control get_usage failed");
        return Err(ProbeError::Application(msg.to_owned()));
    }
    Ok(parse_control_get_usage(&resp))
}

async fn probe_integration_api(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    path: &str,
) -> Result<AcpProxyUsageLimitsRes, String> {
    let (status, body) = integrations::get_json_path(state, harness, path).await?;
    if status >= 400 {
        return Err(format!("usage limits endpoint returned HTTP {status}"));
    }
    parse_integration_usage_limits(&body)
}

async fn probe_acp_ext_method(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    method: &str,
) -> Result<AcpProxyUsageLimitsRes, String> {
    let models_epoch = state.probe_cache.models_epoch(&harness.id).await;
    let mut args = harness.launch.base_args.clone();
    args.extend(harness.args.iter().cloned());
    let spec = ProbeSpec {
        harness,
        protocol: ProbeProtocol::AcpStdio,
        args: &args,
        timeout: USAGE_PROBE_TIMEOUT,
    };
    state
        .probe_pool
        .run(spec, |proc, _reused| {
            let st = state.clone();
            let h = harness.clone();
            let m = method.to_owned();
            Box::pin(async move {
                if let Some(cached_sid) = proc.acp_session_id.clone() {
                    match call_acp_ext_usage(proc, &m, Some(&cached_sid)).await {
                        Ok(res) => return Ok(res),
                        Err(ProbeError::Application(_)) => {
                            proc.acp_session_id = None;
                        }
                        Err(err) => return Err(err),
                    }
                }
                let sid = open_acp_probe_session(&st, &h, models_epoch, proc).await?;
                proc.acp_session_id = sid.clone();
                call_acp_ext_usage(proc, &m, sid.as_deref()).await
            })
        })
        .await
}

async fn open_acp_probe_session(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    models_epoch: u64,
    proc: &mut crate::probe_pool::WarmProbeProcess,
) -> Result<Option<String>, ProbeError> {
    let create_id = proc.next_id();
    let create = json!({
        "jsonrpc": "2.0",
        "id": create_id,
        "method": "session/new",
        "params": {
            "cwd": std::env::temp_dir().to_string_lossy().into_owned(),
            "mcpServers": []
        },
    });
    proc.write_line(&create).await?;
    let session_resp = proc
        .wait_matching(USAGE_PROBE_TIMEOUT, "usage probe", |v| {
            v.get("id").and_then(Value::as_u64) == Some(create_id)
        })
        .await?;
    if let Some(err) = session_resp.get("error") {
        return Err(ProbeError::Application(format!("ACP session/new failed: {err}")));
    }
    let observed_at = Instant::now();
    let session_result = session_resp.get("result").cloned().unwrap_or(Value::Null);
    let catalog = probe_catalog(harness, proc.init_payload.as_ref(), &session_result);
    state
        .probe_cache
        .populate_models_opportunistic(
            harness,
            ObservedCatalog {
                expected_epoch: models_epoch,
                catalog,
                observed_at,
            },
        )
        .await;
    Ok(session_result
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned))
}

async fn call_acp_ext_usage(
    proc: &mut crate::probe_pool::WarmProbeProcess,
    method: &str,
    sid: Option<&str>,
) -> Result<AcpProxyUsageLimitsRes, ProbeError> {
    let params = match sid {
        Some(id) => json!({ "sessionId": id }),
        None => json!({}),
    };
    let read_id = proc.next_id();
    let read = json!({
        "jsonrpc": "2.0",
        "id": read_id,
        "method": method,
        "params": params,
    });
    proc.write_line(&read).await?;
    let resp = proc
        .wait_matching(USAGE_PROBE_TIMEOUT, "usage probe", |v| {
            v.get("id").and_then(Value::as_u64) == Some(read_id)
        })
        .await?;
    if let Some(err) = resp.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("ACP extension error");
        return Err(ProbeError::Application(msg.to_owned()));
    }
    let result = resp.get("result").cloned().unwrap_or(Value::Null);
    Ok(parse_acp_ext_account_read(&result))
}
