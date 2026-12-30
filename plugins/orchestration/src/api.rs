use nacho_contracts::orchestration::{
    ListTaskViewsReq, ListTasksReq, OrchestratorCapabilitiesReq, TaskCancelReq,
};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::capabilities;
use crate::host::{Host, HostError, decode, encode};
use crate::mailbox;
use crate::tasks;
use crate::threads;
use crate::tools;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::register_tools(host).await;
    tasks::timers::restore(host).await;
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
        "orchestrator_capabilities"
        | "delegate_task"
        | "_execute_task"
        | "task_status"
        | "task_cancel"
        | "list_tasks"
        | "list_task_views"
        | "recover_pending"
        | "_wake_parent"
        | "_retry_pending_wakeups" => dispatch_tasks(host, method, input).await,
        "launch_thread"
        | "_execute_thread_turn"
        | "list_threads"
        | "read_thread"
        | "set_thread_archived"
        | "send_to_thread"
        | "wait_thread" => dispatch_threads(host, method, input).await,
        "_notify_channel_wake" => {
            mailbox::notify(host, input["session_id"].as_str().unwrap_or_default()).await
        }
        "invoke_tool" => encode(&tools::invoke_tool(host, decode(input)?).await?),
        "ui_action" => encode(&ui_action(host, decode(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

async fn dispatch_tasks<H: Host>(host: &H, method: &str, input: Value) -> Result<Value, HostError> {
    let caller = input["caller_session_id"].as_str().map(str::to_owned);
    match method {
        "orchestrator_capabilities" => {
            let req: OrchestratorCapabilitiesReq =
                serde_json::from_value(input).unwrap_or_default();
            encode(&capabilities::orchestrator_capabilities(host, req).await?)
        }
        "delegate_task" => encode(&tasks::delegate_task(host, decode(input)?).await?),
        "_execute_task" => {
            let req: tasks::ExecuteTaskReq = decode(input)?;
            encode(&tasks::execute_task(host, &req.task_id).await?)
        }
        "task_status" => {
            encode(&tasks::task_status(host, decode(input)?, caller.as_deref()).await?)
        }
        "task_cancel" => {
            let req: TaskCancelReq = decode(input)?;
            if let Some(id) = caller {
                tasks::authorize_cancel(host, &id, &req.task_id).await?;
            }
            encode(&tasks::task_cancel(host, req).await?)
        }
        "list_tasks" | "list_task_views" => task_list(host, method, input, caller.as_deref()).await,
        "recover_pending" => tasks::recover_pending(host).await,
        "_wake_parent" => {
            let parent: String = decode(input)?;
            tasks::try_wake_parent(host, &parent).await;
            Ok(Value::Null)
        }
        "_retry_pending_wakeups" => {
            let req: tasks::RetryPendingWakeupsReq = decode(input)?;
            tasks::retry_pending_wakeups(host, req).await;
            Ok(Value::Null)
        }
        _ => Err(unknown(services::ORCHESTRATION, method)),
    }
}

async fn task_list(
    host: &impl Host,
    method: &str,
    input: Value,
    caller: Option<&str>,
) -> Result<Value, HostError> {
    let mut data = if method == "list_tasks" {
        let req: ListTasksReq = serde_json::from_value(input).unwrap_or_default();
        encode(&tasks::list_tasks(host, req).await?)?
    } else {
        let req: ListTaskViewsReq = serde_json::from_value(input).unwrap_or_default();
        encode(&tasks::list_task_views(host, req).await?)?
    };
    if let Some(id) = caller
        && let Some(tasks) = data["tasks"].as_array_mut()
    {
        let zones = threads::accessible(host, id).await?;
        for task in std::mem::take(tasks) {
            if let Some(child) = task["child_session_id"].as_str()
                && threads::zone(host, child)
                    .await
                    .is_ok_and(|z| zones.contains(&z))
            {
                tasks.push(task);
            }
        }
    }
    Ok(data)
}

async fn dispatch_threads<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let caller = input["caller_session_id"].as_str().map(str::to_owned);
    if let Some(id) = caller.as_deref()
        && matches!(
            method,
            "read_thread" | "set_thread_archived" | "send_to_thread" | "wait_thread"
        )
    {
        threads::visible_for(
            host,
            id,
            input["thread_id"].as_str().unwrap_or_default(),
            match method {
                "send_to_thread" => "orchestration.send",
                "set_thread_archived" => "orchestration.archive",
                _ => "orchestration.read",
            },
        )
        .await?;
    }
    match method {
        "launch_thread" => encode(&threads::launch_thread(host, decode(input)?).await?),
        "_execute_thread_turn" => {
            let summary = threads::execute_thread_turn(host, decode(input)?).await?;
            encode(&json!({ "summary": summary }))
        }
        "list_threads" => {
            let req = serde_json::from_value(input).unwrap_or_default();
            let mut list = threads::list_threads(host, req).await?;
            if let Some(id) = caller {
                let zones = threads::accessible(host, &id).await?;
                list.threads
                    .retain(|entry| zones.contains(&entry.session.zone_id));
            }
            encode(&list)
        }
        "read_thread" => encode(&threads::read_thread(host, decode(input)?).await?),
        "set_thread_archived" => encode(&threads::set_thread_archived(host, decode(input)?).await?),
        "send_to_thread" => encode(&threads::send_to_thread(host, decode(input)?, caller).await?),
        "wait_thread" => encode(&threads::wait_thread(host, decode(input)?).await?),
        _ => Err(unknown(services::ORCHESTRATION, method)),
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

pub(crate) fn authorized(caller: Option<&str>, method: &str) -> bool {
    let Some(id) = caller else { return true };
    match method {
        "invoke_tool" => id == "nacho.tools.core",
        "_notify_channel_wake" => id == "nacho.channels",
        "send_to_thread" => matches!(
            id,
            "nacho.decisions" | "nacho.automations" | "nacho.orchestration"
        ),
        _ => true,
    }
}
