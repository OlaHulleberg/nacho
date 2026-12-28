use crate::git_cf::binding::{UpsertBinding, parse_origin};
use crate::git_cf::db::Db as GitDb;
use crate::storage_do::{read_kv, write_rows};
use crate::workspace::{Ack, Batch, Commit, Files, Receipt, Stamp, valid_path};
use crate::workspace_cache_cf::write_batch;
use nacho_kernel::KernelError;
use serde_json::{Value, json};
use worker::{SqlStorage, State};

const PENDING: &str = "workspace_pending";
const RECEIPTS: &str = "workspace_receipts";

fn conflict(message: impl Into<String>) -> KernelError {
    KernelError::plugin("workspace_conflict", message.into())
}

pub fn receipt(sql: &SqlStorage, session: &str) -> Result<Option<Receipt>, KernelError> {
    read_kv(sql, RECEIPTS, session)
}

pub fn head(sql: &SqlStorage, session: &str) -> Result<Value, KernelError> {
    let mut head = json!({"committed":receipt(sql,session)?});
    if let Some(pending) = read_kv::<Ack>(sql, PENDING, session)? {
        head["pending"] = json!(pending);
    }
    if let Some(hydration) = read_kv::<Value>(sql, "repo_hydration", session)? {
        head["hydration"] = hydration;
    }
    if let Ok(Some(binding)) = GitDb::from_sql(sql.clone()).load_binding(session) {
        head["origin"] = json!(binding.origin);
        head["binding_generation"] = json!(binding.binding_generation);
        head["repo_id"] = json!(binding.repo_id);
    }
    Ok(head)
}

fn discard(sql: &SqlStorage, session: &str) -> Result<(), KernelError> {
    sql.exec(
        "DELETE FROM kv WHERE namespace=? OR (namespace=? AND key=?)",
        vec![
            format!("staged:{session}").into(),
            PENDING.into(),
            session.into(),
        ],
    )
    .map_err(|err| conflict(err.to_string()))?;
    Ok(())
}

pub fn stage(sql: &SqlStorage, session: &str, batch: Batch) -> Result<Ack, KernelError> {
    let namespace = format!("staged:{session}");
    if batch.files.is_empty() || batch.files.keys().any(|p| !valid_path(p)) {
        return Err(conflict("Invalid workspace batch"));
    }
    let mut pending: Option<Ack> = read_kv(sql, PENDING, session)?;
    if pending
        .as_ref()
        .is_some_and(|p| p.revision != batch.revision)
    {
        discard(sql, session)?;
        pending = None;
    }
    let count = write_batch(sql, &namespace, &batch.files)?;
    if count != batch.files.len() {
        return Err(conflict("Incomplete workspace batch"));
    }
    let ack = batch.ack();
    let mut staged = pending.map(|p| p.staged).unwrap_or_default();
    staged.extend(ack.staged.clone());
    write_rows(
        sql,
        &[(
            PENDING,
            session,
            json!({"revision":ack.revision,"staged":staged}),
        )],
    )?;
    Ok(ack)
}

fn verify(
    sql: &SqlStorage,
    session: &str,
    old: &Receipt,
    next: &Receipt,
    uploads: Option<&std::collections::BTreeSet<String>>,
) -> Result<Files, KernelError> {
    let pending =
        read_kv::<Ack>(sql, PENDING, session)?.filter(|ack| ack.revision == next.revision);
    let mut writes = Files::new();

    let staged = format!("staged:{session}");
    let deleted = old
        .files
        .keys()
        .filter(|p| !next.files.contains_key(*p))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    if uploads.is_some_and(|paths| paths.iter().any(|p| !next.files.contains_key(p)))
        || (uploads.is_none() && (old.revision != next.parent || deleted != next.deleted_files))
        || (!old.revision.is_empty() && old.project != next.project)
    {
        return Err(conflict(
            "Stale workspace revision or inconsistent deletion set",
        ));
    }
    for path in next.files.keys().chain(&next.deleted_files) {
        let before = old.files.get(path);
        let after = next.files.get(path);
        if !valid_path(path) || (after.is_some() && next.deleted_files.contains(path)) {
            return Err(conflict("Invalid workspace path"));
        }
        if uploads.map_or(before == after, |paths| !paths.contains(path)) {
            continue;
        }
        if let Some(expected) = after {
            let mut expected = expected.clone();
            expected.mode = None;
            if pending.as_ref().and_then(|ack| ack.staged.get(path)) != Some(&expected) {
                return Err(conflict(format!("Unacknowledged upload: {path}")));
            }
            let text: String = read_kv(sql, &staged, path)?
                .ok_or_else(|| conflict(format!("Missing upload: {path}")))?;
            if Stamp::new(&text) != expected {
                return Err(conflict(format!("Invalid upload: {path}")));
            }
            writes.insert(path.clone(), text);
        }
    }
    Ok(writes)
}

fn validate_binding(
    sql: &SqlStorage,
    session: &str,
    commit: &Commit,
    old: &Receipt,
) -> Result<(Option<String>, GitDb), KernelError> {
    let next = &commit.manifest;
    let canonical_origin = match commit.origin.as_deref() {
        Some(raw) => {
            let parsed = parse_origin(raw).map_err(|error| conflict(error.message))?;
            if parsed.canonical != raw {
                return Err(conflict("Workspace origin is not canonical"));
            }
            Some(raw.to_owned())
        }
        None => None,
    };
    let db = GitDb::from_sql(sql.clone());
    let existing = db
        .load_binding(session)
        .map_err(|error| conflict(error.message))?;
    if let Some(origin) = canonical_origin.as_deref() {
        let parsed = parse_origin(origin).map_err(|error| conflict(error.message))?;
        let target_changed = existing.as_ref().is_some_and(|row| {
            row.owner != parsed.owner
                || row.repo != parsed.repo
                || row.project_id != next.project
                || row.workspace_session_id != session
        });
        let dirty = old.files != next.files || old.deleted_files != next.deleted_files;
        if target_changed && dirty {
            return Err(conflict(
                "Rebinding requires a clean workspace or an explicit workspace reset",
            ));
        }
    }
    Ok((canonical_origin, db))
}

type UploadOwner<'a> = (
    &'a crate::workspace_broker::Store,
    std::collections::BTreeMap<String, u32>,
);

fn content_stamp(stamp: Option<&Stamp>) -> Option<Stamp> {
    stamp.cloned().map(|mut s| {
        s.mode = None;
        s
    })
}

fn publish(
    sql: &SqlStorage,
    session: &str,
    commit: Commit,
    repo_id: Option<u64>,
    owner: Option<UploadOwner<'_>>,
) -> Result<(), KernelError> {
    if let Some((db, _)) = &owner
        && crate::workspace_broker::status(db, session)
            .map_err(conflict)?
            .owner_kind
            != "isolate"
    {
        return Err(conflict("Workspace owner changed during upload"));
    }
    let next = &commit.manifest;
    let old = receipt(sql, session)?.unwrap_or_default();
    if commit
        .revision(session)
        .map_err(|err| conflict(err.to_string()))?
        != next.revision
    {
        return Err(conflict("Invalid workspace revision"));
    }
    let (canonical_origin, db) = validate_binding(sql, session, &commit, &old)?;
    if old == *next {
        return Ok(());
    }
    if let Some((db, modes)) = owner {
        if commit.upload_paths.is_some() {
            return Err(conflict("Workspace owner changed"));
        }
        let mut files = verify(sql, session, &old, next, None)?;
        for path in next
            .deleted_files
            .iter()
            .chain(files.keys())
            .cloned()
            .collect::<Vec<_>>()
        {
            if let Some(text) =
                crate::workspace_broker::overlay_text(db, session, &path).map_err(conflict)?
                && content_stamp(old.files.get(&path)) != Some(Stamp::new(&text))
                && files.get(&path) != Some(&text)
            {
                files.insert(
                    format!(".nacho/conflicts/local/{}/{path}", js_sys::Date::now()),
                    text,
                );
            }
        }
        crate::workspace_broker::upload(db, session, &files, next, &modes).map_err(conflict)?;
    }
    write_rows(
        sql,
        &[
            ("repo_hydration", session, json!(commit.hydration)),
            (RECEIPTS, session, json!(next)),
        ],
    )?;
    upsert_binding(&db, session, next, canonical_origin, repo_id)?;
    discard(sql, session)
}

fn upsert_binding(
    db: &GitDb,
    session: &str,
    next: &Receipt,
    canonical_origin: Option<String>,
    repo_id: Option<u64>,
) -> Result<(), KernelError> {
    let Some(origin) = canonical_origin else {
        return Ok(());
    };
    let existing = db
        .load_binding(session)
        .map_err(|error| conflict(error.message))?;
    let now = js_sys::Date::now().max(0.0) as i64;
    db.upsert_binding(UpsertBinding {
        session_id: session,
        workspace_session_id: session,
        project_id: &next.project,
        origin: &origin,
        repo_id: repo_id.or(existing.and_then(|row| row.repo_id)),
        now,
    })
    .map_err(|error| conflict(error.message))?;
    Ok(())
}

async fn apply_upload(
    sql: &SqlStorage,
    session: &str,
    body: &Commit,
    target: (&crate::exec_cf::CfExecRouterPlugin, &worker::Env, &str),
) -> Result<bool, KernelError> {
    let (exec, env, device) = target;
    let state = crate::workspace_broker::status(&exec.broker, session).map_err(conflict)?;
    if state.owner_kind == "isolate" {
        return Ok(false);
    }
    let next = &body.manifest;
    let old = receipt(sql, session)?.unwrap_or_default();
    if old == *next {
        return Ok(true);
    }
    if body
        .revision(session)
        .map_err(|e| conflict(e.to_string()))?
        != next.revision
    {
        return Err(conflict("Invalid workspace revision"));
    }
    validate_binding(sql, session, body, &old)?;
    let files = verify(sql, session, &old, next, body.upload_paths.as_ref())?;
    let ctx = exec
        .mounted_ctx()
        .ok_or_else(|| conflict("workspace unavailable"))?;
    let request = nacho_contracts::exec::ExecWorkspaceReq {
        op: "commit".into(),
        files,
        deleted_files: next.deleted_files.iter().cloned().collect(),
        ..Default::default()
    };
    crate::workspace_broker::owner_file(
        &exec.broker,
        (env, &ctx),
        session,
        &request,
        Some((device, next)),
    )
    .await?;
    Ok(true)
}

pub async fn commit(
    target: (&crate::exec_cf::CfExecRouterPlugin, &worker::Env, &str),
    state: &State,
    session: &str,
    body: Commit,
    repo_id: Option<u64>,
) -> Result<Value, KernelError> {
    let sql = state.storage().sql();
    GitDb::from_sql(sql.clone())
        .initialize()
        .map_err(|error| conflict(error.message))?;
    let remote = apply_upload(&sql, session, &body, target).await?;
    let owner = if remote {
        None
    } else {
        let modes =
            crate::workspace_broker::upload_modes(&target.0.broker, target.1, session, &body)
                .await?;
        Some((&target.0.broker, modes))
    };
    let mut failure = None;
    state
        .storage()
        .transaction_sync(|| {
            publish(&sql, session, body, repo_id, owner).map_err(|error| {
                let message = error.to_string();
                failure = Some(error);
                worker::Error::RustError(message)
            })
        })
        .map_err(|err| {
            failure.unwrap_or_else(|| KernelError::plugin("storage", err.to_string()))
        })?;
    Ok(json!({"committed": receipt(&state.storage().sql(), session)?}))
}

pub fn changes(
    receipt: Option<Receipt>,
    overlay: Value,
    mut payload: Value,
) -> Result<Value, KernelError> {
    if payload.is_null() {
        payload = json!({
            "source": "isolate_vfs",
            "files": {},
            "deleted_files": [],
            "diffs": {},
            "status": nacho_contracts::projects::GitStatusRes::default()
        });
    }
    let baseline = receipt.unwrap_or_default();
    let mut files: Files = serde_json::from_value(payload["files"].clone())
        .map_err(|err| conflict(err.to_string()))?;
    let mut deleted: std::collections::BTreeSet<String> =
        serde_json::from_value(payload["deleted_files"].clone())
            .map_err(|err| conflict(err.to_string()))?;
    let mut conflicts: std::collections::BTreeSet<String> = payload
        .get("conflicts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let edits: Files =
        serde_json::from_value(overlay["files"].clone()).map_err(|e| conflict(e.to_string()))?;
    let removed: Vec<String> = serde_json::from_value(overlay["deleted_files"].clone())
        .map_err(|e| conflict(e.to_string()))?;
    for path in edits.keys().chain(&removed) {
        let live = edits.get(path);
        let previous = baseline.files.get(path);
        if live.is_some() && live.map(|s| Stamp::new(s)) == content_stamp(previous) {
            continue;
        }
        if files.contains_key(path) || deleted.contains(path) {
            if files.get(path) != live {
                conflicts.insert(path.clone());
            }
        } else if let Some(text) = live {
            files.insert(path.clone(), text.clone());
        } else {
            deleted.insert(path.clone());
        }
    }
    payload["next"] = overlay["next"].clone();
    payload["files"] = json!(files);
    payload["deleted_files"] = json!(deleted);
    payload["conflicts"] = json!(conflicts);
    payload["revision"] = json!(baseline.revision);
    Ok(payload)
}
