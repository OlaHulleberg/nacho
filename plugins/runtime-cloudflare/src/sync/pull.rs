use super::{
    CloudflareConfig, Host, HostError, LocalFsWriteReq, NAMESPACE, PullChangesRes,
    RemoteChangesPayload, active_project, call_void, fetch_remote_changes, read_local_file,
    run_git, services, store, upload,
};
use crate::workspace::{Receipt, Stamp, valid_path};
use nacho_contracts::projects::{LocalFsDeleteReq, LocalFsMutation};
use std::collections::BTreeMap;

fn conflict(path: &str) -> HostError {
    HostError::new(
        "workspace_conflict",
        format!("Unsafe workspace change: {path}"),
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
        "file" => {
            let r = read_local_file(host, root, path).await?;
            Ok(Some(Stamp::with_mode(&r.file.content, r.mode)))
        }
        "absent" => Ok(None),
        _ => Err(conflict(path)),
    }
}

fn matches_baseline(local: &Stamp, base: &Stamp) -> bool {
    local.sha256 == base.sha256
        && (local.mode.is_none() || base.mode.is_none() || local.mode == base.mode)
}

#[cfg(test)]
#[test]
fn legacy_receipts_do_not_report_spurious_permission_changes() {
    let executable = Stamp::with_mode("file", Some(0o755));
    assert!(matches_baseline(&executable, &Stamp::new("file")));
    assert!(!matches_baseline(&executable, &Stamp::new("old")));
    assert!(!matches_baseline(
        &executable,
        &Stamp::with_mode("file", Some(0o644))
    ));
}

async fn preflight<H: Host>(
    host: &H,
    root: &str,
    receipt: &Receipt,
    payload: &RemoteChangesPayload,
) -> Result<BTreeMap<String, Option<String>>, HostError> {
    let mut expected = BTreeMap::new();
    let ts = crate::release::now_ms();
    for path in payload.files.keys().chain(&payload.deleted_files) {
        if payload.files.contains_key(path) && payload.deleted_files.contains(path) {
            return Err(conflict(path));
        }
        let local = current(host, root, path).await?;
        expected.insert(path.clone(), local.as_ref().map(|s| s.sha256.clone()));
        let incoming = payload.files.get(path).map(|text| Stamp::new(text));
        let base = receipt.files.get(path);
        if local.is_some()
            && local.as_ref().map(|s| &s.sha256) != incoming.as_ref().map(|s| &s.sha256)
            && !local
                .as_ref()
                .zip(base)
                .is_some_and(|(a, b)| matches_baseline(a, b))
        {
            let backup = format!(".nacho/conflicts/local/{ts}/{path}");
            if current(host, root, &backup).await?.is_some() {
                return Err(conflict(&backup));
            }
            let req = LocalFsMutation {
                expected_absent: true,
                expected_sha256: None,
                file: LocalFsWriteReq {
                    root: root.into(),
                    path: backup,
                    content: read_local_file(host, root, path).await?.file.content,
                },
            };
            call_void(host, services::FS_LOCAL, "write", &req).await?;
        }
    }
    Ok(expected)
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
    let mut payload = fetch_remote_changes(host, config, session_id).await?;
    let mut receipt: Receipt = upload::baseline(host, config, session_id)
        .await?
        .unwrap_or_default();
    if !receipt.project.is_empty() && receipt.project != project.id {
        return Err(conflict("project changed"));
    }
    if payload.full {
        diff_manifest(&mut payload, &receipt);
    }
    payload.files.retain(|path, text| {
        receipt
            .files
            .get(path)
            .is_none_or(|s| s.sha256 != Stamp::new(text).sha256)
    });
    payload
        .deleted_files
        .retain(|path| receipt.files.contains_key(path));
    payload.deleted_files.sort();
    payload.deleted_files.dedup();
    let cursor = payload.cursor.take();
    let (applied, deleted) = apply_changes(host, &project.root_path, &mut receipt, payload).await?;
    if let Some(cursor) = cursor {
        let key = upload::key(config, session_id);
        receipt.project = project.id;
        store::put(
            host,
            NAMESPACE,
            &upload::baseline_key(config, session_id),
            &receipt,
        )
        .await?;
        store::put(host, NAMESPACE, &format!("pull:{key}"), &cursor).await?;
    }
    Ok(report(applied, deleted))
}

async fn apply_changes(
    host: &impl Host,
    root: &str,
    receipt: &mut Receipt,
    payload: RemoteChangesPayload,
) -> Result<(Vec<String>, Vec<String>), HostError> {
    let mut expected = preflight(host, root, receipt, &payload).await?;
    let mut applied = Vec::new();
    for (path, content) in payload.files {
        let expected_sha256 = expected.remove(&path).ok_or_else(|| conflict(&path))?;
        let req = LocalFsMutation {
            expected_absent: expected_sha256.is_none(),
            expected_sha256,
            file: LocalFsWriteReq {
                root: root.into(),
                path: path.clone(),
                content,
            },
        };
        call_void(host, services::FS_LOCAL, "write", &req).await?;
        let mode = read_local_file(host, root, &path).await?.mode;
        receipt
            .files
            .insert(path.clone(), Stamp::with_mode(&req.file.content, mode));
        applied.push(path);
    }
    let deleted = payload.deleted_files;
    for path in &deleted {
        receipt.files.remove(path);
        let expected_sha256 = expected.remove(path).ok_or_else(|| conflict(path))?;
        let req = LocalFsMutation {
            expected_absent: expected_sha256.is_none(),
            expected_sha256,
            file: LocalFsDeleteReq {
                root: root.into(),
                path: path.clone(),
            },
        };
        call_void(host, services::FS_LOCAL, "delete", &req).await?;
    }
    Ok((applied, deleted))
}

fn report(applied: Vec<String>, deleted: Vec<String>) -> PullChangesRes {
    let message = format!(
        "Pulled {} modified and {} deleted file(s) from cloud.",
        applied.len(),
        deleted.len()
    );
    PullChangesRes {
        applied_files: applied,
        deleted_files: deleted,
        message: Some(message),
    }
}

fn diff_manifest(payload: &mut RemoteChangesPayload, receipt: &Receipt) {
    payload.deleted_files.extend(
        receipt
            .files
            .keys()
            .filter(|p| !payload.files.contains_key(*p) && !payload.skipped.contains(*p))
            .cloned(),
    );
}
