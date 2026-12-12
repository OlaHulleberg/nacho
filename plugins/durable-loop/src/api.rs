use nacho_contracts::agent::{
    AgentEngineDescriptor, CompactReq, ResumeReq, RunTurnReq, SteerReq, SteerRes,
};
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, TurnStatusReq, TurnStatusRes};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::clear;
use crate::commands;
use crate::compact;
use crate::driver;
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
        "cancel_turn" => cancel_turn(host, decode(input)?).await,
        "turn_status" => turn_status(host, decode(input)?).await,
        "describe" => describe(),
        _ => Err(unknown(service, method)),
    }
}

const ENGINE_ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 11V4.2a.8.8 0 0 1 1.32-.6L8.9 6.6a10.3 10.3 0 0 1 6.2 0l3.58-3a.8.8 0 0 1 1.32.6V11c0 5-3.58 9-8 9s-8-4-8-9Z" fill="#EF9869"/><path d="M5.8 6.4 8.1 8.3l-2.3.8V6.4Zm12.4 0-2.3 1.9 2.3.8V6.4Z" fill="#F6C8A0"/><ellipse cx="12" cy="15.3" rx="3.4" ry="2.3" fill="#F6C8A0"/><circle cx="9.1" cy="12" r="1.25" fill="#2B1B14"/><circle cx="14.9" cy="12" r="1.25" fill="#2B1B14"/><path d="M10.9 14.3h2.2L12 15.6Z" fill="#2B1B14"/></svg>"##;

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
    if request.content.trim().is_empty()
        && request.images.is_empty()
        && request.attachments.is_empty()
    {
        return Err(HostError::new("empty_steer", "steer message is empty"));
    }
    if store::is_external_running(host, &request.session_id).await? {
        return Err(HostError::new(
            "steer_unsupported",
            "steer is not supported while an external turn is running",
        ));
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

async fn cancel_turn<H: Host>(host: &H, request: CancelTurnReq) -> Result<Value, HostError> {
    store::cancel(host, &request.session_id).await?;
    let payload = encode(&request)?;
    let _ = host.emit(topics::AGENT_CANCEL_REQUESTED, payload).await;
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
    encode(&status)
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
