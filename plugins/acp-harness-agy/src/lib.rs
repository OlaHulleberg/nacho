#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAgentOnlySpec, AcpAuthChallengeKind, AcpCodeLoginSpec, AcpHarnessAuthSpec,
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpHarnessUpdateSpec, AcpImageDelivery,
    AcpPermissionBinding, AcpProtocol, AcpSteering,
};
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessAgyPlugin;

const ID: &str = "nacho.acp-harness-agy";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const HARNESS_ID: &str = "agy";
const REQUIRES: [&str; 1] = [services::ACP_REMOTE];
const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 19C8 19 8 5 12 5S16 19 21 19" fill="none" stroke="#4285F4" stroke-width="4" stroke-linecap="round"/></svg>"##;

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.into(),
        plugin_id: Some(ID.into()),
        label: "Google Antigravity".into(),
        icon: Some(ICON_SVG.into()),
        description: "Runs the official Antigravity agent with native tools on your private ACP host alongside Nacho MCP.".into(),
        command: "agy".into(),
        args: vec!["acp".into(), "--sandbox".into(), "--process-per-session".into()],
        protocol: AcpProtocol::AcpStdio,
        priority: 94,
        disable_default_tools: false,
        enabled: true,
        launch: launch_spec(),
        auth: Some(auth_spec()),
        update: Some(AcpHarnessUpdateSpec {
            min_major_version: None,
            version_args: vec!["--version".into()],
            latest_source: None,
            update_command: Some("agy update".into()),
        }),
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn launch_spec() -> AcpHarnessLaunchSpec {
    let binding = AcpPermissionBinding {
        acp_mode_id: Some("default".into()),
        ..Default::default()
    };
    AcpHarnessLaunchSpec {
        agent_only: Some(AcpAgentOnlySpec {
            default_permission_mode: PermissionMode::Supervised,
            resend_current_model: true,
        }),
        code_login: Some(AcpCodeLoginSpec {
            authorization_endpoint: "https://accounts.google.com/o/oauth2/auth".into(),
            redirect_uri: "https://antigravity.google/oauth-callback".into(),
        }),
        acp_steering: AcpSteering::SupersedingPrompt,
        image_delivery: AcpImageDelivery::AcpPromptBlocks,
        permission_modes: BTreeMap::from([
            (PermissionMode::Supervised, binding.clone()),
            (PermissionMode::AutoAcceptEdits, binding.clone()),
            (PermissionMode::FullAccess, binding),
        ]),
        ..Default::default()
    }
}

fn auth_spec() -> AcpHarnessAuthSpec {
    AcpHarnessAuthSpec {
        challenge_kind: AcpAuthChallengeKind::PasteCodeBack,
        login_args: vec!["acp".into(), "--login".into()],
        status_args: vec!["login".into(), "--status".into()],
        logout_args: vec!["logout".into()],
        help_url: Some("https://antigravity.google/docs/ide/extensions/acp/".into()),
        prompt_hint: Some("Use a private, single-user host. Sign in with Google and paste only the one-time code shown by Antigravity. Never paste a token.".into()),
        install_command: Some("curl -fsSL https://antigravity.google/cli/install.sh | bash".into()),
        ..Default::default()
    }
}
