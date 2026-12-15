#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpHarnessUpdateSpec, AcpImageDelivery, AcpLatestVersionSource, AcpMcpDelivery,
    AcpModelDiscovery, AcpPermissionBinding, AcpProtocol, AcpUsageLimitsProbe,
};
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::providers::FastModelCandidate;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessCodexPlugin;

pub(crate) const ID: &str = "nacho.acp-harness-codex";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const HARNESS_ID: &str = "codex";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#10A37F" fill-rule="evenodd" d="M9.205 8.658v-2.26c0-.19.072-.333.238-.428l4.543-2.616c.619-.357 1.356-.523 2.117-.523 2.854 0 4.662 2.212 4.662 4.566 0 .167 0 .357-.024.547l-4.71-2.759a.797.797 0 00-.856 0l-5.97 3.473zm10.609 8.8V12.06c0-.333-.143-.57-.429-.737l-5.97-3.473 1.95-1.118a.433.433 0 01.476 0l4.543 2.617c1.309.76 2.189 2.378 2.189 3.948 0 1.808-1.07 3.473-2.76 4.163zM7.802 12.703l-1.95-1.142c-.167-.095-.239-.238-.239-.428V5.899c0-2.545 1.95-4.472 4.591-4.472 1 0 1.927.333 2.712.928L8.23 5.067c-.285.166-.428.404-.428.737v6.898zM12 15.128l-2.795-1.57v-3.33L12 8.658l2.795 1.57v3.33L12 15.128zm1.796 7.23c-1 0-1.927-.332-2.712-.927l4.686-2.712c.285-.166.428-.404.428-.737v-6.898l1.974 1.142c.167.095.238.238.238.428v5.233c0 2.545-1.974 4.472-4.614 4.472zm-5.637-5.303l-4.544-2.617c-1.308-.761-2.188-2.378-2.188-3.948A4.482 4.482 0 014.21 6.327v5.423c0 .333.143.571.428.738l5.947 3.449-1.95 1.118a.432.432 0 01-.476 0zm-.262 3.9c-2.688 0-4.662-2.021-4.662-4.519 0-.19.024-.38.047-.57l4.686 2.71c.286.167.571.167.856 0l5.97-3.448v2.26c0 .19-.07.333-.237.428l-4.543 2.616c-.619.357-1.356.523-2.117.523zm5.899 2.83a5.947 5.947 0 005.827-4.756C22.287 18.339 24 15.84 24 13.296c0-1.665-.713-3.282-1.998-4.448.119-.5.19-.999.19-1.498 0-3.401-2.759-5.947-5.946-5.947-.642 0-1.26.095-1.88.31A5.962 5.962 0 0010.205 0a5.947 5.947 0 00-5.827 4.757C1.713 5.447 0 7.945 0 10.49c0 1.666.713 3.283 1.998 4.448-.119.5-.19 1-.19 1.499 0 3.401 2.759 5.946 5.946 5.946.642 0 1.26-.095 1.88-.309a5.96 5.96 0 004.162 1.713z"/></svg>"##;

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.to_owned(),
        plugin_id: Some(ID.to_owned()),
        label: "Codex".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        description: "Runs persistent codex app-server with live streaming and Nacho HTTP MCP."
            .to_owned(),
        command: "codex".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::JsonRpcThreadStream,
        priority: 98,
        disable_default_tools: true,
        enabled: true,
        launch: launch_spec(),
        auth: Some(auth_spec()),
        update: Some(update_spec()),
        models: Vec::new(),
        fast_models: fast_models(),
        model_labels: BTreeMap::new(),
        model_flag: Some("--model".to_owned()),
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn launch_spec() -> AcpHarnessLaunchSpec {
    AcpHarnessLaunchSpec {
        ephemeral_args: vec![
            "-c".into(),
            "mcp_servers={}".into(),
            "-c".into(),
            "web_search=\"disabled\"".into(),
            "--disable".into(),
            "apps".into(),
        ],
        ephemeral_thread_params: [("ephemeral".to_owned(), true.into())].into_iter().collect(),
        base_args: vec!["app-server".to_owned()],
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
        model_discovery: AcpModelDiscovery::JsonRpcModelList {
            args: vec!["app-server".to_owned()],
        },
        usage_limits_probe: AcpUsageLimitsProbe::JsonRpcRateLimitsRead {
            args: vec!["app-server".to_owned()],
        },
        permission_modes: codex_permission_modes(),
        ..AcpHarnessLaunchSpec::default()
    }
}

fn codex_permission_modes() -> BTreeMap<PermissionMode, AcpPermissionBinding> {
    let rpc_binding = |approval: &str, sandbox: &str, extra_args: &[&str]| AcpPermissionBinding {
        args: extra_args.iter().map(|s| (*s).to_owned()).collect(),
        env: BTreeMap::new(),
        acp_mode_id: None,
        params: BTreeMap::from([
            ("approvalPolicy".to_owned(), approval.to_owned()),
            ("sandbox".to_owned(), sandbox.to_owned()),
        ]),
    };
    BTreeMap::from([
        (
            PermissionMode::Supervised,
            rpc_binding("untrusted", "read-only", &[]),
        ),
        (
            PermissionMode::AutoAcceptEdits,
            rpc_binding("on-request", "workspace-write", &[]),
        ),
        (
            PermissionMode::Auto,
            rpc_binding(
                "on-request",
                "workspace-write",
                &["-c", "approvals_reviewer=\"auto_review\""],
            ),
        ),
        (
            PermissionMode::FullAccess,
            rpc_binding("never", "danger-full-access", &[]),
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
        install_command: Some("npm install -g @openai/codex@latest".to_owned()),
        acp_auth_method: None,
        integration_api: None,
    }
}

fn update_spec() -> AcpHarnessUpdateSpec {
    AcpHarnessUpdateSpec {
        min_major_version: None,
        version_args: vec!["--version".to_owned()],
        latest_source: Some(AcpLatestVersionSource::JsonHttp {
            url: "https://registry.npmjs.org/@openai/codex/latest".to_owned(),
            pointer: "/version".to_owned(),
        }),
        update_command: Some("npm install -g @openai/codex@latest".to_owned()),
    }
}

fn fast_models() -> Vec<FastModelCandidate> {
    vec![FastModelCandidate {
        model: "gpt-6-luna".to_owned(),
        priority: 900,
    }]
}

#[test]
fn declares_fast_models_in_priority_order() {
    let preset = crate::profile();
    let candidates: Vec<_> = preset
        .fast_models
        .iter()
        .map(|candidate| (candidate.model.as_str(), candidate.priority))
        .collect();
    assert_eq!(candidates, [("gpt-6-luna", 900),]);
    assert_eq!(preset.launch.ephemeral_thread_params["ephemeral"], true);
}
