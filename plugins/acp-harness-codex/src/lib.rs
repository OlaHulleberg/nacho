#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpImageDelivery, AcpJsonlDialect, AcpMcpDelivery, AcpModelDiscovery, AcpPermissionBinding,
    AcpProtocol,
};
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessCodexPlugin;

pub(crate) const ID: &str = "nacho.acp-harness-codex";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const HARNESS_ID: &str = "codex";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a4.5 4.5 0 0 1 4.1 2.7A4.5 4.5 0 0 1 20 10a4.5 4.5 0 0 1-1.9 3.7A4.5 4.5 0 0 1 16 20a4.5 4.5 0 0 1-4.1-2.7A4.5 4.5 0 0 1 8 20a4.5 4.5 0 0 1-4-4.5 4.5 4.5 0 0 1 1.9-3.7A4.5 4.5 0 0 1 8 4a4.5 4.5 0 0 1 4-1Z"/><polygon points="12 8.5 15 10.2 15 13.8 12 15.5 9 13.8 9 10.2"/></svg>"#;

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.to_owned(),
        plugin_id: Some(ID.to_owned()),
        label: "Codex".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        description: "Runs codex exec in JSONL mode with shell disabled and Nacho HTTP MCP."
            .to_owned(),
        command: "codex".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 98,
        disable_default_tools: true,
        enabled: true,
        launch: launch_spec(),
        auth: Some(auth_spec()),
        models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: Some("--model".to_owned()),
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn launch_spec() -> AcpHarnessLaunchSpec {
    AcpHarnessLaunchSpec {
        base_args: vec![
            "exec".to_owned(),
            "--json".to_owned(),
            "--skip-git-repo-check".to_owned(),
        ],
        resume_prefix_args: vec![
            "exec".to_owned(),
            "resume".to_owned(),
            "--json".to_owned(),
            "--skip-git-repo-check".to_owned(),
        ],
        resume_positional_id: true,
        first_turn_args: vec!["--ignore-user-config".to_owned()],
        disable_tools_args: vec!["--disable".to_owned(), "shell_tool".to_owned()],
        mcp_delivery: AcpMcpDelivery::TemplatedArgsAndEnv {
            args: vec![
                "-c".to_owned(),
                "mcp_servers.{mcp_server}.url=\"{mcp_url}\"".to_owned(),
                "-c".to_owned(),
                "mcp_servers.{mcp_server}.bearer_token_env_var=\"NACHO_MCP_TOKEN\"".to_owned(),
            ],
            env: BTreeMap::from([("NACHO_MCP_TOKEN".to_owned(), "{mcp_token}".to_owned())]),
        },
        image_delivery: AcpImageDelivery::TempFileFlag {
            flag: "-i".to_owned(),
        },
        delete_session_args: vec!["delete".to_owned(), "{session_id}".to_owned()],
        jsonl_dialect: AcpJsonlDialect::ThreadItemStream,
        model_discovery: AcpModelDiscovery::JsonRpcModelList {
            args: vec!["app-server".to_owned()],
        },
        effort_args: vec![
            "-c".to_owned(),
            "model_reasoning_effort=\"{effort}\"".to_owned(),
        ],
        permission_modes: codex_permission_modes(),
        ..AcpHarnessLaunchSpec::default()
    }
}

fn codex_permission_modes() -> BTreeMap<PermissionMode, AcpPermissionBinding> {
    let args_binding = |items: &[&str]| AcpPermissionBinding {
        args: items.iter().map(|s| (*s).to_owned()).collect(),
        ..AcpPermissionBinding::default()
    };
    BTreeMap::from([
        (
            PermissionMode::Supervised,
            args_binding(&["--sandbox", "read-only", "-c", "approval_policy=\"untrusted\""]),
        ),
        (
            PermissionMode::AutoAcceptEdits,
            args_binding(&["--sandbox", "workspace-write", "-c", "approval_policy=\"on-request\""]),
        ),
        (
            PermissionMode::Auto,
            args_binding(&[
                "--sandbox",
                "workspace-write",
                "-c",
                "approval_policy=\"on-request\"",
                "-c",
                "approvals_reviewer=\"auto_review\"",
            ]),
        ),
        (
            PermissionMode::FullAccess,
            args_binding(&["--dangerously-bypass-approvals-and-sandbox"]),
        ),
    ])
}

fn auth_spec() -> AcpHarnessAuthSpec {
    AcpHarnessAuthSpec {
        challenge_kind: AcpAuthChallengeKind::AwaitApproval,
        login_args: vec!["login".to_owned()],
        status_args: vec!["login".to_owned(), "status".to_owned()],
        logout_args: vec!["logout".to_owned()],
        api_key_env: Some("OPENAI_API_KEY".to_owned()),
        help_url: Some("https://chatgpt.com".to_owned()),
        prompt_hint: Some(
            "Open the sign-in link in your browser and approve access. Nacho will finish sign-in automatically.".to_owned(),
        ),
        install_command: Some("npm install -g @openai/codex".to_owned()),
        acp_auth_method: None,
    }
}
