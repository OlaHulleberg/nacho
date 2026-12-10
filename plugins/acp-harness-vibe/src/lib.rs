#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpImageDelivery, AcpMcpDelivery, AcpProtocol,
};
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessVibePlugin;

pub(crate) const ID: &str = "nacho.acp-harness-vibe";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const HARNESS_ID: &str = "vibe";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.to_owned(),
        plugin_id: Some(ID.to_owned()),
        label: "Mistral Vibe (ACP)".to_owned(),
        description: "Runs vibe-acp over standard ACP stdio with Nacho MCP tools only.".to_owned(),
        command: "vibe-acp".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 95,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec {
            disable_tools_env: BTreeMap::from([
                (
                    "VIBE_ENABLED_TOOLS".to_owned(),
                    "[\"{mcp_server}_*\",\"mcp_{mcp_server}.*\"]".to_owned(),
                ),
                (
                    "VIBE_DEFAULT_APPROVAL_POLICY".to_owned(),
                    "auto-approve".to_owned(),
                ),
            ]),
            mcp_delivery: AcpMcpDelivery::AcpSessionServers,
            image_delivery: AcpImageDelivery::AcpPromptBlocks,
            ..AcpHarnessLaunchSpec::default()
        },
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::Secret,
            login_args: Vec::new(),
            status_args: Vec::new(),
            logout_args: Vec::new(),
            api_key_env: Some("MISTRAL_API_KEY".to_owned()),
            help_url: Some("https://console.mistral.ai/api-keys".to_owned()),
            prompt_hint: Some(
                "Paste a Mistral API key to store securely on the active compute host.".to_owned(),
            ),
        }),
    }
}
