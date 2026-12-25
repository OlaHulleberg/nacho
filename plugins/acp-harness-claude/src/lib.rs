#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpHarnessLaunchSpec, AcpHarnessProfile,
    AcpHarnessUpdateSpec, AcpImageDelivery, AcpJsonlDialect, AcpLatestVersionSource,
    AcpMcpDelivery, AcpModelDiscovery, AcpPermissionBinding, AcpProtocol, AcpUsageLimitsProbe,
};
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::providers::FastModelCandidate;
use nacho_contracts::services;

#[cfg(feature = "native")]
pub use native::AcpHarnessClaudePlugin;

pub(crate) const ID: &str = "nacho.acp-harness-claude";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const HARNESS_ID: &str = "claude";
pub(crate) const REQUIRES: [&str; 1] = [services::ACP_REMOTE];

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4.709 15.955l4.72-2.647.08-.23-.08-.128H9.2l-.79-.048-2.698-.073-2.339-.097-2.266-.122-.571-.121L0 11.784l.055-.352.48-.321.686.06 1.52.103 2.278.158 1.652.097 2.449.255h.389l.055-.157-.134-.098-.103-.097-2.358-1.596-2.552-1.688-1.336-.972-.724-.491-.364-.462-.158-1.008.656-.722.881.06.225.061.893.686 1.908 1.476 2.491 1.833.365.304.145-.103.019-.073-.164-.274-1.355-2.446-1.446-2.49-.644-1.032-.17-.619a2.97 2.97 0 01-.104-.729L6.283.134 6.696 0l.996.134.42.364.62 1.414 1.002 2.229 1.555 3.03.456.898.243.832.091.255h.158V9.01l.128-1.706.237-2.095.23-2.695.08-.76.376-.91.747-.492.584.28.48.685-.067.444-.286 1.851-.559 2.903-.364 1.942h.212l.243-.242.985-1.306 1.652-2.064.73-.82.85-.904.547-.431h1.033l.76 1.129-.34 1.166-1.064 1.347-.881 1.142-1.264 1.7-.79 1.36.073.11.188-.02 2.856-.606 1.543-.28 1.841-.315.833.388.091.395-.328.807-1.969.486-2.309.462-3.439.813-.042.03.049.061 1.549.146.662.036h1.622l3.02.225.79.522.474.638-.079.485-1.215.62-1.64-.389-3.829-.91-1.312-.329h-.182v.11l1.093 1.068 2.006 1.81 2.509 2.33.127.578-.322.455-.34-.049-2.205-1.657-.851-.747-1.926-1.62h-.128v.17l.444.649 2.345 3.521.122 1.08-.17.353-.608.213-.668-.122-1.374-1.925-1.415-2.167-1.143-1.943-.14.08-.674 7.254-.316.37-.729.28-.607-.461-.322-.747.322-1.476.389-1.924.315-1.53.286-1.9.17-.632-.012-.042-.14.018-1.434 1.967-2.18 2.945-1.726 1.845-.414.164-.717-.37.067-.662.401-.589 2.388-3.036 1.44-1.882.93-1.086-.006-.158h-.055L4.132 18.56l-1.13.146-.487-.456.061-.746.231-.243 1.908-1.312-.006.006z" fill="#D97757" fill-rule="nonzero"/></svg>"##;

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
            "--no-session-persistence".to_owned(),
            "--disable-slash-commands".to_owned(),
            "--setting-sources".to_owned(),
            String::new(),
        ],
        base_args: vec![
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--include-partial-messages".to_owned(),
            "--verbose".to_owned(),
        ],
        prompt_flag: Some("-p".to_owned()),
        system_prompt_flag: Some("--append-system-prompt".to_owned()),
        resume_flag: Some("--resume".to_owned()),
        disable_tools_args: vec!["--tools".to_owned(), String::new()],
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
        model_discovery: AcpModelDiscovery::ControlInitialize {
            args: vec![
                "--input-format".to_owned(),
                "stream-json".to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--verbose".to_owned(),
            ],
        },
        usage_limits_probe: AcpUsageLimitsProbe::ControlGetUsage {
            args: vec![
                "--input-format".to_owned(),
                "stream-json".to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--verbose".to_owned(),
            ],
        },
        effort_flag: Some("--effort".to_owned()),
        permission_modes: claude_permission_modes(),
        persistent_stdin_turns: true,
        persistent_stdin_args: vec![
            "--input-format".to_owned(),
            "stream-json".to_owned(),
            "--replay-user-messages".to_owned(),
            "--permission-prompt-tool".to_owned(),
            "stdio".to_owned(),
        ],
        ..AcpHarnessLaunchSpec::default()
    }
}

fn claude_permission_modes() -> BTreeMap<PermissionMode, AcpPermissionBinding> {
    let binding = |mode: &str| AcpPermissionBinding {
        args: vec!["--permission-mode".to_owned(), mode.to_owned()],
        ..AcpPermissionBinding::default()
    };
    BTreeMap::from([
        (PermissionMode::Supervised, binding("default")),
        (PermissionMode::AutoAcceptEdits, binding("acceptEdits")),
        (PermissionMode::Auto, binding("auto")),
        (PermissionMode::FullAccess, binding("dontAsk")),
    ])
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
        acp_auth_method: None,
        integration_api: None,
    }
}

fn update_spec() -> AcpHarnessUpdateSpec {
    AcpHarnessUpdateSpec {
        min_major_version: None,
        version_args: vec!["--version".to_owned()],
        latest_source: Some(AcpLatestVersionSource::PlainTextHttp {
            url: "https://downloads.claude.ai/claude-code-releases/latest".to_owned(),
        }),
        update_command: Some(
            "claude update || curl -fsSL https://claude.ai/install.sh | bash".to_owned(),
        ),
    }
}

fn fast_models() -> Vec<FastModelCandidate> {
    vec![FastModelCandidate {
        model: "claude-haiku-5-5".to_owned(),
        priority: 800,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_persistent_runs_route_decisions_over_stdio() {
        let launch = profile().launch;
        let has_stdio = |args: &[String]| {
            args.windows(2)
                .any(|pair| pair == ["--permission-prompt-tool", "stdio"])
        };
        assert!(has_stdio(&launch.persistent_stdin_args));
        assert!(!has_stdio(&launch.base_args));
        assert!(!has_stdio(&launch.ephemeral_args));
        assert_eq!(
            launch.permission_modes[&PermissionMode::Supervised].args,
            ["--permission-mode", "default"]
        );
        assert_eq!(
            launch.permission_modes[&PermissionMode::FullAccess].args,
            ["--permission-mode", "dontAsk"]
        );
    }
}
