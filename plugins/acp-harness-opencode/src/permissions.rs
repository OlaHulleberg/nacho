use nacho_contracts::llm::PermissionMode;
use serde_json::json;

pub(crate) fn config(mode: PermissionMode) -> String {
    let mut rules = vec![json!({"action": "*", "resource": "*", "effect": "deny"})];
    let mut add = |action: &str, effect: &str| {
        rules.push(json!({
            "action": format!("{{mcp_server}}_{action}"),
            "resource": "*",
            "effect": effect
        }));
    };
    match mode {
        PermissionMode::Auto | PermissionMode::FullAccess => add("*", "allow"),
        PermissionMode::Supervised | PermissionMode::AutoAcceptEdits => {
            add("*", "ask");
            for action in ["read_*", "list_*", "search_*", "git_status", "git_diff"] {
                add(action, "allow");
            }
            if mode == PermissionMode::AutoAcceptEdits {
                for action in ["write_*", "edit_*", "delete_*"] {
                    add(action, "allow");
                }
            }
        }
    }
    json!({"permissions": rules}).to_string()
}
