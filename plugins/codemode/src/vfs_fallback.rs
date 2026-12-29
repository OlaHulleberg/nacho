use nacho_contracts::exec::{ExecWorkspaceReq, ExecWorkspaceRes};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvGetReq, KvGetRes, KvListHashesReq, KvListHashesRes, KvListKeysReq,
    KvListKeysRes, KvListSizesReq, KvListSizesRes, KvPutReq,
};
use nacho_contracts::workspace::{FileFingerprint, normalize_workspace_path};
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void};

const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;

fn clean_path(raw: &str) -> Result<String, HostError> {
    normalize_workspace_path(raw)
        .map(str::to_owned)
        .ok_or_else(|| HostError::new("invalid_path", raw))
}

async fn read_entry<H: Host>(host: &H, ns: &str, key: &str) -> Result<Option<String>, HostError> {
    let req = KvGetReq {
        namespace: ns.to_owned(),
        key: key.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value.and_then(|v| v.as_str().map(str::to_owned)))
}

async fn list_sizes<H: Host>(
    host: &H,
    ns: &str,
    prefix: &str,
    out: &mut ExecWorkspaceRes,
) -> Result<(), HostError> {
    let mut after = None;
    loop {
        let req = KvListSizesReq {
            namespace: ns.to_owned(),
            prefix: prefix.to_owned(),
            after,
            limit: Some(512),
        };
        let page: KvListSizesRes = call_json(host, services::STORAGE, "kv_list_sizes", &req).await?;
        for entry in page.entries {
            out.file_sizes.insert(entry.key, entry.size_bytes);
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    Ok(())
}

async fn list_hashes<H: Host>(
    host: &H,
    ns: &str,
    prefix: &str,
    out: &mut ExecWorkspaceRes,
) -> Result<(), HostError> {
    let mut after = None;
    loop {
        let req = KvListHashesReq {
            namespace: ns.to_owned(),
            prefix: prefix.to_owned(),
            after,
            limit: Some(256),
        };
        let page: KvListHashesRes =
            call_json(host, services::STORAGE, "kv_list_hashes", &req).await?;
        for entry in page.entries {
            out.fingerprints.insert(
                entry.key,
                FileFingerprint {
                    sha256: entry.sha256,
                    size: entry.size_bytes,
                },
            );
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    Ok(())
}

async fn scan_keys<H: Host>(
    host: &H,
    ns: &str,
    q: &ExecWorkspaceReq,
    out: &mut ExecWorkspaceRes,
) -> Result<(), HostError> {
    let mut after = None;
    let mut bytes = 0usize;
    loop {
        let req = KvListKeysReq {
            namespace: ns.to_owned(),
            prefix: q.prefix.clone(),
            after,
            limit: Some(512),
        };
        let page: KvListKeysRes = call_json(host, services::STORAGE, "kv_list_keys", &req).await?;
        for key in page.keys {
            if q.op == "list_files" {
                out.listed.push(key);
                continue;
            }
            let Some(value) = read_entry(host, ns, &key).await? else {
                continue;
            };
            if q.op == "snapshot" {
                bytes += key.len() + value.len();
                if bytes > MAX_SNAPSHOT_BYTES {
                    return Err(HostError::new("workspace_limit", "Snapshot exceeds 2 MiB"));
                }
                out.files.insert(key, value);
            } else {
                out.file_sizes.insert(key, value.len());
            }
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    Ok(())
}

async fn apply_commit<H: Host>(
    host: &H,
    ns: &str,
    q: &ExecWorkspaceReq,
    out: &mut ExecWorkspaceRes,
) -> Result<(), HostError> {
    for raw in q.files.keys().chain(&q.deleted_files) {
        clean_path(raw)?;
    }
    for (raw, content) in &q.files {
        let key = clean_path(raw)?;
        let req = KvPutReq {
            namespace: ns.to_owned(),
            key: key.clone(),
            value: Value::String(content.clone()),
        };
        call_void(host, services::STORAGE, "kv_put", &req).await?;
        out.modified.push(key);
    }
    for raw in &q.deleted_files {
        let key = clean_path(raw)?;
        let req = KvDeleteReq {
            namespace: ns.to_owned(),
            key: key.clone(),
        };
        call_void(host, services::STORAGE, "kv_delete", &req).await?;
        out.deleted.push(key);
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, HostError> {
    let ns = format!("vfs:{}", request.session_id);
    let mut out = ExecWorkspaceRes::default();
    match request.op.as_str() {
        "file_sizes" | "file_sizes_uncached" => {
            if let Err(err) = list_sizes(host, &ns, &request.prefix, &mut out).await {
                if err.code == "unknown_method" {
                    scan_keys(host, &ns, request, &mut out).await?;
                } else {
                    return Err(err);
                }
            }
        }
        "fingerprints" => list_hashes(host, &ns, &request.prefix, &mut out).await?,
        "list_files" | "snapshot" => scan_keys(host, &ns, request, &mut out).await?,
        "read_file" => {
            let key = clean_path(request.path.as_deref().unwrap_or_default())?;
            out.content = read_entry(host, &ns, &key).await?;
        }
        "read_files" => {
            for raw in &request.paths {
                let key = clean_path(raw)?;
                if let Some(value) = read_entry(host, &ns, &key).await? {
                    out.files.insert(raw.clone(), value);
                }
            }
        }
        "write_file" => {
            let mut commit_req = ExecWorkspaceReq::default();
            let key = clean_path(request.path.as_deref().unwrap_or_default())?;
            commit_req
                .files
                .insert(key, request.content.clone().unwrap_or_default());
            apply_commit(host, &ns, &commit_req, &mut out).await?;
        }
        "delete_file" => {
            let mut commit_req = ExecWorkspaceReq::default();
            commit_req
                .deleted_files
                .push(clean_path(request.path.as_deref().unwrap_or_default())?);
            apply_commit(host, &ns, &commit_req, &mut out).await?;
        }
        "commit" => apply_commit(host, &ns, request, &mut out).await?,
        other => {
            return Err(HostError::new(
                "unknown_method",
                format!("unsupported workspace op: {other}"),
            ));
        }
    }
    Ok(out)
}
