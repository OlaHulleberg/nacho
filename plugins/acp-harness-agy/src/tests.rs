use nacho_contracts::acp_remote::{AcpMcpDelivery, AcpModelDiscovery, AcpUsageLimitsProbe};

use super::*;

#[test]
fn delegates_the_agent_and_catalog_to_official_acp() {
    let h = profile();
    assert_eq!(h.command, "agy");
    assert_eq!(h.args, ["acp", "--sandbox", "--process-per-session"]);
    assert_eq!(h.protocol, AcpProtocol::AcpStdio);
    assert!(!h.disable_default_tools);
    assert!(h.fast_models.is_empty() && h.models.is_empty());
    assert_eq!(h.launch.mcp_delivery, AcpMcpDelivery::AcpSessionServers);
    assert_eq!(h.launch.model_discovery, AcpModelDiscovery::AcpSession);
    assert_eq!(h.launch.usage_limits_probe, AcpUsageLimitsProbe::None);
    assert_eq!(h.launch.image_delivery, AcpImageDelivery::AcpPromptBlocks);
    assert_eq!(h.launch.acp_steering, AcpSteering::SupersedingPrompt);
    let policy = h.launch.agent_only.unwrap();
    assert!(policy.resend_current_model);
    assert_eq!(policy.default_permission_mode, PermissionMode::Supervised);
}

#[test]
fn credentials_stay_with_the_cli() {
    let h = profile();
    let auth = h.auth.unwrap();
    assert_eq!(auth.challenge_kind, AcpAuthChallengeKind::PasteCodeBack);
    assert_eq!(auth.login_args, ["acp", "--login"]);
    assert_eq!(auth.status_args, ["login", "--status"]);
    assert_eq!(auth.logout_args, ["logout"]);
    assert!(auth.api_key_env.is_none());
    assert!(auth.integration_api.is_none());
    assert!(auth.acp_auth_method.is_none());
    let spec = h.launch.code_login.unwrap();
    assert_eq!(
        spec.authorization_endpoint,
        "https://accounts.google.com/o/oauth2/auth"
    );
    assert_eq!(
        spec.redirect_uri,
        "https://antigravity.google/oauth-callback"
    );
}
