#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;
mod permissions;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpHarnessUpdateSpec, AcpImageDelivery, AcpIntegrationApiSpec, AcpLatestVersionSource,
    AcpMcpDelivery, AcpModelDiscovery, AcpPermissionBinding, AcpProtocol, AcpUsageLimitsProbe,
};
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::providers::FastModelCandidate;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessOpencodePlugin;

pub(crate) const ID: &str = "nacho.acp-harness-opencode";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const HARNESS_ID: &str = "opencode";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M16.5 18.75h-9v-9h9v9Z" fill="#6E6E73"/><path d="M16.5 5.25h-9v13.5h9V5.25ZM21 23.25H3V.75h18v22.5Z" fill="currentColor" fill-rule="evenodd"/></svg>"##;

const INSTALL: &str = include_str!("install.sh");

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.to_owned(),
        plugin_id: Some(ID.to_owned()),
        label: "OpenCode".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        description: "Runs OpenCode v2 over native ACP stdio with Nacho MCP lockdown.".to_owned(),
        command: "opencode".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 96,
        disable_default_tools: true,
        enabled: true,
        launch: launch_spec(),
        auth: Some(auth_spec()),
        update: Some(update_spec()),
        models: Vec::new(),
        fast_models: fast_models(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn launch_spec() -> AcpHarnessLaunchSpec {
    AcpHarnessLaunchSpec {
        base_args: vec!["acp".to_owned()],
        extra_path_dirs: vec!["~/.opencode/bin".to_owned()],
        ephemeral_env: BTreeMap::from([(
            "OPENCODE_CONFIG_CONTENT".into(),
            serde_json::json!({
                "permissions": [{"action":"*","resource":"*","effect":"deny"}]
            }).to_string(),
        )]),
        disable_tools_env: BTreeMap::from([(
            "OPENCODE_CONFIG_CONTENT".to_owned(),
            permissions::config(PermissionMode::FullAccess),
        )]),
        mcp_delivery: AcpMcpDelivery::AcpSessionServers,
        image_delivery: AcpImageDelivery::AcpPromptBlocks,
        model_discovery: AcpModelDiscovery::AcpSession,
        usage_limits_probe: AcpUsageLimitsProbe::IntegrationApiGet {
            path: "/api/experimental/usage/limits".to_owned(),
        },
        permission_modes: opencode_permission_modes(),
        mode_config_id: Some("mode".to_owned()),
        ..AcpHarnessLaunchSpec::default()
    }
}

fn opencode_permission_modes() -> BTreeMap<PermissionMode, AcpPermissionBinding> {
    PermissionMode::ALL
        .into_iter()
        .map(|mode| {
            let binding = AcpPermissionBinding {
                env: BTreeMap::from([(
                    "OPENCODE_CONFIG_CONTENT".to_owned(),
                    permissions::config(mode),
                )]),
                acp_mode_id: Some("build".to_owned()),
                ..AcpPermissionBinding::default()
            };
            (mode, binding)
        })
        .collect()
}

fn auth_spec() -> AcpHarnessAuthSpec {
    AcpHarnessAuthSpec {
        challenge_kind: AcpAuthChallengeKind::AwaitApproval,
        login_args: Vec::new(),
        status_args: vec!["auth".to_owned(), "list".to_owned()],
        logout_args: Vec::new(),
        api_key_env: None,
        help_url: Some("https://opencode.ai".to_owned()),
        prompt_hint: Some(
            "Install OpenCode and connect one or more providers to use their models.".to_owned(),
        ),
        install_command: Some(INSTALL.to_owned()),
        acp_auth_method: None,
        integration_api: Some(AcpIntegrationApiSpec {
            serve_args: vec![
                "serve".to_owned(),
                "--hostname".to_owned(),
                "127.0.0.1".to_owned(),
                "--port".to_owned(),
                "{port}".to_owned(),
            ],
            password_env: Some("OPENCODE_SERVER_PASSWORD".to_owned()),
            basic_user: Some("opencode".to_owned()),
            list_path: "/api/integration".to_owned(),
            connect_key_path: "/api/integration/{integration_id}/connect/key".to_owned(),
            connect_oauth_path: "/api/integration/{integration_id}/connect/oauth".to_owned(),
            poll_oauth_path: "/api/integration/{integration_id}/connect/oauth/{attempt_id}"
                .to_owned(),
            complete_oauth_path:
                "/api/integration/{integration_id}/connect/oauth/{attempt_id}/complete".to_owned(),
            delete_credential_path: "/api/credential/{credential_id}".to_owned(),
        }),
    }
}

fn update_spec() -> AcpHarnessUpdateSpec {
    AcpHarnessUpdateSpec {
        version_args: vec!["--version".to_owned()],
        latest_source: Some(AcpLatestVersionSource::JsonHttp {
            url: "https://opencode.ai/update/api/latest/cli/npm".to_owned(),
            pointer: "/version".to_owned(),
        }),
        update_command: Some(INSTALL.to_owned()),
    }
}

fn fast_models() -> Vec<FastModelCandidate> {
    [
        ("opencode-go/gpt-6-luna", 900),
        ("opencode-go/claude-haiku-5-5", 800),
        ("opencode-go/deepseek-v4.1-flash-1017", 720),
        ("opencode-go/deepseek-v4.1-flash", 700),
        ("opencode-go/qwen3.8-flash", 600),
        ("opencode/big-pickle", 400),
    ]
    .into_iter()
    .map(|(model, priority)| FastModelCandidate {
        model: model.to_owned(),
        priority,
    })
    .collect()
}

#[cfg(test)]
mod tests;
