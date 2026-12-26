use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthState, AcpDiscoveredCatalog, AcpDiscoveredModel, AcpHarnessAuthSpec, AcpHarnessProfile,
    AcpHostDescriptor, AcpHostKind, AcpHostReadiness, AcpProtocol, AcpProxyModelsBatchItem,
    AcpProxyModelsBatchRes, ListAcpRemoteRes,
};
use nacho_contracts::llm::ReasoningEffort;
use serde_json::{Value, json};

pub struct PoolSpec {
    pub revision: u64,
    pub delay_ms: u64,
    pub call_count: usize,
    pub completions: usize,
    pub boat_ready: bool,
}

impl Default for PoolSpec {
    fn default() -> Self {
        Self {
            revision: 1,
            delay_ms: 0,
            call_count: 0,
            completions: 0,
            boat_ready: true,
        }
    }
}

fn harness_profile(id: &str, label: &str, default_model: &str) -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: id.to_owned(),
        plugin_id: Some(format!("nacho.acp-harness-{id}")),
        label: label.to_owned(),
        description: String::new(),
        command: id.to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        models: vec![default_model.to_owned()],
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
        fast_models: Vec::new(),
        icon: Some("terminal".to_owned()),
        priority: 10,
        enabled: true,
        disable_default_tools: false,
        launch: Default::default(),
        auth: Some(AcpHarnessAuthSpec {
            status_args: vec!["auth".to_owned(), "status".to_owned()],
            ..Default::default()
        }),
        update: None,
    }
}

fn catalog(models: &[(&str, &str)]) -> AcpDiscoveredCatalog {
    AcpDiscoveredCatalog {
        models: models
            .iter()
            .map(|(id, label)| AcpDiscoveredModel {
                service_tiers: Vec::new(),
                supports_audio: false,
                id: (*id).to_owned(),
                label: (*label).to_owned(),
                reasoning_levels: vec![
                    ReasoningEffort::Low,
                    ReasoningEffort::Medium,
                    ReasoningEffort::High,
                ],
                reasoning_options: Vec::new(),
            })
            .collect(),
        ..Default::default()
    }
}

fn all_harnesses() -> Vec<AcpHarnessProfile> {
    vec![
        harness_profile("codex", "Codex", "gpt-6-luna"),
        harness_profile("claude", "Claude Code", "claude-sonnet-4-6"),
        harness_profile("opencode", "OpenCode", "deepseek-v4.1-flash-1017"),
        harness_profile("vibe", "Mistral Vibe", "devstral-2"),
    ]
}

fn tier(id: &str, label: &str, is_default: bool) -> nacho_contracts::providers::ServiceTier {
    nacho_contracts::providers::ServiceTier {
        id: id.into(),
        label: label.into(),
        description: String::new(),
        is_default,
    }
}

fn all_catalogs() -> BTreeMap<String, AcpDiscoveredCatalog> {
    let mut primary = catalog(&[
        ("gpt-6-luna", "GPT-6 Luna"),
        ("gpt-6.3-astra", "GPT-6.3 Astra"),
    ]);
    primary.models[0].service_tiers = vec![
        tier("default", "Standard", true),
        tier("priority", "Fast", false),
    ];
    BTreeMap::from([
        ("codex".to_owned(), primary),
        (
            "claude".to_owned(),
            catalog(&[
                ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
                ("claude-haiku-5-5", "Claude Haiku 5.5"),
            ]),
        ),
        (
            "opencode".to_owned(),
            catalog(&[("deepseek-v4.1-flash-1017", "DeepSeek V4.1 Flash 1017")]),
        ),
        (
            "vibe".to_owned(),
            catalog(&[("devstral-2", "Devstral 2")]),
        ),
    ])
}

fn default_hosts(boat_ready: bool) -> Vec<AcpHostDescriptor> {
    vec![
        AcpHostDescriptor {
            id: "boat".to_owned(),
            label: "Boat.dev".to_owned(),
            kind: AcpHostKind::OnDemand,
            plugin_id: "nacho.acp-host-boat".to_owned(),
            service: "service.acp_host.boat".to_owned(),
            icon: "cloud".to_owned(),
            description: "Mock Boat.dev host".to_owned(),
            connection_id: None,
            priority: 10,
            enabled: true,
            readiness: if boat_ready {
                AcpHostReadiness::Ready
            } else {
                AcpHostReadiness::NeedsSetup
            },
            status_detail: Some("Boat cloud sandbox ready".to_owned()),
            config_fields: Vec::new(),
            actions: Vec::new(),
        },
        AcpHostDescriptor {
            id: "http".to_owned(),
            label: "Static HTTP".to_owned(),
            kind: AcpHostKind::StaticHttp,
            plugin_id: "nacho.acp-remote".to_owned(),
            service: "service.acp_remote".to_owned(),
            icon: "globe".to_owned(),
            description: "Static HTTP ACP proxy".to_owned(),
            connection_id: None,
            priority: 20,
            enabled: true,
            readiness: AcpHostReadiness::NeedsSetup,
            status_detail: None,
            config_fields: Vec::new(),
            actions: Vec::new(),
        },
    ]
}

pub fn build_acp_list_response(boat_ready: bool, revision: u64) -> Value {
    let harnesses = all_harnesses();
    let catalogs = all_catalogs();
    let auth_statuses = harnesses
        .iter()
        .map(|h| nacho_contracts::acp_remote::AcpAuthStatus {
            harness_id: h.id.clone(),
            host_id: "boat".to_owned(),
            state: if boat_ready {
                AcpAuthState::SignedIn
            } else {
                AcpAuthState::SignedOut
            },
            identity: Some("e2e@nacho.local".to_owned()),
            detail: Some("Signed in · Boat.dev".to_owned()),
            checked_at_ms: Some(1),
        })
        .collect();
    let snapshot = ListAcpRemoteRes {
        active_host_id: "boat".to_owned(),
        idle_timeout_secs: 900,
        mcp_public_base_url: None,
        hosts: default_hosts(boat_ready),
        harnesses,
        auth_statuses,
        harness_integrations: Vec::new(),
        version_statuses: Vec::new(),
    };
    let mut val = serde_json::to_value(snapshot).unwrap_or_else(|_| json!({}));
    val["catalogs"] = serde_json::to_value(catalogs).unwrap_or_else(|_| json!({}));
    val["dismissed"] = json!({});
    val["fast_text_ready"] = json!(boat_ready);
    val["pool_revision"] = json!(revision);
    val
}

pub fn handle_pool_manage(spec: &mut PoolSpec, body: &Value) -> Value {
    spec.call_count += 1;
    let service = body["service"].as_str().unwrap_or_default();
    let method = body["method"].as_str().unwrap_or_default();
    let catalogs = all_catalogs();
    match (service, method) {
        ("service.acp_remote", "list") => build_acp_list_response(spec.boat_ready, spec.revision),
        ("service.acp_remote", "list_models") => {
            let hid = body["input"]["harness_id"]
                .as_str()
                .or_else(|| body["input"]["harness"]["id"].as_str())
                .unwrap_or("codex");
            let cat = catalogs.get(hid).cloned().unwrap_or_default();
            serde_json::to_value(cat).unwrap_or_else(|_| json!({ "models": [] }))
        }
        ("service.acp_remote", "list_models_batch") => {
            let items = catalogs
                .into_iter()
                .map(|(harness_id, cat)| AcpProxyModelsBatchItem {
                    harness_id,
                    result: Some(cat),
                    error: None,
                })
                .collect();
            serde_json::to_value(AcpProxyModelsBatchRes { items })
                .unwrap_or_else(|_| json!({ "items": [] }))
        }
        ("service.acp_remote", "auth_status") => {
            let hid = body["input"]["harness_id"].as_str().unwrap_or("codex");
            json!({
                "harness_id": hid,
                "host_id": "boat",
                "state": if spec.boat_ready { "signed_in" } else { "signed_out" },
                "identity": "e2e@nacho.local",
                "detail": "Signed in · Boat.dev",
                "checked_at_ms": 1,
            })
        }
        ("service.acp_remote", "read_usage_limits") => {
            json!({ "plan": "Pro", "windows": [], "detail": "Mock limits OK" })
        }
        ("service.acp_remote", "list_integrations") => {
            let hid = body["input"]["harness_id"].as_str().unwrap_or("opencode");
            json!({
                "harness_id": hid,
                "host_id": "boat",
                "installed": true,
                "integrations": [],
            })
        }
        ("service.acp_remote", "complete") => {
            spec.completions += 1;
            json!({ "content": "Mock Cloud Thread Title", "finish_reason": "stop" })
        }
        _ => json!({
            "ok": true,
            "pool_revision": spec.revision,
            "result": {},
        }),
    }
}
