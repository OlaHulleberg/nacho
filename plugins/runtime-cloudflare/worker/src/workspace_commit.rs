use crate::storage_do::{read_kv, write_rows};
use crate::workspace::{Ack, Batch, Commit, Files, Receipt, Stamp, valid_path};
use crate::workspace_cache_cf::write_batch;
use nacho_kernel::KernelError;
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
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
) -> Result<Files, KernelError> {
    let pending =
        read_kv::<Ack>(sql, PENDING, session)?.filter(|ack| ack.revision == next.revision);
    let mut writes = Files::new();
    let vfs = format!("vfs:{session}");
    let staged = format!("staged:{session}");
    let deleted = old
        .files
        .keys()
        .filter(|p| !next.files.contains_key(*p))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    if old.revision != next.parent
        || deleted != next.deleted_files
        || (!old.revision.is_empty() && old.project != next.project)
    {
        return Err(conflict(
            "Stale workspace revision or inconsistent deletion set",
        ));
    }
    for path in next.files.keys().chain(&next.deleted_files) {
        let before = old.files.get(path);
        let after = next.files.get(path);
        if before == after {
            continue;
        }
        if !valid_path(path) {
            return Err(conflict("Invalid workspace path"));
        }
        let live = read_kv::<String>(sql, &vfs, path)?
            .as_deref()
            .map(Stamp::new);
        if live.as_ref() != before && live.as_ref() != after {
            return Err(conflict(format!("Concurrent workspace edit: {path}")));
        }
        if let Some(expected) = after {
            if pending.as_ref().and_then(|ack| ack.staged.get(path)) != Some(expected) {
                return Err(conflict(format!("Unacknowledged upload: {path}")));
            }
            let text: String = read_kv(sql, &staged, path)?
                .ok_or_else(|| conflict(format!("Missing upload: {path}")))?;
            if Stamp::new(&text) != *expected {
                return Err(conflict(format!("Invalid upload: {path}")));
            }
            writes.insert(path.clone(), text);
        }
    }
    Ok(writes)
}

fn publish(sql: &SqlStorage, session: &str, commit: Commit) -> Result<(), KernelError> {
    let next = &commit.manifest;
    let old = receipt(sql, session)?.unwrap_or_default();
    if commit
        .revision(session)
        .map_err(|err| conflict(err.to_string()))?
        != next.revision
    {
        return Err(conflict("Invalid workspace revision"));
    }
    if old == *next {
        return Ok(());
    }
    let files = verify(sql, session, &old, next)?;
    let vfs = format!("vfs:{session}");
    write_batch(sql, &vfs, &files)?;
    for path in &next.deleted_files {
        sql.exec(
            "DELETE FROM kv WHERE namespace=? AND key=?",
            vec![vfs.as_str().into(), path.as_str().into()],
        )
        .map_err(|err| conflict(err.to_string()))?;
    }
    write_rows(
        sql,
        &[
            ("repo_hydration", session, json!(commit.hydration)),
            (RECEIPTS, session, json!(next)),
        ],
    )?;
    discard(sql, session)
}

pub fn commit(state: &State, session: &str, body: Commit) -> Result<Value, KernelError> {
    let sql = state.storage().sql();
    let id = session.to_owned();
    let transaction = Closure::once(move || -> Result<(), JsValue> {
        publish(&sql, &id, body).map_err(|err| JsValue::from_str(&err.to_string()))
    });
    let failure = |err: JsValue| conflict(err.as_string().unwrap_or_else(|| format!("{err:?}")));
    let storage = state.as_raw().storage().map_err(failure)?;
    let method = js_sys::Reflect::get(&storage, &"transactionSync".into()).map_err(failure)?;
    let function = method.dyn_into::<js_sys::Function>().map_err(failure)?;
    function
        .call1(&storage, transaction.as_ref())
        .map_err(failure)?;
    Ok(json!({"committed": receipt(&state.storage().sql(), session)?}))
}

pub fn changes(
    receipt: Option<Receipt>,
    vfs: Files,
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
    let mut conflicts = Vec::new();
    for path in baseline
        .files
        .keys()
        .chain(vfs.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let live = vfs.get(path);
        let previous = baseline.files.get(path);
        if live.map(|s| Stamp::new(s)).as_ref() == previous {
            continue;
        }
        if files.contains_key(path) || deleted.contains(path) {
            if files.get(path) != live {
                conflicts.push(path);
            }
        } else if let Some(text) = live {
            files.insert(path.clone(), text.clone());
        } else {
            deleted.insert(path.clone());
        }
    }
    payload["files"] = json!(files);
    payload["deleted_files"] = json!(deleted);
    payload["conflicts"] = json!(conflicts);
    payload["revision"] = json!(baseline.revision);
    Ok(payload)
}
