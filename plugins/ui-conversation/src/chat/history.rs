use nacho_contracts::services;
use nacho_contracts::session::{GetEventsReq, GetEventsRes, SessionEvent};
use nacho_contracts::storage::LogTailReq;
use nacho_contracts::ui::{NodeStyle, TextSize, UiNode, UiTone};
use serde::Deserialize;

use super::{LoadedEvents, cached_events, cached_events_by_raw, events_cache, fnv1a_64, images};
use crate::host::Host;
use crate::manifest::SERVICE;
use crate::nodes::{self, Action};

const PAGE: usize = 16;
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
    let input = serde_json::to_vec(&req).ok()?;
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
    let events = serde_json::from_slice::<GetEventsRes>(&raw).ok()?.events;
    let mut previous = after_seq;
    for event in &events {
        if event.session_id != id || event.seq <= previous {
            return None;
        }
        previous = event.seq;
    }
    Some((events, (raw.len(), fnv1a_64(&raw))))
}

async fn read(
    host: &impl Host,
    id: &str,
    through: Option<u64>,
) -> Option<(Vec<SessionEvent>, Fingerprint)> {
    let mut events = Vec::new();
    let mut cursor = 0;
    let mut limit = PAGE;
    let mut fingerprint = (0usize, 0u64);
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
    }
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
    let Some((mut events, fingerprint)) = read(host, id, tail.map(|tail| tail.seq)).await else {
        return (
            cached_events(id, None).unwrap_or(LoadedEvents::Empty),
            Some(notice()),
        );
    };
    if let Some(cached) = cached_events_by_raw(id, fingerprint, tail_fp) {
        return (cached, None);
    }
    let previous = events_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|cached| cached.session_id == id)
        .map(|cached| cached.events.clone());
    images::restore(host, &mut events, previous.as_deref().unwrap_or_default()).await;
    let loaded = LoadedEvents::Fresh {
        session_id: id.to_owned(),
        fingerprint,
        tail_fp,
        events: events.into(),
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
