use super::*;
use crate::manifest::UI_SERVICE;
use nacho_contracts::acp_remote::AcpAgentOnlySpec;
use nacho_contracts::llm::PermissionMode;
use serde_json::json;

fn agent() -> AcpHarnessProfile {
    let mut harness = sample_harness();
    harness.launch.agent_only = Some(AcpAgentOnlySpec {
        default_permission_mode: PermissionMode::Supervised,
        resend_current_model: true,
    });
    harness
}

#[test]
fn agent_only_cannot_be_selected_for_background_inference() {
    let preset = api::preset_for_harness(&agent(), None, true, true);
    assert!(!preset.fast_text_ready);
    assert!(preset.fast_models.is_empty());
    let host = setup_configured_host(agent());
    for provider in ["acp:demo-cli", "acp_demo-cli"] {
        let req = json!({
            "config":{"provider":provider, "model":"quick"},
            "messages":[{"role":"user","content":"title"}]
        });
        let err =
            block_on(api::dispatch(&host, services::ACP_REMOTE, "complete", req)).unwrap_err();
        assert_eq!(err.code, "acp_agent_only");
    }
    assert!(host.remote_calls.lock().unwrap().is_empty());
    let standard = api::preset_for_harness(&sample_harness(), None, true, true);
    assert!(standard.fast_text_ready);
    assert!(!standard.fast_models.is_empty());
}

#[test]
fn agent_only_turn_preserves_native_tools_even_after_stale_ui_action() -> Result<(), HostError> {
    let host = setup_configured_host(agent());
    let action = json!({
        "action_id":"toggle_mcp_only", "plugin_id":"test", "service":UI_SERVICE,
        "surface_id":"test", "payload":{"harness_id":"demo-cli","disable_default_tools":true}
    });
    let res = block_on(api::dispatch(&host, UI_SERVICE, "ui_action", action))?;
    assert_eq!(res["ok"], false);
    let mut req = sample_turn();
    req.model_config.provider = "acp:demo-cli".into();
    req.model_config.model = "selected".into();
    let result = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&req)?,
    ))?;
    assert_eq!(result["answer"], "Hello world");
    let turn = host.last_proxy_req.lock().unwrap().take().unwrap();
    assert!(!turn.harness.disable_default_tools);
    assert!(!turn.ephemeral);
    assert!(turn.mcp.is_some());
    assert_eq!(turn.model.as_deref(), Some("selected"));
    assert_eq!(turn.permission_mode, PermissionMode::Supervised);
    let prompt = turn.system_prompt.unwrap();
    assert!(!prompt.contains("instead of built-in"));
    assert!(prompt.contains("wait_thread") && prompt.contains("child_session_id"));
    assert!(!prompt.contains("end your turn"));
    Ok(())
}
