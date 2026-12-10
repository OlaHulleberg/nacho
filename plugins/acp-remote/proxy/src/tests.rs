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

fn sample_req(
    command: &str,
    protocol: AcpProtocol,
    launch: AcpHarnessLaunchSpec,
) -> AcpProxyTurnReq {
    AcpProxyTurnReq {
        session_id: "sess-1".to_owned(),
        turn_id: 2,
        prompt: "inspect tests".to_owned(),
        images: Vec::new(),
        system_prompt: Some("use MCP tools only".to_owned()),
        fresh: true,
        external_session_id: None,
        harness: AcpHarnessProfile {
            id: command.to_owned(),
            plugin_id: None,
            label: command.to_owned(),
            description: String::new(),
            command: command.to_owned(),
            args: Vec::new(),
            protocol,
            priority: 100,
            disable_default_tools: true,
            enabled: true,
            launch,
        },
        mcp: Some(AcpMcpBinding {
            url: "https://worker.example.com/sessions/sess-1/mcp".to_owned(),
            token: "nmcp_secret".to_owned(),
            server_name: "nacho".to_owned(),
        }),
        idle_timeout_secs: 300,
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
    );
    assert_eq!(reply["id"], 9);
    assert_eq!(reply["result"]["outcome"]["outcome"], "selected");
    assert_eq!(reply["result"]["outcome"]["optionId"], "allow_1");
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
