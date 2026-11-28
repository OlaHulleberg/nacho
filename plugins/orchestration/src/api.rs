use nacho_contracts::orchestration::{ListTasksReq, TaskCancelReq};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::tasks;
use crate::threads;
use crate::tools;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::register_tools(host).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::unregister_tools(host).await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::ORCHESTRATION {
        return Err(unknown(service, method));
    }
    match method {
        "delegate_task" => encode(&tasks::delegate_task(host, decode(input)?).await?),
        "_execute_task" => {
            let req: tasks::ExecuteTaskReq = decode(input)?;
            encode(&tasks::execute_task(host, &req.task_id, req.spawned_async).await?)
        }
        "task_status" => encode(&tasks::task_status(host, decode(input)?).await?),
        "task_cancel" => encode(&tasks::task_cancel(host, decode(input)?).await?),
        "list_tasks" => {
            let req: ListTasksReq = serde_json::from_value(input).unwrap_or_default();
            encode(&tasks::list_tasks(host, req).await?)
        }
        "launch_thread" => encode(&threads::launch_thread(host, decode(input)?).await?),
        "_execute_thread_turn" => {
            let summary = threads::execute_thread_turn(host, decode(input)?).await?;
            encode(&json!({ "summary": summary }))
        }
        "list_threads" => {
            let req = serde_json::from_value(input).unwrap_or_default();
            encode(&threads::list_threads(host, req).await?)
        }
        "read_thread" => encode(&threads::read_thread(host, decode(input)?).await?),
        "send_to_thread" => encode(&threads::send_to_thread(host, decode(input)?, None).await?),
        "wait_thread" => encode(&threads::wait_thread(host, decode(input)?).await?),
        "invoke_tool" => encode(&tools::invoke_tool(host, decode(input)?).await?),
        "ui_action" => encode(&ui_action(host, decode(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "cancel_task" => cancel_action(host, &request.payload).await,
        other => Ok(UiActionRes {
            ok: false,
            message: Some(format!("unsupported orchestration action {other}")),
            data: Value::Null,
        }),
    }
}

async fn cancel_action<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(task_id) = payload.get("task_id").and_then(Value::as_str) else {
        return Ok(UiActionRes {
            ok: false,
            message: Some("missing task_id".to_owned()),
            data: Value::Null,
        });
    };
    match tasks::task_cancel(
        host,
        TaskCancelReq {
            task_id: task_id.to_owned(),
            reason: Some("Cancelled from workspace drawer.".to_owned()),
        },
    )
    .await
    {
        Ok(res) => Ok(UiActionRes {
            ok: true,
            message: None,
            data: encode(&res)?,
        }),
        Err(error) => Ok(UiActionRes {
            ok: false,
            message: Some(error.message),
            data: Value::Null,
        }),
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
