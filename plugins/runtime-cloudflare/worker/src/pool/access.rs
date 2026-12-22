use nacho_contracts::services;
use serde_json::{Value, json};

use super::updates::{HARNESS_UPDATES, PROXY_UPDATES};
pub(super) use super::updates::ACP_UI;

pub(super) const HOST: &str = "service.acp_host.boat";
pub(super) const SANDBOX_UI: &str = "service.ui.sandboxes";

fn sandbox_session_method(method: &str) -> bool {
    matches!(
        method,
        "exec" | "sleep" | "changes" | "read_bytes" | "status" | "probe_usage" | "release_workspace"
    )
}

pub(crate) fn protected_namespace(namespace: &str) -> bool {
    let lower = namespace.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "github"
            | "tool_outputs_v1"
            | "tool_output_due"
            | "session_output_changes"
            | "session_output_copies"
            | "session_output_origins"
            | "decisions"
            | "decision_projections"
            | "git_binding"
            | "git_invocation"
            | "git_permit"
            | "github_authority"
            | "github_cloud_account"
    ) || lower == "workspace"
        || lower.starts_with("workspace_")
        || lower == "loop"
        || lower.starts_with("loop_")
}

pub(crate) fn blocked(service: &str, method: &str, input: &Value, pool: bool) -> bool {
    match service {
        services::GITHUB_AUTHORITY | services::WORKSPACE_GIT => true,
        services::GITHUB => matches!(
            method,
            "configure"
                | "sign_in"
                | "sign_out"
                | "get_credential"
                | "resolve_decision"
                | "cloud_push_intent"
                | "cloud_git_finish"
                | "cloud_git_account"
        ),
        services::STORAGE => {
            method == "providers_overlay_refresh"
                || matches!(
                    input["namespace"].as_str(),
                    Some(
                        "boat_lifecycle"
                            | "acp_host_boat"
                            | "sandbox_boat"
                            | "acp_remote"
                            | "sandbox_registry"
                            | "runtime_pool_v1"
                            | "sandbox_usage"
                            | "runtimes"
                            | "providers"
                            | "providers_reg"
                    )
                )
                || input["namespace"]
                    .as_str()
                    .is_some_and(protected_namespace)
        }
        services::PROVIDERS => true,
        HOST | ACP_UI | SANDBOX_UI | services::RUNTIMES | PROXY_UPDATES | HARNESS_UPDATES => true,
        "service.sandbox.boat" => !sandbox_session_method(method),
        services::ACP_REMOTE => {
            method != "list" && (pool || !matches!(method, "cancel_session" | "delete_session"))
        }
        services::SANDBOXES => {
            method != "list" && (!pool || !matches!(method, "select" | "record_usage"))
        }
        _ => false,
    }
}

pub(super) fn allowed(service: &str, method: &str) -> bool {
    match service {
        services::ACP_REMOTE => matches!(
            method,
            "list"
                | "complete"
                | "check_health"
                | "sleep_host"
                | "cancel_session"
                | "auth_status"
                | "start_auth"
                | "poll_auth"
                | "submit_auth"
                | "cancel_auth"
                | "set_auth_key"
                | "logout_auth"
                | "install_harness"
                | "list_integrations"
                | "connect_integration_key"
                | "start_integration_oauth"
                | "disconnect_integration"
                | "refresh_models"
                | "list_models"
                | "list_models_batch"
                | "check_versions"
                | "update_harness"
                | "update_all_harnesses"
                | "dismiss_update"
                | "sync_stale_status"
                | "read_usage_limits"
                | "set_host_enabled"
                | "set_config"
                | "set_mcp_base_url"
        ),
        services::SANDBOXES => matches!(
            method,
            "list" | "set_strategy" | "set_budget" | "reset_usage" | "probe_usage"
        ),
        PROXY_UPDATES => matches!(method, "list" | "check" | "apply" | "set_policy"),
        HARNESS_UPDATES => matches!(method, "list" | "check" | "apply" | "dismiss" | "set_policy"),
        ACP_UI | SANDBOX_UI => matches!(method, "render_ui" | "ui_action"),
        "service.sandbox.boat" => {
            sandbox_session_method(method)
                || matches!(method, "inventory" | "lifecycle_gc" | "set_machine_type")
        }
        HOST => matches!(
            method,
            "peek_endpoint"
                | "ui_action"
                | "sleep_now"
                | "sleep"
                | "reset_vm"
                | "set_field"
                | "refresh"
                | "inventory"
                | "save_saved_snapshot"
                | "restore_saved_snapshot"
        ),
        _ => false,
    }
}

pub(super) fn include_acp_projection(service: &str, method: &str, requested: bool) -> bool {
    if !requested {
        return false;
    }
    match service {
        services::ACP_REMOTE => !matches!(
            method,
            "list"
                | "complete"
                | "list_models"
                | "list_models_batch"
                | "read_usage_limits"
                | "auth_status"
                | "list_integrations"
        ),
        ACP_UI => true,
        HARNESS_UPDATES => !matches!(method, "list" | "set_policy"),
        _ => false,
    }
}

pub(super) fn public_result(service: &str, method: &str, mut value: Value) -> Value {
    match (service, method) {
        (HOST, "peek_endpoint") => {
            if value["endpoint_url"]
                .as_str()
                .is_some_and(|url| !url.trim().is_empty())
            {
                return json!({"ready": true});
            }
            return Value::Null;
        }
        (services::ACP_REMOTE, "check_health") => value["endpoint_url"] = Value::Null,
        _ => {}
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_sandbox_calls_exclude_local_credentials_and_cli_actions() {
        let service = "service.sandbox.boat";
        for method in [
            "inventory",
            "lifecycle_gc",
            "probe_usage",
            "set_machine_type",
            "status",
            "sleep",
            "changes",
            "read_bytes",
            "release_workspace",
            "exec",
        ] {
            assert!(allowed(service, method));
        }
        for method in [
            "ui_action",
            "set_api_key",
            "detect_cli_token",
            "run_cli_auth",
            "disconnect",
        ] {
            assert!(!allowed(service, method));
        }
    }

    #[test]
    fn management_exposes_only_warmth_and_keeps_grants_internal() {
        assert!(allowed(HOST, "peek_endpoint"));
        assert!(blocked(HOST, "peek_endpoint", &Value::Null, true));
        assert!(!allowed(HOST, "ensure_endpoint"));
        assert!(!allowed(services::ACP_REMOTE, "prepare_endpoint"));
        assert!(!allowed(services::ACP_REMOTE, "peek_endpoint"));
        let endpoint = json!({
            "host_id": "boat", "endpoint_url": "private",
            "headers": {"authorization": "Bearer fixture"},
            "extra": {"secret": "fixture"}
        });
        assert_eq!(
            public_result(HOST, "peek_endpoint", endpoint),
            json!({"ready": true})
        );
        assert_eq!(
            public_result(HOST, "peek_endpoint", Value::Null),
            Value::Null
        );
        assert_eq!(
            public_result(
                services::ACP_REMOTE,
                "check_health",
                json!({"endpoint_url":"private","ok":true})
            ),
            json!({"endpoint_url":null,"ok":true})
        );
    }

    #[test]
    fn allows_list_models_batch_and_skips_projection_on_readonly_calls() {
        assert!(allowed(services::ACP_REMOTE, "list_models_batch"));
        assert!(blocked(
            services::ACP_REMOTE,
            "list_models_batch",
            &Value::Null,
            true
        ));
        for method in [
            "list",
            "complete",
            "list_models",
            "list_models_batch",
            "read_usage_limits",
            "auth_status",
            "list_integrations",
        ] {
            assert!(
                !include_acp_projection(services::ACP_REMOTE, method, true),
                "{method} must skip ACP projection overhead"
            );
        }
        assert!(allowed(services::ACP_REMOTE, "complete"));
        assert!(blocked(
            services::ACP_REMOTE,
            "complete",
            &Value::Null,
            true
        ));
        for (service, method) in [
            (services::ACP_REMOTE, "check_health"),
            (services::ACP_REMOTE, "check_versions"),
            (services::ACP_REMOTE, "start_auth"),
            (services::ACP_REMOTE, "set_config"),
            (ACP_UI, "ui_action"),
            (HARNESS_UPDATES, "apply"),
        ] {
            assert!(include_acp_projection(service, method, true));
            assert!(!include_acp_projection(service, method, false));
        }
        assert!(!include_acp_projection(HOST, "refresh", true));
        for method in ["list", "set_policy"] {
            assert!(!include_acp_projection(HARNESS_UPDATES, method, true));
            assert!(allowed(HARNESS_UPDATES, method));
            assert!(allowed(PROXY_UPDATES, method));
        }
    }

    #[test]
    fn public_routes_block_provider_credentials_and_internal_overlay_methods() {
        assert!(blocked(services::PROVIDERS, "get_state", &Value::Null, false));
        assert!(blocked(services::PROVIDERS, "resolve_model", &Value::Null, false));
        assert!(blocked(
            services::STORAGE,
            "kv_get",
            &json!({"namespace":"providers","key":"cfg:openai"}),
            false
        ));
        assert!(blocked(
            services::STORAGE,
            "providers_overlay_refresh",
            &Value::Null,
            false
        ));
        assert!(blocked(
            services::STORAGE,
            "kv_get",
            &json!({"namespace":"providers_reg","key":"openai"}),
            false
        ));
    }

    #[test]
    fn public_routes_block_internal_git_and_decision_state() {
        assert!(blocked(
            services::STORAGE,
            "kv_list",
            &json!({"namespace":"tool_outputs_v1"}),
            false
        ));
        for (service, method, input) in [
            (services::GITHUB_AUTHORITY, "account_status", Value::Null),
            (services::WORKSPACE_GIT, "begin_git", Value::Null),
            (services::GITHUB, "configure", Value::Null),
            (services::GITHUB, "sign_in", Value::Null),
            (services::GITHUB, "get_credential", Value::Null),
            (services::GITHUB, "resolve_decision", Value::Null),
            (
                services::STORAGE,
                "kv_get",
                json!({"namespace":"github","key":"config"}),
            ),
            (
                services::STORAGE,
                "kv_put",
                json!({"namespace":"decisions","key":"x","value":{}}),
            ),
            (
                services::STORAGE,
                "kv_get",
                json!({"namespace":"decision_projections","key":"x"}),
            ),
            (
                services::STORAGE,
                "kv_get",
                json!({"namespace":"workspace_pending","key":"x"}),
            ),
            (
                services::STORAGE,
                "kv_get",
                json!({"namespace":"loop_status","key":"x"}),
            ),
        ] {
            assert!(blocked(service, method, &input, false), "{service}.{method}");
        }
        assert!(!blocked(
            services::STORAGE,
            "kv_get",
            &json!({"namespace":"vfs:session","key":"a"}),
            false
        ));
    }
}
