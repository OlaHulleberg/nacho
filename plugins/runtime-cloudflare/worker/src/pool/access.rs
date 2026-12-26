use nacho_contracts::services;
use serde_json::{Value, json};

pub(super) use super::updates::ACP_UI;
use super::updates::{HARNESS_UPDATES, PROXY_UPDATES};

pub(super) const HOST: &str = "service.acp_host.boat";
pub(super) const SANDBOX_UI: &str = "service.ui.sandboxes";

fn sandbox_session_method(method: &str) -> bool {
    matches!(
        method,
        "exec"
            | "sleep"
            | "changes"
            | "read_bytes"
            | "status"
            | "probe_usage"
            | "release_workspace"
            | "inspect_workspace"
            | "reconcile_workspace"
    )
}

pub(crate) fn log_cursor(namespace: &str) -> bool {
    matches!(namespace, "session_frame_cursor" | "remote_event_cursor")
}

pub(crate) fn protected_namespace(namespace: &str) -> bool {
    let lower = namespace.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "github"
            | "automation_listeners"
            | "tool_outputs_v1"
            | "peer_launcher"
            | "orchestration_launchers"
            | "tool_output_due"
            | "session_frame_cursor"
            | "session_output_changes"
            | "session_output_copies"
            | "session_output_origins"
            | crate::input_files::METADATA_NAMESPACE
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
        services::GITHUB_AUTHORITY | services::WORKSPACE_GIT | services::FILE_STORE => true,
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
            matches!(method, "providers_overlay_refresh" | "log_compare_append")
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
                || input["write"]["namespace"].as_str().is_some_and(protected_namespace)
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
        PROXY_UPDATES | HARNESS_UPDATES => update_allowed(service, method),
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
    fn atomic_log_writes_use_only_session_cursors() {
        for cursor in ["session_frame_cursor", "remote_event_cursor"] {
            assert!(super::log_cursor(cursor));
        }
        for ns in ["providers", "sandbox_boat", "loop_status", "decisions"] {
            assert!(!super::log_cursor(ns));
        }
    }

    #[test]
    fn public_routes_block_credentials_and_private_services() {
        for (service, method) in [
            (services::FILE_STORE, "resolve_for_session"),
            (services::FILE_STORE, "read_bytes"),
            (services::PROVIDERS, "get_state"),
            (services::PROVIDERS, "resolve_model"),
            (services::STORAGE, "providers_overlay_refresh"),
            (services::GITHUB_AUTHORITY, "account_status"),
            (services::WORKSPACE_GIT, "begin_git"),
            (services::GITHUB, "configure"),
            (services::GITHUB, "sign_in"),
            (services::GITHUB, "get_credential"),
            (services::GITHUB, "resolve_decision"),
        ] {
            assert!(
                blocked(service, method, &Value::Null, false),
                "{service}.{method}"
            );
        }
    }

    #[test]
    fn public_routes_block_attachment_metadata() {
        let namespace = crate::input_files::METADATA_NAMESPACE;
        let read = json!({"namespace":namespace,"key":"x"});
        let write = json!({"write":{"namespace":namespace}});
        assert!(blocked(services::STORAGE, "kv_get", &read, false));
        assert!(blocked(services::STORAGE, "kv_compare_put", &write, false));
    }

    #[test]
    fn public_routes_block_internal_state() {
        for (method, input) in [
            (
                "kv_get",
                json!({"namespace":"providers","key":"cfg:openai"}),
            ),
            (
                "kv_get",
                json!({"namespace":"providers_reg","key":"openai"}),
            ),
            ("kv_list", json!({"namespace":"automation_listeners"})),
            ("kv_put", json!({"namespace":"session_frame_cursor"})),
            (
                "log_compare_append",
                json!({"checkpoint":{"namespace":"session_frame_cursor"}}),
            ),
            (
                "log_compare_append",
                json!({"checkpoint":{"namespace":"decisions"}}),
            ),
            (
                "kv_compare_put",
                json!({"write":{"namespace":"automation_listeners"}}),
            ),
            ("kv_list", json!({"namespace":"tool_outputs_v1"})),
            ("kv_put", json!({"namespace":"peer_launcher"})),
            ("kv_compare_put", json!({"write":{"namespace":"orchestration_launchers"}})),
            ("kv_get", json!({"namespace":"github","key":"config"})),
            (
                "kv_put",
                json!({"namespace":"decisions","key":"x","value":{}}),
            ),
            (
                "kv_get",
                json!({"namespace":"decision_projections","key":"x"}),
            ),
            ("kv_get", json!({"namespace":"workspace_pending","key":"x"})),
            ("kv_get", json!({"namespace":"loop_status","key":"x"})),
        ] {
            assert!(
                blocked(services::STORAGE, method, &input, false),
                "{method} {input}"
            );
        }
        assert!(!blocked(
            services::STORAGE,
            "kv_get",
            &json!({"namespace":"vfs:session","key":"a"}),
            false
        ));
        for method in ["inspect_workspace", "reconcile_workspace"] {
            assert!(!blocked("service.sandbox.boat", method, &Value::Null, false));
            assert!(allowed("service.sandbox.boat", method));
        }
    }
}

fn update_allowed(service: &str, method: &str) -> bool {
    matches!(
        method,
        "list" | "check" | "apply" | "force_pause_update" | "cancel_update" | "set_policy"
    ) || (service == HARNESS_UPDATES && method == "dismiss")
}
