use nacho_contracts::session::{
    SessionMeta, SetArchivedReq, SetTitleReq, SetTitleRes, TitleSource,
};
use nacho_contracts::storage::{KvComparePutReq, KvPutReq};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::codec::{self, SESSIONS};
use crate::fault::Fault;
use crate::store::Store;

pub(super) async fn set_title<S: Store + Sync>(
    store: &S,
    request: SetTitleReq,
) -> Result<Value, Fault> {
    let title = request.title.trim();
    if title.is_empty() {
        return Err(Fault::new("invalid_title", "Title cannot be empty"));
    }
    let (updated, session) = update(store, &request.id, |meta| {
        if request.only_if_not_manual && meta.title_source == TitleSource::Manual {
            return false;
        }
        if request
            .expected_title
            .as_ref()
            .is_some_and(|expected| *expected != meta.title)
        {
            return false;
        }
        title.clone_into(&mut meta.title);
        meta.title_source = request.source;
        true
    })
    .await?;
    if updated {
        store
            .emit(
                topics::UI_UPDATED,
                json!({"kind": "session_title", "session_id": request.id}),
            )
            .await?;
    }
    codec::encode(&SetTitleRes { updated, session })
}

pub(super) async fn set_archived<S: Store + Sync>(
    store: &S,
    request: SetArchivedReq,
) -> Result<Value, Fault> {
    let (_, session) = update(store, &request.id, |meta| {
        meta.archived = request.archived;
        true
    })
    .await?;
    let meta = session.ok_or_else(|| {
        Fault::new(
            "session_not_found",
            format!("session `{}` not found", request.id),
        )
    })?;
    codec::encode(&meta)
}

pub(crate) async fn touch_session<S: Store + Sync>(
    store: &S,
    session_id: &str,
) -> Result<(), Fault> {
    let now = codec::next_timestamp_ms();
    update(store, session_id, |meta| {
        meta.updated_at_ms = meta.updated_at_ms.max(now);
        true
    })
    .await?;
    Ok(())
}

async fn update<S: Store + Sync>(
    store: &S,
    id: &str,
    change: impl Fn(&mut SessionMeta) -> bool,
) -> Result<(bool, Option<SessionMeta>), Fault> {
    for _ in 0..16 {
        let Some(raw) = store.kv_get(SESSIONS, id).await? else {
            return Ok((false, None));
        };
        let mut meta: SessionMeta = serde_json::from_value(raw.clone())?;
        if !change(&mut meta) {
            return Ok((false, Some(meta)));
        }
        let request = KvComparePutReq {
            write: KvPutReq {
                namespace: SESSIONS.to_owned(),
                key: id.to_owned(),
                value: codec::encode(&meta)?,
            },
            expected: Some(raw),
        };
        if store.kv_compare_put(request).await? {
            return Ok((true, Some(meta)));
        }
    }
    Err(Fault::new(
        "session_conflict",
        "Session changed too frequently",
    ))
}
