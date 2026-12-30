use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use nacho_contracts::agent::ModelNotices;
use nacho_contracts::exec::{CodeModeRunReq, CodeModeRunRes};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::session::AppendEventReq;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes, ToolInvocation};
use nacho_contracts::{services, topics};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

use crate::server::AppState;

pub(crate) const MCP_TOKENS_NAMESPACE: &str = "mcp_turn_tokens";
const LOOP_STATUS_NAMESPACE: &str = "loop_status";
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const CODE_EXEC: &str = "code_exec";

static NEXT_MCP_CALL_ID: AtomicU64 = AtomicU64::new(1);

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
        "tools/list" => list_tools(kernel, session_id).await,
        "tools/call" => call_tool(kernel, session_id, params).await,
        "nacho/decision" => {
            let input = json!({"session_id":session_id,"params":params});
            let body = Payload::json(&input).map_err(|e| (-32602, e.to_string()))?;
            let out = kernel
                .call_service(services::DECISIONS, "external", body)
                .await
                .map_err(|e| (-32603, e.to_string()))?;
            out.parse_json::<Value>()
                .map_err(|e| (-32603, e.to_string()))
        }
        other => Err((-32601, format!("unsupported MCP method: {other}"))),
    }
}

async fn list_tools(kernel: &Kernel, session_id: &str) -> Result<Value, (i32, String)> {
    let input =
        Payload::json(&json!({"session_id":session_id})).map_err(|e| (-32603, e.to_string()))?;
    let result = kernel
        .call_service(services::TOOLS, "list_defs", input)
        .await;
    let missing = matches!(&result,Err(nacho_kernel::KernelError::ServiceNotFound(id)) if id==services::TOOLS);
    let mut defs = result
        .ok()
        .and_then(|out| out.parse_json::<ListToolsRes>().ok())
        .map_or_else(Vec::new, |res| res.tools);
    if missing
        && code_allowed(kernel, session_id).await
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
    let call_id = next_call_id();
    set_tool_status(kernel, session_id, &tool_status_label(name, &arguments)).await;
    append_session_event(
        kernel,
        session_id,
        "tool_call",
        json!({ "call_id": call_id, "name": name, "arguments": arguments }),
    )
    .await;
    let outcome = if name == CODE_EXEC {
        invoke_codemode(kernel, session_id, &call_id, arguments).await
    } else {
        invoke_standard_tool(kernel, session_id, name, &call_id, arguments).await
    };
    let (mut mcp_reply, ok, result_val) = match outcome {
        Ok(done) => done,
        Err(err) => {
            let err_val = json!({ "ok": false, "summary": "tool failed", "output": err.1 });
            append_session_event(
                kernel,
                session_id,
                "tool_result",
                json!({ "call_id": call_id, "ok": false, "result": err_val }),
            )
            .await;
            set_tool_status(kernel, session_id, "Thinking...").await;
            return Err(err);
        }
    };
    append_session_event(
        kernel,
        session_id,
        "tool_result",
        json!({ "call_id": call_id, "ok": ok, "result": result_val }),
    )
    .await;
    set_tool_status(kernel, session_id, "Thinking...").await;
    append_model_notices(kernel, session_id, &mut mcp_reply).await;
    Ok(mcp_reply)
}

async fn append_model_notices(kernel: &Kernel, session_id: &str, reply: &mut Value) {
    let Ok(payload) = Payload::json(&json!({ "session_id": session_id })) else {
        return;
    };
    if let Ok(result) = kernel.emit(topics::AGENT_MODEL_NOTICES, payload).await
        && let Ok(notices) = result.parse_json::<ModelNotices>()
        && let Some(content) = reply["content"].as_array_mut()
    {
        for text in notices.notices {
            content.push(json!({ "type": "text", "text": text }));
        }
    }
}

fn standard_tool_structured(res: &InvokeToolRes, ok: bool) -> Value {
    let mut structured = json!({"ok": ok, "summary": res.summary});
    if let Some(code) = res.exit_code {
        structured["exit_code"] = json!(code);
    }
    if let Some(backend) = &res.backend_used {
        structured["backend_used"] = json!(backend);
    }
    if let Some(pending) = &res.pending {
        structured["pending"] = json!(pending);
    }
    structured
}

async fn invoke_standard_tool(
    kernel: &Kernel,
    session_id: &str,
    name: &str,
    call_id: &str,
    arguments: Value,
) -> Result<(Value, bool, Value), (i32, String)> {
    let req = InvokeToolReq {
        session_id: session_id.to_owned(),
        tool_name: name.to_owned(),
        arguments,
        invocation: Some(ToolInvocation {
            turn_id: None,
            call_id: Some(call_id.to_owned()),
            external: true,
        }),
    };
    let payload = Payload::json(&req).map_err(|e| (-32603, e.to_string()))?;
    let out = match kernel.call_service(services::TOOLS, "invoke", payload).await {
        Ok(out) => out,
        Err(err) => {
            let msg = err.to_string();
            let result_val = json!({ "ok": false, "summary": "tool failed", "output": msg });
            return Ok((mcp_tool_error(&msg), false, result_val));
        }
    };
    let res: InvokeToolRes = out.parse_json().map_err(|e| (-32603, e.to_string()))?;
    let text = tool_reply_text(&res);
    let ok = res.ok && res.pending.is_none();
    let result_val = serde_json::to_value(&res).unwrap_or_else(|_| json!({ "ok": ok }));
    let structured = standard_tool_structured(&res, ok);
    let mut content = vec![json!({ "type": "text", "text": text })];
    if ok {
        content.extend(res.images.into_iter().map(|image| {
            json!({ "type": "image", "mimeType": image.mime_type, "data": image.data_base64 })
        }));
    }
    let reply = json!({ "content": content, "isError": !ok, "structuredContent": structured });
    Ok((reply, ok, result_val))
}

async fn invoke_codemode(
    kernel: &Kernel,
    session_id: &str,
    call_id: &str,
    arguments: Value,
) -> Result<(Value, bool, Value), (i32, String)> {
    if !code_allowed(kernel, session_id).await {
        return Err((-32603, "permission_denied: code_exec".into()));
    }
    let mut args = arguments;
    if let Some(obj) = args.as_object_mut() {
        obj.insert("session_id".to_owned(), Value::String(session_id.to_owned()));
        obj.remove("logical_session_id");
        obj.remove("invocation");
        obj.remove("pending");
    }
    let mut req: CodeModeRunReq =
        serde_json::from_value(args).map_err(|e| (-32602, e.to_string()))?;
    req.logical_session_id = Some(session_id.to_owned());
    req.invocation = Some(ToolInvocation {
        turn_id: None,
        call_id: Some(call_id.to_owned()),
        external: true,
    });
    let payload = Payload::json(&req).map_err(|e| (-32603, e.to_string()))?;
    let out = match kernel.call_service(services::CODEMODE, "run", payload).await {
        Ok(out) => out,
        Err(err) => {
            let msg = err.to_string();
            let result_val = json!({ "ok": false, "summary": "code_exec failed", "output": msg });
            return Ok((mcp_tool_error(&msg), false, result_val));
        }
    };
    let res: CodeModeRunRes = out.parse_json().map_err(|e| (-32603, e.to_string()))?;
    let ok = res.exit_code == 0 && res.pending.is_none();
    let text = if let Some(pending) = &res.pending {
        format!(
            "Approval required: {}\nRequest: {}\nStop and wait for the user to accept or reject this request in Nacho. Do not retry automatically.",
            pending.summary, pending.request_id
        )
    } else {
        serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.stdout.clone())
    };
    let result_val = json!({
        "ok": ok,
        "summary": if ok { "Executed code" } else if res.pending.is_some() { "Awaiting approval" } else { "Code execution failed" },
        "output": if res.stderr.is_empty() { res.stdout } else { format!("{}\n{}", res.stdout, res.stderr) },
        "exit_code": res.exit_code,
        "backend_used": res.backend_used,
        "pending": res.pending,
    });
    let reply = json!({
        "content": [{ "type": "text", "text": text }],
        "isError": !ok,
    });
    Ok((reply, ok, result_val))
}

fn tool_reply_text(res: &InvokeToolRes) -> String {
    if let Some(pending) = &res.pending {
        return format!(
            "Approval required: {}\nRequest: {}\nStop and wait for the user to accept or reject this request in Nacho. Do not retry automatically.",
            pending.summary, pending.request_id
        );
    }
    if res.output.is_empty() {
        res.summary.clone()
    } else {
        res.output.clone()
    }
}

fn boot_prefix() -> &'static str {
    static PREFIX: OnceLock<String> = OnceLock::new();
    PREFIX.get_or_init(|| {
        let mut bytes = [0_u8; 4];
        let _ = getrandom::fill(&mut bytes);
        format!(
            "{:02x}{:02x}{:02x}{:02x}",
            bytes[0], bytes[1], bytes[2], bytes[3]
        )
    })
}

fn next_call_id() -> String {
    let n = NEXT_MCP_CALL_ID.fetch_add(1, Ordering::Relaxed);
    format!("mcp-{}-{n}", boot_prefix())
}

fn tool_status_label(name: &str, args: &Value) -> String {
    let path = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match name {
        "read_file" => path.map_or_else(|| "Reading file...".to_owned(), |p| format!("Reading {p}...")),
        "write_file" => path.map_or_else(|| "Writing file...".to_owned(), |p| format!("Writing {p}...")),
        "edit_file" => path.map_or_else(|| "Editing file...".to_owned(), |p| format!("Editing {p}...")),
        "list_files" | "glob" => "Listing files...".to_owned(),
        "grep" | "search_files" => "Searching workspace...".to_owned(),
        "web_search" => args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || "Searching the web...".to_owned(),
                |query| format!("Searching web for {}...", truncate_label(query, 36)),
            ),
        "run_command" => args
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || "Running command...".to_owned(),
                |cmd| format!("Running {}...", truncate_label(cmd, 36)),
            ),
        "code_exec" => "Running code...".to_owned(),
        "orchestrator_capabilities" => "Inspecting providers...".to_owned(),
        "delegate_task" => "Delegating subagent...".to_owned(),
        other => format!("Running {other}..."),
    }
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

async fn set_tool_status(kernel: &Kernel, session_id: &str, detail: &str) {
    if !is_turn_running(kernel, session_id).await {
        return;
    }
    let req = KvPutReq {
        namespace: LOOP_STATUS_NAMESPACE.to_owned(),
        key: session_id.to_owned(),
        value: json!({
            "running": true,
            "external": true,
            "step": 0,
            "detail": detail,
        }),
    };
    if let Ok(payload) = Payload::json(&req) {
        let _ = kernel.call_service(services::STORAGE, "kv_put", payload).await;
    }
}

async fn is_turn_running(kernel: &Kernel, session_id: &str) -> bool {
    let req = KvGetReq {
        namespace: LOOP_STATUS_NAMESPACE.to_owned(),
        key: session_id.to_owned(),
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
        .and_then(|v| v.get("running"))
        .and_then(Value::as_bool)
        == Some(true)
}

async fn append_session_event(kernel: &Kernel, session_id: &str, kind: &str, payload: Value) {
    let req = AppendEventReq {
        session_id: session_id.to_owned(),
        kind: kind.to_owned(),
        payload,
    };
    if let Ok(body) = Payload::json(&req) {
        let _ = kernel
            .call_service(services::SESSION, "append_event", body)
            .await;
    }
}

fn mcp_tool_error(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}

async fn code_allowed(kernel: &Kernel, session: &str) -> bool {
    let Ok(query) = Payload::json(&json!({"session_id":session,"spec_id":"tools.code_exec"}))
    else {
        return false;
    };
    match kernel
        .call_service(services::PERMISSIONS, "evaluate", query)
        .await
    {
        Ok(reply) => reply
            .parse_json::<Value>()
            .is_ok_and(|v| v["allowed"] == true),
        Err(nacho_kernel::KernelError::ServiceNotFound(id)) if id == services::PERMISSIONS => {
            if session == "root" {
                return true;
            }
            let Ok(key) = Payload::json(
                &json!({"namespace":nacho_contracts::permissions::ZONES_NAMESPACE,"key":session}),
            ) else {
                return false;
            };
            kernel
                .call_service(services::STORAGE, "kv_get", key)
                .await
                .and_then(|p| p.parse_json::<Value>())
                .is_ok_and(|v| v.get("value").is_some_and(Value::is_null))
        }
        _ => false,
    }
}
