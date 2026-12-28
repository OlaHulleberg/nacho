use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::file_store::{OUTPUT_CHANGES, OutputChange};
use nacho_contracts::session::SessionMeta;
use nacho_contracts::storage::{KvPutReq, LogEntry};
use serde_json::{Value, json};

use crate::{codec, fault::Fault, store::Store};

const COPIES: &str = "session_output_copies";
const ORIGINS: &str = "session_output_origins";
pub(super) type Copies = BTreeMap<String, BTreeSet<String>>;

pub(super) fn collect(copies: &mut Copies, holder: &str, entries: &[LogEntry]) {
    for entry in entries {
        let payload = &entry.data["payload"];
        if entry.data["kind"] == "assistant_attachment"
            && let (Some(owner), Some(id)) =
                (payload["session_id"].as_str(), payload["id"].as_str())
            && owner != holder
            && !owner.is_empty()
            && id.len() == 64
        {
            copies.entry(owner.into()).or_default().insert(id.into());
        }
    }
}

pub(super) async fn fork(
    store: &(impl Store + Sync),
    holder: &str,
    copies: Copies,
) -> Result<(), Fault> {
    if !copies.is_empty() {
        store
            .kv_put(COPIES, holder, codec::encode(&copies)?)
            .await?;
        let pins = changes(store, holder, copies, false).await?;
        queue(store, pins).await?;
    }
    Ok(())
}

pub(super) async fn releases(
    store: &(impl Store + Sync),
    id: &str,
) -> Result<Vec<KvPutReq>, Fault> {
    let mut copies: Copies = store
        .kv_get(COPIES, id)
        .await?
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    copies.insert(id.into(), BTreeSet::new());
    changes(store, id, copies, true).await
}

pub(super) async fn release(
    store: &(impl Store + Sync),
    id: &str,
    releases: Vec<KvPutReq>,
) -> Result<(), Fault> {
    queue(store, releases).await?;
    store.kv_delete(COPIES, id).await
}

async fn route(store: &(impl Store + Sync), owner: &str) -> Result<(String, String), Fault> {
    if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
        return Ok(("local".into(), owner.into()));
    }
    if let Some(value) = store.kv_get(ORIGINS, owner).await? {
        return Ok(serde_json::from_value(value)?);
    }
    let runtime = store
        .kv_get("runtime_threads", owner)
        .await?
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "local".into());
    let mut root = owner.to_owned();
    for _ in 0..16 {
        let Some(row) = store.kv_get(codec::SESSIONS, &root).await? else {
            break;
        };
        let meta: SessionMeta = serde_json::from_value(row)?;
        if !meta.is_subagent() {
            break;
        }
        let Some(parent) = meta.parent_session_id else {
            break;
        };
        root = parent;
    }
    Ok((runtime, root))
}

async fn changes(
    store: &(impl Store + Sync),
    holder: &str,
    copies: Copies,
    release: bool,
) -> Result<Vec<KvPutReq>, Fault> {
    let mut jobs = Vec::with_capacity(copies.len());
    for (owner, ids) in copies {
        let (runtime, root) = route(store, &owner).await?;
        if !release {
            store
                .kv_put(ORIGINS, &owner, json!([runtime, root]))
                .await?;
        }
        let namespace = if runtime == "local" {
            OUTPUT_CHANGES.into()
        } else {
            format!("{OUTPUT_CHANGES}:{runtime}")
        };
        let key = json!([release, holder, owner]).to_string();
        let change = OutputChange {
            session_id: owner,
            holder: holder.into(),
            release,
            root,
            ids: ids.into_iter().collect(),
        };
        jobs.push(KvPutReq {
            namespace,
            key,
            value: codec::encode(&change)?,
        });
    }
    Ok(jobs)
}

async fn queue(store: &(impl Store + Sync), jobs: Vec<KvPutReq>) -> Result<(), Fault> {
    for job in jobs {
        store.kv_put(&job.namespace, &job.key, job.value).await?;
    }
    store.emit(OUTPUT_CHANGES, Value::Null).await
}
