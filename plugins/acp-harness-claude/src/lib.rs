#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpImageDelivery, AcpJsonlDialect, AcpMcpDelivery, AcpProtocol,
};
use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessClaudePlugin;

pub(crate) const ID: &str = "nacho.acp-harness-claude";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const HARNESS_ID: &str = "claude";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"><circle cx="12" cy="12" r="2.6" fill="currentColor" stroke="none"/><path d="M12 12l9.5 2.5M12 12l6.9 6.9M12 12l2.5 9.5M12 12l-2.5 9.5M12 12l-6.9 6.9M12 12l-9.5 2.5M12 12l-9.5-2.5M12 12l-6.9-6.9M12 12l-2.5-9.5M12 12l2.5-9.5M12 12l6.9-6.9M12 12l9.5-2.5"/></svg>"#;

const THINKING_LEVELS: [ReasoningEffort; 4] = [
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

pub fn profile() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: HARNESS_ID.to_owned(),
        plugin_id: Some(ID.to_owned()),
        label: "Claude Code".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        description: "Runs claude in headless stream-json mode with strict Nacho MCP lockdown."
            .to_owned(),
        command: "claude".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 100,
        disable_default_tools: true,
        enabled: true,
        launch: launch_spec(),
        auth: Some(auth_spec()),
        models: vec![
            "claude-opus-4-6".to_owned(),
            "claude-sonnet-4-6".to_owned(),
            "claude-haiku-4-5".to_owned(),
        ],
        model_labels: BTreeMap::from([
            ("claude-opus-4-6".to_owned(), "Claude Opus 4.6".to_owned()),
            ("claude-sonnet-4-6".to_owned(), "Claude Sonnet 4.6".to_owned()),
            ("claude-haiku-4-5".to_owned(), "Claude Haiku 4.5".to_owned()),
        ]),
        model_flag: Some("--model".to_owned()),
        model_reasoning_levels: BTreeMap::from([
            ("claude-opus-4-6".to_owned(), THINKING_LEVELS.to_vec()),
            ("claude-sonnet-4-6".to_owned(), THINKING_LEVELS.to_vec()),
        ]),
    }
}

fn launch_spec() -> AcpHarnessLaunchSpec {
    AcpHarnessLaunchSpec {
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
    }
}

fn auth_spec() -> AcpHarnessAuthSpec {
    AcpHarnessAuthSpec {
        challenge_kind: AcpAuthChallengeKind::PasteCodeBack,
        login_args: vec!["auth".to_owned(), "login".to_owned()],
        status_args: vec!["auth".to_owned(), "status".to_owned()],
        logout_args: vec!["auth".to_owned(), "logout".to_owned()],
        api_key_env: Some("ANTHROPIC_API_KEY".to_owned()),
        help_url: Some("https://claude.ai".to_owned()),
        prompt_hint: Some(
            "Open the sign-in link in your browser, approve access, and paste the code shown."
                .to_owned(),
        ),
        install_command: Some("curl -fsSL https://claude.ai/install.sh | bash".to_owned()),
    }
}
