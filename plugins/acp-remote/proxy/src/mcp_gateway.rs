use axum::Json;
use axum::body::Bytes;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use nacho_contracts::acp_remote::AcpMcpBinding;
use serde_json::{Value, json};

use crate::command_jobs::{
    CommandJob, JobState, RUN_COMMAND, UpstreamOutcome, UpstreamReply, WATCH_COMMAND,
    WATCH_DEFAULT_MS, WATCH_MAX_MS, label_arguments, wait_for_finish,
};
use crate::state::{McpContext, ProxyState};

pub(crate) async fn handle(state: ProxyState, route_key: String, body: Bytes) -> Response {
    let Some(context) = state.mcp_context(&route_key).await else {
        return crate::unauthorized();
    };
    let request = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    let method = request["method"].as_str();
    let Ok(guard) = state
        .enter_mcp(&context.logical_session_id, method == Some("tools/call"))
        .await
    else {
        return rpc_result(
            &request["id"],
            json!({"content":[{"type":"text","text":"Session paused for runtime update; will resume shortly."}],"isError":true}),
        );
    };
    if method == Some("tools/call")
        && let Some(id) = request.get("id")
    {
        let params = &request["params"];
        let args = &params["arguments"];
        match params["name"].as_str() {
            Some(RUN_COMMAND) => return run(state, (context, guard), body, id, args).await,
            Some(WATCH_COMMAND) => {
                return watch(&state, &context.logical_session_id, id, args).await;
            }
            _ => {}
        }
    }
    let outcome = post(&state.http_client, &context.binding, body).await;
    if method == Some("tools/list")
        && let UpstreamOutcome::Reply(reply) = &outcome
        && let Some(list) = inject_watch(reply)
    {
        return Json(list).into_response();
    }
    relay(outcome)
}

async fn post(client: &reqwest::Client, mcp: &AcpMcpBinding, body: Bytes) -> UpstreamOutcome {
    let request = client
        .post(&mcp.url)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .bearer_auth(&mcp.token)
        .body(body);
    match send(request).await {
        Ok(reply) => UpstreamOutcome::Reply(reply),
        Err(err) => UpstreamOutcome::Transport(err.without_url().to_string()),
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<UpstreamReply, reqwest::Error> {
    let response = request.send().await?;
    Ok(UpstreamReply {
        status: response.status(),
        content_type: response
            .headers()
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("application/json")),
        body: response.bytes().await?,
    })
}

fn relay(outcome: UpstreamOutcome) -> Response {
    match outcome {
        UpstreamOutcome::Reply(reply) => (
            reply.status,
            [(header::CONTENT_TYPE, reply.content_type)],
            reply.body,
        )
            .into_response(),
        UpstreamOutcome::Transport(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("mcp upstream failed: {err}")})),
        )
            .into_response(),
    }
}

fn inject_watch(reply: &UpstreamReply) -> Option<Value> {
    if reply.status != StatusCode::OK
        || reply
            .content_type
            .to_str()
            .ok()?
            .split(';')
            .next()?
            .trim()
            .eq_ignore_ascii_case("text/event-stream")
    {
        return None;
    }
    let mut response: Value = serde_json::from_slice(&reply.body).ok()?;
    let tools = response.pointer_mut("/result/tools")?.as_array_mut()?;
    if !tools.iter().any(|t| t["name"] == RUN_COMMAND)
        || tools.iter().any(|t| t["name"] == WATCH_COMMAND)
    {
        return None;
    }
    tools.push(json!({
        "name": WATCH_COMMAND,
        "description": "Wait for a background run_command without running it again. Use wait_ms 0 to poll.",
        "inputSchema": {"type":"object","required":["job_id"],"properties":{
            "job_id":{"type":"string"},
            "wait_ms":{"type":"integer","minimum":0,"maximum":WATCH_MAX_MS,"default":WATCH_DEFAULT_MS}
        }}
    }));
    Some(response)
}

async fn run(
    state: ProxyState,
    (context, guard): (McpContext, Option<crate::pause::Guard>),
    body: Bytes,
    id: &Value,
    args: &Value,
) -> Response {
    let job = match state
        .command_jobs
        .create(context.logical_session_id, label_arguments(args))
    {
        Ok(job) => job,
        Err(err) => return rpc_error(id, -32603, &err),
    };
    let rx = job.state.subscribe();
    let task = job.clone();
    tokio::spawn(async move {
        let _guard = guard;
        task.finish(post(&state.mcp_client, &context.binding, body).await);
    });
    let cutoff = state.mcp_foreground_cutoff.as_millis() as u64;
    match wait_for_finish(rx, cutoff).await {
        JobState::Finished { outcome, .. } => {
            state.command_jobs.remove(&job.id);
            relay(outcome)
        }
        JobState::Running => rpc_result(id, running(&job, "foreground_wait_ms", cutoff)),
    }
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

fn rpc_result(id: &Value, result: Value) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

fn tool_result(text: String, structured: Value, error: bool) -> Value {
    json!({"content":[{"type":"text","text":text}],"structuredContent":structured,"isError":error})
}

fn running(job: &CommandJob, metric: &str, ms: u64) -> Value {
    let args = json!({"job_id":job.id,"wait_ms":WATCH_DEFAULT_MS});
    let text = format!(
        "status: running\njob_id: {}\n{metric}: {ms}\ncommand: {}\nDo not re-run this command. Call {WATCH_COMMAND} with {args}",
        job.id, job.label
    );
    tool_result(
        text,
        json!({"status":"running","job_id":job.id,(metric):ms,
        "watch_tool":WATCH_COMMAND,"watch_arguments":args}),
        false,
    )
}

async fn watch(state: &ProxyState, owner: &str, id: &Value, args: &Value) -> Response {
    let Some(key) = args["job_id"].as_str().filter(|s| !s.trim().is_empty()) else {
        return rpc_error(id, -32602, "watch_command requires job_id");
    };
    let Some(job) = state.command_jobs.lookup(owner, key) else {
        return rpc_result(
            id,
            tool_result(
                format!("status: unknown_job\njob_id: {key}"),
                json!({"status":"unknown_job","job_id":key}),
                true,
            ),
        );
    };
    let wait = args["wait_ms"]
        .as_f64()
        .map_or(WATCH_DEFAULT_MS, |ms| ms as u64)
        .min(WATCH_MAX_MS);
    let result = match wait_for_finish(job.state.subscribe(), wait).await {
        JobState::Running => running(&job, "elapsed_ms", job.started.elapsed().as_millis() as u64),
        JobState::Finished {
            outcome,
            elapsed_ms,
            ..
        } => finished(key, elapsed_ms, outcome),
    };
    rpc_result(id, result)
}

fn finished(key: &str, ms: u64, outcome: UpstreamOutcome) -> Value {
    let failed = |reason: &str, detail: String| {
        tool_result(
            format!(
                "status: upstream_failed\njob_id: {key}\nreason: {reason}\nelapsed_ms: {ms}\n{detail}"
            ),
            json!({"status":"upstream_failed","job_id":key,"reason":reason,"elapsed_ms":ms}),
            true,
        )
    };
    let reply = match outcome {
        UpstreamOutcome::Transport(err) => return failed("disconnected", err),
        UpstreamOutcome::Reply(reply) => reply,
    };
    if reply.status != StatusCode::OK {
        let excerpt: String = String::from_utf8_lossy(&reply.body)
            .chars()
            .take(240)
            .collect();
        return failed("upstream_http", format!("HTTP {}: {excerpt}", reply.status));
    }
    let mut response = serde_json::from_slice::<Value>(&reply.body).unwrap_or_default();
    if let Some(error) = response.get("error") {
        return failed("upstream_error", error.to_string());
    }
    if !response["result"].is_object() {
        return failed("invalid_response", "Missing MCP result".to_owned());
    }
    completed(response["result"].take(), key, ms)
}

fn completed(mut result: Value, key: &str, ms: u64) -> Value {
    let code = result
        .pointer("/structuredContent/exit_code")
        .and_then(Value::as_i64)
        .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    let text = format!("status: completed\njob_id: {key}\nexit_code: {code}\nelapsed_ms: {ms}");
    if !result["content"].is_array() {
        result["content"] = json!([]);
    }
    if let Some(content) = result["content"].as_array_mut() {
        content.push(json!({"type":"text","text":text}));
    }
    let structured = &mut result["structuredContent"];
    if !structured.is_object() {
        *structured = json!({});
    }
    structured["status"] = json!("completed");
    structured["job_id"] = json!(key);
    structured["elapsed_ms"] = json!(ms);
    result
}
