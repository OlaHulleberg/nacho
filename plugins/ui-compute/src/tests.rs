#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthState, AcpAuthStatus, AcpHarnessAuthSpec,
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpHostDescriptor, AcpHostKind, AcpHostReadiness,
    AcpProtocol, ListAcpRemoteRes,
};
use nacho_contracts::sandbox::{
    ListSandboxesRes, LoadBalanceStrategy, SandboxBudgetPolicy, SandboxProvider,
    SandboxProviderView, SandboxRateCard, SandboxReadiness, SandboxUsageSnapshot,
};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiNode, UiSurface};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on};
use crate::manifest::{ID, OVERLAY_SERVICE, UI_SERVICE};
use crate::model;

struct MockHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    sandboxes: Option<ListSandboxesRes>,
    acp: Option<ListAcpRemoteRes>,
    shell_calls: Mutex<Vec<(String, Value)>>,
}

impl MockHost {
    fn new(sandboxes: Option<ListSandboxesRes>, acp: Option<ListAcpRemoteRes>) -> Self {
        Self {
            kv: Mutex::new(BTreeMap::new()),
            sandboxes,
            acp,
            shell_calls: Mutex::new(Vec::new()),
        }
    }
}

impl Host for MockHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let svc = service.to_owned();
        let meth = method.to_owned();
        Box::pin(async move {
            match (svc.as_str(), meth.as_str()) {
                (services::STORAGE, "kv_get") => {
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let key = input["key"].as_str().unwrap_or_default().to_owned();
                    let val = self.kv.lock().unwrap().get(&(ns, key)).cloned();
                    Ok(json!({ "value": val }))
                }
                (services::STORAGE, "kv_put") => {
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let key = input["key"].as_str().unwrap_or_default().to_owned();
                    self.kv.lock().unwrap().insert((ns, key), input["value"].clone());
                    Ok(Value::Null)
                }
                ("service.ui.shell", _) => {
                    self.shell_calls.lock().unwrap().push((meth, input));
                    Ok(Value::Null)
                }
                (services::SANDBOXES, "list") => match &self.sandboxes {
                    Some(sb) => Ok(serde_json::to_value(sb).unwrap()),
                    None => Err(HostError::new("missing", "sandboxes unloaded")),
                },
                (services::ACP_REMOTE, "list") => match &self.acp {
                    Some(a) => Ok(serde_json::to_value(a).unwrap()),
                    None => Err(HostError::new("missing", "acp unloaded")),
                },
                (services::ACP_REMOTE, "start_auth") => Ok(serde_json::to_value(AcpAuthAttempt {
                    attempt_id: "att-1".to_owned(),
                    harness_id: input["harness_id"].as_str().unwrap_or_default().to_owned(),
                    host_id: "vm-host".to_owned(),
                    challenge_kind: AcpAuthChallengeKind::PasteCodeBack,
                    state: AcpAuthState::Pending,
                    verification_url: Some("https://auth.example.com/login".to_owned()),
                    user_code: None,
                    identity: None,
                    detail: Some("Open link and paste code".to_owned()),
                })
                .unwrap()),
                (services::ACP_REMOTE, "submit_auth") => Ok(serde_json::to_value(AcpAuthAttempt {
                    attempt_id: "att-1".to_owned(),
                    harness_id: "alpha".to_owned(),
                    host_id: "vm-host".to_owned(),
                    challenge_kind: AcpAuthChallengeKind::PasteCodeBack,
                    state: AcpAuthState::SignedIn,
                    verification_url: None,
                    user_code: None,
                    identity: Some("dev@example.com".to_owned()),
                    detail: Some("Signed in".to_owned()),
                })
                .unwrap()),
                _ => Ok(Value::Null),
            }
        })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn sample_sandboxes() -> ListSandboxesRes {
    ListSandboxesRes {
        period: "2026-12".to_owned(),
        strategy: LoadBalanceStrategy::HeadroomWeighted,
        pinned_provider_id: None,
        session_assignments: BTreeMap::new(),
        providers: vec![SandboxProviderView {
            provider: SandboxProvider {
                id: "vm-provider".to_owned(),
                plugin_id: "nacho.test.vm".to_owned(),
                service: "service.sandbox.vm".to_owned(),
                label: "VM Host".to_owned(),
                icon: "server".to_owned(),
                description: "Persistent VMs · runs agents".to_owned(),
                connection_id: Some("shared-vm".to_owned()),
                priority: 100,
                readiness: SandboxReadiness::Ready,
                status_detail: Some("Connected".to_owned()),
                instance_spec: Some("2 vCPU / 4 GiB".to_owned()),
                supports_usage_probe: true,
                default_budget: SandboxBudgetPolicy::default(),
                rate_card: SandboxRateCard::default(),
                config_fields: Vec::new(),
                actions: Vec::new(),
            },
            budget: SandboxBudgetPolicy {
                included_vm_seconds: Some(180_000),
                ..SandboxBudgetPolicy::default()
            },
            usage: SandboxUsageSnapshot {
                remaining_included_pct: 82,
                billed_vm_seconds: 32_400,
                ..SandboxUsageSnapshot::default()
            },
            eligible: true,
            eligibility_reason: None,
        }],
    }
}

fn sample_harness() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: "alpha".to_owned(),
        plugin_id: Some("nacho.test.alpha".to_owned()),
        label: "Alpha CLI".to_owned(),
        description: "Test CLI".to_owned(),
        command: "alpha".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 100,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::PasteCodeBack,
            login_args: vec!["auth".to_owned(), "login".to_owned()],
            status_args: vec!["auth".to_owned(), "status".to_owned()],
            logout_args: vec!["auth".to_owned(), "logout".to_owned()],
            api_key_env: None,
            help_url: None,
            prompt_hint: Some("Open link and paste code".to_owned()),
        }),
    }
}

fn sample_acp() -> ListAcpRemoteRes {
    ListAcpRemoteRes {
        active_host_id: "vm-host".to_owned(),
        idle_timeout_secs: 600,
        mcp_public_base_url: None,
        hosts: vec![
            AcpHostDescriptor {
                id: "vm-host".to_owned(),
                plugin_id: "nacho.test.vm-acp".to_owned(),
                service: "service.acp_host.vm".to_owned(),
                label: "VM Host".to_owned(),
                icon: "server".to_owned(),
                description: "Persistent VMs · runs agents".to_owned(),
                connection_id: Some("shared-vm".to_owned()),
                kind: AcpHostKind::OnDemand,
                priority: 100,
                readiness: AcpHostReadiness::Ready,
                status_detail: Some("Ready".to_owned()),
                config_fields: Vec::new(),
                actions: Vec::new(),
            },
            AcpHostDescriptor {
                id: "http".to_owned(),
                plugin_id: "nacho.acp-remote".to_owned(),
                service: "service.ui.acp_remote".to_owned(),
                label: "Custom host".to_owned(),
                icon: "globe".to_owned(),
                description: "Your ACP proxy · runs agents".to_owned(),
                connection_id: None,
                kind: AcpHostKind::StaticHttp,
                priority: 50,
                readiness: AcpHostReadiness::NeedsSetup,
                status_detail: None,
                config_fields: Vec::new(),
                actions: Vec::new(),
            },
        ],
        harnesses: vec![sample_harness()],
        auth_statuses: vec![AcpAuthStatus {
            harness_id: "alpha".to_owned(),
            host_id: "vm-host".to_owned(),
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: None,
            checked_at_ms: None,
        }],
    }
}

#[test]
fn merges_sandbox_and_acp_host_by_connection_id() {
    let view = model::build_view(Some(sample_sandboxes()), Some(sample_acp()));
    assert_eq!(view.rows.len(), 2);
    assert_eq!(view.rows[0].key, "shared-vm");
    assert!(view.rows[0].sandbox.is_some());
    assert!(view.rows[0].acp_host.is_some());
    assert_eq!(view.rows[0].quota_pct, Some(82));
    assert_eq!(view.rows[1].key, "host:http");
}

#[test]
fn mount_registers_compute_section_replacing_legacy_tabs() {
    let host = MockHost::new(Some(sample_sandboxes()), Some(sample_acp()));
    block_on(api::mount(&host)).unwrap();
    let calls = host.shell_calls.lock().unwrap();
    let section = calls
        .iter()
        .find(|(m, _)| m == "register_settings_section")
        .map(|(_, v)| v)
        .unwrap();
    assert_eq!(section["id"], "compute");
    assert_eq!(section["replaces"], json!(["sandboxes", "acp-agents"]));
}

#[test]
fn paste_code_auth_sheet_renders_overlay_and_completes_sign_in() {
    let host = MockHost::new(Some(sample_sandboxes()), Some(sample_acp()));
    let open_req = UiActionReq {
        surface_id: "nacho.ui-compute.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        action_id: "open_harness_auth".to_owned(),
        payload: json!({ "harness_id": "alpha" }),
    };
    let _ = block_on(api::dispatch(
        &host,
        UI_SERVICE,
        "ui_action",
        serde_json::to_value(&open_req).unwrap(),
    ))
    .unwrap();
    let ov_val = block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    let surface: UiSurface = serde_json::from_value(ov_val).unwrap();
    assert!(matches!(surface.root, UiNode::Overlay { .. }));
    let rendered = serde_json::to_string(&surface.root).unwrap();
    assert!(rendered.contains("https://auth.example.com/login"));
    assert!(rendered.contains("Verify & Sign in"));

    let submit_req = UiActionReq {
        surface_id: "compute-active-sheet".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        action_id: "submit_harness_code".to_owned(),
        payload: json!({ "attempt_id": "att-1", "fields": { "compute-code-alpha": "code#state" } }),
    };
    let _ = block_on(api::dispatch(
        &host,
        UI_SERVICE,
        "ui_action",
        serde_json::to_value(&submit_req).unwrap(),
    ))
    .unwrap();
    let closed_val =
        block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    let closed: UiSurface = serde_json::from_value(closed_val).unwrap();
    assert!(matches!(closed.root, UiNode::Spacer));
}

#[test]
fn degrades_cleanly_when_both_compute_registries_are_unloaded() {
    let host = MockHost::new(None, None);
    let page_val = block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let surface: UiSurface = serde_json::from_value(page_val).unwrap();
    let serialized = serde_json::to_string(&surface.root).unwrap();
    assert!(serialized.contains("No compute plugins active"));
}
