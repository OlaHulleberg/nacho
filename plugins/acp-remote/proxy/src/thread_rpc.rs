use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use nacho_contracts::acp_remote::{AcpMcpBinding, AcpMcpDelivery, AcpProxyTurnReq};
use nacho_contracts::llm::PermissionMode;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

use crate::cli_stream::{
    StreamCollector, apply_permission_mode, apply_tool_lockdown, effort_str, write_mcp_json_file,
    write_temp_image,
};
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
}

pub(crate) async fn run_thread_rpc(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    cancel_rx: oneshot::Receiver<()>,
) -> Result<String, String> {
    let loopback = state.loopback_mcp(&req.session_id, req.mcp.as_ref()).await;
    let match_key = rpc_match_key(req, loopback.as_ref());
    let spec = build_rpc_standby_spec(state, req, &match_key).await;
    let (proc, origin) = acquire_rpc_process(state, req, &spec, &match_key).await?;
    let mut mcp_guard = bind_rpc_mcp_route(state, req, &proc);
    let mut io = RpcTurnIo {
        questions: Questions::new(req.turn_id, state.questions(req).await, tx.clone()),
        proc,
        tx,
        cancel_rx,
        permission_mode: req.permission_mode,
        disable_default_tools: req.ephemeral
            || (req.harness.disable_default_tools && req.mcp.is_some()),
    };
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
    let mut steering = crate::steering::Steering::open(state, req, tx, true).await;
    let turn_res = send_rpc_turn(req, &thread_id, &mut io, &mut steering).await;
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
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} }),
    )
    .await
}

async fn send_rpc_turn(
    req: &AcpProxyTurnReq,
    thread_id: &str,
    io: &mut RpcTurnIo<'_>,
    steering: &mut crate::steering::Steering,
) -> Result<String, String> {
    let (turn_params, turn_temp_files) = build_turn_params(req, thread_id)?;
    let _ = io.tx.send(json!({ "type": "status", "detail": "Thinking..." }));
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
    turn_res: Result<String, String>,
) -> Result<String, String> {
    if req.ephemeral {
        proc.kill_and_reap().await;
        return turn_res;
    }
    match turn_res {
        Ok(answer) => {
            if proc.is_alive() {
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
    Some(state.bind_mcp_route(route_id, mcp.clone()))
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
        reader: BufReader::new(stdout).lines(),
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
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} }),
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
    match read_rpc_reply(io, resume_id).await {
        Ok(_) => {
            io.proc.open_thread_id = Some(ext_id.to_owned());
            Ok(true)
        }
        Err(RpcReplyErr::Server(_)) => Ok(false),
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

impl RpcLineErr {
    fn into_message(self) -> String {
        match self {
            Self::Cancelled => "turn cancelled".to_owned(),
            Self::Transport(msg) => msg,
        }
    }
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
        let line = match next_line_or_cancel(io).await {
            Ok(line) => line,
            Err(RpcLineErr::Cancelled) => return Err(RpcReplyErr::Cancelled),
            Err(RpcLineErr::Transport(msg)) => return Err(RpcReplyErr::Fatal(msg)),
        };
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
    let turn = params["turnId"].as_str().or(params["turn"]["id"].as_str());
    params["threadId"].as_str().is_none_or(|id| id == thread_id)
        && turn.zip(active).is_none_or(|(left, right)| left == right)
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
    active: Option<&str>,
) -> Result<String, String> {
    loop {
        let timeout = io.questions.next_timeout();
        tokio::select! {
            line = next_line_or_cancel(io) => return line.map_err(RpcLineErr::into_message),
            Some(mut input) = steering.rx.recv(), if active.is_some() => {
                if let Some(answers) = input.answers.take() {
                    if let Some(reply) = io.questions.answer(&input.id, answers) {
                        send_json_line(&mut io.proc.stdin, &reply).await?;
                    }
                } else if let Some(turn_id) = active {
                    steer_turn(io, steering, input, thread_id, turn_id).await?;
                }
            }
            id = questions::expired(timeout) => {
                if let Some(reply) = io.questions.answer(&id, BTreeMap::new()) {
                    send_json_line(&mut io.proc.stdin, &reply).await?;
                }
            }
        }
    }
}

fn is_input_request(val: &Value, thread_id: &str, active: Option<&str>) -> bool {
    val["method"] == "item/tool/requestUserInput"
        && (val["id"].is_string() || val["id"].is_number())
        && active.is_some()
        && val["params"]["threadId"] == thread_id
        && val["params"]["turnId"].as_str() == active
}

async fn read_turn_stream(
    io: &mut RpcTurnIo<'_>,
    turn_req_id: u64,
    thread_id: &str,
    steering: &mut crate::steering::Steering,
) -> Result<String, String> {
    let mut collector = StreamCollector::default();
    let mut active = None::<String>;
    loop {
        let line = next_turn_line(io, steering, thread_id, active.as_deref()).await?;
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if is_input_request(&val, thread_id, active.as_deref())
            && io.questions.request(&val, &mut collector).is_some()
        {
            continue;
        }
        if handle_server_request(io, &val).await? {
            continue;
        }
        if val.get("id").and_then(Value::as_u64) == Some(turn_req_id) {
            if let Some(err) = val.get("error") {
                return Err(format_rpc_error(err));
            }
            active = val
                .pointer("/result/turn/id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(active);
            continue;
        }
        if steering.rpc_reply(&val, false) {
            continue;
        }
        if val["method"] == "turn/started"
            && val["params"]["threadId"] == thread_id
            && active.is_none()
        {
            active = val
                .pointer("/params/turn/id")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if !matches_turn(&val, thread_id, active.as_deref()) {
            continue;
        }
        observe_input(
            &mut io.questions,
            steering,
            &val,
            active.as_deref(),
            thread_id,
        );
        if handle_rpc_notification(&val, io.tx, &mut collector, &mut io.questions) {
            break;
        }
    }
    collector.finish(io.tx)
}

fn handle_rpc_notification(
    val: &Value,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
    questions: &mut Questions,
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
        "item/reasoning/summaryPartAdded"
        | "item/reasoning/summaryTextDelta"
        | "item/reasoning/textDelta" => {
            handle_reasoning_notification(method, params, tx);
        }
        "item/started" => handle_item_started(params.get("item"), tx, collector),
        "item/completed" => handle_item_completed(params.get("item"), tx, collector, questions),
        "serverRequest/resolved" => questions.resolved(&params["requestId"]),
        "thread/status/changed" => questions.thread_status(&params["status"], collector),
        "thread/tokenUsage/updated" => emit_rpc_token_usage(params, tx),
        "account/rateLimits/updated" => emit_rpc_rate_limits(params, tx),
        "thread/compacted" => collector.compacted(tx, crate::compaction::Signal::Status, None),
        "error" if params["willRetry"] == true => {
            let _ = tx.send(json!({"type":"status", "detail":"Retrying..."}));
        }
        "error" => {
            collector.last_error = rpc_message(params).or_else(|| Some("Agent turn failed".into()));
        }
        "turn/completed" => {
            finish_turn_status(&params["turn"], collector);
            return true;
        }
        _ => {}
    }
    false
}

fn rpc_message(params: &Value) -> Option<String> {
    params["error"]["message"]
        .as_str()
        .or_else(|| params["message"].as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn finish_turn_status(turn: &Value, collector: &mut StreamCollector) {
    let fallback = match turn["status"].as_str() {
        Some("failed") => Some("Agent turn failed"),
        Some("interrupted") => Some("Agent turn interrupted"),
        _ => None,
    };
    if let Some(message) = rpc_message(turn) {
        collector.last_error = Some(message);
    } else if turn["status"] == "completed" {
        collector.last_error = None;
    } else if let Some(message) = fallback {
        collector.last_error.get_or_insert_with(|| message.to_owned());
    }
}

fn handle_reasoning_notification(method: &str, params: &Value, tx: &mpsc::UnboundedSender<Value>) {
    if method == "item/reasoning/summaryPartAdded" {
        let _ = tx.send(json!({ "type": "thinking", "detail": "\n\n", "kind": "summary" }));
        return;
    }
    let Some(delta) = params.get("delta").and_then(Value::as_str) else {
        return;
    };
    let kind = if method == "item/reasoning/textDelta" {
        "raw"
    } else {
        "summary"
    };
    let _ = tx.send(json!({ "type": "thinking", "detail": delta, "kind": kind }));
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
    let context_window = params
        .pointer("/tokenUsage/modelContextWindow")
        .or_else(|| params.get("modelContextWindow"))
        .or_else(|| params.get("contextWindow"))
        .or_else(|| params.get("context_window"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 0);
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
        "context_used": (input > 0).then_some(input),
        "context_window": context_window,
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
        Some("contextCompaction") => collector.start_compaction(tx),
        Some("agentMessage") if is_async_message(item) => {
            collector.flush_segment(tx);
            collector.streamed_partial = false;
        }
        Some("reasoning") => {
            let _ = tx.send(json!({ "type": "status", "detail": "Thinking..." }));
        }
        Some("mcpToolCall") => {
            collector.flush_segment(tx);
            let _ = tx.send(json!({
                "type": "tool_call",
                "tool": item.get("tool").cloned().unwrap_or(Value::Null),
                "arguments": item.get("arguments").cloned().unwrap_or(Value::Null),
            }));
        }
        Some("commandExecution") => {
            collector.flush_segment(tx);
            let _ = tx.send(json!({
                "type": "tool_call",
                "tool": "run_command",
                "arguments": item.get("command").cloned().unwrap_or(Value::Null),
            }));
        }
        _ => {}
    }
}

fn is_async_message(item: &Value) -> bool {
    item["delivery"] == "async" || item["questions"].is_array()
}

fn handle_item_completed(
    item: Option<&Value>,
    tx: &mpsc::UnboundedSender<Value>,
    collector: &mut StreamCollector,
    questions: &mut Questions,
) {
    let Some(item) = item else {
        return;
    };
    match item.get("type").and_then(Value::as_str) {
        Some("contextCompaction") => {
            collector.compacted(tx, crate::compaction::Signal::Boundary, item["id"].as_str());
        }
        Some("mcpToolCall") => {
            collector.flush_segment(tx);
            let tool = item.get("tool").cloned().unwrap_or(Value::Null);
            if let Some(res) = item.get("result") {
                let _ = tx.send(json!({ "type": "tool_result", "tool": tool, "output": res }));
            }
        }
        Some("agentMessage") => {
            let had_partial = collector.streamed_partial;
            collector.streamed_partial = false;
            let text = item["text"].as_str().unwrap_or_default();
            if is_async_message(item) {
                if !had_partial {
                    collector.flush_segment(tx);
                    collector.accumulated.push_str(text);
                }
                collector.flush_segment(tx);
                questions.message(item);
            } else if !had_partial {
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
        _ => {
            return json!({
                "jsonrpc": "2.0", "id": req_id,
                "error": {"code": -32601, "message": "Unsupported server request"}
            });
        }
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

async fn next_line_or_cancel(io: &mut RpcTurnIo<'_>) -> Result<String, RpcLineErr> {
    tokio::select! {
        _ = &mut io.cancel_rx => Err(RpcLineErr::Cancelled),
        res = io.proc.reader.next_line() => match res {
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
