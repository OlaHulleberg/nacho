use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use nacho_contracts::acp_remote::{AcpMcpBinding, AcpMcpDelivery, AcpProxyTurnReq};
use nacho_contracts::llm::PermissionMode;
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

use crate::cli_stream::{
    apply_permission_mode, apply_tool_lockdown, effort_str, write_mcp_json_file, write_temp_image,
};
use crate::codex_events::CodexEvents;
use crate::standby_pool::{
    StandbyKeyInput, StandbyLaunchSpec, StandbyProtocol, StandbyRpcMcp, build_standby_identity,
    current_cwd,
};
use crate::state::{McpRouteGuard, ProxyState, WarmRpcProcess, render_template};

mod questions;
pub(crate) use questions::PendingQuestions;
use questions::Questions;

const DEFAULT_RPC_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
const ROUTE_SENTINEL: &str = "\x1fnacho-mcp-route\x1f";
const MCP_JSON_FILE_SENTINEL: &str = "\x1fnacho-mcp-json-file\x1f";

#[derive(Clone, Copy, PartialEq, Eq)]
enum RpcProcessOrigin {
    SessionWarm,
    Standby,
    Cold,
}

enum RpcPrepareErr {
    StandbyBroken(String),
    Fatal(String),
}

impl RpcPrepareErr {
    fn into_message(self) -> String {
        match self {
            Self::StandbyBroken(msg) | Self::Fatal(msg) => msg,
        }
    }
}

struct RpcTurnIo<'a> {
    proc: WarmRpcProcess,
    questions: Questions,
    tx: &'a mpsc::UnboundedSender<Value>,
    cancel_rx: oneshot::Receiver<()>,
    permission_mode: PermissionMode,
    disable_default_tools: bool,
    early: Vec<Value>,
    decisions: crate::decisions::Decisions,
}

pub(crate) async fn run_thread_rpc(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: oneshot::Receiver<()>,
) -> crate::turn::Outcome {
    let loopback = state.loopback_mcp(&req.session_id, req.mcp.as_ref()).await;
    let match_key = rpc_match_key(req, loopback.as_ref());
    let spec = build_rpc_standby_spec(state, req, &match_key).await;
    let (proc, origin) = acquire_rpc_process(state, req, &spec, &match_key).await?;
    let mut mcp_guard = bind_rpc_mcp_route(state, req, &proc);
    let mut io = RpcTurnIo {
        questions: Questions::new(req.turn_id, state.questions(req).await, tx.clone()),
        proc,
        tx,
        early: Vec::new(),
        decisions: crate::decisions::Decisions::new(state, req),
        cancel_rx,
        permission_mode: req.permission_mode,
        disable_default_tools: req.ephemeral
            || (req.harness.disable_default_tools && req.mcp.is_some()),
    };
    io.early = io.proc.reader.wake(tx).await;
    let thread_id = match prepare_with_fallback(state, req, &mut io, origin, &spec).await {
        Ok((id, updated_guard)) => {
            if updated_guard.is_some() {
                mcp_guard = updated_guard;
            }
            id
        }
        Err(err) => {
            drop(mcp_guard);
            io.proc.kill_and_reap().await;
            return Err(err);
        }
    };
    io.proc.open_thread_id = Some(thread_id.clone());
    let mut steering = crate::steering::Steering::open(state, req, tx, true).await;
    let turn_res = send_rpc_turn(req, &thread_id, &mut io, &mut steering).await;
    io.decisions.close().await;
    drop(mcp_guard);
    finish_rpc_turn(state, req, io.proc, turn_res).await
}

async fn prepare_with_fallback(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut RpcTurnIo<'_>,
    origin: RpcProcessOrigin,
    spec: &StandbyLaunchSpec,
) -> Result<(String, Option<McpRouteGuard>), String> {
    match prepare_rpc_thread(state, req, io, origin, spec).await {
        Ok(id) => Ok((id, None)),
        Err(RpcPrepareErr::StandbyBroken(_)) => {
            io.early.clear();
            let fresh = spawn_rpc_from_spec(spec)?;
            let broken = std::mem::replace(&mut io.proc, fresh);
            broken.kill_and_reap().await;
            let guard = bind_rpc_mcp_route(state, req, &io.proc);
            let id = prepare_rpc_thread(state, req, io, RpcProcessOrigin::Cold, spec)
                .await
                .map_err(RpcPrepareErr::into_message)?;
            Ok((id, guard))
        }
        Err(err) => Err(err.into_message()),
    }
}

async fn prepare_rpc_thread(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut RpcTurnIo<'_>,
    origin: RpcProcessOrigin,
    spec: &StandbyLaunchSpec,
) -> Result<String, RpcPrepareErr> {
    if io.proc.next_rpc_id == 1 {
        run_rpc_handshake(io)
            .await
            .map_err(RpcPrepareErr::Fatal)?;
        if origin == RpcProcessOrigin::Cold {
            state.standby_procs.schedule_replenish(spec.clone()).await;
        }
    }
    ensure_thread(state, req, io, origin).await
}

async fn run_rpc_handshake(io: &mut RpcTurnIo<'_>) -> Result<(), String> {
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
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    )
    .await
}

async fn send_rpc_turn(
    req: &AcpProxyTurnReq,
    thread_id: &str,
    io: &mut RpcTurnIo<'_>,
    steering: &mut crate::steering::Steering,
) -> crate::turn::Outcome {
    let (turn_params, turn_temp_files) = build_turn_params(req, thread_id)?;
    let _ = io
        .tx
        .send(json!({ "type": "status", "detail": "Thinking..." }));
    let turn_req_id = io.proc.next_id();
    send_rpc(&mut io.proc.stdin, turn_req_id, "turn/start", turn_params).await?;
    let res = read_turn_stream(io, turn_req_id, thread_id, steering).await;
    for path in &turn_temp_files {
        let _ = std::fs::remove_file(path);
    }
    res
}

async fn finish_rpc_turn(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    mut proc: WarmRpcProcess,
    turn_res: crate::turn::Outcome,
) -> crate::turn::Outcome {
    if req.ephemeral {
        proc.kill_and_reap().await;
        return turn_res;
    }
    match turn_res {
        Ok(answer) => {
            if answer.stop.is_none() && proc.is_alive() {
                state.put_warm_rpc(&req.session_id, proc).await;
            } else {
                proc.kill_and_reap().await;
            }
            Ok(answer)
        }
        Err(err) => {
            proc.kill_and_reap().await;
            Err(err)
        }
    }
}

fn bind_rpc_mcp_route(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    proc: &WarmRpcProcess,
) -> Option<McpRouteGuard> {
    if req.ephemeral {
        return None;
    }
    let route_id = proc.mcp_route_id.as_deref()?;
    let mcp = req.mcp.as_ref()?;
    Some(state.bind_mcp_route(route_id, &req.session_id, mcp.clone()))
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

async fn acquire_rpc_process(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    spec: &StandbyLaunchSpec,
    match_key: &str,
) -> Result<(WarmRpcProcess, RpcProcessOrigin), String> {
    if !req.ephemeral
        && let Some(mut proc) = state.take_warm_rpc(&req.session_id).await
    {
        if proc.matches(&req.harness.command, match_key) && proc.is_alive() {
            return Ok((proc, RpcProcessOrigin::SessionWarm));
        }
        proc.kill_and_reap().await;
    }
    if let Some(mut proc) = state.standby_procs.pop_rpc(&spec.key).await {
        proc.match_key = match_key.to_owned();
        state.standby_procs.schedule_replenish(spec.clone()).await;
        return Ok((proc, RpcProcessOrigin::Standby));
    }
    let proc = spawn_rpc_from_spec(spec)?;
    Ok((proc, RpcProcessOrigin::Cold))
}

pub(crate) async fn build_rpc_standby_spec(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    session_match_key: &str,
) -> StandbyLaunchSpec {
    let listen_port = state.listen_port().await;
    build_rpc_standby_spec_in_cwd(
        req,
        listen_port,
        &state.internal_secret,
        session_match_key,
        current_cwd(),
    )
}

pub(crate) fn build_rpc_standby_spec_in_cwd(
    req: &AcpProxyTurnReq,
    listen_port: u16,
    internal_secret: &str,
    session_match_key: &str,
    cwd: Option<PathBuf>,
) -> StandbyLaunchSpec {
    let (rpc_mcp, placeholder_lb) = if !req.ephemeral
        && let Some(mcp) = &req.mcp
    {
        let cfg = StandbyRpcMcp {
            server_name: mcp.server_name.clone(),
            listen_port,
            internal_secret: internal_secret.to_owned(),
        };
        let lb = AcpMcpBinding {
            server_name: mcp.server_name.clone(),
            url: format!("http://localhost:{listen_port}/internal/mcp/{ROUTE_SENTINEL}"),
            token: internal_secret.to_owned(),
        };
        (Some(cfg), Some(lb))
    } else {
        (None, None)
    };
    let (args, env, removed_env) = build_rpc_canonical_launch(req, placeholder_lb.as_ref());
    let identity = build_standby_identity(&StandbyKeyInput {
        protocol: StandbyProtocol::JsonRpcThreadStream,
        harness_id: &req.harness.id,
        command: &req.harness.command,
        extra_path_dirs: &req.harness.launch.extra_path_dirs,
        args: &args,
        cwd: cwd.as_ref(),
        env: &env,
        removed_env: &removed_env,
        ephemeral: req.ephemeral,
        session_match_key,
    });
    StandbyLaunchSpec {
        interactive: req.mcp.is_some() && !req.ephemeral,
        key: identity.key,
        harness_id: req.harness.id.clone(),
        protocol: StandbyProtocol::JsonRpcThreadStream,
        program: identity.program,
        binary_path: identity.binary_path,
        binary_sig: identity.binary_sig,
        args,
        cwd,
        env,
        removed_env,
        session_match_key: session_match_key.to_owned(),
        handshake_timeout: DEFAULT_RPC_HANDSHAKE_TIMEOUT,
        rpc_mcp,
    }
}

fn build_rpc_canonical_launch(
    req: &AcpProxyTurnReq,
    loopback: Option<&AcpMcpBinding>,
) -> (Vec<String>, BTreeMap<String, String>, Vec<String>) {
    let mut args = req.harness.launch.base_args.clone();
    let mut extra_env = Vec::new();
    apply_tool_lockdown(req, loopback, false, &mut args, &mut extra_env);
    apply_permission_mode(req, loopback, &mut args, &mut extra_env);
    apply_canonical_mcp_delivery(req, loopback, &mut args, &mut extra_env);
    args.extend(req.harness.args.iter().cloned());
    let mut env = BTreeMap::new();
    let extra = &req.harness.launch.extra_path_dirs;
    env.insert("PATH".to_owned(), crate::auth::extended_path_with(extra));
    for (k, v) in crate::auth::load_saved_env(&req.harness.id) {
        env.insert(k, v);
    }
    for (k, v) in extra_env {
        env.insert(k, v);
    }
    let mut removed_env = Vec::new();
    if req.ephemeral {
        for (k, v) in &req.harness.launch.ephemeral_env {
            env.insert(k.clone(), v.clone());
        }
        env.remove("NACHO_MCP_TOKEN");
        env.remove("NACHO_MCP_URL");
        removed_env.push("NACHO_MCP_TOKEN".to_owned());
        removed_env.push("NACHO_MCP_URL".to_owned());
    }
    (args, env, removed_env)
}

fn apply_canonical_mcp_delivery(
    req: &AcpProxyTurnReq,
    mcp: Option<&AcpMcpBinding>,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) {
    let Some(mcp) = mcp else {
        return;
    };
    match &req.harness.launch.mcp_delivery {
        AcpMcpDelivery::JsonFileFlag { flag, strict_args } => {
            args.push(flag.clone());
            args.push(MCP_JSON_FILE_SENTINEL.to_owned());
            if req.harness.disable_default_tools {
                for item in strict_args {
                    args.push(render_template(item, Some(mcp)));
                }
            }
        }
        AcpMcpDelivery::TemplatedArgsAndEnv {
            args: tpl_args,
            env: tpl_env,
        } => {
            for item in tpl_args {
                args.push(render_template(item, Some(mcp)));
            }
            for (k, v) in tpl_env {
                env.push((k.clone(), render_template(v, Some(mcp))));
            }
        }
        AcpMcpDelivery::EnvOnly | AcpMcpDelivery::AcpSessionServers => {
            env.push(("NACHO_MCP_URL".to_owned(), mcp.url.clone()));
            env.push(("NACHO_MCP_TOKEN".to_owned(), mcp.token.clone()));
        }
    }
}

struct MaterializedRpcLaunch {
    args: Vec<String>,
    env: BTreeMap<String, String>,
    temp_files: Vec<PathBuf>,
    mcp_route_id: Option<String>,
}

fn materialize_rpc_launch(spec: &StandbyLaunchSpec) -> Result<MaterializedRpcLaunch, String> {
    let Some(cfg) = &spec.rpc_mcp else {
        return Ok(MaterializedRpcLaunch {
            args: spec.args.clone(),
            env: spec.env.clone(),
            temp_files: Vec::new(),
            mcp_route_id: None,
        });
    };
    let route_id = format!("rpc-{}", crate::state::random_hex_secret()?);
    let real_lb = AcpMcpBinding {
        server_name: cfg.server_name.clone(),
        url: format!(
            "http://localhost:{}/internal/mcp/{route_id}",
            cfg.listen_port
        ),
        token: cfg.internal_secret.clone(),
    };
    let mut temp_files = Vec::new();
    let mut args = Vec::with_capacity(spec.args.len());
    for arg in &spec.args {
        if arg == MCP_JSON_FILE_SENTINEL {
            let path = write_mcp_json_file(&route_id, 0, &real_lb)?;
            args.push(path.to_string_lossy().into_owned());
            temp_files.push(path);
        } else {
            args.push(arg.replace(ROUTE_SENTINEL, &route_id));
        }
    }
    let env = spec
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.replace(ROUTE_SENTINEL, &route_id)))
        .collect();
    Ok(MaterializedRpcLaunch {
        args,
        env,
        temp_files,
        mcp_route_id: Some(route_id),
    })
}

pub(crate) fn spawn_rpc_from_spec(spec: &StandbyLaunchSpec) -> Result<WarmRpcProcess, String> {
    let launch = materialize_rpc_launch(spec)?;
    let mut cmd = Command::new(&spec.program);
    cmd.args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }
    for k in &spec.removed_env {
        cmd.env_remove(k);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{}`: {e}", spec.key.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "rpc stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "rpc stdout unavailable".to_owned())?;
    Ok(WarmRpcProcess {
        command: spec.key.command.clone(),
        match_key: spec.session_match_key.clone(),
        child,
        stdin,
        reader: crate::inbox::Inbox::new(stdout),
        next_rpc_id: 1,
        open_thread_id: None,
        temp_files: launch.temp_files,
        mcp_route_id: launch.mcp_route_id,
    })
}

pub(crate) async fn spawn_and_init_standby(
    spec: &StandbyLaunchSpec,
) -> Result<WarmRpcProcess, String> {
    let mut proc = spawn_rpc_from_spec(spec)?;
    match init_rpc_standby(&mut proc, spec.handshake_timeout).await {
        Ok(()) => Ok(proc),
        Err(err) => {
            proc.kill_and_reap().await;
            Err(err)
        }
    }
}

async fn init_rpc_standby(proc: &mut WarmRpcProcess, timeout: Duration) -> Result<(), String> {
    let init_id = proc.next_id();
    send_rpc(
        &mut proc.stdin,
        init_id,
        "initialize",
        json!({ "clientInfo": { "name": "nacho-acp-proxy", "version": "0.1.0" } }),
    )
    .await?;
    let wait_reply = async {
        while let Ok(Some(raw)) = proc.reader.next_line().await {
            if let Ok(val) = serde_json::from_str::<Value>(&raw)
                && val.get("id").and_then(Value::as_u64) == Some(init_id)
            {
                if let Some(err) = val.get("error") {
                    return Err(format_rpc_error(err));
                }
                return Ok(());
            }
        }
        Err("JSON-RPC standby closed stdout before initialize completed".to_owned())
    };
    tokio::time::timeout(timeout, wait_reply)
        .await
        .map_err(|_| "JSON-RPC standby initialize timed out".to_owned())??;
    send_json_line(
        &mut proc.stdin,
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    )
    .await
}

async fn ensure_thread(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut RpcTurnIo<'_>,
    origin: RpcProcessOrigin,
) -> Result<String, RpcPrepareErr> {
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
    if let Some(ext_id) = existing
        && try_resume_thread(req, &ext_id, io, origin).await?
    {
        return Ok(ext_id);
    }
    start_new_thread(state, req, io, origin).await
}

async fn try_resume_thread(
    req: &AcpProxyTurnReq,
    ext_id: &str,
    io: &mut RpcTurnIo<'_>,
    origin: RpcProcessOrigin,
) -> Result<bool, RpcPrepareErr> {
    let resume_id = io.proc.next_id();
    let params = build_thread_resume_params(req, ext_id);
    send_rpc(&mut io.proc.stdin, resume_id, "thread/resume", params)
        .await
        .map_err(|msg| map_transport_err(msg, origin))?;
    io.proc.open_thread_id = Some(ext_id.to_owned());
    match read_rpc_reply(io, resume_id).await {
        Ok(_) => {
            io.proc.open_thread_id = Some(ext_id.to_owned());
            Ok(true)
        }
        Err(RpcReplyErr::Server(_)) => {
            io.proc.open_thread_id = None;
            Ok(false)
        }
        Err(RpcReplyErr::Fatal(err)) => Err(map_transport_err(err, origin)),
        Err(RpcReplyErr::Cancelled) => Err(RpcPrepareErr::Fatal("turn cancelled".to_owned())),
    }
}

async fn start_new_thread(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    io: &mut RpcTurnIo<'_>,
    origin: RpcProcessOrigin,
) -> Result<String, RpcPrepareErr> {
    let start_id = io.proc.next_id();
    let params = build_thread_start_params(req);
    send_rpc(&mut io.proc.stdin, start_id, "thread/start", params)
        .await
        .map_err(|msg| map_transport_err(msg, origin))?;
    let res = match read_rpc_reply(io, start_id).await {
        Ok(val) => val,
        Err(RpcReplyErr::Fatal(msg)) => return Err(map_transport_err(msg, origin)),
        Err(err) => return Err(RpcPrepareErr::Fatal(err.into_message())),
    };
    let thread_id = res
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| RpcPrepareErr::Fatal("thread/start did not return thread.id".to_owned()))?;
    if !req.ephemeral {
        state.set_external_id(&req.session_id, thread_id.clone()).await;
        io.proc.open_thread_id = Some(thread_id.clone());
    }
    Ok(thread_id)
}

fn map_transport_err(msg: String, origin: RpcProcessOrigin) -> RpcPrepareErr {
    if origin == RpcProcessOrigin::Standby {
        RpcPrepareErr::StandbyBroken(msg)
    } else {
        RpcPrepareErr::Fatal(msg)
    }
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
    input.extend(req.audio.iter().map(|clip| json!({
        "type": "audio",
        "url": format!("data:{};base64,{}", clip.mime_type, clip.data_base64),
    })));
    if !req.prompt.is_empty() || input.is_empty() {
        input.push(json!({ "type": "text", "text": req.prompt }));
    }
    let mut obj = Map::new();
    obj.insert("threadId".to_owned(), Value::String(thread_id.to_owned()));
    obj.insert("input".to_owned(), Value::Array(input));
    if let Some(model) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if let Some(tier) = &req.service_tier {
        obj.insert("serviceTier".to_owned(), Value::String(tier.clone()));
    }
    let native = req
        .reasoning_effort_value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(level) = native.map(str::to_owned).or_else(|| {
        req.reasoning_effort.map(|effort| {
            let level = match effort_str(effort) {
                "max" => "xhigh",
                other => other,
            };
            level.to_owned()
        })
    }) {
        obj.insert("effort".to_owned(), Value::String(level));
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

enum RpcLineErr {
    Cancelled,
    Transport(String),
}

enum RpcReplyErr {
    Server(String),
    Fatal(String),
    Cancelled,
}

impl RpcReplyErr {
    fn into_message(self) -> String {
        match self {
            Self::Server(msg) | Self::Fatal(msg) => msg,
            Self::Cancelled => "turn cancelled".to_owned(),
        }
    }
}

async fn read_rpc_reply(io: &mut RpcTurnIo<'_>, target_id: u64) -> Result<Value, RpcReplyErr> {
    loop {
        let next = tokio::select! {
            line = next_line_or_cancel(&mut io.proc, &mut io.cancel_rx) => line,
            Some(reply) = io.decisions.next() => {
                send_json_line(&mut io.proc.stdin, &reply).await.map_err(RpcReplyErr::Fatal)?;
                continue;
            }
        };
        let line = match next {
            Ok(line) => line,
            Err(RpcLineErr::Cancelled) => return Err(RpcReplyErr::Cancelled),
            Err(RpcLineErr::Transport(msg)) => return Err(RpcReplyErr::Fatal(msg)),
        };
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if val.get("method").is_some() {
            if val.get("id").is_some() && val["params"]["turnId"].is_null() {
                let valid = io
                    .proc
                    .open_thread_id
                    .as_deref()
                    .is_none_or(|thread| matches_turn(&val, thread, None));
                handle_server_request(io, &val, valid)
                    .await
                    .map_err(RpcReplyErr::Fatal)?;
            } else {
                io.early.push(val);
            }
        } else if val["id"].as_u64() == Some(target_id) {
            if let Some(err) = val.get("error") {
                return Err(RpcReplyErr::Server(format_rpc_error(err)));
            }
            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

async fn steer_turn(
    io: &mut RpcTurnIo<'_>,
    steering: &mut crate::steering::Steering,
    req: nacho_contracts::agent::ExternalSteerReq,
    thread_id: &str,
    turn_id: &str,
) -> Result<(), String> {
    let id = io.proc.next_id();
    let mut input = Vec::new();
    for image in &req.images {
        let url = format!("data:{};base64,{}", image.mime_type, image.data_base64);
        input.push(json!({"type":"image","url":url}));
    }
    input.push(json!({"type":"text","text":req.prompt}));
    let params = json!({
        "threadId":thread_id, "expectedTurnId":turn_id, "input":input,
        "clientUserMessageId":req.id,
    });
    steering.track(&req, req.id.clone(), Some(id));
    send_rpc(&mut io.proc.stdin, id, "turn/steer", params).await
}

fn matches_turn(val: &Value, thread_id: &str, active: Option<&str>) -> bool {
    let params = &val["params"];
    let turns = [&params["turnId"], &params["turn"]["id"]];
    [
        &params["threadId"],
        &params["thread"]["id"],
        &params["conversationId"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .all(|id| id == thread_id)
        && turns
            .into_iter()
            .filter_map(Value::as_str)
            .all(|id| active.is_none_or(|current| id == current))
}

fn observe_input(
    questions: &mut Questions,
    steering: &mut crate::steering::Steering,
    val: &Value,
    turn_id: Option<&str>,
    thread_id: &str,
) {
    let p = &val["params"];
    if matches!(
        val["method"].as_str(),
        Some("item/started" | "item/completed")
    ) && p["threadId"] == thread_id
        && p["turnId"].as_str() == turn_id
        && turn_id.is_some()
        && p["item"]["type"] == "userMessage"
        && let Some(id) = p["item"]["clientId"].as_str()
    {
        if steering.expects(id) {
            questions.received(id);
        }
        steering.receipt(id, true);
    }
}

async fn next_turn_line(
    io: &mut RpcTurnIo<'_>,
    steering: &mut crate::steering::Steering,
    thread_id: &str,
    turn_id: &str,
) -> Result<String, RpcLineErr> {
    loop {
        let timeout = io.questions.next_timeout();
        tokio::select! {
            line = next_line_or_cancel(&mut io.proc, &mut io.cancel_rx) => return line,
            Some(reply) = io.decisions.next() => {
                send_json_line(&mut io.proc.stdin, &reply).await.map_err(RpcLineErr::Transport)?;
            }
            Some(mut input) = steering.rx.recv() => {
                if let Some(answers) = input.answers.take() {
                    if let Some(reply) = io.questions.answer(&input.id, answers) {
                        send_json_line(&mut io.proc.stdin, &reply).await.map_err(RpcLineErr::Transport)?;
                    }
                } else {
                    steer_turn(io, steering, input, thread_id, turn_id).await.map_err(RpcLineErr::Transport)?;
                }
            }
            id = questions::expired(timeout) => {
                if let Some(reply) = io.questions.answer(&id, BTreeMap::new()) {
                    send_json_line(&mut io.proc.stdin, &reply).await.map_err(RpcLineErr::Transport)?;
                }
            }
        }
    }
}

async fn before_turn(io: &mut RpcTurnIo<'_>, thread_id: &str) -> Result<CodexEvents, String> {
    let mut events = CodexEvents::default();
    for val in std::mem::take(&mut io.early) {
        if val.get("method").is_none() {
            continue;
        }
        if val.get("id").is_some() {
            handle_server_request(io, &val, false).await?;
        } else if matches_turn(&val, thread_id, None) {
            events.before_turn(io.tx, &val);
        }
    }
    Ok(events)
}

async fn read_turn_stream(
    io: &mut RpcTurnIo<'_>,
    turn_req_id: u64,
    thread_id: &str,
    steering: &mut crate::steering::Steering,
) -> crate::turn::Outcome {
    let mut events = before_turn(io, thread_id).await?;
    let started = read_rpc_reply(io, turn_req_id)
        .await
        .map_err(RpcReplyErr::into_message)?;
    let turn_id = started["turn"]["id"]
        .as_str()
        .ok_or_else(|| "turn/start did not return turn.id".to_owned())?;
    let mut early = std::collections::VecDeque::from(std::mem::take(&mut io.early));
    loop {
        let val = if let Some(val) = early.pop_front() {
            val
        } else {
            let next = next_turn_line(io, steering, thread_id, turn_id).await;
            match next {
                Ok(line) => match serde_json::from_str::<Value>(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                },
                Err(err) => return rpc_interrupted(io, events, thread_id, turn_id, err).await,
            }
        };
        let valid = matches_turn(&val, thread_id, Some(turn_id));
        if val.get("method").is_some() && val.get("id").is_some() {
            if valid
                && val["method"] == "item/tool/requestUserInput"
                && val["params"]["threadId"] == thread_id
                && val["params"]["turnId"] == turn_id
                && io.questions.request(&val, &mut events).is_some()
            {
                continue;
            }
            handle_server_request(io, &val, valid).await?;
            continue;
        }
        if !valid || steering.rpc_reply(&val, false) {
            continue;
        }
        observe_input(&mut io.questions, steering, &val, Some(turn_id), thread_id);
        if observe_notification(io, &mut events, &val) {
            return Ok(events.finish(io.tx, thread_id, &val["params"]["turn"]));
        }
    }
}

fn observe_notification(io: &mut RpcTurnIo<'_>, events: &mut CodexEvents, val: &Value) -> bool {
    let p = &val["params"];
    let done = events.observe(io.tx, val);
    match val["method"].as_str() {
        Some("serverRequest/resolved") => {
            io.decisions.cancel(&p["requestId"], false);
            io.questions.resolved(&p["requestId"]);
        }
        Some("thread/status/changed") => io.questions.thread_status(&p["status"], events),
        Some("item/completed") if p["item"]["type"] == "agentMessage" => {
            io.questions.message(&p["item"])
        }
        _ => {}
    }
    done
}

async fn rpc_interrupted(
    io: &mut RpcTurnIo<'_>,
    mut events: CodexEvents,
    thread: &str,
    turn: &str,
    error: RpcLineErr,
) -> crate::turn::Outcome {
    if let RpcLineErr::Transport(msg) = error {
        return Ok(events.finish(
            io.tx,
            thread,
            &json!({"status":"failed","error":{"message":msg}}),
        ));
    }
    let id = io.proc.next_id();
    let params = json!({"threadId":thread,"turnId":turn});
    let drain = async {
        let _ = send_rpc(&mut io.proc.stdin, id, "turn/interrupt", params).await;
        while let Ok(Some(line)) = io.proc.reader.next_line().await {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if matches_turn(&v, thread, Some(turn)) && events.observe(io.tx, &v) {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
    Ok(events.finish(io.tx, thread, &json!({"status":"interrupted"})))
}

async fn handle_server_request(
    io: &mut RpcTurnIo<'_>,
    val: &Value,
    valid: bool,
) -> Result<(), String> {
    let reply = if valid {
        let automatic = server_reply(val, io.permission_mode, io.disable_default_tools);
        let native_input = val["method"] == "item/tool/requestUserInput" && io.questions.enabled();
        if !native_input
            && crate::requests::codex(&mut io.decisions, val, &automatic, io.disable_default_tools)
        {
            return Ok(());
        }
        automatic
    } else {
        json!({"jsonrpc":"2.0","id":val["id"],"error":{"code":-32602,"message":"Unknown thread or turn"}})
    };
    send_json_line(&mut io.proc.stdin, &reply).await
}

pub(crate) fn server_reply(
    val: &Value,
    mode: PermissionMode,
    disable_default_tools: bool,
) -> Value {
    let method = val["method"].as_str().unwrap_or_default();
    let id = &val["id"];
    let auto = matches!(mode, PermissionMode::FullAccess | PermissionMode::Auto);
    let edit = matches!(
        method,
        "item/fileChange/requestApproval" | "applyPatchApproval"
    );
    let allow =
        !disable_default_tools && (auto || (edit && mode == PermissionMode::AutoAcceptEdits));
    let result = match method {
        "item/fileChange/requestApproval" | "item/commandExecution/requestApproval" => {
            json!({"decision":if allow {"accept"} else {"decline"}})
        }
        "applyPatchApproval" | "execCommandApproval" => {
            json!({"decision":if allow {"approved"} else {"abort"}})
        }
        "item/tool/requestUserInput" => json!({"answers":{}}),
        "mcpServer/elicitation/request" => {
            crate::requests::automatic_elicitation(&val["params"], auto)
        }
        "item/permissions/requestApproval" => {
            let permissions = if auto {
                crate::requests::profile(&val["params"]["permissions"])
            } else {
                json!({})
            };
            json!({"permissions":permissions,"scope":"turn"})
        }
        "item/tool/call" => {
            json!({"success":false,"contentItems":[{"type":"inputText","text":"Unknown dynamic tool"}]})
        }
        "account/chatgptAuthTokens/refresh" | "attestation/generate" => {
            return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"No external credential provider"}});
        }
        _ => {
            return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("Unsupported method: {method}")}});
        }
    };
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn format_rpc_error(err: &Value) -> String {
    err.get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("RPC error: {err}"))
}

async fn next_line_or_cancel(
    proc: &mut WarmRpcProcess,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<String, RpcLineErr> {
    tokio::select! {
        _ = cancel => Err(RpcLineErr::Cancelled),
        res = proc.reader.next_line() => match res {
            Ok(Some(line)) => Ok(line),
            Ok(None) => Err(RpcLineErr::Transport("JSON-RPC process closed stdout unexpectedly".to_owned())),
            Err(e) => Err(RpcLineErr::Transport(format!("JSON-RPC stdout read failed: {e}"))),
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

#[test]
fn turn_speed_is_independent_of_effort_and_can_reset_to_standard() -> Result<(), String> {
    use nacho_contracts::acp_remote::AcpProtocol;

    let mut req =
        crate::tests::sample_req("test", AcpProtocol::JsonRpcThreadStream, Default::default());
    req.reasoning_effort_value = Some("high".into());
    assert!(
        build_turn_params(&req, "id")?
            .0
            .get("serviceTier")
            .is_none()
    );
    for id in ["priority", "default"] {
        req.service_tier = Some(id.into());
        let (params, _) = build_turn_params(&req, "id")?;
        assert_eq!(params["serviceTier"], id);
        assert_eq!(params["effort"], "high");
    }
    Ok(())
}
