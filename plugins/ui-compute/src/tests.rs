#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthState, AcpAuthStatus, AcpHarnessAuthSpec,
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpHostDescriptor, AcpHostKind, AcpHostReadiness,
    AcpProtocol, ListAcpRemoteRes,
};
use nacho_contracts::sandbox::{
    ListSandboxesRes, LoadBalanceStrategy, SandboxBudgetPolicy, SandboxCliAuthState,
    SandboxConfigField, SandboxConnectProbeRes, SandboxProvider, SandboxProviderView,
    SandboxRateCard, SandboxReadiness, SandboxUsageSnapshot,
};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiNode, UiSurface};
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
    connect_probe: Option<SandboxConnectProbeRes>,
    provider_action_res: Option<UiActionRes>,
}

impl MockHost {
    fn new(sandboxes: Option<ListSandboxesRes>, acp: Option<ListAcpRemoteRes>) -> Self {
        Self {
            kv: Mutex::new(BTreeMap::new()),
            sandboxes,
            acp,
            shell_calls: Mutex::new(Vec::new()),
            connect_probe: None,
            provider_action_res: None,
        }
    }

    fn dispatch_call(&self, svc: &str, meth: &str, input: Value) -> Result<Value, HostError> {
        match (svc, meth) {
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
                self.shell_calls.lock().unwrap().push((meth.to_owned(), input));
                Ok(Value::Null)
            }
            (services::SANDBOXES, "list") => self
                .sandboxes
                .as_ref()
                .map(|sb| serde_json::to_value(sb).unwrap())
                .ok_or_else(|| HostError::new("missing", "sandboxes unloaded")),
            (services::ACP_REMOTE, "list") => self
                .acp
                .as_ref()
                .map(|a| serde_json::to_value(a).unwrap())
                .ok_or_else(|| HostError::new("missing", "acp unloaded")),
            (services::ACP_REMOTE, "start_auth") => Ok(sample_pending_attempt(&input)),
            (services::ACP_REMOTE, "submit_auth") => Ok(sample_signed_in_attempt()),
            ("service.sandbox.vm", "probe_connect") => self
                .connect_probe
                .as_ref()
                .map(|p| serde_json::to_value(p).unwrap())
                .ok_or_else(|| HostError::new("unknown_method", "no probe")),
            ("service.sandbox.vm", "ui_action") => Ok(serde_json::to_value(
                self.provider_action_res.clone().unwrap_or(UiActionRes {
                    ok: true,
                    message: None,
                    data: Value::Null,
                }),
            )
            .unwrap()),
            _ => Ok(Value::Null),
        }
    }
}

fn sample_pending_attempt(input: &Value) -> Value {
    serde_json::to_value(AcpAuthAttempt {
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
    .unwrap()
}

fn sample_signed_in_attempt() -> Value {
    serde_json::to_value(AcpAuthAttempt {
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
    .unwrap()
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
        Box::pin(async move { self.dispatch_call(&svc, &meth, input) })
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
        label: "Alpha".to_owned(),
        icon: Some("<svg viewBox=\"0 0 24 24\"><circle cx=\"12\" cy=\"12\" r=\"6\"/></svg>".to_owned()),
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
            install_command: None,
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

fn disconnected_probe_host() -> MockHost {
    let mut sb = sample_sandboxes();
    sb.providers[0].provider.readiness = SandboxReadiness::NeedsAuth;
    sb.providers[0].provider.config_fields.push(SandboxConfigField {
        key: "api_key".to_owned(),
        label: "API Key".to_owned(),
        placeholder: "key_...".to_owned(),
        action: "set_api_key".to_owned(),
        secret: true,
        current_value: None,
    });
    let mut host = MockHost::new(Some(sb), None);
    host.connect_probe = Some(SandboxConnectProbeRes {
        cli_state: SandboxCliAuthState::NotInstalled,
        cli_label: Some("VM CLI".to_owned()),
        detail: Some("Install CLI first".to_owned()),
        install_url: Some("https://example.com/install".to_owned()),
        install_label: Some("Install CLI".to_owned()),
        ..SandboxConnectProbeRes::default()
    });
    host.provider_action_res = Some(UiActionRes {
        ok: false,
        message: Some("Invalid API key".to_owned()),
        data: Value::Null,
    });
    host
}

fn dispatch_ui_action(host: &MockHost, action_id: &str, payload: Value) {
    let req = UiActionReq {
        surface_id: "compute-active-sheet".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        action_id: action_id.to_owned(),
        payload,
    };
    let _ = block_on(api::dispatch(
        host,
        UI_SERVICE,
        "ui_action",
        serde_json::to_value(&req).unwrap(),
    ))
    .unwrap();
}

#[test]
fn connect_modal_auto_probes_cli_and_surfaces_action_errors_inline() {
    let host = disconnected_probe_host();
    dispatch_ui_action(&host, "open_provider", json!({ "key": "shared-vm" }));
    let ov = block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    let rendered = serde_json::to_string(&ov).unwrap();
    assert!(rendered.contains("Install CLI"));
    assert!(rendered.contains("Re-check"));
    assert!(rendered.contains("Or enter an API key"));

    dispatch_ui_action(
        &host,
        "run_provider_action",
        json!({
            "service": "service.sandbox.vm",
            "plugin_id": "nacho.test.vm",
            "action_id": "set_api_key",
            "payload": { "field": "api_key" },
        }),
    );
    let ov2 = block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    assert!(serde_json::to_string(&ov2).unwrap().contains("Invalid API key"));
}

#[test]
fn page_renders_harness_brand_icon_and_non_wrapping_segmented_buttons() {
    let host = MockHost::new(Some(sample_sandboxes()), Some(sample_acp()));
    let page_val = block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let serialized = serde_json::to_string(&page_val).unwrap();
    assert!(serialized.contains("<svg viewBox=\\\"0 0 24 24\\\">"));
    assert!(serialized.contains("Allow overage"));
    assert!(!serialized.contains("Connect an agent host first"));
}
