use nacho_contracts::services;
use nacho_contracts::swarm::{SwarmKillReq, SwarmPostReq, SwarmReadReq, SwarmStatusReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::Value;

use crate::board;
use crate::commands;
use crate::host::{Host, HostError, decode, encode};
use crate::tools;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::register_tools(host).await;
    commands::register_commands(host).await;
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::unregister_tools(host).await;
    commands::unregister_commands(host).await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::SWARM {
        return Err(unknown(service, method));
    }
    match method {
        "title" | "create" => encode(&board::set_title(host, decode(input)?).await?),
        "add" => encode(&board::add_workers(host, decode(input)?).await?),
        "post" => encode(&board::post_message(host, decode(input)?).await?),
        "read" => {
            let req: SwarmReadReq = serde_json::from_value(input).unwrap_or_default();
            encode(&board::read_board(host, req).await?)
        }
        "status" => {
            let req: SwarmStatusReq = serde_json::from_value(input).unwrap_or_default();
            encode(&board::status(host, req).await?)
        }
        "kill" => encode(&board::kill_member(host, decode(input)?).await?),
        "_worker_target" => {
            board::worker_target(host, input["session_id"].as_str().unwrap_or_default()).await
        }
        "list_boards" => encode(&board::list_boards(host, input["session_id"].as_str()).await?),
        "run_command" => encode(&commands::run_command(host, decode(input)?).await?),
        "invoke_tool" => encode(&tools::invoke_tool(host, decode(input)?).await?),
        "ui_action" => encode(&ui_action(host, decode(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "post_message" => post_action(host, &request.payload).await,
        "kill_member" => kill_action(host, &request.payload).await,
        other => Ok(failed(format!("unsupported swarm action {other}"))),
    }
}

async fn post_action<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let body = payload
        .get("fields")
        .and_then(|fields| fields.get("swarm_post_input"))
        .and_then(Value::as_str)
        .or_else(|| payload.get("body").and_then(Value::as_str))
        .or_else(|| payload.get("text").and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_owned();
    if body.is_empty() {
        return Ok(failed("enter a message to post".to_owned()));
    }
    let board_id = payload
        .get("board_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match board::post_message(
        host,
        SwarmPostReq {
            session_id: None,
            board_id,
            author: None,
            body,
        },
    )
    .await
    {
        Ok(res) => Ok(UiActionRes {
            ok: true,
            message: None,
            data: encode(&res)?,
        }),
        Err(error) => Ok(failed(error.message)),
    }
}

async fn kill_action<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(session_id) = payload.get("session_id").and_then(Value::as_str) else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let Some(name) = payload.get("name").and_then(Value::as_str) else {
        return Ok(failed("missing member name".to_owned()));
    };
    match board::kill_member(
        host,
        SwarmKillReq {
            session_id: session_id.to_owned(),
            name: name.to_owned(),
        },
    )
    .await
    {
        Ok(res) => Ok(UiActionRes {
            ok: true,
            message: None,
            data: encode(&res)?,
        }),
        Err(error) => Ok(failed(error.message)),
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

pub(crate) fn authorized(caller: Option<&str>, method: &str) -> bool {
    let Some(id) = caller else { return true };
    match method {
        "invoke_tool" => id == "nacho.tools.core",
        "run_command" => id == "nacho.commands",
        "ui_action" => id == "nacho.ui-registry",
        "_worker_target" => id == "nacho.orchestration",
        "read" | "status" | "list_boards" => id == "nacho.ui.workbench",
        _ => false,
    }
}
