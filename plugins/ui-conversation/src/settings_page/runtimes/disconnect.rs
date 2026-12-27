use super::*;
use crate::{api, state};
use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvMutation, KvPutReq};
use nacho_contracts::ui::UiActionTarget;

const KEY: &str = "runtime_disconnect";
const CANCEL: &str = "cancel_runtime_disconnect";
const CONFIRM: &str = "confirm_runtime_disconnect";

pub(super) fn trigger(target: &RuntimeTarget) -> Option<UiNode> {
    target.disconnect_action.as_ref()?;
    Some(
        Action::new(
            &format!("runtime-disconnect-{}", target.id),
            SERVICE,
            "request_runtime_disconnect",
        )
        .label("Disconnect")
        .variant(ButtonVariant::Ghost)
        .payload(json!({"runtime_id":target.id}))
        .build(),
    )
}

fn pending(target: &RuntimeTarget) -> Option<Value> {
    if target.readiness != RuntimeReadiness::Ready || target.deploy_plan.is_some() {
        return None;
    }
    let action = target.disconnect_action.as_deref()?;
    Some(json!({
        "runtime_id": target.id,
        "connection_id": target.connection_id,
        "service": target.service,
        "plugin_id": target.plugin_id,
        "action_id": action
    }))
}

pub(super) async fn modal(host: &impl Host, list: &ListRuntimesRes) -> Option<UiNode> {
    let get = KvGetReq {
        namespace: state::NAMESPACE.into(),
        key: KEY.into(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &get)
        .await
        .ok()?;
    let value = res.value?;
    let target = list
        .runtimes
        .iter()
        .find(|t| pending(t).as_ref() == Some(&value))?;
    Some(dialog(target))
}

fn dialog(target: &RuntimeTarget) -> UiNode {
    let payload = json!({"runtime_id": target.id});
    let buttons = nodes::justify_row(
        8,
        Justify::End,
        vec![
            Action::new("runtime-cancel-disconnect", SERVICE, CANCEL)
                .label("Cancel")
                .variant(ButtonVariant::Ghost)
                .payload(payload.clone())
                .build(),
            Action::new("runtime-confirm-disconnect", SERVICE, CONFIRM)
                .label("Disconnect")
                .variant(ButtonVariant::Danger)
                .payload(payload.clone())
                .build(),
        ],
    );
    UiNode::Overlay {
        id: "runtime-disconnect-dialog".into(),
        dim_backdrop: true,
        dismiss: Some(UiActionTarget {
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: CANCEL.into(),
            payload,
        }),
        children: vec![nodes::boxed(
            NodeStyle {
                max_width: Some(420),
                gap: Some(14),
                padding_x: Some(18),
                padding_y: Some(18),
                radius: Some(14),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..Default::default()
            },
            vec![
                nodes::bold(
                    format!("Disconnect from {}?", target.label),
                    TextSize::Base,
                    UiTone::Default,
                ),
                nodes::text(
                    "This device will disconnect from the runtime. Existing threads will stay intact.",
                    TextSize::Sm,
                    UiTone::Muted,
                ),
                buttons,
            ],
        )],
    }
}

async fn change_pending(host: &impl Host, value: Value, request: bool) -> Result<bool, HostError> {
    let write = KvPutReq {
        namespace: state::NAMESPACE.into(),
        key: KEY.into(),
        value: if request { value.clone() } else { json!(false) },
    };
    if request {
        crate::host::call_void(
            host,
            services::STORAGE,
            "kv_put",
            &KvMutation::ephemeral(write),
        )
        .await?;
        return Ok(true);
    }
    let expected = Some(value);
    let mutation = KvMutation::ephemeral(KvComparePutReq { write, expected });
    call_json(host, services::STORAGE, "kv_compare_put", &mutation).await
}

pub(crate) async fn apply(
    host: &impl Host,
    request: UiActionReq,
    client_context: Option<UiClientContext>,
) -> Result<UiActionRes, HostError> {
    let list = runtime::list(host).await;
    let Some(target) = list
        .runtimes
        .iter()
        .find(|t| request.payload["runtime_id"] == t.id)
    else {
        return Ok(api::failed("Runtime unavailable.".into()));
    };
    let (Some(value), Some(action_id)) = (pending(target), &target.disconnect_action) else {
        return Ok(api::failed("Runtime cannot be disconnected.".into()));
    };
    if !change_pending(
        host,
        value,
        request.action_id == "request_runtime_disconnect",
    )
    .await?
    {
        return Ok(api::failed("Disconnect is no longer pending.".into()));
    }
    if request.action_id != CONFIRM {
        state::emit_updated(host).await?;
        return Ok(api::done(Value::Null));
    }
    let action = UiClientRequest {
        request: UiActionReq {
            surface_id: ID.into(),
            service: target.service.clone(),
            plugin_id: target.plugin_id.clone(),
            action_id: action_id.clone(),
            payload: Value::Null,
        },
        client_context,
    };
    let result = call_json(host, &target.service, "ui_action", &action).await;
    state::emit_updated(host).await?;
    Ok(result.unwrap_or_else(api::failure))
}
