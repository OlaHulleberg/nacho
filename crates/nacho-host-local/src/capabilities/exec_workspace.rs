use nacho_contracts::{
    exec::{ExecWorkspaceReq, ExecWorkspaceRes},
    services,
    storage::*,
    workspace::{FileFingerprint, normalize_workspace_path},
};
use nacho_kernel::{Context, KernelError, Payload};
use serde_json::json;
use sha2::{Digest, Sha256};

fn hash(value: &str) -> String {
    Sha256::digest(value)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn path(raw: &str) -> Result<String, KernelError> {
    normalize_workspace_path(raw)
        .map(str::to_owned)
        .ok_or_else(|| KernelError::plugin("invalid_path", raw))
}

async fn read(ctx: &Context, ns: &str, key: &str) -> Result<Option<String>, KernelError> {
    let result: KvGetRes = ctx
        .call_service(
            services::STORAGE,
            "kv_get",
            Payload::json(&json!({"namespace":ns,"key":key}))?,
        )
        .await?
        .parse_json()?;
    Ok(result.value.and_then(|v| v.as_str().map(str::to_owned)))
}

async fn list_sizes(
    ctx: &Context,
    ns: &str,
    prefix: &str,
    out: &mut ExecWorkspaceRes,
) -> Result<(), KernelError> {
    let mut after = None::<String>;
    loop {
        let page: KvListSizesRes = ctx
            .call_service(
                services::STORAGE,
                "kv_list_sizes",
                Payload::json(&json!({"namespace":ns,"prefix":prefix,"after":after,"limit":512}))?,
            )
            .await?
            .parse_json()?;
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

async fn list_hashes(
    ctx: &Context,
    ns: &str,
    prefix: &str,
    out: &mut ExecWorkspaceRes,
) -> Result<(), KernelError> {
    let mut after = None::<String>;
    loop {
        let page: KvListHashesRes = ctx
            .call_service(
                services::STORAGE,
                "kv_list_hashes",
                Payload::json(&json!({"namespace":ns,"prefix":prefix,"after":after,"limit":256}))?,
            )
            .await?
            .parse_json()?;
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

async fn inventory(
    ctx: &Context,
    ns: &str,
    q: &ExecWorkspaceReq,
    out: &mut ExecWorkspaceRes,
) -> Result<(), KernelError> {
    if matches!(q.op.as_str(), "file_sizes" | "file_sizes_uncached") {
        return list_sizes(ctx, ns, &q.prefix, out).await;
    }
    if q.op == "fingerprints" {
        return list_hashes(ctx, ns, &q.prefix, out).await;
    }
    let mut after = None::<String>;
    let mut bytes = 0;
    loop {
        let page: KvListKeysRes = ctx
            .call_service(
                services::STORAGE,
                "kv_list_keys",
                Payload::json(
                    &json!({"namespace":ns,"prefix":q.prefix,"after":after,"limit":512}),
                )?,
            )
            .await?
            .parse_json()?;
        for key in page.keys {
            if q.op == "list_files" {
                out.listed.push(key);
                continue;
            }
            let Some(value) = read(ctx, ns, &key).await? else {
                continue;
            };
            bytes += key.len() + value.len();
            if bytes > 2 * 1024 * 1024 {
                return Err(KernelError::plugin(
                    "workspace_limit",
                    "Snapshot exceeds 2 MiB",
                ));
            }
            out.files.insert(key, value);
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    Ok(())
}

fn lines(text: String, first: Option<u32>, last: Option<u32>) -> String {
    if first.is_none() && last.is_none() {
        return text;
    }
    let start = first.unwrap_or(1).max(1) - 1;
    let len = last.unwrap_or(u32::MAX).saturating_sub(start);
    text.lines()
        .skip(start as usize)
        .take(len as usize)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) async fn dispatch(
    ctx: &Context,
    mut q: ExecWorkspaceReq,
) -> Result<Payload, KernelError> {
    let ns = format!("vfs:{}", q.session_id);
    let mut out = ExecWorkspaceRes::default();
    let key = || path(q.path.as_deref().unwrap_or_default());
    if q.op != "commit" {
        q.files.clear();
        q.deleted_files.clear();
    }
    match q.op.as_str() {
        "snapshot" | "list_files" | "fingerprints" | "file_sizes" | "file_sizes_uncached" => {
            inventory(ctx, &ns, &q, &mut out).await?
        }
        "stat" => {
            let k = key()?;
            if let Some(v) = read(ctx, &ns, &k).await? {
                out.file_sizes.insert(k, v.len());
            }
        }
        "read_file" => {
            if let Some(text) = read(ctx, &ns, &key()?).await? {
                out.total_lines = Some(text.lines().count() as u32);
                out.content = Some(lines(text, q.start_line, q.end_line));
            }
        }
        "read_files" => {
            for k in &q.paths {
                if let Some(v) = read(ctx, &ns, &path(k)?).await? {
                    out.files.insert(k.clone(), v);
                }
            }
        }
        "write_file" => {
            let k = key()?;
            let value = q.content.take().unwrap_or_default();
            out.additions = value.lines().count() as u32;
            out.deletions = read(ctx, &ns, &k)
                .await?
                .map_or(0, |v| v.lines().count() as u32);
            q.files.insert(k, value);
        }
        "delete_file" => q.deleted_files.push(key()?),
        "edit_file" => edit(ctx, &ns, &mut q, &mut out).await?,
        "commit" => {}
        other => return Err(KernelError::plugin("unknown_method", other)),
    }
    commit(ctx, &ns, &q, &mut out).await?;
    Payload::json(&out)
}

async fn commit(
    ctx: &Context,
    ns: &str,
    q: &ExecWorkspaceReq,
    out: &mut ExecWorkspaceRes,
) -> Result<(), KernelError> {
    for raw in q.files.keys().chain(&q.deleted_files) {
        path(raw)?;
    }
    for raw in q.files.keys().chain(&q.deleted_files) {
        let key = path(raw)?;
        let desired = q.files.get(raw);
        if let Some(expected) = q.expected_hashes.get(raw) {
            let current = read(ctx, ns, &key).await?;
            if current.as_ref() != desired && current.as_deref().map(hash) != *expected {
                continue;
            }
        }
        let method = if desired.is_some() {
            "kv_put"
        } else {
            "kv_delete"
        };
        ctx.call_service(
            services::STORAGE,
            method,
            Payload::json(&json!({"namespace":ns,"key":key,"value":desired}))?,
        )
        .await?;
        if desired.is_some() {
            out.modified.push(key);
        } else {
            out.deleted.push(key);
        }
    }
    Ok(())
}

async fn edit(
    ctx: &Context,
    ns: &str,
    q: &mut ExecWorkspaceReq,
    out: &mut ExecWorkspaceRes,
) -> Result<(), KernelError> {
    let k = path(q.path.as_deref().unwrap_or_default())?;
    let current = read(ctx, ns, &k)
        .await?
        .ok_or_else(|| KernelError::plugin("file_not_found", &k))?;
    let old = q.old_text.as_deref().unwrap_or_default();
    if !current.contains(old) {
        return Err(KernelError::plugin("edit_mismatch", &k));
    }
    let new = q.new_text.as_deref().unwrap_or_default();
    let value = current.replacen(old, new, 1);
    out.deletions = old.lines().count() as u32;
    out.additions = new.lines().count() as u32;
    out.content = Some(value.clone());
    q.files.insert(k, value);
    Ok(())
}
