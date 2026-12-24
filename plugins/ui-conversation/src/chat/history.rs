use std::sync::Arc;

use nacho_contracts::services;
use nacho_contracts::session::{GetEventsQuery, GetEventsReq, GetEventsRes, SessionEvent};
use nacho_contracts::storage::{LogTailQuery, LogTailReq};
use nacho_contracts::ui::{NodeStyle, TextSize, UiNode, UiTone};
use serde::Deserialize;

use super::{
    LoadedEvents, cached_events, cached_events_by_raw, events_cache, fnv1a_64, images,
    replace_cached_events,
};
use crate::host::Host;
use crate::manifest::SERVICE;
use crate::nodes::{self, Action};

const PAGE: usize = 16;
const INITIAL_TAIL_EVENTS: usize = 64;
const OLDER_PAGE_EVENTS: usize = 64;
const MAX_TURN_SNAP_EXTRA: usize = 128;
const REGROW_THRESHOLD_BYTES: usize = 1024 * 1024;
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

async fn snap_to_turn_start(
    host: &impl Host,
    id: &str,
    mut events: Vec<SessionEvent>,
    mut fingerprint: Fingerprint,
) -> (Vec<SessionEvent>, Fingerprint) {
    let mut extra = 0usize;
    while extra < MAX_TURN_SNAP_EXTRA {
        let Some(first) = events.first() else {
            break;
        };
        if first.seq <= 1 || first.kind == "user_message" {
            break;
        }
        let before_seq = first.seq;
        let Some((mut older, (bytes, hash))) =
            fetch_before_adaptive(host, id, before_seq, OLDER_PAGE_EVENTS).await
        else {
            break;
        };
        if older.is_empty() || older.last().is_some_and(|ev| ev.seq >= before_seq) {
            break;
        }
        extra = extra.saturating_add(older.len());
        fingerprint.0 = fingerprint.0.saturating_add(bytes);
        fingerprint.1 = fingerprint.1.rotate_left(7) ^ hash;
        older.extend(events);
        events = older;
    }
    (events, fingerprint)
}

async fn read_tail_window(
    host: &impl Host,
    id: &str,
    tail_seq: u64,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let (batch, (bytes, hash)) =
        fetch_before_adaptive(host, id, tail_seq.saturating_add(1), INITIAL_TAIL_EVENTS).await?;
    if batch.last().map(|ev| ev.seq) != Some(tail_seq) {
        return None;
    }
    Some(snap_to_turn_start(host, id, batch, (bytes, hash)).await)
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
        fingerprint.0 = fingerprint.0.saturating_add(bytes);
        fingerprint.1 = fingerprint.1.rotate_left(7) ^ hash;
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

fn prefix(id: &str, through: Option<u64>) -> Option<Prefix> {
    let guard = events_cache().lock().unwrap_or_else(|e| e.into_inner());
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

async fn refresh(host: &impl Host, id: &str, tail: Option<Tail>) -> Option<LoadedEvents> {
    let through = tail.as_ref().map(|t| t.seq);
    let tail_fp = tail.map(|t| t.fingerprint);
    let prefix = prefix(id, through);
    if prefix.is_none()
        && let Some(tail_seq) = through.filter(|&seq| seq > INITIAL_TAIL_EVENTS as u64)
        && let Some((window, fingerprint)) = read_tail_window(host, id, tail_seq).await
    {
        let earliest_seq = window.first().map_or(1, |ev| ev.seq);
        let events = images::EventBuffer::extend(host, None, window).await;
        return Some(LoadedEvents::Fresh {
            session_id: id.to_owned(),
            earliest_seq,
            fingerprint,
            tail_fp,
            events: events.into(),
        });
    }
    let (cursor, initial) = prefix
        .as_ref()
        .map_or((0, (0, 0)), |p| (p.seq, p.fingerprint));
    let (delta, fingerprint) = read(host, id, through, cursor, initial).await?;
    if prefix.is_some() {
        if delta.first()?.seq != cursor.checked_add(1)? {
            return None;
        }
    } else if let Some(cached) = cached_events_by_raw(id, fingerprint, tail_fp) {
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
    let (existing, earliest_seq, fingerprint) = {
        let guard = events_cache().lock().unwrap_or_else(|e| e.into_inner());
        let cached = guard.iter().find(|entry| entry.session_id == id)?;
        if cached.earliest_seq <= 1 || cached.earliest_seq < requested_before {
            return None;
        }
        (
            Arc::clone(&cached.events),
            cached.earliest_seq,
            cached.fingerprint,
        )
    };
    let (batch, (bytes, hash)) =
        fetch_before_adaptive(host, id, earliest_seq, OLDER_PAGE_EVENTS).await?;
    if batch.is_empty() || batch.last().is_some_and(|ev| ev.seq >= earliest_seq) {
        return None;
    }
    let combined_fp = (
        fingerprint.0.saturating_add(bytes),
        fingerprint.1.rotate_left(7) ^ hash,
    );
    let (older, next_fp) = snap_to_turn_start(host, id, batch, combined_fp).await;
    let new_earliest = older.first().map_or(1, |ev| ev.seq);
    let merged = images::EventBuffer::prepend(host, older, &existing).await;
    replace_cached_events(id, new_earliest, next_fp, merged.into());
    Some(new_earliest)
}

pub(super) async fn load(host: &impl Host, id: Option<&str>) -> (LoadedEvents, Option<UiNode>) {
    let Some(id) = id else {
        return (LoadedEvents::Empty, None);
    };
    let tail = tail(host, id).await;
    let tail_fp = tail.as_ref().map(|tail| tail.fingerprint);
    if tail_fp.is_some()
        && let Some(cached) = cached_events(id, tail_fp)
    {
        return (cached, None);
    }
    let Some(loaded) = refresh(host, id, tail).await else {
        return (
            cached_events(id, None).unwrap_or(LoadedEvents::Empty),
            Some(notice()),
        );
    };
    (loaded, None)
}

fn notice() -> UiNode {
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
                    .label("Retry")
                    .build(),
            ],
        )],
    )
}
