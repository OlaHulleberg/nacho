use super::*;
use tokio::time::timeout;

pub(super) struct Events {
    ctx: Context,
    topic: String,
    key: String,
    generation: u64,
}

impl Events {
    pub(super) fn new(ctx: Context, id: &WatchId, generation: u64) -> Self {
        Self {
            ctx,
            topic: format!("{}{}", topics::HTTP_WATCH_PREFIX, id.0),
            key: id.1.clone(),
            generation,
        }
    }

    pub(super) async fn emit(&self, kind: &str, mut fields: Value) {
        fields["key"] = json!(self.key);
        fields["generation"] = json!(self.generation);
        fields["kind"] = json!(kind);
        if let Ok(payload) = Payload::json(&fields) {
            let _ = self.ctx.emit(&self.topic, payload).await;
        }
    }

    pub(super) async fn run(
        &self,
        client: &reqwest::Client,
        req: &HttpWatchReq,
        outbound: mpsc::Receiver<Message>,
    ) -> Value {
        let result = match req.transport {
            HttpWatchTransport::Websocket => websocket::run(self, req, outbound).await,
            HttpWatchTransport::Sse => self.sse(client, req).await,
        };
        result.unwrap_or_else(|err| json!({"error":err.to_string()}))
    }

    async fn sse(
        &self,
        client: &reqwest::Client,
        req: &HttpWatchReq,
    ) -> Result<Value, KernelError> {
        let replay = Replay::for_watch(client, req)
            .ok_or_else(|| KernelError::plugin("watch", "Invalid turn stream URL"))?;
        let request = LocalHttpPlugin::build_request(client, "GET", &req.url, &req.headers, None)?;
        let response = timeout(TURN_STREAM_HEADER_TIMEOUT, request.send())
            .await
            .map_err(header_err)?
            .map_err(|err| http_err(err.without_url()))?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            return Ok(json!({"status":status, "error":format!("HTTP {status}")}));
        }
        self.emit("open", json!({"status":status})).await;
        let spec = StreamSpec {
            session_id: req.session_id.as_deref().unwrap_or_default(),
            protocol: "nacho-turn",
            extractor: None,
            replay: Some(replay),
            passive: true,
        };
        let tracker = stream_body(response, Some(self.ctx.clone()), &spec).await?;
        let mut close = json!({"status":status});
        if let Some((terminal, message)) = tracker.terminal {
            close["terminal"] = json!(terminal);
            if tracker.caught_up {
                close["caught_up"] = json!(true);
            }
            if let Some(message) = message {
                close["error"] = json!(message);
            }
        }
        Ok(close)
    }
}
