use super::replay::invalid;
use super::*;
use nacho_contracts::http::{
    SessionReplayBeforeReq, SessionReplayBeforeRes, SessionReplayReq, SessionReplayTailReq,
    SessionReplayTailRes,
};
use nacho_contracts::session::RemoteEventPage;

pub(super) async fn dispatch(
    client: &reqwest::Client,
    ctx: &Context,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    if method == "replay_tail" {
        let req: SessionReplayTailReq = input.parse_json()?;
        let replay = Replay {
            client,
            request: SessionReplayReq {
                session_id: root(req.root_session_id, &req.session_id),
                headers: req.headers,
                url: req.url,
            },
        };
        let bounds = Bounds {
            limit: req.limit.unwrap_or(64),
            bytes: req.max_bytes.unwrap_or(1048576).min(1048576),
        };
        return Payload::json(
            &replay
                .tail(ctx, &req.session_id, req.known_head, bounds)
                .await?,
        );
    }
    let req: SessionReplayBeforeReq = input.parse_json()?;
    let replay = Replay {
        client,
        request: SessionReplayReq {
            session_id: root(req.root_session_id, &req.session_id),
            headers: req.headers,
            url: req.url,
        },
    };
    let bounds = Bounds {
        limit: req.limit.unwrap_or(128),
        bytes: req.max_bytes.unwrap_or(524288),
    };
    Payload::json(
        &replay
            .before(ctx, &req.session_id, req.before_seq, bounds)
            .await?,
    )
}

fn root(root: String, sid: &str) -> String {
    if root.is_empty() { sid.into() } else { root }
}

#[derive(Clone, Copy)]
struct Bounds {
    limit: usize,
    bytes: usize,
}

fn valid(events: &[SessionEvent], sid: &str, before: u64) -> bool {
    !events.is_empty()
        && events
            .iter()
            .all(|e| e.session_id == sid && e.seq > 0 && e.seq < before)
        && events.windows(2).all(|p| p[0].seq + 1 == p[1].seq)
}

fn visible(events: &[SessionEvent]) -> u32 {
    events
        .iter()
        .filter(|e| {
            e.kind == "assistant_message"
                || (e.kind == "user_message"
                    && e.payload["internal"] != true
                    && e.payload["source"] != "delegated_wakeup")
        })
        .count() as u32
}

impl Replay<'_> {
    async fn window_page(
        &self,
        sid: &str,
        before: u64,
        bounds: Bounds,
    ) -> Result<RemoteEventPage, KernelError> {
        let req = &self.request;
        let mut url = reqwest::Url::parse(&req.url).map_err(|_| invalid("Invalid events URL"))?;
        url.query_pairs_mut()
            .append_pair("before_seq", &before.to_string())
            .append_pair("limit", &bounds.limit.to_string())
            .append_pair("max_bytes", &bounds.bytes.to_string());
        if sid != req.session_id {
            url.query_pairs_mut().append_pair("child", sid);
        }
        let response =
            LocalHttpPlugin::build_request(self.client, "GET", url.as_str(), &req.headers, None)?
                .timeout(Duration::from_secs(45))
                .send()
                .await
                .map_err(http_err)?
                .error_for_status()
                .map_err(http_err)?;
        let bytes = response.bytes().await.map_err(http_err)?;
        serde_json::from_slice(&bytes).map_err(|e| KernelError::Serialization(e.to_string()))
    }

    pub(super) async fn seed_gap(
        &self,
        ctx: &Context,
        sid: &str,
        head: u64,
    ) -> Result<u64, KernelError> {
        Ok(self
            .tail(
                ctx,
                sid,
                Some(head),
                Bounds {
                    limit: 64,
                    bytes: 1048576,
                },
            )
            .await?
            .cursor)
    }

    async fn tail(
        &self,
        ctx: &Context,
        sid: &str,
        head: Option<u64>,
        bounds: Bounds,
    ) -> Result<SessionReplayTailRes, KernelError> {
        let end = i64::MAX as u64;
        let page = self.window_page(sid, end, bounds).await?;
        let mut events = page.events;
        if !valid(&events, sid, end)
            || events
                .last()
                .is_none_or(|e| e.seq < head.unwrap_or_default())
        {
            return Ok(Default::default());
        }
        if page.has_more && visible(&events) == 0 && events[0].seq > 1 {
            let before = events[0].seq;
            let mut extra = self.window_page(sid, before, bounds).await?.events;
            if valid(&extra, sid, before) && extra.last().is_some_and(|e| e.seq + 1 == before) {
                extra.append(&mut events);
                events = extra;
            }
        }
        let input = json!({"session_id":sid,"source":self.request.url,"events":events,"expected_head":head});
        let out: Value = ctx
            .call_service(
                services::SESSION,
                "project_remote_tail",
                Payload::json(&input)?,
            )
            .await?
            .parse_json()?;
        Ok(SessionReplayTailRes {
            seeded: out["seeded"] == true,
            cursor: out["cursor"].as_u64().unwrap_or_default(),
            floor_seq: out["floor"].as_u64().unwrap_or_default(),
            events: events.len(),
        })
    }

    async fn before(
        &self,
        ctx: &Context,
        sid: &str,
        before: u64,
        bounds: Bounds,
    ) -> Result<SessionReplayBeforeRes, KernelError> {
        let events = self.window_page(sid, before, bounds).await?.events;
        if !valid(&events, sid, before) || events.last().is_none_or(|e| e.seq + 1 != before) {
            return Ok(SessionReplayBeforeRes {
                floor_seq: before,
                ..Default::default()
            });
        }
        let input =
            json!({"session_id":sid,"source":self.request.url,"events":events,"before_seq":before});
        let out: Value = ctx
            .call_service(
                services::SESSION,
                "project_remote_before",
                Payload::json(&input)?,
            )
            .await?
            .parse_json()?;
        Ok(SessionReplayBeforeRes {
            floor_seq: out["floor"].as_u64().unwrap_or(before),
            events: events.len(),
            visible: visible(&events),
        })
    }
}
