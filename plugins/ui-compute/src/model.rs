use std::collections::BTreeMap;
pub const HARNESS_UPDATES: &str = "service.update_provider.harnesses";

use nacho_contracts::acp_remote::{
    AcpAuthStatus, AcpHarnessIntegrations, AcpHarnessProfile, AcpHarnessVersionStatus,
    AcpHostDescriptor, AcpHostKind, AcpHostReadiness, ListAcpRemoteRes,
};
use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};
use nacho_contracts::runtime::{ListRuntimesRes, RuntimeReadiness, RuntimeTarget};
use nacho_contracts::sandbox::{ListSandboxesRes, SandboxProviderView, SandboxReadiness};
use nacho_contracts::services;
use nacho_contracts::ui::UiTone;
use serde_json::{Value, json};

use crate::host::{Host, call_json};

#[derive(Debug, Clone)]
pub(crate) struct ComputeRow {
    pub key: String,
    pub label: String,
    pub icon: String,
    pub subtitle: String,
    pub connected: bool,
    pub enabled: bool,
    pub tone: UiTone,
    pub capabilities: Vec<&'static str>,
    pub quota_pct: Option<u8>,
    pub quota_left_label: Option<String>,
    pub quota_right_label: Option<String>,
    pub runtime: Option<RuntimeTarget>,
    pub sandbox: Option<SandboxProviderView>,
    pub acp_host: Option<AcpHostDescriptor>,
}

impl ComputeRow {
    pub(crate) fn has_config(&self) -> bool {
        if self.sandbox.is_some() || self.acp_host.is_some() {
            return true;
        }
        self.runtime.as_ref().is_some_and(|rt| {
            rt.connect_action.is_some()
                || rt.disconnect_action.is_some()
                || rt.deploy_plan.is_some()
                || rt.inventory.is_some()
        })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ComputeView {
    pub engine: Option<AgentEngineDescriptor>,
    pub providers: Option<ProviderStateRes>,
    pub runtimes: Option<ListRuntimesRes>,
    pub sandboxes: Option<ListSandboxesRes>,
    pub updates: Vec<nacho_contracts::managed_updates::ManagedUpdate>,
    pub acp: Option<ListAcpRemoteRes>,
    pub rows: Vec<ComputeRow>,
}

impl ComputeView {
    pub(crate) fn is_empty(&self) -> bool {
        self.engine.is_none()
            && self.providers.is_none()
            && self.rows.is_empty()
            && self.acp.is_none()
    }

    pub(crate) fn connected_count(&self) -> usize {
        self.rows.iter().filter(|row| row.connected).count()
    }

    pub(crate) fn active_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| row.connected && row.enabled)
            .count()
    }

    pub(crate) fn find_row(&self, key: &str) -> Option<&ComputeRow> {
        self.rows.iter().find(|row| row.key == key)
    }

    pub(crate) fn find_row_by_runtime(&self, runtime_id: &str) -> Option<&ComputeRow> {
        self.rows
            .iter()
            .find(|row| row.runtime.as_ref().is_some_and(|rt| rt.id == runtime_id))
    }

    pub(crate) fn active_acp_host(&self) -> Option<&AcpHostDescriptor> {
        let acp = self.acp.as_ref()?;
        acp.hosts.iter().find(|h| h.id == acp.active_host_id)
    }

    pub(crate) fn active_host_ready(&self) -> bool {
        self.active_acp_host()
            .is_some_and(|h| h.readiness == AcpHostReadiness::Ready && h.enabled)
    }

    fn on_active_host(&self, id: &str) -> bool {
        self.active_acp_host()
            .is_some_and(|host| id.is_empty() || host.id == id)
    }

    pub(crate) fn auth_for(&self, harness_id: &str) -> Option<&AcpAuthStatus> {
        self.acp
            .as_ref()?
            .auth_statuses
            .iter()
            .find(|st| st.harness_id == harness_id && self.on_active_host(&st.host_id))
    }

    pub(crate) fn integrations_for(&self, harness_id: &str) -> Option<&AcpHarnessIntegrations> {
        self.acp
            .as_ref()?
            .harness_integrations
            .iter()
            .find(|entry| entry.harness_id == harness_id && self.on_active_host(&entry.host_id))
    }

    pub(crate) fn version_for(&self, harness_id: &str) -> Option<&AcpHarnessVersionStatus> {
        self.acp
            .as_ref()?
            .version_statuses
            .iter()
            .find(|st| st.harness_id == harness_id && self.on_active_host(&st.host_id))
    }

    pub(crate) fn api_providers(&self) -> Vec<&ProviderPreset> {
        let Some(state) = &self.providers else {
            return Vec::new();
        };
        state
            .providers
            .iter()
            .filter(|p| p.service != services::ACP_REMOTE)
            .collect()
    }

    pub(crate) fn ready_api_providers(&self) -> Vec<&ProviderPreset> {
        self.api_providers()
            .into_iter()
            .filter(|p| provider_ready(p))
            .collect()
    }

    pub(crate) fn default_runtime(&self) -> Option<&RuntimeTarget> {
        let runtimes = self.runtimes.as_ref()?;
        runtimes
            .runtimes
            .iter()
            .find(|r| r.id == runtimes.default_runtime_id)
            .or_else(|| runtimes.runtimes.first())
    }

    pub(crate) fn agent_count(&self) -> usize {
        let engine_count = usize::from(self.engine.is_some());
        let harness_count = self.acp.as_ref().map_or(0, |a| a.harnesses.len());
        engine_count + harness_count
    }
}

pub(crate) fn provider_ready(provider: &ProviderPreset) -> bool {
    provider.key_source != KeySource::Missing
        && provider.models.iter().any(|m| !m.trim().is_empty())
}

pub(crate) fn is_multi_provider_harness(harness: &AcpHarnessProfile) -> bool {
    harness
        .auth
        .as_ref()
        .is_some_and(|spec| spec.integration_api.is_some())
}

pub(crate) async fn load<H: Host>(host: &H) -> ComputeView {
    let ui_state = crate::state::load(host).await;
    load_with(host, &Value::Null, ui_state.host_check.as_ref()).await
}

pub(crate) async fn load_cached<H: Host>(
    host: &H,
    host_check: Option<&crate::connection::HostCheck>,
) -> ComputeView {
    load_with(host, &json!({ "cached_only": true }), host_check).await
}

pub(crate) async fn load_fresh<H: Host>(host: &H) -> ComputeView {
    let ui_state = crate::state::load(host).await;
    load_with(host, &json!({ "force": true }), ui_state.host_check.as_ref()).await
}

type LoadedTuple = (
    Option<AgentEngineDescriptor>,
    Option<ProviderStateRes>,
    Option<ListRuntimesRes>,
    Option<ListSandboxesRes>,
    Option<ListAcpRemoteRes>,
);

async fn load_with<H: Host>(
    host: &H,
    list_input: &Value,
    host_check: Option<&crate::connection::HostCheck>,
) -> ComputeView {
    let calls = vec![
        ParallelCall {
            service: services::LOOP.to_owned(),
            method: "describe".to_owned(),
            input: Value::Null,
        },
        ParallelCall {
            service: services::PROVIDERS.to_owned(),
            method: "get_state".to_owned(),
            input: Value::Null,
        },
        ParallelCall {
            service: services::RUNTIMES.to_owned(),
            method: "list".to_owned(),
            input: Value::Null,
        },
        ParallelCall {
            service: services::SANDBOXES.to_owned(),
            method: "list".to_owned(),
            input: list_input.clone(),
        },
        ParallelCall {
            service: services::ACP_REMOTE.to_owned(),
            method: "list".to_owned(),
            input: list_input.clone(),
        },
    ];
    let (engine, providers, runtimes, sandboxes, acp) =
        match call_json::<_, _, Vec<Result<Value, String>>>(
            host,
            services::KERNEL_CONTROL,
            "call_parallel",
            &calls,
        )
        .await
        {
            Ok(results) if results.len() == 5 => parse_parallel_results(results),
            _ => load_sequential(host, list_input).await,
        };
    let mut view = build_view(engine, providers, runtimes, sandboxes, acp);
    if view.acp.is_some() {
        view.updates = call_json(host, HARNESS_UPDATES, "list", &json!({"cached_only":true}))
            .await
            .unwrap_or_default();
    }
    view.apply_host_check(host_check);
    view
}

fn parse_parallel_results(results: Vec<Result<Value, String>>) -> LoadedTuple {
    let mut iter = results.into_iter();
    let engine = next_parsed(&mut iter);
    let providers = next_parsed(&mut iter);
    let runtimes = next_parsed(&mut iter);
    let sandboxes = next_parsed(&mut iter);
    let acp = next_parsed(&mut iter);
    (engine, providers, runtimes, sandboxes, acp)
}

fn next_parsed<T: serde::de::DeserializeOwned>(
    iter: &mut std::vec::IntoIter<Result<Value, String>>,
) -> Option<T> {
    iter.next()
        .and_then(Result::ok)
        .and_then(|value| serde_json::from_value(value).ok())
}

async fn load_sequential<H: Host>(host: &H, list_input: &Value) -> LoadedTuple {
    let engine =
        call_json::<_, _, AgentEngineDescriptor>(host, services::LOOP, "describe", &Value::Null)
            .await
            .ok();
    let providers =
        call_json::<_, _, ProviderStateRes>(host, services::PROVIDERS, "get_state", &Value::Null)
            .await
            .ok();
    let runtimes =
        call_json::<_, _, ListRuntimesRes>(host, services::RUNTIMES, "list", &Value::Null)
            .await
            .ok();
    let sandboxes =
        call_json::<_, _, ListSandboxesRes>(host, services::SANDBOXES, "list", list_input)
            .await
            .ok();
    let acp = call_json::<_, _, ListAcpRemoteRes>(host, services::ACP_REMOTE, "list", list_input)
        .await
        .ok();
    (engine, providers, runtimes, sandboxes, acp)
}

pub(crate) fn build_view(
    engine: Option<AgentEngineDescriptor>,
    providers: Option<ProviderStateRes>,
    runtimes: Option<ListRuntimesRes>,
    sandboxes: Option<ListSandboxesRes>,
    acp: Option<ListAcpRemoteRes>,
) -> ComputeView {
    let (mut sb_by_conn, standalone_sb) = partition_sandboxes(sandboxes.as_ref());
    let (mut acp_by_conn, standalone_hosts) = partition_hosts(acp.as_ref());
    let mut rows = Vec::new();
    if let Some(ref rt_res) = runtimes {
        for target in &rt_res.runtimes {
            let conn = target.connection_id.as_deref().filter(|s| !s.is_empty());
            let sb = conn.and_then(|c| sb_by_conn.remove(c));
            let host = conn.and_then(|c| acp_by_conn.remove(c));
            rows.push(row_from_runtime(target.clone(), sb, host));
        }
    }
    for sb in sb_by_conn.into_values().chain(standalone_sb) {
        let host = sb
            .provider
            .connection_id
            .as_deref()
            .and_then(|c| acp_by_conn.remove(c));
        rows.push(row_from_sandbox(sb, host));
    }
    for host in acp_by_conn.into_values().chain(standalone_hosts) {
        rows.push(row_from_host(host));
    }
    ComputeView {
        engine,
        providers,
        runtimes,
        sandboxes,
        acp,
        updates: Vec::new(),
        rows,
    }
}

fn partition_sandboxes(
    sandboxes: Option<&ListSandboxesRes>,
) -> (BTreeMap<String, SandboxProviderView>, Vec<SandboxProviderView>) {
    let mut by_conn = BTreeMap::new();
    let mut standalone = Vec::new();
    if let Some(sb_res) = sandboxes {
        for view in &sb_res.providers {
            if let Some(conn) = view.provider.connection_id.as_deref().filter(|s| !s.is_empty()) {
                by_conn.insert(conn.to_owned(), view.clone());
            } else {
                standalone.push(view.clone());
            }
        }
    }
    (by_conn, standalone)
}

fn partition_hosts(
    acp: Option<&ListAcpRemoteRes>,
) -> (BTreeMap<String, AcpHostDescriptor>, Vec<AcpHostDescriptor>) {
    let mut by_conn = BTreeMap::new();
    let mut standalone = Vec::new();
    if let Some(acp_res) = acp {
        for host in &acp_res.hosts {
            if let Some(conn) = host.connection_id.as_deref().filter(|s| !s.is_empty()) {
                by_conn.insert(conn.to_owned(), host.clone());
            } else {
                standalone.push(host.clone());
            }
        }
    }
    (by_conn, standalone)
}

fn row_from_runtime(
    target: RuntimeTarget,
    sandbox: Option<SandboxProviderView>,
    acp_host: Option<AcpHostDescriptor>,
) -> ComputeRow {
    let key = target
        .connection_id
        .clone()
        .unwrap_or_else(|| format!("runtime:{}", target.id));
    let connected = target.readiness == RuntimeReadiness::Ready
        || sandbox
            .as_ref()
            .is_some_and(|s| s.provider.readiness == SandboxReadiness::Ready)
        || acp_host.as_ref().is_some_and(|h| {
            h.kind != AcpHostKind::StaticHttp && h.readiness == AcpHostReadiness::Ready
        });
    let enabled = row_enabled(Some(&target), sandbox.as_ref(), acp_host.as_ref());
    let tone = if connected && !enabled {
        UiTone::Muted
    } else {
        runtime_row_tone(&target, sandbox.as_ref())
    };
    let capabilities = capabilities_for(true, sandbox.is_some(), acp_host.is_some());
    let (quota_pct, quota_left_label, quota_right_label) =
        sandbox_quota(sandbox.as_ref(), connected);
    let subtitle = if connected && !enabled {
        "Paused".to_owned()
    } else {
        runtime_subtitle(&target, connected)
    };
    let label = sandbox
        .as_ref()
        .map(|s| s.provider.label.clone())
        .or_else(|| acp_host.as_ref().map(|h| h.label.clone()))
        .unwrap_or_else(|| target.label.clone());
    ComputeRow {
        key,
        label,
        icon: target.icon.clone(),
        subtitle,
        connected,
        enabled,
        tone,
        capabilities,
        quota_pct,
        quota_left_label,
        quota_right_label,
        runtime: Some(target),
        sandbox,
        acp_host,
    }
}

fn row_from_sandbox(view: SandboxProviderView, acp_host: Option<AcpHostDescriptor>) -> ComputeRow {
    let key = view
        .provider
        .connection_id
        .clone()
        .unwrap_or_else(|| format!("sandbox:{}", view.provider.id));
    let connected = view.provider.readiness == SandboxReadiness::Ready
        || acp_host.as_ref().is_some_and(|h| {
            h.kind != AcpHostKind::StaticHttp && h.readiness == AcpHostReadiness::Ready
        });
    let enabled = row_enabled(None, Some(&view), acp_host.as_ref());
    let pct = view.usage.remaining_included_pct;
    let tone = if connected && !enabled {
        UiTone::Muted
    } else {
        sandbox_tone(view.provider.readiness, pct, view.eligible)
    };
    let subtitle = if connected && !enabled {
        "Paused".to_owned()
    } else {
        view.provider.description.clone()
    };
    let (quota_pct, quota_left_label, quota_right_label) = sandbox_quota(Some(&view), connected);
    ComputeRow {
        key,
        label: view.provider.label.clone(),
        icon: view.provider.icon.clone(),
        subtitle,
        connected,
        enabled,
        tone,
        capabilities: capabilities_for(false, true, acp_host.is_some()),
        quota_pct,
        quota_left_label,
        quota_right_label,
        runtime: None,
        sandbox: Some(view),
        acp_host,
    }
}

fn row_from_host(host: AcpHostDescriptor) -> ComputeRow {
    let key = host
        .connection_id
        .clone()
        .unwrap_or_else(|| format!("host:{}", host.id));
    let connected =
        host.kind != AcpHostKind::StaticHttp && host.readiness == AcpHostReadiness::Ready;
    let enabled = host.enabled;
    let tone = if connected && !enabled {
        UiTone::Muted
    } else {
        match host.readiness {
            AcpHostReadiness::Ready if connected => UiTone::Success,
            AcpHostReadiness::Ready => UiTone::Muted,
            AcpHostReadiness::NeedsSetup => UiTone::Muted,
            AcpHostReadiness::Error => UiTone::Danger,
        }
    };
    let subtitle = if connected && !enabled {
        "Paused".to_owned()
    } else if connected {
        host.status_detail
            .clone()
            .unwrap_or_else(|| host.description.clone())
    } else {
        if host.readiness == AcpHostReadiness::Ready {
            "Saved · Not checked".to_owned()
        } else {
            host.description.clone()
        }
    };
    ComputeRow {
        key,
        label: host.label.clone(),
        icon: host.icon.clone(),
        subtitle,
        connected,
        enabled,
        tone,
        capabilities: capabilities_for(false, false, true),
        quota_pct: None,
        quota_left_label: None,
        quota_right_label: connected.then(|| "Unmetered".to_owned()),
        runtime: None,
        sandbox: None,
        acp_host: Some(host),
    }
}

fn row_enabled(
    runtime: Option<&RuntimeTarget>,
    sandbox: Option<&SandboxProviderView>,
    acp_host: Option<&AcpHostDescriptor>,
) -> bool {
    let mut flags = Vec::new();
    if let Some(rt) = runtime
        && rt.readiness == RuntimeReadiness::Ready
    {
        flags.push(rt.enabled);
    }
    if let Some(sb) = sandbox
        && sb.provider.readiness == SandboxReadiness::Ready
    {
        flags.push(sb.budget.enabled);
    }
    if let Some(host) = acp_host
        && host.readiness == AcpHostReadiness::Ready
    {
        flags.push(host.enabled);
    }
    flags.is_empty() || flags.into_iter().any(|on| on)
}

fn capabilities_for(has_runtime: bool, has_sandbox: bool, has_acp: bool) -> Vec<&'static str> {
    let mut caps = Vec::new();
    if has_runtime {
        caps.push("threads");
    }
    if has_sandbox {
        caps.push("commands");
    }
    if has_acp {
        caps.push("CLI agents");
    }
    caps
}

fn runtime_subtitle(target: &RuntimeTarget, connected: bool) -> String {
    if connected {
        target
            .status_detail
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(target.description.as_str())
            .to_owned()
    } else if target.readiness == RuntimeReadiness::SettingUp {
        target
            .status_detail
            .clone()
            .unwrap_or_else(|| "Setting up...".to_owned())
    } else {
        "Not connected".to_owned()
    }
}

fn runtime_row_tone(target: &RuntimeTarget, sandbox: Option<&SandboxProviderView>) -> UiTone {
    match target.readiness {
        RuntimeReadiness::Ready => {
            if let Some(sb) = sandbox
                && sb.provider.readiness == SandboxReadiness::Ready
            {
                return sandbox_tone(
                    sb.provider.readiness,
                    sb.usage.remaining_included_pct,
                    sb.eligible,
                );
            }
            UiTone::Success
        }
        RuntimeReadiness::SettingUp => UiTone::Warning,
        RuntimeReadiness::Error => UiTone::Danger,
        RuntimeReadiness::NeedsAuth => UiTone::Muted,
    }
}

fn sandbox_quota(
    sandbox: Option<&SandboxProviderView>,
    connected: bool,
) -> (Option<u8>, Option<String>, Option<String>) {
    let Some(view) = sandbox else {
        return (None, None, None);
    };
    if !connected || view.provider.readiness != SandboxReadiness::Ready {
        return (None, None, None);
    }
    let pct = view.usage.remaining_included_pct;
    (Some(pct), Some(format!("{pct}% left")), quota_detail(view))
}

fn sandbox_tone(readiness: SandboxReadiness, pct: u8, eligible: bool) -> UiTone {
    match readiness {
        SandboxReadiness::NeedsAuth => UiTone::Muted,
        SandboxReadiness::Error => UiTone::Danger,
        SandboxReadiness::Ready => {
            if !eligible || pct <= 10 {
                UiTone::Danger
            } else if pct <= 25 {
                UiTone::Warning
            } else {
                UiTone::Success
            }
        }
    }
}

fn quota_detail(view: &SandboxProviderView) -> Option<String> {
    if let Some(total) = view
        .usage
        .reconciled_included_vm_seconds
        .or(view.budget.included_vm_seconds)
    {
        let rem = view
            .usage
            .reconciled_remaining_vm_seconds
            .unwrap_or_else(|| total.saturating_sub(view.usage.billed_vm_seconds));
        return Some(format!(
            "{:.0} of {:.0} h",
            rem as f64 / 3600.0,
            total as f64 / 3600.0
        ));
    }
    if view.budget.included_vcpu_seconds.is_some() {
        return Some("vCPU time".to_owned());
    }
    if let Some(cap) = view.budget.included_credits_cents {
        let left_cents = cap.saturating_sub(view.usage.estimated_spend_cents);
        return Some(format!("${:.2} left", left_cents as f64 / 100.0));
    }
    None
}
