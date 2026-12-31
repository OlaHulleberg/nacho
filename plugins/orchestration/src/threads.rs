use nacho_contracts::agent::{AgentSource, TurnRes};
use nacho_contracts::llm::{PermissionMode, ReasoningEffort};
use nacho_contracts::orchestration::{
    LaunchThreadReq, LaunchThreadRes, ReadThreadReq, ReadThreadRes, SendThreadReq, SendThreadRes,
    SetThreadArchivedReq, SetThreadArchivedRes, ThreadActivity, ThreadSendMode, WaitThreadReq,
    WaitThreadRes,
};
use nacho_contracts::session::{
    CreateSessionReq, GetSessionReq, GetSessionRes, ListSessionsRes, SessionMeta, SetArchivedReq,
};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, encode};
use crate::limits;
use crate::mailbox;
pub(crate) use crate::peer::{
    ListThreadsReq, ListThreadsRes, PeerLaunchReq, PeerSendReq, ThreadEntry,
};
use crate::runtime::{self, TargetSpec};
use crate::store;
use crate::tasks;

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;
const POLL_INTERVAL_MS: u64 = 50;

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct ExecuteThreadTurnReq {
    pub channel_notice: Option<nacho_contracts::channels::ChannelNoticeSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<nacho_contracts::agent::AutomationSource>,
    pub thread_id: String,
    pub message: String,
    #[serde(default)]
    pub mailbox_wake: bool,
    #[serde(default)]
    pub caller_session_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
}

fn new_thread_id() -> Result<String, HostError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| HostError::new("random_id", error.to_string()))?;
    Ok(format!("thread-{:032x}", u128::from_be_bytes(bytes)))
}

fn has_explicit_target(request: &LaunchThreadReq) -> bool {
    request
        .provider_id
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || request
            .model
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        || request.reasoning_effort.is_some()
        || request.permission_mode.is_some()
}

async fn resolve_launch_target<H: Host>(
    host: &H,
    request: &LaunchThreadReq,
    require_ready: bool,
) -> Result<Option<runtime::ResolvedTarget>, HostError> {
    let spec = TargetSpec {
        provider_id: request.provider_id.as_deref(),
        model: request.model.as_deref(),
        reasoning_effort: request.reasoning_effort,
        permission_mode: request.permission_mode,
    };
    let result = runtime::resolve_target(host, request.caller_session_id.as_deref(), spec).await;
    if require_ready || has_explicit_target(request) {
        result.map(Some)
    } else {
        Ok(result.ok())
    }
}

async fn resolved_project_id<H: Host>(
    host: &H,
    caller_session_id: Option<&str>,
    explicit_project_id: Option<&str>,
) -> Option<String> {
    if let Some(id) = explicit_project_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        return Some(id.to_owned());
    }
    runtime::parent_project_id(host, caller_session_id).await
}

struct LaunchPlan {
    id: String,
    title: String,
    runtime_id: Option<String>,
    message: Option<String>,
}

pub(crate) async fn launch_thread<H: Host>(
    host: &H,
    mut request: LaunchThreadReq,
) -> Result<LaunchThreadRes, HostError> {
    let caller = match request.caller_session_id.as_deref() {
        Some(id) => zone(host, id).await?,
        None => "root".into(),
    };
    let target = request.zone_id.get_or_insert_with(|| caller.clone());
    if let Some(id) = request.caller_session_id.as_deref() {
        authorize_zone(host, id, target, "orchestration.launch").await?;
    }
    let title = request.title.trim().to_owned();
    if title.is_empty() {
        return Err(HostError::new("invalid_title", "title must not be empty"));
    }
    let runtime_id = runtime::resolve_runtime_id(
        host,
        request.caller_session_id.as_deref(),
        request.runtime_id.as_deref(),
    )
    .await?;
    let project = resolved_project_id(
        host,
        request.caller_session_id.as_deref(),
        request.project_id.as_deref(),
    )
    .await;
    check_launch(host, target, runtime_id.as_deref(), project.as_deref()).await?;
    let message = request
        .message
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    let plan = LaunchPlan {
        id: new_thread_id()?,
        title,
        runtime_id,
        message,
    };
    let caller = request.caller_session_id.clone();
    let launched = if host.has_peer_threads() {
        launch_peer_thread(host, request, plan).await?
    } else {
        launch_local_thread(host, request, plan).await?
    };
    if let Some(caller) = caller.filter(|id| !id.is_empty()) {
        crate::transfer::record_launch(host, &caller, &launched.session).await?;
    }
    Ok(launched)
}

async fn launch_peer_thread<H: Host>(
    host: &H,
    request: LaunchThreadReq,
    plan: LaunchPlan,
) -> Result<LaunchThreadRes, HostError> {
    let resolved = resolve_launch_target(host, &request, plan.message.is_some()).await?;
    let project_id = resolved_project_id(
        host,
        request.caller_session_id.as_deref(),
        request.project_id.as_deref(),
    )
    .await;
    let peer_req = PeerLaunchReq {
        zone_id: request.zone_id,
        agent: agent_source(host, request.caller_session_id.as_deref(), &plan.id).await,
        thread_id: plan.id,
        title: plan.title,
        caller_session_id: request.caller_session_id,
        project_id,
        runtime_id: plan.runtime_id,
        message: plan.message,
        provider_id: resolved.as_ref().map(|item| item.provider_id.clone()),
        context_window: resolved.as_ref().and_then(|item| item.context_window),
        model_config: resolved.map(|item| item.config),
    };
    if let Some(result) = host.peer_launch_thread(peer_req).await {
        let launched = result?;
        let _ = host
            .emit(
                topics::UI_UPDATED,
                json!({ "session_id": &launched.session.id }),
            )
            .await;
        return Ok(launched);
    }
    Err(HostError::new(
        "peer_unavailable",
        "Peer thread backend did not handle launch_thread",
    ))
}

async fn launch_local_thread<H: Host>(
    host: &H,
    request: LaunchThreadReq,
    plan: LaunchPlan,
) -> Result<LaunchThreadRes, HostError> {
    let resolved = resolve_launch_target(host, &request, plan.message.is_some()).await?;
    if plan.message.is_some() {
        host.require_spawn()?;
    }
    let create = CreateSessionReq {
        zone_id: request.zone_id,
        id: plan.id.clone(),
        title: plan.title,
    };
    let session: SessionMeta =
        call_json(host, services::SESSION, "create_session", &create).await?;
    if let Some(parent) = request.caller_session_id.as_deref() {
        crate::host::narrow(host, parent, &plan.id).await?;
    }
    runtime::bind_project(
        host,
        request.caller_session_id.as_deref(),
        &plan.id,
        request.project_id.as_deref(),
    )
    .await;
    runtime::bind_runtime_id(host, &plan.id, plan.runtime_id.as_deref()).await;
    if let Some(ref target) = resolved {
        runtime::save_thread_model(host, &plan.id, target).await;
    }
    let _ = host
        .emit(topics::UI_UPDATED, json!({ "session_id": &plan.id }))
        .await;
    let Some(message) = plan.message else {
        return Ok(LaunchThreadRes {
            session,
            started: false,
            summary: None,
        });
    };
    let turn_req = ExecuteThreadTurnReq {
        channel_notice: None,
        automation: None,
        mailbox_wake: false,
        thread_id: plan.id,
        message,
        caller_session_id: request.caller_session_id,
        provider_id: request.provider_id,
        model: request.model,
        reasoning_effort: request.reasoning_effort,
        permission_mode: request.permission_mode,
    };
    dispatch_thread_message(host, turn_req)?;
    Ok(LaunchThreadRes {
        session,
        started: true,
        summary: None,
    })
}

pub(crate) async fn validate_thread_turn<H: Host>(
    host: &H,
    request: &ExecuteThreadTurnReq,
) -> Result<(), HostError> {
    resolve_thread_model(host, request).await.map(|_| ())
}

pub(crate) async fn execute_thread_turn<H: Host>(
    host: &H,
    mut request: ExecuteThreadTurnReq,
) -> Result<Option<String>, HostError> {
    if !request.mailbox_wake {
        return run_thread_turn(host, request).await;
    }
    let id = request.thread_id.clone();
    if runtime::is_session_running(host, &id).await
        || runtime::session_waiting_approval(host, &id).await
        || tasks::followup_task_busy(host, &id).await?
    {
        return Ok(None);
    }
    let Some(prompt) = mailbox::claim_wake(host, &id).await? else {
        return Ok(None);
    };
    request.message = mailbox::prompt(&prompt);
    request.channel_notice = Some(prompt);
    let outcome = run_thread_turn(host, request).await;
    if outcome.as_ref().is_err_and(is_busy_error) {
        mailbox::rearm_wake(host, &id).await?;
        return Ok(None);
    }
    if outcome.is_ok() {
        mailbox::complete(host, &id).await?;
    }
    outcome
}

async fn run_thread_turn<H: Host>(
    host: &H,
    request: ExecuteThreadTurnReq,
) -> Result<Option<String>, HostError> {
    let resolved = resolve_thread_model(host, &request).await?;
    let revision = tasks::sync_task_on_turn_start(host, &request.thread_id).await?;
    let source = runtime::TurnSource {
        channel_notice: request.channel_notice,
        automation: request.automation,
        agent: agent_source(
            host,
            request.caller_session_id.as_deref(),
            &request.thread_id,
        )
        .await,
    };
    let outcome =
        runtime::run_session_turn(host, &request.thread_id, request.message, resolved, source)
            .await;
    let turn = settle_thread_turn(host, &request.thread_id, outcome, revision).await?;
    let _ = host
        .emit(
            topics::UI_UPDATED,
            json!({ "session_id": &request.thread_id }),
        )
        .await;
    Ok(turn_answer(host, &request.thread_id, &turn).await)
}

async fn settle_thread_turn<H: Host>(
    host: &H,
    thread_id: &str,
    outcome: Result<TurnRes, HostError>,
    revision: Option<u64>,
) -> Result<TurnRes, HostError> {
    match outcome {
        Ok(turn) => {
            tasks::sync_task_on_turn_done(host, thread_id, &turn).await;
            Ok(turn)
        }
        Err(error) => {
            if !is_busy_error(&error) {
                tasks::sync_task_on_turn_error(host, thread_id, &error, revision).await;
            }
            Err(error)
        }
    }
}

async fn turn_answer<H: Host>(host: &H, thread_id: &str, turn: &TurnRes) -> Option<String> {
    match &turn.phase {
        nacho_contracts::agent::LoopPhase::Completed { answer } if !answer.trim().is_empty() => {
            Some(answer.clone())
        }
        _ => runtime::latest_summary(host, thread_id).await,
    }
}

pub(crate) fn is_busy_error(error: &HostError) -> bool {
    error.code == "turn_busy"
        || error.code == "session_busy"
        || error.message.contains("turn_busy")
        || error.message.contains("session_busy")
        || error.message.contains("already running")
}

pub(crate) async fn list_threads<H: Host>(
    host: &H,
    request: ListThreadsReq,
) -> Result<ListThreadsRes, HostError> {
    if let Some(result) = host.peer_list_threads(request.clone()).await {
        return result;
    }
    let list: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &Value::Null).await?;
    let needle = request
        .query
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let limit = request
        .limit
        .unwrap_or(limits::LIST_THREADS_DEFAULT_LIMIT)
        .clamp(1, limits::LIST_THREADS_MAX_LIMIT);
    let mut threads = Vec::new();
    for session in list.sessions {
        if !request.include_subagents && session.is_subagent() {
            continue;
        }
        if let Some(ref query) = needle
            && !session.title.to_lowercase().contains(query)
            && !session.id.to_lowercase().contains(query)
        {
            continue;
        }
        let running = runtime::is_session_running(host, &session.id).await;
        threads.push(ThreadEntry { session, running });
        if threads.len() >= limit {
            break;
        }
    }
    Ok(ListThreadsRes { threads })
}

pub(crate) async fn read_thread<H: Host>(
    host: &H,
    request: ReadThreadReq,
) -> Result<ReadThreadRes, HostError> {
    let session_res: GetSessionRes = call_json(
        host,
        services::SESSION,
        "get_session",
        &GetSessionReq {
            id: request.thread_id.clone(),
        },
    )
    .await?;
    if session_res.session.is_none()
        && let Some(result) = host.peer_read_thread(request.clone()).await
    {
        return result;
    }
    tasks::recovery::reconcile_by_child_session(host, &request.thread_id, true).await;
    let (page, events) = limits::thread_page(&request, |query| async move {
        call_json(host, services::SESSION, "get_events", &query).await
    })
    .await?;
    let running = runtime::is_session_running(host, &request.thread_id).await;
    Ok(ReadThreadRes {
        session: session_res.session,
        page,
        events,
        running,
    })
}

pub(crate) async fn set_thread_archived<H: Host>(
    host: &H,
    request: SetThreadArchivedReq,
) -> Result<SetThreadArchivedRes, HostError> {
    let id = &request.thread_id;
    if id.is_empty() || id.trim() != id {
        return Err(HostError::new(
            "invalid_request",
            "Expected an exact thread_id",
        ));
    }
    let result = if let Some(session) = lookup_local_session(host, id).await? {
        set_local_archived(host, session, &request).await?
    } else if let Some(result) = host.peer_set_thread_archived(request.clone()).await {
        result?
    } else {
        return Err(HostError::new(
            "thread_not_found",
            format!("thread {id} not found"),
        ));
    };
    if result.thread_id != *id || result.archived != request.archived {
        return Err(HostError::new(
            "archive_conflict",
            format!("Could not update archive state for thread {id}"),
        ));
    }
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "state", "slot": "left_rail", "session_id": id }),
    )
    .await?;
    Ok(result)
}

async fn set_local_archived<H: Host>(
    host: &H,
    mut session: SessionMeta,
    request: &SetThreadArchivedReq,
) -> Result<SetThreadArchivedRes, HostError> {
    if session.id != request.thread_id || session.is_subagent() {
        return Err(HostError::new(
            "invalid_request",
            "Only top-level threads can be archived or restored",
        ));
    }
    if session.archived != request.archived {
        if request.archived && runtime::try_is_session_running(host, &session.id).await? {
            return Err(tasks::turn_busy_error(&session.id));
        }
        let change = SetArchivedReq {
            id: session.id,
            archived: request.archived,
        };
        session = call_json(host, services::SESSION, "set_archived", &change).await?;
    }
    Ok(SetThreadArchivedRes {
        thread_id: session.id,
        archived: session.archived,
    })
}

pub(crate) async fn send_to_thread<H: Host>(
    host: &H,
    request: SendThreadReq,
    caller_session_id: Option<String>,
) -> Result<SendThreadRes, HostError> {
    let body = request.message.trim().to_owned();
    if body.is_empty() {
        return Err(HostError::new(
            "invalid_message",
            "message must not be empty",
        ));
    }
    if caller_session_id.is_some() || request.mode != ThreadSendMode::Auto {
        return queue_dm(host, &request.thread_id, &body, caller_session_id).await;
    }
    let local = lookup_local_session(host, &request.thread_id).await?;
    if local.is_none() && host.has_peer_threads() {
        let fallback =
            runtime::resolve_target(host, caller_session_id.as_deref(), TargetSpec::default())
                .await
                .ok();
        let peer_req = PeerSendReq {
            agent: agent_source(host, caller_session_id.as_deref(), &request.thread_id).await,
            automation: request.automation,
            thread_id: request.thread_id,
            message: body,
            mode: request.mode,
            caller_session_id,
            fallback_context_window: fallback.as_ref().and_then(|item| item.context_window),
            fallback_model_config: fallback.map(|item| item.config),
        };
        if let Some(result) = host.peer_send_to_thread(peer_req).await {
            return result;
        }
        return Err(HostError::new(
            "peer_unavailable",
            "Peer thread backend did not handle send_to_thread",
        ));
    }
    if local.is_none() {
        return Err(HostError::new(
            "thread_not_found",
            format!("thread {} not found", request.thread_id),
        ));
    }
    send_to_local_thread(host, request, body, caller_session_id).await
}

async fn send_to_local_thread<H: Host>(
    host: &H,
    request: SendThreadReq,
    body: String,
    caller_session_id: Option<String>,
) -> Result<SendThreadRes, HostError> {
    let id = &request.thread_id;
    host.require_spawn()?;
    let response = SendThreadRes {
        thread_id: id.clone(),
        dispatched: true,
        summary: None,
    };
    let direct_input = caller_session_id.is_none()
        && request.mode == ThreadSendMode::Auto
        && !host.has_scheduled_turn(id)
        && !tasks::followup_task_busy(host, id).await?
        && !runtime::is_session_running(host, id).await
        && !runtime::session_waiting_approval(host, id).await;
    if !direct_input {
        return queue_dm(host, id, &body, caller_session_id).await;
    }
    let message = body;
    let turn_req = ExecuteThreadTurnReq {
        channel_notice: None,
        automation: request.automation,
        mailbox_wake: !direct_input,
        thread_id: id.clone(),
        message,
        caller_session_id,
        provider_id: None,
        model: None,
        reasoning_effort: None,
        permission_mode: None,
    };
    resolve_thread_model(host, &turn_req).await?;
    dispatch_thread_message(host, turn_req)?;
    Ok(response)
}

pub(crate) async fn wait_thread<H: Host>(
    host: &H,
    mut request: WaitThreadReq,
) -> Result<WaitThreadRes, HostError> {
    let max_ms = request
        .timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .min(limits::WAIT_THREAD_MAX_MS);
    request.timeout_ms = Some(max_ms);
    if lookup_local_session(host, &request.thread_id)
        .await?
        .is_none()
        && let Some(result) = host.peer_wait_thread(request.clone()).await
    {
        return result;
    }
    let deadline = host.now_ms().saturating_add(max_ms);
    let max_polls = if host.can_spawn() {
        (max_ms / POLL_INTERVAL_MS).max(1)
    } else {
        1
    };
    let mut running = false;
    let mut active_children = 0_usize;
    for _ in 0..max_polls {
        tasks::recovery::reconcile_by_child_session(host, &request.thread_id, true).await;
        running = host.has_scheduled_turn(&request.thread_id)
            || runtime::is_session_running(host, &request.thread_id).await
            || store::has_active_task_for_session(host, &request.thread_id).await?;
        active_children = if request.until_delegated_work_settled {
            tasks::recovery::children(host, &request.thread_id).await;
            store::active_children_of(host, &request.thread_id).await?
        } else {
            0
        };
        let remaining = deadline.saturating_sub(host.now_ms());
        if remaining == 0 || (!running && active_children == 0) {
            break;
        }
        host.sleep_ms(remaining.min(POLL_INTERVAL_MS)).await;
    }
    let mut summary = runtime::latest_summary(host, &request.thread_id).await;
    Ok(WaitThreadRes {
        summary_truncated: limits::cap_summary(&mut summary, request.full, request.max_chars),
        thread_id: request.thread_id,
        settled: !running && active_children == 0,
        activity: ThreadActivity {
            running,
            active_children,
        },
        summary,
    })
}

pub(crate) async fn agent_source<H: Host>(
    host: &H,
    caller: Option<&str>,
    recipient: &str,
) -> Option<AgentSource> {
    let id = caller?.trim();
    if id.is_empty() || id == recipient {
        return None;
    }
    let title = lookup_local_session(host, id)
        .await
        .ok()
        .flatten()
        .map(|session| session.title)
        .filter(|title| !title.trim().is_empty());
    Some(AgentSource {
        session_id: id.to_owned(),
        title,
    })
}

async fn lookup_local_session<H: Host>(
    host: &H,
    thread_id: &str,
) -> Result<Option<SessionMeta>, HostError> {
    let req = GetSessionReq {
        id: thread_id.to_owned(),
    };
    let res: GetSessionRes = call_json(host, services::SESSION, "get_session", &req).await?;
    Ok(res.session)
}

fn dispatch_thread_message(host: &impl Host, turn: ExecuteThreadTurnReq) -> Result<(), HostError> {
    if host.spawn_call(
        services::ORCHESTRATION.to_owned(),
        "_execute_thread_turn".to_owned(),
        encode(&turn)?,
    ) {
        Ok(())
    } else {
        Err(HostError::new(
            "spawn_failed",
            "Could not schedule the thread turn",
        ))
    }
}

async fn resolve_thread_model<H: Host>(
    host: &H,
    turn: &ExecuteThreadTurnReq,
) -> Result<runtime::ResolvedTarget, HostError> {
    use nacho_contracts::channels::ChannelKind;

    if let Some(notice) = &turn.channel_notice
        && matches!(notice.kind, ChannelKind::Swarm | ChannelKind::Direct)
        && runtime::session_model_config(host, &turn.thread_id)
            .await
            .is_none()
    {
        let profile = host
            .call(
                services::SWARM,
                "_worker_target",
                json!({"session_id":turn.thread_id}),
            )
            .await;
        match profile {
            Ok(profile) => return resolve_worker(host, &profile).await,
            Err(e) if notice.kind == ChannelKind::Direct && not_swarm_worker(&e) => {}
            Err(e) => return Err(e),
        }
    }
    let spec = TargetSpec {
        provider_id: turn.provider_id.as_deref(),
        model: turn.model.as_deref(),
        reasoning_effort: turn.reasoning_effort,
        permission_mode: turn.permission_mode,
    };
    if let Ok(resolved) = runtime::resolve_target_for_session(host, &turn.thread_id, spec).await {
        return Ok(resolved);
    }
    runtime::resolve_target(host, turn.caller_session_id.as_deref(), spec).await
}

fn not_swarm_worker(error: &HostError) -> bool {
    matches!(
        error.code.as_str(),
        "swarm_not_found" | "unknown_service" | "service_not_found"
    ) || error
        .message
        .contains(&format!("service '{}' not found", services::SWARM))
}

async fn resolve_worker(
    host: &impl Host,
    profile: &Value,
) -> Result<runtime::ResolvedTarget, HostError> {
    let parent = profile["coordinator_session_id"]
        .as_str()
        .filter(|sid| !sid.is_empty())
        .ok_or_else(|| HostError::new("missing_coordinator", "Missing swarm coordinator"))?;
    let spec = TargetSpec {
        provider_id: profile["provider_id"].as_str(),
        model: profile["model"].as_str(),
        permission_mode: runtime::session_model_config(host, parent)
            .await
            .and_then(|cfg| cfg.permission_mode),
        ..Default::default()
    };
    runtime::resolve_target(host, Some(parent), spec).await
}

pub(crate) async fn zone(host: &impl Host, id: &str) -> Result<String, HostError> {
    lookup_local_session(host, id)
        .await?
        .map(|s| s.zone_id)
        .ok_or_else(|| HostError::new("thread_not_found", "Thread not found"))
}

pub(crate) async fn accessible(host: &impl Host, caller: &str) -> Result<Vec<String>, HostError> {
    let res: nacho_contracts::permissions::AccessibleZonesRes = crate::host::call_json(
        host,
        services::PERMISSIONS,
        "accessible_zones",
        &json!({"session_id":caller,"spec_id":"orchestration.read"}),
    )
    .await?;
    Ok(res.zones)
}
pub(crate) async fn authorize_zone(
    host: &impl Host,
    caller: &str,
    target: &str,
    spec: &str,
) -> Result<(), HostError> {
    let req = json!({"session_id":caller,"spec_id":spec,"target_zone_id":target});
    if host
        .call(services::PERMISSIONS, "evaluate", req)
        .await
        .is_ok_and(|v| v["allowed"] == true)
    {
        Ok(())
    } else {
        Err(HostError::new("thread_not_found", "Thread not found"))
    }
}
pub(crate) async fn visible_for(
    host: &impl Host,
    caller: &str,
    target: &str,
    spec: &str,
) -> Result<(), HostError> {
    if let Some(meta) = lookup_local_session(host, target).await? {
        return authorize_zone(host, caller, &meta.zone_id, spec).await;
    }
    if let Some(target_zone) = host.peer_zone(target).await {
        return authorize_zone(host, caller, &target_zone, spec).await;
    }
    Err(HostError::new("thread_not_found", "Thread not found"))
}
async fn check_launch(
    host: &impl Host,
    zone: &str,
    runtime: Option<&str>,
    project: Option<&str>,
) -> Result<(), HostError> {
    for (key, item) in [
        ("runtime.allow_local", None),
        ("workspaces.allowed_projects", project),
    ] {
        if (key == "runtime.allow_local" && runtime.is_some_and(|r| r != "local"))
            || (key == "workspaces.allowed_projects" && project.is_none())
        {
            continue;
        }
        let query = json!({"zone_id":zone,"spec_id":key,"item":item});
        if !host
            .call(services::PERMISSIONS, "evaluate", query)
            .await
            .is_ok_and(|v| v["allowed"] == true)
        {
            return Err(HostError::new("zone_forbidden", key));
        }
    }
    Ok(())
}

async fn queue_dm(
    h: &impl Host,
    id: &str,
    body: &str,
    caller: Option<String>,
) -> Result<SendThreadRes, HostError> {
    h.call(
        services::CHANNELS,
        "dm",
        json!({"session_id":caller,"principal_id":id,"body":body}),
    )
    .await?;
    Ok(SendThreadRes {
        thread_id: id.into(),
        dispatched: true,
        summary: None,
    })
}
