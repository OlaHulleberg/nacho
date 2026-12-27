use std::collections::BTreeMap;

use nacho_contracts::exec::ExecResult;
use nacho_contracts::tools::PendingToolCall;
use nacho_contracts::runtime::{ComputeState, ComputeStatus};
use nacho_contracts::sandbox::{
    RegisterSandboxReq, SandboxActionButton, SandboxBudgetPolicy, SandboxConfigField,
    SandboxExecReq, SandboxExecRes, SandboxProbeRes, SandboxProvider, SandboxRateCard,
    SandboxReadiness, SandboxSessionReq, SandboxUsageDelta,
};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

mod cloud;
mod owner;
mod post_exec;
#[cfg(test)]
mod sync_tests;

use crate::cli;
use crate::client::{self, BoatCommandRes, BoatConfig, BoatLimitsRes};
use crate::gh_bridge;
use crate::git_access;
use crate::host::{Host, HostError, call_void, decode, encode};
use crate::hydrate::{self, BoatSessionState};
use crate::lease::{self, EnsureLeaseReq, LeaseGrant, LeasePolicy, LeaseRunCtx};
use crate::manifest::{
    CONFIG_KEY, DEFAULT_MACHINE_TYPE, DEFAULT_TTL_SECONDS, ID, NAMESPACE, PROVIDER_ID, SERVICE,
    SESSIONS_NAMESPACE, WORKSPACE_ROOT,
};
use crate::sizing::{self, SessionReadyReq};
use crate::{recovery, session, store, sync};
use nacho_boat_client::lifecycle::{self, Operation, Outcome};

const INCLUDED_VM_SECONDS_20_PLAN: u64 = 2_000_000;
const INCLUDED_CREDITS_CENTS_20_PLAN: u64 = 2_000;

pub(crate) use cloud::PROBE_REFRESH_TOPIC;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    refresh_registration(host, nacho_boat_client::cloud::ProbeMode::Boot).await
}

async fn refresh_registration<H: Host>(
    host: &H,
    mode: nacho_boat_client::cloud::ProbeMode,
) -> Result<(), HostError> {
    let cfg = store::get::<BoatConfig, _>(host, NAMESPACE, CONFIG_KEY).await?;
    register_provider_with_mode(host, cfg.as_ref(), None, mode).await
}

pub(crate) async fn handle_event(
    host: &impl Host,
    topic: &str,
    data: Value,
) -> Result<(), HostError> {
    if topic == PROBE_REFRESH_TOPIC || nacho_boat_client::cloud::pool_changed(topic, &data) {
        refresh_registration(host, nacho_boat_client::cloud::ProbeMode::Fresh).await?;
    } else if nacho_boat_client::cloud::runtime_changed(topic, &data) {
        refresh_registration(host, nacho_boat_client::cloud::ProbeMode::Cached).await?;
    }
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let req = nacho_contracts::sandbox::UnregisterSandboxReq {
        id: PROVIDER_ID.to_owned(),
    };
    let _ = call_void(host, services::SANDBOXES, "unregister", &req).await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    if let Some(operation) = cloud::operation(method, &input)
        && let Some(pool) = cloud::operation_pool(host).await?
    {
        return cloud::forward(host, pool, operation, input).await;
    }
    match method {
        "exec" => exec(host, decode(input)?).await,
        "status" => status(host, decode(input)?).await,
        "sleep" => sleep(host, decode(input)?).await,
        "read_bytes" | "upload_output" | "import_file" => transfer(host, method, input).await,
        "changes" | "release_workspace" | "inspect_workspace" | "reconcile_workspace" => {
            dispatch_workspace(host, method, input).await
        }
        "inventory" | "lifecycle_gc" => inventory(host, method, input).await,
        "probe_usage" => probe_usage(host).await,
        "probe_connect" => encode(&cli::probe_connect(host).await),
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => extra_method(host, method, input).await,
    }
}

async fn dispatch_workspace<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "changes" | "release_workspace" => {
            changes(host, decode(input)?, method == "release_workspace").await
        }
        "inspect_workspace" => inspect_workspace(host, decode(input)?).await,
        "reconcile_workspace" => reconcile_workspace(host, input).await,
        _ => Err(unknown(SERVICE, method)),
    }
}

async fn inventory<H: Host>(host: &H, method: &str, input: Value) -> Result<Value, HostError> {
    let policy = if method == "inventory" {
        Value::Null
    } else {
        input
    };
    lifecycle::scan(host, &require_config(host).await?.connection, policy).await
}

async fn dispatch_config<H: Host>(
    host: &H,
    method: &str,
    payload: &Value,
) -> Result<Value, HostError> {
    let res = match method {
        "set_api_key" => action_set_api_key(host, payload).await?,
        "set_machine_type" => action_set_machine_type(host, payload).await?,
        "detect_cli_token" => action_detect_cli_token(host).await?,
        "run_cli_auth" => action_run_cli_auth(host).await?,
        "disconnect" => action_disconnect(host).await?,
        _ => return Err(unknown(SERVICE, method)),
    };
    encode(&res)
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "set_api_key" => action_set_api_key(host, &req.payload).await?,
        "set_machine_type" => action_set_machine_type(host, &req.payload).await?,
        "detect_cli_token" => action_detect_cli_token(host).await?,
        "run_cli_auth" => action_run_cli_auth(host).await?,
        "disconnect" => action_disconnect(host).await?,
        other => failed(format!("unsupported Boat action: {other}")),
    };
    encode(&res)
}

async fn action_set_api_key<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(key) = extract_field_value(payload, "api_key") else {
        return Ok(failed(
            "Enter a valid BOAT_API_KEY (starts with boat_).".to_owned(),
        ));
    };
    let mut cfg = load_or_default_config(host).await?;
    cfg.connection.api_key = key;
    match client::get_limits(host, &cfg).await {
        Ok(limits) => {
            sizing::update_available_types(&mut cfg, &limits);
            store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
            let detail = limits_status_detail(&limits, &cfg);
            register_provider(host, Some(&cfg), Some(detail.clone())).await?;
            notify_connection_changed(host).await;
            emit_updated(host).await?;
            Ok(UiActionRes {
                ok: true,
                message: Some(format!("Connected Boat.dev ({detail})")),
                data: json!({ "connected": true }),
            })
        }
        Err(err) => Ok(failed(format!(
            "Boat.dev authentication failed: {}",
            err.message
        ))),
    }
}

async fn action_set_machine_type<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let machine = payload
        .get("machine_type")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_MACHINE_TYPE);
    if !matches!(machine, "small" | "default" | "large") {
        return Ok(failed(format!("Unsupported Boat machine type: {machine}")));
    }
    let mut cfg = load_or_default_config(host).await?;
    cfg.machine_type = machine.to_owned();
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    let ready_cfg = (!cfg.api_key.trim().is_empty()).then_some(&cfg);
    register_provider(host, ready_cfg, None).await?;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some(format!("Boat.dev machine size set to {machine}")),
        data: json!({ "machine_type": machine }),
    })
}

async fn action_detect_cli_token<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    match cli::extract_cli_token(host).await {
        Ok(token) => action_set_api_key(host, &json!({ "api_key": token })).await,
        Err(msg) => Ok(failed(msg)),
    }
}

async fn action_run_cli_auth<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    if let Err(msg) = cli::run_cli_login(host).await {
        return Ok(failed(msg));
    }
    action_detect_cli_token(host).await
}

async fn action_disconnect<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    store::delete(host, NAMESPACE, CONFIG_KEY).await?;
    register_provider(host, None, None).await?;
    notify_connection_changed(host).await;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Disconnected Boat.dev sandbox provider".to_owned()),
        data: json!({ "connected": false }),
    })
}

async fn exec<H: Host>(host: &H, req: SandboxExecReq) -> Result<Value, HostError> {
    let cfg = require_config(host).await?;
    let op = Operation::start(host, &cfg, &req.exec.session_id, false).await?;
    let mut vm = String::new();
    let result = execute(host, req, cfg, &mut vm).await;
    let finish = op.finish(host, &vm, Outcome::Dirty).await;
    result.and_then(|value| finish.map(|()| value))
}

async fn execute<H: Host>(
    host: &H,
    req: SandboxExecReq,
    mut cfg: BoatConfig,
    vm: &mut String,
) -> Result<Value, HostError> {
    let policy = LeasePolicy::from_config(&cfg);
    let idle_secs = cfg.ttl_seconds.max(lease::DEFAULT_IDLE_TTL_SECS);
    let op_ttl_secs = policy.active_ttl_secs(idle_secs);
    let ready_req = SessionReadyReq {
        session_id: &req.exec.session_id,
        compute_tier: req.exec.compute_tier,
        policy: &policy,
        op_ttl_secs,
    };
    if let Some(mut hot_session) = sizing::try_hot_session(host, &cfg, &ready_req).await? {
        let hot = HotExecPlan {
            session: &mut hot_session,
            req: &req,
            policy: &policy,
            op_ttl_secs,
        };
        match execute_hot(host, &cfg, hot, vm).await {
            Ok(response) => return Ok(response),
            Err(err) if is_hot_retry_error(&err) => {
                let _ = session::invalidate(host, &req.exec.session_id, &hot_session).await;
                if req.git_handle.is_some() {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
    let ready = sizing::ensure_session_ready(host, &mut cfg, &ready_req).await?;
    let mut session = ready.state;
    let sandbox_id = session.sandbox_id.clone();
    vm.clone_from(&sandbox_id);
    let mut lease_grant = lease::ensure_active_lease(
        host,
        &cfg,
        &EnsureLeaseReq {
            sandbox_id: &sandbox_id,
            record: &ready.record,
            op_ttl_secs,
            force_extend: false,
        },
    )
    .await?;
    let mut lease_ctx = LeaseRunCtx {
        sandbox_id: &sandbox_id,
        lease: &mut lease_grant,
        policy: &policy,
        op_ttl_secs,
    };
    let (cmd_res, pending) = lease::run_with_lease_renewal(host, &cfg, &mut lease_ctx, async {
        execute_in_lease(host, &cfg, &mut session, &req, &sandbox_id).await
    })
    .await?;
    session::verify(host, &req.exec.session_id, &session, &lease_grant).await?;
    build_exec_response(&req.exec.session_id, &cfg, &session, cmd_res, pending)
}

struct HotExecPlan<'a> {
    session: &'a mut BoatSessionState,
    req: &'a SandboxExecReq,
    policy: &'a LeasePolicy,
    op_ttl_secs: u64,
}

async fn execute_hot<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    plan: HotExecPlan<'_>,
    vm: &mut String,
) -> Result<Value, HostError> {
    let sandbox_id = plan.session.sandbox_id.clone();
    vm.clone_from(&sandbox_id);
    let deadline_ms = plan.session.archive_after_ms.unwrap_or_default();
    let now_ms = lease::now_epoch_ms();
    let mut lease_grant = LeaseGrant {
        archive_after: None,
        archive_after_ms: Some(deadline_ms),
        granted_window_ms: deadline_ms.saturating_sub(now_ms),
        effective_deadline_ms: deadline_ms,
    };
    let mut lease_ctx = LeaseRunCtx {
        sandbox_id: &sandbox_id,
        lease: &mut lease_grant,
        policy: plan.policy,
        op_ttl_secs: plan.op_ttl_secs,
    };
    let (cmd_res, pending) = lease::run_with_lease_renewal(host, cfg, &mut lease_ctx, async {
        execute_in_lease(host, cfg, plan.session, plan.req, &sandbox_id).await
    })
    .await?;
    session::verify(host, &plan.req.exec.session_id, plan.session, &lease_grant).await?;
    build_exec_response(&plan.req.exec.session_id, cfg, plan.session, cmd_res, pending)
}

fn is_hot_retry_error(err: &HostError) -> bool {
    if matches!(
        err.code.as_str(),
        "boat_not_found"
            | "boat_sandbox_stopping"
            | "boat_sandbox_unresponsive"
            | "boat_vm_not_ready"
            | "boat_vm_not_found"
            | "boat_lease_denied"
            | "boat_lease_expired"
            | "boat_lease_invalid"
    ) {
        return true;
    }
    if err.code == "boat_http" {
        let lower = err.message.to_ascii_lowercase();
        return lower.contains("http 409")
            || lower.contains("http 410")
            || lower.contains("not running")
            || lower.contains("stopped")
            || lower.contains("archived");
    }
    false
}

struct CommandOutput {
    command: BoatCommandRes,
    delta: post_exec::PostExecDelta,
}

async fn execute_in_lease<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &SandboxExecReq,
    sandbox_id: &str,
) -> Result<(CommandOutput, Option<PendingToolCall>), HostError> {
    let git = git_access::begin(host, req, sandbox_id, session.generation).await?;
    let access = git.as_ref().map(|item| &item.res);
    let inner = run_workspace_command(host, cfg, session, req, access).await;
    let finish = match &git {
        Some(access) => git_access::finish(host, access).await,
        None => Ok(None),
    };
    match (inner, finish) {
        (Ok(cmd), Ok(pending)) => Ok((cmd, pending)),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

async fn run_workspace_command<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &SandboxExecReq,
    access: Option<&nacho_contracts::workspace_git::WorkspaceGitAccessRes>,
) -> Result<CommandOutput, HostError> {
    let sandbox_id = session.sandbox_id.clone();
    let env = hydrate::merged_env(&req.env_vars, access);
    let inputs = crate::bootstrap::BootstrapInputs {
        sandbox_id: &sandbox_id,
        access,
        env: &env,
    };
    owner::prepare(host, cfg, session, req, &inputs).await?;
    let cwd = resolve_cwd(&req.cwd);
    let timeout_secs = (req.exec.timeout_ms / 1000).clamp(1, 600);
    let command = helper_path_command(&req.exec.code, &env);
    let cmd_body = json!({
        "command": command,
        "cwd": cwd,
        "env": env,
        "timeoutSeconds": timeout_secs,
    });
    let command = client::run_command(host, cfg, &sandbox_id, cmd_body).await?;
    if session.workspace_v2_ready {
        let delta = owner::commit(host, cfg, session, &req.exec.session_id).await?;
        return Ok(CommandOutput { command, delta });
    }
    let delta = match post_exec::post_exec_sync(host, cfg, session, req).await {
        Ok(delta) => delta.unwrap_or_default(),
        Err(error) => {
            post_exec::warn(host, &req.exec.session_id, "post_exec_sync", &error).await;
            post_exec::PostExecDelta::default()
        }
    };
    Ok(CommandOutput { command, delta })
}

fn helper_path_command(code: &str, env: &BTreeMap<String, String>) -> String {
    let mut dirs = Vec::new();
    if let Some(helper) = env.get("NACHO_GIT_HELPER_PATH")
        && let Some(dir) = std::path::Path::new(helper).parent()
    {
        dirs.push(dir.join("bin").display().to_string());
    }
    let gh_enabled = gh_bridge::endpoint(env).is_some();
    if gh_enabled {
        dirs.push(gh_bridge::BIN_DIR.to_owned());
    }
    let mut command = String::new();
    if !dirs.is_empty() {
        command.push_str(&format!("export PATH=\"{}:$PATH\"\n", dirs.join(":")));
    }
    if gh_enabled {
        command.push_str(gh_bridge::START_COMMAND);
    }
    command.push_str(code);
    command
}

fn build_exec_response(
    session_id: &str,
    cfg: &BoatConfig,
    session: &BoatSessionState,
    output: CommandOutput,
    pending: Option<PendingToolCall>,
) -> Result<Value, HostError> {
    let machine = sizing::active_machine_type(session, cfg);
    let CommandOutput {
        command: cmd_res,
        delta,
    } = output;
    let usage = usage_delta(machine, &cmd_res);
    let result = ExecResult {
        stdout: cmd_res.stdout,
        stderr: if cmd_res.timed_out && cmd_res.stderr.is_empty() {
            "command timed out on Boat.dev VM".to_owned()
        } else {
            cmd_res.stderr
        },
        exit_code: cmd_res
            .exit_code
            .unwrap_or(if cmd_res.timed_out { 124 } else { 0 }),
        file_changes: delta.file_changes,
        deleted_files: delta.deleted_files,
        workspace_committed: delta.workspace_committed,
        workspace_epoch: session.workspace_v2_ready.then_some(session.owner_epoch),
        workspace_head_seq: session.workspace_v2_ready.then_some(session.owner_seq),
        backend_used: format!("boat-{machine}"),
        pending,
    };
    let status = Some(awake_status(session_id, cfg, &session.sandbox_id, machine));
    encode(&SandboxExecRes {
        result,
        provider_id: PROVIDER_ID.to_owned(),
        usage,
        compute_status: status,
    })
}

async fn inspect_session<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    id: &str,
    session: &BoatSessionState,
) -> Result<Option<client::BoatSandboxRecord>, HostError> {
    if session.generation != cfg.generation {
        return Err(HostError::new(
            "boat_ownership",
            "Workspace generation mismatch",
        ));
    }
    nacho_boat_client::ownership::Scope::new(host, cfg, Some(id))
        .await?
        .inspect(host, cfg, &session.sandbox_id)
        .await
}

async fn status<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    let Ok(cfg) = require_config(host).await else {
        return encode(&ComputeStatus::default());
    };
    let Some(session) =
        store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, &req.session_id).await?
    else {
        return encode(&sleeping_status(&req.session_id, &cfg.machine_type));
    };
    let Ok(Some(record)) = inspect_session(host, &cfg, &req.session_id, &session).await else {
        return encode(&sleeping_status(
            &req.session_id,
            sizing::active_machine_type(&session, &cfg),
        ));
    };
    let machine = sizing::effective_session_machine(&session, &record, &cfg);
    let expired = lease::is_record_expired(&record, lease::now_epoch_ms());
    let compute = if client::is_active_state(&record.state) && !expired {
        awake_status(&req.session_id, &cfg, &session.sandbox_id, machine)
    } else if client::is_waking_state(&record.state) {
        ComputeStatus {
            session_id: req.session_id,
            runtime_id: PROVIDER_ID.to_owned(),
            state: ComputeState::Waking,
            tier: Some(format!("boat-{machine}")),
            instance_size: Some(machine_spec(machine).0.to_owned()),
            detail: Some(format!("Boat VM {} waking", session.sandbox_id)),
            can_sleep: true,
            can_pull_changes: true,
        }
    } else {
        sleeping_status(&req.session_id, machine)
    };
    encode(&compute)
}

async fn sleep<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    let cfg = require_config(host).await?;
    let session =
        store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, &req.session_id).await?;
    if let Some(session) = &session
        && inspect_session(host, &cfg, &req.session_id, session)
            .await?
            .is_some()
    {
        let _ = client::stop_sandbox(host, &cfg, &session.sandbox_id).await?;
        let _ = session::invalidate(host, &req.session_id, session).await;
    }
    let machine = session.as_ref().map_or(cfg.machine_type.as_str(), |s| {
        sizing::active_machine_type(s, &cfg)
    });
    encode(&sleeping_status(&req.session_id, machine))
}

async fn transfer(
    host: &impl Host,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let req: nacho_contracts::workspace::ReadFileReq = decode(input.clone())?;
    if method != "read_bytes" && !cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
        return Err(unknown(SERVICE, method));
    }
    let session = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, &req.session_id)
        .await?
        .ok_or_else(|| HostError::new("boat_missing", "Workspace VM unavailable"))?;
    let cfg = require_config(host).await?;
    let record = inspect_session(host, &cfg, &req.session_id, &session).await?
        .ok_or_else(|| HostError::new("boat_missing", "Workspace VM unavailable"))?;
    if !client::is_active_state(&record.state)
        || lease::is_record_expired(&record, lease::now_epoch_ms())
    {
        return Err(HostError::new("boat_sleeping", "Resume the workspace before attaching files"));
    }
    let mut env = BTreeMap::from([("NACHO_READ_PATH".to_owned(), req.path)]);
    if method != "read_bytes" {
        env.insert("NACHO_UPLOAD".to_owned(), input.to_string());
    }
    let raw = hydrate::workspace_command(host, &cfg, &session.sandbox_id, method, &env).await?;
    serde_json::from_str(&raw)
        .map_err(|_| HostError::new("boat_workspace", "Incomplete workspace file response"))
}

enum RecoveryAction {
    Inspect(recovery::InspectWorkspaceReq),
    Reconcile {
        req: recovery::ReconcileWorkspaceReq,
        has_expected: bool,
    },
}

impl RecoveryAction {
    fn session_id(&self) -> &str {
        match self {
            Self::Inspect(req) => &req.session_id,
            Self::Reconcile { req, .. } => &req.session_id,
        }
    }

    async fn run<H: Host>(
        &self,
        host: &H,
        cfg: &BoatConfig,
        session: &mut BoatSessionState,
    ) -> Result<Value, HostError> {
        match self {
            Self::Inspect(req) => recovery::inspect(host, cfg, session, req).await,
            Self::Reconcile { req, has_expected } => {
                recovery::reconcile(host, cfg, session, req, *has_expected).await
            }
        }
    }
}

async fn inspect_workspace<H: Host>(
    host: &H,
    req: recovery::InspectWorkspaceReq,
) -> Result<Value, HostError> {
    let cfg = require_config(host).await?;
    let mut vm = String::new();
    run_recovery_with_cfg(host, RecoveryAction::Inspect(req), cfg, &mut vm).await
}

async fn reconcile_workspace<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let has_expected = input.get("expected_vm_revision").is_some();
    let req: recovery::ReconcileWorkspaceReq = decode(input)?;
    let cfg = require_config(host).await?;
    let op = Operation::start(host, &cfg, &req.session_id, false).await?;
    let mut vm = String::new();
    let action = RecoveryAction::Reconcile { req, has_expected };
    let result = run_recovery_with_cfg(host, action, cfg, &mut vm).await;
    let finish = op.finish(host, &vm, Outcome::Dirty).await;
    result.and_then(|value| finish.map(|()| value))
}

async fn run_recovery_with_cfg<H: Host>(
    host: &H,
    action: RecoveryAction,
    mut cfg: BoatConfig,
    vm: &mut String,
) -> Result<Value, HostError> {
    let session_id = action.session_id();
    let existing = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, session_id)
        .await?
        .ok_or_else(|| HostError::new("boat_missing", "Workspace session unavailable"))?;
    if existing.generation != cfg.generation {
        return Err(HostError::new(
            "boat_ownership",
            "Workspace generation mismatch",
        ));
    }
    let policy = LeasePolicy::from_config(&cfg);
    let idle_secs = cfg.ttl_seconds.max(lease::DEFAULT_IDLE_TTL_SECS);
    let op_ttl_secs = policy.active_ttl_secs(idle_secs);
    let ready_req = SessionReadyReq {
        session_id,
        compute_tier: None,
        policy: &policy,
        op_ttl_secs,
    };
    if let Some(mut hot_session) = sizing::try_hot_session(host, &cfg, &ready_req).await? {
        let mut grant = hot_lease_grant(&hot_session);
        match run_recovery_in_lease(host, &cfg, &mut hot_session, (&action, &mut grant, &policy, op_ttl_secs), vm).await {
            Ok(value) => return Ok(value),
            Err(err) if is_hot_retry_error(&err) => {
                let _ = session::invalidate(host, session_id, &hot_session).await;
            }
            Err(err) => return Err(err),
        }
    }
    let ready = sizing::ensure_existing_session_ready(host, &mut cfg, &ready_req).await?;
    let mut session = ready.state;
    let mut lease_grant = lease::ensure_active_lease(
        host,
        &cfg,
        &EnsureLeaseReq {
            sandbox_id: &session.sandbox_id,
            record: &ready.record,
            op_ttl_secs,
            force_extend: false,
        },
    )
    .await?;
    run_recovery_in_lease(host, &cfg, &mut session, (&action, &mut lease_grant, &policy, op_ttl_secs), vm).await
}

fn hot_lease_grant(session: &BoatSessionState) -> LeaseGrant {
    let deadline_ms = session.archive_after_ms.unwrap_or_default();
    let now_ms = lease::now_epoch_ms();
    LeaseGrant {
        archive_after: None,
        archive_after_ms: Some(deadline_ms),
        granted_window_ms: deadline_ms.saturating_sub(now_ms),
        effective_deadline_ms: deadline_ms,
    }
}

async fn run_recovery_in_lease<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    ctx: (&RecoveryAction, &mut LeaseGrant, &LeasePolicy, u64),
    vm: &mut String,
) -> Result<Value, HostError> {
    let (action, lease_grant, policy, op_ttl_secs) = ctx;
    let sandbox_id = session.sandbox_id.clone();
    vm.clone_from(&sandbox_id);
    let mut lease_ctx = LeaseRunCtx {
        sandbox_id: &sandbox_id,
        lease: lease_grant,
        policy,
        op_ttl_secs,
    };
    let value = lease::run_with_lease_renewal(host, cfg, &mut lease_ctx, async {
        action.run(host, cfg, session).await
    })
    .await?;
    session::verify(host, action.session_id(), session, lease_grant).await?;
    Ok(value)
}

async fn changes<H: Host>(
    host: &H,
    req: SandboxSessionReq,
    release: bool,
) -> Result<Value, HostError> {
    let Some(session) =
        store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, &req.session_id).await?
    else {
        return Ok(Value::Null);
    };
    let cfg = require_config(host).await?;
    let Some(record) = inspect_session(host, &cfg, &req.session_id, &session).await? else {
        return Err(HostError::new("boat_missing", "Workspace VM unavailable"));
    };
    if !client::is_active_state(&record.state)
        || lease::is_record_expired(&record, lease::now_epoch_ms())
    {
        return Err(HostError::new(
            "boat_sleeping",
            "Resume the workspace before collecting changes",
        ));
    }
    let op = Operation::start(host, &cfg, &req.session_id, release).await?;
    let vm = &session.sandbox_id;
    let result = collect(host, &cfg, &req.session_id, &session, release).await;
    let (response, outcome) = match result {
        Ok((changes, state)) => (Ok(changes), state),
        Err(err) => (Err(err), Outcome::Dirty),
    };
    op.finish(host, vm, outcome).await?;
    response
}

async fn collect<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &str,
    state: &BoatSessionState,
    release: bool,
) -> Result<(Value, Outcome), HostError> {
    let vm = &state.sandbox_id;
    let value = hydrate::collect_changes(host, cfg, vm).await?;
    if !lifecycle::clean(&value) {
        if release {
            return Err(HostError::new(
                "boat_dirty",
                "Workspace contains uncollected changes",
            ));
        }
        return Ok((value, Outcome::Dirty));
    }
    if !release {
        return Ok((value, Outcome::Clean));
    }
    let _ = client::stop_sandbox(host, cfg, vm).await?;
    let _ = session::invalidate(host, session, state).await;
    let version = lifecycle::stopped_version(host, cfg, session, vm).await?;
    Ok((json!({"released":vm}), Outcome::Released(version)))
}

async fn probe_usage<H: Host>(host: &H) -> Result<Value, HostError> {
    let mut cfg = require_config(host).await?;
    let limits = client::get_limits(host, &cfg).await?;
    if sizing::update_available_types(&mut cfg, &limits) {
        let _ = store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await;
    }
    let included_secs = limits
        .plan_included
        .as_ref()
        .map(|p| (p.vm_hours.max(0.0) * 3600.0).round() as u64);
    let remaining_secs = limits
        .plan_included
        .as_ref()
        .map(|p| (p.vm_hours_remaining.max(0.0) * 3600.0).round() as u64);
    let billed_secs = match (included_secs, remaining_secs) {
        (Some(inc), Some(rem)) => Some(inc.saturating_sub(rem)),
        _ => None,
    };
    let note = limits_status_detail(&limits, &cfg);
    let _ = register_provider(host, Some(&cfg), Some(note.clone())).await;
    encode(&SandboxProbeRes {
        active_instances: limits.active_sandboxes,
        billed_vm_seconds: billed_secs,
        included_vm_seconds: included_secs,
        remaining_vm_seconds: remaining_secs,
        period_end: limits.plan_included.and_then(|p| p.period_end),
        note: Some(note),
        can_start: Some(limits.can_start),
        ..SandboxProbeRes::default()
    })
}

pub(crate) fn limits_status_detail(limits: &BoatLimitsRes, cfg: &BoatConfig) -> String {
    let (_, rate) = machine_spec(&cfg.machine_type);
    let mut parts = Vec::new();
    if let Some(dollars) = limits.effective_plan_dollars() {
        parts.push(format!("${dollars:.0}/mo plan"));
    } else if let Some(name) = limits.effective_plan_name() {
        parts.push(name.to_owned());
    }
    if let Some(inc) = &limits.plan_included {
        let effective_rem = if rate.vm_rate_multiplier > 0.0 {
            inc.vm_hours_remaining / rate.vm_rate_multiplier
        } else {
            inc.vm_hours_remaining
        };
        parts.push(format!(
            "{:.1}h left ({} rate)",
            effective_rem, cfg.machine_type
        ));
    }
    if let Some(day) = limits.starts.as_ref().and_then(|s| s.day.as_ref()) {
        parts.push(format!("{}/{} starts today", day.remaining, day.limit));
    }
    if parts.is_empty() {
        format!(
            "{}/{} active VMs",
            limits.active_sandboxes, limits.max_active_sandboxes
        )
    } else {
        parts.join(" · ")
    }
}

fn usage_delta(machine_type: &str, cmd: &BoatCommandRes) -> SandboxUsageDelta {
    let secs = command_duration_secs(cmd);
    let (_, rate) = machine_spec(machine_type);
    let billed_vm_seconds = ((secs as f64) * rate.vm_rate_multiplier).round().max(1.0) as u64;
    let spend_cents = ((secs as f64 / 3600.0) * rate.hourly_cost_cents).round() as u64;
    SandboxUsageDelta {
        active_seconds: secs,
        billed_vm_seconds,
        vcpu_seconds: ((secs as f64) * rate.vcpu).round() as u64,
        gib_seconds: ((secs as f64) * rate.memory_gib).round() as u64,
        disk_gb_seconds: ((secs as f64) * rate.disk_gb).round() as u64,
        estimated_spend_cents: spend_cents,
    }
}

fn command_duration_secs(cmd: &BoatCommandRes) -> u64 {
    let Some(start) = cmd.started_at.as_deref().and_then(lease::parse_iso_epoch_ms) else {
        return 1;
    };
    let Some(end) = cmd.finished_at.as_deref().and_then(lease::parse_iso_epoch_ms) else {
        return 1;
    };
    (end.saturating_sub(start) / 1_000).max(1)
}

fn resolve_cwd(cwd: &str) -> String {
    let trimmed = cwd.trim();
    if trimmed.is_empty() || trimmed == "." {
        WORKSPACE_ROOT.to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("{WORKSPACE_ROOT}/{trimmed}")
    }
}

fn awake_status(
    session_id: &str,
    cfg: &BoatConfig,
    sandbox_id: &str,
    machine_type: &str,
) -> ComputeStatus {
    ComputeStatus {
        session_id: session_id.to_owned(),
        runtime_id: PROVIDER_ID.to_owned(),
        state: ComputeState::Awake,
        tier: Some(format!("boat-{machine_type}")),
        instance_size: Some(machine_spec(machine_type).0.to_owned()),
        detail: Some(format!(
            "Boat VM {sandbox_id} (auto-stops after {}m idle)",
            cfg.ttl_seconds / 60
        )),
        can_sleep: true,
        can_pull_changes: true,
    }
}

fn sleeping_status(session_id: &str, machine_type: &str) -> ComputeStatus {
    ComputeStatus {
        session_id: session_id.to_owned(),
        runtime_id: PROVIDER_ID.to_owned(),
        state: ComputeState::Sleeping,
        tier: Some(format!("boat-{machine_type}")),
        instance_size: Some(machine_spec(machine_type).0.to_owned()),
        detail: Some("Boat VM stopped ($0 compute while stopped)".to_owned()),
        can_sleep: false,
        can_pull_changes: true,
    }
}

async fn register_provider<H: Host>(
    host: &H,
    cfg: Option<&BoatConfig>,
    detail_override: Option<String>,
) -> Result<(), HostError> {
    register_provider_with_mode(
        host,
        cfg,
        detail_override,
        nacho_boat_client::cloud::ProbeMode::Cached,
    )
    .await
}

async fn register_provider_with_mode<H: Host>(
    host: &H,
    cfg: Option<&BoatConfig>,
    detail_override: Option<String>,
    mode: nacho_boat_client::cloud::ProbeMode,
) -> Result<(), HostError> {
    let machine = cfg.map_or(DEFAULT_MACHINE_TYPE, |c| c.machine_type.as_str());
    let (spec, rate_card) = machine_spec(machine);
    let connected = cfg.is_some_and(|c| !c.api_key.trim().is_empty());
    let readiness = if connected {
        SandboxReadiness::Ready
    } else {
        SandboxReadiness::NeedsAuth
    };
    let status_detail = detail_override.or_else(|| {
        Some(if connected {
            format!("Connected · {spec}")
        } else {
            "Add BOAT_API_KEY or click Detect CLI key".to_owned()
        })
    });
    let mut provider = SandboxProvider {
        id: PROVIDER_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Boat.dev".to_owned(),
        icon: nacho_boat_client::ICON_SVG.to_owned(),
        description: "Persistent VMs · runs agents".to_owned(),
        connection_id: Some("boat".to_owned()),
        priority: 100,
        readiness,
        status_detail,
        instance_spec: Some(spec.to_owned()),
        supports_usage_probe: true,
        default_budget: default_boat_budget(),
        rate_card,
        config_fields: vec![api_key_field(connected)],
        actions: provider_actions(connected, machine),
    };
    if !connected {
        cloud::apply_readiness(host, &mut provider, mode).await;
    }
    let req = RegisterSandboxReq { provider };
    let _ = call_void(host, services::SANDBOXES, "register", &req).await;
    Ok(())
}

fn default_boat_budget() -> SandboxBudgetPolicy {
    SandboxBudgetPolicy {
        enabled: true,
        allow_overage: false,
        weight: 100,
        safety_margin_pct: 90,
        max_overage_cents: None,
        max_concurrent: Some(10),
        included_vm_seconds: Some(INCLUDED_VM_SECONDS_20_PLAN),
        included_credits_cents: Some(INCLUDED_CREDITS_CENTS_20_PLAN),
        included_vcpu_seconds: None,
        included_gib_seconds: None,
        included_disk_gb_seconds: None,
        plan_label: Some("$20/mo Boat Plan".to_owned()),
    }
}

fn api_key_field(connected: bool) -> SandboxConfigField {
    SandboxConfigField {
        key: "api_key".to_owned(),
        label: "API Key".to_owned(),
        placeholder: if connected {
            "boat_•••••••• (configured)".to_owned()
        } else {
            "boat_... (from `boat api-key create`)".to_owned()
        },
        action: "set_api_key".to_owned(),
        secret: true,
        current_value: None,
    }
}

fn provider_actions(connected: bool, active_machine: &str) -> Vec<SandboxActionButton> {
    let mut actions = Vec::new();
    if !connected {
        actions.push(SandboxActionButton {
            id: "detect-cli".to_owned(),
            label: "Use Boat CLI".to_owned(),
            action: "detect_cli_token".to_owned(),
            icon: Some("terminal".to_owned()),
            payload: None,
            group: None,
            selected: false,
        });
    }
    actions.extend([
        SandboxActionButton {
            id: "size-small".to_owned(),
            label: "Small (0.5x)".to_owned(),
            action: "set_machine_type".to_owned(),
            icon: Some("cpu".to_owned()),
            payload: Some(json!({ "machine_type": "small" })),
            group: Some("size".to_owned()),
            selected: active_machine == "small",
        },
        SandboxActionButton {
            id: "size-default".to_owned(),
            label: "Default (1x)".to_owned(),
            action: "set_machine_type".to_owned(),
            icon: Some("cpu".to_owned()),
            payload: Some(json!({ "machine_type": "default" })),
            group: Some("size".to_owned()),
            selected: active_machine == "default",
        },
        SandboxActionButton {
            id: "size-large".to_owned(),
            label: "Large (2x)".to_owned(),
            action: "set_machine_type".to_owned(),
            icon: Some("cpu".to_owned()),
            payload: Some(json!({ "machine_type": "large" })),
            group: Some("size".to_owned()),
            selected: active_machine == "large",
        },
    ]);
    if connected {
        actions.push(SandboxActionButton {
            id: "disconnect".to_owned(),
            label: "Disconnect".to_owned(),
            action: "disconnect".to_owned(),
            icon: Some("log-out".to_owned()),
            payload: None,
            group: None,
            selected: false,
        });
    }
    actions
}

async fn notify_connection_changed<H: Host>(host: &H) {
    let _ = host
        .emit(nacho_boat_client::CONNECTION_CHANGED, Value::Null)
        .await;
}

pub(crate) fn machine_spec(machine_type: &str) -> (&'static str, SandboxRateCard) {
    match machine_type {
        "default" => (
            "4 vCPU / 8 GiB / 51 GB (default · 1x)",
            SandboxRateCard {
                vcpu: 4.0,
                memory_gib: 8.0,
                disk_gb: 51.0,
                hourly_cost_cents: 3.6,
                vm_rate_multiplier: 1.0,
                ..SandboxRateCard::default()
            },
        ),
        "large" => (
            "8 vCPU / 16 GiB / 51 GB (large · 2x)",
            SandboxRateCard {
                vcpu: 8.0,
                memory_gib: 16.0,
                disk_gb: 51.0,
                hourly_cost_cents: 7.2,
                vm_rate_multiplier: 2.0,
                ..SandboxRateCard::default()
            },
        ),
        _ => (
            "2 vCPU / 4 GiB / 51 GB (small · 0.5x)",
            SandboxRateCard {
                vcpu: 2.0,
                memory_gib: 4.0,
                disk_gb: 51.0,
                hourly_cost_cents: 1.8,
                vm_rate_multiplier: 0.5,
                ..SandboxRateCard::default()
            },
        ),
    }
}

async fn load_or_default_config<H: Host>(host: &H) -> Result<BoatConfig, HostError> {
    Ok(store::get::<BoatConfig, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_else(|| BoatConfig {
            connection: Default::default(),
            machine_type: DEFAULT_MACHINE_TYPE.to_owned(),
            ttl_seconds: DEFAULT_TTL_SECONDS,
            available_machine_types: Vec::new(),
        }))
}

async fn require_config<H: Host>(host: &H) -> Result<BoatConfig, HostError> {
    let cfg = store::get::<BoatConfig, _>(host, NAMESPACE, CONFIG_KEY).await?;
    match cfg {
        Some(c) if !c.api_key.trim().is_empty() => Ok(c),
        _ => Err(HostError::new(
            "sandbox_unconfigured",
            "Boat.dev sandbox provider is not configured (missing BOAT_API_KEY).",
        )),
    }
}

fn extract_field_value(payload: &Value, key: &str) -> Option<String> {
    if let Some(val) = payload.get(key).and_then(Value::as_str) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if let Some(val) = payload.get("value").and_then(Value::as_str) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let field_key = format!("sandbox-field-{PROVIDER_ID}-{key}");
    payload
        .get("fields")
        .and_then(|f| {
            f.get(&field_key)
                .or_else(|| f.get(key))
                .or_else(|| f.as_object().and_then(|obj| obj.values().next()))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "sandboxes", "provider_id": PROVIDER_ID }),
    )
    .await
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

async fn extra_method(host: &impl Host, method: &str, input: Value) -> Result<Value, HostError> {
    if method.starts_with("workspace_") {
        owner::dispatch(host, method, input).await
    } else {
        dispatch_config(host, method, &input).await
    }
}
