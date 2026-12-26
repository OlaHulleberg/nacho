use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpHarnessProfile, AcpMcpDelivery, AcpProxyTurnReq,
};
use nacho_contracts::llm::PermissionMode;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStderr, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::acp_events::{self, AcpEvents};
use crate::standby_pool::{
    StandbyKeyInput, StandbyLaunchSpec, StandbyProtocol, build_standby_identity, current_cwd,
};
use crate::state::{ProxyState, WarmAcpProcess, render_template};

mod prompt_steering;
use prompt_steering::PromptSteering;

const DEFAULT_HANDSHAKE_TIMEOUT_SECS: u64 = 45;
const DEFAULT_PROMPT_IDLE_TIMEOUT_SECS: u64 = 3600;
const EPHEMERAL_CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

struct TurnIo<'a> {
    proc: WarmAcpProcess,
    events: AcpEvents,
    decisions: crate::decisions::Decisions,
    early: Vec<Value>,
    tx: &'a mpsc::UnboundedSender<Value>,
    cancel_rx: &'a mut oneshot::Receiver<()>,
    permission_mode: PermissionMode,
    ephemeral: bool,
    agent_only: bool,
    handshake_timeout: Duration,
    prompt_idle_timeout: Duration,
}

enum AcpReplyErr {
    Authentication,
    Server(String),
    Fatal(String),
    Cancelled,
}

impl AcpReplyErr {
    fn into_attempt_err(self) -> AttemptErr {
        match self {
            Self::Authentication => AttemptErr::Final("Authentication required".into()),
            Self::Server(msg) | Self::Fatal(msg) => AttemptErr::Retryable(msg),
            Self::Cancelled => AttemptErr::Cancelled,
        }
    }
}

enum AttemptErr {
    StandbyBroken(String),
    Retryable(String),
    Final(String),
    Cancelled,
}

impl AttemptErr {
    fn into_message(self) -> String {
        match self {
            Self::StandbyBroken(msg) | Self::Retryable(msg) | Self::Final(msg) => msg,
            Self::Cancelled => "turn cancelled".to_owned(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AcpProcessOrigin {
    SessionWarm,
    Standby,
    Cold,
}

fn env_timeout(name: &str, default_secs: u64) -> Duration {
    let secs = std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(default_secs);
    Duration::from_secs(secs)
}

pub(crate) fn acp_match_key(req: &AcpProxyTurnReq, args: &[String]) -> String {
    let mcp_name = req.mcp.as_ref().map(|m| m.server_name.as_str()).unwrap_or("");
    format!(
        "{}|{}|{:?}|{}",
        args.join("\x1f"),
        req.harness.disable_default_tools,
        req.permission_mode,
        mcp_name
    )
}

pub(crate) struct AcpTimeouts {
    pub handshake: Duration,
    pub prompt_idle: Duration,
}

pub(crate) async fn run_acp_stdio(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: oneshot::Receiver<()>,
) -> crate::turn::Outcome {
    let timeouts = AcpTimeouts {
        handshake: env_timeout(
            "NACHO_ACP_HANDSHAKE_TIMEOUT_SECS",
            DEFAULT_HANDSHAKE_TIMEOUT_SECS,
        ),
        prompt_idle: env_timeout(
            "NACHO_ACP_PROMPT_IDLE_TIMEOUT_SECS",
            DEFAULT_PROMPT_IDLE_TIMEOUT_SECS,
        ),
    };
    run_acp_stdio_with_timeouts(state, req, tx, cancel_rx, timeouts).await
}

pub(crate) async fn run_acp_stdio_with_timeouts(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    mut cancel_rx: oneshot::Receiver<()>,
    timeouts: AcpTimeouts,
) -> crate::turn::Outcome {
    let initial = run_acp_attempt(
        state,
        req,
        tx,
        &mut cancel_rx,
        AcpAttemptCfg {
            allow_warm: !req.ephemeral,
            allow_standby: true,
            handshake: timeouts.handshake,
            prompt_idle: timeouts.prompt_idle,
        },
    )
    .await;
    let after_standby = match initial {
        Ok(answer) => return Ok(answer),
        Err(AttemptErr::StandbyBroken(_)) => {
            run_acp_attempt(
                state,
                req,
                tx,
                &mut cancel_rx,
                AcpAttemptCfg {
                    allow_warm: false,
                    allow_standby: false,
                    handshake: timeouts.handshake,
                    prompt_idle: timeouts.prompt_idle,
                },
            )
            .await
        }
        other => other,
    };
    match after_standby {
        Ok(answer) => Ok(answer),
        Err(AttemptErr::Retryable(_)) if !req.ephemeral => {
            state.clear_external_id(&req.session_id).await;
            let _ = tx.send(json!({
                "type": "status",
                "detail": format!("Restarting {}...", req.harness.label),
            }));
            run_acp_attempt(
                state,
                req,
                tx,
                &mut cancel_rx,
                AcpAttemptCfg {
                    allow_warm: false,
                    allow_standby: false,
                    handshake: timeouts.handshake,
                    prompt_idle: timeouts.prompt_idle,
                },
            )
            .await
            .map_err(AttemptErr::into_message)
        }
        Err(err) => Err(err.into_message()),
    }
}

struct AcpAttemptCfg {
    allow_warm: bool,
    allow_standby: bool,
    handshake: Duration,
    prompt_idle: Duration,
}

struct AcpAcquireCtx<'a> {
    req: &'a AcpProxyTurnReq,
    desired_args: &'a [String],
    match_key: &'a str,
    standby_spec: Option<&'a StandbyLaunchSpec>,
    allow_warm: bool,
    allow_standby: bool,
}

async fn run_acp_attempt(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: &mut oneshot::Receiver<()>,
    cfg: AcpAttemptCfg,
) -> Result<crate::turn::Reply, AttemptErr> {
    let desired_args = full_args(&req.harness);
    let match_key = acp_match_key(req, &desired_args);
    let standby_spec = build_acp_standby_spec(req, &desired_args, &match_key, cfg.handshake);
    let ctx = AcpAcquireCtx {
        req,
        desired_args: &desired_args,
        match_key: &match_key,
        standby_spec: standby_spec.as_ref(),
        allow_warm: cfg.allow_warm,
        allow_standby: cfg.allow_standby,
    };
    let (mut proc, origin) = acquire_acp_process(state, &ctx).await?;
    let mut events = AcpEvents::default();
    std::mem::swap(proc.children.as_mut(), &mut events.tree);
    let mut io = TurnIo {
        proc,
        events,
        decisions: crate::decisions::Decisions::new(state, req),
        early: Vec::new(),
        tx,
        cancel_rx,
        permission_mode: req.permission_mode,
        ephemeral: req.ephemeral,
        agent_only: req.harness.launch.agent_only.is_some(),
        handshake_timeout: cfg.handshake,
        prompt_idle_timeout: cfg.prompt_idle,
    };
    wake(&mut io).await?;
    if let Err(err) = ensure_acp_initialized(state, req, &mut io, origin, standby_spec).await {
        io.proc.kill_and_reap().await;
        return Err(err);
    }
    let session = match ensure_acp_session(state, req, &mut io).await {
        Ok(session) => session,
        Err(AttemptErr::Retryable(msg)) if origin == AcpProcessOrigin::Standby => {
            io.proc.kill_and_reap().await;
            return Err(AttemptErr::StandbyBroken(msg));
        }
        Err(err) => {
            io.proc.kill_and_reap().await;
            return Err(err);
        }
    };
    io.proc.open_session_id = Some(session.id.clone());
    flush_early(&mut io, &session.id);
    let mut steering = PromptSteering::open(state, req, tx, io.proc.supports_steering).await;
    let result = prompt_session(req, &session, &mut io, &mut steering).await;
    io.decisions.close().await;
    *io.proc.children = io.events.tree;
    if steering.awaiting_handoff() {
        io.proc.kill_and_reap().await;
    } else {
        finish_acp_turn(state, req, io.proc, session.id, &result).await;
    }
    result
}

async fn wake(io: &mut TurnIo<'_>) -> Result<(), AttemptErr> {
    for frame in io.proc.reader.wake(io.tx).await {
        if !handle_agent_request(io, &frame, false)
            .await
            .map_err(AttemptErr::Final)?
            && acp_events::preflight(&frame)
        {
            io.early.push(frame);
        }
    }
    Ok(())
}

async fn ensure_acp_initialized(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut TurnIo<'_>,
    origin: AcpProcessOrigin,
    standby_spec: Option<StandbyLaunchSpec>,
) -> Result<(), AttemptErr> {
    if io.proc.next_rpc_id != 1 {
        return Ok(());
    }
    let _ = io.tx.send(json!({
        "type": "status",
        "detail": format!("Initializing {}...", req.harness.label),
    }));
    let init_id = io.proc.next_id();
    let params = client_init(io.decisions.available());
    if let Err(err) = send_rpc(&mut io.proc.stdin, init_id, "initialize", params).await {
        let detail = exit_detail(&mut io.proc).await.unwrap_or(err);
        return Err(AttemptErr::Retryable(detail));
    }
    let init = read_until_id(io, init_id, "ACP initialize")
        .await
        .map_err(AcpReplyErr::into_attempt_err)?;
    validate_version(&init).map_err(AttemptErr::Final)?;
    io.proc.supports_audio = supports_audio(&init);
    io.proc.supports_steering = init["_meta"]["steering"]["supported"] == true;
    if origin == AcpProcessOrigin::Cold
        && let Some(spec) = standby_spec
    {
        state.standby_procs.schedule_replenish(spec).await;
    }
    Ok(())
}

async fn finish_acp_turn(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    mut proc: WarmAcpProcess,
    ext_id: String,
    result: &Result<crate::turn::Reply, AttemptErr>,
) {
    if req.ephemeral {
        if matches!(result, Err(AttemptErr::Cancelled))
            || result
                .as_ref()
                .ok()
                .and_then(|reply| reply.stop.as_ref())
                .is_some_and(|stop| stop.reason == "cancelled")
        {
            proc.kill_and_reap().await;
        } else {
            spawn_ephemeral_cleanup(proc, ext_id);
        }
    } else if result.as_ref().is_ok_and(|reply| reply.stop.is_none()) {
        proc.open_session_id = Some(ext_id);
        state.put_warm_acp(&req.session_id, proc).await;
    } else {
        proc.kill_and_reap().await;
    }
}

fn spawn_ephemeral_cleanup(mut proc: WarmAcpProcess, ext_id: String) {
    tokio::spawn(async move {
        let _ = tokio::time::timeout(
            EPHEMERAL_CLEANUP_TIMEOUT,
            cleanup_ephemeral_session(&mut proc, &ext_id),
        )
        .await;
        proc.kill_and_reap().await;
    });
}

async fn cleanup_ephemeral_session(proc: &mut WarmAcpProcess, ext_id: &str) {
    let close_id = proc.next_id();
    if send_rpc(
        &mut proc.stdin,
        close_id,
        "session/close",
        json!({ "sessionId": ext_id }),
    )
    .await
    .is_err()
    {
        return;
    }
    let del_id = proc.next_id();
    if send_rpc(
        &mut proc.stdin,
        del_id,
        "session/delete",
        json!({ "sessionId": ext_id }),
    )
    .await
    .is_err()
    {
        return;
    }
    while let Ok(Some(raw)) = proc.reader.next_line().await {
        if let Ok(val) = serde_json::from_str::<Value>(&raw)
            && val.get("id").and_then(Value::as_u64) == Some(del_id)
        {
            break;
        }
    }
}

struct AcpSession {
    id: String,
    live: AcpDiscoveredCatalog,
    created_new: bool,
}

async fn prompt_session(
    req: &AcpProxyTurnReq,
    session: &AcpSession,
    io: &mut TurnIo<'_>,
    steering: &mut PromptSteering,
) -> Result<crate::turn::Reply, AttemptErr> {
    if !req.audio.is_empty() && !io.proc.supports_audio {
        return Err(AttemptErr::Final(
            "This agent does not accept audio.".into(),
        ));
    }
    let ext_id = &session.id;
    apply_acp_session_options(req, ext_id, &session.live, io).await?;
    flush_early(io, ext_id);
    io.events.baseline();
    let _ = io
        .tx
        .send(json!({ "type": "status", "detail": "Thinking..." }));
    let prompt_id = io.proc.next_id();
    let prompt_params = json!({
        "sessionId": ext_id,
        "prompt": build_prompt_blocks(req, session.created_new),
    });
    send_rpc(
        &mut io.proc.stdin,
        prompt_id,
        "session/prompt",
        prompt_params,
    )
    .await
    .map_err(AttemptErr::Final)?;
    read_prompt_stream(io, prompt_id, ext_id, steering).await
}

async fn acquire_acp_process(
    state: &ProxyState,
    ctx: &AcpAcquireCtx<'_>,
) -> Result<(WarmAcpProcess, AcpProcessOrigin), AttemptErr> {
    if ctx.allow_warm
        && let Some(mut proc) = state.take_warm_acp(&ctx.req.session_id).await
    {
        if proc.matches(&ctx.req.harness.command, ctx.match_key) && proc.is_alive() {
            return Ok((proc, AcpProcessOrigin::SessionWarm));
        }
        proc.kill_and_reap().await;
    }
    if ctx.allow_standby
        && let Some(spec) = ctx.standby_spec
        && let Some(mut proc) = state.standby_procs.pop_acp(&spec.key).await
    {
        proc.match_key = ctx.match_key.to_owned();
        state.standby_procs.schedule_replenish(spec.clone()).await;
        return Ok((proc, AcpProcessOrigin::Standby));
    }
    let proc = spawn_acp_process(ctx.req, ctx.desired_args, ctx.match_key)
        .await
        .map_err(AttemptErr::Final)?;
    Ok((proc, AcpProcessOrigin::Cold))
}

pub(crate) fn build_acp_standby_spec(
    req: &AcpProxyTurnReq,
    desired_args: &[String],
    session_match_key: &str,
    handshake_timeout: Duration,
) -> Option<StandbyLaunchSpec> {
    build_acp_standby_spec_in_cwd(
        req,
        desired_args,
        session_match_key,
        handshake_timeout,
        current_cwd(),
    )
}

pub(crate) fn build_acp_standby_spec_in_cwd(
    req: &AcpProxyTurnReq,
    desired_args: &[String],
    session_match_key: &str,
    handshake_timeout: Duration,
    cwd: Option<PathBuf>,
) -> Option<StandbyLaunchSpec> {
    if acp_uses_session_specific_env(req) {
        return None;
    }
    let extra = &req.harness.launch.extra_path_dirs;
    let (env, removed_env) = build_acp_effective_env(req, extra);
    let identity = build_standby_identity(&StandbyKeyInput {
        protocol: StandbyProtocol::AcpStdio,
        harness_id: &req.harness.id,
        command: &req.harness.command,
        extra_path_dirs: extra,
        args: desired_args,
        cwd: cwd.as_ref(),
        env: &env,
        removed_env: &removed_env,
        ephemeral: req.ephemeral,
        session_match_key,
    });
    Some(StandbyLaunchSpec {
        key: identity.key,
        harness_id: req.harness.id.clone(),
        protocol: StandbyProtocol::AcpStdio,
        program: identity.program,
        binary_path: identity.binary_path,
        binary_sig: identity.binary_sig,
        args: desired_args.to_vec(),
        cwd,
        env,
        removed_env,
        session_match_key: session_match_key.to_owned(),
        handshake_timeout,
        rpc_mcp: None,
        interactive: req.mcp.is_some() && !req.ephemeral,
    })
}

fn acp_uses_session_specific_env(req: &AcpProxyTurnReq) -> bool {
    if req.ephemeral || req.mcp.is_none() {
        return false;
    }
    if !matches!(
        req.harness.launch.mcp_delivery,
        AcpMcpDelivery::AcpSessionServers
    ) {
        return true;
    }
    let has_session_token = |value: &String| {
        value.contains("{mcp_url}") || value.contains("{mcp_token}")
    };
    if req.harness.disable_default_tools
        && req
            .harness
            .launch
            .disable_tools_env
            .values()
            .any(has_session_token)
    {
        return true;
    }
    req.harness
        .launch
        .permission_modes
        .get(&req.permission_mode)
        .is_some_and(|binding| binding.env.values().any(has_session_token))
}

fn build_acp_effective_env(
    req: &AcpProxyTurnReq,
    extra: &[String],
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), crate::auth::extended_path_with(extra));
    for (k, v) in crate::auth::load_saved_env(&req.harness.id) {
        env.insert(k, v);
    }
    for (k, v) in acp_child_env(req) {
        env.insert(k, v);
    }
    let mut removed_env = Vec::new();
    if req.harness.launch.agent_only.is_some() {
        removed_env.extend(crate::agent_session::PRIVATE_ENV.map(String::from));
    }
    if req.ephemeral {
        for (k, v) in &req.harness.launch.ephemeral_env {
            env.insert(k.clone(), v.clone());
        }
        env.remove("NACHO_MCP_TOKEN");
        env.remove("NACHO_MCP_URL");
        removed_env.push("NACHO_MCP_TOKEN".to_owned());
        removed_env.push("NACHO_MCP_URL".to_owned());
    }
    (env, removed_env)
}

pub(crate) fn spawn_acp_from_spec(spec: &StandbyLaunchSpec) -> Result<WarmAcpProcess, String> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    for k in &spec.removed_env {
        cmd.env_remove(k);
    }
    finish_spawn(cmd, spec.key.command.clone(), spec.session_match_key.clone())
}

pub(crate) async fn spawn_and_init_standby(
    spec: &StandbyLaunchSpec,
) -> Result<WarmAcpProcess, String> {
    let mut proc = spawn_acp_from_spec(spec)?;
    let init_id = proc.next_id();
    if let Err(err) = send_rpc(
        &mut proc.stdin,
        init_id,
        "initialize",
        client_init(spec.interactive),
    )
    .await
    {
        proc.kill_and_reap().await;
        return Err(err);
    }
    match wait_standby_init(&mut proc, init_id, spec.handshake_timeout).await {
        Ok(()) => Ok(proc),
        Err(err) => {
            proc.kill_and_reap().await;
            Err(err)
        }
    }
}

async fn wait_standby_init(
    proc: &mut WarmAcpProcess,
    target_id: u64,
    timeout: Duration,
) -> Result<(), String> {
    let future = async {
        while let Ok(Some(raw)) = proc.reader.next_line().await {
            if let Ok(val) = serde_json::from_str::<Value>(&raw)
                && val.get("id").and_then(Value::as_u64) == Some(target_id)
            {
                if let Some(err) = val.get("error") {
                    return Err(format!("ACP standby initialize error: {err}"));
                }
                validate_version(&val["result"])?;
                proc.supports_audio = supports_audio(&val["result"]);
                proc.supports_steering = val["result"]["_meta"]["steering"]["supported"] == true;
                return Ok(());
            }
        }
        Err("ACP standby exited before initialize completed".to_owned())
    };
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| "ACP standby initialize timed out".to_owned())?
}

pub(crate) async fn delete_acp_session(
    warm: Option<WarmAcpProcess>,
    harness: &AcpHarnessProfile,
    ext_id: &str,
) {
    let mut proc = if let Some(mut p) = warm
        && p.is_alive()
    {
        p
    } else {
        let Ok(spawned) = spawn_bare_acp(harness).await else {
            return;
        };
        spawned
    };
    if proc.next_rpc_id == 1 {
        let id = proc.next_id();
        if send_rpc(&mut proc.stdin, id, "initialize", init_params())
            .await
            .is_err()
        {
            return;
        }
        let _ = wait_simple_reply(&mut proc, id).await;
    }
    if proc.open_session_id.as_deref() == Some(ext_id) {
        let close_id = proc.next_id();
        let close = if harness.launch.session_server_command.as_ref() == Some(&proc.command) {
            "session/stop"
        } else {
            "session/close"
        };
        let _ = send_rpc(
            &mut proc.stdin,
            close_id,
            close,
            json!({ "sessionId": ext_id }),
        )
        .await;
        let _ = wait_simple_reply(&mut proc, close_id).await;
    }
    let del_id = proc.next_id();
    let _ = send_rpc(
        &mut proc.stdin,
        del_id,
        "session/delete",
        json!({ "sessionId": ext_id }),
    )
    .await;
    let _ = wait_simple_reply(&mut proc, del_id).await;
}

pub(crate) async fn spawn_acp_process(
    req: &AcpProxyTurnReq,
    args: &[String],
    match_key: &str,
) -> Result<WarmAcpProcess, String> {
    let extra = &req.harness.launch.extra_path_dirs;
    let mut cmd = Command::new(crate::auth::resolve_binary_with(&req.harness.command, extra));
    cmd.args(args)
        .env("PATH", crate::auth::extended_path_with(extra))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = current_cwd() {
        cmd.current_dir(cwd);
    }
    crate::auth::apply_saved_env(&mut cmd, &req.harness.id);
    for (k, v) in acp_child_env(req) {
        cmd.env(k, v);
    }
    crate::complete::apply_env(&mut cmd, req);
    if req.harness.launch.agent_only.is_some() {
        for key in crate::agent_session::PRIVATE_ENV {
            cmd.env_remove(key);
        }
    }
    finish_spawn(cmd, req.harness.command.clone(), match_key.to_owned())
}

async fn spawn_bare_acp(harness: &AcpHarnessProfile) -> Result<WarmAcpProcess, String> {
    let args = full_args(harness);
    let extra = &harness.launch.extra_path_dirs;
    let mut cmd = Command::new(crate::auth::resolve_binary_with(&harness.command, extra));
    cmd.args(&args)
        .env("PATH", crate::auth::extended_path_with(extra))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::auth::apply_saved_env(&mut cmd, &harness.id);
    finish_spawn(cmd, harness.command.clone(), String::new())
}

fn finish_spawn(
    mut cmd: Command,
    command: String,
    match_key: String,
) -> Result<WarmAcpProcess, String> {
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{command}`: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "ACP child stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "ACP child stdout unavailable".to_owned())?;
    let stderr_buf = Arc::new(Mutex::new(String::new()));
    let stderr_task = child
        .stderr
        .take()
        .map(|stderr| spawn_stderr_drain(stderr, stderr_buf.clone()));
    Ok(WarmAcpProcess {
        projection: Default::default(),
        children: Default::default(),
        supports_audio: false,
        command,
        match_key,
        child,
        stdin,
        reader: crate::inbox::Inbox::new(stdout),
        stderr_buf,
        stderr_task,
        next_rpc_id: 1,
        open_session_id: None,
        supports_steering: false,
        applied_mode: None,
        applied_model: None,
        applied_effort: None,
        config_options: Vec::new(),
    })
}

fn spawn_stderr_drain(mut stderr: ChildStderr, buf: Arc<Mutex<String>>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut chunk = [0_u8; 1024];
        while let Ok(n) = stderr.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&chunk[..n]);
            let mut guard = buf.lock().await;
            if guard.len() < 8192 {
                guard.push_str(&text);
            }
        }
    })
}

async fn exit_detail(proc: &mut WarmAcpProcess) -> Option<String> {
    if let Some(task) = proc.stderr_task.take() {
        let _ = tokio::time::timeout(Duration::from_millis(100), task).await;
    }
    last_stderr_line(&proc.stderr_buf).await
}

async fn last_stderr_line(buf: &Arc<Mutex<String>>) -> Option<String> {
    let guard = buf.lock().await;
    guard
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(180).collect())
}

async fn ensure_acp_session(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut TurnIo<'_>,
) -> Result<AcpSession, AttemptErr> {
    let resume_id = resolve_resume_id(state, req).await;
    if let Some(existing) = &resume_id
        && io.proc.open_session_id.as_deref() == Some(existing.as_str())
    {
        return Ok(AcpSession { id: existing.clone(), live: live_catalog_from_proc(&io.proc), created_new: false });
    }
    close_open_session(io).await?;
    let mcp_params = session_mcp_params(state, req).await.map_err(AttemptErr::Final)?;
    if let Some(existing) = resume_id
        && let Some(live) = try_load_session(state, &req.session_id, &existing, &mcp_params, io).await?
    {
        return Ok(AcpSession { id: existing, live, created_new: false });
    }
    let new_id = io.proc.next_id();
    send_rpc(&mut io.proc.stdin, new_id, "session/new", mcp_params)
        .await
        .map_err(AttemptErr::Retryable)?;
    let created = read_until_id(io, new_id, "ACP session/new")
        .await
        .map_err(AcpReplyErr::into_attempt_err)?;
    let id = created.get("sessionId").and_then(Value::as_str);
    if req.ephemeral && id.is_none_or(str::is_empty) {
        return Err(AttemptErr::Final("Missing temporary ACP session ID".into()));
    }
    let id = id.unwrap_or(&req.session_id).to_owned();
    let live = record_live_session_state(&mut io.proc, &created);
    if !req.ephemeral {
        state.set_external_id(&req.session_id, id.clone()).await;
    }
    Ok(AcpSession { id, live, created_new: true })
}

fn record_live_session_state(proc: &mut WarmAcpProcess, result: &Value) -> AcpDiscoveredCatalog {
    let cfg_opts = result
        .get("configOptions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    proc.config_options = cfg_opts.to_vec();
    let live = crate::models::parse_acp_session_catalog(result);
    sync_applied_options(proc, cfg_opts, &live);
    live
}

fn sync_applied_options(proc: &mut WarmAcpProcess, options: &[Value], live: &AcpDiscoveredCatalog) {
    proc.applied_mode = current_option_value(options, &["mode"], live.mode_config_id.as_deref());
    proc.applied_model = current_option_value(options, &["model"], live.model_config_id.as_deref());
    proc.applied_effort = current_option_value(
        options,
        &["thought_level", "thinking"],
        live.thought_config_id.as_deref(),
    );
}

fn live_catalog_from_proc(proc: &WarmAcpProcess) -> AcpDiscoveredCatalog {
    if proc.config_options.is_empty() {
        return AcpDiscoveredCatalog::default();
    }
    crate::models::parse_acp_session_catalog(
        &json!({ "configOptions": &proc.config_options }),
    )
}

fn set_config_options(proc: &mut WarmAcpProcess, options: &[Value]) {
    proc.config_options = options.to_vec();
    let live = crate::models::parse_acp_session_catalog(
        &json!({ "configOptions": options }),
    );
    sync_applied_options(proc, options, &live);
}

fn update_config_options(proc: &mut WarmAcpProcess, result: &Value) -> bool {
    let Some(options) = result.get("configOptions").and_then(Value::as_array) else {
        return false;
    };
    set_config_options(proc, options);
    true
}

fn finish_model_update(proc: &mut WarmAcpProcess, result: &Value, model: &str) {
    if !update_config_options(proc, result) {
        proc.config_options.clear();
        proc.applied_effort = None;
    }
    proc.applied_model = Some(model.to_owned());
}

fn current_option_value(
    options: &[Value],
    categories: &[&str],
    config_id: Option<&str>,
) -> Option<String> {
    options
        .iter()
        .find(|option| {
            option
                .get("category")
                .and_then(Value::as_str)
                .is_some_and(|category| categories.contains(&category))
                || config_id.is_some_and(|id| {
                    option.get("id").and_then(Value::as_str) == Some(id)
                        || option.get("configId").and_then(Value::as_str) == Some(id)
                })
        })
        .and_then(|option| option.get("currentValue").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

async fn try_rpc_call(
    io: &mut TurnIo<'_>,
    method: &str,
    params: Value,
) -> Result<Option<Value>, AttemptErr> {
    let id = io.proc.next_id();
    send_rpc(&mut io.proc.stdin, id, method, params)
        .await
        .map_err(AttemptErr::Retryable)?;
    match read_until_id(io, id, method).await {
        Ok(result) => Ok(Some(result)),
        Err(AcpReplyErr::Server(_)) => Ok(None),
        Err(err) => Err(err.into_attempt_err()),
    }
}

async fn apply_acp_session_options(
    req: &AcpProxyTurnReq,
    ext_id: &str,
    live: &AcpDiscoveredCatalog,
    io: &mut TurnIo<'_>,
) -> Result<(), AttemptErr> {
    apply_acp_permission_mode(req, ext_id, live, io).await?;
    apply_acp_model(req, ext_id, io).await?;
    apply_acp_effort(req, ext_id, io).await
}

async fn apply_acp_model(
    req: &AcpProxyTurnReq,
    ext_id: &str,
    io: &mut TurnIo<'_>,
) -> Result<(), AttemptErr> {
    let Some(model) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let resend = req.harness.launch.agent_only.as_ref().is_some_and(|a| a.resend_current_model);
    if !resend && io.proc.applied_model.as_deref() == Some(model) {
        return Ok(());
    }
    let config_id = req.model_config_id.as_deref().unwrap_or("model");
    if let Some(result) = try_rpc_call(
        io,
        "session/set_config_option",
        json!({ "sessionId": ext_id, "configId": config_id, "value": model }),
    )
    .await?
    {
        finish_model_update(&mut io.proc, &result, model);
        return Ok(());
    }
    if let Some(result) = try_rpc_call(
        io,
        "session/set_model",
        json!({ "sessionId": ext_id, "modelId": model }),
    )
    .await?
    {
        finish_model_update(&mut io.proc, &result, model);
    } else if req.ephemeral {
        return Err(AttemptErr::Final("Requested model unavailable".to_owned()));
    }
    Ok(())
}

fn effort_candidates(
    effort: nacho_contracts::llm::ReasoningEffort,
    thought: Option<&crate::models::ThoughtOption>,
) -> Vec<String> {
    let mut values = thought
        .map(|option| option.values_for(effort))
        .unwrap_or_default();
    if values.is_empty() {
        values.push(effort_wire_str(effort).to_owned());
        if effort == nacho_contracts::llm::ReasoningEffort::Off {
            values.push("none".to_owned());
        }
    }
    values
}

fn requested_effort_values(
    req: &AcpProxyTurnReq,
    thought: Option<&crate::models::ThoughtOption>,
) -> Vec<String> {
    if let Some(value) = req
        .reasoning_effort_value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return vec![value.to_owned()];
    }
    req.reasoning_effort
        .map(|effort| effort_candidates(effort, thought))
        .unwrap_or_default()
}

async fn apply_acp_effort(
    req: &AcpProxyTurnReq,
    ext_id: &str,
    io: &mut TurnIo<'_>,
) -> Result<(), AttemptErr> {
    let thought = crate::models::extract_thought_option(&io.proc.config_options);
    let candidates = requested_effort_values(req, thought.as_ref());
    if candidates.is_empty()
        || io
            .proc
            .applied_effort
            .as_ref()
            .is_some_and(|current| candidates.contains(current))
    {
        return Ok(());
    }
    let config_id = thought
        .and_then(|option| option.config_id)
        .or_else(|| req.thought_config_id.clone())
        .unwrap_or_else(|| "thought_level".to_owned());
    for value in candidates {
        if let Some(result) = try_rpc_call(
            io,
            "session/set_config_option",
            json!({ "sessionId": ext_id, "configId": config_id, "value": value }),
        )
        .await?
        {
            update_config_options(&mut io.proc, &result);
            io.proc.applied_effort = Some(value);
            return Ok(());
        }
    }
    Ok(())
}

fn resolve_acp_mode_id<'a>(
    req: &'a AcpProxyTurnReq,
    live: &'a AcpDiscoveredCatalog,
) -> Option<&'a str> {
    if let Some(explicit) = req
        .harness
        .launch
        .permission_modes
        .get(&req.permission_mode)
        .and_then(|b| b.acp_mode_id.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        return Some(explicit);
    }
    let available = if !live.available_modes.is_empty() {
        &live.available_modes
    } else {
        &req.available_modes
    };
    available
        .iter()
        .find(|raw| PermissionMode::parse(raw) == Some(req.permission_mode))
        .map(String::as_str)
}

async fn apply_acp_permission_mode(
    req: &AcpProxyTurnReq,
    ext_id: &str,
    live: &AcpDiscoveredCatalog,
    io: &mut TurnIo<'_>,
) -> Result<(), AttemptErr> {
    let Some(mode_id) = resolve_acp_mode_id(req, live) else {
        return Ok(());
    };
    if io.proc.applied_mode.as_deref() == Some(mode_id) {
        return Ok(());
    }
    let config_id = live
        .mode_config_id
        .as_deref()
        .or(req.mode_config_id.as_deref())
        .or(req.harness.launch.mode_config_id.as_deref())
        .unwrap_or("mode");
    if let Some(result) = try_rpc_call(
        io,
        "session/set_config_option",
        json!({ "sessionId": ext_id, "configId": config_id, "value": mode_id }),
    )
    .await?
    {
        update_config_options(&mut io.proc, &result);
        io.proc.applied_mode = Some(mode_id.to_owned());
        return Ok(());
    }
    if let Some(result) = try_rpc_call(
        io,
        "session/set_mode",
        json!({ "sessionId": ext_id, "modeId": mode_id }),
    )
    .await?
    {
        update_config_options(&mut io.proc, &result);
        io.proc.applied_mode = Some(mode_id.to_owned());
    }
    Ok(())
}

fn effort_wire_str(effort: nacho_contracts::llm::ReasoningEffort) -> &'static str {
    use nacho_contracts::llm::ReasoningEffort;
    match effort {
        ReasoningEffort::Off => "off",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Extra => "max",
    }
}

pub(crate) async fn resolve_resume_id(state: &ProxyState, req: &AcpProxyTurnReq) -> Option<String> {
    if req.fresh || req.ephemeral {
        return None;
    }
    match state.external_id(&req.session_id).await {
        Some(id) => Some(id),
        None => req.external_session_id.clone(),
    }
}

async fn close_open_session(io: &mut TurnIo<'_>) -> Result<(), AttemptErr> {
    if let Some(open_id) = io.proc.open_session_id.take() {
        let _ = try_rpc_call(io, "session/close", json!({ "sessionId": open_id })).await?;
    }
    Ok(())
}

async fn try_load_session(
    state: &ProxyState,
    session_id: &str,
    existing: &str,
    mcp_params: &Value,
    io: &mut TurnIo<'_>,
) -> Result<Option<AcpDiscoveredCatalog>, AttemptErr> {
    let mut params = mcp_params.clone();
    if let Some(obj) = params.as_object_mut() {
        obj.insert("sessionId".to_owned(), Value::String(existing.to_owned()));
    }
    let load_id = io.proc.next_id();
    send_rpc(&mut io.proc.stdin, load_id, "session/load", params)
        .await
        .map_err(AttemptErr::Retryable)?;
    io.proc.open_session_id = Some(existing.into());
    match read_until_id(io, load_id, "ACP session/load").await {
        Ok(loaded) => {
            let live = record_live_session_state(&mut io.proc, &loaded);
            state.set_external_id(session_id, existing.to_owned()).await;
            Ok(Some(live))
        }
        Err(AcpReplyErr::Server(_)) => {
            io.proc.open_session_id = None;
            Ok(None)
        }
        Err(err) => Err(err.into_attempt_err()),
    }
}

async fn session_mcp_params(state: &ProxyState, req: &AcpProxyTurnReq) -> Result<Value, String> {
    let cwd = if req.harness.launch.agent_only.is_some() {
        crate::agent_session::workspace(Some(&req.session_id))?
    } else {
        PathBuf::from("/tmp")
    };
    let mut mcp_servers = Vec::new();
    if let Some(mcp) = &req.mcp {
        let port = state.listen_port().await;
        let loopback = format!("http://localhost:{port}/internal/mcp/{}", req.session_id);
        mcp_servers.push(json!({
            "type": "http",
            "name": mcp.server_name,
            "url": loopback,
            "headers": [
                { "name": "Authorization", "value": format!("Bearer {}", state.internal_secret) }
            ]
        }));
    }
    Ok(json!({
        "cwd": cwd,
        "mcpServers": mcp_servers,
    }))
}

pub(crate) fn full_args(harness: &AcpHarnessProfile) -> Vec<String> {
    let mut out = harness.launch.base_args.clone();
    out.extend(harness.args.iter().cloned());
    out
}

pub(crate) fn acp_child_env(req: &AcpProxyTurnReq) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if req.harness.disable_default_tools {
        env.push(("NACHO_DISABLE_DEFAULT_TOOLS".to_owned(), "1".to_owned()));
        for (key, value) in &req.harness.launch.disable_tools_env {
            env.push((key.clone(), render_template(value, req.mcp.as_ref())));
        }
    }
    if let Some(binding) = req
        .harness
        .launch
        .permission_modes
        .get(&req.permission_mode)
    {
        for (key, value) in &binding.env {
            env.push((key.clone(), render_template(value, req.mcp.as_ref())));
        }
    }
    if !matches!(
        req.harness.launch.mcp_delivery,
        AcpMcpDelivery::AcpSessionServers
    ) && let Some(mcp) = &req.mcp
    {
        env.push(("NACHO_MCP_URL".to_owned(), mcp.url.clone()));
        env.push(("NACHO_MCP_TOKEN".to_owned(), mcp.token.clone()));
    }
    env
}

pub(crate) fn validate_version(result: &Value) -> Result<(), String> {
    match result.get("protocolVersion") {
        Some(v) if v != 1 => Err(format!("Unsupported ACP protocol version {v}")),
        _ => Ok(()),
    }
}

pub(crate) fn client_init(interactive: bool) -> Value {
    let mut params = init_params();
    params["clientCapabilities"]["subagents"] = json!({});
    if interactive {
        params["clientCapabilities"]["elicitation"] = json!({"form":{}});
    }
    params
}

pub(crate) fn init_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "session": {"compaction":{}, "notices":{}}, "plan":{},
            "_meta":{"opencode/child-session-updates":true}
        },
        "clientInfo": { "name": "nacho-acp-proxy", "version": crate::VERSION },
    })
}

pub(crate) fn supports_audio(result: &Value) -> bool {
    result.pointer("/agentCapabilities/promptCapabilities/audio") == Some(&Value::Bool(true))
}

pub(crate) fn build_prompt_blocks(req: &AcpProxyTurnReq, created_new: bool) -> Vec<Value> {
    let mut blocks = Vec::new();
    for img in &req.images {
        blocks.push(json!({
            "type": "image",
            "mimeType": img.mime_type,
            "data": img.data_base64,
        }));
    }
    blocks.extend(req.audio.iter().map(|clip| json!({
        "type": "audio", "mimeType": clip.mime_type, "data": clip.data_base64,
    })));
    let prompt = compose_prompt(req, created_new);
    if !prompt.is_empty() || blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": prompt }));
    }
    blocks
}

pub(crate) fn compose_prompt(req: &AcpProxyTurnReq, created_new: bool) -> String {
    match req
        .system_prompt
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(sys) if req.fresh && created_new => format!("{sys}\n\n{}", req.prompt),
        _ => req.prompt.clone(),
    }
}

pub(crate) async fn send_rpc(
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

pub(crate) async fn send_json_line(stdin: &mut ChildStdin, msg: &Value) -> Result<(), String> {
    let line = format!("{msg}\n");
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("failed writing ACP RPC: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("failed flushing ACP RPC: {e}"))
}

async fn wait_simple_reply(proc: &mut WarmAcpProcess, target_id: u64) -> Result<(), String> {
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(5));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => return Err("timeout".to_owned()),
            line = proc.reader.next_line() => {
                let Ok(Some(raw)) = line else { return Err("eof".to_owned()); };
                if let Ok(val) = serde_json::from_str::<Value>(&raw)
                    && val.get("id").and_then(Value::as_u64) == Some(target_id)
                {
                    return Ok(());
                }
            }
        }
    }
}

async fn read_until_id(
    io: &mut TurnIo<'_>,
    target_id: u64,
    phase: &str,
) -> Result<Value, AcpReplyErr> {
    let timeout = io.handshake_timeout;
    loop {
        let line = tokio::select! {
            line = next_line_or_cancel(&mut io.proc, io.cancel_rx, timeout, phase) => line?,
            Some(reply) = io.decisions.next() => {
                send_json_line(&mut io.proc.stdin, &reply).await.map_err(AcpReplyErr::Fatal)?;
                continue;
            }
        };
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if handle_agent_request(io, &val, false)
            .await
            .map_err(AcpReplyErr::Fatal)?
        {
            continue;
        }
        if val.get("method").is_none() && val.get("id").and_then(Value::as_u64) == Some(target_id) {
            if val["error"]["code"] == -32000 {
                return Err(AcpReplyErr::Authentication);
            }
            if let Some(err) = val.get("error") {
                return Err(AcpReplyErr::Server(format!("ACP RPC error: {err}")));
            }
            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
        }
        if val.get("method").is_some() && acp_events::preflight(&val) {
            io.early.push(val);
        }
    }
}

fn flush_early(io: &mut TurnIo<'_>, session: &str) {
    for frame in std::mem::take(&mut io.early) {
        observe(io, session, &frame);
    }
}

fn observe(io: &mut TurnIo<'_>, session: &str, frame: &Value) {
    io.events.observe(io.tx, session, frame);
    if let Some(options) = io.events.options.take() {
        set_config_options(&mut io.proc, &options);
    }
}

async fn read_prompt_stream(
    io: &mut TurnIo<'_>,
    mut target_id: u64,
    ext_id: &str,
    steering: &mut PromptSteering,
) -> Result<crate::turn::Reply, AttemptErr> {
    let timeout = io.prompt_idle_timeout;
    loop {
        let next = tokio::select! {
            line = next_line_or_cancel(&mut io.proc, io.cancel_rx, timeout, "ACP session/prompt") => line,
            Some(reply) = io.decisions.next() => {
                send_json_line(&mut io.proc.stdin, &reply).await.map_err(AttemptErr::Final)?;
                continue;
            }
            Some(input) = steering.inbox.rx.recv(), if !steering.awaiting_handoff() => {
                steering.send(io, ext_id, input).await?;
                continue;
            }
        };
        let line = match next {
            Ok(line) => line,
            Err(AcpReplyErr::Cancelled) => {
                return Ok(cancel_prompt(io, ext_id, steering.active_id(target_id)).await);
            }
            Err(err @ AcpReplyErr::Authentication) => return Err(err.into_attempt_err()),
            Err(AcpReplyErr::Fatal(msg) | AcpReplyErr::Server(msg)) => {
                if let Some(reply) = steering.prior_reply() {
                    return Ok(io.events.take_turn().finish(io.tx, ext_id, &reply));
                }
                return io
                    .events
                    .take_turn()
                    .failure(io.tx, ext_id, msg)
                    .map_err(AttemptErr::Final);
            }
        };
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if val.get("method").is_some() && io.events.tree.owns(&val, ext_id) {
            steering.observe_progress(&mut target_id, &val);
        }
        if handle_agent_request(io, &val, false)
            .await
            .map_err(AttemptErr::Final)?
            || steering.inbox.rpc_reply(&val, true)
        {
            continue;
        }
        if val.get("method").is_some() {
            observe(io, ext_id, &val);
        } else if let Some(reply) = steering.terminal_reply(&mut target_id, val) {
            return Ok(io.events.take_turn().finish(io.tx, ext_id, &reply));
        }
    }
}

async fn cancel_prompt(io: &mut TurnIo<'_>, session: &str, id: u64) -> crate::turn::Reply {
    let cancel = json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}});
    let mut result = json!({});
    let drain = async {
        let replies = io.decisions.cancel_replies();
        let _ = send_json_line(&mut io.proc.stdin, &cancel).await;
        for reply in replies {
            let _ = send_json_line(&mut io.proc.stdin, &reply).await;
        }
        while let Ok(Some(line)) = io.proc.reader.next_line().await {
            let Ok(val) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if handle_agent_request(io, &val, true).await.unwrap_or(false) {
                continue;
            }
            if val["id"].as_u64() == Some(id) && val.get("method").is_none() {
                result["usage"] = val["result"]["usage"].clone();
                break;
            } else {
                observe(io, session, &val);
            }
        }
    };
    let _ = tokio::time::timeout(EPHEMERAL_CLEANUP_TIMEOUT, drain).await;
    result["stopReason"] = json!("cancelled");
    io.events
        .take_turn()
        .finish(io.tx, session, &json!({"result":result}))
}

async fn handle_agent_request(
    io: &mut TurnIo<'_>,
    val: &Value,
    stopping: bool,
) -> Result<bool, String> {
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return Ok(false);
    };
    let mismatch = io
        .proc
        .open_session_id
        .as_deref()
        .is_some_and(|session| !io.events.tree.owns(val, session));
    if method == "$/cancel_request" {
        if !mismatch {
            io.decisions.cancel(&val["params"]["requestId"], true);
        }
        return Ok(true);
    }
    let Some(req_id) = val.get("id") else {
        return Ok(false);
    };
    if !mismatch && !io.ephemeral && !stopping && ask(io, val, method) {
        return Ok(true);
    }
    let reply = if mismatch {
        json!({"jsonrpc":"2.0","id":req_id,"error":{"code":-32602,"message":"Unknown session"}})
    } else if (io.ephemeral || stopping) && method == "session/request_permission" {
        json!({"jsonrpc":"2.0","id":req_id,"result":{"outcome":{"outcome":"cancelled"}}})
    } else if method == "elicitation/create" {
        crate::forms::rpc(req_id, json!({"action":"cancel"}))
    } else {
        build_agent_request_reply(req_id, method, val.get("params"), io.permission_mode, io.agent_only)
    };
    send_json_line(&mut io.proc.stdin, &reply).await?;
    Ok(true)
}

fn ask(io: &mut TurnIo<'_>, v: &Value, method: &str) -> bool {
    let p = &v["params"];
    let id = v["id"].clone();
    if method == "elicitation/create" {
        let p = p.clone();
        return io
            .decisions
            .ask(&v["id"], crate::forms::form(&p), move |answer| {
                crate::forms::rpc(&id, crate::forms::form_result(&p, answer))
            });
    }
    if method != "session/request_permission"
        || should_allow_permission(Some(p), io.permission_mode)
    {
        return false;
    }
    let option = |kind: &str| {
        p["options"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["kind"] == kind)
            .and_then(|o| o["optionId"].as_str())
            .map(str::to_owned)
    };
    let always = (!io.agent_only).then(|| option("allow_always")).flatten();
    let once = option("allow_once");
    let deny = select_permission_option(Some(p), false, io.agent_only);
    if always.is_none() && once.is_none() {
        return false;
    }
    let tool = &p["toolCall"];
    let title = tool["title"]
        .as_str()
        .or_else(|| tool["name"].as_str())
        .unwrap_or("Allow tool call?");
    let dialog =
        crate::forms::permissions(title, &tool["rawInput"], always.is_some(), once.is_some());
    io.decisions.ask(&v["id"], dialog, move |answer| {
        let selected = match answer["action_id"].as_str() {
            Some("always") => always,
            Some("once") => once,
            Some("deny") => deny,
            _ => None,
        };
        let outcome = selected.map_or_else(
            || json!({"outcome":"cancelled"}),
            |id| json!({"outcome":"selected","optionId":id}),
        );
        crate::forms::rpc(&id, json!({"outcome":outcome}))
    })
}

pub(crate) fn build_agent_request_reply(
    req_id: &Value,
    method: &str,
    params: Option<&Value>,
    mode: PermissionMode,
    once_only: bool,
) -> Value {
    if method == "session/request_permission" {
        let allow = should_allow_permission(params, mode);
        let option_id = select_permission_option(params, allow, once_only);
        let outcome = match option_id {
            Some(id) => json!({ "outcome": "selected", "optionId": id }),
            None => json!({ "outcome": "cancelled" }),
        };
        return json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "outcome": outcome },
        });
    }
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "error": { "code": -32601, "message": format!("unsupported client method: {method}") },
    })
}

fn should_allow_permission(params: Option<&Value>, mode: PermissionMode) -> bool {
    let kind = params
        .and_then(|p| {
            if p.pointer("/subject/type").and_then(Value::as_str) == Some("command") {
                return Some("execute");
            }
            p.pointer("/toolCall/kind").and_then(Value::as_str)
        })
        .unwrap_or("other");
    if matches!(kind, "read" | "search" | "fetch" | "think") {
        return true;
    }
    match mode {
        PermissionMode::FullAccess | PermissionMode::Auto => true,
        PermissionMode::AutoAcceptEdits => matches!(kind, "edit" | "delete" | "move"),
        PermissionMode::Supervised => false,
    }
}

fn select_permission_option(params: Option<&Value>, allow: bool, once_only: bool) -> Option<String> {
    let options = params?.get("options")?.as_array()?;
    let preferred: &[&str] = match (allow, once_only) {
        (true, true) => &["allow_once"],
        (false, true) => &["reject_once"],
        (true, false) => &["allow_always", "allow_once"],
        (false, false) => &["reject_once", "reject_always"],
    };
    for &kind in preferred {
        if let Some(id) = options
            .iter()
            .find(|opt| opt.get("kind").and_then(Value::as_str) == Some(kind))
            .and_then(|opt| opt.get("optionId").and_then(Value::as_str))
        {
            return Some(id.to_owned());
        }
    }
    None
}

async fn next_line_or_cancel(
    proc: &mut WarmAcpProcess,
    cancel: &mut oneshot::Receiver<()>,
    timeout: Duration,
    phase: &str,
) -> Result<String, AcpReplyErr> {
    tokio::select! {
        _ = cancel => Err(AcpReplyErr::Cancelled),
        step = tokio::time::timeout(timeout, proc.reader.next_line()) => match step {
            Ok(Ok(Some(line))) => Ok(line),
            Ok(Ok(None)) => {
                let detail = exit_detail(proc).await;
                let msg = match detail {
                    Some(d) => format!("{phase} exited unexpectedly: {d}"),
                    None => format!("{phase} closed stdout unexpectedly"),
                };
                Err(AcpReplyErr::Fatal(msg))
            }
            Ok(Err(e)) => Err(AcpReplyErr::Fatal(format!("{phase} stdout read failed: {e}"))),
            Err(_) => {
                let detail = last_stderr_line(&proc.stderr_buf).await;
                let secs = timeout.as_secs();
                let msg = match detail {
                    Some(d) => format!("{phase} timed out after {secs}s: {d}"),
                    None => format!("{phase} timed out after {secs}s"),
                };
                Err(AcpReplyErr::Fatal(msg))
            }
        }
    }
}
