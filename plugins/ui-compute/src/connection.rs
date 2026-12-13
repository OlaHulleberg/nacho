use nacho_contracts::acp_remote::{
    AcpAuthState, AcpHarnessProfile, AcpHostDescriptor, AcpHostKind, AcpHostReadiness,
    AcpHostStatusRes, ListAcpRemoteRes,
};
use nacho_contracts::services;
use nacho_contracts::ui::UiTone;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::host::{Host, call_json};
use crate::model::{ComputeView, is_multi_provider_harness};
use crate::state::{self, ComputeUiState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Contact {
    Saved,
    Reachable,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HostCheck {
    endpoint: u64,
    contact: Contact,
    at_ms: u64,
    edited_ms: u64,
}

fn endpoint_key(host: &AcpHostDescriptor) -> u64 {
    let mut key = DefaultHasher::new();
    host.id.hash(&mut key);
    for field in host.config_fields.iter().filter(|f| !f.secret) {
        field.current_value.hash(&mut key);
    }
    key.finish()
}

impl ComputeUiState {
    pub(crate) fn record_contact(&mut self, host: &AcpHostDescriptor, contact: Contact) {
        if host.kind != AcpHostKind::StaticHttp {
            return;
        }
        let endpoint = endpoint_key(host);
        let at_ms = state::now_epoch_ms();
        let edited_ms = match &self.host_check {
            Some(check) if check.endpoint == endpoint && contact != Contact::Saved => {
                check.edited_ms
            }
            _ if contact == Contact::Saved => at_ms,
            _ => 0,
        };
        self.host_check = Some(HostCheck {
            endpoint,
            contact,
            at_ms,
            edited_ms,
        });
    }
}

fn contact_for(
    acp: &ListAcpRemoteRes,
    host: &AcpHostDescriptor,
    current: Option<&HostCheck>,
) -> Contact {
    let now = state::now_epoch_ms();
    let recent = |time: u64| time <= now && now - time < 600_000;
    if host.id == acp.active_host_id
        && host.readiness == AcpHostReadiness::Ready
        && acp
            .auth_statuses
            .iter()
            .filter(|s| {
                s.host_id == host.id
                    && matches!(s.state, AcpAuthState::SignedIn | AcpAuthState::SignedOut)
            })
            .filter_map(|s| s.checked_at_ms)
            .any(|t| recent(t) && current.is_some_and(|c| t > c.at_ms))
    {
        return Contact::Reachable;
    }
    current
        .filter(|c| recent(c.at_ms))
        .map_or(Contact::Saved, |c| c.contact)
}

fn retain_current_statuses(
    acp: &mut ListAcpRemoteRes,
    current: Option<&HostCheck>,
    contact: Contact,
) {
    let valid = |time: Option<u64>| {
        contact == Contact::Reachable
            && current.is_some_and(|c| c.edited_ms == 0 || time.is_some_and(|t| t >= c.edited_ms))
    };
    acp.auth_statuses.retain(|s| valid(s.checked_at_ms));
    acp.harness_integrations.retain(|s| valid(s.checked_at_ms));
    acp.version_statuses.retain(|s| valid(s.checked_at_ms));
}

impl ComputeView {
    pub(crate) fn apply_host_check(&mut self, check: Option<&HostCheck>) {
        let Some(acp) = self.acp.as_mut() else { return };
        for row in &mut self.rows {
            let Some(host) = row
                .acp_host
                .as_ref()
                .filter(|h| h.kind == AcpHostKind::StaticHttp)
            else {
                continue;
            };
            let current = check.filter(|c| c.endpoint == endpoint_key(host));
            let contact = contact_for(acp, host, current);
            if host.id == acp.active_host_id {
                retain_current_statuses(acp, current, contact);
            }
            if host.readiness != AcpHostReadiness::Ready {
                continue;
            }
            if row.connected {
                continue;
            }
            row.connected = contact == Contact::Reachable;
            row.tone = match contact {
                Contact::Reachable if host.enabled => UiTone::Success,
                Contact::Unreachable => UiTone::Warning,
                _ => UiTone::Muted,
            };
            row.subtitle = match contact {
                Contact::Saved => "Saved · Not checked",
                Contact::Unreachable => "Saved · Unreachable",
                Contact::Reachable if !host.enabled => "Reachable · Paused",
                Contact::Reachable => "Reachable",
            }
            .to_owned();
        }
    }

    pub(crate) fn agent_ready(&self, harness: &AcpHarnessProfile) -> bool {
        if !harness.enabled || !self.active_host_ready() {
            return false;
        }
        if is_multi_provider_harness(harness) {
            return self.integrations_for(&harness.id).is_some_and(|i| {
                i.installed && i.integrations.iter().any(|p| !p.connections.is_empty())
            });
        }
        self.auth_for(&harness.id)
            .is_some_and(|s| s.state == AcpAuthState::SignedIn)
    }

    pub(crate) fn ready_agent_count(&self) -> usize {
        let engine = self.engine.is_some() && !self.ready_api_providers().is_empty();
        usize::from(engine)
            + self.acp.as_ref().map_or(0, |a| {
                a.harnesses.iter().filter(|h| self.agent_ready(h)).count()
            })
    }
}

pub(crate) async fn check_host<H: Host>(host: &H, active: &AcpHostDescriptor) -> bool {
    let result = call_json::<_, _, AcpHostStatusRes>(
        host,
        services::ACP_REMOTE,
        "check_health",
        &Value::Null,
    )
    .await;
    let ok = result.is_ok_and(|r| r.host_id == active.id && r.state == "healthy");
    let mut state = state::load(host).await;
    state.record_contact(
        active,
        if ok {
            Contact::Reachable
        } else {
            Contact::Unreachable
        },
    );
    let _ = state::save(host, &state).await;
    ok
}

pub(crate) fn host_origin(host: &AcpHostDescriptor) -> Option<String> {
    let url = host
        .config_fields
        .iter()
        .find(|f| !f.secret && f.key.ends_with("url"))?
        .current_value
        .as_deref()?;
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    if !matches!(scheme, "https" | "http")
        || authority.is_empty()
        || !authority
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
    {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}
