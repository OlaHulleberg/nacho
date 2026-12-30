use crate::{host::*, manifest::ID, store::*};
use nacho_contracts::{llm::ToolDef, permissions::*, services, tools::*};
use serde_json::{Value, json};
pub fn gate<'a>(op: &'a str, v: &Value) -> Option<&'a str> {
    match op {
        "invite" => Some("manage"),
        "manage" if v["action"] == "set_notify_mode" => None,
        "post" | "manage" | "dm" | "create" => Some(op),
        _ => None,
    }
}
pub async fn register(h: &impl Host) {
    for (i, key) in ["create", "post", "dm", "manage", "mention_all"]
        .into_iter()
        .enumerate()
    {
        let mut r = RegisterPermissionReq::tool_gate(
            ID,
            "Channels",
            &format!("channels.{key}"),
            &format!("Channels: {}", key.replace('_', " ")),
            i as i32,
        );
        r.spec.isolated_default = Some(PermissionValue::Bool(key != "mention_all"));
        let _ = call_void(h, services::PERMISSIONS, "register", &r).await;
    }
    for (op, required, optional) in [
        ("list", "", "zone_id kind"),
        ("inbox", "", "zone_id kind advance_cursor limit"),
        ("read", "channel_id", "after_seq limit advance_cursor"),
        ("dm", "principal_id body", "idempotency_key"),
        ("post", "channel_id body", "reply_to_seq idempotency_key"),
        ("join", "channel_id", "handle"),
        ("leave", "channel_id", ""),
        ("create", "name", "topic post_policy zone_id kind"),
        ("invite", "channel_id principal_id", "handle"),
        (
            "manage",
            "channel_id action",
            "name topic post_policy archived role state principal_id notify_mode",
        ),
    ] {
        let def = definition(op, required, optional);
        let required_permission = gate(op, &Value::Null)
            .filter(|_| op != "manage")
            .map(|k| PermissionReq::enabled(&format!("channels.{k}")));
        let r = RegisterToolReq {
            required_permission,
            plugin_id: ID.into(),
            service: services::CHANNELS.into(),
            def,
        };
        let _ = call_void(h, services::TOOLS, "register_tool", &r).await;
    }
}
fn definition(op: &str, required: &str, optional: &str) -> ToolDef {
    let mut properties = json!({});
    for key in required
        .split_whitespace()
        .chain(optional.split_whitespace())
    {
        properties[key] = match key {
            "limit" | "after_seq" | "reply_to_seq" => json!({"type":"integer"}),
            "advance_cursor" | "archived" => json!({"type":"boolean"}),
            "action" => {
                json!({"type":"string","enum":["rename","set_topic","set_post_policy","set_archived","set_member_role","set_member_state","set_notify_mode"]})
            }
            _ => json!({"type":"string"}),
        }
    }
    ToolDef {
        name: format!("channels_{op}"),
        description: format!(
            "Channels: {op}. Use session IDs for principals. Read with advance_cursor to mark seen. Kinds: public, private, direct, swarm."
        ),
        parameters: json!({"type":"object","properties":properties,"required":required.split_whitespace().collect::<Vec<_>>()}),
    }
}
pub async fn invoke(h: &impl Host, r: InvokeToolReq) -> Result<Value> {
    let method = r.tool_name.strip_prefix("channels_").ok_or_else(denied)?;
    if !matches!(
        method,
        "list"
            | "inbox"
            | "read"
            | "dm"
            | "post"
            | "join"
            | "leave"
            | "create"
            | "invite"
            | "manage"
    ) {
        return Err(denied());
    }
    let mut v = r.arguments;
    if !v.is_object() {
        return Err(denied());
    }
    v["session_id"] = json!(r.session_id);
    let out = crate::api::execute(h, Some("nacho.tools.core"), method, v).await?;
    encode(&InvokeToolRes {
        ok: true,
        summary: r.tool_name,
        output: out.to_string(),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: vec![],
        pending: None,
    })
}
