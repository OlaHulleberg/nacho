#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};

use axum::http::{HeaderMap, HeaderValue, header};
use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpImageDelivery, AcpJsonlDialect, AcpMcpBinding,
    AcpMcpDelivery, AcpProtocol, AcpProxyTurnReq,
};
use nacho_contracts::llm::ImageAttachment;

use crate::acp_stdio;
use crate::cli_stream;
use crate::state::ProxyState;
use crate::{is_authorized, validate_bind_auth};

pub(crate) fn sample_req(
    command: &str,
    protocol: AcpProtocol,
    launch: AcpHarnessLaunchSpec,
) -> AcpProxyTurnReq {
    AcpProxyTurnReq {
        session_id: "sess-1".to_owned(),
        turn_id: 2,
        prompt: "inspect tests".to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        system_prompt: Some("use MCP tools only".to_owned()),
        fresh: true,
        ephemeral: false,
        external_session_id: None,
        harness: AcpHarnessProfile {
            id: command.to_owned(),
            plugin_id: None,
            label: command.to_owned(),
            icon: None,
            description: String::new(),
            command: command.to_owned(),
            args: Vec::new(),
            protocol,
            priority: 100,
            disable_default_tools: true,
            enabled: true,
            launch,
            auth: None,
            update: None,
            models: Vec::new(),
            fast_models: Vec::new(),
            model_labels: BTreeMap::new(),
            model_flag: None,
            model_reasoning_levels: BTreeMap::new(),
        },
        mcp: Some(AcpMcpBinding {
            url: "https://worker.example.com/sessions/sess-1/mcp".to_owned(),
            token: "nmcp_secret".to_owned(),
            server_name: "nacho".to_owned(),
        }),
        idle_timeout_secs: 300,
        model: None,
        reasoning_effort: None,
        reasoning_effort_value: None,
        model_config_id: None,
        thought_config_id: None,
        permission_mode: nacho_contracts::llm::PermissionMode::FullAccess,
        mode_config_id: None,
        available_modes: Vec::new(),
    }
}

fn sample_image() -> ImageAttachment {
    ImageAttachment {
        id: "img-1".to_owned(),
        name: "shot.png".to_owned(),
        mime_type: "image/png".to_owned(),
        size_bytes: 8,
        data_base64: "iVBORw0KGgo=".to_owned(),
    }
}

#[test]
fn json_file_mcp_delivery_and_stdin_images_render_declaratively() {
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["--output-format".to_owned(), "stream-json".to_owned()],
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
        ..AcpHarnessLaunchSpec::default()
    };
    let mut req = sample_req("agent-a", AcpProtocol::CliJsonStream, launch);
    req.images.push(sample_image());
    let spec = cli_stream::build_cli_spec(&req, None).unwrap();
    assert!(spec.args.windows(2).any(|w| w[0] == "--tools" && w[1].is_empty()));
    assert!(spec.args.iter().any(|a| a == "--strict-mcp-config"));
    assert!(spec.args.windows(2).any(|w| w[0] == "--input-format" && w[1] == "stream-json"));
    let stdin = spec.stdin_payload.unwrap();
    assert!(stdin.contains("\"type\":\"image\""));
    assert!(stdin.contains("iVBORw0KGgo="));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&spec.temp_files[0])
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    for path in spec.temp_files {
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn templated_args_temp_image_flag_and_resume_prefix_render_declaratively() {
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["exec".to_owned(), "--json".to_owned()],
        resume_prefix_args: vec!["exec".to_owned(), "resume".to_owned(), "--json".to_owned()],
        resume_positional_id: true,
        first_turn_args: vec!["--ignore-user-config".to_owned()],
        disable_tools_args: vec!["--disable".to_owned(), "shell_tool".to_owned()],
        mcp_delivery: AcpMcpDelivery::TemplatedArgsAndEnv {
            args: vec![
                "-c".to_owned(),
                "mcp_servers.{mcp_server}.url=\"{mcp_url}\"".to_owned(),
            ],
            env: BTreeMap::from([("NACHO_MCP_TOKEN".to_owned(), "{mcp_token}".to_owned())]),
        },
        image_delivery: AcpImageDelivery::TempFileFlag {
            flag: "-i".to_owned(),
        },
        jsonl_dialect: AcpJsonlDialect::ThreadItemStream,
        ..AcpHarnessLaunchSpec::default()
    };
    let mut req = sample_req("agent-b", AcpProtocol::CliJsonStream, launch);
    req.images.push(sample_image());
    let spec = cli_stream::build_cli_spec(&req, Some("thread-99")).unwrap();
    assert!(spec.args.windows(2).any(|w| w[0] == "exec" && w[1] == "resume"));
    assert!(spec.args.iter().any(|a| a == "-i"));
    assert!(spec.args.iter().any(|a| a == "thread-99"));
    assert_eq!(spec.temp_files.len(), 1);
    for path in spec.temp_files {
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn acp_stdio_renders_image_blocks_mcp_servers_and_env_templates() {
    let launch = AcpHarnessLaunchSpec {
        disable_tools_env: BTreeMap::from([(
            "CUSTOM_ENABLED_TOOLS".to_owned(),
            "[\"{mcp_server}_*\"]".to_owned(),
        )]),
        image_delivery: AcpImageDelivery::AcpPromptBlocks,
        ..AcpHarnessLaunchSpec::default()
    };
    let mut req = sample_req("agent-acp", AcpProtocol::AcpStdio, launch);
    req.images.push(sample_image());
    let blocks = acp_stdio::build_prompt_blocks(&req);
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "image");
    assert_eq!(blocks[0]["mimeType"], "image/png");
    let env = acp_stdio::acp_child_env(&req);
    assert!(env.iter().any(|(k, v)| k == "CUSTOM_ENABLED_TOOLS" && v == "[\"nacho_*\"]"));
}

#[test]
fn acp_audio_is_advertised_even_without_a_model_picker() {
    use serde_json::json;
    let harness = sample_req("agent", AcpProtocol::AcpStdio, Default::default()).harness;
    let init = json!({"result":{"agentCapabilities":{"promptCapabilities":{"audio":true}}}});
    let no_picker = crate::models::probe_catalog(&harness, Some(&init), &json!({}));
    assert_eq!(no_picker.models[0].id, harness.id);
    assert!(no_picker.models[0].supports_audio);
    let picker = json!({"models":{"availableModels":[{"modelId":"fast","name":"Fast"}]}});
    let catalog = crate::models::probe_catalog(&harness, Some(&init), &picker);
    assert_eq!(catalog.models[0].id, "fast");
    assert!(catalog.models[0].supports_audio);
    assert!(!crate::models::probe_catalog(&harness, None, &picker).models[0].supports_audio);
}

#[test]
fn audio_inputs_require_explicit_capability() {
    use serde_json::json;
    let catalog = crate::models::parse_jsonrpc_model_list_catalog(&json!({
        "data": [{"id":"old"}, {"id":"vision", "inputModalities":["text","image"]}]
    }));
    assert_eq!(catalog.models.len(), 2);
    assert!(catalog.models.iter().all(|model| !model.supports_audio));
    assert!(!acp_stdio::supports_audio(&json!({})));
    assert!(!acp_stdio::supports_audio(&json!({"agentCapabilities":{"promptCapabilities":{"audio":false}}})));
    let mut req = sample_req("agent", AcpProtocol::AcpStdio, Default::default());
    req.audio.push(nacho_contracts::llm::AudioAttachment {
            id: "voice".into(),
            name: "Voice message".into(),
            mime_type: "audio/wav".into(),
            size_bytes: 4,
            data_base64: "UklGRg==".into(),
            duration_ms: 10,
        });
    let blocks = acp_stdio::build_prompt_blocks(&req);
    assert_eq!(blocks[0], json!({"type":"audio", "mimeType":"audio/wav", "data":"UklGRg=="}));
    assert_eq!(blocks[1]["type"], "text");
}

#[test]
fn permission_request_reply_selects_allow_once() {
    let params = serde_json::json!({
        "options": [
            { "optionId": "deny", "kind": "reject_once" },
            { "optionId": "allow_1", "kind": "allow_once" }
        ]
    });
    let reply = acp_stdio::build_agent_request_reply(
        &serde_json::json!(9),
        "session/request_permission",
        Some(&params),
        nacho_contracts::llm::PermissionMode::FullAccess,
    );
    assert_eq!(reply["id"], 9);
    assert_eq!(reply["result"]["outcome"]["outcome"], "selected");
    assert_eq!(reply["result"]["outcome"]["optionId"], "allow_1");

    let exec_params = serde_json::json!({
        "toolCall": { "kind": "execute" },
        "options": [
            { "optionId": "deny", "kind": "reject_once" },
            { "optionId": "allow_1", "kind": "allow_once" }
        ]
    });
    let supervised = acp_stdio::build_agent_request_reply(
        &serde_json::json!(10),
        "session/request_permission",
        Some(&exec_params),
        nacho_contracts::llm::PermissionMode::Supervised,
    );
    assert_eq!(supervised["result"]["outcome"]["optionId"], "deny");

    let edit_params = serde_json::json!({
        "toolCall": { "kind": "edit" },
        "options": [
            { "optionId": "deny", "kind": "reject_once" },
            { "optionId": "allow_1", "kind": "allow_once" }
        ]
    });
    let auto_edits = acp_stdio::build_agent_request_reply(
        &serde_json::json!(11),
        "session/request_permission",
        Some(&edit_params),
        nacho_contracts::llm::PermissionMode::AutoAcceptEdits,
    );
    assert_eq!(auto_edits["result"]["outcome"]["optionId"], "allow_1");
    let auto_edits_exec = acp_stdio::build_agent_request_reply(
        &serde_json::json!(12),
        "session/request_permission",
        Some(&exec_params),
        nacho_contracts::llm::PermissionMode::AutoAcceptEdits,
    );
    assert_eq!(auto_edits_exec["result"]["outcome"]["optionId"], "deny");
}

#[test]
fn bearer_auth_enforces_token_when_configured() {
    let state = ProxyState::try_new(Some("top-secret".to_owned()), 300, false).unwrap();
    let mut headers = HeaderMap::new();
    assert!(!is_authorized(&state, &headers));
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer wrong"));
    assert!(!is_authorized(&state, &headers));
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer top-secret"));
    assert!(is_authorized(&state, &headers));
}

#[test]
fn bind_auth_guard_rejects_unauthenticated_non_loopback() {
    let all = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert!(validate_bind_auth(all, None, false).is_err());
    assert!(validate_bind_auth(all, Some("   "), false).is_err());
    assert!(validate_bind_auth(all, Some("secret"), false).is_ok());
    assert!(validate_bind_auth(all, None, true).is_ok());
    assert!(validate_bind_auth(lo, None, false).is_ok());
}

#[test]
fn auth_parse_extracts_url_code_and_identity() {
    let sample = "\x1b[32mOpen https://auth.example.com/device?a=1.\x1b[0m\nEnter code: ABCD-12345\nSigned in as dev@example.com";
    assert_eq!(
        crate::auth_parse::extract_url(sample).as_deref(),
        Some("https://auth.example.com/device?a=1")
    );
    assert_eq!(
        crate::auth_parse::extract_device_code(sample).as_deref(),
        Some("ABCD-12345")
    );
    assert_eq!(
        crate::auth_parse::extract_identity(sample).as_deref(),
        Some("dev@example.com")
    );
}

fn paste_code_harness() -> AcpHarnessProfile {
    use nacho_contracts::acp_remote::{AcpAuthChallengeKind, AcpHarnessAuthSpec};

    AcpHarnessProfile {
        id: "mock-paste".to_owned(),
        plugin_id: None,
        label: "Mock Paste".to_owned(),
        icon: None,
        description: String::new(),
        command: "sh".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 100,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::PasteCodeBack,
            login_args: vec![
                "-c".to_owned(),
                "echo 'Visit https://auth.example.com/oauth'; read code; [ \"$code\" = 'ok123' ] && echo 'Logged in as user@example.com'".to_owned(),
            ],
            status_args: vec!["-c".to_owned(), "echo 'Logged in as user@example.com'".to_owned()],
            logout_args: Vec::new(),
            api_key_env: None,
            help_url: None,
            prompt_hint: None,
            install_command: None,
            acp_auth_method: None,
            integration_api: None,
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn auth_paste_code_flow_works() {
    use nacho_contracts::acp_remote::{AcpAuthState, AcpProxyAuthStartReq, AcpProxyAuthStatusReq};

    let state = ProxyState::try_new(Some("tok".to_owned()), 300, false).unwrap();
    let harness = paste_code_harness();
    let started = crate::auth::start_auth(
        &state,
        AcpProxyAuthStartReq {
            harness: harness.clone(),
            timeout_secs: Some(30),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        started.verification_url.as_deref(),
        Some("https://auth.example.com/oauth")
    );
    let done = crate::auth::respond_auth(&state, &started.attempt_id, "ok123")
        .await
        .unwrap();
    assert_eq!(done.state, AcpAuthState::SignedIn);
    assert_eq!(done.identity.as_deref(), Some("user@example.com"));

    let status = crate::auth::check_status(&state, &AcpProxyAuthStatusReq { harness }).await;
    assert_eq!(status.state, AcpAuthState::SignedIn);
    assert_eq!(status.identity.as_deref(), Some("user@example.com"));
}

#[tokio::test]
async fn auth_secret_key_flow_works() {
    use nacho_contracts::acp_remote::{
        AcpAuthChallengeKind, AcpAuthState, AcpHarnessAuthSpec, AcpProxyAuthKeyReq,
        AcpProxyAuthStatusReq,
    };

    let key_harness = AcpHarnessProfile {
        id: "mock-secret".to_owned(),
        plugin_id: None,
        label: "Mock Secret".to_owned(),
        icon: None,
        description: String::new(),
        command: "sh".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 90,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::Secret,
            api_key_env: Some("MOCK_AGENT_TEST_KEY".to_owned()),
            ..AcpHarnessAuthSpec::default()
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    };
    let saved = crate::auth::set_auth_key(&AcpProxyAuthKeyReq {
        harness: key_harness.clone(),
        secret: "sk-test-value".to_owned(),
    })
    .await
    .unwrap();
    assert_eq!(saved.state, AcpAuthState::SignedIn);
    let logged_out = crate::auth::logout_auth(&AcpProxyAuthStatusReq {
        harness: key_harness,
    })
    .await
    .unwrap();
    assert_eq!(logged_out.state, AcpAuthState::SignedOut);
}

#[test]
fn parses_acp_session_config_options_models() {
    use nacho_contracts::llm::ReasoningEffort;
    use serde_json::json;

    let acp = crate::models::parse_acp_session_catalog(&json!({
        "sessionId": "s1",
        "configOptions": [
            {
                "id": "model",
                "category": "model",
                "currentValue": "model-b",
                "options": [
                    { "value": "model-a", "name": "Model A", "_meta": { "thinking_levels": ["low", "high"] } },
                    { "value": "model-b", "name": "Model B" }
                ]
            },
            {
                "id": "thinking",
                "category": "thought_level",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" }
                ]
            }
        ]
    }));
    assert_eq!(acp.model_config_id.as_deref(), Some("model"));
    assert_eq!(acp.thought_config_id.as_deref(), Some("thinking"));
    assert_eq!(acp.models.len(), 2);
    assert_eq!(acp.models[0].id, "model-a");
    assert_eq!(acp.models[0].reasoning_levels, vec![ReasoningEffort::Low, ReasoningEffort::High]);
    assert_eq!(
        acp.models[1].reasoning_levels,
        vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High]
    );
}

#[test]
fn parses_native_reasoning_options_without_renaming_them() {
    use nacho_contracts::llm::ReasoningOption;
    use serde_json::json;

    let acp = crate::models::parse_acp_session_catalog(&json!({
        "sessionId": "s1",
        "configOptions": [
            {
                "id": "model",
                "category": "model",
                "currentValue": "m1",
                "options": [
                    { "value": "m1", "name": "Model One" }
                ]
            },
            {
                "id": "thinking",
                "category": "thought_level",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "turbo", "name": "Max Harness" }
                ]
            }
        ]
    }));
    assert_eq!(
        acp.models[0].reasoning_options,
        vec![
            ReasoningOption {
                value: "low".to_owned(),
                label: "Low".to_owned(),
                effort: Some(nacho_contracts::llm::ReasoningEffort::Low),
            },
            ReasoningOption {
                value: "turbo".to_owned(),
                label: "Max Harness".to_owned(),
                effort: None,
            },
        ]
    );
    assert_eq!(acp.models[0].reasoning_options[1].label(), "Max Harness");
}

#[test]
fn parses_control_initialize_and_jsonrpc_model_lists() {
    use nacho_contracts::llm::ReasoningEffort;
    use serde_json::json;

    let ctrl = crate::models::parse_control_initialize_catalog(&json!({
        "type": "control_response",
        "response": {
            "request_id": "nacho-models",
            "response": {
                "models": [
                    { "value": "default", "resolvedModel": "m-top", "displayName": "Default", "supportedEffortLevels": ["low", "high"] },
                    { "value": "top", "resolvedModel": "m-top", "displayName": "Top Model", "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"] },
                    { "value": "old", "resolvedModel": "m-old", "displayName": "Old Model", "overflow": true }
                ]
            }
        }
    }));
    assert_eq!(ctrl.models.len(), 1);
    assert_eq!(ctrl.models[0].id, "m-top");
    assert_eq!(ctrl.models[0].label, "Top Model");
    assert_eq!(
        ctrl.models[0].reasoning_levels,
        vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Extra
        ]
    );

    let rpc = crate::models::parse_jsonrpc_model_list_catalog(&json!({
        "data": [
            {
                "id": "m-1",
                "model": "m-1",
                "displayName": "Model One",
                "inputModalities": ["text", "audio"],
                "hidden": false,
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "low" },
                    { "reasoningEffort": "xhigh" }
                ]
            },
            { "id": "m-hidden", "model": "m-hidden", "displayName": "Hidden", "hidden": true }
        ]
    }));
    assert_eq!(rpc.models.len(), 1);
    assert!(rpc.models[0].supports_audio);
    assert_eq!(rpc.models[0].id, "m-1");
    assert_eq!(rpc.models[0].label, "Model One");
    assert_eq!(rpc.models[0].reasoning_levels, vec![ReasoningEffort::Low, ReasoningEffort::Extra]);
}

fn parse_control_model_labels(models: serde_json::Value) -> Vec<(String, String)> {
    use serde_json::json;

    let ctrl = crate::models::parse_control_initialize_catalog(&json!({
        "type": "control_response",
        "response": {
            "request_id": "nacho-models",
            "response": { "models": models }
        }
    }));
    ctrl.models.into_iter().map(|m| (m.id, m.label)).collect()
}

#[test]
fn control_initialize_preserves_versioned_labels_from_description_and_id() {
    use serde_json::json;

    let labels = parse_control_model_labels(json!([
        {
            "value": "opus",
            "resolvedModel": "claude-opus-5-5",
            "displayName": "Opus",
            "description": "Opus 5.5 · For complex work and everyday tasks"
        },
        {
            "value": "fable",
            "resolvedModel": "claude-fable-5-2",
            "displayName": "Fable",
            "description": "Fable 5.2 · Most capable for ambitious work"
        },
        {
            "value": "sonnet",
            "resolvedModel": "claude-sonnet-5-5",
            "displayName": "Sonnet",
            "description": "Most efficient for simpler tasks"
        },
        {
            "value": "sonnet-major",
            "resolvedModel": "claude-sonnet-5",
            "displayName": "Sonnet",
            "description": "Balanced everyday model"
        },
        {
            "value": "haiku",
            "resolvedModel": "claude-haiku-4-5-20251001",
            "displayName": "Haiku",
            "description": "Fastest for quick answers"
        },
        {
            "value": "already-versioned",
            "resolvedModel": "claude-opus-5-6",
            "displayName": "Opus 5.5",
            "description": "Opus 5.5 · For complex work and everyday tasks"
        }
    ]));
    let expected: Vec<(&str, &str)> = vec![
        ("claude-opus-5-5", "Opus 5.5"),
        ("claude-fable-5-2", "Fable 5.2"),
        ("claude-sonnet-5-5", "Sonnet 5.5"),
        ("claude-sonnet-5", "Sonnet 5"),
        ("claude-haiku-4-5-20251001", "Haiku 4.5"),
        ("claude-opus-5-6", "Opus 5.5"),
    ];
    let actual: Vec<(&str, &str)> = labels
        .iter()
        .map(|(id, label)| (id.as_str(), label.as_str()))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn control_initialize_handles_default_entry_separators_and_fallbacks() {
    use serde_json::json;

    let labels = parse_control_model_labels(json!([
        {
            "value": "default",
            "resolvedModel": "claude-opus-5-5",
            "displayName": "Default (recommended)",
            "description": "Opus 5.5 · For complex work and everyday tasks"
        },
        {
            "value": "alpha",
            "resolvedModel": "alpha-2-0",
            "displayName": "Alpha",
            "description": "Alpha 2.0 - Dash separated description"
        },
        {
            "value": "beta",
            "resolvedModel": "beta-3-1",
            "displayName": "Beta",
            "description": "Beta 3.1 — Em-dash separated description"
        },
        {
            "value": "gamma",
            "resolvedModel": "gamma-1-0",
            "displayName": "   "
        }
    ]));
    assert_eq!(
        labels,
        vec![
            ("claude-opus-5-5".to_owned(), "Opus 5.5".to_owned()),
            ("alpha-2-0".to_owned(), "Alpha 2.0".to_owned()),
            ("beta-3-1".to_owned(), "Beta 3.1".to_owned()),
            ("gamma-1-0".to_owned(), "gamma-1-0".to_owned()),
        ]
    );

    let without_prefix = parse_control_model_labels(json!([
        {
            "value": "default",
            "resolvedModel": "claude-opus-5-5",
            "displayName": "Default (recommended)",
            "description": "For complex work and everyday tasks"
        }
    ]));
    assert_eq!(
        without_prefix,
        vec![(
            "claude-opus-5-5".to_owned(),
            "Default (recommended)".to_owned()
        )]
    );
}

const MOCK_ACP_AUTH_SCRIPT: &str = r#"import json, sys
for line in sys.stdin:
    req = json.loads(line)
    rid, m = req["id"], req["method"]
    if m == "initialize":
        assert req["params"]["clientCapabilities"]["_meta"]["browser-auth-delegated"] is True
        res = {"protocolVersion": 1, "authMethods": [{"id": "browser-auth-delegated"}]}
    elif m == "_auth/status":
        res = {"authenticated": True, "authState": "env_file"}
    elif m == "_auth/signOut":
        res = {}
    elif m == "authenticate":
        meta = req["params"]["_meta"]
        if meta["action"] == "start":
            res = {"_meta": {"browser-auth-delegated": {"attemptId": "att-1", "signInUrl": "https://console.example.test/auth"}}}
        else:
            assert meta["attemptId"] == "att-1"
            res = {"_meta": {"browser-auth-delegated": {"attemptId": "att-1", "status": "completed"}}}
    else:
        res = {}
    print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}), flush=True)
"#;

fn mock_acp_browser_harness() -> AcpHarnessProfile {
    use nacho_contracts::acp_remote::{AcpAuthChallengeKind, AcpHarnessAuthSpec};

    AcpHarnessProfile {
        id: "mock-acp-browser".to_owned(),
        plugin_id: None,
        label: "Mock ACP Browser".to_owned(),
        icon: None,
        description: String::new(),
        command: "python3".to_owned(),
        args: vec![
            "-u".to_owned(),
            "-c".to_owned(),
            MOCK_ACP_AUTH_SCRIPT.to_owned(),
        ],
        protocol: AcpProtocol::AcpStdio,
        priority: 95,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::AwaitApproval,
            acp_auth_method: Some("browser-auth-delegated".to_owned()),
            ..AcpHarnessAuthSpec::default()
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn acp_delegated_browser_auth_flow_works() {
    use nacho_contracts::acp_remote::{
        AcpAuthState, AcpProxyAuthStartReq, AcpProxyAuthStatusReq,
    };

    let harness = mock_acp_browser_harness();
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let started = crate::auth::start_auth(
        &state,
        AcpProxyAuthStartReq {
            harness: harness.clone(),
            timeout_secs: Some(30),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        started.verification_url.as_deref(),
        Some("https://console.example.test/auth")
    );
    let mut final_state = started.state;
    for _ in 0..20 {
        final_state = crate::auth::poll_auth(&state, &started.attempt_id)
            .await
            .unwrap()
            .state;
        if final_state != AcpAuthState::Pending {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(final_state, AcpAuthState::SignedIn);
    let status = crate::auth::check_status(
        &state,
        &AcpProxyAuthStatusReq {
            harness: harness.clone(),
        },
    )
    .await;
    assert_eq!(status.state, AcpAuthState::SignedIn);
    let logged_out = crate::auth::logout_auth(&AcpProxyAuthStatusReq { harness })
        .await
        .unwrap();
    assert_eq!(logged_out.state, AcpAuthState::SignedOut);
}

const MOCK_LOOPBACK_SERVER_SCRIPT: &str = r#"from http.server import BaseHTTPRequestHandler, HTTPServer
done = False
class H(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        global done
        if self.path.startswith("/auth/callback?code=ok"):
            self.send_response(302)
            self.send_header("Location", "/success?ok=1")
            self.end_headers()
        elif self.path.startswith("/success?ok=1"):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"ok")
            done = True
        else:
            self.send_response(404)
            self.end_headers()
srv = HTTPServer(("127.0.0.1", 0), H)
port = srv.server_port
print(f"https://auth.example.test/oauth?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fauth%2Fcallback", flush=True)
while not done:
    srv.handle_request()
print("Logged in as dev@example.com", flush=True)
"#;

#[tokio::test]
async fn loopback_callback_follows_local_success_redirect_and_signs_in() {
    use nacho_contracts::acp_remote::{
        AcpAuthChallengeKind, AcpAuthState, AcpHarnessAuthSpec, AcpProxyAuthStartReq,
    };

    let harness = AcpHarnessProfile {
        id: "mock-loopback".to_owned(),
        plugin_id: None,
        label: "Mock Loopback".to_owned(),
        icon: None,
        description: String::new(),
        command: "python3".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 95,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::AwaitApproval,
            login_args: vec![
                "-u".to_owned(),
                "-c".to_owned(),
                MOCK_LOOPBACK_SERVER_SCRIPT.to_owned(),
            ],
            ..AcpHarnessAuthSpec::default()
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    };
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let started = crate::auth::start_auth(
        &state,
        AcpProxyAuthStartReq {
            harness,
            timeout_secs: Some(30),
        },
    )
    .await
    .unwrap();
    let url = started.verification_url.unwrap();
    let port_part = url
        .split("127.0.0.1%3A")
        .nth(1)
        .unwrap()
        .split("%2F")
        .next()
        .unwrap();
    let scheme = "http";
    let cb = format!("{scheme}://127.0.0.1:{port_part}/auth/callback?code=ok");
    let finished = crate::auth::respond_auth(&state, &started.attempt_id, &cb)
        .await
        .unwrap();
    assert_eq!(finished.state, AcpAuthState::SignedIn);
    assert_eq!(finished.identity.as_deref(), Some("dev@example.com"));
}

#[test]
fn rpc_match_key_separates_sandbox_permission_modes() {
    use nacho_contracts::acp_remote::AcpPermissionBinding;
    use nacho_contracts::llm::PermissionMode;

    let launch = AcpHarnessLaunchSpec {
        permission_modes: BTreeMap::from([
            (
                PermissionMode::Supervised,
                AcpPermissionBinding {
                    params: BTreeMap::from([
                        ("approvalPolicy".to_owned(), "untrusted".to_owned()),
                        ("sandbox".to_owned(), "read-only".to_owned()),
                    ]),
                    ..AcpPermissionBinding::default()
                },
            ),
            (
                PermissionMode::FullAccess,
                AcpPermissionBinding {
                    params: BTreeMap::from([
                        ("approvalPolicy".to_owned(), "never".to_owned()),
                        ("sandbox".to_owned(), "danger-full-access".to_owned()),
                    ]),
                    ..AcpPermissionBinding::default()
                },
            ),
        ]),
        ..AcpHarnessLaunchSpec::default()
    };
    let mut full = sample_req("codex", AcpProtocol::JsonRpcThreadStream, launch);
    full.permission_mode = PermissionMode::FullAccess;
    let mut supervised = full.clone();
    supervised.permission_mode = PermissionMode::Supervised;
    assert_ne!(
        crate::thread_rpc::rpc_match_key(&full, full.mcp.as_ref()),
        crate::thread_rpc::rpc_match_key(&supervised, supervised.mcp.as_ref())
    );
}

#[tokio::test]
async fn thread_rpc_cancel_during_resume_returns_error_without_panic() {
    let script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {}}), flush=True)
    elif msg.get("method") == "thread/resume":
        sys.stdin.read()
"#;
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()],
        ..AcpHarnessLaunchSpec::default()
    };
    let mut req = sample_req("python3", AcpProtocol::JsonRpcThreadStream, launch);
    req.fresh = false;
    req.external_session_id = Some("thread-old".to_owned());
    req.mcp = None;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        crate::thread_rpc::run_thread_rpc(&state, &req, &tx, cancel_rx).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let _ = cancel_tx.send(());
    let res = handle.await.unwrap();
    assert_eq!(res.unwrap_err(), "turn cancelled");
}

#[test]
fn extended_path_expands_tilde_and_parses_no_authenticated_status() {
    let path = crate::auth::extended_path_with(&["~/.custom-tool/bin".to_owned()]);
    if let Ok(home) = std::env::var("HOME") {
        assert!(path.contains(&format!("{home}/.custom-tool/bin")));
    }
    let catalog = crate::models::parse_acp_session_catalog(&serde_json::json!({
        "sessionId": "s2",
        "configOptions": [
            {
                "id": "model",
                "category": "model",
                "currentValue": "provider/fast",
                "options": [{ "value": "provider/fast", "name": "Provider / Fast" }]
            },
            {
                "id": "effort",
                "category": "thought_level",
                "currentValue": "default",
                "options": [
                    { "value": "none", "name": "None" },
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" },
                    { "value": "max", "name": "Max" }
                ]
            }
        ]
    }));
    assert_eq!(catalog.thought_config_id.as_deref(), Some("effort"));
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(
        catalog.models[0].reasoning_levels,
        vec![
            nacho_contracts::llm::ReasoningEffort::Off,
            nacho_contracts::llm::ReasoningEffort::Low,
            nacho_contracts::llm::ReasoningEffort::High,
            nacho_contracts::llm::ReasoningEffort::Extra,
        ]
    );
}

#[test]
fn acp_match_key_separates_permission_modes_and_mcp() {
    use nacho_contracts::llm::PermissionMode;

    let mut base = sample_req("opencode", AcpProtocol::AcpStdio, AcpHarnessLaunchSpec::default());
    base.permission_mode = PermissionMode::FullAccess;
    let args = vec!["acp".to_owned()];

    let mut supervised = base.clone();
    supervised.permission_mode = PermissionMode::Supervised;
    assert_ne!(
        crate::acp_stdio::acp_match_key(&base, &args),
        crate::acp_stdio::acp_match_key(&supervised, &args)
    );

    let mut no_mcp = base.clone();
    no_mcp.mcp = None;
    assert_ne!(
        crate::acp_stdio::acp_match_key(&base, &args),
        crate::acp_stdio::acp_match_key(&no_mcp, &args)
    );
}

#[tokio::test]
async fn acp_stdio_cancel_during_load_returns_error_without_panic() {
    let script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {}}), flush=True)
    elif msg.get("method") == "session/load":
        sys.stdin.read()
"#;
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()],
        ..AcpHarnessLaunchSpec::default()
    };
    let mut req = sample_req("python3", AcpProtocol::AcpStdio, launch);
    req.fresh = false;
    req.external_session_id = Some("acp-old".to_owned());
    req.mcp = None;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        crate::acp_stdio::run_acp_stdio(&state, &req, &tx, cancel_rx).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let _ = cancel_tx.send(());
    let res = handle.await.unwrap();
    assert_eq!(res.unwrap_err(), "turn cancelled");
}

#[test]
fn integrations_parse_sorts_validates_and_merges_defaults() {
    use crate::integrations_parse::{
        classify_oauth_challenge, extract_api_error, extract_oauth_code, is_safe_segment,
        merge_form_answers, parse_integrations_json,
    };
    use nacho_contracts::acp_remote::AcpAuthChallengeKind;

    assert!(is_safe_segment("prov-1_2.3"));
    assert!(!is_safe_segment(""));
    assert!(!is_safe_segment("."));
    assert!(!is_safe_segment(".."));
    assert!(!is_safe_segment("a/b"));

    let raw = r#"{"data":[
        {"id":"key-only","name":"Key Only","methods":[{"type":"key"}]},
        {"id":"oauth-prov","name":"OAuth Prov","methods":[{"type":"oauth","id":"dev","form":[{"key":"region","choices":[{"value":"us","label":"US"}]}]}]},
        {"id":"demo-go","name":"Demo Go","methods":[{"type":"key"}]},
        {"id":"connected-prov","name":"Connected","methods":[{"type":"key"}],"connections":[{"id":"cred_1","label":"Work","method":"key"}]}
    ]}"#;
    let parsed = parse_integrations_json(raw, "demo").unwrap();
    let ids: Vec<&str> = parsed.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, vec!["connected-prov", "demo-go", "oauth-prov", "key-only"]);

    let merged = merge_form_answers(Some(&parsed[2].methods[0]), &BTreeMap::new());
    assert_eq!(merged.get("region").and_then(|v| v.as_str()), Some("us"));

    assert_eq!(
        extract_oauth_code(None, Some("https://auth.example.test/device?user_code=ABCD-1234"))
            .as_deref(),
        Some("ABCD-1234")
    );
    assert_eq!(
        classify_oauth_challenge(Some("code"), None),
        AcpAuthChallengeKind::PasteCodeBack
    );
    assert_eq!(
        classify_oauth_challenge(None, Some("ABCD-1234")),
        AcpAuthChallengeKind::EnterCodeOnSite
    );
    assert_eq!(
        extract_api_error(r#"{"data":{"message":"Bad key"}}"#, 401),
        "Bad key"
    );
}

fn mock_integration_harness(id: &str, script: &str) -> AcpHarnessProfile {
    use nacho_contracts::acp_remote::{
        AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpIntegrationApiSpec,
    };

    AcpHarnessProfile {
        id: id.to_owned(),
        plugin_id: None,
        label: "Mock Daemon".to_owned(),
        icon: None,
        description: String::new(),
        command: "python3".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 95,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::AwaitApproval,
            integration_api: Some(AcpIntegrationApiSpec {
                serve_args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned(), "{port}".to_owned()],
                password_env: Some("MOCK_DAEMON_PASSWORD".to_owned()),
                basic_user: Some("mock".to_owned()),
                list_path: "/api/integration".to_owned(),
                connect_key_path: "/api/integration/{integration_id}/connect/key".to_owned(),
                connect_oauth_path: "/api/integration/{integration_id}/connect/oauth".to_owned(),
                poll_oauth_path: "/api/integration/{integration_id}/connect/oauth/{attempt_id}".to_owned(),
                complete_oauth_path: "/api/integration/{integration_id}/connect/oauth/{attempt_id}/complete".to_owned(),
                delete_credential_path: "/api/credential/{credential_id}".to_owned(),
            }),
            ..AcpHarnessAuthSpec::default()
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn integration_daemon_early_exit_surfaces_stderr() {
    let script = "import sys; sys.stderr.write('boom: missing runtime lib\\n'); sys.exit(2)";
    let harness = mock_integration_harness("mock-crash", script);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let err = crate::integrations::list_integrations(&state, &harness)
        .await
        .unwrap_err();
    assert!(err.contains("exited early"), "unexpected err: {err}");
    assert!(
        err.contains("boom: missing runtime lib"),
        "missing stderr detail: {err}"
    );
}

#[tokio::test]
async fn integration_daemon_recovers_from_hung_first_probe_and_dead_handle() {
    let script = r#"
import base64, json, os, socket, sys
port = int(sys.argv[1])
pw = os.environ.get("MOCK_DAEMON_PASSWORD", "")
expected = "Basic " + base64.b64encode(f"mock:{pw}".encode()).decode()
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", port))
srv.listen(8)
count = 0
held = []
while True:
    conn, _ = srv.accept()
    count += 1
    data = conn.recv(4096).decode("utf-8", "ignore")
    if count == 1:
        held.append(conn)
        continue
    if expected not in data:
        body = json.dumps({"error": "unauthorized"}).encode()
        resp = b"HTTP/1.0 401 Unauthorized\r\nContent-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body
    else:
        body = json.dumps({"data": [{"id": "demo", "name": "Demo", "methods": [{"type": "key"}], "connections": []}]}).encode()
        resp = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body
    conn.sendall(resp)
    conn.close()
"#;
    let harness = mock_integration_harness("mock-hang-first", script);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let res = crate::integrations::list_integrations(&state, &harness)
        .await
        .unwrap();
    assert!(res.installed);
    assert_eq!(res.integrations.len(), 1);
    assert_eq!(res.integrations[0].id, "demo");
    {
        let mut daemons = state.integration_daemons.lock().await;
        if let Some(d) = daemons.get_mut("mock-hang-first") {
            let _ = d.child.kill().await;
        }
    }
    let repaired = crate::integrations::list_integrations(&state, &harness)
        .await
        .unwrap();
    assert_eq!(repaired.integrations.len(), 1);
}

#[test]
fn extract_semver_handles_common_cli_outputs() {
    assert_eq!(
        crate::version::extract_semver("opencode v2.5.1\n").as_deref(),
        Some("2.5.1")
    );
    assert_eq!(
        crate::version::extract_semver("codex-cli 0.118.0\n"),
        Some("0.118.0".to_owned())
    );
    assert_eq!(
        crate::version::extract_semver("2.1.104 (Claude Code)"),
        Some("2.1.104".to_owned())
    );
    assert_eq!(
        crate::version::extract_semver("v1.4.2-beta.1+abc123"),
        Some("1.4.2-beta.1".to_owned())
    );
    assert_eq!(
        crate::version::extract_semver("\x1b[32mvibe-acp/1.3.0\x1b[0m"),
        None
    );
    let clean = crate::auth_parse::strip_ansi("\x1b[32mvibe-acp/1.3.0\x1b[0m");
    assert_eq!(
        crate::version::extract_semver(&clean),
        Some("1.3.0".to_owned())
    );
    assert_eq!(crate::version::extract_semver("no version here"), None);
}

fn make_temp_update_harness(tmp: &std::path::Path) -> AcpHarnessProfile {
    use nacho_contracts::acp_remote::AcpHarnessUpdateSpec;
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(tmp).unwrap();
    let ver_file = tmp.join("ver.txt");
    std::fs::write(&ver_file, "1.0.0\n").unwrap();
    let bin = tmp.join("mock-cli");
    let script = format!("#!/bin/sh\necho \"mock-cli $(cat '{}')\"\n", ver_file.display());
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    AcpHarnessProfile {
        id: "mock-upd".to_owned(),
        plugin_id: None,
        label: "Mock CLI".to_owned(),
        icon: None,
        description: String::new(),
        command: bin.to_string_lossy().into_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 10,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: None,
        update: Some(AcpHarnessUpdateSpec {
            min_major_version: None,
            version_args: vec!["--version".to_owned()],
            latest_source: None,
            update_command: Some(format!(
                "echo '2.0.0' > '{}' && echo 'upgraded ok'",
                ver_file.display()
            )),
        }),
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn proxy_version_check_and_update_with_temp_shim_cli() {
    use nacho_contracts::acp_remote::{AcpProxyUpdateReq, AcpProxyVersionsCheckReq};

    let tmp = std::env::temp_dir().join(format!(
        "nacho-proxy-ver-test-{}",
        crate::state::random_hex_secret().unwrap()
    ));
    let harness = make_temp_update_harness(&tmp);

    let state = ProxyState::try_new(None, 300, false).unwrap();
    let checked = crate::version::check_versions(
        &state,
        &AcpProxyVersionsCheckReq {
            harnesses: vec![harness.clone()],
        },
    )
    .await;
    assert_eq!(checked.versions.len(), 1);
    assert!(checked.versions[0].installed);
    assert_eq!(checked.versions[0].version.as_deref(), Some("1.0.0"));

    let updated = crate::version::update_harness(
        &state,
        &AcpProxyUpdateReq {
            harness: harness.clone(),
        },
    )
    .await
    .unwrap();
    assert!(updated.installed);
    assert_eq!(updated.installed_version.as_deref(), Some("2.0.0"));
    assert!(updated.output.as_deref().is_some_and(|o| o.contains("upgraded ok")));

    let (tx, _rx) = tokio::sync::oneshot::channel();
    let busy_req = sample_req(&harness.command, AcpProtocol::CliJsonStream, harness.launch.clone());
    let _reader = state.register_turn(&busy_req, tx).await;
    let err = crate::version::update_harness(&state, &AcpProxyUpdateReq { harness })
        .await
        .unwrap_err();
    assert!(matches!(err, crate::version::UpdateError::Busy));
    state.clear_turn(&busy_req).await;

    let _ = std::fs::remove_dir_all(&tmp);
}

fn mock_acp_turn_req(
    session_id: &str,
    label: &str,
    command: &str,
    args: Vec<String>,
) -> AcpProxyTurnReq {
    AcpProxyTurnReq {
        session_id: session_id.to_owned(),
        turn_id: 1,
        prompt: "hi".to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        system_prompt: None,
        fresh: true,
        ephemeral: false,
        external_session_id: None,
        harness: AcpHarnessProfile {
            id: label.to_ascii_lowercase().replace(' ', "-"),
            plugin_id: None,
            label: label.to_owned(),
            icon: None,
            description: String::new(),
            command: command.to_owned(),
            args,
            protocol: AcpProtocol::AcpStdio,
            priority: 100,
            disable_default_tools: false,
            enabled: true,
            launch: AcpHarnessLaunchSpec::default(),
            auth: None,
            update: None,
            models: Vec::new(),
            fast_models: Vec::new(),
            model_labels: BTreeMap::new(),
            model_flag: None,
            model_reasoning_levels: BTreeMap::new(),
        },
        mcp: None,
        idle_timeout_secs: 300,
        model: None,
        reasoning_effort: None,
        reasoning_effort_value: None,
        model_config_id: None,
        thought_config_id: None,
        permission_mode: nacho_contracts::llm::PermissionMode::FullAccess,
        mode_config_id: None,
        available_modes: Vec::new(),
    }
}

#[tokio::test]
async fn acp_stdio_auto_retries_after_hung_initialize_and_reports_stderr() {
    use tokio::sync::{mpsc, oneshot};

    let marker = std::env::temp_dir().join(format!(
        "nacho-acp-retry-{}.flag",
        crate::state::random_hex_secret().unwrap()
    ));
    let script = format!(
        r#"
import json, os, sys, time
flag = {:?}
if not os.path.exists(flag):
    open(flag, "w").write("1")
    sys.stderr.write("first boot stalled\n")
    sys.stderr.flush()
    time.sleep(30)
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": i, "result": {{}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc": "2.0", "id": i, "result": {{"sessionId": "ext-recovered"}}}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({{"jsonrpc": "2.0", "method": "session/update", "params": {{"update": {{"sessionUpdate": "agent_message_chunk", "content": {{"text": "recovered"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc": "2.0", "id": i, "result": {{"stopReason": "end_turn"}}}}), flush=True)
"#,
        marker.to_string_lossy()
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = mock_acp_turn_req(
        "sess-retry-1",
        "Mock ACP",
        "python3",
        vec!["-u".to_owned(), "-c".to_owned(), script],
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = oneshot::channel();
    let timeouts = crate::acp_stdio::AcpTimeouts {
        handshake: std::time::Duration::from_secs(1),
        prompt_idle: std::time::Duration::from_secs(5),
    };
    let answer =
        crate::acp_stdio::run_acp_stdio_with_timeouts(&state, &req, &tx, cancel_rx, timeouts)
            .await
            .unwrap();
    let _ = std::fs::remove_file(&marker);
    assert_eq!(answer, "recovered");
    let mut saw_restart = false;
    while let Ok(val) = rx.try_recv() {
        if val.get("detail").and_then(serde_json::Value::as_str) == Some("Restarting Mock ACP...") {
            saw_restart = true;
        }
    }
    assert!(saw_restart);
}

#[tokio::test]
async fn acp_stdio_surfaces_stderr_when_both_attempts_fail() {
    use tokio::sync::{mpsc, oneshot};

    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = mock_acp_turn_req(
        "sess-fail-1",
        "Mock Fail",
        "sh",
        vec![
            "-c".to_owned(),
            "echo 'auth token expired' >&2; exit 1".to_owned(),
        ],
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = oneshot::channel();
    let timeouts = crate::acp_stdio::AcpTimeouts {
        handshake: std::time::Duration::from_secs(2),
        prompt_idle: std::time::Duration::from_secs(5),
    };
    let err = crate::acp_stdio::run_acp_stdio_with_timeouts(&state, &req, &tx, cancel_rx, timeouts)
        .await
        .unwrap_err();
    assert!(
        err.contains("auth token expired"),
        "expected stderr detail in error, got: {err}"
    );
}

#[tokio::test]
async fn jsonrpc_model_list_paginates_all_cursors_and_deduplicates() {
    use nacho_contracts::acp_remote::AcpModelDiscovery;

    let script = concat!(
        "import json, sys\n",
        "for line in sys.stdin:\n",
        "    msg = json.loads(line)\n",
        "    m = msg.get('method')\n",
        "    if m == 'initialize':\n",
        "        print(json.dumps({'jsonrpc':'2.0','id':msg['id'],'result':{}}), flush=True)\n",
        "    elif m == 'model/list':\n",
        "        cur = (msg.get('params') or {}).get('cursor')\n",
        "        res = {'data':[{'model':'gpt-6.3-astra','displayName':'GPT-6.3-Astra','hidden':False,'supportedReasoningEfforts':[{'reasoningEffort':'high'}]},{'model':'gpt-hidden','hidden':True}],'nextCursor':'p2'} if cur is None else {'data':[{'model':'gpt-6.3-astra','displayName':'GPT-6.3-Astra'},{'model':'gpt-6.2-sol','displayName':'GPT-6.2-Sol'}],'nextCursor':None}\n",
        "        print(json.dumps({'jsonrpc':'2.0','id':msg['id'],'result':res}), flush=True)\n",
    );
    let mut harness = mock_integration_harness("mock-codex", "");
    harness.auth = None;
    harness.protocol = AcpProtocol::JsonRpcThreadStream;
    harness.launch = AcpHarnessLaunchSpec {
        model_discovery: AcpModelDiscovery::JsonRpcModelList {
            args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()],
        },
        ..AcpHarnessLaunchSpec::default()
    };
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let catalog = crate::models::discover_models(&state, &harness, false)
        .await
        .unwrap();
    let ids: Vec<&str> = catalog.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["gpt-6.3-astra", "gpt-6.2-sol"]);
    assert_eq!(catalog.models[0].label, "GPT-6.3-Astra");
}

fn cli_status_harness(id: &str, shell_cmd: &str) -> AcpHarnessProfile {
    use nacho_contracts::acp_remote::AcpHarnessAuthSpec;

    AcpHarnessProfile {
        id: id.to_owned(),
        plugin_id: None,
        label: id.to_owned(),
        icon: None,
        description: String::new(),
        command: "sh".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 100,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            status_args: vec!["-c".to_owned(), shell_cmd.to_owned()],
            ..AcpHarnessAuthSpec::default()
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn auth_status_parses_pretty_and_compact_json_without_raw_fragment_leakage() {
    use nacho_contracts::acp_remote::{AcpAuthState, AcpProxyAuthStatusReq};

    let state = ProxyState::try_new(None, 300, false).unwrap();
    let cases = [
        (
            "pretty-out-0",
            r#"printf '{\n  "loggedIn": false,\n  "authMethod": "none",\n  "apiProvider": "firstParty"\n}\n'"#,
            AcpAuthState::SignedOut,
            None,
            "Signed out",
        ),
        (
            "pretty-out-1",
            r#"printf '{\n  "loggedIn": false,\n  "authMethod": "none"\n}\n'; exit 1"#,
            AcpAuthState::SignedOut,
            None,
            "Signed out",
        ),
        (
            "compact-out",
            r#"printf '{"loggedIn":false,"authMethod":"none"}\n'"#,
            AcpAuthState::SignedOut,
            None,
            "Signed out",
        ),
        (
            "pretty-in",
            r#"printf '{\n  "loggedIn": true,\n  "authMethod": "oauth",\n  "email": "dev@example.com"\n}\n'"#,
            AcpAuthState::SignedIn,
            Some("dev@example.com"),
            "Signed in as dev@example.com",
        ),
        (
            "compact-in-method",
            r#"printf '{"authenticated":true,"authMethod":"oauth"}\n'"#,
            AcpAuthState::SignedIn,
            None,
            "Signed in (oauth)",
        ),
    ];
    for (id, cmd, expected_state, expected_identity, expected_detail) in cases {
        let res = crate::auth::check_status(
            &state,
            &AcpProxyAuthStatusReq {
                harness: cli_status_harness(id, cmd),
            },
        )
        .await;
        assert_eq!(res.state, expected_state, "case {id}");
        assert_eq!(res.identity.as_deref(), expected_identity, "case {id}");
        assert_eq!(res.detail.as_deref(), Some(expected_detail), "case {id}");
        assert!(
            !res.detail.as_deref().unwrap_or_default().contains("loggedIn"),
            "raw JSON leaked in case {id}: {:?}",
            res.detail
        );
    }
}

#[tokio::test]
async fn auth_status_handles_malformed_json_and_cli_failures_cleanly() {
    use nacho_contracts::acp_remote::{AcpAuthState, AcpProxyAuthStatusReq};

    let state = ProxyState::try_new(None, 300, false).unwrap();
    let cases = [
        (
            "truncated-json",
            r#"printf '{\n  "loggedIn": false,\n'"#,
            AcpAuthState::Error,
        ),
        (
            "partial-fragment",
            r#"printf '  "loggedIn": false,\n'"#,
            AcpAuthState::Error,
        ),
        (
            "stderr-failure",
            r#"echo 'fatal: broken config' >&2; exit 2"#,
            AcpAuthState::Error,
        ),
        (
            "unknown-json",
            r#"printf '{"ok":true}\n'"#,
            AcpAuthState::Unknown,
        ),
    ];
    for (id, cmd, expected_state) in cases {
        let res = crate::auth::check_status(
            &state,
            &AcpProxyAuthStatusReq {
                harness: cli_status_harness(id, cmd),
            },
        )
        .await;
        assert_eq!(res.state, expected_state, "case {id}");
        assert_eq!(res.identity, None, "case {id}");
        assert_eq!(res.detail.as_deref(), Some("Status unavailable"), "case {id}");
        assert!(
            !res.detail.as_deref().unwrap_or_default().contains("loggedIn"),
            "raw JSON leaked in case {id}: {:?}",
            res.detail
        );
    }
}

#[tokio::test]
async fn authenticated_drain_waits_for_turn_and_excludes_new_work() {
    let state = ProxyState::try_new(Some("test".to_owned()), 60, false).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer test"));
    let req = sample_req("test", AcpProtocol::CliJsonStream, AcpHarnessLaunchSpec::default());
    let (tx, _rx) = tokio::sync::oneshot::channel();
    let reader = state.register_turn(&req, tx).await;
    let drain = || crate::drain::begin(axum::extract::State(state.clone()), headers.clone());
    assert_eq!(drain().await.status(), 409);
    assert!(state.admission.try_read().is_ok());
    state.clear_turn(&req).await;
    drop(reader);
    let in_flight = state.admission.read().await;
    assert_eq!(drain().await.status(), 409);
    drop(in_flight);
    assert_eq!(drain().await.status(), 204);
    assert!(state.admission.try_read().is_err());
}

#[tokio::test]
async fn acp_prompt_disconnect_before_first_frame_never_repeats_side_effect() {
    let marker = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    let script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg["method"] == "session/prompt":
        with open(sys.argv[1], "a") as f:
            f.write("executed\n")
        break
    print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":"test"}}), flush=True)
"#;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = mock_acp_turn_req(
        "disconnect",
        "Test",
        "python3",
        vec!["-c".into(), script.into(), marker.display().to_string()],
    );
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_cancel, cancel_rx) = tokio::sync::oneshot::channel();
    assert!(
        acp_stdio::run_acp_stdio(&state, &req, &tx, cancel_rx)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "executed\n");
    std::fs::remove_file(marker).unwrap();
}

#[tokio::test]
async fn auth_list_distinguishes_empty_and_stored_integrations() {
    use nacho_contracts::acp_remote::{AcpAuthState, AcpProxyAuthStatusReq};

    let state = ProxyState::try_new(None, 300, false).unwrap();
    for (output, expected) in [
        ("No authenticated integrations", AcpAuthState::SignedOut),
        ("Provider  API key                     stored", AcpAuthState::SignedIn),
    ] {
        let harness = cli_status_harness("list", &format!("echo '{output}'"));
        let status = crate::auth::check_status(&state, &AcpProxyAuthStatusReq { harness }).await;
        assert_eq!(status.state, expected);
    }
}

#[tokio::test]
async fn explicit_integration_install_runs_even_when_cli_exists() {
    use nacho_contracts::acp_remote::AcpProxyInstallReq;

    let mut harness = mock_integration_harness("existing", "");
    harness.auth.as_mut().unwrap().install_command =
        Some("echo 'migration failed' >&2; exit 1".to_owned());
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let error = crate::integrations::install_harness(&state, &AcpProxyInstallReq { harness })
        .await
        .unwrap_err();
    assert!(
        matches!(error, crate::version::UpdateError::Failed(msg) if msg.contains("migration failed"))
    );
}

#[tokio::test]
async fn integration_oauth_uses_form_answer_and_pasted_callback() {
    use nacho_contracts::acp_remote::{
        AcpAuthChallengeKind, AcpAuthState, AcpProxyIntegrationOAuthReq,
    };

    let script = include_str!("../tests/integration_daemon.py");
    let harness = mock_integration_harness("mock-oauth", script);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = AcpProxyIntegrationOAuthReq {
        harness,
        integration_id: "test".to_owned(),
        method_id: "browser".to_owned(),
        answers: BTreeMap::new(),
        timeout_secs: None,
    };
    let attempt = crate::integrations::start_oauth(&state, &req).await.unwrap();
    assert_eq!(attempt.challenge_kind, AcpAuthChallengeKind::AwaitApproval);
    let pending = crate::auth::poll_auth(&state, &attempt.attempt_id)
        .await
        .unwrap();
    assert_eq!(pending.state, AcpAuthState::Pending);
    let callback = "http://127.0.0.1:1234/callback?code=test";
    let done = crate::auth::respond_auth(&state, &attempt.attempt_id, callback)
        .await
        .unwrap();
    assert_eq!(done.state, AcpAuthState::SignedIn);
}

mod batch;
mod complete;
#[cfg(unix)]
mod minimum;
mod probe_cache;
mod probe_pool;
pub(crate) mod safety;
mod standby_pool;
#[cfg(unix)]
mod steering;

#[tokio::test(start_paused = true)]
async fn operation_idle_timeout_resets_while_activity_continues() {
    let (tx, mut rx) = tokio::sync::watch::channel(0_u64);
    let run = async move {
        for seq in 1..=4 {
            tokio::time::sleep(std::time::Duration::from_secs(1_800)).await;
            let _ = tx.send(seq);
        }
        Ok("done".to_owned())
    };
    let outcome = crate::run_operation_with_idle_timeout(
        run,
        &mut rx,
        std::time::Duration::from_secs(3_600),
    )
    .await;
    assert_eq!(outcome.unwrap(), "done");
}

#[tokio::test(start_paused = true)]
async fn operation_idle_timeout_stops_when_activity_stalls() {
    let (_tx, mut rx) = tokio::sync::watch::channel(0_u64);
    let run = async {
        tokio::time::sleep(std::time::Duration::from_secs(7_200)).await;
        Ok("done".to_owned())
    };
    let outcome = crate::run_operation_with_idle_timeout(
        run,
        &mut rx,
        std::time::Duration::from_secs(3_600),
    )
    .await;
    let error = outcome.unwrap_err();
    assert!(error.contains("idle timeout"));
}

#[tokio::test]
async fn stale_cleanup_and_cancel_leave_the_replacement_cancellable() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut req = sample_req("demo", AcpProtocol::CliJsonStream, Default::default());
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let _reader = state.register_turn(&req, tx).await;
    let current = req.turn_id;
    req.turn_id -= 1;
    state.clear_turn(&req).await;
    assert!(
        !state
            .cancel_session(&req.session_id, Some(req.turn_id))
            .await
    );
    assert_eq!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    );
    assert!(state.cancel_session(&req.session_id, Some(current)).await);
    assert!(rx.await.is_ok());
}
