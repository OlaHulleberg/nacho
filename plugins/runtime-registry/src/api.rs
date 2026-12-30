use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::agent::{ResumeReq, RunTurnReq, SteerReq};
use nacho_contracts::projects::{GitDiffRes, GitStatusRes};
use nacho_contracts::runtime::{
    ComputeSessionReq, ComputeStatus, GetThreadRuntimeReq, ListRuntimesRes, ListThreadRuntimesRes,
    RegisterRuntimeReq, RemoteGitDiffReq, RuntimeDecisionActionReq,
    RuntimeReadiness, RuntimeTarget, SetDefaultRuntimeReq, SetRuntimeEnabledReq,
    SetThreadRuntimeReq, ThreadRuntimeRes, UnregisterRuntimeReq,
};
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, TurnStatusReq};
use nacho_contracts::topics;
use serde::Deserialize;
use serde::Serialize;
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::{
    DEFAULT_KEY, DISABLED_KEY, ID, LOCAL, NAMESPACE, TARGETS_KEY, THREADS_NAMESPACE,
};
use crate::store;

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::RUNTIMES {
        return Err(unknown(service, method));
    }
    match method {
        "pool_operation" => pool_operation(host, input).await,
        "register" => register(host, decode(input)?).await,
        "unregister" => unregister(host, decode(input)?).await,
        "list" => list(host).await,
        "set_default" => set_default(host, decode(input)?).await,
        "set_enabled" => set_enabled(host, decode(input)?).await,
        "get_thread_runtime" => get_thread_runtime(host, decode(input)?).await,
        "set_thread_runtime" => set_thread_runtime(host, decode(input)?).await,
        "list_thread_runtimes" => list_thread_runtimes(host).await,
        _ => dispatch_compute(host, method, input).await,
    }
}

async fn dispatch_compute<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "run_turn" => run_turn(host, input).await,
        "resume" => resume(host, decode(input)?).await,
        "steer" => steer(host, input).await,
        "hydrate_before" | "followups_read" | "followups_apply" => {
            followups(host, method, input).await
        }
        "cancel_turn" => cancel_turn(host, decode(input)?).await,
        "turn_status" => turn_status(host, decode(input)?).await,
        "compute_status" => compute_status(host, decode(input)?).await,
        "sleep_compute" => sleep_compute(host, decode(input)?).await,
        "remote_git_status" => remote_git_status(host, decode(input)?).await,
        "remote_git_diff" => remote_git_diff(host, decode(input)?).await,
        "decision_action" => decision_action(host, decode(input)?).await,
        _ => Err(unknown(services::RUNTIMES, method)),
    }
}

async fn register<H: Host>(host: &H, request: RegisterRuntimeReq) -> Result<Value, HostError> {
    let mut targets = load_targets(host).await?;
    targets.insert(request.target.id.clone(), request.target);
    store::put(host, NAMESPACE, TARGETS_KEY, &targets).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn unregister<H: Host>(host: &H, request: UnregisterRuntimeReq) -> Result<Value, HostError> {
    let mut targets = load_targets(host).await?;
    targets.remove(&request.id);
    store::put(host, NAMESPACE, TARGETS_KEY, &targets).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn list<H: Host>(host: &H) -> Result<Value, HostError> {
    let (runtimes, default_runtime_id) = snapshot(host).await?;
    encode(&ListRuntimesRes {
        runtimes,
        default_runtime_id,
    })
}

async fn set_default<H: Host>(host: &H, request: SetDefaultRuntimeReq) -> Result<Value, HostError> {
    store::put(host, NAMESPACE, DEFAULT_KEY, &request.runtime_id).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn set_enabled<H: Host>(host: &H, request: SetRuntimeEnabledReq) -> Result<Value, HostError> {
    let mut disabled = load_disabled(host).await?;
    if request.enabled {
        disabled.remove(&request.runtime_id);
    } else {
        disabled.insert(request.runtime_id.clone());
    }
    store::put(host, NAMESPACE, DISABLED_KEY, &disabled).await?;
    let (runtimes, default_id) = snapshot(host).await?;
    if !request.enabled && default_id != request.runtime_id {
        store::put(host, NAMESPACE, DEFAULT_KEY, &default_id).await?;
    } else if !request.enabled
        && let Some(alt) = runtimes
            .iter()
            .find(|t| t.enabled && t.readiness == RuntimeReadiness::Ready)
    {
        store::put(host, NAMESPACE, DEFAULT_KEY, &alt.id).await?;
    }
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn get_thread_runtime<H: Host>(
    host: &H,
    request: GetThreadRuntimeReq,
) -> Result<Value, HostError> {
    let runtime_id = match store::get(host, THREADS_NAMESPACE, &request.session_id).await? {
        Some(id) => id,
        None => snapshot(host).await?.1,
    };
    if runtime_id == LOCAL {
        zone_gate(host, &request.session_id, "runtime.allow_local", None).await?
    }
    encode(&ThreadRuntimeRes {
        session_id: request.session_id,
        runtime_id,
    })
}

async fn set_thread_runtime<H: Host>(
    host: &H,
    request: SetThreadRuntimeReq,
) -> Result<Value, HostError> {
    if request.runtime_id == LOCAL {
        zone_gate(host, &request.session_id, "runtime.allow_local", None).await?
    }
    store::put(
        host,
        THREADS_NAMESPACE,
        &request.session_id,
        &request.runtime_id,
    )
    .await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn list_thread_runtimes<H: Host>(host: &H) -> Result<Value, HostError> {
    let assignments = store::list_map(host, THREADS_NAMESPACE).await?;
    encode(&ListThreadRuntimesRes { assignments })
}

async fn run_turn<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let session_id = RunTurnReq::deserialize(&input)
        .map_err(|error| HostError::new("deserialize", error.to_string()))?
        .session_id;
    let target = target_for_thread(host, &session_id).await?;
    if target.id == LOCAL {
        zone_gate(host, &session_id, "runtime.allow_local", None).await?;
    }
    store::put(host, THREADS_NAMESPACE, &session_id, &target.id).await?;
    emit_updated(host).await?;
    forward_turn(host, &target, "run_turn", input).await
}

async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<Value, HostError> {
    let target = target_for_thread(host, &request.session_id).await?;
    if target.id == LOCAL {
        zone_gate(host, &request.session_id, "runtime.allow_local", None).await?;
    }
    forward_turn(host, &target, "resume", encode(&request)?).await
}

async fn steer<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let session_id = SteerReq::deserialize(&input)
        .map_err(|error| HostError::new("deserialize", error.to_string()))?
        .session_id;
    forward_turn_call(host, &session_id, "steer", &input).await
}

async fn followups<H: Host>(host: &H, method: &str, input: Value) -> Result<Value, HostError> {
    let session_id = input
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| HostError::new("invalid_request", "missing session_id"))?
        .to_owned();
    forward_turn_call(host, &session_id, method, &input).await
}

async fn cancel_turn<H: Host>(host: &H, request: CancelTurnReq) -> Result<Value, HostError> {
    forward_turn_call(host, &request.session_id, "cancel_turn", &request).await
}

async fn turn_status<H: Host>(host: &H, request: TurnStatusReq) -> Result<Value, HostError> {
    forward_turn_call(host, &request.session_id, "turn_status", &request).await
}

async fn forward_turn_call<H, Req>(
    host: &H,
    session_id: &str,
    method: &str,
    request: &Req,
) -> Result<Value, HostError>
where
    H: Host,
    Req: Serialize,
{
    let target = match target_for_thread(host, session_id).await {
        Ok(target) => target,
        Err(error) if error.code == "no_runtimes" => {
            zone_gate(host, session_id, "runtime.allow_local", None).await?;
            return forward(host, services::LOOP, method, request).await;
        }
        Err(error) => return Err(error),
    };
    if target.id == LOCAL {
        zone_gate(host, session_id, "runtime.allow_local", None).await?
    }
    match forward_turn(host, &target, method, encode(request)?).await {
        Err(error) if target.id == LOCAL && is_unknown_method(&error) => {
            forward(host, services::LOOP, method, request).await
        }
        other => other,
    }
}

async fn forward_turn(
    host: &impl Host,
    target: &RuntimeTarget,
    method: &str,
    mut input: Value,
) -> Result<Value, HostError> {
    if target.id != LOCAL {
        crate::images::prepare(host, method, &mut input).await?;
    }
    match host.call(&target.service, method, input).await {
        Err(error) if target.id != LOCAL && runtime_missing(&error) => {
            Err(unavailable(&target.id, &error.message))
        }
        result => result,
    }
}

fn runtime_missing(error: &HostError) -> bool {
    matches!(
        error.code.as_str(),
        "service_not_found"
            | "unknown_service"
            | "unknown"
            | "unknown_method"
            | "kernel"
            | "runtime_unavailable"
    ) || error.message.contains("service not found")
        || error.message.contains("unknown call")
        || (error.message.contains("service 'service.")
            && error.message.contains("' not found"))
}

fn unavailable(id: &str, reason: &str) -> HostError {
    HostError::new(
        "runtime_unavailable",
        format!("Runtime {id} is unavailable. Enable or reconnect it and retry. {reason}"),
    )
}

fn is_unknown_method(error: &HostError) -> bool {
    error.code == "unknown_method"
        || error.message.contains("[unknown_method]")
        || error.message.contains("unsupported call")
}

async fn compute_status<H: Host>(
    host: &H,
    request: ComputeSessionReq,
) -> Result<Value, HostError> {
    let Ok(target) = target_for_thread(host, &request.session_id).await else {
        return encode(&ComputeStatus::default());
    };
    match forward(host, &target.service, "compute_status", &request).await {
        Ok(value) => Ok(value),
        Err(_) => encode(&ComputeStatus {
            session_id: request.session_id,
            runtime_id: target.id,
            ..ComputeStatus::default()
        }),
    }
}

async fn sleep_compute<H: Host>(
    host: &H,
    request: ComputeSessionReq,
) -> Result<Value, HostError> {
    let target = target_for_thread(host, &request.session_id).await?;
    forward(host, &target.service, "sleep_compute", &request).await
}

async fn remote_git_status<H: Host>(
    host: &H,
    request: ComputeSessionReq,
) -> Result<Value, HostError> {
    let Ok(target) = target_for_thread(host, &request.session_id).await else {
        return encode(&GitStatusRes::default());
    };
    match forward(host, &target.service, "remote_git_status", &request).await {
        Ok(value) => Ok(value),
        Err(_) => encode(&GitStatusRes::default()),
    }
}

async fn decision_action<H: Host>(
    host: &H,
    request: RuntimeDecisionActionReq,
) -> Result<Value, HostError> {
    let target = if request.runtime_id.trim().is_empty() {
        let root = if request.root_session_id.trim().is_empty() {
            request.session_id.as_deref().unwrap_or_default()
        } else {
            request.root_session_id.as_str()
        };
        if root.trim().is_empty() {
            return Err(HostError::new(
                "invalid_request",
                "Cloud decision action is missing its thread.",
            ));
        }
        target_for_thread(host, root).await?
    } else {
        let (runtimes, _) = snapshot(host).await?;
        runtimes
            .into_iter()
            .find(|target| {
                target.id == request.runtime_id
                    && target.enabled
                    && target.readiness == RuntimeReadiness::Ready
            })
            .ok_or_else(|| {
                unavailable(
                    &request.runtime_id,
                    "The runtime that owns this decision is not ready.",
                )
            })?
    };
    forward(host, &target.service, "decision_action", &request).await
}

async fn remote_git_diff<H: Host>(
    host: &H,
    request: RemoteGitDiffReq,
) -> Result<Value, HostError> {
    let Ok(target) = target_for_thread(host, &request.session_id).await else {
        return encode(&GitDiffRes::default());
    };
    match forward(host, &target.service, "remote_git_diff", &request).await {
        Ok(value) => Ok(value),
        Err(_) => encode(&GitDiffRes::default()),
    }
}

async fn forward<H, Req>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<Value, HostError>
where
    H: Host,
    Req: Serialize,
{
    host.call(service, method, encode(request)?).await
}

async fn target_for_thread<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<RuntimeTarget, HostError> {
    let (runtimes, default_id) = snapshot(host).await?;
    let assigned: Option<String> = store::get(host, THREADS_NAMESPACE, session_id).await?;
    if let Some(id) = assigned {
        let target = runtimes.iter().find(|t| t.id == id && t.enabled);
        if id != LOCAL {
            return target
                .filter(|t| t.readiness == RuntimeReadiness::Ready)
                .cloned()
                .ok_or_else(|| unavailable(&id, "The assigned runtime is not ready."));
        }
        if let Some(target) = target {
            return Ok(target.clone());
        }
    }
    choose_target(&runtimes, &default_id)
        .cloned()
        .ok_or_else(|| HostError::new("no_runtimes", "no enabled runtime targets are available"))
}

async fn snapshot<H: Host>(host: &H) -> Result<(Vec<RuntimeTarget>, String), HostError> {
    let stored: Option<String> = store::get(host, NAMESPACE, DEFAULT_KEY).await?;
    let disabled = load_disabled(host).await?;
    let mut runtimes: Vec<RuntimeTarget> = filtered_targets(host)
        .await?
        .into_values()
        .map(|mut target| {
            target.enabled &= !disabled.contains(&target.id);
            target
        })
        .collect();
    runtimes.sort_by(order_target);
    let default_id = effective_default_runtime_id(&runtimes, stored.as_deref());
    Ok((runtimes, default_id))
}

async fn load_disabled<H: Host>(host: &H) -> Result<BTreeSet<String>, HostError> {
    Ok(store::get(host, NAMESPACE, DISABLED_KEY)
        .await?
        .unwrap_or_default())
}

async fn filtered_targets<H: Host>(host: &H) -> Result<BTreeMap<String, RuntimeTarget>, HostError> {
    let targets = load_targets(host).await?;
    let Some(active) = active_plugins(host).await else {
        return Ok(targets);
    };
    Ok(targets
        .into_iter()
        .filter(|(_, target)| active.contains(&target.plugin_id))
        .collect())
}

async fn load_targets<H: Host>(host: &H) -> Result<BTreeMap<String, RuntimeTarget>, HostError> {
    Ok(store::get(host, NAMESPACE, TARGETS_KEY)
        .await?
        .unwrap_or_default())
}

#[derive(Deserialize)]
struct KernelStatusRes {
    plugins: Vec<PluginStatusEntry>,
}

#[derive(Deserialize)]
struct PluginStatusEntry {
    id: String,
    state: Value,
}

async fn active_plugins<H: Host>(host: &H) -> Option<BTreeSet<String>> {
    let status = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
        .ok()?;
    let status: KernelStatusRes = serde_json::from_value(status).ok()?;
    Some(
        status
            .plugins
            .into_iter()
            .filter(|entry| entry.state.as_str() == Some("Active"))
            .map(|entry| entry.id)
            .collect(),
    )
}

fn effective_default_runtime_id(runtimes: &[RuntimeTarget], stored: Option<&str>) -> String {
    if let Some(stored) = stored
        && has_enabled_runtime(runtimes, stored)
    {
        return stored.to_owned();
    }
    if has_enabled_runtime(runtimes, LOCAL) {
        return LOCAL.to_owned();
    }
    if let Some(target) = runtimes.iter().find(|t| t.enabled) {
        return target.id.clone();
    }
    match runtimes.first() {
        Some(target) => target.id.clone(),
        None => LOCAL.to_owned(),
    }
}

fn has_enabled_runtime(runtimes: &[RuntimeTarget], id: &str) -> bool {
    runtimes
        .iter()
        .any(|target| target.id == id && target.enabled)
}

fn choose_target<'a>(runtimes: &'a [RuntimeTarget], default_id: &str) -> Option<&'a RuntimeTarget> {
    let default = runtimes
        .iter()
        .find(|target| target.id == default_id && target.enabled);
    if let Some(target) = default
        && target.readiness == RuntimeReadiness::Ready
    {
        return Some(target);
    }
    runtimes
        .iter()
        .find(|target| target.enabled && target.readiness == RuntimeReadiness::Ready)
        .or(default)
}

fn order_target(left: &RuntimeTarget, right: &RuntimeTarget) -> Ordering {
    right
        .priority
        .cmp(&left.priority)
        .then_with(|| left.id.cmp(&right.id))
}

async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "runtimes", "plugin_id": ID }),
    )
    .await
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

async fn pool_operation<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let selected = match input.get("runtime_id") {
        Some(id) => Some(decode::<String>(id.clone())?),
        None => store::get(host, NAMESPACE, DEFAULT_KEY).await?,
    };
    let target = filtered_targets(host)
        .await?
        .remove(selected.as_deref().unwrap_or_default())
        .filter(|target| {
            target.id != LOCAL && target.enabled && target.readiness == RuntimeReadiness::Ready
        })
        .ok_or_else(|| {
            HostError::new("pool_unavailable", "Selected cloud runtime is unavailable")
        })?;
    if load_disabled(host).await?.contains(&target.id) {
        return Err(HostError::new(
            "pool_unavailable",
            "Selected cloud runtime is disabled",
        ));
    }
    host.call(&target.service, "pool_operation", input).await
}

async fn zone_gate(
    host: &impl Host,
    id: &str,
    spec: &str,
    item: Option<&str>,
) -> Result<(), HostError> {
    let query = json!({"session_id":id,"spec_id":spec,"item":item});
    match host.call(services::PERMISSIONS, "evaluate", query).await {
        Ok(v) if v["allowed"] == true => return Ok(()),
        Err(e)
            if matches!(e.code.as_str(), "service_not_found" | "unknown_service")
                || e.message
                    .contains("service 'service.permissions' not found") =>
        {
            let meta = host
                .call(services::SESSION, "get_session", json!({"id":id}))
                .await?;
            if meta["session"]["zone_id"] == "root" {
                return Ok(());
            }
        }
        _ => {}
    }
    Err(HostError::new("zone_forbidden", spec))
}
