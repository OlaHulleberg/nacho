#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpImageDelivery, AcpJsonlDialect, AcpMcpDelivery,
    AcpProtocol,
};
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessClaudePlugin;

pub(crate) const ID: &str = "nacho.acp-harness-claude";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const HARNESS_ID: &str = "claude";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.to_owned(),
        plugin_id: Some(ID.to_owned()),
        label: "Claude Code CLI".to_owned(),
        description: "Runs claude in headless stream-json mode with strict Nacho MCP lockdown."
            .to_owned(),
        command: "claude".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 100,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec {
            base_args: vec![
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--verbose".to_owned(),
            ],
            prompt_flag: Some("-p".to_owned()),
            system_prompt_flag: Some("--append-system-prompt".to_owned()),
            resume_flag: Some("--resume".to_owned()),
            disable_tools_args: vec![
                "--tools".to_owned(),
                String::new(),
                "--permission-mode".to_owned(),
                "dontAsk".to_owned(),
            ],
            disable_tools_with_mcp_args: vec![
                "--allowedTools".to_owned(),
                "mcp__{mcp_server}__*".to_owned(),
            ],
            mcp_delivery: AcpMcpDelivery::JsonFileFlag {
                flag: "--mcp-config".to_owned(),
                strict_args: vec!["--strict-mcp-config".to_owned()],
            },
            image_delivery: AcpImageDelivery::StdinUserMessageJson {
                extra_args: vec!["--input-format".to_owned(), "stream-json".to_owned()],
            },
            jsonl_dialect: AcpJsonlDialect::AssistantContentStream,
            ..AcpHarnessLaunchSpec::default()
        },
    }
}
