use nacho_contracts::llm::ToolDef;
use nacho_contracts::permissions::{PermissionReq, PermissionScope, RegisterPermissionReq};
use nacho_contracts::services;
use nacho_contracts::swarm::{
    SwarmAddReq, SwarmKillReq, SwarmPostReq, SwarmReadReq, SwarmStatusReq, SwarmTitleReq,
};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::board;
use crate::host::{Host, HostError, call_void, decode};
use crate::manifest::ID;

pub(crate) async fn register_tools<H: Host>(host: &H) {
    for (id, label, order) in [
        ("swarm.read", "Read swarm boards", 2),
        ("swarm.spawn", "Manage swarm workers", 0),
        ("swarm.post", "Post to swarm", 1),
    ] {
        let req = RegisterPermissionReq::tool_gate(crate::manifest::ID, "Swarm", id, label, order)
            .with_scope(PermissionScope::CrossZone);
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
            required_permission: match def.name.as_str() {
                "swarm_read" | "swarm_status" | "list_boards" => {
                    Some(PermissionReq::enabled("swarm.read"))
                }
                "swarm_post" | "swarm_title" => Some(PermissionReq::enabled("swarm.post")),
                _ => Some(PermissionReq::enabled("swarm.spawn")),
            },
            plugin_id: ID.to_owned(),
            service: services::SWARM.to_owned(),
            def,
        };
        let _ = call_void(host, services::TOOLS, "register_tool", &req).await;
    }
}

#[cfg(feature = "native")]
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
        "swarm_title" => run_title(host, &request.session_id, request.arguments).await,
        "swarm_add" => run_add(host, &request.session_id, request.arguments).await,
        "swarm_post" => run_post(host, &request.session_id, request.arguments).await,
        "swarm_read" => run_read(host, &request.session_id, request.arguments).await,
        "swarm_status" => run_status(host, &request.session_id, request.arguments).await,
        "swarm_kill" => run_kill(host, &request.session_id, request.arguments).await,
        other => Err(HostError::new(
            "unknown_tool",
            format!("swarm plugin does not provide tool {other}"),
        )),
    }
}

#[derive(Debug, Deserialize)]
struct TitleArgs {
    title: String,
}

async fn run_title<H: Host>(
    host: &H,
    session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: TitleArgs = decode(arguments)?;
    let board = board::set_title(
        host,
        SwarmTitleReq {
            session_id: session_id.to_owned(),
            title: args.title,
        },
    )
    .await?;
    Ok(ok_json(format!("Swarm titled '{}'", board.title), &board))
}

#[derive(Debug, Deserialize)]
struct AddArgs {
    name: String,
    brief: String,
    #[serde(default)]
    n: Option<u32>,
    #[serde(default)]
    tasks: Vec<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    runtime_id: Option<String>,
}

async fn run_add<H: Host>(
    host: &H,
    session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: AddArgs = decode(arguments)?;
    let res = board::add_workers(
        host,
        SwarmAddReq {
            session_id: session_id.to_owned(),
            name: args.name,
            brief: args.brief,
            n: args.n,
            tasks: args.tasks,
            provider_id: args.provider_id,
            model: args.model,
            runtime_id: args.runtime_id,
        },
    )
    .await?;
    let names: Vec<&str> = res.spawned.iter().map(|m| m.name.as_str()).collect();
    Ok(ok_json(format!("Spawned @{}", names.join(", @")), &res))
}

#[derive(Debug, Deserialize)]
struct PostArgs {
    body: String,
    #[serde(default)]
    board_id: Option<String>,
}

async fn run_post<H: Host>(
    host: &H,
    session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: PostArgs = decode(arguments)?;
    let res = board::post_message(
        host,
        SwarmPostReq {
            session_id: Some(session_id.to_owned()),
            board_id: args.board_id,
            author: None,
            body: args.body,
        },
    )
    .await?;
    let summary = if res.woken.is_empty() {
        format!("Posted #{} to swarm board", res.message.seq)
    } else {
        format!(
            "Posted #{} (woke @{})",
            res.message.seq,
            res.woken.join(", @")
        )
    };
    Ok(ok_json(summary, &res))
}

async fn run_read<H: Host>(
    host: &H,
    session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: SwarmReadReq = serde_json::from_value(arguments).unwrap_or_default();
    let res = board::read_board(
        host,
        SwarmReadReq {
            session_id: Some(session_id.to_owned()),
            advance_cursor: true,
            ..args
        },
    )
    .await?;
    Ok(ok_json(
        format!("Read {} swarm messages", res.messages.len()),
        &res,
    ))
}

async fn run_status<H: Host>(
    host: &H,
    session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: SwarmStatusReq = serde_json::from_value(arguments).unwrap_or_default();
    let res = board::status(
        host,
        SwarmStatusReq {
            session_id: Some(session_id.to_owned()),
            ..args
        },
    )
    .await?;
    let count = res.board.as_ref().map_or(0, |b| b.members.len());
    Ok(ok_json(format!("Swarm has {count} members"), &res))
}

#[derive(Debug, Deserialize)]
struct KillArgs {
    name: String,
}

async fn run_kill<H: Host>(
    host: &H,
    session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: KillArgs = decode(arguments)?;
    let res = board::kill_member(
        host,
        SwarmKillReq {
            session_id: session_id.to_owned(),
            name: args.name,
        },
    )
    .await?;
    Ok(ok_json(format!("Killed @{}", res.name), &res))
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
        title_def(),
        add_def(),
        post_def(),
        read_def(),
        status_def(),
        kill_def(),
    ]
}

fn title_def() -> ToolDef {
    ToolDef {
        name: "swarm_title".to_owned(),
        description: "Initialize or rename the swarm shared message board for this session."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "Short goal or title for the swarm." }
            },
            "required": ["title"]
        }),
    }
}

fn add_def() -> ToolDef {
    ToolDef {
        name: "swarm_add".to_owned(),
        description: "Asynchronously spawn one worker, n homogeneous workers (<name>-1..n), or sharded workers for tasks (<name>-1..k) on the shared swarm board and post their public brief.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Lowercase roster name (e.g. 'researcher', 'backend', 'reviewer')." },
                "brief": { "type": "string", "description": "Public assignment describing what the worker owns and what done looks like." },
                "n": { "type": "integer", "description": "Optional number of homogeneous copies to spawn." },
                "tasks": { "type": "array", "items": { "type": "string" }, "description": "Optional per-worker task slices." },
                "provider_id": { "type": "string" },
                "model": { "type": "string" },
                "runtime_id": { "type": "string" }
            },
            "required": ["name", "brief"]
        }),
    }
}

fn post_def() -> ToolDef {
    ToolDef {
        name: "swarm_post".to_owned(),
        description: "Post a message to the shared swarm board. Mention @<name>, @<group>, @coordinator, or @all to wake waiting members. Assistant replies stay private to your own thread; only swarm_post publishes to the board.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "body": { "type": "string" },
                "board_id": { "type": "string" }
            },
            "required": ["body"]
        }),
    }
}

fn read_def() -> ToolDef {
    ToolDef {
        name: "swarm_read".to_owned(),
        description: "Read up to 20 board messages (max 500), continuing with after_seq. Defaults: 2000 chars per body, 200 per brief, 50 KiB of messages. Set max_chars or max_bytes to 0 for unlimited bodies or bytes; full=true removes all size caps.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "board_id": { "type": "string" },
                "after_seq": { "type": "integer" },
                "limit": { "type": "integer", "default": 20, "maximum": 500 },
                "max_chars": { "type": "integer", "default": 2000, "minimum": 0 },
                "max_bytes": { "type": "integer", "default": 51200, "minimum": 0 },
                "full": { "type": "boolean", "default": false }
            }
        }),
    }
}

fn status_def() -> ToolDef {
    ToolDef {
        name: "swarm_status".to_owned(),
        description: "Inspect the swarm roster, member states (waiting, working, stopped, killed), and message count. Briefs are limited to 200 chars unless full=true.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "board_id": { "type": "string" },
                "full": { "type": "boolean", "default": false }
            }
        }),
    }
}

fn kill_def() -> ToolDef {
    ToolDef {
        name: "swarm_kill".to_owned(),
        description: "Permanently stop and terminate a swarm worker by roster name.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "required": ["name"]
        }),
    }
}
