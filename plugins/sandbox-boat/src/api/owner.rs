use super::*;
use nacho_contracts::workspace::{EntryKind, WorkspaceCommitRes, WorkspaceInfo};

pub(super) async fn workspace_rpc_v2(
    host: &impl Host,
    cfg: &BoatConfig,
    vm: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let rpc = format!(
        "\"${{NACHO_WORKSPACED_BIN:-/home/user/.nacho/bin/nacho-workspaced}}\" --workspace {WORKSPACE_ROOT} --meta /home/user/.nacho rpc {method}"
    );
    let data = input.to_string();
    let command = if data.len() < 96 * 1024 {
        format!("{rpc} <<'WS_RPC'\n{data}\nWS_RPC")
    } else {
        let tmp = client::run_command(
            host,
            cfg,
            vm,
            json!({"command":"mktemp /tmp/nacho-ws.XXXXXXXXXX","timeoutSeconds":10}),
        )
        .await?;
        let tmp = hydrate::checked_output(tmp)?;
        let path = tmp.trim();
        if !path
            .strip_prefix("/tmp/nacho-ws.")
            .is_some_and(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(HostError::new("workspace_rpc", "Invalid staging path"));
        }
        client::write_file(host, cfg, vm, path, &data).await?;
        format!("trap 'rm -f {path}' EXIT; {rpc} < {path}")
    };
    let out = client::run_command(
        host,
        cfg,
        vm,
        json!({"command":command,"timeoutSeconds":120}),
    )
    .await?;
    serde_json::from_str(&hydrate::checked_output(out)?)
        .map_err(|e| HostError::new("workspace_rpc", e.to_string()))
}

async fn run_live_rpc(
    host: &impl Host,
    cfg: &mut BoatConfig,
    id: &str,
    rpc: &str,
    input: Value,
) -> Result<(BoatSessionState, Value), HostError> {
    let (session, _) = sizing::ensure_running(
        host,
        cfg,
        &EnsureRunningReq {
            session_id: id,
            compute_tier: None,
            allow_create: false,
        },
    )
    .await?;
    let res = workspace_rpc_v2(host, cfg, &session.sandbox_id, rpc, input).await?;
    Ok((session, res))
}

fn needs_owner_upgrade(s: &BoatSessionState) -> bool {
    s.workspaced_version.is_empty()
        || !s
            .workspaced_capabilities
            .iter()
            .any(|c| c == "blob_batch_v1")
}

async fn ensure_owner(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let id = input["session_id"].as_str().unwrap_or_default();
    let tier = input
        .get("compute_tier")
        .cloned()
        .filter(|v| !v.is_null())
        .map(decode)
        .transpose()?;
    let mut cfg = require_config(host).await?;
    let (mut session, _) = sizing::ensure_running(
        host,
        &mut cfg,
        &EnsureRunningReq {
            session_id: id,
            compute_tier: tier,
            allow_create: true,
        },
    )
    .await?;
    if needs_owner_upgrade(&session) {
        let bin = crate::bootstrap::owner_version(host, &cfg, &session.sandbox_id).await?;
        session = session::update(host, id, &session, |cur| {
            cur.workspaced_version.clone_from(&bin.version);
            cur.workspaced_capabilities.clone_from(&bin.capabilities);
            Ok(())
        })
        .await?;
    }
    let info_val = workspace_rpc_v2(host, &cfg, &session.sandbox_id, "info", json!({})).await?;
    let info: WorkspaceInfo = decode(info_val)?;
    Ok(json!({
        "instance_id": session.sandbox_id,
        "epoch": info.epoch,
        "boot_id": info.boot_id,
        "head_seq": info.head_seq,
        "dirty_count": info.dirty_count,
        "capabilities": session.workspaced_capabilities,
    }))
}

async fn hydrate_repo(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let id = input["session_id"].as_str().unwrap_or_default().to_owned();
    let logical = input["logical_session_id"].as_str().map(str::to_owned);
    let handle = input["git_handle"].as_str().unwrap_or_default().to_owned();
    let hydration: Option<nacho_contracts::exec::RepoHydration> = input
        .get("hydration")
        .cloned()
        .filter(|v| !v.is_null())
        .map(decode)
        .transpose()?;
    let mut cfg = require_config(host).await?;
    let (mut session, _) = sizing::ensure_running(
        host,
        &mut cfg,
        &EnsureRunningReq {
            session_id: &id,
            compute_tier: None,
            allow_create: false,
        },
    )
    .await?;
    let git = git_access::begin_handle(
        host,
        git_access::HandleBegin {
            session_id: &id,
            logical_session_id: logical,
            handle: &handle,
            sandbox_id: &session.sandbox_id,
            generation: session.generation,
        },
    )
    .await?;
    let access = git.as_ref().map(|item| &item.res);
    let inner = run_repo_hydration(host, &cfg, &mut session, hydration.as_ref(), access).await;
    if let Some(ref g) = git {
        let _ = git_access::finish(host, g).await;
    }
    let hydrated = inner?;
    let _ = session::update(host, &id, &session, |cur| {
        cur.helper_signature.clone_from(&session.helper_signature);
        cur.helper_version.clone_from(&session.helper_version);
        cur.gh_bridge_revision
            .clone_from(&session.gh_bridge_revision);
        cur.hydrated_repo.clone_from(&session.hydrated_repo);
        Ok(())
    })
    .await?;
    Ok(json!({"hydrated": hydrated}))
}

async fn run_repo_hydration(
    host: &impl Host,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    hydration: Option<&nacho_contracts::exec::RepoHydration>,
    access: Option<&nacho_contracts::workspace_git::WorkspaceGitAccessRes>,
) -> Result<bool, HostError> {
    let sandbox_id = session.sandbox_id.clone();
    let env = hydrate::merged_env(&BTreeMap::new(), access);
    let inputs = crate::bootstrap::BootstrapInputs {
        sandbox_id: &sandbox_id,
        access,
        env: &env,
    };
    crate::bootstrap::install_if_needed(host, cfg, &inputs, session).await?;
    let Some(key) = crate::repo::repo_key(hydration, access) else {
        return Ok(false);
    };
    let did = crate::repo::ensure_hydrated(host, cfg, &sandbox_id, hydration, &env).await?;
    session.hydrated_repo = key;
    Ok(did)
}

async fn owner_status(host: &impl Host, id: &str, restore: bool) -> Result<Value, HostError> {
    let mut cfg = require_config(host).await?;
    let state = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, id)
        .await?
        .filter(|s| s.workspace_v2_ready && s.generation == cfg.generation)
        .ok_or_else(|| HostError::new("workspace_unavailable", "Owner not attached"))?;
    let epoch = state.owner_epoch;
    if !restore {
        return Ok(
            json!({"available":true,"instance_id":state.sandbox_id,"epoch":epoch,
            "boot_id":state.owner_boot,"head_seq":state.owner_seq,"dirty_count":0}),
        );
    }
    let (session, recovered) =
        run_live_rpc(host, &mut cfg, id, "recover", json!({"epoch":epoch})).await?;
    let commit: WorkspaceCommitRes = decode(recovered)?;
    advance_owner(host, id, &session, commit.head_seq).await?;
    let (session, mut info) =
        run_live_rpc(host, &mut cfg, id, "info", json!({"epoch":epoch})).await?;
    info["instance_id"] = json!(session.sandbox_id);
    info["available"] = json!(true);
    Ok(info)
}

async fn retire(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let id = input["session_id"].as_str().unwrap_or_default();
    let state = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, id)
        .await?
        .ok_or_else(|| HostError::new("boat_missing", "Owner not found"))?;
    session::update(host, id, &state, |current| {
        if input["instance_id"] != current.sandbox_id
            || input["epoch"] != current.owner_epoch
            || input["head_seq"] != current.owner_seq
            || input["boot_id"] != current.owner_boot
        {
            return Err(HostError::new(
                "stale_epoch",
                "Workspace generation changed",
            ));
        }
        current.workspace_v2_ready = false;
        Ok(())
    })
    .await?;
    Ok(Value::Null)
}

async fn workspace_binding(host: &impl Host, input: &Value) -> Result<Value, HostError> {
    let cfg = require_config(host).await?;
    let tier = input
        .get("compute_tier")
        .cloned()
        .filter(|v| !v.is_null())
        .map(decode)
        .transpose()?;
    let id = input["session_id"].as_str().unwrap_or_default();
    let state = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, id).await?;
    Ok(state
        .filter(|s| s.workspace_v2_ready)
        .map_or(Value::Null, |s| {
            json!({
                "resize":tier.is_some_and(|t|sizing::needs_resize(&s,t,&cfg)),
                "instance_id": s.sandbox_id,
                "epoch": s.owner_epoch,
                "boot_id": s.owner_boot,
                "head_seq": s.owner_seq,
                "dirty_count": 0
            })
        }))
}
pub(super) async fn dispatch(
    host: &impl Host,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if matches!(method, "workspace_status" | "workspace_restore") {
        let id = input["session_id"].as_str().unwrap_or_default();
        return Ok(owner_status(host, id, method == "workspace_restore")
            .await
            .unwrap_or_else(|_| json!({"session_id":id,"available":false})));
    }
    if method == "workspace_retire" {
        return retire(host, input).await;
    }
    if method == "workspace_binding" {
        return workspace_binding(host, &input).await;
    }
    if method == "workspace_ensure" {
        return ensure_owner(host, input).await;
    }
    if method == "workspace_hydrate_repo" {
        return hydrate_repo(host, input).await;
    }
    let mut input = input;
    let internal = input
        .as_object_mut()
        .and_then(|o| o.remove("_idle_handoff"))
        == Some(Value::Bool(true));
    let rpc = rpc_method(method)?;
    if internal
        && matches!(
            rpc,
            "commit" | "changes" | "blob/get" | "blob/get_batch" | "fs/git_export"
        )
    {
        return dispatch_rpc(host, rpc, input, true).await;
    }
    dispatch_rpc(host, rpc, input, false).await
}

struct HandoffHost<'a, H>(&'a H);
impl<H: Host> Host for HandoffHost<'_, H> {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        mut input: Value,
    ) -> crate::host::HostFuture<'a, Result<Value, HostError>> {
        if service == services::HTTP
            && method == "request"
            && input["method"] == "POST"
            && input["url"]
                .as_str()
                .is_some_and(|u| u.ends_with("/commands"))
        {
            input["headers"]["x-nacho-idle-handoff"] = json!("1");
        }
        self.0.call(service, method, input)
    }
    fn emit<'a>(
        &'a self,
        topic: &'a str,
        data: Value,
    ) -> crate::host::HostFuture<'a, Result<(), HostError>> {
        self.0.emit(topic, data)
    }
}

async fn idle_rpc(
    host: &impl Host,
    cfg: &BoatConfig,
    id: &str,
    session: &BoatSessionState,
    call: (&str, Value),
) -> Result<Value, HostError> {
    let scope = nacho_boat_client::ownership::Scope::new(host, cfg, Some(id)).await?;
    let vm = &session.sandbox_id;
    if !session.workspace_v2_ready
        || !scope
            .inspect(host, cfg, vm)
            .await?
            .is_some_and(|r| client::is_active_state(&r.state))
    {
        return Err(HostError::new(
            "boat_vm_not_ready",
            "Cannot retire an inactive VM",
        ));
    }
    workspace_rpc_v2(&HandoffHost(host), cfg, vm, call.0, call.1).await
}

async fn dispatch_rpc(
    host: &impl Host,
    rpc: &str,
    input: Value,
    idle: bool,
) -> Result<Value, HostError> {
    let id = input["session_id"].as_str().unwrap_or_default().to_owned();
    let mut cfg = require_config(host).await?;
    let session = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, &id)
        .await?
        .filter(|s| {
            s.generation == cfg.generation
                && (s.workspace_v2_ready || !s.workspaced_version.is_empty())
        })
        .ok_or_else(|| HostError::new("workspace_unavailable", "Owner not attached"))?;
    let (session, mut result) = if idle {
        let result = idle_rpc(host, &cfg, &id, &session, (rpc, input)).await?;
        (session, result)
    } else {
        run_live_rpc(host, &mut cfg, &id, rpc, input).await?
    };
    if let Some(seq) = result["journal"]["head_seq"].as_u64() {
        advance_owner(host, &id, &session, seq).await?;
    }
    if rpc == "commit"
        && let Some(seq) = result["head_seq"].as_u64()
    {
        advance_owner(host, &id, &session, seq).await?;
    }
    if rpc == "info" {
        result["instance_id"] = json!(session.sandbox_id);
    }
    if rpc == "attach" {
        save(host, &id, &session, decode(result.clone())?).await?;
    }
    Ok(result)
}
fn rpc_method(method: &str) -> Result<&str, HostError> {
    Ok(match method {
        "workspace_info" => "info",
        "workspace_attach" => "attach",
        "workspace_commit" => "commit",
        "workspace_fs_git_export" => "fs/git_export",
        "workspace_changes" => "changes",
        "workspace_fs_apply_batch" => "fs/apply_batch",
        "workspace_fs_read" => "fs/read",
        "workspace_fs_write" => "fs/write",
        "workspace_fs_edit" => "fs/edit",
        "workspace_fs_delete" => "fs/delete",
        "workspace_fs_stat" => "fs/stat",
        "workspace_fs_list" => "fs/list",
        "workspace_blob_get" => "blob/get",
        "workspace_blob_put" => "blob/put",
        "workspace_blob_get_batch" => "blob/get_batch",
        "workspace_blob_put_batch" => "blob/put_batch",
        _ => return Err(unknown(SERVICE, method)),
    })
}

async fn save(
    host: &impl Host,
    id: &str,
    s: &BoatSessionState,
    info: WorkspaceInfo,
) -> Result<BoatSessionState, HostError> {
    session::update(host, id, s, |cur| {
        if cur.owner_epoch > info.epoch {
            return Err(HostError::new("stale_epoch", "Owner replaced"));
        }
        cur.workspace_v2_ready = true;
        cur.hydrated = false;
        cur.workspaced_version.clone_from(&s.workspaced_version);
        cur.workspaced_capabilities
            .clone_from(&s.workspaced_capabilities);
        cur.hydrated_repo.clone_from(&s.hydrated_repo);
        cur.owner_epoch = info.epoch;
        cur.owner_seq = info.head_seq;
        cur.owner_boot.clone_from(&info.boot_id);
        cur.helper_signature.clone_from(&s.helper_signature);
        cur.helper_version.clone_from(&s.helper_version);
        cur.gh_bridge_revision.clone_from(&s.gh_bridge_revision);
        Ok(())
    })
    .await
}
pub(super) async fn prepare(
    host: &impl Host,
    cfg: &BoatConfig,
    s: &mut BoatSessionState,
    req: &SandboxExecReq,
    inputs: &crate::bootstrap::BootstrapInputs<'_>,
) -> Result<(), HostError> {
    let id = &req.exec.session_id;
    if req.exec.workspace_head_seq.is_some()
        && (!s.workspace_v2_ready || req.exec.workspace_epoch != Some(s.owner_epoch))
    {
        return Err(HostError::new(
            "stale_epoch",
            "Owner unavailable after attach",
        ));
    }
    if needs_owner_upgrade(s) {
        let bin = crate::bootstrap::owner_version(host, cfg, &s.sandbox_id).await?;
        s.workspaced_version = bin.version;
        s.workspaced_capabilities = bin.capabilities;
    }
    crate::bootstrap::install_if_needed(host, cfg, inputs, s).await?;
    let mut repo_hydrated_now = false;
    if req.exec.workspace_epoch.is_none()
        && let Some(key) = crate::repo::repo_key(req.exec.hydration.as_ref(), inputs.access)
        && s.hydrated_repo != key
    {
        repo_hydrated_now = crate::repo::ensure_hydrated(
            host,
            cfg,
            &s.sandbox_id,
            req.exec.hydration.as_ref(),
            inputs.env,
        )
        .await?;
        s.hydrated_repo = key;
    }
    let mut info: WorkspaceInfo =
        decode(workspace_rpc_v2(host, cfg, &s.sandbox_id, "info", json!({})).await?)?;
    let epoch = req
        .exec
        .workspace_epoch
        .unwrap_or_else(|| s.owner_epoch.max(info.epoch).max(1));
    if info.epoch != epoch {
        let overlay = repo_hydrated_now
            && s.workspaced_capabilities
                .iter()
                .any(|c| c == "baseline_overlay_v1");
        info = decode(
            workspace_rpc_v2(
                host,
                cfg,
                &s.sandbox_id,
                "attach",
                json!({"epoch":epoch,"overlay":overlay}),
            )
            .await?,
        )?;
    } else if s.owner_epoch == epoch && info.head_seq < s.owner_seq {
        return Err(HostError::new("stale_epoch", "Owner journal rolled back"));
    }
    *s = save(host, id, s, info).await?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Delta {
    pub file_changes: BTreeMap<String, String>,
    pub deleted_files: Vec<String>,
}

pub(super) async fn commit(
    host: &impl Host,
    cfg: &BoatConfig,
    s: &mut BoatSessionState,
    id: &str,
) -> Result<Delta, HostError> {
    let res: WorkspaceCommitRes = decode(
        workspace_rpc_v2(
            host,
            cfg,
            &s.sandbox_id,
            "commit",
            json!({"reason":"exec","actor":"boat","epoch":s.owner_epoch}),
        )
        .await?,
    )?;
    let mut delta = Delta::default();
    if let Some(c) = res.commit {
        for change in c.changes {
            match change.entry {
                Some(e) if e.kind == EntryKind::File => {
                    if let Some(bytes) = res.inline_blobs.get(&e.hash)
                        && let Ok(text) = std::str::from_utf8(bytes)
                    {
                        delta.file_changes.insert(change.path, text.into());
                    }
                }
                Some(_) => {}
                None => delta.deleted_files.push(change.path),
            }
        }
    }
    *s = advance_owner(host, id, s, res.head_seq).await?;
    Ok(delta)
}
async fn advance_owner(
    host: &impl Host,
    id: &str,
    s: &BoatSessionState,
    seq: u64,
) -> Result<BoatSessionState, HostError> {
    session::update(host, id, s, |cur| {
        if cur.owner_epoch != s.owner_epoch {
            return Err(HostError::new("stale_epoch", "Owner replaced"));
        }
        cur.owner_seq = cur.owner_seq.max(seq);
        Ok(())
    })
    .await
}
