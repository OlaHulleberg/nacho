use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use nacho_contracts::exec::{CodeModeRunReq, CodeModeRunRes};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

use crate::server::AppState;

pub(crate) const MCP_TOKENS_NAMESPACE: &str = "mcp_turn_tokens";
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const CODE_EXEC: &str = "code_exec";

pub(crate) async fn verify_scoped_token(
    kernel: &Kernel,
    session_id: &str,
    token: &str,
) -> bool {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return false;
    }
    let req = KvGetReq {
        namespace: MCP_TOKENS_NAMESPACE.to_owned(),
        key: trimmed.to_owned(),
    };
    let Ok(payload) = Payload::json(&req) else {
        return false;
    };
    let Ok(out) = kernel.call_service(services::STORAGE, "kv_get", payload).await else {
        return false;
    };
    let Ok(res) = out.parse_json::<KvGetRes>() else {
        return false;
    };
    res.value
        .as_ref()
        .and_then(Value::as_str)
        .is_some_and(|bound| bound == session_id)
}

pub(crate) async fn handle_mcp(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let id = body.get("id").cloned();
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = body.get("params").cloned().unwrap_or(Value::Null);
    if method.starts_with("notifications/") && id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let reply = match dispatch_mcp(&state.kernel, &session_id, method, params).await {
        Ok(result) => json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "result": result,
        }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "error": { "code": code, "message": message },
        }),
    };
    (StatusCode::OK, Json(reply)).into_response()
}

async fn dispatch_mcp(
    kernel: &Kernel,
    session_id: &str,
    method: &str,
    params: Value,
) -> Result<Value, (i32, String)> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "nacho-session-mcp", "version": "0.1.0" },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => list_tools(kernel).await,
        "tools/call" => call_tool(kernel, session_id, params).await,
        other => Err((-32601, format!("unsupported MCP method: {other}"))),
    }
}

async fn list_tools(kernel: &Kernel) -> Result<Value, (i32, String)> {
    let mut defs: Vec<ToolDef> = kernel
        .call_service(services::TOOLS, "list_tools", Payload::empty())
        .await
        .ok()
        .and_then(|out| out.parse_json::<ListToolsRes>().ok())
        .map_or_else(Vec::new, |res| res.tools);
    if !defs.iter().any(|d| d.name == CODE_EXEC)
        && let Ok(out) = kernel
            .call_service(services::CODEMODE, "tool_def", Payload::empty())
            .await
        && let Ok(def) = out.parse_json::<ToolDef>()
    {
        defs.push(def);
    }
    let tools: Vec<Value> = defs
        .into_iter()
        .map(|def| {
            json!({
                "name": def.name,
                "description": def.description,
                "inputSchema": def.parameters,
            })
        })
        .collect();
    Ok(json!({ "tools": tools }))
}

async fn call_tool(
    kernel: &Kernel,
    session_id: &str,
    params: Value,
) -> Result<Value, (i32, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| (-32602, "missing tool name".to_owned()))?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if name == CODE_EXEC {
        return invoke_codemode(kernel, session_id, arguments).await;
    }
    let req = InvokeToolReq {
        session_id: session_id.to_owned(),
        tool_name: name.to_owned(),
        arguments,
    };
    let payload = Payload::json(&req).map_err(|e| (-32603, e.to_string()))?;
    let out = match kernel.call_service(services::TOOLS, "invoke", payload).await {
        Ok(out) => out,
        Err(err) => return Ok(mcp_tool_error(&err.to_string())),
    };
    let res: InvokeToolRes = out.parse_json().map_err(|e| (-32603, e.to_string()))?;
    let text = if res.output.is_empty() {
        res.summary
    } else {
        res.output
    };
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "isError": !res.ok,
    }))
}

async fn invoke_codemode(
    kernel: &Kernel,
    session_id: &str,
    arguments: Value,
) -> Result<Value, (i32, String)> {
    let mut args = arguments;
    if let Some(obj) = args.as_object_mut() {
        obj.insert("session_id".to_owned(), Value::String(session_id.to_owned()));
    }
    let req: CodeModeRunReq =
        serde_json::from_value(args).map_err(|e| (-32602, e.to_string()))?;
    let payload = Payload::json(&req).map_err(|e| (-32603, e.to_string()))?;
    let out = match kernel.call_service(services::CODEMODE, "run", payload).await {
        Ok(out) => out,
        Err(err) => return Ok(mcp_tool_error(&err.to_string())),
    };
    let res: CodeModeRunRes = out.parse_json().map_err(|e| (-32603, e.to_string()))?;
    let text = serde_json::to_string_pretty(&res).unwrap_or(res.stdout);
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "isError": res.exit_code != 0,
    }))
}

fn mcp_tool_error(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}
