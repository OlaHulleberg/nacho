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
    assert_eq!(
        api.password_env.as_deref(),
        Some("OPENCODE_SERVER_PASSWORD")
    );
    assert_eq!(
        api.poll_oauth_path,
        "/api/integration/{integration_id}/connect/oauth/{attempt_id}"
    );
    assert_eq!(
        api.complete_oauth_path,
        "/api/integration/{integration_id}/connect/oauth/{attempt_id}/complete"
    );
}

#[test]
fn install_and_update_use_native_v2_release() {
    let update = update_spec();
    let install = auth_spec().install_command.unwrap_or_default();
    assert_eq!(update.update_command.as_deref(), Some(install.as_str()));
    assert!(
        install.contains("curl -fsSL https://opencode.ai/v2/install | bash -s -- --no-modify-path")
    );
    assert!(!install.contains("https://opencode.ai/install"));
    assert!(!install.contains("npm install"));
    assert!(!install.contains("bun add"));
    assert!(!install.contains("opencode upgrade"));
    assert_eq!(
        update.latest_source,
        Some(AcpLatestVersionSource::JsonHttp {
            url: "https://opencode.ai/update/api/latest/cli/npm".to_owned(),
            pointer: "/version".to_owned(),
        })
    );
}

#[cfg(unix)]
#[test]
fn migrates_only_legacy_installs_and_preserves_user_data() -> std::io::Result<()> {
    let status = std::process::Command::new("sh")
        .env_clear()
        .env(
            "INSTALL",
            INSTALL.replace("/usr/local/bin", r#""$HOME/system/bin""#),
        )
        .args(["-ec", include_str!("../tests/migration.sh")])
        .status()?;
    assert!(status.success());
    Ok(())
}

#[test]
fn v2_permissions_put_specific_overrides_last() -> serde_json::Result<()> {
    for mode in PermissionMode::ALL {
        let config: serde_json::Value = serde_json::from_str(&permissions::config(mode))?;
        let rules = &config["permissions"];
        assert_eq!(
            rules[0],
            serde_json::json!({"action":"*", "resource":"*", "effect":"deny"})
        );
        assert_eq!(rules[1]["action"], "{mcp_server}_*");
        if matches!(
            mode,
            PermissionMode::Supervised | PermissionMode::AutoAcceptEdits
        ) {
            assert_eq!(rules[1]["effect"], "ask");
            assert_eq!(rules[2]["action"], "{mcp_server}_read_*");
            assert_eq!(rules[2]["effect"], "allow");
            assert_eq!(
                rules[7]["action"] == "{mcp_server}_write_*",
                mode == PermissionMode::AutoAcceptEdits
            );
        } else {
            assert_eq!(rules[1]["effect"], "allow");
        }
    }
    Ok(())
}

#[test]
fn declares_fast_models_in_priority_order() {
    let preset = crate::profile();
    let config = &preset.launch.ephemeral_env["OPENCODE_CONFIG_CONTENT"];
    assert!(config.contains("deny"));
    assert!(!config.contains("allow"));
    let candidates: Vec<_> = preset
        .fast_models
        .iter()
        .map(|candidate| (candidate.model.as_str(), candidate.priority))
        .collect();
    assert_eq!(
        candidates,
        [
            ("opencode-go/gpt-6-luna", 900),
            ("opencode-go/claude-haiku-5-5", 800),
            ("opencode-go/deepseek-v4.1-flash-1017", 720),
            ("opencode-go/deepseek-v4.1-flash", 700),
            ("opencode-go/qwen3.8-flash", 600),
            ("opencode/big-pickle", 400),
        ]
    );
}
