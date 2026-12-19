#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthState, AcpAuthStatus, AcpHarnessAuthSpec,
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpHostDescriptor, AcpHostKind, AcpHostReadiness,
    AcpProtocol, ListAcpRemoteRes,
};
use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};
use nacho_contracts::runtime::{
    ListRuntimesRes, RuntimeDeployPlan, RuntimeReadiness, RuntimeTarget,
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
    engine: Option<AgentEngineDescriptor>,
    providers: Option<ProviderStateRes>,
    runtimes: Option<ListRuntimesRes>,
    sandboxes: Option<ListSandboxesRes>,
    acp: Option<ListAcpRemoteRes>,
    shell_calls: Mutex<Vec<(String, Value)>>,
    provider_calls: Mutex<Vec<(String, Value)>>,
    compute_calls: Mutex<Vec<(String, String, Value)>>,
    list_calls: Mutex<Vec<(String, Value)>>,
    state_reads: Mutex<usize>,
    writes: Mutex<usize>,
    studio: Value,
    connect_probe: Option<SandboxConnectProbeRes>,
    provider_action_res: Option<UiActionRes>,
}

impl MockHost {
    fn new(sandboxes: Option<ListSandboxesRes>, acp: Option<ListAcpRemoteRes>) -> Self {
        Self {
            kv: Mutex::new(BTreeMap::new()),
            engine: None,
            providers: None,
            runtimes: None,
            sandboxes,
            acp,
            shell_calls: Mutex::new(Vec::new()),
            provider_calls: Mutex::new(Vec::new()),
            compute_calls: Mutex::new(Vec::new()),
            list_calls: Mutex::new(Vec::new()),
            state_reads: Mutex::new(0),
            writes: Mutex::new(0),
            studio: Value::Null,
            connect_probe: None,
            provider_action_res: None,
        }
    }

    fn full() -> Self {
        let mut host = Self::new(Some(sample_sandboxes()), Some(sample_acp()));
        host.engine = Some(sample_engine());
        host.providers = Some(sample_providers());
        host.runtimes = Some(sample_runtimes());
        host
    }

    fn dispatch_call(&self, svc: &str, meth: &str, input: Value) -> Result<Value, HostError> {
        match (svc, meth) {
            (services::STORAGE, "kv_get") => {
                let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                let key = input["key"].as_str().unwrap_or_default().to_owned();
                if ns == crate::manifest::NAMESPACE && key == crate::manifest::STATE_KEY {
                    *self.state_reads.lock().unwrap() += 1;
                }
                let val = self.kv.lock().unwrap().get(&(ns, key)).cloned();
                Ok(json!({ "value": val }))
            }
            (services::STORAGE, "kv_put") => {
                *self.writes.lock().unwrap() += 1;
                let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                let key = input["key"].as_str().unwrap_or_default().to_owned();
                self.kv.lock().unwrap().insert((ns, key), input["value"].clone());
                Ok(Value::Null)
            }
            ("service.ui.shell", "get_state") => Ok(self.studio.clone()),
            ("service.ui.shell", _) => {
                self.shell_calls.lock().unwrap().push((meth.to_owned(), input));
                Ok(Value::Null)
            }
            (services::PROVIDERS, m) if m != "get_state" => {
                self.provider_calls.lock().unwrap().push((m.to_owned(), input));
                Ok(Value::Null)
            }
            (services::SANDBOXES, "set_budget")
            | (services::RUNTIMES, "set_enabled")
            | (services::ACP_REMOTE, "set_host_enabled")
            | (services::ACP_REMOTE, "sync_stale_status") => {
                self.compute_calls
                    .lock()
                    .unwrap()
                    .push((svc.to_owned(), meth.to_owned(), input));
                Ok(Value::Null)
            }
            _ => self.dispatch_service_read(svc, meth, input),
        }
    }

    fn dispatch_service_read(
        &self,
        svc: &str,
        meth: &str,
        input: Value,
    ) -> Result<Value, HostError> {
        match (svc, meth) {
            (services::LOOP, "describe") => opt_json(&self.engine, "loop unloaded"),
            (services::PROVIDERS, "get_state") => opt_json(&self.providers, "providers unloaded"),
            (services::RUNTIMES, "list") => opt_json(&self.runtimes, "runtimes unloaded"),
            (services::SANDBOXES, "list") => {
                self.list_calls
                    .lock()
                    .unwrap()
                    .push((svc.to_owned(), input));
                opt_json(&self.sandboxes, "sandboxes unloaded")
            }
            (services::ACP_REMOTE, "list") => {
                self.list_calls
                    .lock()
                    .unwrap()
                    .push((svc.to_owned(), input));
                opt_json(&self.acp, "acp unloaded")
            }
            (services::ACP_REMOTE, "start_auth") => Ok(sample_pending_attempt(&input)),
            (services::ACP_REMOTE, "submit_auth") => Ok(sample_signed_in_attempt()),
            ("service.sandbox.vm", "probe_connect") => opt_json(&self.connect_probe, "no probe"),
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

fn sample_engine() -> AgentEngineDescriptor {
    AgentEngineDescriptor {
        id: "durable-loop".to_owned(),
        label: "Nacho".to_owned(),
        icon: "sparkles".to_owned(),
        description: "Nacho's own agent".to_owned(),
    }
}

fn sample_providers() -> ProviderStateRes {
    ProviderStateRes {
        providers: vec![
            ProviderPreset {
                id: "api-one".to_owned(),
                plugin_id: "nacho.test.api".to_owned(),
                service: "service.provider.one".to_owned(),
                label: "Model API One".to_owned(),
                icon: Some("sparkles".to_owned()),
                protocol: "openai".to_owned(),
                default_base_url: "https://api.example.com".to_owned(),
                requires_key: true,
                env_var: Some("API_ONE_KEY".to_owned()),
                models: vec!["fast-model".to_owned()],
                fast_models: Vec::new(),
                fast_text_ready: false,
                model_labels: BTreeMap::new(),
                key_source: KeySource::Stored,
                base_url_override: None,
                masked_key: Some("sk-...1234".to_owned()),
                model_reasoning_levels: BTreeMap::new(),
                model_reasoning_options: BTreeMap::new(),
                model_vision: BTreeMap::new(),
                supported_permission_modes: Vec::new(),
            },
            ProviderPreset {
                id: "acp_remote".to_owned(),
                plugin_id: "nacho.acp-remote".to_owned(),
                service: services::ACP_REMOTE.to_owned(),
                label: "Remote Agents".to_owned(),
                icon: Some("terminal".to_owned()),
                protocol: "acp".to_owned(),
                default_base_url: String::new(),
                requires_key: false,
                env_var: None,
                models: vec!["alpha".to_owned()],
                fast_models: Vec::new(),
                fast_text_ready: false,
                model_labels: BTreeMap::new(),
                key_source: KeySource::NotRequired,
                base_url_override: None,
                masked_key: None,
                model_reasoning_levels: BTreeMap::new(),
                model_reasoning_options: BTreeMap::new(),
                model_vision: BTreeMap::new(),
                supported_permission_modes: Vec::new(),
            },
        ],
        active_provider_id: "api-one".to_owned(),
        active_model: "fast-model".to_owned(),
        active_account_id: None,
        active_reasoning_effort: None,
        active_reasoning_effort_value: None,
        active_reasoning_levels: Vec::new(),
        active_reasoning_options: Vec::new(),
        active_permission_mode: Default::default(),
        active_permission_modes: Vec::new(),
        active_supports_vision: false,
        ready: true,
    }
}

fn sample_runtimes() -> ListRuntimesRes {
    ListRuntimesRes {
        default_runtime_id: "local".to_owned(),
        runtimes: vec![
            RuntimeTarget {
                id: "local".to_owned(),
                plugin_id: "nacho.runtime-local".to_owned(),
                service: "service.runtime.local".to_owned(),
                label: "This machine".to_owned(),
                icon: "laptop".to_owned(),
                description: "Direct files, shell and Git".to_owned(),
                connection_id: Some("local".to_owned()),
                priority: 100,
                enabled: true,
                readiness: RuntimeReadiness::Ready,
                status_detail: None,
                connect_action: None,
                connect_label: None,
                disconnect_action: None,
                deploy_plan: None,
                inventory: None,
                capabilities: Vec::new(),
            },
            RuntimeTarget {
                id: "cloud-rt".to_owned(),
                plugin_id: "nacho.test.cloud-rt".to_owned(),
                service: "service.runtime.cloud".to_owned(),
                label: "Cloud Host".to_owned(),
                icon: "cloud".to_owned(),
                description: "Remote threads".to_owned(),
                connection_id: Some("shared-cloud".to_owned()),
                priority: 90,
                enabled: true,
                readiness: RuntimeReadiness::NeedsAuth,
                status_detail: None,
                connect_action: Some("preview_deploy".to_owned()),
                connect_label: Some("Connect Cloud".to_owned()),
                disconnect_action: Some("sign_out".to_owned()),
                deploy_plan: Some(RuntimeDeployPlan {
                    title: "Deploy Cloud Worker".to_owned(),
                    summary: "Creates one worker".to_owned(),
                    resources: Vec::new(),
                    cost_notes: vec!["Pay per use".to_owned()],
                    confirm_label: "Deploy now".to_owned(),
                    confirm_action: "confirm_deploy".to_owned(),
                    cancel_action: Some("cancel_deploy".to_owned()),
                }),
                inventory: None,
                capabilities: Vec::new(),
            },
        ],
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

fn opt_json<T: serde::Serialize>(val: &Option<T>, msg: &str) -> Result<Value, HostError> {
    val.as_ref()
        .map(|v| serde_json::to_value(v).unwrap())
        .ok_or_else(|| HostError::new("missing", msg))
}

fn sample_sandboxes() -> ListSandboxesRes {
    ListSandboxesRes {
        period: "2026-12".to_owned(),
        strategy: LoadBalanceStrategy::HeadroomWeighted,
        pinned_provider_id: None,
        session_assignments: BTreeMap::new(),
        providers: vec![sample_cloud_sandbox(), sample_vm_sandbox()],
    }
}

fn sample_cloud_sandbox() -> SandboxProviderView {
    SandboxProviderView {
        provider: SandboxProvider {
            id: "cloud-sb".to_owned(),
            plugin_id: "nacho.test.cloud-sb".to_owned(),
            service: "service.sandbox.cloud".to_owned(),
            label: "Cloud Host".to_owned(),
            icon: "cloud".to_owned(),
            description: "Containers".to_owned(),
            connection_id: Some("shared-cloud".to_owned()),
            priority: 90,
            readiness: SandboxReadiness::NeedsAuth,
            status_detail: None,
            instance_spec: None,
            supports_usage_probe: false,
            default_budget: SandboxBudgetPolicy::default(),
            rate_card: SandboxRateCard::default(),
            config_fields: Vec::new(),
            actions: Vec::new(),
        },
        budget: SandboxBudgetPolicy::default(),
        usage: SandboxUsageSnapshot::default(),
        eligible: false,
        eligibility_reason: None,
    }
}

fn sample_vm_sandbox() -> SandboxProviderView {
    SandboxProviderView {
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
            acp_auth_method: None,
            integration_api: None,
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn sample_acp() -> ListAcpRemoteRes {
    ListAcpRemoteRes {
        active_host_id: "vm-host".to_owned(),
        idle_timeout_secs: 300,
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
                enabled: true,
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
                enabled: true,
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
        harness_integrations: Vec::new(),
        version_statuses: Vec::new(),
    }
}

fn dispatch_ui_action(host: &MockHost, action_id: &str, payload: Value) {
    let req = UiActionReq {
        surface_id: "nacho.ui-compute.settings".to_owned(),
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
fn merges_runtime_sandbox_and_acp_host_by_connection_id() {
    let view = model::build_view(
        Some(sample_engine()),
        Some(sample_providers()),
        Some(sample_runtimes()),
        Some(sample_sandboxes()),
        Some(sample_acp()),
    );
    assert_eq!(view.rows.len(), 4);
    assert_eq!(view.rows[0].key, "local");
    assert_eq!(view.rows[0].capabilities, vec!["threads"]);
    assert!(!view.rows[0].has_config());
    assert_eq!(view.rows[1].key, "shared-cloud");
    assert_eq!(view.rows[1].capabilities, vec!["threads", "commands"]);
    assert!(view.rows[1].runtime.is_some());
    assert!(view.rows[1].sandbox.is_some());
    assert_eq!(view.rows[2].key, "shared-vm");
    assert_eq!(view.rows[2].capabilities, vec!["commands", "CLI agents"]);
    assert_eq!(view.rows[2].quota_pct, Some(82));
    assert_eq!(view.rows[3].key, "host:http");
    assert_eq!(view.rows[3].capabilities, vec!["CLI agents"]);
}

#[test]
fn mount_keeps_provider_and_runtime_settings_reachable() {
    let host = MockHost::full();
    block_on(api::mount(&host)).unwrap();
    let calls = host.shell_calls.lock().unwrap();
    assert_eq!(calls[0].0, "unregister_plugin");
    assert_eq!(calls[0].1["plugin_id"], "nacho.ui-compute");
    let section = calls
        .iter()
        .find(|(m, _)| m == "register_settings_section")
        .map(|(_, v)| v)
        .unwrap();
    assert_eq!(section["id"], "agents");
    assert_eq!(section["label"], "Agents");
    assert_eq!(section["order"], 10);
    assert_eq!(section["replaces"], json!(["sandboxes", "acp-agents", "compute"]));
}

#[test]
fn page_renders_peer_agents_without_hero_box_and_expands_engine_inline() {
    let host = MockHost::full();
    let page_val = block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let serialized = serde_json::to_string(&page_val).unwrap();
    assert!(!serialized.contains("New threads use"));
    assert!(serialized.contains("Nacho"));
    assert!(serialized.contains("Compute & hosts"));
    assert!(serialized.contains("<svg viewBox=\\\"0 0 24 24\\\">"));
    assert!(serialized.contains("Compute spend limit"));
    assert!(!serialized.contains("Allow overage"));

    dispatch_ui_action(&host, "toggle_expand_agent", json!({ "id": "engine" }));
    let expanded_val =
        block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let expanded = serde_json::to_string(&expanded_val).unwrap();
    assert!(expanded.contains("Model API One"));
    assert!(expanded.contains("This machine"));
    assert!(expanded.contains("Cloud Host"));
}

#[test]
fn runtime_sheet_renders_deploy_plan_inside_provider_overlay() {
    let host = MockHost::full();
    dispatch_ui_action(&host, "open_provider", json!({ "key": "shared-cloud" }));
    let ov = block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    let rendered = serde_json::to_string(&ov).unwrap();
    assert!(rendered.contains("Deploy Cloud Worker"));
    assert!(rendered.contains("Deploy now"));
}

#[test]
fn save_api_provider_forwards_key_to_providers_service() {
    let host = MockHost::full();
    dispatch_ui_action(
        &host,
        "save_api_provider",
        json!({
            "provider_id": "api-one",
            "fields": { "agent-api-key-api-one": "sk-test-secret" }
        }),
    );
    let calls = host.provider_calls.lock().unwrap();
    assert!(calls.iter().any(|(m, v)| {
        m == "save_provider"
            && v["provider_id"] == "api-one"
            && v["api_key"] == "sk-test-secret"
    }));
}

#[test]
fn paste_code_auth_sheet_renders_overlay_and_completes_sign_in() {
    let host = MockHost::full();
    dispatch_ui_action(&host, "sign_in", json!({ "harness_id": "alpha" }));
    let ov_val = block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    let surface: UiSurface = serde_json::from_value(ov_val).unwrap();
    assert!(matches!(surface.root, UiNode::Overlay { .. }));
    let rendered = serde_json::to_string(&surface.root).unwrap();
    assert!(!rendered.contains("https://auth.example.com/login"));
    assert!(rendered.contains("Open sign-in link"));
    assert!(rendered.contains("Verify & Sign in"));

    dispatch_ui_action(
        &host,
        "submit_harness_code",
        json!({ "attempt_id": "att-1", "fields": { "compute-code-alpha": "code#state" } }),
    );
    let closed_val =
        block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    let closed: UiSurface = serde_json::from_value(closed_val).unwrap();
    assert!(matches!(closed.root, UiNode::Spacer));
}

#[test]
fn degrades_cleanly_when_all_services_are_unloaded() {
    let host = MockHost::new(None, None);
    let page_val = block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let surface: UiSurface = serde_json::from_value(page_val).unwrap();
    let serialized = serde_json::to_string(&surface.root).unwrap();
    assert!(serialized.contains("No agent or compute plugins active"));
}

fn disconnected_probe_host() -> MockHost {
    let mut sb = sample_sandboxes();
    sb.providers.retain(|p| p.provider.id == "vm-provider");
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
fn toggle_compute_enabled_pauses_sandbox_and_acp_host_together() {
    let host = MockHost::full();
    let page = block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let rendered = serde_json::to_string(&page).unwrap();
    assert!(rendered.contains("compute-toggle-shared-vm"));
    assert!(rendered.contains("Compute spend limit"));
    assert!(rendered.contains("Included"));
    assert!(rendered.contains("+ Overage"));
    assert!(rendered.contains("Unlimited"));

    dispatch_ui_action(
        &host,
        "toggle_compute_enabled",
        json!({ "key": "shared-vm", "enabled": false }),
    );
    let calls = host.compute_calls.lock().unwrap();
    assert!(calls.iter().any(|(s, m, v)| {
        s == services::SANDBOXES && m == "set_budget" && v["budget"]["enabled"] == false
    }));
    assert!(calls.iter().any(|(s, m, v)| {
        s == services::ACP_REMOTE && m == "set_host_enabled" && v["enabled"] == false
    }));
}

#[test]
fn unified_spend_limit_supports_range_pct_and_usd_overage_cap() {
    let host = MockHost::full();
    dispatch_ui_action(
        &host,
        "set_budget_cap",
        json!({ "safety_margin_pct": 65 }),
    );
    dispatch_ui_action(
        &host,
        "set_spend_mode",
        json!({ "mode": "overage" }),
    );
    dispatch_ui_action(
        &host,
        "set_custom_overage_cap",
        json!({ "fields": { "compute-custom-overage": "$7.50" } }),
    );
    let calls = host.compute_calls.lock().unwrap();
    assert!(calls.iter().any(|(s, m, v)| {
        s == services::SANDBOXES
            && m == "set_budget"
            && v["budget"]["allow_overage"] == false
            && v["budget"]["safety_margin_pct"] == 65
    }));
    assert!(calls.iter().any(|(s, m, v)| {
        s == services::SANDBOXES
            && m == "set_budget"
            && v["budget"]["allow_overage"] == true
            && v["budget"]["max_overage_cents"] == 500
    }));
    assert!(calls.iter().any(|(s, m, v)| {
        s == services::SANDBOXES
            && m == "set_budget"
            && v["budget"]["allow_overage"] == true
            && v["budget"]["max_overage_cents"] == 750
    }));
}

#[test]
fn loopback_redirect_extraction_and_row_spinner_during_sign_in() {
    let url = "https://auth.example.test/oauth/authorize?response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback&state=abc";
    let target = crate::loopback::extract_loopback_redirect(url).unwrap();
    assert_eq!(target.port, 1455);
    assert_eq!(target.path, "/auth/callback");
    let mut params = BTreeMap::new();
    params.insert("code".to_owned(), "xyz".to_owned());
    params.insert("state".to_owned(), "abc".to_owned());
    assert_eq!(
        crate::loopback::build_callback_url(&target, &params),
        "http://127.0.0.1:1455/auth/callback?code=xyz&state=abc"
    );

    let host = MockHost::full();
    let ui_state = crate::state::ComputeUiState {
        active_sheet: Some(crate::state::ActiveSheet::HarnessAuth {
            harness_id: "alpha".to_owned(),
            attempt: None,
            error: None,
        }),
        ..crate::state::ComputeUiState::default()
    };
    block_on(crate::state::save(&host, &ui_state)).unwrap();
    let page_val = block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let rendered = serde_json::to_string(&page_val).unwrap();
    assert!(rendered.contains("Signing in..."));
    assert!(!rendered.contains("compute-auth-alpha"));
}

#[test]
fn stale_in_flight_flags_heal_on_mount_and_on_ttl_expiry() {
    let host = MockHost::full();
    let legacy_stuck = crate::state::ComputeUiState {
        installing_harness: Some("opencode".to_owned()),
        loading_integrations: Some("opencode".to_owned()),
        banner: Some("Installing agent runtime on host...".to_owned()),
        ..crate::state::ComputeUiState::default()
    };
    block_on(crate::state::save(&host, &legacy_stuck)).unwrap();
    let loaded = block_on(crate::state::load(&host));
    assert_eq!(loaded.installing_harness, None);
    assert_eq!(loaded.loading_integrations, None);
    assert_eq!(loaded.banner, None);

    let mut fresh = crate::state::ComputeUiState::default();
    fresh.set_installing(Some("opencode".to_owned()));
    fresh.set_loading_integrations(Some("opencode".to_owned()));
    fresh.banner = Some("Installing agent runtime on host...".to_owned());
    block_on(crate::state::save(&host, &fresh)).unwrap();
    let still_active = block_on(crate::state::load(&host));
    assert_eq!(still_active.installing_harness.as_deref(), Some("opencode"));
    assert_eq!(
        still_active.loading_integrations.as_deref(),
        Some("opencode")
    );

    block_on(api::mount(&host)).unwrap();
    let after_mount = block_on(crate::state::load(&host));
    assert_eq!(after_mount.installing_harness, None);
    assert_eq!(after_mount.loading_integrations, None);
    assert_eq!(after_mount.banner, None);

    let mut expired = crate::state::ComputeUiState {
        installing_harness: Some("opencode".to_owned()),
        installing_started_ms: Some(1_000),
        loading_integrations: Some("opencode".to_owned()),
        loading_started_ms: Some(1_000),
        ..crate::state::ComputeUiState::default()
    };
    assert!(expired.expire_stale_in_flight(1_000 + 300_000));
    assert_eq!(expired.installing_harness, None);
    assert_eq!(expired.loading_integrations, None);
}

#[test]
fn agents_navigation_defers_stale_sync_once_and_skips_fresh_data() {
    let refresh = |host: &MockHost| {
        block_on(crate::refresh::on_event(
            host,
            nacho_contracts::topics::UI_UPDATED,
            &json!({"kind": "state"}),
        ));
    };
    let mut host = MockHost::full();
    refresh(&host);
    assert!(host.list_calls.lock().unwrap().is_empty());
    host.studio = json!({"active_view":"settings", "settings_tab":"agents"});
    refresh(&host);
    refresh(&host);
    let sync_calls: Vec<_> = host
        .compute_calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(s, m, _)| s == services::ACP_REMOTE && m == "sync_stale_status")
        .cloned()
        .collect();
    assert_eq!(sync_calls.len(), 1);
    assert_eq!(sync_calls[0].2["defer"], true);

    let mut fresh_acp = sample_acp();
    fresh_acp.auth_statuses[0].checked_at_ms = Some(crate::state::now_epoch_ms());
    let mut fresh_host = MockHost::new(Some(sample_sandboxes()), Some(fresh_acp));
    fresh_host.engine = Some(sample_engine());
    fresh_host.studio = host.studio.clone();
    refresh(&fresh_host);
    let fresh_calls = fresh_host
        .compute_calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(s, m, _)| s == services::ACP_REMOTE && m == "sync_stale_status")
        .count();
    assert_eq!(fresh_calls, 0);
}

fn find_nodes<'a>(node: &'a UiNode, pred: &impl Fn(&UiNode) -> bool, out: &mut Vec<&'a UiNode>) {
    if pred(node) {
        out.push(node);
    }
    match node {
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. }
        | UiNode::Scroll { children, .. } => {
            for child in children {
                find_nodes(child, pred, out);
            }
        }
        _ => {}
    }
}

#[test]
fn host_row_truncates_label_and_update_button_centers_without_broken_icon() {
    use nacho_contracts::acp_remote::{
        AcpHarnessUpdateSpec, AcpHarnessVersionStatus, AcpUpdatePhase,
    };
    use nacho_contracts::ui::ButtonVariant;

    let mut host = MockHost::full();
    if let Some(acp) = host.acp.as_mut() {
        acp.harnesses[0].update = Some(AcpHarnessUpdateSpec {
            min_major_version: None,
            version_args: vec!["--version".to_owned()],
            latest_source: None,
            update_command: Some("upgrade-cli".to_owned()),
        });
        acp.version_statuses.push(AcpHarnessVersionStatus {
            harness_id: "alpha".to_owned(),
            host_id: "vm-host".to_owned(),
            installed: true,
            installed_version: Some("2.1.341".to_owned()),
            latest_version: Some("2.1.346".to_owned()),
            update_available: true,
            phase: AcpUpdatePhase::Idle,
            message: None,
            checked_at_ms: Some(crate::state::now_epoch_ms()),
            updated_at_ms: None,
        });
    }
    let page_val = block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    let surface: UiSurface = serde_json::from_value(page_val).unwrap();

    let mut host_labels = Vec::new();
    find_nodes(
        &surface.root,
        &|n| matches!(n, UiNode::RichText { value, .. } if value == "Cloud Host"),
        &mut host_labels,
    );
    assert!(!host_labels.is_empty());
    assert!(matches!(
        host_labels[0],
        UiNode::RichText { truncate: true, .. }
    ));

    let mut update_btns = Vec::new();
    find_nodes(
        &surface.root,
        &|n| matches!(n, UiNode::ActionButton { id, .. } if id == "agents-update-alpha"),
        &mut update_btns,
    );
    assert_eq!(update_btns.len(), 1);
    assert!(matches!(
        update_btns[0],
        UiNode::ActionButton {
            label: Some(lbl),
            icon: None,
            variant: ButtonVariant::Primary,
            ..
        } if lbl == "Update"
    ));
}

fn assert_list_calls_flag(host: &MockHost, flag: &str) {
    let calls = host.list_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, services::SANDBOXES);
    assert_eq!(calls[0].1[flag], true);
    assert_eq!(calls[1].0, services::ACP_REMOTE);
    assert_eq!(calls[1].1[flag], true);
}

#[test]
fn render_ui_is_read_only_even_when_in_flight_flags_have_expired() {
    let host = MockHost::full();
    let stale = crate::state::ComputeUiState {
        installing_harness: Some("stale".to_owned()),
        installing_started_ms: Some(1),
        ..Default::default()
    };
    block_on(crate::state::save(&host, &stale)).unwrap();
    *host.writes.lock().unwrap() = 0;
    block_on(api::dispatch(&host, UI_SERVICE, "render_ui", Value::Null)).unwrap();
    assert_eq!(*host.state_reads.lock().unwrap(), 1);
    assert_list_calls_flag(&host, "cached_only");
    assert_eq!(*host.writes.lock().unwrap(), 0);
    assert!(host.compute_calls.lock().unwrap().is_empty());

    let mut ui_state = block_on(crate::state::load(&host));
    ui_state.active_sheet = Some(crate::state::ActiveSheet::Provider {
        key: "shared-vm".to_owned(),
        connect_probe: None,
        feedback: None,
        confirming_disconnect: false,
    });
    block_on(crate::state::save(&host, &ui_state)).unwrap();
    host.list_calls.lock().unwrap().clear();
    *host.state_reads.lock().unwrap() = 0;
    *host.writes.lock().unwrap() = 0;

    let _ = block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    assert_eq!(*host.state_reads.lock().unwrap(), 1);
    assert_list_calls_flag(&host, "cached_only");
    assert_eq!(*host.writes.lock().unwrap(), 0);
    assert!(host.compute_calls.lock().unwrap().is_empty());
}

#[test]
fn manual_check_all_forces_live_list_refresh() {
    let host = MockHost::full();
    dispatch_ui_action(&host, "check_all", Value::Null);
    assert_list_calls_flag(&host, "force");
}

struct ParallelModelHost {
    inner: MockHost,
    batches: Mutex<Vec<Vec<(String, String)>>>,
}

impl Host for ParallelModelHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if service == services::KERNEL_CONTROL && method == "call_parallel" {
            let calls: Vec<nacho_contracts::protocol::ParallelCall> =
                match serde_json::from_value(input) {
                    Ok(calls) => calls,
                    Err(err) => {
                        return Box::pin(
                            async move { Err(HostError::new("decode", err.to_string())) },
                        );
                    }
                };
            let pairs: Vec<(String, String)> = calls
                .iter()
                .map(|c| (c.service.clone(), c.method.clone()))
                .collect();
            self.batches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(pairs);
            let mut results = Vec::with_capacity(calls.len());
            for call in calls {
                let res = block_on(self.inner.call(&call.service, &call.method, call.input))
                    .map_err(|err| err.message);
                results.push(res);
            }
            return Box::pin(async move {
                serde_json::to_value(results)
                    .map_err(|err| HostError::new("serialize", err.to_string()))
            });
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn model_load_batches_five_rpcs_via_call_parallel_and_matches_sequential() {
    let parallel_host = ParallelModelHost {
        inner: MockHost::full(),
        batches: Mutex::new(Vec::new()),
    };
    let parallel_view = block_on(crate::model::load(&parallel_host));
    let batches = parallel_host.batches.lock().unwrap().clone();
    assert_eq!(batches.len(), 1);
    assert_eq!(
        batches[0],
        vec![
            (services::LOOP.to_owned(), "describe".to_owned()),
            (services::PROVIDERS.to_owned(), "get_state".to_owned()),
            (services::RUNTIMES.to_owned(), "list".to_owned()),
            (services::SANDBOXES.to_owned(), "list".to_owned()),
            (services::ACP_REMOTE.to_owned(), "list".to_owned()),
        ]
    );

    let seq_view = block_on(crate::model::load(&parallel_host.inner));
    assert_eq!(parallel_view.rows.len(), seq_view.rows.len());
    assert_eq!(parallel_view.agent_count(), seq_view.agent_count());
    assert!(parallel_view.engine.is_some());
    assert!(parallel_view.acp.is_some());
}

mod connections;

#[test]
fn onboarding_rows_follow_current_host_auth_and_use_existing_sheets() {
    let mut host = MockHost::full();
    let rows = |host: &MockHost| {
        block_on(api::dispatch(host, UI_SERVICE, "onboarding_agents", Value::Null))
            .unwrap()
            .to_string()
    };
    let before = rows(&host);
    assert!(before.contains("Alpha"));
    assert!(before.contains("sign_in"));
    assert!(before.contains("<svg"));
    dispatch_ui_action(&host, "sign_in", json!({"harness_id":"alpha"}));
    let overlay = block_on(api::dispatch(&host, OVERLAY_SERVICE, "render_ui", Value::Null)).unwrap();
    assert!(overlay.to_string().contains("Sign in to Alpha"));
    host.acp.as_mut().unwrap().auth_statuses[0].state = AcpAuthState::SignedIn;
    assert!(rows(&host).contains("Connected ✓"));
    host.acp.as_mut().unwrap().harnesses[0].enabled = false;
    assert_eq!(rows(&host), "[]");
}
