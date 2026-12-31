use nacho_contracts::llm::{PermissionMode, ReasoningEffort, ToolDef};
use nacho_contracts::orchestration::{
    DelegateTaskReq, LaunchThreadReq, OrchestratorCapabilitiesReq, ReadThreadReq, SendThreadReq,
    TaskCancelReq, TaskRole, TaskStatusReq, ThreadSendMode, WaitThreadReq, WorkspaceIsolation,
};
use nacho_contracts::permissions::{PermissionReq, PermissionScope, RegisterPermissionReq};
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::capabilities;
use crate::host::{Host, HostError, call_void, decode};
use crate::manifest::ID;
use crate::tasks;
use crate::threads::{self, ListThreadsReq};

pub(crate) async fn register_tools<H: Host>(host: &H) {
    for (id, label, order) in [
        ("orchestration.delegate", "Delegate tasks", 0),
        ("orchestration.read", "Read threads", 3),
        ("orchestration.launch", "Launch threads", 4),
        ("orchestration.send", "Send messages to threads", 5),
        ("orchestration.archive", "Archive threads", 6),
        (
            "orchestration.transfer_file",
            "Transfer files between threads",
            2,
        ),
    ] {
        let scope = if id == "orchestration.delegate" {
            PermissionScope::Local
        } else {
            PermissionScope::CrossZone
        };
        let req = RegisterPermissionReq::tool_gate(
            crate::manifest::ID,
            "Orchestration",
            id,
            label,
            order,
        )
        .with_scope(scope);
        let _ = crate::host::call_void(
            host,
            nacho_contracts::services::PERMISSIONS,
            "register",
            &req,
        )
        .await;
    }
    for def in tool_defs() {
        let req = RegisterToolReq {
            required_permission: (def.name != "read_mailbox").then(|| {
                PermissionReq::enabled(match def.name.as_str() {
                    "delegate_task" | "task_cancel" | "orchestrator_capabilities" => {
                        "orchestration.delegate"
                    }
                    "transfer_thread_file" => "orchestration.transfer_file",
                    "launch_thread" => "orchestration.launch",
                    "send_to_thread" => "orchestration.send",
                    "set_thread_archived" => "orchestration.archive",
                    _ => "orchestration.read",
                })
            }),
            plugin_id: ID.to_owned(),
            service: services::ORCHESTRATION.to_owned(),
            def,
        };
        let _ = call_void(host, services::TOOLS, "register_tool", &req).await;
    }
}

pub(crate) async fn unregister_tools<H: Host>(host: &H) {
    let _ = host
        .call(
            services::TOOLS,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
}

pub(crate) async fn invoke_tool<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match request.tool_name.as_str() {
        "orchestrator_capabilities" => {
            run_capabilities(host, &request.session_id, request.arguments).await
        }
        "delegate_task" => run_delegate(host, &request.session_id, request.arguments).await,
        "task_status" => run_status(host, &request.session_id, request.arguments).await,
        "task_cancel" => run_cancel(host, &request.session_id, request.arguments).await,
        "launch_thread" => run_launch(host, &request.session_id, request.arguments).await,
        "list_threads" => run_list_threads(host, &request.session_id, request.arguments).await,
        "read_thread" => run_read_thread(host, &request.session_id, request.arguments).await,
        "set_thread_archived" => {
            run_set_thread_archived(host, &request.session_id, request.arguments).await
        }
        "send_to_thread" => run_send_thread(host, &request.session_id, request.arguments).await,
        "transfer_thread_file" => {
            let receipt =
                crate::transfer::run(host, &request.session_id, request.arguments).await?;
            Ok(ok_json(
                format!("Transferred {} bytes", receipt["size_bytes"]),
                &receipt,
            ))
        }
        "read_mailbox" => {
            let res =
                crate::mailbox::read_page(host, &request.session_id, decode(request.arguments)?)
                    .await?;
            let summary = format!(
                "Read {} mailbox message(s); {} remaining",
                res.messages.len(),
                res.remaining
            );
            Ok(ok_json(summary, &res))
        }
        "wait_thread" => run_wait_thread(host, &request.session_id, request.arguments).await,
        other => Err(HostError::new(
            "unknown_tool",
            format!("orchestration does not provide tool {other}"),
        )),
    }
}

#[derive(Debug, Default, Deserialize)]
struct CapabilitiesToolArgs {
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
}

async fn run_capabilities<H: Host>(
    host: &H,
    caller_session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: CapabilitiesToolArgs = serde_json::from_value(arguments).unwrap_or_default();
    let session_id = (!caller_session_id.trim().is_empty()).then(|| caller_session_id.to_owned());
    let res = capabilities::orchestrator_capabilities(
        host,
        OrchestratorCapabilitiesReq {
            session_id,
            search: args.search,
            provider_id: args.provider_id,
        },
    )
    .await?;
    let ready_count = res.providers.iter().filter(|p| p.ready).count();
    let summary = format!(
        "Discovered {ready_count} ready provider(s) and {} runtime(s)",
        res.runtimes.len()
    );
    Ok(ok_json(summary, &res))
}

#[derive(Debug, Deserialize)]
struct DelegateToolArgs {
    zone_id: Option<String>,
    task: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    role: TaskRole,
    #[serde(default)]
    isolation: WorkspaceIsolation,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    permission_mode: Option<String>,
    #[serde(default)]
    runtime_id: Option<String>,
}

async fn run_delegate<H: Host>(
    host: &H,
    parent_session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: DelegateToolArgs = decode(arguments)?;
    let reasoning_effort = parse_optional_reasoning(args.reasoning_effort.as_deref())?;
    let permission_mode = parse_optional_permission(args.permission_mode.as_deref())?;
    let res = tasks::delegate_task(
        host,
        DelegateTaskReq {
            zone_id: args.zone_id,
            parent_session_id: parent_session_id.to_owned(),
            task: args.task,
            title: args.title,
            role: args.role,
            isolation: args.isolation,
            provider_id: args.provider_id,
            model: args.model,
            reasoning_effort,
            permission_mode,
            runtime_id: args.runtime_id,
        },
    )
    .await?;
    let summary = format!(
        "Delegated {} ({}) -> {}",
        res.task.task_id,
        tasks::role_label(res.task.role),
        res.task.child_session_id
    );
    Ok(ok_json(summary, &res))
}

fn parse_optional_reasoning(raw: Option<&str>) -> Result<Option<ReasoningEffort>, HostError> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ReasoningEffort::parse(text).map(Some).ok_or_else(|| {
        HostError::new(
            "invalid_reasoning_effort",
            format!(
                "Invalid reasoning_effort `{text}`. Expected one of: off, low, medium, high, extra."
            ),
        )
    })
}

fn parse_optional_permission(raw: Option<&str>) -> Result<Option<PermissionMode>, HostError> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    PermissionMode::parse(text).map(Some).ok_or_else(|| {
        HostError::new(
            "invalid_permission_mode",
            format!(
                "Invalid permission_mode `{text}`. Expected one of: supervised, auto_accept_edits, auto, full_access."
            ),
        )
    })
}

async fn run_status<H: Host>(
    host: &H,
    caller: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let req: TaskStatusReq = decode(arguments)?;
    let res = tasks::task_status(host, req, Some(caller)).await?;
    let summary = format!("{} state: {:?}", res.task.task_id, res.task.work_state);
    Ok(ok_json(summary, &res))
}

async fn run_cancel<H: Host>(
    host: &H,
    caller: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let req: TaskCancelReq = decode(arguments)?;
    tasks::authorize_cancel(host, caller, &req.task_id).await?;
    let res = tasks::task_cancel(host, req).await?;
    tasks::acknowledge_result(host, caller, &res.task).await;
    let summary = format!(
        "Cancelled {} (+{} descendants)",
        res.task.task_id, res.cancelled_descendants
    );
    Ok(ok_json(summary, &res))
}

async fn run_launch<H: Host>(
    host: &H,
    caller_session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let mut req: LaunchThreadReq = decode(arguments)?;
    req.caller_session_id = Some(caller_session_id.to_owned());
    let res = threads::launch_thread(host, req).await?;
    let summary = format!("Launched thread {} ({})", res.session.title, res.session.id);
    Ok(ok_json(summary, &res))
}

async fn run_list_threads<H: Host>(
    host: &H,
    caller: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let req: ListThreadsReq = serde_json::from_value(arguments).unwrap_or_default();
    let zones = threads::accessible(host, caller).await?;
    let mut res = threads::list_threads(host, req).await?;
    res.threads
        .retain(|entry| zones.contains(&entry.session.zone_id));
    let summary = format!("Listed {} threads", res.threads.len());
    Ok(ok_json(summary, &res))
}

async fn run_read_thread<H: Host>(
    host: &H,
    caller: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let req: ReadThreadReq = decode(arguments)?;
    threads::visible_for(host, caller, &req.thread_id, "orchestration.read").await?;
    let res = threads::read_thread(host, req).await?;
    let page = &res.page;
    let mut summary = format!("Read {} events", page.returned);
    if page.truncation.truncated {
        summary.push_str(" (truncated)");
    }
    if let Some(n) = page.next_before_seq {
        summary.push_str(&format!("; before_seq={n}"));
    }
    if let Some(n) = page.next_after_seq {
        summary.push_str(&format!("; after_seq={n}"));
    }
    Ok(ok_json(summary, &res))
}

async fn run_set_thread_archived<H: Host>(
    host: &H,
    caller: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    threads::visible_for(
        host,
        caller,
        arguments["thread_id"].as_str().unwrap_or_default(),
        "orchestration.archive",
    )
    .await?;
    let res = threads::set_thread_archived(host, decode(arguments)?).await?;
    let action = if res.archived { "Archived" } else { "Restored" };
    Ok(ok_json(format!("{action} thread {}", res.thread_id), &res))
}

#[derive(Debug, Deserialize)]
struct SendToolArgs {
    thread_id: String,
    message: String,
}

async fn run_send_thread<H: Host>(
    host: &H,
    caller_session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: SendToolArgs = decode(arguments)?;
    threads::visible_for(
        host,
        caller_session_id,
        &args.thread_id,
        "orchestration.send",
    )
    .await?;
    let res = threads::send_to_thread(
        host,
        SendThreadReq {
            automation: None,
            thread_id: args.thread_id,
            message: args.message,
            mode: ThreadSendMode::Queue,
        },
        Some(caller_session_id.to_owned()),
    )
    .await?;
    let summary = format!("Delivered message to thread {}'s mailbox", res.thread_id);
    Ok(ok_json(summary, &res))
}

async fn run_wait_thread<H: Host>(
    host: &H,
    caller: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let req: WaitThreadReq = decode(arguments)?;
    threads::visible_for(host, caller, &req.thread_id, "orchestration.read").await?;
    let (full, max_chars) = (req.full, req.max_chars);
    let mut res = threads::wait_thread(host, req).await?;
    let summary = if res.settled {
        if let Some(result) = tasks::take_child_result(host, caller, &res.thread_id).await {
            res.summary = Some(result);
            res.summary_truncated = crate::limits::cap_summary(&mut res.summary, full, max_chars);
        }
        format!("Thread {} settled", res.thread_id)
    } else {
        format!("Thread {} still running", res.thread_id)
    };
    Ok(ok_json(summary, &res))
}

fn ok_json<T: serde::Serialize>(summary: String, value: &T) -> InvokeToolRes {
    let output = serde_json::to_string(value).unwrap_or_default();
    InvokeToolRes {
        ok: true,
        summary,
        output,
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

pub(crate) fn tool_defs() -> Vec<ToolDef> {
    vec![
        capabilities_tool_def(),
        delegate_tool_def(),
        task_status_def(),
        task_cancel_def(),
        launch_thread_def(),
        list_threads_def(),
        read_thread_def(),
        set_thread_archived_def(),
        send_thread_def(),
        crate::transfer::definition(),
        ToolDef {
            name: "read_mailbox".to_owned(),
            description: "Read own inbox oldest first (20, max 500; 2000 chars each, 50 KiB). Only complete messages are removed. Use peek=true to retain all, limit=1 full=true to recover a preview, or 0 to disable either size cap.".to_owned(),
            parameters: json!({ "type": "object", "properties": {
                "peek": { "type": "boolean", "default": false },
                "full": { "type": "boolean", "default": false },
                "max_chars": { "type": "integer", "minimum": 0, "default": 2000 },
                "max_bytes": { "type": "integer", "minimum": 0, "default": 51200 },
                "limit": { "type": "integer", "default": 20, "maximum": 500 }
            }, "additionalProperties": false }),
        },
        wait_thread_def(),
    ]
}

fn capabilities_tool_def() -> ToolDef {
    ToolDef {
        name: "orchestrator_capabilities".to_owned(),
        description: "Discover connected harnesses/providers, available models, supported reasoning_effort levels, permission modes, runtimes, and your inherited defaults before calling delegate_task or launch_thread.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "search": { "type": "string", "description": "Optional substring filter matching provider or model ids/labels." },
                "provider_id": { "type": "string", "description": "Optional provider_id filter to inspect a single harness or provider." }
            }
        }),
    }
}

fn delegate_tool_def() -> ToolDef {
    ToolDef {
        name: "delegate_task".to_owned(),
        description: "Spawn a child subagent with its own context and task on any connected harness/provider, model, and reasoning_effort. Call orchestrator_capabilities first to discover valid provider_id, model, and reasoning_effort values. Defaults to isolation 'shared' (same filesystem and runtime as parent); pass isolation 'worktree' for a local Git worktree or 'sandbox' for a clean cloud clone without uncommitted parent edits. Always returns without waiting for the child. Results arrive automatically; use wait_thread with the returned child_session_id only to pause for completion.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "task": { "type": "string", "description": "Clear, self-contained task prompt for the subagent (no parent conversation history is included)." },
                "title": { "type": "string", "description": "Optional short label for the subagent thread." },
                "role": { "type": "string", "enum": ["implementation", "research", "review", "design", "test", "general"] },
                "isolation": { "type": "string", "enum": ["shared", "worktree", "sandbox"], "description": "'shared' (default) uses parent workspace and runtime; 'worktree' creates an isolated Git worktree checkout and branch; 'sandbox' starts a clean cloud clone without uncommitted parent edits." },
                "provider_id": { "type": "string", "description": "Optional harness/provider id from orchestrator_capabilities (omit to inherit parent)." },
                "model": { "type": "string", "description": "Optional model id from orchestrator_capabilities (omit to inherit parent or provider default)." },
                "reasoning_effort": { "type": "string", "enum": ["off", "low", "medium", "high", "extra"], "description": "Optional reasoning/thinking level override." },
                "permission_mode": { "type": "string", "enum": ["supervised", "auto_accept_edits", "auto", "full_access"], "description": "Optional narrower permission mode (cannot exceed parent's permission mode)." },
                "runtime_id": { "type": "string", "description": "Optional runtime target override (omit to inherit parent)." }
            },
            "required": ["task"]
        }),
    }
}

fn task_status_def() -> ToolDef {
    ToolDef {
        name: "task_status".to_owned(),
        description: "Check the state and final summary of a delegated subagent by task_id (also accepts a child_session_id as task_id). Summary: 8000 chars; override with max_chars (0 unlimited) or full=true.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "full": { "type": "boolean", "default": false },
                "max_chars": { "type": "integer", "minimum": 0, "default": 8000 },
                "task_id": { "type": "string" }
            },
            "required": ["task_id"]
        }),
    }
}

fn task_cancel_def() -> ToolDef {
    ToolDef {
        name: "task_cancel".to_owned(),
        description: "Cancel a delegated subagent and recursively stop its active child subagents."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string" },
                "reason": { "type": "string" }
            },
            "required": ["task_id"]
        }),
    }
}

fn launch_thread_def() -> ToolDef {
    ToolDef {
        name: "launch_thread".to_owned(),
        description: "Launch an independent top-level thread with an optional initial message. Returns without waiting for the turn. Use wait_thread to wait for completion.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string" },
                "message": { "type": "string" },
                "provider_id": { "type": "string" },
                "model": { "type": "string" },
                "reasoning_effort": { "type": "string", "enum": ["off", "low", "medium", "high", "extra"] },
                "permission_mode": { "type": "string", "enum": ["supervised", "auto_accept_edits", "auto", "full_access"] },
                "runtime_id": { "type": "string" },
                "zone_id":{"type":"string"}, "project_id": { "type": "string" }
            },
            "required": ["title"]
        }),
    }
}

fn list_threads_def() -> ToolDef {
    ToolDef {
        name: "list_threads".to_owned(),
        description: "List top-level Nacho threads (default 50, max 500; set include_subagents=true to also include delegated subagents).".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer", "default": 50, "maximum": 500 },
                "include_subagents": { "type": "boolean" }
            }
        }),
    }
}

fn read_thread_def() -> ToolDef {
    ToolDef {
        name: "read_thread".to_owned(),
        description: "Newest 20 events ascending (limit up to 500). Page older with before_seq or forward with after_seq (0 starts at oldest), both exclusive. Defaults: 4000 message / 1500 other chars, 50 KiB per page. Override max_chars or max_bytes (0 unlimited); full=true disables both size caps.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "thread_id": { "type": "string" },
                "after_seq": { "type": "integer" },
                "before_seq": { "type": "integer" },
                "full": { "type": "boolean", "default": false },
                "max_chars": { "type": "integer", "minimum": 0 },
                "max_bytes": { "type": "integer", "minimum": 0, "default": 51200 },
                "limit": { "type": "integer", "default": 20, "maximum": 500 }
            },
            "required": ["thread_id"]
        }),
    }
}

fn set_thread_archived_def() -> ToolDef {
    ToolDef {
        name: "set_thread_archived".to_owned(),
        description: "Archive an idle top-level thread or restore it by exact ID without waking it or changing its history.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "thread_id": { "type": "string" },
                "archived": { "type": "boolean", "description": "True to archive, false to restore." }
            },
            "required": ["thread_id", "archived"]
        }),
    }
}

fn send_thread_def() -> ToolDef {
    ToolDef {
        name: "send_to_thread".to_owned(),
        description: "Deliver a direct channel message to another thread's mailbox without interrupting it or waiting for its turn. Idle threads wake with a reminder; running threads see the unread count on their next tool result or message.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "thread_id": { "type": "string" },
                "message": { "type": "string" }
            },
            "required": ["thread_id", "message"]
        }),
    }
}

fn wait_thread_def() -> ToolDef {
    ToolDef {
        name: "wait_thread".to_owned(),
        description: "Pause for a thread's turn (and optionally its delegated child tasks) to finish and return its summary. To wait for a subagent, pass its child_session_id as thread_id. Summary: 8000 chars; override with max_chars (0 unlimited) or full=true.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "thread_id": { "type": "string" },
                "until_delegated_work_settled": { "type": "boolean" },
                "full": { "type": "boolean", "default": false },
                "max_chars": { "type": "integer", "minimum": 0, "default": 8000 },
                "timeout_ms": { "type": "integer", "maximum": crate::limits::WAIT_THREAD_MAX_MS }
            },
            "required": ["thread_id"]
        }),
    }
}
