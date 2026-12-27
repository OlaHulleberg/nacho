use std::sync::Arc;

use nacho_contracts::services;
use nacho_contracts::session::{
    SESSION_EVENT_SYNC_NAMESPACE, SessionEventSync, GetEventsQuery, GetEventsReq, GetEventsRes,
    SessionEvent,
};
use nacho_contracts::storage::{
    KvGetReq, KvGetRes, KvMutation, KvPutReq, LogTailQuery, LogTailReq,
};
use nacho_contracts::ui::{NodeStyle, TextSize, UiNode, UiTone};
use serde::Deserialize;
use serde_json::json;

use super::{
    EventsCache, LoadedEvents, cached_events, cached_events_by_raw, fnv1a_64, images,
    replace_cached_events,
};
use crate::events;
use crate::host::{Host, call_json};
use crate::manifest::SERVICE;
use crate::nodes::{self, Action};

const PAGE: usize = 16;
const INITIAL_TAIL_THRESHOLD: u64 = 64;
const FETCH_CHUNK_EVENTS: usize = 128;
const INITIAL_TARGET_VISIBLE: usize = 10;
const OLDER_TARGET_VISIBLE: usize = 12;
const MAX_STEP_RAW_EVENTS: usize = 640;
const REGROW_THRESHOLD_BYTES: usize = 1024 * 1024;
const WINDOW_NAMESPACE: &str = "ui_conv_history_floor";
type Fingerprint = (usize, u64);

struct Tail {
    seq: u64,
    fingerprint: Fingerprint,
}

#[derive(Deserialize)]
struct TailResponse {
    entries: Vec<Sequence>,
}

#[derive(Deserialize)]
struct Sequence {
    seq: u64,
}

async fn load_window_floor(host: &impl Host, id: &str) -> Option<u64> {
    let req = KvGetReq {
        namespace: WINDOW_NAMESPACE.to_owned(),
        key: id.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()?
        .value?
        .as_u64()
        .filter(|&seq| seq >= 1)
}

async fn save_window_floor(host: &impl Host, id: &str, earliest_seq: u64) {
    let req = KvPutReq {
        namespace: WINDOW_NAMESPACE.to_owned(),
        key: id.to_owned(),
        value: json!(earliest_seq.max(1)),
    };
    let _ = call_json::<_, _, serde_json::Value>(
        host,
        services::STORAGE,
        "kv_put",
        &KvMutation::ephemeral(req),
    )
    .await;
}

fn is_visible_message(event: &SessionEvent) -> bool {
    (event.kind == "user_message" && !events::is_internal_wakeup(event))
        || event.kind == "assistant_message"
}

async fn tail(host: &impl Host, id: &str) -> Option<Tail> {
    let req = LogTailReq {
        stream: format!("session:{id}"),
        limit: 1,
    };
    let input = serde_json::to_vec(&LogTailQuery {
        tail: req,
        sequence_only: true,
        before_seq: None,
    })
    .ok()?;
    let raw = host
        .call_bytes(services::STORAGE, "log_tail", input)
        .await
        .ok()?;
    let log: TailResponse = serde_json::from_slice(&raw).ok()?;
    Some(Tail {
        seq: log.entries.last()?.seq,
        fingerprint: (raw.len(), fnv1a_64(&raw)),
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
pub(crate) async fn events_fingerprint(host: &impl Host, id: Option<&str>) -> Option<Fingerprint> {
    Some(tail(host, id?).await?.fingerprint)
}

async fn page(
    host: &impl Host,
    id: &str,
    after_seq: u64,
    limit: usize,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let input = serde_json::to_vec(&GetEventsReq {
        session_id: id.to_owned(),
        after_seq,
        limit: Some(limit),
    })
    .ok()?;
    parse_page(host, id, after_seq, input).await
}

async fn page_before(
    host: &impl Host,
    id: &str,
    before_seq: u64,
    limit: usize,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let input = serde_json::to_vec(&GetEventsQuery {
        req: GetEventsReq {
            session_id: id.to_owned(),
            after_seq: 0,
            limit: Some(limit),
        },
        before_seq: Some(before_seq),
    })
    .ok()?;
    parse_page(host, id, 0, input).await
}

async fn parse_page(
    host: &impl Host,
    id: &str,
    min_after: u64,
    input: Vec<u8>,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let raw = host
        .call_bytes(services::SESSION, "get_events", input)
        .await
        .ok()?;
    let mut events = serde_json::from_slice::<GetEventsRes>(&raw).ok()?.events;
    let mut previous = min_after;
    for event in &mut events {
        if event.session_id != id || event.seq <= previous {
            return None;
        }
        previous = event.seq;
        crate::events::tool_images::compact(event);
    }
    Some((events, (raw.len(), fnv1a_64(&raw))))
}

async fn fetch_before_adaptive(
    host: &impl Host,
    id: &str,
    before_seq: u64,
    initial_limit: usize,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let mut limit = initial_limit.max(1);
    loop {
        if let Some(batch) = page_before(host, id, before_seq, limit).await {
            return Some(batch);
        }
        if limit == 1 {
            return None;
        }
        limit /= 2;
    }
}

fn combine_fp(base: Fingerprint, bytes: usize, hash: u64) -> Fingerprint {
    (base.0.saturating_add(bytes), base.1.rotate_left(7) ^ hash)
}

async fn fetch_visible_window_before(
    host: &impl Host,
    id: &str,
    upper_exclusive: u64,
    target_visible: usize,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let mut events: Vec<SessionEvent> = Vec::new();
    let mut fp = (0, 0);
    let mut cursor = upper_exclusive;
    let mut visible = 0usize;
    while cursor > 1 && events.len() < MAX_STEP_RAW_EVENTS {
        let Some((mut chunk, (bytes, hash))) =
            fetch_before_adaptive(host, id, cursor, FETCH_CHUNK_EVENTS).await
        else {
            break;
        };
        if chunk.is_empty() || chunk.last().is_some_and(|ev| ev.seq >= cursor) {
            break;
        }
        visible = visible.saturating_add(chunk.iter().filter(|ev| is_visible_message(ev)).count());
        fp = combine_fp(fp, bytes, hash);
        cursor = chunk[0].seq;
        chunk.extend(events);
        events = chunk;
        if visible >= target_visible {
            break;
        }
    }
    (!events.is_empty()).then_some((events, fp))
}

async fn read_tail_window(
    host: &impl Host,
    id: &str,
    tail_seq: u64,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let (events, fp) = fetch_visible_window_before(
        host,
        id,
        tail_seq.saturating_add(1),
        INITIAL_TARGET_VISIBLE,
    )
    .await?;
    if events.last().map(|ev| ev.seq) != Some(tail_seq) {
        return None;
    }
    Some((events, fp))
}

async fn read_range(
    host: &impl Host,
    id: &str,
    from_seq_inclusive: u64,
    through_seq_inclusive: u64,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let after = from_seq_inclusive.saturating_sub(1);
    read(host, id, Some(through_seq_inclusive), after, (0, 0)).await
}

async fn read(
    host: &impl Host,
    id: &str,
    through: Option<u64>,
    mut cursor: u64,
    mut fingerprint: Fingerprint,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let mut events = Vec::new();
    let mut limit = PAGE;
    loop {
        let Some((mut batch, (bytes, hash))) = page(host, id, cursor, limit).await else {
            if limit == 1 {
                return None;
            }
            limit /= 2;
            continue;
        };
        if let Some(end) = through {
            batch.retain(|event| event.seq <= end);
        }
        fingerprint = combine_fp(fingerprint, bytes, hash);
        let Some(last) = batch.last() else {
            return through.is_none().then_some((events, fingerprint));
        };
        cursor = last.seq;
        let short = batch.len() < limit;
        events.extend(batch);
        if through == Some(cursor) || (through.is_none() && short) {
            return Some((events, fingerprint));
        }
        if limit < PAGE && bytes < REGROW_THRESHOLD_BYTES {
            limit = (limit * 2).min(PAGE);
        }
    }
}

struct Prefix {
    events: Arc<images::EventBuffer>,
    earliest_seq: u64,
    seq: u64,
    fingerprint: Fingerprint,
}

fn prefix(cache: &EventsCache, id: &str, through: Option<u64>) -> Option<Prefix> {
    let guard = cache.entries();
    let cache = guard.iter().find(|entry| entry.session_id == id)?;
    let seq = cache.events.last()?.seq;
    if cache.tail_fp.is_none() || through? <= seq {
        return None;
    }
    Some(Prefix {
        events: Arc::clone(&cache.events),
        earliest_seq: cache.earliest_seq,
        seq,
        fingerprint: cache.fingerprint,
    })
}

async fn expand_cached_to_floor(
    host: &impl Host,
    id: &str,
    desired_floor: u64,
    tail_fp: Option<Fingerprint>,
) -> Option<LoadedEvents> {
    let (existing, earliest_seq, fp) = {
        let guard = host.events_cache().entries();
        let cached = guard.iter().find(|entry| entry.session_id == id)?;
        if cached.tail_fp != tail_fp || cached.earliest_seq <= desired_floor {
            return None;
        }
        (
            Arc::clone(&cached.events),
            cached.earliest_seq,
            cached.fingerprint,
        )
    };
    let (older, (bytes, hash)) =
        read_range(host, id, desired_floor, earliest_seq.saturating_sub(1)).await?;
    if older.is_empty() || older.last().is_some_and(|ev| ev.seq >= earliest_seq) {
        return None;
    }
    let new_earliest = older.first().map_or(desired_floor, |ev| ev.seq);
    let next_fp = combine_fp(fp, bytes, hash);
    let merged = Arc::new(images::EventBuffer::prepend(host, older, &existing).await);
    replace_cached_events(host.events_cache(), id, new_earliest, next_fp, Arc::clone(&merged));
    Some(LoadedEvents::Fresh {
        session_id: id.to_owned(),
        earliest_seq: new_earliest,
        fingerprint: next_fp,
        tail_fp,
        events: merged,
    })
}

async fn load_windowed_initial(
    host: &impl Host,
    id: &str,
    tail_seq: u64,
    desired_floor: Option<u64>,
    tail_fp: Option<Fingerprint>,
) -> Option<LoadedEvents> {
    if let Some(floor) =
        desired_floor.filter(|&f| f > 0 && f <= tail_seq && tail_seq.saturating_sub(f) <= 256)
        && let Some((window, fingerprint)) = read_range(host, id, floor, tail_seq).await
        && window.last().map(|ev| ev.seq) == Some(tail_seq)
    {
        let earliest_seq = window.first().map_or(floor, |ev| ev.seq);
        let events = images::EventBuffer::extend(host, None, window).await;
        return Some(LoadedEvents::Fresh {
            session_id: id.to_owned(),
            earliest_seq,
            fingerprint,
            tail_fp,
            events: events.into(),
        });
    }
    if let Some((window, fingerprint)) = read_tail_window(host, id, tail_seq).await {
        let earliest_seq = window.first().map_or(1, |ev| ev.seq);
        save_window_floor(host, id, earliest_seq).await;
        let events = images::EventBuffer::extend(host, None, window).await;
        return Some(LoadedEvents::Fresh {
            session_id: id.to_owned(),
            earliest_seq,
            fingerprint,
            tail_fp,
            events: events.into(),
        });
    }
    None
}

async fn refresh(
    host: &impl Host,
    id: &str,
    tail: Option<Tail>,
    desired_floor: Option<u64>,
) -> Option<LoadedEvents> {
    let through = tail.as_ref().map(|t| t.seq);
    let tail_fp = tail.map(|t| t.fingerprint);
    let prefix = prefix(host.events_cache(), id, through)
        .filter(|p| desired_floor.is_none_or(|floor| floor >= p.earliest_seq));
    if prefix.is_none()
        && let Some(tail_seq) = through.filter(|&seq| seq > INITIAL_TAIL_THRESHOLD)
        && let Some(loaded) =
            load_windowed_initial(host, id, tail_seq, desired_floor, tail_fp).await
    {
        return Some(loaded);
    }
    let (cursor, initial) = prefix
        .as_ref()
        .map_or((0, (0, 0)), |p| (p.seq, p.fingerprint));
    let (delta, fingerprint) = read(host, id, through, cursor, initial).await?;
    if prefix.is_some() {
        if delta.first()?.seq != cursor.checked_add(1)? {
            return None;
        }
    } else if let Some(cached) = cached_events_by_raw(host.events_cache(), id, fingerprint, tail_fp) {
        return Some(cached);
    }
    let earliest_seq = prefix
        .as_ref()
        .map(|p| p.earliest_seq)
        .unwrap_or_else(|| delta.first().map_or(1, |ev| ev.seq));
    let previous = prefix.as_ref().map(|p| p.events.as_ref());
    let events = images::EventBuffer::extend(host, previous, delta).await;
    Some(LoadedEvents::Fresh {
        session_id: id.to_owned(),
        earliest_seq,
        fingerprint,
        tail_fp,
        events: events.into(),
    })
}

pub(super) async fn load_older(host: &impl Host, id: &str, requested_before: u64) -> Option<u64> {
    let cached = {
        let guard = host.events_cache().entries();
        guard
            .iter()
            .find(|entry| entry.session_id == id)
            .map(|entry| (Arc::clone(&entry.events), entry.earliest_seq, entry.fingerprint))
    };
    let stored_floor = load_window_floor(host, id).await;
    let current_earliest = match (cached.as_ref().map(|c| c.1), stored_floor) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => requested_before,
    };
    if current_earliest <= 1 || current_earliest < requested_before {
        return None;
    }
    let sync = sync_state(host, id).await;
    if sync.head_seq > 0 && sync.floor_seq == current_earliest {
        let req = json!({
            "session_id": id,
            "before_seq": current_earliest,
            "target_visible": OLDER_TARGET_VISIBLE
        });
        let _ = host.call(services::RUNTIMES, "hydrate_before", req).await;
    }
    let (older, (bytes, hash)) =
        fetch_visible_window_before(host, id, current_earliest, OLDER_TARGET_VISIBLE).await?;
    if older.is_empty() || older.last().is_some_and(|ev| ev.seq >= current_earliest) {
        return None;
    }
    let new_earliest = older.first().map_or(1, |ev| ev.seq);
    save_window_floor(host, id, new_earliest).await;
    if let Some((existing, cached_earliest, fp)) = cached
        && cached_earliest == current_earliest
    {
        let next_fp = combine_fp(fp, bytes, hash);
        let merged = images::EventBuffer::prepend(host, older, &existing).await;
        replace_cached_events(host.events_cache(), id, new_earliest, next_fp, merged.into());
    }
    Some(new_earliest)
}

async fn sync_state(host: &impl Host, id: &str) -> SessionEventSync {
    let req = KvGetReq {
        namespace: SESSION_EVENT_SYNC_NAMESPACE.into(),
        key: id.into(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()
        .and_then(|r| r.value)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub(super) async fn load(
    host: &impl Host,
    id: Option<&str>,
) -> (LoadedEvents, Option<UiNode>, SessionEventSync) {
    let Some(id) = id else {
        return (LoadedEvents::Empty, None, Default::default());
    };
    let ((tail, desired_floor), sync) = super::join2(
        super::join2(tail(host, id), load_window_floor(host, id)),
        sync_state(host, id),
    )
    .await;
    let tail_fp = tail.as_ref().map(|tail| tail.fingerprint);
    if tail_fp.is_some()
        && let Some(cached) = cached_events(host.events_cache(), id, tail_fp)
    {
        if let Some(floor) = desired_floor
            && cached.earliest_older_seq().is_some_and(|cur| floor < cur)
            && let Some(expanded) = expand_cached_to_floor(host, id, floor, tail_fp).await
        {
            return (expanded, None, sync);
        }
        return (cached, None, sync);
    }
    let Some(loaded) = refresh(host, id, tail, desired_floor).await else {
        return (
            cached_events(host.events_cache(), id, None).unwrap_or(LoadedEvents::Empty),
            Some(notice(id)),
            sync,
        );
    };
    (loaded, None, sync)
}

pub(super) fn notice(id: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            padding_x: Some(20),
            padding_y: Some(10),
            ..NodeStyle::default()
        },
        vec![nodes::row(
            10,
            vec![
                nodes::text(
                    "Could not refresh conversation history.",
                    TextSize::Sm,
                    UiTone::Warning,
                ),
                Action::new("conv-retry-history", SERVICE, "retry_history")
                    .payload(json!({"session_id":id}))
                    .label("Retry")
                    .build(),
            ],
        )],
    )
}
