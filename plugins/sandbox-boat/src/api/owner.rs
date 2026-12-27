use super::*;
use nacho_contracts::workspace::{EntryKind, WorkspaceCommitRes, WorkspaceInfo};

async fn workspace_rpc_v2(
    host: &impl Host,
    cfg: &BoatConfig,
    vm: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let command = format!(
        "\"${{NACHO_WORKSPACED_BIN:-/home/user/.nacho/bin/nacho-workspaced}}\" --workspace {WORKSPACE_ROOT} --meta /home/user/.nacho rpc {method} <<'WS_RPC'\n{input}\nWS_RPC"
    );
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

pub(super) async fn dispatch(
    host: &impl Host,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if method == "workspace_binding" {
        let id = input["session_id"].as_str().unwrap_or_default();
        let state = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, id).await?;
        return Ok(state.filter(|s|s.workspace_v2_ready).map_or(Value::Null,|s|json!({
            "instance_id":s.sandbox_id,"epoch":s.owner_epoch,"boot_id":s.owner_boot,"head_seq":s.owner_seq,"dirty_count":0
        })));
    }
    let rpc = match method {
        "workspace_info" => "info",
        "workspace_attach" => "attach",
        "workspace_changes" => "changes",
        "workspace_fs_read" => "fs/read",
        "workspace_fs_write" => "fs/write",
        "workspace_fs_edit" => "fs/edit",
        "workspace_fs_delete" => "fs/delete",
        "workspace_fs_stat" => "fs/stat",
        "workspace_fs_list" => "fs/list",
        "workspace_blob_get" => "blob/get",
        "workspace_blob_put" => "blob/put",
        _ => return Err(unknown(SERVICE, method)),
    };
    let id = input["session_id"].as_str().unwrap_or_default();
    let cfg = require_config(host).await?;
    let state = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, id)
        .await?
        .filter(|s| s.generation == cfg.generation && s.workspace_v2_ready)
        .ok_or_else(|| HostError::new("workspace_unavailable", "Owner not attached"))?;
    inspect_session(host, &cfg, id, &state)
        .await?
        .ok_or_else(|| HostError::new("workspace_unavailable", "VM missing"))?;
    let mut result = workspace_rpc_v2(host, &cfg, &state.sandbox_id, rpc, input.clone()).await?;
    if rpc == "info" {
        result["instance_id"] = json!(state.sandbox_id);
    }
    if rpc == "attach" {
        save(host, id, &state, decode(result.clone())?).await?;
    }
    Ok(result)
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
        cur.workspaced_version.clone_from(&s.workspaced_version);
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
    if !s.workspace_v2_ready {
        let Some(version) = crate::bootstrap::owner_version(host, cfg, &s.sandbox_id).await else {
            return sync::prepare(host, cfg, s, req, inputs).await;
        };
        if !s.hydrated {
            sync::prepare(host, cfg, s, req, inputs).await?;
        }
        s.workspaced_version = version;
    }
    crate::bootstrap::install_if_needed(host, cfg, inputs, s).await?;
    let mut info: WorkspaceInfo =
        decode(workspace_rpc_v2(host, cfg, &s.sandbox_id, "info", json!({})).await?)?;
    let epoch = req
        .exec
        .workspace_epoch
        .unwrap_or_else(|| s.owner_epoch.max(info.epoch).max(1));
    if info.epoch != epoch {
        info = decode(
            workspace_rpc_v2(host, cfg, &s.sandbox_id, "attach", json!({"epoch":epoch})).await?,
        )?;
    } else if s.owner_epoch == epoch && info.head_seq < s.owner_seq {
        return Err(HostError::new("stale_epoch", "Owner journal rolled back"));
    }
    *s = save(host, id, s, info).await?;
    Ok(())
}
pub(super) async fn commit(
    host: &impl Host,
    cfg: &BoatConfig,
    s: &mut BoatSessionState,
    id: &str,
) -> Result<post_exec::PostExecDelta, HostError> {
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
    let mut delta = post_exec::PostExecDelta::default();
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
                _ => delta.deleted_files.push(change.path),
            }
        }
    }
    *s = session::update(host, id, s, |cur| {
        if cur.owner_epoch != s.owner_epoch {
            return Err(HostError::new("stale_epoch", "Owner replaced"));
        }
        cur.owner_seq = cur.owner_seq.max(res.head_seq);
        Ok(())
    })
    .await?;
    Ok(delta)
}
