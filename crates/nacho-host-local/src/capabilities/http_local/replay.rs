use super::*;
use futures_util::stream::{self, TryStreamExt};
use nacho_contracts::http::SessionReplayReq;
use nacho_contracts::session::{
    CreateChildSessionReq, GetSessionReq, GetSessionRes, RemoteEventPage, RemoteEventReq,
    SessionMeta,
};
use serde::Serialize;

const PAGE_SIZE: usize = 256;
const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PROJECT_BATCH_BYTES: usize = 4 * 1024 * 1024;
const PAGE_TIMEOUT_SECS: u64 = 45;
const CHILD_REPLAY_CONCURRENCY: usize = 4;

pub(super) struct Replay<'a> {
    pub client: &'a reqwest::Client,
    pub request: SessionReplayReq,
}

impl<'a> Replay<'a> {
    pub fn for_stream(client: &'a reqwest::Client, req: &HttpStreamReq) -> Option<Self> {
        if req.protocol != "nacho-turn" {
            return None;
        }
        Self::from_stream_url(client, &req.session_id, &req.url, &req.headers)
    }

    pub fn for_watch(client: &'a reqwest::Client, req: &HttpWatchReq) -> Option<Self> {
        Self::from_stream_url(client, req.session_id.as_deref()?, &req.url, &req.headers)
    }

    fn from_stream_url(
        client: &'a reqwest::Client,
        session_id: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
    ) -> Option<Self> {
        let mut url = reqwest::Url::parse(url).ok()?;
        url.set_query(None);
        url.set_fragment(None);
        let (base, _) = url.path().strip_suffix("/stream")?.rsplit_once('/')?;
        url.set_path(&format!("{base}/events"));
        Some(Self {
            client,
            request: SessionReplayReq {
                session_id: session_id.to_owned(),
                url: url.into(),
                headers: headers.clone(),
            },
        })
    }

    pub async fn catch_up(&self, ctx: &Context) -> Result<(), KernelError> {
        let root = &self.request.session_id;
        let (children, _) = self.read_until(ctx, root, None).await?;
        for child in &children {
            if child.id == *root || !child.is_subagent() {
                return Err(invalid("Unexpected child session"));
            }
            ensure_child(ctx, child).await?;
        }
        stream::iter(children)
            .map(|child| async move {
                let _ = self.read_until(ctx, &child.id, None).await?;
                Ok::<(), KernelError>(())
            })
            .buffer_unordered(CHILD_REPLAY_CONCURRENCY)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(())
    }

    pub async fn live(
        &self,
        ctx: &Context,
        cursors: &mut BTreeMap<String, u64>,
        event: &SessionEvent,
        live: bool,
    ) -> Result<bool, KernelError> {
        let sid = &event.session_id;
        let cursor = match cursors.get(sid).copied() {
            Some(known) => known,
            None => {
                let loaded = self.project(ctx, sid, None, false).await?;
                cursors.insert(sid.clone(), loaded);
                loaded
            }
        };
        let cursor = if cursor == 0 && event.seq > 64 {
            let next = self.seed_gap(ctx, sid, event.seq - 1).await?;
            cursors.insert(sid.clone(), next);
            next
        } else {
            cursor
        };
        if cursor >= event.seq {
            return Ok(false);
        }
        if event.seq > cursor + 1 {
            let (_, caught_up) = self.read_until(ctx, sid, Some(event.seq - 1)).await?;
            cursors.insert(sid.clone(), caught_up);
            if caught_up >= event.seq {
                return Ok(false);
            }
        }
        let next = self.project(ctx, sid, Some(event), live).await?;
        cursors.insert(sid.clone(), next);
        if next < event.seq {
            let (_, caught_up) = self.read_until(ctx, sid, Some(event.seq - 1)).await?;
            cursors.insert(sid.clone(), caught_up);
            let retry = self.project(ctx, sid, Some(event), live).await?;
            cursors.insert(sid.clone(), retry);
            if retry < event.seq {
                return Err(invalid("Incomplete remote event gap"));
            }
        }
        Ok(true)
    }

    pub(super) async fn project(
        &self,
        ctx: &Context,
        sid: &str,
        event: Option<&SessionEvent>,
        live: bool,
    ) -> Result<u64, KernelError> {
        let request = RemoteEventReq {
            live,
            source: self.request.url.clone(),
            session_id: sid.to_owned(),
            event: event.cloned(),
        };
        let cursor: u64 = ctx.call_service(
            services::SESSION,
            "project_remote",
            Payload::json(&request)?,
        )
        .await?
        .parse_json()?;
        if event.is_some_and(|ev| ev.kind == "user_message" && cursor >= ev.seq) {
            let request = KvDeleteReq {
                namespace: "loop_pending_user".to_owned(),
                key: sid.to_owned(),
            };
            let _ = ctx.call_service(services::STORAGE, "kv_delete", Payload::json(&request)?).await;
        }
        Ok(cursor)
    }

    async fn project_validated(
        &self,
        ctx: &Context,
        sid: &str,
        mut cursor: u64,
        validated: Vec<SessionEvent>,
    ) -> Result<u64, KernelError> {
        for chunk in chunk_events_by_bytes(validated, MAX_PROJECT_BATCH_BYTES) {
            cursor = if chunk.len() == 1 {
                self.project_single(ctx, sid, &chunk[0]).await?
            } else {
                self.project_batch(ctx, sid, cursor, chunk).await?
            };
        }
        Ok(cursor)
    }

    async fn project_single(
        &self,
        ctx: &Context,
        sid: &str,
        event: &SessionEvent,
    ) -> Result<u64, KernelError> {
        let next = self.project(ctx, sid, Some(event), false).await?;
        if next < event.seq {
            return Err(invalid("Remote event was not committed"));
        }
        Ok(next)
    }

    async fn project_batch(
        &self,
        ctx: &Context,
        sid: &str,
        cursor: u64,
        validated: Vec<SessionEvent>,
    ) -> Result<u64, KernelError> {
        #[derive(Serialize)]
        struct BorrowedBatch<'a> {
            source: &'a str,
            session_id: &'a str,
            events: &'a [SessionEvent],
        }
        let target_seq = validated.last().map_or(cursor, |ev| ev.seq);
        let has_user = validated.iter().any(|ev| ev.kind == "user_message");
        let req = BorrowedBatch {
            source: &self.request.url,
            session_id: sid,
            events: &validated,
        };
        match ctx
            .call_service(
                services::SESSION,
                "project_remote_batch",
                Payload::json(&req)?,
            )
            .await
        {
            Ok(out) => {
                let next: u64 = out.parse_json()?;
                if next < target_seq {
                    return self.project_each(ctx, sid, next, validated).await;
                }
                if has_user {
                    clear_pending_user(ctx, sid).await;
                }
                Ok(next)
            }
            Err(KernelError::Plugin { code, .. }) if code == "unknown_method" => {
                self.project_each(ctx, sid, cursor, validated).await
            }
            Err(err) => Err(err),
        }
    }

    async fn project_each(
        &self,
        ctx: &Context,
        sid: &str,
        mut cursor: u64,
        events: Vec<SessionEvent>,
    ) -> Result<u64, KernelError> {
        for event in events {
            if event.seq <= cursor {
                continue;
            }
            cursor = self.project(ctx, sid, Some(&event), false).await?;
            if cursor < event.seq {
                return Err(invalid("Remote event was not committed"));
            }
        }
        Ok(cursor)
    }

    pub(super) async fn read_until(
        &self,
        ctx: &Context,
        sid: &str,
        through: Option<u64>,
    ) -> Result<(Vec<SessionMeta>, u64), KernelError> {
        let mut cursor = self.project(ctx, sid, None, false).await?;
        let mut page_limit = PAGE_SIZE;
        let mut prefetched: Option<PrefetchedPage> = None;
        loop {
            let limit = page_request_limit(cursor, through, page_limit);
            if limit == 0 {
                return Ok((Vec::new(), cursor));
            }
            let page = match self.next_page(sid, cursor, limit, &mut prefetched).await {
                Ok(page) => page,
                Err(KernelError::Plugin { code, .. }) if code == "http_timeout" && limit > 1 => {
                    page_limit = (limit / 4).max(1);
                    continue;
                }
                Err(err) => return Err(err),
            };
            let count = page.events.len();
            let has_more = page.has_more;
            let (validated, page_error) = split_contiguous_events(sid, cursor, page.events);
            let next_cursor = validated.last().map_or(cursor, |ev| ev.seq);
            let next_limit = if page_error.is_none()
                && next_cursor > cursor
                && (has_more || count == limit)
            {
                page_request_limit(next_cursor, through, page_limit)
            } else {
                0
            };
            let start = cursor;
            cursor = self
                .project_and_prefetch(
                    ctx,
                    sid,
                    validated,
                    PrefetchStep {
                        cursor,
                        next_cursor,
                        next_limit,
                        slot: &mut prefetched,
                    },
                )
                .await?;
            if let Some(message) = page_error {
                return Err(invalid(message));
            }
            if through.is_none() && !has_more && count < limit {
                return Ok((page.children, cursor));
            }
            if start == cursor {
                if through.is_none() && count == 0 {
                    return Ok((page.children, cursor));
                }
                return Err(invalid("Remote log did not fill the sequence gap"));
            }
        }
    }

    async fn next_page(
        &self,
        sid: &str,
        cursor: u64,
        limit: usize,
        prefetched: &mut Option<PrefetchedPage>,
    ) -> Result<RemoteEventPage, KernelError> {
        if let Some(cached) = prefetched.take()
            && cached.after_seq == cursor
            && cached.limit == limit
        {
            return cached.result;
        }
        self.page(sid, cursor, limit).await
    }

    async fn project_and_prefetch(
        &self,
        ctx: &Context,
        sid: &str,
        validated: Vec<SessionEvent>,
        step: PrefetchStep<'_>,
    ) -> Result<u64, KernelError> {
        if step.next_limit == 0 {
            return self
                .project_validated(ctx, sid, step.cursor, validated)
                .await;
        }
        let (projected, next_result) = tokio::join!(
            self.project_validated(ctx, sid, step.cursor, validated),
            self.page(sid, step.next_cursor, step.next_limit),
        );
        let committed = projected?;
        if committed == step.next_cursor {
            *step.slot = Some(PrefetchedPage {
                after_seq: step.next_cursor,
                limit: step.next_limit,
                result: next_result,
            });
        }
        Ok(committed)
    }

    async fn page(
        &self,
        sid: &str,
        cursor: u64,
        limit: usize,
    ) -> Result<RemoteEventPage, KernelError> {
        let req = &self.request;
        let mut url = reqwest::Url::parse(&req.url).map_err(|_| invalid("Invalid events URL"))?;
        url.query_pairs_mut()
            .append_pair("after_seq", &cursor.to_string())
            .append_pair("limit", &limit.to_string())
            .append_pair("max_bytes", &MAX_PAGE_BYTES.to_string());
        if sid != req.session_id {
            url.query_pairs_mut().append_pair("child", sid);
        }
        let response = LocalHttpPlugin::build_request(self.client, "GET", url.as_str(), &req.headers, None)?
            .timeout(Duration::from_secs(PAGE_TIMEOUT_SECS))
            .send()
            .await
            .map_err(http_err)?
            .error_for_status()
            .map_err(http_err)?;
        let bytes = response.bytes().await.map_err(http_err)?;
        serde_json::from_slice(&bytes).map_err(|err| KernelError::Serialization(err.to_string()))
    }
}

struct PrefetchStep<'a> {
    cursor: u64,
    next_cursor: u64,
    next_limit: usize,
    slot: &'a mut Option<PrefetchedPage>,
}

struct PrefetchedPage {
    after_seq: u64,
    limit: usize,
    result: Result<RemoteEventPage, KernelError>,
}

fn page_request_limit(cursor: u64, through: Option<u64>, page_limit: usize) -> usize {
    let remaining = through.map_or(u64::MAX, |end| end.saturating_sub(cursor));
    remaining.min(page_limit as u64) as usize
}

fn estimate_value_bytes(value: &Value) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(flag) => if *flag { 4 } else { 5 },
        Value::Number(_) => 16,
        Value::String(text) => text.len().saturating_add(2),
        Value::Array(items) => items.iter().fold(2usize, |acc, item| {
            acc.saturating_add(estimate_value_bytes(item).saturating_add(1))
        }),
        Value::Object(map) => map.iter().fold(2usize, |acc, (key, val)| {
            acc.saturating_add(key.len().saturating_add(4))
                .saturating_add(estimate_value_bytes(val))
        }),
    }
}

fn estimate_event_bytes(event: &SessionEvent) -> usize {
    64usize
        .saturating_add(event.session_id.len())
        .saturating_add(event.kind.len())
        .saturating_add(estimate_value_bytes(&event.payload))
}

fn chunk_events_by_bytes(events: Vec<SessionEvent>, max_bytes: usize) -> Vec<Vec<SessionEvent>> {
    let mut batches = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0usize;
    for event in events {
        let size = estimate_event_bytes(&event);
        if !current.is_empty() && current_bytes.saturating_add(size) > max_bytes {
            batches.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current_bytes = current_bytes.saturating_add(size);
        current.push(event);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

pub(super) fn invalid(message: &str) -> KernelError {
    KernelError::plugin("session_replay", message)
}

fn split_contiguous_events(
    sid: &str,
    cursor: u64,
    events: Vec<SessionEvent>,
) -> (Vec<SessionEvent>, Option<&'static str>) {
    let mut expected = cursor;
    let mut out = Vec::with_capacity(events.len());
    for event in events {
        if event.session_id != sid {
            return (out, Some("Mismatched event stream"));
        }
        if event.seq <= expected {
            continue;
        }
        if event.seq != expected + 1 {
            return (out, Some("Gap in ordered remote log"));
        }
        expected = event.seq;
        out.push(event);
    }
    (out, None)
}

async fn clear_pending_user(ctx: &Context, sid: &str) {
    let request = KvDeleteReq {
        namespace: "loop_pending_user".to_owned(),
        key: sid.to_owned(),
    };
    if let Ok(payload) = Payload::json(&request) {
        let _ = ctx.call_service(services::STORAGE, "kv_delete", payload).await;
    }
}

async fn ensure_child(ctx: &Context, child: &SessionMeta) -> Result<(), KernelError> {
    let req = GetSessionReq {
        id: child.id.clone(),
    };
    let res: GetSessionRes = ctx
        .call_service(services::SESSION, "get_session", Payload::json(&req)?)
        .await?
        .parse_json()?;
    if res.session.is_none() {
        let create = CreateChildSessionReq {
            zone_id: None,
            id: child.id.clone(),
            title: child.title.clone(),
            parent_session_id: child
                .parent_session_id
                .clone()
                .ok_or_else(|| invalid("Missing parent"))?,
        };
        ctx.call_service(
            services::SESSION,
            "create_child_session",
            Payload::json(&create)?,
        )
        .await?;
    }
    Ok(())
}
