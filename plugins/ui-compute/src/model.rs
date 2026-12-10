use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthStatus, AcpHostDescriptor, AcpHostReadiness, ListAcpRemoteRes,
};
use nacho_contracts::sandbox::{ListSandboxesRes, SandboxProviderView, SandboxReadiness};
use nacho_contracts::services;
use nacho_contracts::ui::UiTone;
use serde_json::Value;

use crate::host::{Host, call_json};

#[derive(Debug, Clone)]
pub(crate) struct ComputeRow {
    pub key: String,
    pub label: String,
    pub icon: String,
    pub subtitle: String,
    pub connected: bool,
    pub tone: UiTone,
    pub quota_pct: Option<u8>,
    pub quota_left_label: Option<String>,
    pub quota_right_label: Option<String>,
    pub sandbox: Option<SandboxProviderView>,
    pub acp_host: Option<AcpHostDescriptor>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ComputeView {
    pub sandboxes: Option<ListSandboxesRes>,
    pub acp: Option<ListAcpRemoteRes>,
    pub rows: Vec<ComputeRow>,
}

impl ComputeView {
    pub(crate) fn connected_count(&self) -> usize {
        self.rows.iter().filter(|row| row.connected).count()
    }

    pub(crate) fn find_row(&self, key: &str) -> Option<&ComputeRow> {
        self.rows.iter().find(|row| row.key == key)
    }

    pub(crate) fn active_host_ready(&self) -> bool {
        let Some(acp) = &self.acp else {
            return false;
        };
        acp.hosts
            .iter()
            .find(|h| h.id == acp.active_host_id)
            .is_some_and(|h| h.readiness == AcpHostReadiness::Ready)
    }

    pub(crate) fn auth_for(&self, harness_id: &str) -> Option<&AcpAuthStatus> {
        self.acp
            .as_ref()?
            .auth_statuses
            .iter()
            .find(|st| st.harness_id == harness_id)
    }
}

pub(crate) async fn load<H: Host>(host: &H) -> ComputeView {
    let sandboxes = call_json::<_, _, ListSandboxesRes>(
        host,
        services::SANDBOXES,
        "list",
        &Value::Null,
    )
    .await
    .ok();
    let acp = call_json::<_, _, ListAcpRemoteRes>(
        host,
        services::ACP_REMOTE,
        "list",
        &Value::Null,
    )
    .await
    .ok();
    build_view(sandboxes, acp)
}

pub(crate) fn build_view(
    sandboxes: Option<ListSandboxesRes>,
    acp: Option<ListAcpRemoteRes>,
) -> ComputeView {
    let mut acp_by_conn: BTreeMap<String, AcpHostDescriptor> = BTreeMap::new();
    let mut standalone_hosts: Vec<AcpHostDescriptor> = Vec::new();
    if let Some(ref acp_res) = acp {
        for host in &acp_res.hosts {
            if let Some(conn) = host.connection_id.as_deref().filter(|s| !s.is_empty()) {
                acp_by_conn.insert(conn.to_owned(), host.clone());
            } else {
                standalone_hosts.push(host.clone());
            }
        }
    }
    let mut rows = Vec::new();
    if let Some(ref sb_res) = sandboxes {
        for view in &sb_res.providers {
            let linked_host = view
                .provider
                .connection_id
                .as_deref()
                .and_then(|conn| acp_by_conn.remove(conn));
            rows.push(row_from_sandbox(view.clone(), linked_host));
        }
    }
    for host in acp_by_conn.into_values() {
        rows.push(row_from_host(host));
    }
    for host in standalone_hosts {
        rows.push(row_from_host(host));
    }
    ComputeView {
        sandboxes,
        acp,
        rows,
    }
}

fn row_from_sandbox(
    view: SandboxProviderView,
    acp_host: Option<AcpHostDescriptor>,
) -> ComputeRow {
    let key = view
        .provider
        .connection_id
        .clone()
        .unwrap_or_else(|| format!("sandbox:{}", view.provider.id));
    let connected = view.provider.readiness == SandboxReadiness::Ready
        || acp_host
            .as_ref()
            .is_some_and(|h| h.readiness == AcpHostReadiness::Ready);
    let pct = view.usage.remaining_included_pct;
    let tone = row_tone(view.provider.readiness, pct, view.eligible);
    let (left, right) = if connected {
        (Some(format!("{pct}% left")), quota_detail(&view))
    } else {
        (None, None)
    };
    let subtitle = view.provider.description.clone();
    ComputeRow {
        key,
        label: view.provider.label.clone(),
        icon: view.provider.icon.clone(),
        subtitle,
        connected,
        tone,
        quota_pct: connected.then_some(pct),
        quota_left_label: left,
        quota_right_label: right,
        sandbox: Some(view),
        acp_host,
    }
}

fn row_from_host(host: AcpHostDescriptor) -> ComputeRow {
    let key = host
        .connection_id
        .clone()
        .unwrap_or_else(|| format!("host:{}", host.id));
    let connected = host.readiness == AcpHostReadiness::Ready;
    let tone = match host.readiness {
        AcpHostReadiness::Ready => UiTone::Success,
        AcpHostReadiness::NeedsSetup => UiTone::Muted,
        AcpHostReadiness::Error => UiTone::Danger,
    };
    ComputeRow {
        key,
        label: host.label.clone(),
        icon: host.icon.clone(),
        subtitle: host.description.clone(),
        connected,
        tone,
        quota_pct: None,
        quota_left_label: None,
        quota_right_label: connected.then(|| "Unmetered".to_owned()),
        sandbox: None,
        acp_host: Some(host),
    }
}

fn row_tone(readiness: SandboxReadiness, pct: u8, eligible: bool) -> UiTone {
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
