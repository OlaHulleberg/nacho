use std::path::PathBuf;
use std::process::Stdio;

use nacho_contracts::acp_remote::{AcpMcpBinding, AcpProxyTurnReq};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::cli_stream::{
    StreamCollector, TurnLifecycle, apply_mcp_delivery, apply_model_and_effort_args,
    apply_permission_mode, apply_tool_lockdown, build_stdin_user_message, process_stream_line,
};
use crate::state::{ProxyState, WarmCliProcess};

pub(crate) async fn run_persistent_cli(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<String, String> {
    let loopback = state.loopback_mcp(&req.session_id, req.mcp.as_ref()).await;
    let match_key = persistent_match_key(req, loopback.as_ref());
    let mut proc = take_or_spawn(state, req, loopback.as_ref(), &match_key).await?;
    let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
    let payload = build_stdin_user_message(&req.images, &req.prompt);
    if let Err(err) = write_turn_line(&mut proc, &payload).await {
        let _ = proc.child.kill().await;
        return Err(err);
    }
    let outcome = read_turn_until_result(state, req, &mut proc, tx, &mut cancel_rx).await;
    match outcome {
        Ok(answer) => {
            if proc.is_alive() {
                state.put_warm_cli(&req.session_id, proc).await;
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
        "{}|{}|{}|{}|{}|{}",
        req.harness.id, req.harness.disable_default_tools, model, effort, mode, mcp_name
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
            req.system_prompt.as_deref().filter(|s| !s.trim().is_empty()),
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
    spawn_child(req, args, env, temp_files, match_key)
}

fn spawn_child(
    req: &AcpProxyTurnReq,
    args: Vec<String>,
    env: Vec<(String, String)>,
    temp_files: Vec<PathBuf>,
    match_key: &str,
) -> Result<WarmCliProcess, String> {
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
        command: req.harness.command.clone(),
        match_key: match_key.to_owned(),
        child,
        stdin,
        reader: BufReader::new(stdout).lines(),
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

fn observe_steer(
    steering: &mut crate::steering::Steering,
    collector: &mut StreamCollector,
    line: &str,
) -> bool {
    if !steering.has_pending() {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return true;
    };
    let delivered = steering.claude_update(&value);
    let new_reply = matches!(value["type"].as_str(), Some("assistant" | "stream_event"));
    if collector.lifecycle == TurnLifecycle::Completed && (new_reply || delivered) {
        *collector = StreamCollector::default();
    }
    value["type"] != "result"
        || value["user_message_uuid"].is_string()
        || value["user_message_uuids"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
}

async fn read_turn_until_result(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    proc: &mut WarmCliProcess,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> Result<String, String> {
    let mut collector = StreamCollector::default();
    let replay = req
        .harness
        .launch
        .persistent_stdin_args
        .iter()
        .any(|arg| arg == "--replay-user-messages");
    let mut steering = crate::steering::Steering::open(state, req, tx, replay).await;
    loop {
        let next = tokio::select! {
            _ = &mut *cancel_rx => return Err("turn cancelled".to_owned()),
            line = proc.reader.next_line() => line,
            Some(input) = steering.rx.recv() => {
                let wire = crate::steering::uuid()?;
                let mut user: Value = serde_json::from_str(&build_stdin_user_message(&input.images, &input.prompt))
                    .map_err(|error| error.to_string())?;
                user["uuid"] = json!(wire);
                user["priority"] = json!("next");
                steering.track(&input, wire, None);
                write_turn_line(proc, &format!("{user}\n")).await?;
                continue;
            }
        };
        match next {
            Ok(Some(line)) => {
                let can_wait = observe_steer(&mut steering, &mut collector, &line);
                process_stream_line(state, req, &line, tx, &mut collector).await;
                if collector.lifecycle == TurnLifecycle::Completed {
                    if !steering.has_pending() {
                        break;
                    }
                    if !can_wait || collector.last_error.is_some() {
                        let _ = proc.child.kill().await;
                        break;
                    }
                }
            }
            Ok(None) => {
                if !collector.has_output() {
                    return Err(collector.last_error.unwrap_or_else(|| {
                        format!("`{}` exited before finishing turn", req.harness.command)
                    }));
                }
                break;
            }
            Err(e) => return Err(format!("read error: {e}")),
        }
    }
    if let Some(err) = collector.last_error.as_ref()
        && !collector.has_output()
    {
        return Err(err.clone());
    }
    Ok(collector.final_answer())
}
