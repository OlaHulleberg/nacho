use std::path::PathBuf;
use std::process::Stdio;

use nacho_contracts::acp_remote::{AcpMcpBinding, AcpProxyTurnReq};
use nacho_contracts::llm::PermissionMode;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

use crate::cli_stream::{
    StreamCollector, apply_mcp_delivery, apply_permission_mode, apply_tool_lockdown, effort_str,
    write_temp_image,
};
use crate::state::{ProxyState, WarmRpcProcess};

struct RpcTurnIo<'a> {
    proc: WarmRpcProcess,
    tx: &'a mpsc::UnboundedSender<Value>,
    cancel_rx: oneshot::Receiver<()>,
    permission_mode: PermissionMode,
    disable_default_tools: bool,
}

pub(crate) async fn run_thread_rpc(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: oneshot::Receiver<()>,
) -> Result<String, String> {
    let loopback = state.loopback_mcp(&req.session_id, req.mcp.as_ref()).await;
    let match_key = rpc_match_key(req, loopback.as_ref());
    let proc = take_or_spawn_rpc(state, req, loopback.as_ref(), &match_key).await?;
    let mut io = RpcTurnIo {
        proc,
        tx,
        cancel_rx,
        permission_mode: req.permission_mode,
        disable_default_tools: req.ephemeral || (req.harness.disable_default_tools && req.mcp.is_some()),
    };
    let turn_res = execute_rpc_turn(state, req, &mut io).await;
    if req.ephemeral {
        let _ = io.proc.child.kill().await;
        return turn_res;
    }
    match turn_res {
        Ok(answer) => {
            if io.proc.is_alive() {
                state.put_warm_rpc(&req.session_id, io.proc).await;
            }
            Ok(answer)
        }
        Err(err) => {
            let _ = io.proc.child.kill().await;
            Err(err)
        }
    }
}

async fn execute_rpc_turn(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut RpcTurnIo<'_>,
) -> Result<String, String> {
    if io.proc.next_rpc_id == 1 {
        let init_id = io.proc.next_id();
        send_rpc(
            &mut io.proc.stdin,
            init_id,
            "initialize",
            json!({ "clientInfo": { "name": "nacho-acp-proxy", "version": "0.1.0" } }),
        )
        .await?;
        let _ = read_rpc_reply(io, init_id)
            .await
            .map_err(RpcReplyErr::into_message)?;
        send_json_line(
            &mut io.proc.stdin,
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} }),
        )
        .await?;
    }
    let thread_id = ensure_thread(state, req, io).await?;
    let (turn_params, turn_temp_files) = build_turn_params(req, &thread_id)?;
    let _ = io.tx.send(json!({ "type": "status", "detail": "Thinking..." }));
    let turn_req_id = io.proc.next_id();
    send_rpc(&mut io.proc.stdin, turn_req_id, "turn/start", turn_params).await?;
    let res = read_turn_stream(io, turn_req_id).await;
    for path in &turn_temp_files {
        let _ = std::fs::remove_file(path);
    }
    res
}

pub(crate) fn rpc_match_key(req: &AcpProxyTurnReq, mcp: Option<&AcpMcpBinding>) -> String {
    let modes = &req.harness.launch.permission_modes;
    let binding = modes
        .get(&req.permission_mode)
        .or_else(|| modes.get(&PermissionMode::Supervised));
    let binding_args = binding.map(|b| b.args.join(",")).unwrap_or_default();
    let thread_params = binding
        .map(|b| {
            b.params
                .iter()
                .filter(|(k, _)| k.as_str() != "approvalPolicy")
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let mcp_name = mcp.map(|m| m.server_name.as_str()).unwrap_or("");
    format!(
        "{}|{}|{}|{}|{}",
        req.harness.id, req.harness.disable_default_tools, binding_args, thread_params, mcp_name
    )
}

async fn take_or_spawn_rpc(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    loopback: Option<&AcpMcpBinding>,
    match_key: &str,
) -> Result<WarmRpcProcess, String> {
    if req.ephemeral {
        return spawn_rpc_process(req, None, match_key);
    }
    let mut warm = state.take_warm_rpc(&req.session_id).await;
    let reusable = warm
        .as_mut()
        .is_some_and(|p| p.matches(&req.harness.command, match_key) && p.is_alive());
    if reusable
        && let Some(proc) = warm
    {
        return Ok(proc);
    }
    drop(warm);
    spawn_rpc_process(req, loopback, match_key)
}

fn spawn_rpc_process(
    req: &AcpProxyTurnReq,
    loopback: Option<&AcpMcpBinding>,
    match_key: &str,
) -> Result<WarmRpcProcess, String> {
    let mut args = req.harness.launch.base_args.clone();
    let mut env = Vec::new();
    let mut temp_files = Vec::new();
    apply_tool_lockdown(req, loopback, false, &mut args, &mut env);
    apply_permission_mode(req, loopback, &mut args, &mut env);
    if let Some(path) = apply_mcp_delivery(req, loopback, &mut args, &mut env)? {
        temp_files.push(path);
    }
    args.extend(req.harness.args.iter().cloned());
    let extra = &req.harness.launch.extra_path_dirs;
    let mut cmd = Command::new(crate::auth::resolve_binary_with(&req.harness.command, extra));
    cmd.args(&args)
        .env("PATH", crate::auth::extended_path_with(extra))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::auth::apply_saved_env(&mut cmd, &req.harness.id);
    for (k, v) in env {
        cmd.env(k, v);
    }
    crate::complete::apply_env(&mut cmd, req);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{}`: {e}", req.harness.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "rpc stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "rpc stdout unavailable".to_owned())?;
    Ok(WarmRpcProcess {
        command: req.harness.command.clone(),
        match_key: match_key.to_owned(),
        child,
        stdin,
        reader: BufReader::new(stdout).lines(),
        next_rpc_id: 1,
        open_thread_id: None,
        temp_files,
    })
}

async fn ensure_thread(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut RpcTurnIo<'_>,
) -> Result<String, String> {
    let existing = if req.ephemeral || req.fresh {
        None
    } else {
        match state.external_id(&req.session_id).await {
            Some(id) => Some(id),
            None => req.external_session_id.clone(),
        }
    };
    if let Some(ref ext_id) = existing
        && io.proc.open_thread_id.as_deref() == Some(ext_id.as_str())
    {
        return Ok(ext_id.clone());
    }
    if let Some(ext_id) = existing {
        let resume_id = io.proc.next_id();
        let params = build_thread_resume_params(req, &ext_id);
        send_rpc(&mut io.proc.stdin, resume_id, "thread/resume", params).await?;
        match read_rpc_reply(io, resume_id).await {
            Ok(_) => {
                io.proc.open_thread_id = Some(ext_id.clone());
                return Ok(ext_id);
            }
            Err(RpcReplyErr::Server(_)) => {}
            Err(RpcReplyErr::Fatal(err)) => return Err(err),
        }
    }
    let start_id = io.proc.next_id();
    let params = build_thread_start_params(req);
    send_rpc(&mut io.proc.stdin, start_id, "thread/start", params).await?;
    let res = read_rpc_reply(io, start_id)
        .await
        .map_err(RpcReplyErr::into_message)?;
    let thread_id = res
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "thread/start did not return thread.id".to_owned())?;
    if !req.ephemeral {
        state.set_external_id(&req.session_id, thread_id.clone()).await;
        io.proc.open_thread_id = Some(thread_id.clone());
    }
    Ok(thread_id)
}

fn apply_permission_params(req: &AcpProxyTurnReq, obj: &mut Map<String, Value>) {
    let modes = &req.harness.launch.permission_modes;
    let Some(binding) = modes
        .get(&req.permission_mode)
        .or_else(|| modes.get(&PermissionMode::Supervised))
    else {
        return;
    };
    for (k, v) in &binding.params {
        obj.insert(k.clone(), Value::String(v.clone()));
    }
}

fn build_thread_start_params(req: &AcpProxyTurnReq) -> Value {
    let mut obj = Map::new();
    obj.insert("cwd".to_owned(), Value::String("/tmp".to_owned()));
    if let Some(model) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if let Some(sys) = req
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        obj.insert(
            "baseInstructions".to_owned(),
            Value::String(sys.to_owned()),
        );
    }
    apply_permission_params(req, &mut obj);
    if req.ephemeral {
        obj.extend(req.harness.launch.ephemeral_thread_params.clone());
    }
    Value::Object(obj)
}

fn build_thread_resume_params(req: &AcpProxyTurnReq, thread_id: &str) -> Value {
    let mut obj = Map::new();
    obj.insert("threadId".to_owned(), Value::String(thread_id.to_owned()));
    obj.insert("cwd".to_owned(), Value::String("/tmp".to_owned()));
    if let Some(model) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    apply_permission_params(req, &mut obj);
    Value::Object(obj)
}

fn build_turn_params(
    req: &AcpProxyTurnReq,
    thread_id: &str,
) -> Result<(Value, Vec<PathBuf>), String> {
    let mut input = Vec::with_capacity(req.images.len() + 1);
    let mut temp_files = Vec::new();
    for (idx, img) in req.images.iter().enumerate() {
        let path = write_temp_image(&req.session_id, req.turn_id, idx, img)?;
        input.push(json!({
            "type": "localImage",
            "path": path.to_string_lossy(),
        }));
        temp_files.push(path);
    }
    input.push(json!({ "type": "text", "text": req.prompt }));
    let mut obj = Map::new();
    obj.insert("threadId".to_owned(), Value::String(thread_id.to_owned()));
    obj.insert("input".to_owned(), Value::Array(input));
    if let Some(model) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if let Some(effort) = req.reasoning_effort {
        let level = match effort_str(effort) {
            "max" => "xhigh",
            other => other,
        };
        obj.insert("effort".to_owned(), Value::String(level.to_owned()));
    }
    if let Some(binding) = req
        .harness
        .launch
        .permission_modes
        .get(&req.permission_mode)
        && let Some(policy) = binding.params.get("approvalPolicy")
    {
        obj.insert("approvalPolicy".to_owned(), Value::String(policy.clone()));
    }
    Ok((Value::Object(obj), temp_files))
}

enum RpcReplyErr {
    Server(String),
    Fatal(String),
}

impl RpcReplyErr {
    fn into_message(self) -> String {
        match self {
            Self::Server(msg) | Self::Fatal(msg) => msg,
        }
    }
}

async fn read_rpc_reply(io: &mut RpcTurnIo<'_>, target_id: u64) -> Result<Value, RpcReplyErr> {
    loop {
        let line = next_line_or_cancel(io).await.map_err(RpcReplyErr::Fatal)?;
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if handle_server_request(io, &val)
            .await
            .map_err(RpcReplyErr::Fatal)?
        {
            continue;
        }
        if val.get("id").and_then(Value::as_u64) == Some(target_id) {
            if let Some(err) = val.get("error") {
                return Err(RpcReplyErr::Server(format_rpc_error(err)));
            }
            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

async fn read_turn_stream(io: &mut RpcTurnIo<'_>, turn_req_id: u64) -> Result<String, String> {
    let mut collector = StreamCollector::default();
    loop {
        let line = next_line_or_cancel(io).await?;
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if handle_server_request(io, &val).await? {
            continue;
        }
        if val.get("id").and_then(Value::as_u64) == Some(turn_req_id) {
            if let Some(err) = val.get("error") {
                return Err(format_rpc_error(err));
            }
            continue;
        }
        if handle_rpc_notification(&val, io.tx, &mut collector) {
            break;
        }
    }
    if let Some(err) = collector.last_error
        && collector.accumulated.is_empty()
    {
        return Err(err);
    }
    Ok(collector.accumulated)
}

fn handle_rpc_notification(
    val: &Value,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) -> bool {
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return false;
    };
    let params = val.get("params").unwrap_or(&Value::Null);
    match method {
        "turn/started" => {
            let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
        }
        "item/agentMessage/delta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                collector.streamed_partial = true;
                collector.push_delta(delta, tx);
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                let _ = tx.send(json!({ "type": "thinking", "detail": delta }));
            }
        }
        "item/started" => handle_item_started(params.get("item"), tx, collector),
        "item/completed" => handle_item_completed(params.get("item"), tx, collector),
        "thread/tokenUsage/updated" => emit_rpc_token_usage(params, tx),
        "account/rateLimits/updated" => emit_rpc_rate_limits(params, tx),
        "error" => {
            if let Some(msg) = params
                .pointer("/error/message")
                .or_else(|| params.get("message"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                collector.last_error = Some(msg.to_owned());
            }
        }
        "turn/completed" => {
            if let Some(msg) = params
                .pointer("/turn/error/message")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                collector.last_error = Some(msg.to_owned());
            }
            return true;
        }
        _ => {}
    }
    false
}

fn emit_rpc_token_usage(params: &Value, tx: &mpsc::UnboundedSender<Value>) {
    let bucket = params
        .pointer("/tokenUsage/last")
        .or_else(|| params.pointer("/tokenUsage/total"))
        .or_else(|| params.get("last"))
        .or_else(|| params.get("usage"))
        .unwrap_or(params);
    let input = first_u64(bucket, &["inputTokens", "input_tokens"]);
    let cached = first_u64(bucket, &["cachedInputTokens", "cached_input_tokens"]);
    let output = first_u64(bucket, &["outputTokens", "output_tokens"]);
    let reasoning = first_u64(bucket, &["reasoningOutputTokens", "reasoning_tokens"]);
    if input == 0 && cached == 0 && output == 0 && reasoning == 0 {
        return;
    }
    let _ = tx.send(json!({
        "type": "usage",
        "input_tokens": input,
        "cached_input_tokens": cached,
        "cache_write_tokens": 0,
        "output_tokens": output,
        "reasoning_tokens": reasoning,
        "reported_cost_usd": Value::Null,
    }));
}

fn emit_rpc_rate_limits(params: &Value, tx: &mpsc::UnboundedSender<Value>) {
    let windows = crate::usage_parse::parse_jsonrpc_rate_limits_windows(params);
    if !windows.is_empty() {
        let _ = tx.send(json!({ "type": "rate_limits", "windows": windows }));
    }
}

fn first_u64(obj: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_u64))
        .unwrap_or(0)
}

fn handle_item_started(
    item: Option<&Value>,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    let Some(item) = item else {
        return;
    };
    match item.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
        }
        Some("mcpToolCall") => {
            collector.saw_tool_since_text = true;
            let _ = tx.send(json!({
                "type": "tool_call",
                "tool": item.get("tool").cloned().unwrap_or(Value::Null),
                "arguments": item.get("arguments").cloned().unwrap_or(Value::Null),
            }));
        }
        Some("commandExecution") => {
            collector.saw_tool_since_text = true;
            let _ = tx.send(json!({
                "type": "tool_call",
                "tool": "run_command",
                "arguments": item.get("command").cloned().unwrap_or(Value::Null),
            }));
        }
        _ => {}
    }
}

fn handle_item_completed(
    item: Option<&Value>,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
) {
    let Some(item) = item else {
        return;
    };
    match item.get("type").and_then(Value::as_str) {
        Some("mcpToolCall") => {
            collector.saw_tool_since_text = true;
            let tool = item.get("tool").cloned().unwrap_or(Value::Null);
            if let Some(res) = item.get("result") {
                let _ = tx.send(json!({ "type": "tool_result", "tool": tool, "output": res }));
            }
        }
        Some("agentMessage") => {
            let had_partial = collector.streamed_partial;
            collector.streamed_partial = false;
            if !had_partial
                && let Some(text) = item.get("text").and_then(Value::as_str)
            {
                collector.push_delta(text, tx);
            }
        }
        _ => {}
    }
}

async fn handle_server_request(io: &mut RpcTurnIo<'_>, val: &Value) -> Result<bool, String> {
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Some(req_id) = val.get("id") else {
        return Ok(false);
    };
    let reply = build_approval_reply(req_id, method, io.permission_mode, io.disable_default_tools);
    send_json_line(&mut io.proc.stdin, &reply).await?;
    Ok(true)
}

fn build_approval_reply(
    req_id: &Value,
    method: &str,
    mode: PermissionMode,
    disable_default_tools: bool,
) -> Value {
    let allow = match method {
        "item/fileChange/requestApproval" => {
            !disable_default_tools
                && matches!(
                    mode,
                    PermissionMode::FullAccess
                        | PermissionMode::Auto
                        | PermissionMode::AutoAcceptEdits
                )
        }
        "item/commandExecution/requestApproval" => {
            !disable_default_tools
                && matches!(mode, PermissionMode::FullAccess | PermissionMode::Auto)
        }
        _ => matches!(mode, PermissionMode::FullAccess | PermissionMode::Auto),
    };
    let decision = if allow { "accept" } else { "decline" };
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": { "decision": decision },
    })
}

fn format_rpc_error(err: &Value) -> String {
    err.get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("RPC error: {err}"))
}

async fn next_line_or_cancel(io: &mut RpcTurnIo<'_>) -> Result<String, String> {
    tokio::select! {
        _ = &mut io.cancel_rx => Err("turn cancelled".to_owned()),
        res = io.proc.reader.next_line() => match res {
            Ok(Some(line)) => Ok(line),
            Ok(None) => Err("JSON-RPC process closed stdout unexpectedly".to_owned()),
            Err(e) => Err(format!("JSON-RPC stdout read failed: {e}")),
        }
    }
}

async fn send_rpc(
    stdin: &mut ChildStdin,
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), String> {
    send_json_line(
        stdin,
        &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
    )
    .await
}

async fn send_json_line(stdin: &mut ChildStdin, msg: &Value) -> Result<(), String> {
    let line = format!("{msg}\n");
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("failed writing RPC line: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("failed flushing RPC line: {e}"))
}
