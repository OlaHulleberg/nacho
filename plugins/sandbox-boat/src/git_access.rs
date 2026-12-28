use nacho_contracts::services;
use nacho_contracts::sandbox::SandboxExecReq;
use nacho_contracts::workspace_git::{
    SandboxTarget, WorkspaceGitAccessReq, WorkspaceGitAccessRes,
};
use nacho_contracts::tools::PendingToolCall;

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::{PROVIDER_ID, SERVICE};

pub(crate) struct GitAccess {
    pub handle: String,
    pub res: WorkspaceGitAccessRes,
}

fn service_absent(error: &HostError) -> bool {
    matches!(
        error.code.as_str(),
        "service_not_found" | "unknown_service" | "unknown_method"
    )
}

pub(crate) struct HandleBegin<'a> {
    pub session_id: &'a str,
    pub logical_session_id: Option<String>,
    pub handle: &'a str,
    pub sandbox_id: &'a str,
    pub generation: u64,
}

pub(crate) async fn begin_handle<H: Host>(
    host: &H,
    req: HandleBegin<'_>,
) -> Result<Option<GitAccess>, HostError> {
    let trimmed = req.handle.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let request = WorkspaceGitAccessReq {
        session_id: req.session_id.to_owned(),
        root_session_id: String::new(),
        handle: trimmed.to_owned(),
        logical_session_id: req.logical_session_id,
        invocation: None,
        target: SandboxTarget {
            provider_id: PROVIDER_ID.to_owned(),
            provider_service: SERVICE.to_owned(),
            instance_id: req.sandbox_id.to_owned(),
            instance_generation: req.generation,
            boot_id: None,
        },
    };
    let input = encode(&request)?;
    let value = match host.call(services::WORKSPACE_GIT, "begin_git", input).await {
        Ok(value) => value,
        Err(error) if service_absent(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let res: WorkspaceGitAccessRes = decode(value)?;
    Ok(Some(GitAccess {
        handle: trimmed.to_owned(),
        res,
    }))
}

pub(crate) async fn begin<H: Host>(
    host: &H,
    req: &SandboxExecReq,
    sandbox_id: &str,
    generation: u64,
) -> Result<Option<GitAccess>, HostError> {
    let Some(handle) = req
        .git_handle
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    let request = WorkspaceGitAccessReq {
        session_id: req.exec.session_id.clone(),
        root_session_id: String::new(),
        handle: handle.clone(),
        logical_session_id: req.exec.logical_session_id.clone(),
        invocation: req.exec.invocation.clone(),
        target: SandboxTarget {
            provider_id: PROVIDER_ID.to_owned(),
            provider_service: SERVICE.to_owned(),
            instance_id: sandbox_id.to_owned(),
            instance_generation: generation,
            boot_id: None,
        },
    };
    let input = encode(&request)?;
    let value = match host.call(services::WORKSPACE_GIT, "begin_git", input).await {
        Ok(value) => value,
        Err(error) if service_absent(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let res: WorkspaceGitAccessRes = decode(value)?;
    Ok(Some(GitAccess { handle, res }))
}

pub(crate) async fn finish<H: Host>(
    host: &H,
    access: &GitAccess,
) -> Result<Option<PendingToolCall>, HostError> {
    let request = WorkspaceGitAccessReq {
        handle: access.handle.clone(),
        ..WorkspaceGitAccessReq::default()
    };
    let input = encode(&request)?;
    let value = match host.call(services::WORKSPACE_GIT, "finish_git", input).await {
        Ok(value) => value,
        Err(error) if service_absent(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let res: WorkspaceGitAccessRes = decode(value)?;
    Ok(res.pending)
}
