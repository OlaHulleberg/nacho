use super::{
    CloudflareConfig, Host, HostError, LocalFsWriteReq, NAMESPACE, PullChangesRes,
    RemoteChangesPayload, active_project, call_void, fetch_remote_changes, read_local_file,
    run_git, services, store, upload,
};
use crate::workspace::{Receipt, Stamp, valid_path};

fn conflict(path: &str) -> HostError {
    HostError::new(
        "workspace_conflict",
        format!("Workspace conflict: {path}. Both versions were preserved."),
    )
}

fn quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

pub(super) async fn current<H: Host>(
    host: &H,
    root: &str,
    path: &str,
) -> Result<Option<Stamp>, HostError> {
    if !valid_path(path) {
        return Err(conflict(path));
    }
    let command = format!(
        r#"p={}; while [ "$p" != "." ]; do
[ ! -L "$p" ] || exit 1
p=$(dirname -- "$p") || exit 1
done
if [ -f {} ]; then printf file; elif [ ! -e {} ]; then printf absent; else exit 1; fi"#,
        quote(path),
        quote(path),
        quote(path)
    );
    match run_git(host, root, &command).await?.as_str() {
        "file" => Ok(Some(Stamp::new(&read_local_file(host, root, path).await?))),
        "absent" => Ok(None),
        _ => Err(conflict(path)),
    }
}

async fn preflight<H: Host>(
    host: &H,
    root: &str,
    receipt: &Receipt,
    payload: &RemoteChangesPayload,
) -> Result<(), HostError> {
    if !payload.conflicts.is_empty() {
        return Err(conflict(&payload.conflicts.join(", ")));
    }
    if payload
        .revision
        .as_ref()
        .is_some_and(|r| r != &receipt.revision)
    {
        return Err(conflict("stale workspace revision"));
    }
    for path in payload.files.keys().chain(&payload.deleted_files) {
        if payload.files.contains_key(path) && payload.deleted_files.contains(path) {
            return Err(conflict(path));
        }
        let local = current(host, root, path).await?;
        let incoming = payload.files.get(path).map(|text| Stamp::new(text));
        let base = receipt.files.get(path);
        if local != incoming
            && (local.as_ref() != base
                || payload
                    .bases
                    .get(path)
                    .is_some_and(|stamp| stamp.as_ref() != base))
        {
            return Err(conflict(path));
        }
    }
    Ok(())
}

pub(crate) async fn pull_changes<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<PullChangesRes, HostError> {
    let project = active_project(host, session_id).await.ok_or_else(|| {
        HostError::new(
            "no_project",
            "No active local project to pull cloud changes into",
        )
    })?;
    let payload = fetch_remote_changes(host, config, session_id).await?;
    let receipt: Receipt = store::get(host, NAMESPACE, &upload::key(config, session_id))
        .await?
        .unwrap_or_default();
    if !receipt.project.is_empty() && receipt.project != project.id {
        return Err(conflict("project changed"));
    }
    preflight(host, &project.root_path, &receipt, &payload).await?;
    let mut applied = Vec::new();
    for (path, content) in payload.files {
        let req = LocalFsWriteReq {
            root: project.root_path.clone(),
            path: path.clone(),
            content,
        };
        call_void(host, services::FS_LOCAL, "write", &req).await?;
        applied.push(path);
    }
    let deleted = payload.deleted_files;
    for path in &deleted {
        run_git(
            host,
            &project.root_path,
            &format!("rm -f -- {}", quote(path)),
        )
        .await?;
    }
    let message = format!(
        "Pulled {} modified and {} deleted file(s) from cloud.",
        applied.len(),
        deleted.len()
    );
    Ok(PullChangesRes {
        applied_files: applied,
        deleted_files: deleted,
        message: Some(message),
    })
}
