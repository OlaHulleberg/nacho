use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::agent::{ResumeReq, RunTurnReq};
use nacho_contracts::runtime::{
    CloudOnboardingState, GetThreadRuntimeReq, ListRuntimesRes, ListThreadRuntimesRes,
    RegisterRuntimeReq, RuntimeReadiness, RuntimeTarget, SetDefaultRuntimeReq, SetOnboardingReq,
    SetThreadRuntimeReq, ThreadRuntimeRes, UnregisterRuntimeReq,
};
use nacho_contracts::services;
use nacho_contracts::topics;
use serde::Deserialize;
use serde::Serialize;
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::{
    CLOUDFLARE, DEFAULT_KEY, ID, LOCAL, NAMESPACE, ONBOARDING_KEY, TARGETS_KEY, THREADS_NAMESPACE,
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
        "register" => register(host, decode(input)?).await,
        "unregister" => unregister(host, decode(input)?).await,
        "list" => list(host).await,
        "set_default" => set_default(host, decode(input)?).await,
        "set_onboarding" => set_onboarding(host, decode(input)?).await,
        "get_thread_runtime" => get_thread_runtime(host, decode(input)?).await,
        "set_thread_runtime" => set_thread_runtime(host, decode(input)?).await,
        "list_thread_runtimes" => list_thread_runtimes(host).await,
        "run_turn" => run_turn(host, decode(input)?).await,
        "resume" => resume(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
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
    let (runtimes, default_runtime_id, onboarding) = snapshot(host).await?;
    encode(&ListRuntimesRes {
        runtimes,
        default_runtime_id,
        onboarding,
    })
}

async fn set_default<H: Host>(host: &H, request: SetDefaultRuntimeReq) -> Result<Value, HostError> {
    store::put(host, NAMESPACE, DEFAULT_KEY, &request.runtime_id).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn set_onboarding<H: Host>(host: &H, request: SetOnboardingReq) -> Result<Value, HostError> {
    store::put(host, NAMESPACE, ONBOARDING_KEY, &request.onboarding).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn get_thread_runtime<H: Host>(
    host: &H,
    request: GetThreadRuntimeReq,
) -> Result<Value, HostError> {
    let (runtimes, default_id, _) = snapshot(host).await?;
    let runtime_id = thread_runtime_id(host, &runtimes, &default_id, &request.session_id).await?;
    encode(&ThreadRuntimeRes {
        session_id: request.session_id,
        runtime_id,
    })
}

async fn set_thread_runtime<H: Host>(
    host: &H,
    request: SetThreadRuntimeReq,
) -> Result<Value, HostError> {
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
    let (runtimes, _, _) = snapshot(host).await?;
    let mut assignments: BTreeMap<String, String> =
        store::list_map(host, THREADS_NAMESPACE).await?;
    assignments.retain(|_, runtime_id| runtimes.iter().any(|target| &target.id == runtime_id));
    encode(&ListThreadRuntimesRes { assignments })
}

async fn run_turn<H: Host>(host: &H, request: RunTurnReq) -> Result<Value, HostError> {
    let target = target_for_thread(host, &request.session_id).await?;
    store::put(host, THREADS_NAMESPACE, &request.session_id, &target.id).await?;
    emit_updated(host).await?;
    forward(host, &target.service, "run_turn", &request).await
}

async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<Value, HostError> {
    let target = target_for_thread(host, &request.session_id).await?;
    forward(host, &target.service, "resume", &request).await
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
    let (runtimes, default_id, _) = snapshot(host).await?;
    let assigned: Option<String> = store::get(host, THREADS_NAMESPACE, session_id).await?;
    if let Some(assigned) = assigned
        && let Some(target) = runtimes.iter().find(|target| target.id == assigned)
    {
        return Ok(target.clone());
    }
    choose_target(&runtimes, &default_id)
        .cloned()
        .ok_or_else(|| HostError::new("no_runtimes", "no runtime targets are registered"))
}

async fn thread_runtime_id<H: Host>(
    host: &H,
    runtimes: &[RuntimeTarget],
    default_id: &str,
    session_id: &str,
) -> Result<String, HostError> {
    let assigned: Option<String> = store::get(host, THREADS_NAMESPACE, session_id).await?;
    if let Some(assigned) = assigned
        && runtimes.iter().any(|target| target.id == assigned)
    {
        return Ok(assigned);
    }
    Ok(default_id.to_owned())
}

async fn snapshot<H: Host>(
    host: &H,
) -> Result<(Vec<RuntimeTarget>, String, CloudOnboardingState), HostError> {
    let stored: Option<String> = store::get(host, NAMESPACE, DEFAULT_KEY).await?;
    let onboarding = load_onboarding(host).await?;
    let mut runtimes: Vec<RuntimeTarget> = filtered_targets(host).await?.into_values().collect();
    runtimes.sort_by(order_target);
    let default_id = effective_default_runtime_id(&runtimes, stored.as_deref(), &onboarding);
    Ok((runtimes, default_id, onboarding))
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

async fn load_onboarding<H: Host>(host: &H) -> Result<CloudOnboardingState, HostError> {
    Ok(store::get(host, NAMESPACE, ONBOARDING_KEY)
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

fn effective_default_runtime_id(
    runtimes: &[RuntimeTarget],
    stored: Option<&str>,
    onboarding: &CloudOnboardingState,
) -> String {
    if let Some(stored) = stored
        && has_runtime(runtimes, stored)
    {
        return stored.to_owned();
    }
    if matches!(onboarding, CloudOnboardingState::Connected { .. })
        && has_runtime(runtimes, CLOUDFLARE)
    {
        return CLOUDFLARE.to_owned();
    }
    if matches!(onboarding, CloudOnboardingState::Skipped) && has_runtime(runtimes, LOCAL) {
        return LOCAL.to_owned();
    }
    if has_runtime(runtimes, CLOUDFLARE) {
        return CLOUDFLARE.to_owned();
    }
    match runtimes.first() {
        Some(target) => target.id.clone(),
        None => LOCAL.to_owned(),
    }
}

fn has_runtime(runtimes: &[RuntimeTarget], id: &str) -> bool {
    runtimes.iter().any(|target| target.id == id)
}

fn choose_target<'a>(runtimes: &'a [RuntimeTarget], default_id: &str) -> Option<&'a RuntimeTarget> {
    let default = runtimes.iter().find(|target| target.id == default_id);
    if let Some(target) = default
        && target.readiness == RuntimeReadiness::Ready
    {
        return Some(target);
    }
    runtimes
        .iter()
        .find(|target| target.readiness == RuntimeReadiness::Ready)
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
