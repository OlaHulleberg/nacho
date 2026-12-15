#[cfg(not(target_os = "wasi"))]
use std::collections::BTreeSet;
#[cfg(not(target_os = "wasi"))]
use std::sync::{LazyLock, Mutex};

use nacho_contracts::agent::LoopPhase;
use nacho_contracts::orchestration::{
    DelegateTaskReq, DelegateTaskRes, DelegatedTask, ListTasksReq, ListTasksRes, TaskCancelReq,
    TaskCancelRes, TaskMode, TaskRole, TaskStatusReq, TaskStatusRes, WorkState, WorkspaceIsolation,
};
use nacho_contracts::session::{CreateChildSessionReq, SessionMeta};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::json;

use crate::host::{Host, HostError, call_json};
use crate::runtime::{self, TargetSpec};
use crate::store;

const MAX_DEPTH: u32 = 3;
#[cfg(not(target_os = "wasi"))]
static WAKING_PARENTS: LazyLock<Mutex<BTreeSet<String>>> =
    LazyLock::new(|| Mutex::new(BTreeSet::new()));

#[cfg(not(target_os = "wasi"))]
struct WakeGuard {
    parent_session_id: String,
}

#[cfg(not(target_os = "wasi"))]
impl WakeGuard {
    fn try_acquire(parent_session_id: &str) -> Option<Self> {
        let mut set = WAKING_PARENTS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if set.insert(parent_session_id.to_owned()) {
            Some(Self {
                parent_session_id: parent_session_id.to_owned(),
            })
        } else {
            None
        }
    }
}

#[cfg(not(target_os = "wasi"))]
impl Drop for WakeGuard {
    fn drop(&mut self) {
        let mut set = WAKING_PARENTS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        set.remove(&self.parent_session_id);
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ExecuteTaskReq {
    pub task_id: String,
    #[serde(default)]
    pub spawned_async: bool,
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
            json!({ "task_id": &task_id, "spawned_async": true }),
        );
        if spawned {
            return Ok(DelegateTaskRes {
                task,
                next: "Subagent started asynchronously. You will be woken automatically when delegated work finishes, or call wait_thread / task_status."
                    .to_owned(),
            });
        }
    }
    let mut finished = execute_task(host, &task_id, false).await?;
    if !finished.delivered && matches!(finished.work_state, WorkState::ResultAvailable | WorkState::Failed) {
        finished.delivered = true;
        let _ = store::save_task(host, &finished).await;
    }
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
    let resolved = runtime::resolve_target(
        host,
        Some(&request.parent_session_id),
        TargetSpec {
            provider_id: request.provider_id.as_deref(),
            model: request.model.as_deref(),
            reasoning_effort: request.reasoning_effort,
            permission_mode: request.permission_mode,
        },
    )
    .await?;
    let seq = store::next_seq(host).await?;
    let tag = short_hash(&request.parent_session_id);
    let task_id = format!("task-{tag}-{seq}");
    let child_session_id = format!("sub-{tag}-{seq}");
    let title = task_title(request.title.as_deref(), request.role, prompt_body);
    create_child_session(host, &child_session_id, &title, &request.parent_session_id).await?;
    let (bound_runtime, worktree_path, worktree_branch) =
        bind_child_context(host, &request, &task_id, &child_session_id).await?;
    Ok(DelegatedTask {
        task_id,
        parent_session_id: request.parent_session_id,
        child_session_id,
        title,
        role: request.role,
        task: prompt_body.to_owned(),
        depth,
        work_state: WorkState::Working,
        summary: None,
        error: None,
        provider_id: Some(resolved.provider_id),
        model: Some(resolved.config.model),
        reasoning_effort: resolved.config.reasoning_effort,
        permission_mode: resolved.config.permission_mode,
        runtime_id: bound_runtime.or(request.runtime_id),
        isolation: request.isolation,
        worktree_path,
        worktree_branch,
        delivered: false,
        created_seq: seq,
        updated_seq: seq,
    })
}

async fn bind_child_context<H: Host>(
    host: &H,
    request: &DelegateTaskReq,
    task_id: &str,
    child_session_id: &str,
) -> Result<(Option<String>, Option<String>, Option<String>), HostError> {
    runtime::bind_project(host, Some(&request.parent_session_id), child_session_id, None).await;
    let bound_runtime = runtime::bind_runtime(
        host,
        Some(&request.parent_session_id),
        child_session_id,
        request.runtime_id.as_deref(),
    )
    .await;
    if request.isolation != WorkspaceIsolation::Worktree {
        return Ok((bound_runtime, None, None));
    }
    let effective_rt = bound_runtime.as_deref().or(request.runtime_id.as_deref());
    let (path, branch) = runtime::create_worktree(
        host,
        &request.parent_session_id,
        task_id,
        child_session_id,
        effective_rt,
    )
    .await?;
    Ok((bound_runtime, Some(path), Some(branch)))
}

pub(crate) async fn execute_task<H: Host>(
    host: &H,
    task_id: &str,
    spawned_async: bool,
) -> Result<DelegatedTask, HostError> {
    let mut task = load_required(host, task_id).await?;
    if task.work_state == WorkState::Cancelled {
        return Ok(task);
    }
    let config = match runtime::resolve_target(
        host,
        Some(&task.parent_session_id),
        TargetSpec {
            provider_id: task.provider_id.as_deref(),
            model: task.model.as_deref(),
            reasoning_effort: task.reasoning_effort,
            permission_mode: task.permission_mode,
        },
    )
    .await
    {
        Ok(resolved) => resolved.config,
        Err(error) => return fail_task(host, &mut task, error.message).await,
    };
    let prompt = format_subagent_prompt(task.role, &task.task, task.worktree_path.as_deref());
    let outcome = runtime::run_session_turn(host, &task.child_session_id, prompt, config).await;
    let latest = store::load_task(host, task_id).await?.unwrap_or(task);
    if latest.work_state == WorkState::Cancelled {
        return Ok(latest);
    }
    finish_task(host, latest, outcome, spawned_async).await
}

async fn finish_task<H: Host>(
    host: &H,
    mut task: DelegatedTask,
    outcome: Result<nacho_contracts::agent::TurnRes, HostError>,
    spawned_async: bool,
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
    maybe_notify_parent(host, &task, spawned_async).await;
    Ok(task)
}

pub(crate) async fn on_session_done<H: Host>(host: &H, session_id: &str) {
    if !host.can_spawn() {
        return;
    }
    wake_parent_session(host, session_id).await;
}

async fn maybe_notify_parent<H: Host>(host: &H, task: &DelegatedTask, spawned_async: bool) {
    if !matches!(task.work_state, WorkState::ResultAvailable | WorkState::Failed) {
        return;
    }
    if let Ok(Some(parent_task)) = store::find_by_child_session(host, &task.parent_session_id).await
        && parent_task.work_state == WorkState::WaitingForChildren
    {
        wake_parent_session(host, &task.parent_session_id).await;
        return;
    }
    if spawned_async
        && host.can_spawn()
        && !runtime::is_session_running(host, &task.parent_session_id).await
    {
        wake_parent_session(host, &task.parent_session_id).await;
    }
}

async fn wake_parent_session<H: Host>(host: &H, parent_session_id: &str) {
    if !host.can_spawn() {
        return;
    }
    #[cfg(target_os = "wasi")]
    let Ok(Some(_guard)) = nacho_sdk::ephemeral::Ephemeral("orchestration_waking")
        .claim(parent_session_id, true) else {
        return;
    };
    #[cfg(not(target_os = "wasi"))]
    let Some(_guard) = WakeGuard::try_acquire(parent_session_id) else {
        return;
    };
    let Ok(mut pending) = store::undelivered_settled_children(host, parent_session_id).await else {
        return;
    };
    if pending.is_empty() {
        return;
    }
    for child in &mut pending {
        child.delivered = true;
        let _ = store::save_task(host, child).await;
    }
    let remaining = store::active_children_of(host, parent_session_id)
        .await
        .unwrap_or(0);
    let message = format_completion_notice(&pending, remaining);
    let _ = host.spawn_call(
        services::ORCHESTRATION.to_owned(),
        "_execute_thread_turn".to_owned(),
        json!({
            "thread_id": parent_session_id,
            "message": message,
            "caller_session_id": parent_session_id,
            "provider_id": null,
            "model": null
        }),
    );
}

fn format_completion_notice(tasks: &[DelegatedTask], active_siblings: usize) -> String {
    let mut lines = vec!["[Delegated Subagent Results]".to_owned()];
    for task in tasks {
        let state = match task.work_state {
            WorkState::ResultAvailable => "completed",
            WorkState::Failed => "failed",
            _ => "settled",
        };
        let target = format_task_target(task);
        let body = task
            .summary
            .as_deref()
            .or(task.error.as_deref())
            .unwrap_or("(no summary)");
        lines.push(format!(
            "- {} ({}, {}{}): {}",
            task.title, task.task_id, state, target, body
        ));
    }
    if active_siblings > 0 {
        lines.push(format!(
            "Note: {active_siblings} other delegated subagent(s) are still running; you will be woken again when they finish."
        ));
    }
    lines.push("Synthesize these results and continue or report back to the user.".to_owned());
    lines.join("\n")
}

fn format_task_target(task: &DelegatedTask) -> String {
    let mut parts = Vec::new();
    if let Some(pid) = task.provider_id.as_deref().filter(|s| !s.is_empty()) {
        parts.push(pid.to_owned());
    }
    if let Some(model) = task.model.as_deref().filter(|s| !s.is_empty()) {
        parts.push(model.to_owned());
    }
    if let Some(effort) = task.reasoning_effort {
        parts.push(effort.as_str().to_owned());
    }
    if let Some(branch) = task.worktree_branch.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("branch:{branch}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(", {}", parts.join(" / "))
    }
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
    let mut dirty = false;
    if task.work_state == WorkState::WaitingForChildren && active_children == 0 {
        task.work_state = WorkState::ResultAvailable;
        if task.summary.is_none() {
            task.summary = runtime::latest_summary(host, &task.child_session_id).await;
        }
        task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
        dirty = true;
    }
    if !task.delivered && matches!(task.work_state, WorkState::ResultAvailable | WorkState::Failed) {
        task.delivered = true;
        dirty = true;
    }
    if dirty {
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
            runtime::cleanup_worktree(
                host,
                &desc.parent_session_id,
                &desc.child_session_id,
                desc.worktree_path.as_deref(),
                desc.worktree_branch.as_deref(),
            )
            .await;
            desc.work_state = WorkState::Cancelled;
            desc.error = request.reason.clone().or_else(|| Some("Cancelled.".to_owned()));
            desc.updated_seq = store::next_seq(host).await.unwrap_or(desc.updated_seq);
            store::save_task(host, &desc).await?;
            cancelled_descendants += 1;
        }
    }
    if store::is_active(task.work_state) {
        runtime::cancel_session_turn(host, &task.child_session_id).await;
        runtime::cleanup_worktree(
            host,
            &task.parent_session_id,
            &task.child_session_id,
            task.worktree_path.as_deref(),
            task.worktree_branch.as_deref(),
        )
        .await;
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

fn format_subagent_prompt(role: TaskRole, task: &str, worktree_path: Option<&str>) -> String {
    let isolation_note = match worktree_path {
        Some(path) => format!("\nWorkspace: isolated Git worktree at {path}"),
        None => String::new(),
    };
    format!(
        "[Delegated Subagent · Role: {}]{}\n\
         Complete this task directly using the available tools. Do not delegate further unless \
         explicitly required. End with a concise summary of findings, changes, and verification.\n\n\
         Task:\n{task}",
        role_label(role),
        isolation_note
    )
}

pub(crate) async fn sync_task_on_turn_start<H: Host>(host: &H, session_id: &str) {
    let Ok(Some(mut task)) = store::find_by_child_session(host, session_id).await else {
        return;
    };
    if task.work_state == WorkState::Cancelled {
        return;
    }
    task.work_state = WorkState::Working;
    task.delivered = false;
    task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
    let _ = store::save_task(host, &task).await;
    emit_updated(host, &task).await;
}

pub(crate) async fn sync_task_on_turn_done<H: Host>(
    host: &H,
    session_id: &str,
    turn: &nacho_contracts::agent::TurnRes,
) {
    let Ok(Some(mut task)) = store::find_by_child_session(host, session_id).await else {
        return;
    };
    if task.work_state == WorkState::Cancelled {
        return;
    }
    let active_children = store::active_children_of(host, session_id)
        .await
        .unwrap_or(0);
    apply_turn_outcome(&mut task, turn, active_children);
    if task.summary.is_none() && task.work_state == WorkState::ResultAvailable {
        task.summary = runtime::latest_summary(host, session_id).await;
    }
    task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
    let _ = store::save_task(host, &task).await;
    emit_updated(host, &task).await;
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
