use std::sync::Arc;

use nacho_contracts::services;
use nacho_contracts::session::{GetEventsReq, GetEventsRes, SessionEvent};
use nacho_contracts::storage::{LogTailQuery, LogTailReq};
use nacho_contracts::ui::{NodeStyle, TextSize, UiNode, UiTone};
use serde::Deserialize;

use super::{LoadedEvents, cached_events, cached_events_by_raw, events_cache, fnv1a_64, images};
use crate::host::Host;
use crate::manifest::SERVICE;
use crate::nodes::{self, Action};

const PAGE: usize = 16;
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
    let raw = host
        .call_bytes(services::SESSION, "get_events", input)
        .await
        .ok()?;
    let mut events = serde_json::from_slice::<GetEventsRes>(&raw).ok()?.events;
    let mut previous = after_seq;
    for event in &mut events {
        if event.session_id != id || event.seq <= previous {
            return None;
        }
        previous = event.seq;
        crate::events::tool_images::compact(event);
    }
    Some((events, (raw.len(), fnv1a_64(&raw))))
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
    seq: u64,
    fingerprint: Fingerprint,
}

fn prefix(id: &str, through: Option<u64>) -> Option<Prefix> {
    let guard = events_cache().lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.as_ref()?;
    let seq = cache.events.last()?.seq;
    if cache.session_id != id || cache.tail_fp.is_none() || through? <= seq {
        return None;
    }
    Some(Prefix {
        events: Arc::clone(&cache.events),
        seq,
        fingerprint: cache.fingerprint,
    })
}

async fn refresh(host: &impl Host, id: &str, tail: Option<Tail>) -> Option<LoadedEvents> {
    let through = tail.as_ref().map(|t| t.seq);
    let tail_fp = tail.map(|t| t.fingerprint);
    let prefix = prefix(id, through);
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
    let previous = prefix.as_ref().map(|p| p.events.as_ref());
    let events = images::EventBuffer::extend(host, previous, delta).await;
    Some(LoadedEvents::Fresh {
        session_id: id.to_owned(),
        fingerprint,
        tail_fp,
        events: events.into(),
    })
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
