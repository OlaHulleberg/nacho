#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpHarnessUpdateSpec, AcpImageDelivery, AcpLatestVersionSource, AcpMcpDelivery,
    AcpPermissionBinding, AcpProtocol, AcpUsageLimitsProbe,
};
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::providers::FastModelCandidate;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessVibePlugin;

pub(crate) const ID: &str = "nacho.acp-harness-vibe";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const HARNESS_ID: &str = "vibe";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3.428 3.4h3.429v3.428H3.428V3.4zm13.714 0h3.43v3.428h-3.43V3.4z" fill="#FFD800"/><path d="M3.428 6.828h6.857v3.429H3.429V6.828zm10.286 0h6.857v3.429h-6.857V6.828z" fill="#FFAF00"/><path d="M3.428 10.258h17.144v3.428H3.428v-3.428z" fill="#FF8205"/><path d="M3.428 13.686h3.429v3.428H3.428v-3.428zm6.858 0h3.429v3.428h-3.429v-3.428zm6.856 0h3.43v3.428h-3.43v-3.428z" fill="#FA500F"/><path d="M0 17.114h10.286v3.429H0v-3.429zm13.714 0H24v3.429H13.714v-3.429z" fill="#E10500"/></svg>"##;

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.to_owned(),
        plugin_id: Some(ID.to_owned()),
        label: "Mistral Vibe".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        description: "Runs Vibe with Nacho MCP tools only, preferring the app server for interactive turns.".to_owned(),
        command: "vibe-acp".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 95,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec {
            session_server_command: Some("vibe-app-server".to_owned()),
            ephemeral_env: BTreeMap::from([
                ("VIBE_SESSION_LOGGING__ENABLED".into(), "false".into()),
                ("VIBE_SESSION_LOGGING__GENERATE_TITLES".into(), "false".into()),
                ("VIBE_DISABLED_TOOLS".into(), r#"["*"]"#.into()),
                ("VIBE_ENABLE_MCP".into(), "false".into()),
                ("VIBE_ENABLE_CONNECTORS".into(), "false".into()),
            ]),
            disable_tools_env: BTreeMap::from([(
                "VIBE_ENABLED_TOOLS".to_owned(),
                "[\"{mcp_server}_*\",\"mcp_{mcp_server}.*\"]".to_owned(),
            )]),
            mcp_delivery: AcpMcpDelivery::AcpSessionServers,
            image_delivery: AcpImageDelivery::AcpPromptBlocks,
            permission_modes: vibe_permission_modes(),
            mode_config_id: Some("mode".to_owned()),
            usage_limits_probe: AcpUsageLimitsProbe::AcpExtMethod {
                method: "_account/read".to_owned(),
            },
            ..AcpHarnessLaunchSpec::default()
        },
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::AwaitApproval,
            login_args: Vec::new(),
            status_args: Vec::new(),
            logout_args: Vec::new(),
            api_key_env: Some("MISTRAL_API_KEY".to_owned()),
            help_url: Some("https://console.mistral.ai".to_owned()),
            prompt_hint: Some(
                "Open the sign-in link to authenticate with your Mistral account, then click Check status.".to_owned(),
            ),
            install_command: Some("curl -LsSf https://mistral.ai/vibe/install.sh | bash".to_owned()),
            acp_auth_method: Some("browser-auth-delegated".to_owned()),
            integration_api: None,
        }),
        update: Some(update_spec()),
        models: Vec::new(),
        fast_models: fast_models(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn vibe_permission_modes() -> BTreeMap<PermissionMode, AcpPermissionBinding> {
    let binding = |mode_id: &str| AcpPermissionBinding {
        args: Vec::new(),
        env: BTreeMap::from([(
            "VIBE_DEFAULT_APPROVAL_POLICY".to_owned(),
            mode_id.to_owned(),
        )]),
        acp_mode_id: Some(mode_id.to_owned()),
        ..AcpPermissionBinding::default()
    };
    BTreeMap::from([
        (PermissionMode::Supervised, binding("ask")),
        (PermissionMode::AutoAcceptEdits, binding("accept-edits")),
        (PermissionMode::FullAccess, binding("auto-approve")),
    ])
}

fn update_spec() -> AcpHarnessUpdateSpec {
    AcpHarnessUpdateSpec {
        min_major_version: None,
        version_args: vec!["--version".to_owned()],
        latest_source: Some(AcpLatestVersionSource::JsonHttp {
            url: "https://pypi.org/pypi/mistral-vibe/json".to_owned(),
            pointer: "/info/version".to_owned(),
        }),
        update_command: Some("curl -LsSf https://mistral.ai/vibe/install.sh | bash".to_owned()),
    }
}

fn fast_models() -> Vec<FastModelCandidate> {
    [
        ("deepseek-v4.1-flash-1017", 720),
        ("deepseek-v4.1-flash", 700),
        ("glm-5.3-flash", 550),
        ("mistral-small", 500),
    ]
    .into_iter()
    .map(|(model, priority)| FastModelCandidate {
        model: model.to_owned(),
        priority,
    })
    .collect()
}

#[test]
fn declares_fast_models_in_priority_order() {
    let preset = crate::profile();
    assert_eq!(
        preset.launch.ephemeral_env["VIBE_SESSION_LOGGING__ENABLED"],
        "false"
    );
    assert_eq!(preset.launch.ephemeral_env["VIBE_ENABLE_MCP"], "false");
    let candidates: Vec<_> = preset
        .fast_models
        .iter()
        .map(|candidate| (candidate.model.as_str(), candidate.priority))
        .collect();
    assert_eq!(
        candidates,
        [
            ("deepseek-v4.1-flash-1017", 720),
            ("deepseek-v4.1-flash", 700),
            ("glm-5.3-flash", 550),
            ("mistral-small", 500),
        ]
    );
}
