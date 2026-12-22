use nacho_contracts::acp_remote::AcpProxyTurnReq;
use nacho_contracts::agent::ExternalSteerReq;
use nacho_contracts::llm::{ImageAttachment, PermissionMode};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::acp_stdio::{
    acp_match_key, build_agent_request_reply, compose_prompt, resolve_resume_id, send_json_line,
    send_rpc, spawn_acp_process,
};
use crate::state::{ProxyState, WarmAcpProcess};
use crate::steering::Steering;

type Events = mpsc::UnboundedSender<Value>;

pub(crate) async fn run(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &Events,
    cancel: oneshot::Receiver<()>,
    program: &str,
) -> Result<String, String> {
    let mut launch = req.clone();
    launch.harness.command = program.to_owned();
    tokio::select! {
        _ = cancel => Err("turn cancelled".to_owned()),
        result = run_turn(state, &launch, tx) => result,
    }
}

async fn run_turn(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &Events,
) -> Result<String, String> {
    let (mut proc, sid) = acquire(state, req).await?;
    state.set_external_id(&req.session_id, sid.clone()).await;
    let message = blocks(&compose_prompt(req), &req.images);
    let params = json!({"sessionId":sid,"message":message});
    let started = call(&mut proc, req.permission_mode, "turn/start", params).await?;
    let turn = started["turn"]["id"].as_str().ok_or("missing turn ID")?;
    let mut steering = Steering::open(state, req, tx, proc.supports_steering).await;
    let mut output = Output::default();
    loop {
        tokio::select! {
            Some(input) = steering.rx.recv() => {
                steer(&mut proc, &sid, turn, &mut steering, input).await?;
            }
            next = read(&mut proc) => {
                let frame = next?;
                if answer_request(&mut proc, req.permission_mode, &frame).await?
                    || steering.rpc_reply(&frame, false)
                    || frame["params"]["sessionId"] != sid
                {
                    continue;
                }
                if output.observe(tx, &frame, turn, &mut steering)? {
                    break;
                }
            }
        }
    }
    state.put_warm_acp(&req.session_id, proc).await;
    if let Some(usage) = output.usage {
        let _ = tx.send(usage);
    }
    Ok(output.answer)
}

async fn acquire(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
) -> Result<(WarmAcpProcess, String), String> {
    let key = format!(
        "{}|{:?}|{:?}",
        acp_match_key(req, &[]),
        req.model,
        req.reasoning_effort_value
    );
    let resume = resolve_resume_id(state, req).await;
    if let Some(mut proc) = state.take_warm_acp(&req.session_id).await {
        if let Some(sid) = &resume
            && proc.matches(&req.harness.command, &key)
            && proc.open_session_id.as_ref() == Some(sid)
            && proc.is_alive()
        {
            return Ok((proc, sid.clone()));
        }
        proc.kill_and_reap().await;
    }
    let mut proc = spawn_acp_process(req, &[], &key).await?;
    initialize(&mut proc, req.permission_mode).await?;
    open(state, req, proc, resume).await
}

async fn initialize(proc: &mut WarmAcpProcess, mode: PermissionMode) -> Result<(), String> {
    let init = call(
        proc,
        mode,
        "initialize",
        json!({
            "clientInfo":{"name":"nacho","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"turnSteered":true}
        }),
    )
    .await?;
    proc.supports_steering = init["protocolVersion"].as_u64().is_some_and(|v| v >= 1);
    send_json_line(
        &mut proc.stdin,
        &json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
    )
    .await
}

async fn open(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    mut proc: WarmAcpProcess,
    resume: Option<String>,
) -> Result<(WarmAcpProcess, String), String> {
    let config = agent_config(state, req).await;
    let opened = open_session(&mut proc, req, &config, resume.as_deref()).await?;
    let sid = opened["state"]["session"]["id"]
        .as_str()
        .ok_or("missing session ID")?
        .to_owned();
    proc.open_session_id = Some(sid.clone());
    Ok((proc, sid))
}

async fn open_session(
    proc: &mut WarmAcpProcess,
    req: &AcpProxyTurnReq,
    config: &Value,
    resume: Option<&str>,
) -> Result<Value, String> {
    let mode = req.permission_mode;
    if let Some(id) = resume {
        let params = json!({"sessionId":id,"agentConfig":config});
        let reply = exchange(proc, mode, "session/resume", params).await?;
        if !missing_session(&reply["error"]) {
            let opened = result("session/resume", reply)?;
            if req.model.is_some() || req.reasoning_effort_value.is_some() {
                call(proc, mode, "config/model/write", json!({
                    "sessionId":id, "modelAlias":req.model, "reasoningEffort":req.reasoning_effort_value,
                    "sessionOnly":true
                })).await?;
            }
            return Ok(opened);
        }
    }
    call(
        proc,
        mode,
        "session/start",
        json!({
            "agentConfig":config,"model":req.model,"reasoningEffort":req.reasoning_effort_value,
            "sessionOnly":true
        }),
    )
    .await
}

fn missing_session(error: &Value) -> bool {
    let reason = error["data"]["harnessCode"].as_str();
    reason == Some("session_not_found")
        || (error["code"] == "not_found" && reason.is_none())
        || (error["code"] == "invalid_params"
            && error["data"]["issues"].as_array().is_some_and(|issues| {
                !issues.is_empty() && issues.iter().all(|issue| issue["path"][0] == "sessionId")
            }))
}

async fn agent_config(state: &ProxyState, req: &AcpProxyTurnReq) -> Value {
    let mode = req
        .harness
        .launch
        .permission_modes
        .get(&req.permission_mode)
        .and_then(|binding| binding.acp_mode_id.as_ref());
    let mut config = json!({
        "cwd":crate::standby_pool::current_cwd(), "headless":true, "approvalPolicy":mode
    });
    let server = state.loopback_mcp(&req.session_id, req.mcp.as_ref()).await;
    if let Some(mcp) = server.as_ref() {
        config["mcpServers"] = json!([{
            "name":mcp.server_name,"url":mcp.url,"transport":"http",
            "headers":{"Authorization":format!("Bearer {}",mcp.token)}
        }]);
    }
    if req.harness.disable_default_tools {
        if let Some(mcp) = server {
            let name = mcp.server_name;
            config["enabledTools"] = json!([format!("{name}_*"), format!("mcp_{name}.*")]);
        } else {
            config["disabledTools"] = json!(["*"]);
        }
    }
    config
}

async fn read(proc: &mut WarmAcpProcess) -> Result<Value, String> {
    let line = proc
        .reader
        .next_line()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("session server closed")?;
    serde_json::from_str(&line).map_err(|e| e.to_string())
}

async fn answer_request(
    proc: &mut WarmAcpProcess,
    mode: PermissionMode,
    frame: &Value,
) -> Result<bool, String> {
    let (Some(method), Some(id)) = (frame["method"].as_str(), frame.get("id")) else {
        return Ok(false);
    };
    let reply = match method {
        "session/request_permission" => {
            build_agent_request_reply(id, method, frame.get("params"), mode)
        }
        "callback/call" => json!({
            "jsonrpc":"2.0", "id":id,
            "result":{"callbackId":frame["params"]["callback"]["callbackId"],"accepted":false}
        }),
        _ => json!({
            "jsonrpc":"2.0", "id":id,
            "error":{"code":"method_not_found","message":"Unsupported client method"}
        }),
    };
    send_json_line(&mut proc.stdin, &reply).await?;
    Ok(true)
}

async fn exchange(
    proc: &mut WarmAcpProcess,
    mode: PermissionMode,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let id = proc.next_id();
    send_rpc(&mut proc.stdin, id, method, params).await?;
    loop {
        let reply = read(proc).await?;
        if !answer_request(proc, mode, &reply).await? && reply["id"] == id {
            return Ok(reply);
        }
    }
}

fn result(method: &str, mut reply: Value) -> Result<Value, String> {
    if let Some(err) = reply.get("error") {
        return Err(format!("{method}: {}", err["message"]));
    }
    Ok(reply["result"].take())
}

async fn call(
    proc: &mut WarmAcpProcess,
    mode: PermissionMode,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    result(method, exchange(proc, mode, method, params).await?)
}

fn blocks(prompt: &str, images: &[ImageAttachment]) -> Vec<Value> {
    let mut content: Vec<_> = images
        .iter()
        .map(|img| {
            json!({
                "type":"image","attachment":{"alias":img.name,"mimeType":img.mime_type,
                    "source":{"kind":"inline","data":img.data_base64}}
            })
        })
        .collect();
    content.push(json!({"type":"text","text":prompt}));
    content
}

async fn steer(
    proc: &mut WarmAcpProcess,
    sid: &str,
    turn: &str,
    steering: &mut Steering,
    input: ExternalSteerReq,
) -> Result<(), String> {
    let id = proc.next_id();
    steering.track(&input, input.id.clone(), Some(id));
    send_rpc(&mut proc.stdin,id,"turn/steer",json!({
        "sessionId":sid,"expectedTurnId":turn,"deliveryId":input.id,"clientUserMessageId":input.id,
        "message":blocks(&input.prompt,&input.images)
    })).await
}

#[derive(Default)]
struct Output {
    entry: Option<String>,
    answer: String,
    usage: Option<Value>,
}

impl Output {
    fn observe(
        &mut self,
        tx: &Events,
        frame: &Value,
        turn: &str,
        steering: &mut Steering,
    ) -> Result<bool, String> {
        let params = &frame["params"];
        match frame["method"].as_str() {
            Some("turn/steered") if params["turnId"] == turn => {
                if let Some(id) = params["deliveryId"]
                    .as_str()
                    .or(params["messageEntryId"].as_str())
                {
                    steering.receipt(id, true);
                }
            }
            Some("turn/completed") if params["turn"]["id"] == turn => {
                return match params["turn"]["status"].as_str() {
                    Some("completed") => Ok(true),
                    Some("interrupted") => Err("turn cancelled".to_owned()),
                    _ => Err(params["turn"]["error"]["message"]
                        .as_str()
                        .unwrap_or("turn failed")
                        .to_owned()),
                };
            }
            Some("history/entryAdded") if params["entry"]["turnId"] == turn => {
                self.add_entry(tx, &params["entry"]);
            }
            Some("session/statsUpdated") => {
                let stats = &params["stats"];
                self.usage = Some(json!({
                    "type":"usage","input_tokens":stats["lastTurnPromptTokens"],
                    "output_tokens":stats["lastTurnCompletionTokens"],
                    "cached_input_tokens":stats["lastTurnCachedTokens"],
                    "context_used":stats["contextTokens"],"context_window":params["contextWindow"]
                }));
            }
            Some("history/entryUpdated")
                if self.entry.is_some() && self.entry.as_deref() == params["entryId"].as_str() =>
            {
                for patch in params["patch"].as_array().into_iter().flatten() {
                    self.patch(tx, patch);
                }
            }
            _ => {}
        }
        Ok(false)
    }

    fn add_entry(&mut self, tx: &Events, entry: &Value) {
        if entry["role"] == "assistant" || entry["type"] == "effect" {
            if !self.answer.trim().is_empty() {
                let _ = tx.send(json!({"type":"assistant_segment","text":self.answer}));
            }
            self.entry = None;
            self.answer.clear();
        }
        if entry["role"] == "assistant" {
            self.entry = entry["id"].as_str().map(String::from);
            self.append(tx, &entry["content"]);
        } else if entry["type"] == "effect" {
            let _ = tx.send(json!({"type":"tool_call","tool":entry["title"]}));
        } else if entry["type"] == "reasoning" {
            let _ = tx.send(json!({"type":"status","detail":"Thinking..."}));
        }
    }

    fn patch(&mut self, tx: &Events, op: &Value) {
        let path = op["path"].as_str().unwrap_or_default();
        if path == "/content" && op["op"] == "replace" {
            self.answer.clear();
            self.append(tx, &op["value"]);
        } else if (path.starts_with("/content/") && op["op"] == "add")
            || (op["op"] == "append" && (path == "/content" || path.ends_with("/text")))
        {
            self.append(tx, &op["value"]);
        }
    }

    fn append(&mut self, tx: &Events, block: &Value) {
        if let Some(list) = block.as_array() {
            for item in list {
                self.append(tx, item);
            }
        } else if let Some(text) = block
            .as_str()
            .or_else(|| block["text"].as_str().filter(|_| block["type"] == "text"))
        {
            self.answer.push_str(text);
            let _ = tx.send(json!({"type":"delta","text":text}));
        }
    }
}

#[test]
fn resume_fallback_is_limited_to_missing_or_invalid_session_ids() {
    assert!(missing_session(&json!({"code":"not_found"})));
    assert!(missing_session(&json!({
        "code":"invalid_params","data":{"issues":[{"path":["sessionId"]}]}
    })));
    assert!(!missing_session(&json!({
        "code":"invalid_params","data":{"issues":[{"path":["sessionId"]},{"path":["agentConfig"]}]}
    })));
    assert!(!missing_session(&json!({
        "code":"not_found","data":{"harnessCode":"model_not_found"}
    })));
    assert!(!missing_session(&json!({"code":"forbidden"})));
    assert!(!missing_session(&json!({"code":"internal_error"})));
}
