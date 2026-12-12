use std::sync::atomic::{AtomicU64, Ordering};

use nacho_contracts::exec::{CodeModeRunReq, CodeModeRunRes};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::session::AppendEventReq;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes};
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::{Value, json};
use worker::{Env, Request, Response};

const MCP_TOKENS_NAMESPACE: &str = "mcp_turn_tokens";
const LOOP_STATUS_NAMESPACE: &str = "loop_status";
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const CODE_EXEC: &str = "code_exec";
const API_TOKEN_SECRET: &str = "NACHO_API_TOKEN";

static NEXT_MCP_CALL_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn is_mcp_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/sessions/") else {
        return false;
    };
    let Some(session) = rest.strip_suffix("/mcp") else {
        return false;
    };
    !session.is_empty() && !session.contains('/')
}

pub(crate) async fn authorize_mcp(
    req: &Request,
    env: &Env,
    kernel: &Kernel,
    session_id: &str,
) -> bool {
    let Some(token) = bearer_token(req) else {
        return false;
    };
    if let Ok(secret) = env.secret(API_TOKEN_SECRET) {
        let expected = secret.to_string();
        if !expected.trim().is_empty() && constant_time_eq(token.as_bytes(), expected.as_bytes()) {
            return true;
        }
    }
    verify_scoped_token(kernel, session_id, &token).await
}

pub(crate) async fn handle_mcp(
    kernel: &Kernel,
    session_id: &str,
    body: Value,
) -> Result<Response, KernelError> {
    let id = body.get("id").cloned();
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = body.get("params").cloned().unwrap_or(Value::Null);
    if method.starts_with("notifications/") && id.is_none() {
        return Response::empty()
            .map(|r| r.with_status(202))
            .map_err(|e| KernelError::plugin("worker", e.to_string()));
    }
    let reply = match dispatch_mcp(kernel, session_id, method, params).await {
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
    Response::from_json(&reply)
        .map(|r| r.with_status(200))
        .map_err(|e| KernelError::plugin("worker", e.to_string()))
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
        .call_service(services::TOOLS, "list_defs", Payload::empty())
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
        invoke_codemode(kernel, session_id, arguments).await
    } else {
        invoke_standard_tool(kernel, session_id, name, arguments).await
    };
    let (mcp_reply, ok, result_val) = match outcome {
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
    Ok(mcp_reply)
}

async fn invoke_standard_tool(
    kernel: &Kernel,
    session_id: &str,
    name: &str,
    arguments: Value,
) -> Result<(Value, bool, Value), (i32, String)> {
    let req = InvokeToolReq {
        session_id: session_id.to_owned(),
        tool_name: name.to_owned(),
        arguments,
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
    let text = if res.output.is_empty() {
        res.summary.clone()
    } else {
        res.output.clone()
    };
    let ok = res.ok;
    let result_val = serde_json::to_value(&res).unwrap_or_else(|_| json!({ "ok": ok }));
    let reply = json!({
        "content": [{ "type": "text", "text": text }],
        "isError": !ok,
    });
    Ok((reply, ok, result_val))
}

async fn invoke_codemode(
    kernel: &Kernel,
    session_id: &str,
    arguments: Value,
) -> Result<(Value, bool, Value), (i32, String)> {
    let mut args = arguments;
    if let Some(obj) = args.as_object_mut() {
        obj.insert("session_id".to_owned(), Value::String(session_id.to_owned()));
    }
    let req: CodeModeRunReq =
        serde_json::from_value(args).map_err(|e| (-32602, e.to_string()))?;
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
    let ok = res.exit_code == 0;
    let text = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.stdout.clone());
    let result_val = json!({
        "ok": ok,
        "summary": if ok { "Executed code" } else { "Code execution failed" },
        "output": if res.stderr.is_empty() { res.stdout } else { format!("{}\n{}", res.stdout, res.stderr) },
        "exit_code": res.exit_code,
        "backend_used": res.backend_used,
    });
    let reply = json!({
        "content": [{ "type": "text", "text": text }],
        "isError": !ok,
    });
    Ok((reply, ok, result_val))
}

fn next_call_id() -> String {
    let n = NEXT_MCP_CALL_ID.fetch_add(1, Ordering::Relaxed);
    format!("mcp-{n}")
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

async fn verify_scoped_token(kernel: &Kernel, session_id: &str, token: &str) -> bool {
    let req = KvGetReq {
        namespace: MCP_TOKENS_NAMESPACE.to_owned(),
        key: token.to_owned(),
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

fn bearer_token(req: &Request) -> Option<String> {
    req.headers()
        .get("authorization")
        .ok()
        .flatten()
        .and_then(|header| header.strip_prefix("Bearer ").map(str::trim).map(str::to_owned))
        .filter(|t| !t.is_empty())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}
