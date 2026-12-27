use super::*;
use nacho_contracts::http::{SessionReplayBeforeReq, SessionReplayBeforeRes};
use nacho_contracts::session::{
    SESSION_EVENT_SYNC_NAMESPACE as NS, SessionEventSync, SessionEventSyncPhase as Phase,
    SessionHydrateBeforeReq, SessionHydrateBeforeRes,
};

pub(crate) async fn update(
    host: &impl Host,
    id: &str,
    head: Option<u64>,
    floor: Option<u64>,
    phase: Option<Phase>,
) -> Result<SessionEventSync, HostError> {
    for _ in 0..5 {
        let old = store::get::<Value, _>(host, NS, id).await?;
        if old.is_none() && head.is_none() {
            return Err(invalid());
        }
        let mut state: SessionEventSync = old.clone().map(decode).transpose()?.unwrap_or_default();
        state.session_id = id.into();
        state.head_seq = state.head_seq.max(head.unwrap_or_default());
        if let Some(f) = floor.filter(|f| *f > 0) {
            state.floor_seq = if state.floor_seq == 0 {
                f
            } else {
                state.floor_seq.min(f)
            };
        }
        if let Some(p) = phase {
            state.phase = p;
        }
        let req = json!({"namespace":NS,"key":id,"expected":old,"value":state});
        if host.call(services::STORAGE, "kv_compare_put", req).await? == true {
            return Ok(state);
        }
    }
    Err(invalid())
}

pub(crate) async fn hydrate(
    host: &impl Host,
    req: SessionHydrateBeforeReq,
) -> Result<Value, HostError> {
    let id = &req.session_id;
    let c = api::load_config(host).await?;
    let root = root_session_id(host, id).await?;
    let state = store::get::<SessionEventSync, _>(host, NS, id)
        .await?
        .ok_or_else(invalid)?;
    let mut page = SessionReplayBeforeReq {
        url: replay::events_url(&c.worker_url, &root),
        session_id: id.clone(),
        root_session_id: root,
        headers: api::auth_headers(&c),
        before_seq: state.floor_seq,
        ..Default::default()
    };
    let mut visible = 0;
    for _ in 0..3 {
        if page.before_seq <= 1
            || state.floor_seq != req.before_seq
            || visible >= req.target_visible.unwrap_or(12)
        {
            break;
        }
        let out: SessionReplayBeforeRes =
            call_json(host, services::HTTP, "replay_before", &page).await?;
        if out.events == 0 || out.floor_seq == 0 || out.floor_seq >= page.before_seq {
            break;
        }
        page.before_seq = out.floor_seq;
        visible = visible.saturating_add(out.visible);
        update(host, id, None, Some(page.before_seq), None).await?;
    }
    Ok(json!(SessionHydrateBeforeRes {
        hydrated: page.before_seq < req.before_seq,
        floor_seq: page.before_seq,
        head_seq: state.head_seq
    }))
}

#[cfg(feature = "native")]
pub(crate) async fn reconcile(host: &impl Host, c: &CloudflareConfig) -> Result<(), HostError> {
    watch::reconcile(host, c).await
}

pub(crate) async fn fetch(
    host: &impl Host,
    c: &CloudflareConfig,
    id: &str,
) -> Result<(), HostError> {
    let state = match store::get::<SessionEventSync, _>(host, NS, id).await? {
        Some(state) => state,
        None => {
            let Some((_, head)) = baseline(host, c).await?.replay.get(id).copied() else {
                return Ok(());
            };
            update(host, id, Some(head), None, None).await?
        }
    };
    let head = state.head_seq;
    let root = root_session_id(host, id).await?;
    let cursor = replay::cursor(host, &c.worker_url, &root, id)
        .await?
        .unwrap_or_default();
    let req = json!({"stream":format!("session:{id}"),"limit":1,"sequence_only":true});
    let tail = host.call(services::STORAGE, "log_tail", req).await?["entries"][0]["seq"]
        .as_u64()
        .unwrap_or_default();
    if head == 0 || tail >= head || cursor >= head {
        settle(host, id, &state, tail, cursor).await?;
        return Ok(());
    }
    if cursor == 0 && tail == 0 {
        update(host, id, None, None, Some(Phase::Fetching)).await?;
        if seed(host, c, id, &root, head).await? {
            return Ok(());
        }
    }
    let next = replay::delta(host, c, &root, id).await?;
    if next < head {
        return Err(invalid());
    }
    update(host, id, Some(next), None, Some(Phase::Ready)).await?;
    Ok(())
}

async fn seed(
    host: &impl Host,
    c: &CloudflareConfig,
    id: &str,
    root: &str,
    head: u64,
) -> Result<bool, HostError> {
    use nacho_contracts::http::{SessionReplayTailReq, SessionReplayTailRes};
    let req = SessionReplayTailReq {
        session_id: id.into(),
        root_session_id: root.into(),
        url: replay::events_url(&c.worker_url, root),
        headers: api::auth_headers(c),
        known_head: Some(head),
        ..Default::default()
    };
    let out: SessionReplayTailRes = call_json(host, services::HTTP, "replay_tail", &req).await?;
    if out.seeded || out.cursor >= head {
        update(
            host,
            id,
            Some(out.cursor),
            Some(out.floor_seq),
            Some(Phase::Ready),
        )
        .await?;
        return Ok(true);
    }
    Ok(false)
}

async fn settle(
    host: &impl Host,
    id: &str,
    state: &SessionEventSync,
    tail: u64,
    cursor: u64,
) -> Result<(), HostError> {
    let floor = if state.floor_seq == 0 && tail > 0 && cursor > 0 {
        let req = json!({"stream":format!("session:{id}"),"limit":1,"after_seq":0});
        host.call(services::STORAGE, "log_read", req).await?["entries"][0]["seq"].as_u64()
    } else {
        None
    };
    if state.phase != Phase::Ready || cursor > state.head_seq || floor.is_some() {
        update(host, id, Some(cursor), floor, Some(Phase::Ready)).await?;
    }
    Ok(())
}
