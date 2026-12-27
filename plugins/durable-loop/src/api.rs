use nacho_contracts::agent::{
    AgentEngineDescriptor, CompactReq, FollowUpApplyReq, FollowUpListReq, FollowUpMode, FollowUpOp,
    ResumeReq, RunTurnReq, SteerReq, SteerRes,
};
use nacho_contracts::services;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::tools::{CancelTurnReq, TurnStatusReq, TurnStatusRes};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::clear;
use crate::commands;
use crate::compact;
use crate::driver;
use crate::followups;
use crate::host::{Host, HostError, decode, encode};
use crate::store;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    commands::register_commands(host).await;
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    commands::unregister_commands(host).await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::LOOP {
        return Err(unknown(service, method));
    }
    match method {
        "run_turn" => run_turn(host, decode(input)?).await,
        "resume" => resume(host, decode(input)?).await,
        "steer" => steer(host, decode(input)?).await,
        "compact" => compact_session(host, decode(input)?).await,
        "clear" => encode(&clear::clear(host, decode(input)?).await?),
        "run_command" => encode(&commands::run_command(host, decode(input)?).await?),
        "followups_read" => followups_read(host, decode(input)?).await,
        "followups_apply" => followups_apply(host, decode(input)?).await,
        "run_followups" => run_followups(host, decode(input)?).await,
        "resolve_tool_approval" => {
            let response = driver::resolve_pending_tool(host, decode(input)?).await?;
            encode(&response)
        }
        "pause_for_update" | "clear_pause" | "cancel_turn" | "turn_status" => {
            turn_control(host, method, input).await
        }
        "ui_action" => stop_action(host, decode(input)?).await,
        "describe" => describe(),
        _ => Err(unknown(service, method)),
    }
}

async fn turn_control(host: &impl Host, method: &str, input: Value) -> Result<Value, HostError> {
    match method {
        "cancel_turn" => cancel_turn(host, decode(input)?).await,
        "turn_status" => turn_status(host, decode(input)?).await,
        _ => update_pause(host, method, input).await,
    }
}

async fn update_pause(host: &impl Host, method: &str, input: Value) -> Result<Value, HostError> {
    #[derive(serde::Deserialize)]
    struct Request {
        session_id: String,
        update_id: Option<String>,
    }
    let req: Request = decode(input)?;
    if method == "clear_pause" {
        store::clear_pause(host, &req.session_id).await?;
    } else {
        let id = req
            .update_id
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| HostError::new("invalid_update", "Missing update_id"))?;
        store::pause_for_update(host, &req.session_id, id).await?;
    }
    Ok(Value::Null)
}

pub(crate) const ENGINE_ICON_SVG: &str = include_str!("../icon.svg");
pub(crate) const APPROVAL_RESUME_TOPIC: &str = "loop.approval.resume";
pub(crate) const FOLLOWUP_RESUME_TOPIC: &str = "loop.followup.resume";
pub(crate) const EXTERNAL_RECOVERY_TOPIC: &str = "loop.external.recovery";

pub(crate) async fn handle_event<H: Host>(
    host: &H,
    topic: &str,
    payload: Value,
) -> Result<(), HostError> {
    if topic == APPROVAL_RESUME_TOPIC || topic == EXTERNAL_RECOVERY_TOPIC {
        let request: ResumeReq = decode(payload)?;
        if topic == EXTERNAL_RECOVERY_TOPIC
            && !store::is_recovering(host, &request.session_id).await
        {
            return Ok(());
        }
        let _ = driver::resume(host, request).await?;
        return Ok(());
    }
    if topic == FOLLOWUP_RESUME_TOPIC {
        let request: ResumeReq = decode(payload)?;
        let _ = driver::run_followups(host, &request.session_id).await?;
    }
    Ok(())
}

fn describe() -> Result<Value, HostError> {
    encode(&AgentEngineDescriptor {
        id: "durable-loop".to_owned(),
        label: "Nacho".to_owned(),
        icon: ENGINE_ICON_SVG.to_owned(),
        description: "Nacho's own agent".to_owned(),
    })
}

async fn run_turn<H: Host>(host: &H, request: RunTurnReq) -> Result<Value, HostError> {
    let response = driver::run_turn(host, request).await?;
    encode(&response)
}

async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<Value, HostError> {
    let response = driver::resume(host, request).await?;
    encode(&response)
}

async fn compact_session<H: Host>(host: &H, request: CompactReq) -> Result<Value, HostError> {
    let response = compact::compact(host, request).await?;
    encode(&response)
}

async fn steer<H: Host>(host: &H, request: SteerReq) -> Result<Value, HostError> {
    store::require_local(host, &request.session_id).await?;
    if request.content.trim().is_empty()
        && request.images.is_empty()
        && request.audio.is_empty()
        && request.attachments.is_empty()
    {
        return Err(HostError::new("empty_steer", "steer message is empty"));
    }
    let queued = store::enqueue_steer(host, &request).await?;
    let payload = json!({
        "session_id": &request.session_id,
        "action": "steer",
        "queued": queued
    });
    let _ = host.emit(topics::UI_UPDATED, payload).await;
    encode(&SteerRes { queued })
}

async fn followups_read<H: Host>(host: &H, request: FollowUpListReq) -> Result<Value, HostError> {
    store::require_local(host, &request.session_id).await?;
    encode(&followups::list(host, request).await?)
}

async fn followups_apply<H: Host>(host: &H, request: FollowUpApplyReq) -> Result<Value, HostError> {
    let session_id = request.session_id.clone();
    store::require_local(host, &session_id).await?;
    let interrupt = matches!(
        &request.op,
        FollowUpOp::Add {
            mode: FollowUpMode::Interrupt,
            ..
        } | FollowUpOp::SetMode {
            mode: FollowUpMode::Interrupt,
            ..
        }
    );
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = followups::session_lock(&session_id).lock_owned().await;
    let result = followups::apply(host, request).await?;
    if interrupt && store::status(host, &session_id).await?.running {
        driver::request_cancel(host, &session_id).await?;
    }
    let ready = !result.paused
        && result
            .items
            .iter()
            .any(|item| item.mode != FollowUpMode::Hold);
    if ready && !store::status(host, &session_id).await?.running {
        schedule_followup_resume(host, &session_id).await;
    }
    let payload = json!({
        "session_id": &session_id,
        "action": "followups",
        "count": result.items.len()
    });
    let _ = host.emit(topics::UI_UPDATED, payload).await;
    encode(&result)
}

async fn run_followups<H: Host>(host: &H, request: ResumeReq) -> Result<Value, HostError> {
    if let Some(response) = driver::run_followups(host, &request.session_id).await? {
        return encode(&response);
    }
    if let Some(checkpoint) = store::load(host, &request.session_id).await? {
        return encode(&crate::machine::turn_response(&checkpoint, 0));
    }
    Ok(Value::Null)
}

async fn schedule_followup_resume<H: Host>(host: &H, session_id: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    host.spawn_followups(session_id.to_owned());
    #[cfg(target_arch = "wasm32")]
    {
        let request = ScheduleTimerReq {
            timer_id: Some(format!("followup-resume:{session_id}")),
            delay_ms: 50,
            topic: FOLLOWUP_RESUME_TOPIC.to_owned(),
            payload: json!({ "session_id": session_id }),
            owner_plugin_id: crate::manifest::ID.to_owned(),
        };
        if let Ok(payload) = encode(&request) {
            let _ = host.call(services::TIMER, "schedule", payload).await;
        }
    }
}

async fn cancel_turn<H: Host>(host: &H, request: CancelTurnReq) -> Result<Value, HostError> {
    store::require_local(host, &request.session_id).await?;
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = followups::session_lock(&request.session_id)
        .lock_owned()
        .await;
    followups::pause_pending(host, &request.session_id).await?;
    driver::request_cancel(host, &request.session_id).await?;
    let payload = json!({
        "session_id": request.session_id,
        "action": "cancel"
    });
    let _ = host.emit(topics::UI_UPDATED, payload).await;
    Ok(Value::Null)
}

async fn turn_status<H: Host>(host: &H, request: TurnStatusReq) -> Result<Value, HostError> {
    let status = store::status(host, &request.session_id)
        .await
        .unwrap_or_else(|_| TurnStatusRes {
            session_id: request.session_id.clone(),
            ..TurnStatusRes::default()
        });
    let mut response = encode(&status)?;
    response["paused_for_update"] = json!(store::paused(host, &request.session_id).await);
    if status.running && cfg!(not(target_arch = "wasm32")) {
        response["cancel_action"] = encode(&UiActionReq {
            service: services::LOOP.into(),
            plugin_id: crate::manifest::ID.into(),
            surface_id: String::new(),
            action_id: "stop_turn".into(),
            payload: encode(&request)?,
        })?;
    }
    Ok(response)
}

async fn stop_action<H: Host>(host: &H, action: UiActionReq) -> Result<Value, HostError> {
    if action.action_id != "stop_turn" {
        return Err(unknown(services::LOOP, &action.action_id));
    }
    let request: CancelTurnReq = decode(action.payload)?;
    if store::status(host, &request.session_id).await?.running {
        cancel_turn(host, request).await?;
    }
    encode(&UiActionRes {
        ok: true,
        message: None,
        data: Value::Null,
    })
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
