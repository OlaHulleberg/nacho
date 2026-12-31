mod leases;
pub(crate) mod recovery;
mod reminders;
mod settlement;
pub(crate) mod timers;
use settlement::{Completion, settle_task};

pub(crate) use reminders::completion_reminder;

use std::collections::BTreeMap;
#[cfg(not(target_os = "wasi"))]
use std::collections::BTreeSet;
#[cfg(not(target_os = "wasi"))]
use std::sync::{LazyLock, Mutex};

use nacho_contracts::agent::LoopPhase;
use nacho_contracts::orchestration::{
    DelegateTaskReq, DelegateTaskRes, DelegatedTask, ListTaskViewsReq, ListTaskViewsRes,
    ListTasksReq, ListTasksRes, TaskCancelReq, TaskCancelRes, TaskContext, TaskRole, TaskStatusReq,
    TaskStatusRes, TaskView, WorkState, WorkspaceIsolation,
};
use nacho_contracts::session::{AppendEventReq, CreateChildSessionReq, SessionMeta};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::mailbox;
use crate::runtime::{self, TargetSpec};
use crate::store;
use crate::threads::{self, ExecuteThreadTurnReq};

const MAX_DEPTH: u32 = 3;
const MAX_EXCERPT_CHARS: usize = 400;
const RETRY_WAKE_DELAY_MS: u64 = 50;
const BUSY_WAKE_DELAY_MS: u64 = 150;
const MAX_BUSY_WAKE_ATTEMPTS: u8 = 4;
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
}

#[derive(Debug, Deserialize)]
pub(crate) struct RetryPendingWakeupsReq {
    pub parent_session_id: String,
    #[serde(default)]
    pub delay_ms: u64,
    #[serde(default)]
    pub attempt: u8,
}

pub(crate) async fn delegate_task<H: Host>(
    host: &H,
    request: DelegateTaskReq,
) -> Result<DelegateTaskRes, HostError> {
    host.require_spawn()?;
    let zone = crate::threads::zone(host, &request.parent_session_id).await?;
    if request.zone_id.as_ref().is_some_and(|id| *id != zone) {
        return Err(HostError::new("zone_forbidden", "Child zone mismatch"));
    }
    crate::threads::authorize_zone(
        host,
        &request.parent_session_id,
        &zone,
        "orchestration.delegate",
    )
    .await?;
    let mut task = create_delegated_task(host, request).await?;
    store::save_task(host, &task).await?;
    emit_updated(host, &task).await;
    timers::reconcile(host).await;
    if !spawn_task(host, &task.task_id) {
        let error = HostError::new("spawn_failed", "Could not schedule the subagent");
        task.work_state = WorkState::Failed;
        task.error = Some(error.message.clone());
        task.delivered = true;
        mark_finished(host, &mut task).await;
        task.updated_seq = store::next_seq(host).await?;
        store::save_task(host, &task).await?;
        emit_updated(host, &task).await;
        return Err(error);
    }
    Ok(DelegateTaskRes {
        task,
        next: "Subagent started. Continue independent work; results arrive automatically. To pause, call wait_thread with child_session_id as thread_id.".to_owned(),
    })
}

fn spawn_task(host: &impl Host, task_id: &str) -> bool {
    host.spawn_call(
        services::ORCHESTRATION.to_owned(),
        "_execute_task".to_owned(),
        json!({ "task_id": task_id }),
    )
}

async fn create_delegated_task<H: Host>(
    host: &H,
    request: DelegateTaskReq,
) -> Result<DelegatedTask, HostError> {
    let prompt_body = validate_task_prompt(&request.task)?;
    let depth = validate_depth(host, &request.parent_session_id).await?;
    let (resolved, runtime_id) = resolve_delegated_target(host, &request).await?;
    let seq = store::next_seq(host).await?;
    let tag = short_hash(&request.parent_session_id);
    let task_id = format!("task-{tag}-{seq}");
    let child_session_id = format!("sub-{tag}-{seq}");
    let title = task_title(request.title.as_deref(), request.role, prompt_body);
    create_child_session(
        host,
        &child_session_id,
        &title,
        &request.parent_session_id,
    )
    .await?;
    crate::host::narrow(host, &request.parent_session_id, &child_session_id).await?;
    if request.isolation == WorkspaceIsolation::Sandbox {
        store::bind_self_workspace_root(host, &child_session_id).await?;
    } else {
        store::bind_workspace_root(host, &child_session_id, &request.parent_session_id).await?;
    }
    let (worktree_path, worktree_branch) = bind_child_context(
        host,
        &request,
        runtime_id.as_deref(),
        &task_id,
        &child_session_id,
    )
    .await?;
    let now = host.now_ms();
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
        runtime_id,
        isolation: request.isolation,
        worktree_path,
        worktree_branch,
        delivered: false,
        started_at_ms: (now > 0).then_some(now),
        finished_at_ms: None,
        created_seq: seq,
        updated_seq: seq,
    })
}

fn validate_task_prompt(task: &str) -> Result<&str, HostError> {
    let prompt_body = task.trim();
    if prompt_body.is_empty() {
        return Err(HostError::new("invalid_task", "task must not be empty"));
    }
    Ok(prompt_body)
}

async fn validate_depth<H: Host>(host: &H, parent_session_id: &str) -> Result<u32, HostError> {
    let depth = store::depth_for_parent(host, parent_session_id).await?;
    if depth > MAX_DEPTH {
        return Err(HostError::new(
            "max_depth_exceeded",
            format!("delegation depth {depth} exceeds maximum {MAX_DEPTH}"),
        ));
    }
    Ok(depth)
}

async fn resolve_delegated_target<H: Host>(
    host: &H,
    request: &DelegateTaskReq,
) -> Result<(runtime::ResolvedTarget, Option<String>), HostError> {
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
    let runtime_id = runtime::resolve_runtime_id(
        host,
        Some(&request.parent_session_id),
        request.runtime_id.as_deref(),
    )
    .await?;
    runtime::validate_isolation(request.isolation, runtime_id.as_deref())?;
    Ok((resolved, runtime_id))
}

async fn bind_child_context<H: Host>(
    host: &H,
    request: &DelegateTaskReq,
    runtime_id: Option<&str>,
    task_id: &str,
    child_session_id: &str,
) -> Result<(Option<String>, Option<String>), HostError> {
    let parent = &request.parent_session_id;
    runtime::bind_project(host, Some(parent), child_session_id, None).await;
    runtime::bind_runtime_id(host, child_session_id, runtime_id).await;
    match request.isolation {
        WorkspaceIsolation::Shared => Ok((None, None)),
        WorkspaceIsolation::Sandbox => {
            runtime::bootstrap_sandbox_workspace(host, parent, child_session_id)
                .await
                .map(|()| (None, None))
        }
        WorkspaceIsolation::Worktree => {
            runtime::create_worktree(host, parent, task_id, child_session_id, runtime_id)
                .await
                .map(|(path, branch)| (Some(path), Some(branch)))
        }
    }
}

pub(crate) async fn execute_task<H: Host>(
    host: &H,
    task_id: &str,
) -> Result<DelegatedTask, HostError> {
    let task = load_required(host, task_id).await?;
    if task.work_state != WorkState::Working
        || !matches!(
            runtime::try_is_session_running(host, &task.child_session_id).await,
            Ok(false)
        )
    {
        return Ok(task);
    }
    let turn = leases::turn(host, task_id).await?;
    let cp = runtime::try_checkpoint(host, &task.child_session_id)
        .await?
        .filter(|cp| !matches!(cp.phase, LoopPhase::Idle));
    let kind = if turn.prior_result.is_some() {
        leases::Kind::Followup
    } else {
        leases::Kind::Initial
    };
    if !leases::acquire_exec_claim(host, &task, kind, turn.baseline_turn_id).await? {
        return Ok(task);
    }
    if let Some(cp) = cp {
        if cp.turn_id <= turn.baseline_turn_id
            || matches!(cp.phase, LoopPhase::PendingApproval { .. })
        {
            return Ok(task);
        }
        if matches!(
            cp.phase,
            LoopPhase::Completed { .. } | LoopPhase::Failed { .. }
        ) {
            return settle_task(host, task_id, Completion::checkpoint(cp), true).await;
        }
        let outcome = runtime::resume_session_turn(host, &task.child_session_id).await;
        return finish_task(host, task, outcome).await;
    }
    if turn.prior_result.is_some() {
        return Ok(task);
    }
    run_initial(host, task).await
}

async fn run_initial(host: &impl Host, task: DelegatedTask) -> Result<DelegatedTask, HostError> {
    let resolved = match runtime::resolve_target(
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
        Ok(resolved) => resolved,
        Err(error) => return finish_task(host, task, Err(error)).await,
    };
    let prompt = format_subagent_prompt(&task);

    let source = runtime::TurnSource {
        channel_notice: None,
        automation: None,
        agent: threads::agent_source(host, Some(&task.parent_session_id), &task.child_session_id)
            .await,
    };
    let outcome =
        runtime::run_session_turn(host, &task.child_session_id, prompt, resolved, source).await;
    finish_task(host, task, outcome).await
}

async fn finish_task(
    host: &impl Host,
    task: DelegatedTask,
    outcome: Result<nacho_contracts::agent::TurnRes, HostError>,
) -> Result<DelegatedTask, HostError> {
    let input = match outcome {
        Ok(turn) => Completion::response(host, &turn).await,
        Err(error) if threads::is_busy_error(&error) => return Ok(task),
        Err(error) => return settlement::failed_dispatch(host, &task, &error).await,
    };
    settle_task(host, &task.task_id, input, true).await
}

pub(crate) async fn on_session_done<H: Host>(host: &H, session_id: &str) {
    schedule_wakeups(host, session_id, 0);
}

fn schedule_wakeups(host: &impl Host, session_id: &str, attempt: u8) {
    if !host.can_spawn() || attempt > MAX_BUSY_WAKE_ATTEMPTS {
        return;
    }
    let delay = if attempt == 0 {
        RETRY_WAKE_DELAY_MS
    } else {
        BUSY_WAKE_DELAY_MS
    };
    let _ = host.spawn_call(
        services::ORCHESTRATION.to_owned(),
        "_retry_pending_wakeups".to_owned(),
        json!({
            "parent_session_id": session_id,
            "delay_ms": delay,
            "attempt": attempt,
        }),
    );
}

pub(crate) async fn retry_pending_wakeups<H: Host>(host: &H, request: RetryPendingWakeupsReq) {
    if request.delay_ms > 0 {
        host.sleep_ms(request.delay_ms).await;
    }
    let id = &request.parent_session_id;
    if matches!(
        try_wake_parent_attempt(host, id).await,
        Wake::Running | Wake::Busy
    ) {
        schedule_wakeups(host, id, request.attempt.saturating_add(1));
        return;
    }
    if !mailbox::wake_pending(host, id).await.unwrap_or(false) {
        return;
    }
    let wake = ExecuteThreadTurnReq {
        thread_id: id.clone(),
        mailbox_wake: true,
        ..Default::default()
    };
    let _ = threads::execute_thread_turn(host, wake).await;
    if mailbox::wake_pending(host, id).await.unwrap_or(false)
        && !runtime::session_waiting_approval(host, id).await
    {
        schedule_wakeups(host, id, request.attempt.saturating_add(1));
    }
}

async fn notify_parent_of_settled(host: &impl Host, task: &DelegatedTask, wake: bool) {
    if !matches!(
        task.work_state,
        WorkState::ResultAvailable | WorkState::Failed
    ) {
        return;
    }
    let _ = store::enqueue_pending_wakeup(
        host,
        &task.parent_session_id,
        &task.task_id,
        task.updated_seq,
    )
    .await;
    timers::wake(host, &task.parent_session_id, 0).await;
    timers::reconcile(host).await;
    if wake {
        timers::spawn(host, &task.parent_session_id);
    }
}

enum Wake {
    Delivered,
    Running,
    Busy,
    Deferred,
}

pub(crate) async fn try_wake_parent(host: &impl Host, parent_session_id: &str) {
    let outcome = try_wake_parent_attempt(host, parent_session_id).await;
    if matches!(outcome, Wake::Busy) {
        schedule_wakeups(host, parent_session_id, 1);
    }
}

async fn try_wake_parent_attempt(host: &impl Host, parent_session_id: &str) -> Wake {
    recovery::children(host, parent_session_id).await;
    let Ok(entries) = store::load_pending_wakeups(host, parent_session_id).await else {
        return Wake::Deferred;
    };
    if entries.is_empty() || runtime::session_waiting_approval(host, parent_session_id).await {
        return Wake::Deferred;
    }
    if runtime::is_session_running(host, parent_session_id).await {
        return Wake::Running;
    }
    #[cfg(target_os = "wasi")]
    let guard = nacho_sdk::ephemeral::Ephemeral("orchestration_waking")
        .claim(parent_session_id, true)
        .ok()
        .flatten();
    #[cfg(not(target_os = "wasi"))]
    let guard = WakeGuard::try_acquire(parent_session_id);
    let Some(_guard) = guard else {
        return Wake::Busy;
    };
    let prepared = prepare_wakeup_tasks(host, parent_session_id, &entries).await;
    if prepared.is_empty() {
        prune_stale_pending(host, parent_session_id, &entries).await;
        return Wake::Deferred;
    }
    let remaining = store::active_children_of(host, parent_session_id)
        .await
        .unwrap_or(0);
    let message = format_completion_notice(&prepared, remaining);
    let claimed = reminders::reserve_for_wake(host, &entries, &prepared).await;
    let request = ExecuteThreadTurnReq {
        thread_id: parent_session_id.to_owned(),
        message,
        caller_session_id: Some(parent_session_id.to_owned()),
        ..Default::default()
    };
    dispatch_parent_wakeup(host, parent_session_id, &prepared, claimed, request).await
}

async fn dispatch_parent_wakeup(
    host: &impl Host,
    parent_session_id: &str,
    prepared: &[DelegatedTask],
    claimed: Vec<&store::PendingWakeup>,
    request: ExecuteThreadTurnReq,
) -> Wake {
    let outcome = async {
        threads::validate_thread_turn(host, &request).await?;
        threads::execute_thread_turn(host, request).await
    }
    .await;
    if let Err(error) = outcome {
        for entry in claimed {
            store::set_reminded(host, entry, false).await;
        }
        timers::wake(host, parent_session_id, 0).await;
        return if threads::is_busy_error(&error) {
            Wake::Busy
        } else {
            Wake::Deferred
        };
    }
    finalize_delivery(host, parent_session_id, prepared).await;
    Wake::Delivered
}

async fn prepare_wakeup_tasks<H: Host>(
    host: &H,
    parent_session_id: &str,
    entries: &[store::PendingWakeup],
) -> Vec<DelegatedTask> {
    let mut by_id: BTreeMap<String, DelegatedTask> = BTreeMap::new();
    for entry in entries {
        let Ok(Some(task)) = store::load_task(host, &entry.task_id).await else {
            continue;
        };
        if task.parent_session_id != parent_session_id
            || task.updated_seq != entry.updated_seq
            || task.delivered
            || !matches!(
                task.work_state,
                WorkState::ResultAvailable | WorkState::Failed
            )
        {
            continue;
        }
        by_id.insert(task.task_id.clone(), task);
    }
    by_id.into_values().collect()
}

async fn prune_stale_pending<H: Host>(
    host: &H,
    parent_session_id: &str,
    entries: &[store::PendingWakeup],
) {
    let mut removable = Vec::new();
    for entry in entries {
        let Ok(task) = store::load_task(host, &entry.task_id).await else {
            continue;
        };
        let Some(task) = task else {
            removable.push((entry.task_id.clone(), entry.updated_seq));
            continue;
        };
        if task.delivered
            || task.updated_seq != entry.updated_seq
            || store::is_active(task.work_state)
        {
            removable.push((entry.task_id.clone(), entry.updated_seq));
        }
    }
    if !removable.is_empty() {
        let _ = store::remove_pending_wakeups(host, parent_session_id, &removable).await;
    }
}

async fn finalize_delivery<H: Host>(
    host: &H,
    parent_session_id: &str,
    delivered: &[DelegatedTask],
) -> Vec<DelegatedTask> {
    let mut remove_keys = Vec::new();
    let mut committed = Vec::new();
    for item in delivered {
        if store::mark_delivered(host, item).await.unwrap_or(false) {
            remove_keys.push((item.task_id.clone(), item.updated_seq));
            committed.push(item.clone());
        }
    }
    if !remove_keys.is_empty() {
        let _ = store::remove_pending_wakeups(host, parent_session_id, &remove_keys).await;
    }
    committed
}

pub(crate) async fn acknowledge_result(host: &impl Host, caller: &str, task: &DelegatedTask) {
    if task.parent_session_id == caller && !task.delivered && !store::is_active(task.work_state) {
        let _ = finalize_delivery(host, caller, std::slice::from_ref(task)).await;
    }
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

fn apply_phase(task: &mut DelegatedTask, phase: &LoopPhase, active_children: usize) -> bool {
    match phase {
        LoopPhase::Failed { error } => {
            task.work_state = WorkState::Failed;
            task.summary = None;
            task.error = Some(error.clone());
            true
        }
        LoopPhase::Completed { answer } => {
            task.summary = (!answer.trim().is_empty()).then(|| answer.clone());
            task.error = None;
            task.work_state = if active_children > 0 {
                WorkState::WaitingForChildren
            } else {
                WorkState::ResultAvailable
            };
            true
        }
        _ => false,
    }
}

async fn mark_finished<H: Host>(host: &H, task: &mut DelegatedTask) {
    if !matches!(
        task.work_state,
        WorkState::ResultAvailable | WorkState::Failed | WorkState::Cancelled
    ) {
        return;
    }
    let now = host.now_ms();
    if now > 0 && task.finished_at_ms.is_none() {
        task.finished_at_ms = Some(now);
    }
    runtime::cleanup_sandbox(host, task.isolation, &task.child_session_id).await;
}

pub(crate) async fn task_status<H: Host>(
    host: &H,
    request: TaskStatusReq,
    reader: Option<&str>,
) -> Result<TaskStatusRes, HostError> {
    let mut task = match recovery::reconcile_task(host, &request.task_id).await {
        Err(error) if error.code == "task_not_found" => {
            let child = store::find_by_child_session(host, &request.task_id)
                .await?
                .ok_or(error)?;
            recovery::reconcile_task(host, &child.task_id).await?
        }
        result => result?,
    };
    if let Some(caller) = reader {
        crate::threads::visible_for(host, caller, &task.child_session_id, "orchestration.read")
            .await?;
    }
    recovery::children(host, &task.child_session_id).await;
    let active_children = store::active_children_of(host, &task.child_session_id).await?;
    if task.work_state == WorkState::WaitingForChildren && active_children == 0 {
        task = recovery::reconcile_task(host, &task.task_id).await?;
    }
    if let Some(reader) = reader {
        acknowledge_result(host, reader, &task).await;
    }
    Ok(TaskStatusRes {
        summary_truncated: crate::limits::cap_summary(
            &mut task.summary,
            request.full,
            request.max_chars,
        ),
        task,
        active_children,
    })
}

pub(crate) async fn authorize_cancel(
    host: &impl Host,
    caller: &str,
    id: &str,
) -> Result<(), HostError> {
    let task = load_required(host, id).await?;
    crate::threads::visible_for(
        host,
        caller,
        &task.child_session_id,
        "orchestration.delegate",
    )
    .await
}
pub(crate) async fn task_cancel<H: Host>(
    host: &H,
    request: TaskCancelReq,
) -> Result<TaskCancelRes, HostError> {
    let Some(mut task) = store::load_task(host, &request.task_id).await? else {
        return cancel_projected_task(host, &request).await;
    };
    let descendants = store::descendants_of(host, &task.task_id).await?;
    let mut cancelled_descendants = 0_usize;
    for mut desc in descendants {
        if store::is_active(desc.work_state) {
            cancel_task_record(host, &mut desc, request.reason.as_deref()).await;
            cancelled_descendants += 1;
        }
    }
    if store::is_active(task.work_state) {
        cancel_task_record(host, &mut task, request.reason.as_deref()).await;
        let _ = store::enqueue_pending_wakeup(
            host,
            &task.parent_session_id,
            &task.task_id,
            task.updated_seq,
        )
        .await;
    }
    Ok(TaskCancelRes {
        task,
        cancelled_descendants,
    })
}

async fn cancel_projected_task<H: Host>(
    host: &H,
    request: &TaskCancelReq,
) -> Result<TaskCancelRes, HostError> {
    let Some(view) = store::load_projected_view(host, &request.task_id).await? else {
        return Err(HostError::new(
            "task_not_found",
            format!("delegated task {} not found", request.task_id),
        ));
    };
    let descendants = store::projected_descendants_of(host, &view).await?;
    let mut cancelled_descendants = 0_usize;
    for desc in descendants {
        if store::is_active(desc.work_state) {
            runtime::cancel_session_turn(host, &desc.child_session_id).await;
            cancelled_descendants += 1;
        }
    }
    let active = store::is_active(view.work_state);
    if active {
        runtime::cancel_session_turn(host, &view.child_session_id).await;
    }
    let task = delegated_task_from_view(&view, active, request.reason.as_deref());
    Ok(TaskCancelRes {
        task,
        cancelled_descendants,
    })
}

fn delegated_task_from_view(
    view: &TaskView,
    cancelled: bool,
    reason: Option<&str>,
) -> DelegatedTask {
    DelegatedTask {
        task_id: view.task_id.clone(),
        parent_session_id: view.parent_session_id.clone(),
        child_session_id: view.child_session_id.clone(),
        title: view.title.clone(),
        role: TaskRole::General,
        task: String::new(),
        depth: 1,
        work_state: if cancelled {
            WorkState::Cancelled
        } else {
            view.work_state
        },
        summary: view.summary.clone(),
        error: if cancelled {
            reason
                .map(str::to_owned)
                .or_else(|| Some("Cancelled.".to_owned()))
        } else {
            view.error.clone()
        },
        provider_id: view.provider_id.clone(),
        model: view.model.clone(),
        reasoning_effort: None,
        permission_mode: None,
        runtime_id: None,
        isolation: WorkspaceIsolation::Shared,
        worktree_path: None,
        worktree_branch: None,
        delivered: false,
        started_at_ms: view.started_at_ms,
        finished_at_ms: view.finished_at_ms,
        created_seq: view.created_seq,
        updated_seq: view.revision,
    }
}

async fn cancel_task_record<H: Host>(host: &H, task: &mut DelegatedTask, reason: Option<&str>) {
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
    task.error = reason
        .map(str::to_owned)
        .or_else(|| Some("Cancelled.".to_owned()));
    mark_finished(host, task).await;
    task.updated_seq = store::next_seq(host).await.unwrap_or(task.updated_seq);
    let _ = store::save_task(host, task).await;
    leases::clear(host, task).await;
    emit_updated(host, task).await;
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

pub(crate) async fn list_task_views<H: Host>(
    host: &H,
    request: ListTaskViewsReq,
) -> Result<ListTaskViewsRes, HostError> {
    let mut local = store::list_tasks(host).await?;
    for task in &mut local {
        recovery::read(host, task).await;
    }
    let projected = store::list_projected_views(host).await?;
    let mut merged: BTreeMap<String, TaskView> = BTreeMap::new();
    for task in &local {
        merge_view(&mut merged, task_view(task));
    }
    for view in projected {
        merge_view(&mut merged, view);
    }
    let mut tasks: Vec<TaskView> = merged.into_values().collect();
    if let Some(parent) = non_empty_filter(request.parent_session_id.as_deref()) {
        tasks.retain(|view| view.parent_session_id == parent);
    }
    if let Some(root) = non_empty_filter(request.root_session_id.as_deref()) {
        let filtered = filter_views_by_root(host, &tasks, root).await;
        tasks = filtered;
    }
    tasks.sort_by(|left, right| creation_key(left).cmp(&creation_key(right)));
    Ok(ListTaskViewsRes { tasks })
}

fn non_empty_filter(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn merge_view(merged: &mut BTreeMap<String, TaskView>, view: TaskView) {
    match merged.get(&view.task_id) {
        Some(existing) if existing.revision >= view.revision => {}
        _ => {
            merged.insert(view.task_id.clone(), view);
        }
    }
}

async fn filter_views_by_root<H: Host>(
    host: &H,
    tasks: &[TaskView],
    root_session_id: &str,
) -> Vec<TaskView> {
    let parents: BTreeMap<&str, &str> = tasks
        .iter()
        .map(|view| {
            (
                view.child_session_id.as_str(),
                view.parent_session_id.as_str(),
            )
        })
        .collect();
    let mut filtered = Vec::new();
    for view in tasks {
        let mut ancestor = view.parent_session_id.as_str();
        for _ in 0..8 {
            if ancestor == root_session_id {
                break;
            }
            let Some(next) = parents.get(ancestor).copied() else {
                break;
            };
            if next == ancestor {
                break;
            }
            ancestor = next;
        }
        let root = if ancestor == root_session_id {
            root_session_id.to_owned()
        } else {
            store::resolve_workspace_root(host, ancestor)
                .await
                .unwrap_or_else(|_| ancestor.to_owned())
        };
        if root == root_session_id {
            filtered.push(view.clone());
        }
    }
    filtered
}

pub(crate) async fn recover_pending<H: Host>(host: &H) -> Result<Value, HostError> {
    let respawned = reconcile_pending(host).await?;
    let mut wakeups_retried = 0;
    for parent in store::list_pending_parents(host).await? {
        if timers::spawn(host, &parent) {
            wakeups_retried += 1
        }
    }
    Ok(json!({"respawned":respawned,"wakeups_retried":wakeups_retried}))
}

async fn reconcile_pending(host: &impl Host) -> Result<usize, HostError> {
    let mut respawned = 0;
    let mut active = false;
    for task in store::list_tasks(host).await? {
        let Ok((updated, spawned)) = recovery::reconcile(host, &task.task_id).await else {
            active = true;
            continue;
        };
        if store::is_active(updated.work_state)
            || (!updated.delivered && updated.work_state != WorkState::Cancelled)
        {
            active = true
        }
        respawned += usize::from(spawned);
        if updated.work_state != WorkState::Cancelled
            && mailbox::recover(host, &updated.child_session_id).await?
        {
            active = true
        }
    }
    if active {
        timers::reconcile(host).await;
    }
    Ok(respawned)
}

async fn load_required<H: Host>(host: &H, task_id: &str) -> Result<DelegatedTask, HostError> {
    store::load_task(host, task_id).await?.ok_or_else(|| {
        HostError::new(
            "task_not_found",
            format!("delegated task {task_id} not found"),
        )
    })
}

async fn create_child_session<H: Host>(
    host: &H,
    id: &str,
    title: &str,
    parent_session_id: &str,
) -> Result<SessionMeta, HostError> {
    let req = CreateChildSessionReq {
        zone_id: None,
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
    let snippet: String = task
        .lines()
        .next()
        .unwrap_or(task)
        .chars()
        .take(42)
        .collect();
    format!("[{}] {}", role_label(role), snippet.trim())
}

fn format_subagent_prompt(task: &DelegatedTask) -> String {
    let isolation_note = match task.worktree_path.as_deref() {
        _ if task.isolation == WorkspaceIsolation::Sandbox =>
            "\nWorkspace: isolated clean-clone sandbox. Push a branch, use attach_file, or give the parent a path to pull with transfer_thread_file.".to_owned(),
        Some(path) => format!("\nWorkspace: isolated Git worktree at {path}"),
        None => String::new(),
    };
    format!(
        "[Delegated Subagent · Role: {}]{}\n\
         Complete this task directly using the available tools. Do not delegate further unless \
         explicitly required. End with a concise summary of findings, changes, and verification.\n\n\
         Task:\n{}",
        role_label(task.role),
        isolation_note,
        task.task
    )
}

pub(crate) async fn sync_task_on_turn_start(
    host: &impl Host,
    session_id: &str,
) -> Result<Option<u64>, HostError> {
    let Some(task) = store::find_by_child_session(host, session_id).await? else {
        return Ok(None);
    };
    let Some(seq) = recovery::start(host, task).await? else {
        return Err(turn_busy_error(session_id));
    };
    Ok(Some(seq))
}

pub(crate) async fn followup_task_busy<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<bool, HostError> {
    recovery::reconcile_by_child_session(host, session_id, false).await;
    let Some(task) = store::find_by_child_session(host, session_id).await? else {
        return Ok(false);
    };
    if task.work_state == WorkState::Cancelled {
        return Err(HostError::new(
            "thread_cancelled",
            format!("thread {session_id} is cancelled and cannot accept follow-up messages"),
        ));
    }
    Ok(task.work_state == WorkState::Working || leases::leased(host, &task.task_id).await?)
}

pub(crate) fn turn_busy_error(session_id: &str) -> HostError {
    HostError::new(
        "turn_busy",
        format!("Thread {session_id} is already running a turn."),
    )
}

pub(crate) async fn take_child_result(
    host: &impl Host,
    parent: &str,
    child: &str,
) -> Option<String> {
    let task = store::find_by_child_session(host, child).await.ok()??;
    if task.parent_session_id != parent {
        return None;
    }
    let summary = match task.work_state {
        WorkState::ResultAvailable => task.summary.clone()?,
        WorkState::Failed => format!("Subagent failed: {}", task.error.as_deref()?),
        WorkState::Cancelled => "Subagent cancelled.".to_owned(),
        _ => return None,
    };
    acknowledge_result(host, parent, &task).await;
    Some(summary)
}

pub(crate) async fn sync_task_on_turn_done(
    host: &impl Host,
    session_id: &str,
    turn: &nacho_contracts::agent::TurnRes,
) {
    if let Ok(Some(task)) = store::find_by_child_session(host, session_id).await {
        let _ = settle_task(
            host,
            &task.task_id,
            Completion::response(host, turn).await,
            true,
        )
        .await;
    }
}

pub(crate) async fn sync_task_on_turn_error(
    host: &impl Host,
    session_id: &str,
    error: &HostError,
    revision: Option<u64>,
) {
    if let Ok(Some(task)) = store::find_by_child_session(host, session_id).await
        && task.work_state == WorkState::Working
        && revision == Some(task.updated_seq)
    {
        let _ = settlement::failed_dispatch(host, &task, error).await;
    }
}

pub(crate) async fn sync_task_on_session_done(host: &impl Host, session_id: &str, payload: &Value) {
    if let Ok(Some(task)) = store::find_by_child_session(host, session_id).await
        && let Some(input) = settlement::event(host, session_id, payload).await
    {
        let _ = settle_task(host, &task.task_id, input, true).await;
    }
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

fn creation_key(task: &TaskView) -> (bool, u64, u64, &str) {
    (
        task.created_seq == 0,
        task.created_seq,
        task.started_at_ms.unwrap_or(u64::MAX),
        task.task_id.as_str(),
    )
}

pub(crate) fn task_view(task: &DelegatedTask) -> TaskView {
    TaskView {
        task_id: task.task_id.clone(),
        parent_session_id: task.parent_session_id.clone(),
        child_session_id: task.child_session_id.clone(),
        title: task.title.clone(),
        work_state: task.work_state,
        provider_id: task.provider_id.clone(),
        model: task.model.clone(),
        reasoning_effort: task.reasoning_effort,
        summary: sanitize_excerpt(task.summary.as_deref()),
        error: sanitize_excerpt(task.error.as_deref()),
        started_at_ms: task.started_at_ms,
        finished_at_ms: task.finished_at_ms,
        created_seq: task.created_seq,
        revision: task.updated_seq,
        context: TaskContext {
            task: sanitize_excerpt(Some(&task.task)),
            ..TaskContext::from(task)
        },
    }
}

fn sanitize_excerpt(value: Option<&str>) -> Option<String> {
    let raw = value?;
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let total = collapsed.chars().count();
    let truncated: String = collapsed.chars().take(MAX_EXCERPT_CHARS).collect();
    if total > MAX_EXCERPT_CHARS {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

pub(crate) async fn ingest_session_event<H: Host>(host: &H, event: &Value) {
    if event.get("kind").and_then(Value::as_str) != Some("delegated_task_updated") {
        return;
    }
    let Some(payload) = event.get("payload") else {
        return;
    };
    let Ok(view) = serde_json::from_value::<TaskView>(payload.clone()) else {
        return;
    };
    let _ = store::project_task_view(host, &view).await;
}

async fn emit_updated<H: Host>(host: &H, task: &DelegatedTask) {
    let view = task_view(task);
    let payload = encode(&view).unwrap_or(Value::Null);
    let append = AppendEventReq {
        session_id: task.parent_session_id.clone(),
        kind: "delegated_task_updated".to_owned(),
        payload: payload.clone(),
    };
    let _ = call_void(host, services::SESSION, "append_event", &append).await;
    let _ = host
        .emit(topics::ORCHESTRATION_UPDATED, payload.clone())
        .await;
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}
