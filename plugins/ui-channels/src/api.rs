use crate::{
    host::*,
    manifest::{ID, PROVIDES},
    render,
};
use nacho_contracts::{services, topics, ui::UiActionReq};
use serde_json::{Value, json};
pub const SERVICE: &str = PROVIDES[0];
pub const SHELL: &str = "service.ui.shell";
pub async fn mount(h: &impl Host) -> Result<(), HostError> {
    call_void(h,SHELL,"register_view",&json!({"id":"channels","plugin_id":ID,"title":"Channels","subtitle":"Messages & DMs","icon":"hash","slot":"channels_stage","order":20})).await?;
    for (slot, priority) in [("channels_stage", 100), ("sidebar_top", 50)] {
        call_void(h,SHELL,"register_slot_provider",&json!({"id":format!("{ID}.{slot}"),"plugin_id":ID,"service":SERVICE,"slot":slot,"priority":priority,"scoped_invalidation":true})).await?;
    }
    Ok(())
}
#[cfg(feature = "native")]
pub async fn unmount(h: &impl Host) {
    let _ = call_void(h, SHELL, "unregister_plugin", &json!({"plugin_id": ID})).await;
}
pub async fn on_event(h: &impl Host, _: &str, _: Value) {
    for slot in ["channels_stage", "sidebar_top"] {
        let _ = h
            .emit(
                topics::UI_UPDATED,
                json!({"kind":"channels","slot_id":slot,"plugin_id":ID}),
            )
            .await;
    }
}
async fn state(h: &impl Host) -> Result<Value, HostError> {
    let res = h
        .call(
            services::STORAGE,
            "kv_get",
            json!({"namespace":"ui_channels","key":"view"}),
        )
        .await?;
    Ok(res["value"]
        .as_object()
        .cloned()
        .map(Value::Object)
        .unwrap_or(json!({"zone_id":"root"})))
}
pub async fn dispatch(
    h: &impl Host,
    _: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let mut s = state(h).await?;
    match method {
        "render_ui" => render::surface(h, &s, input).await,
        "ui_action" => {
            let r = decode(input)?;
            if let Err(e) = action(h, &mut s, r).await {
                return Ok(json!({"ok":false,"message":e.message}));
            }
            h.call(
                services::STORAGE,
                "kv_put",
                json!({"namespace":"ui_channels","key":"view","value":s}),
            )
            .await?;
            on_event(h, "", Value::Null).await;
            Ok(json!({"ok":true,"data":{}}))
        }
        _ => Err(HostError::new("unknown_method", method)),
    }
}
fn focus(s: &mut Value, id: &Value) {
    s["channel_id"] = id.clone();
    if let Some((zone, _)) = id.as_str().and_then(|v| v.split_once(':')) {
        s["zone_id"] = json!(zone);
    }
}
async fn action(h: &impl Host, s: &mut Value, r: UiActionReq) -> Result<(), HostError> {
    let v = &r.payload;
    let op = r.action_id.as_str();
    let field = |k: &str| v["fields"][k].clone();
    let mut req = json!({"channel_id":s["channel_id"]});
    s["dialog"] = Value::Null;
    match op {
        "open" | "focus" => {
            if op == "focus" {
                focus(s, &v["channel_id"]);
            }
            h.call(SHELL,"ui_action",json!({"surface_id":"","plugin_id":"nacho.ui.shell","service":SHELL,"action_id":"set_view","payload":{"view":"channels"}})).await?;
            return Ok(());
        }
        "zone" => {
            *s = json!({"zone_id":v["zone_id"]});
            return Ok(());
        }
        "back_to_list" => {
            focus(s, &Value::Null);
            return Ok(());
        }
        "dialog" => {
            s["dialog"] = v["dialog"].clone();
            return Ok(());
        }
        "create" => req = json!({"name":field("name"),"zone_id":s["zone_id"],"kind":v["kind"]}),
        "dm" => req = json!({"principal_id":field("name"),"body":field("body")}),
        "post" => {
            req["body"] = field("channel_message")
                .as_str()
                .or(v["prompt"].as_str())
                .or(v["text"].as_str())
                .or(v["message"].as_str())
                .unwrap_or_default()
                .into()
        }
        "invite" => req["principal_id"] = field("name"),
        "manage" => {
            req = v.clone();
            req["channel_id"] = s["channel_id"].clone();
            if v["action"] == "set_topic" {
                req["topic"] = field("topic");
            }
        }
        "join" | "leave" => {}
        _ => return Err(HostError::new("unknown_action", op)),
    }
    let out = h.call(services::CHANNELS, op, req).await?;
    match op {
        "create" => focus(s, &out["id"]),
        "dm" => focus(s, &out["message"]["channel_id"]),
        "leave" => focus(s, &Value::Null),
        _ => {}
    }
    Ok(())
}

pub(crate) fn authorized(caller: Option<&str>, method: &str) -> bool {
    let Some(id) = caller else { return true };
    method != "ui_action" || id == "nacho.ui-registry"
}
