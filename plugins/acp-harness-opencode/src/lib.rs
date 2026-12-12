#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpHarnessUpdateSpec, AcpImageDelivery, AcpIntegrationApiSpec, AcpLatestVersionSource,
    AcpMcpDelivery, AcpModelDiscovery, AcpPermissionBinding, AcpProtocol, AcpUsageLimitsProbe,
};
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessOpencodePlugin;

pub(crate) const ID: &str = "nacho.acp-harness-opencode";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const HARNESS_ID: &str = "opencode";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M16.5 18.75h-9v-9h9v9Z" fill="#6E6E73"/><path d="M16.5 5.25h-9v13.5h9V5.25ZM21 23.25H3V.75h18v22.5Z" fill="currentColor" fill-rule="evenodd"/></svg>"##;

const SUPERVISED_CONFIG: &str = r#"{"permission":{"*":"deny","{mcp_server}_read_*":"allow","{mcp_server}_list_*":"allow","{mcp_server}_search_*":"allow","{mcp_server}_git_status":"allow","{mcp_server}_git_diff":"allow","{mcp_server}_*":"ask"}}"#;

const AUTO_EDITS_CONFIG: &str = r#"{"permission":{"*":"deny","{mcp_server}_read_*":"allow","{mcp_server}_list_*":"allow","{mcp_server}_search_*":"allow","{mcp_server}_git_status":"allow","{mcp_server}_git_diff":"allow","{mcp_server}_write_*":"allow","{mcp_server}_edit_*":"allow","{mcp_server}_delete_*":"allow","{mcp_server}_*":"ask"}}"#;

const FULL_MCP_CONFIG: &str = r#"{"permission":{"*":"deny","{mcp_server}_*":"allow"}}"#;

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
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn launch_spec() -> AcpHarnessLaunchSpec {
    AcpHarnessLaunchSpec {
        base_args: vec!["acp".to_owned()],
        extra_path_dirs: vec!["~/.opencode/bin".to_owned()],
        disable_tools_env: BTreeMap::from([(
            "OPENCODE_CONFIG_CONTENT".to_owned(),
            FULL_MCP_CONFIG.to_owned(),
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
    let binding = |cfg: &str| AcpPermissionBinding {
        args: Vec::new(),
        env: BTreeMap::from([("OPENCODE_CONFIG_CONTENT".to_owned(), cfg.to_owned())]),
        acp_mode_id: Some("build".to_owned()),
        ..AcpPermissionBinding::default()
    };
    BTreeMap::from([
        (PermissionMode::Supervised, binding(SUPERVISED_CONFIG)),
        (PermissionMode::AutoAcceptEdits, binding(AUTO_EDITS_CONFIG)),
        (PermissionMode::Auto, binding(FULL_MCP_CONFIG)),
        (PermissionMode::FullAccess, binding(FULL_MCP_CONFIG)),
    ])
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
        install_command: Some("curl -fsSL https://opencode.ai/install | bash".to_owned()),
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
            poll_oauth_path: "/api/integration/attempt/{attempt_id}".to_owned(),
            complete_oauth_path: "/api/integration/attempt/{attempt_id}/complete".to_owned(),
            delete_credential_path: "/api/credential/{credential_id}".to_owned(),
        }),
    }
}

fn update_spec() -> AcpHarnessUpdateSpec {
    AcpHarnessUpdateSpec {
        version_args: vec!["--version".to_owned()],
        latest_source: Some(AcpLatestVersionSource::JsonHttp {
            url: "https://api.github.com/repos/anomalyco/opencode/releases/latest".to_owned(),
            pointer: "/tag_name".to_owned(),
        }),
        update_command: Some(
            "opencode upgrade --method curl || curl -fsSL https://opencode.ai/install | bash"
                .to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_profile_uses_native_acp_and_all_permission_modes() {
        let p = profile();
        assert_eq!(p.id, "opencode");
        assert_eq!(p.command, "opencode");
        assert_eq!(p.protocol, AcpProtocol::AcpStdio);
        assert_eq!(p.launch.base_args, vec!["acp"]);
        assert_eq!(p.launch.extra_path_dirs, vec!["~/.opencode/bin"]);
        assert_eq!(p.launch.mcp_delivery, AcpMcpDelivery::AcpSessionServers);
        assert_eq!(p.launch.image_delivery, AcpImageDelivery::AcpPromptBlocks);
        assert_eq!(p.launch.model_discovery, AcpModelDiscovery::AcpSession);
        for mode in PermissionMode::ALL {
            let binding = p.launch.permission_modes.get(&mode);
            assert!(binding.is_some(), "missing permission binding for {mode:?}");
            assert!(
                binding
                    .and_then(|b| b.env.get("OPENCODE_CONFIG_CONTENT"))
                    .is_some_and(|v| v.contains("{mcp_server}_"))
            );
        }
        let api = p
            .auth
            .as_ref()
            .and_then(|a| a.integration_api.as_ref())
            .expect("integration api");
        assert_eq!(api.password_env.as_deref(), Some("OPENCODE_SERVER_PASSWORD"));
        assert_eq!(api.poll_oauth_path, "/api/integration/attempt/{attempt_id}");
        assert_eq!(
            api.complete_oauth_path,
            "/api/integration/attempt/{attempt_id}/complete"
        );
    }
}
