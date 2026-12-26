use std::path::PathBuf;
use std::process::Stdio;

use nacho_contracts::acp_remote::{AcpMcpBinding, AcpProxyTurnReq};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::cli_stream::{
    StreamCollector, apply_mcp_delivery, apply_model_and_effort_args, apply_permission_mode,
    apply_tool_lockdown, build_stdin_user_message, matches_session, process_json,
};
use crate::state::{ProxyState, WarmCliProcess};

pub(crate) async fn run_persistent_cli(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    mut cancel_rx: oneshot::Receiver<()>,
) -> crate::turn::Outcome {
    let loopback = state.loopback_mcp(&req.session_id, req.mcp.as_ref()).await;
    let match_key = persistent_match_key(req, loopback.as_ref());
    let mut proc = take_or_spawn(state, req, loopback.as_ref(), &match_key).await?;
    let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
    let outcome = read_turn_until_result(state, req, &mut proc, tx, &mut cancel_rx).await;
    match outcome {
        Ok(answer) => {
            if answer.stop.is_none() && proc.is_alive() {
                state.put_warm_cli(&req.session_id, proc).await;
            } else {
                let _ = proc.child.kill().await;
            }
            Ok(answer)
        }
        Err(err) => {
            let _ = proc.child.kill().await;
            Err(err)
        }
    }
}

fn persistent_match_key(req: &AcpProxyTurnReq, mcp: Option<&AcpMcpBinding>) -> String {
    let model = req.model.as_deref().unwrap_or("");
    let effort = req
        .reasoning_effort_value
        .as_deref()
        .map(str::to_owned)
        .or_else(|| req.reasoning_effort.map(|e| format!("{e:?}")))
        .unwrap_or_default();
    let mode = format!("{:?}", req.permission_mode);
    let mcp_name = mcp.map(|m| m.server_name.as_str()).unwrap_or("");
    format!(
        "{}|{}|{}|{}|{}|{}|{:?}",
        req.harness.id, req.harness.disable_default_tools, model, effort, mode, mcp_name,
        req.service_tier
    )
}

async fn take_or_spawn(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    loopback: Option<&AcpMcpBinding>,
    match_key: &str,
) -> Result<WarmCliProcess, String> {
    let mut warm = state.take_warm_cli(&req.session_id).await;
    let reusable = warm
        .as_mut()
        .is_some_and(|p| p.matches(&req.harness.command, match_key) && p.is_alive());
    if reusable
        && !req.fresh
        && let Some(proc) = warm
    {
        return Ok(proc);
    }
    drop(warm);
    let resume_id = if req.fresh {
        None
    } else {
        match state.external_id(&req.session_id).await {
            Some(id) => Some(id),
            None => req.external_session_id.clone(),
        }
    };
    spawn_persistent_cli(req, loopback, resume_id.as_deref(), match_key).await
}

async fn spawn_persistent_cli(
    req: &AcpProxyTurnReq,
    loopback: Option<&AcpMcpBinding>,
    resume_id: Option<&str>,
    match_key: &str,
) -> Result<WarmCliProcess, String> {
    let launch = &req.harness.launch;
    let is_resume = resume_id.is_some();
    let mut args = launch.base_args.clone();
    args.extend(launch.persistent_stdin_args.iter().cloned());
    if !is_resume {
        args.extend(launch.first_turn_args.iter().cloned());
    }
    if let (Some(ext_id), Some(flag)) = (resume_id, launch.resume_flag.as_deref()) {
        args.push(flag.to_owned());
        args.push(ext_id.to_owned());
    }
    if !is_resume
        && let (Some(sys), Some(flag)) = (
            req.system_prompt
                .as_deref()
                .filter(|s| !s.trim().is_empty()),
            launch.system_prompt_flag.as_deref(),
        )
    {
        args.push(flag.to_owned());
        args.push(sys.to_owned());
    }
    let mut env = Vec::new();
    let mut temp_files: Vec<PathBuf> = Vec::new();
    apply_tool_lockdown(req, loopback, is_resume, &mut args, &mut env);
    apply_permission_mode(req, loopback, &mut args, &mut env);
    if let Some(path) = apply_mcp_delivery(req, loopback, &mut args, &mut env)? {
        temp_files.push(path);
    }
    apply_model_and_effort_args(req, &mut args);
    args.extend(req.harness.args.iter().cloned());
    let mut process = spawn_child(req, args, env, temp_files, match_key)?;
    process.session = resume_id
        .filter(|_| launch.resume_flag.is_some())
        .map(str::to_owned);
    Ok(process)
}

fn spawn_child(
    req: &AcpProxyTurnReq,
    args: Vec<String>,
    env: Vec<(String, String)>,
    temp_files: Vec<PathBuf>,
    match_key: &str,
) -> Result<WarmCliProcess, String> {
    let extra = &req.harness.launch.extra_path_dirs;
    let mut cmd = Command::new(crate::auth::resolve_binary_with(
        &req.harness.command,
        extra,
    ));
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
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{}`: {e}", req.harness.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "child stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "child stdout unavailable".to_owned())?;
    Ok(WarmCliProcess {
        session: None,
        command: req.harness.command.clone(),
        match_key: match_key.to_owned(),
        child,
        stdin,
        reader: crate::inbox::Inbox::new(stdout),
        temp_files,
    })
}

async fn write_turn_line(proc: &mut WarmCliProcess, payload: &str) -> Result<(), String> {
    proc.stdin
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| format!("failed writing persistent stdin: {e}"))?;
    proc.stdin
        .flush()
        .await
        .map_err(|e| format!("failed flushing persistent stdin: {e}"))
}

struct Reader<'a> {
    state: &'a ProxyState,
    req: &'a AcpProxyTurnReq,
    tx: &'a crate::turn::Events,
    collector: StreamCollector,
    decisions: crate::decisions::Decisions,
    steering: crate::steering::Steering,
}

impl Reader<'_> {
    async fn frame(&mut self, proc: &mut WarmCliProcess, value: &Value) -> Result<bool, String> {
        if !matches_session(&self.collector, value) {
            return Ok(false);
        }
        if let Some(reply) =
            crate::requests::claude(&mut self.decisions, value, self.req.permission_mode)
        {
            if !reply.is_null() {
                write_turn_line(proc, &format!("{reply}\n")).await?;
            }
            return Ok(false);
        }
        let delivered = self.steering.claude_update(value);
        let new_reply = matches!(value["type"].as_str(), Some("stream_event" | "assistant"));
        if self.collector.result.is_some() && (new_reply || delivered) {
            self.collector.resume(self.tx);
        }
        process_json(self.state, self.req, value, self.tx, &mut self.collector).await;
        let Some(reply) = &self.collector.result else {
            return Ok(false);
        };
        if !self.steering.has_pending() {
            return Ok(true);
        }
        let unidentified = value["type"] == "result"
            && !value["user_message_uuid"].is_string()
            && value["user_message_uuids"]
                .as_array()
                .is_none_or(Vec::is_empty);
        Ok(unidentified || reply.stop.is_some() || value["queued_turn_count"] == 0)
    }

    async fn idle(&mut self, proc: &mut WarmCliProcess) -> Result<(), String> {
        for value in proc.reader.wake(self.tx).await {
            match value["type"].as_str() {
                Some("assistant" | "user" | "stream_event" | "result") => {}
                Some("tool_progress") => crate::turn::activity(self.tx, "task", &value),
                _ => {
                    self.frame(proc, &value).await?;
                }
            }
        }
        Ok(())
    }

    async fn steer(
        &mut self,
        proc: &mut WarmCliProcess,
        input: nacho_contracts::agent::ExternalSteerReq,
    ) -> Result<(), String> {
        let wire = crate::steering::uuid()?;
        let mut user: Value =
            serde_json::from_str(&build_stdin_user_message(&input.images, &input.prompt))
                .map_err(|error| error.to_string())?;
        user["uuid"] = json!(wire);
        user["priority"] = json!("next");
        self.steering.track(&input, wire, None);
        write_turn_line(proc, &format!("{user}\n")).await
    }

    async fn read(
        &mut self,
        proc: &mut WarmCliProcess,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<(), String> {
        loop {
            let line = tokio::select! {
                _=&mut *cancel=>{
                    let request = json!({"type":"control_request","request_id":crate::steering::uuid()?,
                        "request":{"subtype":"interrupt","cancel_queued":true}});
                    let drain = async {
                        write_turn_line(proc,&format!("{request}\n")).await?;
                        while let Ok(Some(line)) = proc.reader.next_line().await {
                            if let Ok(value) = serde_json::from_str::<Value>(&line)
                                && self.frame(proc,&value).await? && value["type"]=="result" {
                                break;
                            }
                        }
                        Ok::<_,String>(())
                    };
                    let _ = tokio::time::timeout(crate::pause::DRAIN,drain).await;
                    if let Some(reply) = self.collector.result.take() {
                        self.collector.result=Some(crate::turn::Reply::from_reason(reply.answer,"cancelled"));
                        return Ok(());
                    }
                    self.collector.result=Some(self.collector.current.interrupted(self.tx,"cancelled",""));
                    return Ok(());
                }
                Some(reply)=self.decisions.next()=>{
                    write_turn_line(proc,&format!("{reply}\n")).await?;
                    continue;
                }
                Some(input)=self.steering.rx.recv()=>{
                    self.steer(proc,input).await?;
                    continue;
                }
                line=proc.reader.next_line()=>line.map_err(|e|format!("read error: {e}"))?,
            };
            let Some(line) = line else {
                return Ok(());
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                crate::turn::notice(self.tx, "warning", "Ignored a malformed JSON stream frame.");
                continue;
            };
            if self.frame(proc, &value).await? {
                return Ok(());
            }
        }
    }
}

async fn read_turn_until_result(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    proc: &mut WarmCliProcess,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> crate::turn::Outcome {
    let replay = req
        .harness
        .launch
        .persistent_stdin_args
        .iter()
        .any(|arg| arg == "--replay-user-messages");
    let mut reader = Reader {
        state,
        req,
        tx,
        collector: StreamCollector::default(),
        steering: crate::steering::Steering::open(state, req, tx, replay).await,
        decisions: crate::decisions::Decisions::new(state, req),
    };
    reader.collector.session = proc.session.clone();
    reader.idle(proc).await?;
    let payload = build_stdin_user_message(&req.images, &req.prompt);
    write_turn_line(proc, &payload).await?;
    let result = reader.read(proc, cancel_rx).await;
    reader.decisions.close().await;
    proc.session = reader.collector.session.clone();
    let exit = tokio::time::timeout(std::time::Duration::from_millis(20), proc.child.wait()).await;
    let error = result.err().or_else(|| {
        exit.ok()?
            .ok()
            .filter(|s| !s.success())
            .map(|s| format!("Process exited with status {s}"))
    });
    if reader.steering.has_pending() {
        let _ = proc.child.kill().await;
    }
    Ok(reader.collector.finish(tx, error))
}

#[test]
fn speed_changes_restart_warm_cli_and_apply_settings() {
    use nacho_contracts::acp_remote::{AcpJsonlDialect, AcpProtocol};

    let mut req = crate::tests::sample_req("test", AcpProtocol::CliJsonStream, Default::default());
    req.harness.launch.jsonl_dialect = AcpJsonlDialect::AssistantContentStream;
    let mut args = Vec::new();
    apply_model_and_effort_args(&req, &mut args);
    assert!(args.is_empty());
    req.service_tier = Some("fast".into());
    let fast = persistent_match_key(&req, None);
    apply_model_and_effort_args(&req, &mut args);
    assert_eq!(args, ["--settings", r#"{"fastMode":true}"#]);
    args.clear();
    req.service_tier = Some("default".into());
    assert_ne!(fast, persistent_match_key(&req, None));
    apply_model_and_effort_args(&req, &mut args);
    assert_eq!(args, ["--settings", r#"{"fastMode":false}"#]);
}
