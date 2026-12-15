use super::*;
use futures_util::stream::{self, TryStreamExt};
use nacho_contracts::http::SessionReplayReq;
use nacho_contracts::session::{
    CreateChildSessionReq, GetSessionReq, GetSessionRes, RemoteEventBatchReq, RemoteEventPage,
    RemoteEventReq, SessionMeta,
};

const PAGE_SIZE: usize = 256;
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
        event: SessionEvent,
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
        let next = self.project(ctx, sid, Some(&event), live).await?;
        cursors.insert(sid.clone(), next);
        if next < event.seq {
            let (_, caught_up) = self.read_until(ctx, sid, Some(event.seq - 1)).await?;
            cursors.insert(sid.clone(), caught_up);
            let retry = self.project(ctx, sid, Some(&event), live).await?;
            cursors.insert(sid.clone(), retry);
            if retry < event.seq {
                return Err(invalid("Incomplete remote event gap"));
            }
        }
        Ok(true)
    }

    async fn project(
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

    async fn project_page(
        &self,
        ctx: &Context,
        sid: &str,
        cursor: u64,
        events: Vec<SessionEvent>,
    ) -> Result<u64, KernelError> {
        let (validated, page_error) = split_contiguous_events(sid, cursor, events);
        let committed = if validated.is_empty() {
            cursor
        } else if validated.len() == 1 {
            self.project_single(ctx, sid, &validated[0]).await?
        } else {
            self.project_batch(ctx, sid, cursor, validated).await?
        };
        if let Some(message) = page_error {
            return Err(invalid(message));
        }
        Ok(committed)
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
        let target_seq = validated.last().map_or(cursor, |ev| ev.seq);
        let has_user = validated.iter().any(|ev| ev.kind == "user_message");
        let req = RemoteEventBatchReq {
            source: self.request.url.clone(),
            session_id: sid.to_owned(),
            events: validated.clone(),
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
        loop {
            let remaining = through.map_or(u64::MAX, |end| end.saturating_sub(cursor));
            let limit = remaining.min(PAGE_SIZE as u64) as usize;
            if limit == 0 {
                return Ok((Vec::new(), cursor));
            }
            let page = self.page(sid, cursor, limit).await?;
            let count = page.events.len();
            let start = cursor;
            cursor = self.project_page(ctx, sid, cursor, page.events).await?;
            if through.is_none() && count < limit {
                return Ok((page.children, cursor));
            }
            if start == cursor {
                return Err(invalid("Remote log did not fill the sequence gap"));
            }
        }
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
            .append_pair("limit", &limit.to_string());
        if sid != req.session_id {
            url.query_pairs_mut().append_pair("child", sid);
        }
        let response = LocalHttpPlugin::build_request(self.client, "GET", url.as_str(), &req.headers, None)?
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(http_err)?
            .error_for_status()
            .map_err(http_err)?;
        let bytes = response.bytes().await.map_err(http_err)?;
        serde_json::from_slice(&bytes).map_err(|err| KernelError::Serialization(err.to_string()))
    }
}

fn invalid(message: &str) -> KernelError {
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
