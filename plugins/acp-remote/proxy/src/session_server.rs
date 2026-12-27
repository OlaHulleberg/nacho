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
use crate::vibe_events::{Projection, Step};

type Events = mpsc::UnboundedSender<Value>;

pub(crate) async fn run(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &Events,
    cancel: oneshot::Receiver<()>,
    program: &str,
) -> crate::turn::Outcome {
    let mut cancel = cancel;
    let (mut proc, sid) = prepare(state, req, tx, &mut cancel, program).await?;
    let started = start_turn(&mut proc, req, &sid, &mut cancel).await?;
    let turn = started["turn"]["id"].as_str().ok_or("missing turn ID")?;
    let mut stream = Stream {
        tx,
        mode: req.permission_mode,
        cancel: &mut cancel,
        decisions: crate::decisions::Decisions::new(state, req),
        callbacks: std::collections::HashSet::new(),
        replies: std::collections::HashMap::new(),
        output: Projection::new(proc.projection.take(), turn),
        steering: Steering::open(state, req, tx, proc.supports_steering).await,
    };
    let end = stream.read_turn(&mut proc, &started["turn"]).await;
    stream.decisions.close().await;
    let current = stream.output.id().to_owned();
    state
        .set_external_id(&req.session_id, current.clone())
        .await;
    let (session, reply) = stream.output.finish(tx, &end);
    *proc.projection = session;
    proc.open_session_id = Some(current);
    if reply.stop.is_none() && proc.is_alive() {
        state.put_warm_acp(&req.session_id, proc).await;
    } else {
        proc.kill_and_reap().await;
    }
    Ok(reply)
}

async fn prepare(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &Events,
    cancel: &mut oneshot::Receiver<()>,
    program: &str,
) -> Result<(WarmAcpProcess, String), String> {
    let mut launch = req.clone();
    launch.harness.command = program.to_owned();
    let (mut proc, mut sid) = tokio::select! {
        _=&mut *cancel=>return Err("turn cancelled".to_owned()),
        result=acquire(state,&launch)=>result?,
    };
    state.set_external_id(&req.session_id, sid.clone()).await;
    proc.projection.early.extend(proc.reader.wake(tx).await);
    if proc.projection.recovering.is_some() {
        sid = follow_previous(state, req, &mut proc, tx, cancel).await?;
        state.set_external_id(&req.session_id, sid.clone()).await;
    }
    Ok((proc, sid))
}

async fn follow_previous(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    proc: &mut WarmAcpProcess,
    tx: &Events,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<String, String> {
    let previous = proc
        .projection
        .recovering
        .take()
        .ok_or("Missing active turn")?;
    crate::turn::status(tx, "Finishing the previous turn...");
    let (sink, _) = mpsc::unbounded_channel();
    let mut stream = Stream {
        tx: &sink,
        mode: req.permission_mode,
        cancel,
        decisions: crate::decisions::Decisions::new(state, req),
        callbacks: Default::default(),
        replies: Default::default(),
        output: Projection::new(proc.projection.take(), &previous),
        steering: Steering::detached(&sink),
    };
    let end = stream.run(proc).await?;
    stream.decisions.close().await;
    let sid = stream.output.id().to_owned();
    *proc.projection = stream.output.session;
    if end["local_cancel"] == true {
        return Err("turn cancelled".into());
    }
    crate::turn::activity(
        tx,
        "resumed_turn",
        &json!({"id":previous,"status":end["status"]}),
    );
    Ok(sid)
}

async fn start_turn(
    proc: &mut WarmAcpProcess,
    req: &AcpProxyTurnReq,
    sid: &str,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Value, String> {
    let message = blocks(&compose_prompt(req, true), &req.images);
    let params = json!({"sessionId":sid,"message":message});
    tokio::select! {
        _ = cancel => Err("turn cancelled".to_owned()),
        result = call(proc,req.permission_mode,"turn/start",params) => result,
    }
}

struct Stream<'a> {
    tx: &'a Events,
    mode: PermissionMode,
    cancel: &'a mut oneshot::Receiver<()>,
    output: Projection,
    steering: Steering,
    decisions: crate::decisions::Decisions,
    callbacks: std::collections::HashSet<String>,
    replies: std::collections::HashMap<u64, Value>,
}

impl Stream<'_> {
    async fn read_turn(&mut self, proc: &mut WarmAcpProcess, started: &Value) -> Value {
        if matches!(
            started["status"].as_str(),
            Some("completed" | "interrupted" | "failed")
        ) {
            self.output.session.early.push_back(json!({"method":"turn/completed","params":{"sessionId":self.output.id(),"turn":started}}));
        }
        self.run(proc)
            .await
            .unwrap_or_else(|e| json!({"status":"failed","error":{"message":e}}))
    }

    async fn run(&mut self, proc: &mut WarmAcpProcess) -> Result<Value, String> {
        loop {
            for cb in std::mem::take(&mut self.output.session.callbacks) {
                self.callback(proc, &cb, None).await?;
            }
            let frame = if let Some(frame) = self.output.session.early.pop_front() {
                frame
            } else {
                tokio::select! {
                    _ = &mut *self.cancel => return Ok(self.interrupt(proc).await),
                    Some(input) = self.steering.rx.recv() => {
                        steer(proc,self.output.id(),&self.output.turn,&mut self.steering,input).await?;
                        continue;
                    }
                    Some(result)=self.decisions.next() => {
                        self.answer(proc,result).await?;
                        continue;
                    }
                    next = read(proc) => next?,
                }
            };
            if self.control(proc, &frame).await? {
                continue;
            }
            if let Step::Complete(turn) = self.apply(proc, &frame).await? {
                return Ok(turn);
            }
        }
    }

    async fn apply(&mut self, proc: &mut WarmAcpProcess, frame: &Value) -> Result<Step, String> {
        let mut step = self.output.observe(self.tx, frame, &mut self.steering);
        if matches!(step, Step::Recover) {
            step = self.recover(proc, frame).await?;
        }
        self.reconcile();
        proc.open_session_id = Some(self.output.id().to_owned());
        Ok(step)
    }

    fn reconcile(&mut self) {
        let mut closed = std::mem::take(&mut self.output.closed_callbacks);
        if let Some(open) = self.output.callback_snapshot.take() {
            closed.extend(
                self.callbacks
                    .iter()
                    .filter(|id| !open.contains(id))
                    .cloned(),
            );
        }
        for id in closed {
            self.callbacks.remove(&id);
            self.decisions.cancel(&json!(id), false);
        }
    }

    async fn control(&mut self, proc: &mut WarmAcpProcess, frame: &Value) -> Result<bool, String> {
        if frame["method"] == "callback/call" {
            self.callback(proc, &frame["params"]["callback"], frame.get("id"))
                .await?;
            return Ok(true);
        }
        if let Some(id) = frame["id"].as_u64()
            && frame.get("method").is_none()
            && let Some(callback) = self.replies.remove(&id)
        {
            if frame["result"]["accepted"] != true {
                crate::turn::activity(
                    self.tx,
                    "notice",
                    &json!({"message":"Callback was not accepted","id":callback,"error":frame["error"]}),
                );
            }
            return Ok(true);
        }
        Ok(answer_request(proc, self.mode, frame).await? || self.steering.rpc_reply(frame, false))
    }

    async fn callback(
        &mut self,
        proc: &mut WarmAcpProcess,
        cb: &Value,
        wire: Option<&Value>,
    ) -> Result<(), String> {
        let id = cb["callbackId"].as_str().unwrap_or_default();
        let valid = self.output.session.interactive
            && cb["sessionId"] == self.output.id()
            && cb["turnId"].as_str().is_none_or(|t| t == self.output.turn);
        let outcome = if valid && self.callbacks.contains(id) {
            Some(Value::Null)
        } else if valid {
            crate::requests::vibe(&mut self.decisions, cb, self.mode)
        } else {
            None
        };
        if let Some(wire) = wire {
            let ack =
                crate::forms::rpc(wire, json!({"accepted":outcome.is_some(),"callbackId":id}));
            send_json_line(&mut proc.stdin, &ack).await?;
        }
        if let Some(result) = outcome {
            self.callbacks.insert(id.to_owned());
            if !result.is_null() {
                self.answer(proc, result).await?;
            }
        }
        Ok(())
    }

    async fn answer(&mut self, proc: &mut WarmAcpProcess, result: Value) -> Result<(), String> {
        let id = proc.next_id();
        self.replies.insert(id, result["callbackId"].clone());
        let params = json!({"sessionId":self.output.id(),"result":result});
        send_rpc(&mut proc.stdin, id, "callback/result", params).await
    }

    async fn interrupt(&mut self, proc: &mut WarmAcpProcess) -> Value {
        let params = json!({"sessionId":self.output.id(),"expectedTurnId":self.output.turn});
        let id = proc.next_id();
        let drain = async {
            let _ = send_rpc(&mut proc.stdin, id, "turn/interrupt", params).await;
            while let Ok(frame) = read(proc).await {
                if matches!(
                    self.output.observe(self.tx, &frame, &mut self.steering),
                    Step::Complete(_)
                ) {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(crate::pause::DRAIN, drain).await;
        json!({"status":"interrupted","local_cancel":true})
    }

    async fn recover(&mut self, proc: &mut WarmAcpProcess, frame: &Value) -> Result<Step, String> {
        let params =
            json!({"sessionId":self.output.id(),"history":{"limit":500},"turns":{"limit":500}});
        crate::turn::activity(
            self.tx,
            "stream_gap",
            &json!({"after":self.output.session.watermark,
            "received":frame["params"]["eventId"]}),
        );
        let res = call(proc, self.mode, "session/read", params).await?;
        let state = &res["state"];
        if state["session"]["id"] != self.output.id()
            || state["eventId"]
                .as_u64()
                .is_none_or(|id| id < self.output.session.watermark)
        {
            return Err("Invalid session recovery snapshot".into());
        }
        let mut step = self.output.snapshot(self.tx, state);
        self.output.session.early.append(&mut proc.projection.early);
        let covered = frame["method"] == "connection/resync"
            || frame["params"]["eventId"]
                .as_u64()
                .is_some_and(|id| id <= self.output.session.watermark);
        if !matches!(step, Step::Complete(_)) && (!covered || frame["method"] == "turn/completed") {
            step = if covered && frame["params"]["turn"]["id"] == self.output.turn {
                Step::Complete(frame["params"]["turn"].clone())
            } else {
                self.output.observe(self.tx, frame, &mut self.steering)
            };
        }
        if matches!(step, Step::Recover) {
            return Err("Session event gap could not be recovered".into());
        }
        Ok(step)
    }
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
    initialize(&mut proc, req.permission_mode, req.mcp.is_some()).await?;
    open(state, req, proc, resume).await
}

async fn initialize(
    proc: &mut WarmAcpProcess,
    mode: PermissionMode,
    interactive: bool,
) -> Result<(), String> {
    let mut capabilities = json!({"turnSteered":true,"todoPlan":true});
    if interactive {
        capabilities["callbackKinds"] = json!(["approval", "user_input"]);
    }
    let init = call(
        proc,
        mode,
        "initialize",
        json!({
            "clientInfo": {
                "name": "nacho",
                "version": env!("CARGO_PKG_VERSION"),
                "entrypoint": "acp"
            },
            "capabilities":capabilities
        }),
    )
    .await?;
    if init["protocolVersion"] != 1 {
        return Err(format!(
            "Unsupported session server protocol version: {}",
            init["protocolVersion"]
        ));
    }
    proc.supports_steering = true;
    proc.projection.interactive = interactive;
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
    proc.projection.adopt(&opened["state"]);
    let latest = opened["state"]["turns"]
        .as_array()
        .and_then(|turns| turns.last());
    let running = latest
        .filter(|turn| turn["status"] == "in_progress")
        .and_then(|turn| turn["id"].as_str());
    proc.projection.recovering = running
        .or_else(|| proc.projection.callbacks.first()?.get("turnId")?.as_str())
        .map(str::to_owned);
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
        proc.open_session_id = Some(id.into());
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
        proc.open_session_id = None;
        proc.projection.early.clear();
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
    let belongs = proc
        .open_session_id
        .as_deref()
        .is_none_or(|id| crate::acp_events::belongs(frame, id));
    let reply = match method {
        "session/request_permission" if belongs => {
            build_agent_request_reply(id, method, frame.get("params"), mode, false)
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

async fn retain_callback(proc: &mut WarmAcpProcess, mut frame: Value) -> Result<(), String> {
    let cb = &frame["params"]["callback"];
    let sid = proc.open_session_id.as_deref();
    let accepted = proc.projection.interactive
        && sid.is_some()
        && cb["sessionId"].as_str() == sid
        && matches!(
            cb["detail"]["kind"].as_str(),
            Some("user_input" | "approval")
        );
    let ack = crate::forms::rpc(
        &frame["id"],
        json!({"accepted":accepted,"callbackId":cb["callbackId"]}),
    );
    send_json_line(&mut proc.stdin, &ack).await?;
    if accepted {
        if let Some(obj) = frame.as_object_mut() {
            obj.remove("id");
        }
        proc.projection.early.push_back(frame);
    }
    Ok(())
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
        if reply["method"] == "callback/call" {
            retain_callback(proc, reply).await?;
            continue;
        }
        if answer_request(proc, mode, &reply).await? {
            continue;
        }
        if reply["id"] == id {
            return Ok(reply);
        }
        if reply.get("method").is_some() {
            proc.projection.early.push_back(reply);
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
