use nacho_contracts::agent::LoopPhase;
use nacho_contracts::orchestration::{
    DelegateTaskReq, DelegateTaskRes, DelegatedTask, ListTasksReq, ListTasksRes, TaskCancelReq,
    TaskCancelRes, TaskMode, TaskRole, TaskStatusReq, TaskStatusRes, WorkState,
};
use nacho_contracts::session::{CreateChildSessionReq, SessionMeta};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::json;

use crate::host::{Host, HostError, call_json};
use crate::runtime;
use crate::store;

const MAX_DEPTH: u32 = 3;

#[derive(Debug, Deserialize)]
pub(crate) struct ExecuteTaskReq {
    pub task_id: String,
}

pub(crate) async fn delegate_task<H: Host>(
    host: &H,
    request: DelegateTaskReq,
) -> Result<DelegateTaskRes, HostError> {
    let mode = request.mode;
    let task = create_delegated_task(host, request).await?;
    let task_id = task.task_id.clone();
    store::save_task(host, &task).await?;
    emit_updated(host, &task).await;
    if mode == TaskMode::Async && host.can_spawn() {
        let spawned = host.spawn_call(
            services::ORCHESTRATION.to_owned(),
            "_execute_task".to_owned(),
            json!({ "task_id": &task_id }),
        );
        if spawned {
            return Ok(DelegateTaskRes {
                task,
                next: "Subagent started asynchronously. Call task_status or wait_thread when ready."
                    .to_owned(),
            });
        }
    }
    let finished = execute_task(host, &task_id).await?;
    Ok(DelegateTaskRes {
        next: next_hint(finished.work_state),
        task: finished,
    })
}

async fn create_delegated_task<H: Host>(
    host: &H,
    request: DelegateTaskReq,
) -> Result<DelegatedTask, HostError> {
    let prompt_body = request.task.trim();
    if prompt_body.is_empty() {
        return Err(HostError::new("invalid_task", "task must not be empty"));
    }
    let depth = store::depth_for_parent(host, &request.parent_session_id).await?;
    if depth > MAX_DEPTH {
        return Err(HostError::new(
            "max_depth_exceeded",
            format!("delegation depth {depth} exceeds maximum {MAX_DEPTH}"),
        ));
    }
    let resolved = runtime::resolve_model(
        host,
        Some(&request.parent_session_id),
        request.provider_id.as_deref(),
        request.model.as_deref(),
    )
    .await?;
    let seq = store::next_seq(host).await?;
    let tag = short_hash(&request.parent_session_id);
    let child_session_id = format!("sub-{tag}-{seq}");
    let title = task_title(request.title.as_deref(), request.role, prompt_body);
    create_child_session(host, &child_session_id, &title, &request.parent_session_id).await?;
    runtime::bind_project(host, Some(&request.parent_session_id), &child_session_id, None).await;
    runtime::bind_runtime(
        host,
        Some(&request.parent_session_id),
        &child_session_id,
        request.runtime_id.as_deref(),
    )
    .await;
    Ok(DelegatedTask {
        task_id: format!("task-{tag}-{seq}"),
        parent_session_id: request.parent_session_id,
        child_session_id,
        title,
        role: request.role,
        task: prompt_body.to_owned(),
        depth,
        work_state: WorkState::Working,
        summary: None,
        error: None,
        provider_id: request.provider_id,
        model: request.model.or(Some(resolved.model)),
        runtime_id: request.runtime_id,
        created_seq: seq,
        updated_seq: seq,
    })
}

pub(crate) async fn execute_task<H: Host>(
    host: &H,
    task_id: &str,
) -> Result<DelegatedTask, HostError> {
    let mut task = load_required(host, task_id).await?;
    if task.work_state == WorkState::Cancelled {
        return Ok(task);
    }
    let config = match runtime::resolve_model(
        host,
        Some(&task.parent_session_id),
        task.provider_id.as_deref(),
        task.model.as_deref(),
    )
    .await
    {
        Ok(config) => config,
        Err(error) => return fail_task(host, &mut task, error.message).await,
    };
    let prompt = format_subagent_prompt(task.role, &task.task);
    let outcome = runtime::run_session_turn(host, &task.child_session_id, prompt, config).await;
    let latest = store::load_task(host, task_id).await?.unwrap_or(task);
    if latest.work_state == WorkState::Cancelled {
        return Ok(latest);
    }
    finish_task(host, latest, outcome).await
}

async fn finish_task<H: Host>(
    host: &H,
    mut task: DelegatedTask,
    outcome: Result<nacho_contracts::agent::TurnRes, HostError>,
) -> Result<DelegatedTask, HostError> {
    let active_children = store::active_children_of(host, &task.child_session_id)
        .await
        .unwrap_or(0);
    match outcome {
        Ok(turn) => apply_turn_outcome(&mut task, &turn, active_children),
        Err(error) => {
            task.work_state = WorkState::Failed;
            task.error = Some(error.message);
        }
    }
    if task.summary.is_none() && task.work_state == WorkState::ResultAvailable {
        task.summary = runtime::latest_summary(host, &task.child_session_id).await;
    }
    task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
    store::save_task(host, &task).await?;
    emit_updated(host, &task).await;
    Ok(task)
}

fn apply_turn_outcome(
    task: &mut DelegatedTask,
    turn: &nacho_contracts::agent::TurnRes,
    active_children: usize,
) {
    match &turn.phase {
        LoopPhase::Failed { error } => {
            task.work_state = WorkState::Failed;
            task.error = Some(error.clone());
        }
        LoopPhase::Completed { answer } => {
            task.summary = (!answer.trim().is_empty()).then(|| answer.clone());
            task.work_state = if active_children > 0 {
                WorkState::WaitingForChildren
            } else {
                WorkState::ResultAvailable
            };
        }
        _ => {
            task.work_state = if active_children > 0 {
                WorkState::WaitingForChildren
            } else {
                WorkState::ResultAvailable
            };
        }
    }
}

async fn fail_task<H: Host>(
    host: &H,
    task: &mut DelegatedTask,
    error: String,
) -> Result<DelegatedTask, HostError> {
    task.work_state = WorkState::Failed;
    task.error = Some(error);
    task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
    store::save_task(host, task).await?;
    emit_updated(host, task).await;
    Ok(task.clone())
}

pub(crate) async fn task_status<H: Host>(
    host: &H,
    request: TaskStatusReq,
) -> Result<TaskStatusRes, HostError> {
    let mut task = load_required(host, &request.task_id).await?;
    let active_children = store::active_children_of(host, &task.child_session_id).await?;
    if task.work_state == WorkState::WaitingForChildren && active_children == 0 {
        task.work_state = WorkState::ResultAvailable;
        if task.summary.is_none() {
            task.summary = runtime::latest_summary(host, &task.child_session_id).await;
        }
        task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
        store::save_task(host, &task).await?;
    }
    Ok(TaskStatusRes {
        task,
        active_children,
    })
}

pub(crate) async fn task_cancel<H: Host>(
    host: &H,
    request: TaskCancelReq,
) -> Result<TaskCancelRes, HostError> {
    let mut task = load_required(host, &request.task_id).await?;
    let descendants = store::descendants_of(host, &task.task_id).await?;
    let mut cancelled_descendants = 0_usize;
    for mut desc in descendants {
        if store::is_active(desc.work_state) {
            runtime::cancel_session_turn(host, &desc.child_session_id).await;
            desc.work_state = WorkState::Cancelled;
            desc.error = request.reason.clone().or_else(|| Some("Cancelled.".to_owned()));
            desc.updated_seq = store::next_seq(host).await.unwrap_or(desc.updated_seq);
            store::save_task(host, &desc).await?;
            cancelled_descendants += 1;
        }
    }
    if store::is_active(task.work_state) {
        runtime::cancel_session_turn(host, &task.child_session_id).await;
        task.work_state = WorkState::Cancelled;
        task.error = request.reason.or_else(|| Some("Cancelled.".to_owned()));
        task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
        store::save_task(host, &task).await?;
    }
    emit_updated(host, &task).await;
    Ok(TaskCancelRes {
        task,
        cancelled_descendants,
    })
}

pub(crate) async fn list_tasks<H: Host>(
    host: &H,
    request: ListTasksReq,
) -> Result<ListTasksRes, HostError> {
    let mut tasks = store::list_tasks(host).await?;
    if let Some(parent_id) = request.parent_session_id.as_deref() {
        tasks.retain(|task| task.parent_session_id == parent_id);
    }
    Ok(ListTasksRes { tasks })
}

async fn load_required<H: Host>(host: &H, task_id: &str) -> Result<DelegatedTask, HostError> {
    store::load_task(host, task_id).await?.ok_or_else(|| {
        HostError::new("task_not_found", format!("delegated task {task_id} not found"))
    })
}

async fn create_child_session<H: Host>(
    host: &H,
    id: &str,
    title: &str,
    parent_session_id: &str,
) -> Result<SessionMeta, HostError> {
    let req = CreateChildSessionReq {
        id: id.to_owned(),
        title: title.to_owned(),
        parent_session_id: parent_session_id.to_owned(),
    };
    call_json(host, services::SESSION, "create_child_session", &req).await
}

fn short_hash(input: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in input.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:06x}").chars().take(6).collect()
}

fn task_title(explicit: Option<&str>, role: TaskRole, task: &str) -> String {
    if let Some(title) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        return title.to_owned();
    }
    let snippet: String = task.lines().next().unwrap_or(task).chars().take(42).collect();
    format!("[{}] {}", role_label(role), snippet.trim())
}

fn format_subagent_prompt(role: TaskRole, task: &str) -> String {
    format!(
        "[Delegated Subagent · Role: {}]\n\
         Complete this task directly using the available tools. Do not delegate further unless \
         explicitly required. End with a concise summary of findings, changes, and verification.\n\n\
         Task:\n{task}",
        role_label(role)
    )
}

pub(crate) fn role_label(role: TaskRole) -> &'static str {
    match role {
        TaskRole::Implementation => "implementation",
        TaskRole::Research => "research",
        TaskRole::Review => "review",
        TaskRole::Design => "design",
        TaskRole::Test => "test",
        TaskRole::General => "general",
    }
}

fn next_hint(state: WorkState) -> String {
    match state {
        WorkState::ResultAvailable => "Subagent completed; read summary.".to_owned(),
        WorkState::WaitingForChildren => {
            "Subagent finished its turn but still has active delegated children.".to_owned()
        }
        WorkState::Working => "Subagent is still working.".to_owned(),
        WorkState::Cancelled => "Subagent was cancelled.".to_owned(),
        WorkState::Failed => "Subagent failed; inspect error.".to_owned(),
    }
}

async fn emit_updated<H: Host>(host: &H, task: &DelegatedTask) {
    let payload = json!({
        "task_id": &task.task_id,
        "parent_session_id": &task.parent_session_id,
        "child_session_id": &task.child_session_id,
        "work_state": task.work_state
    });
    let _ = host.emit(topics::ORCHESTRATION_UPDATED, payload.clone()).await;
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}
