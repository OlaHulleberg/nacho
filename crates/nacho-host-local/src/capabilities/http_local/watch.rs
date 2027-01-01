use super::*;
use crate::capabilities::kernel_control::PluginStage;
use nacho_contracts::http::{
    HttpStreamStateReq, HttpStreamStateRes, HttpUnwatchReq, HttpWatchRes, HttpWatchSendReq,
    HttpWatchSendRes, HttpWatchTransport,
};
use nacho_kernel::dispatch::staging_context;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{MutexGuard, PoisonError};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

mod transport;
mod websocket;

type WatchId = (String, String);
type Active = HashMap<WatchId, ActiveWatch>;
type Streams = Arc<Mutex<HashMap<String, usize>>>;

#[derive(Default)]
pub(super) struct Watches {
    active: Arc<Mutex<Active>>,
    generation: AtomicU64,
}

struct ActiveWatch {
    outbound: Option<mpsc::Sender<Message>>,
    session: Option<String>,
    generation: u64,
    cancel: oneshot::Sender<&'static str>,
    stopped: oneshot::Receiver<()>,
}

struct Spec {
    generation: u64,
    req: HttpWatchReq,
}

impl Spec {
    fn session(&self) -> Option<&str> {
        match self.req.transport {
            HttpWatchTransport::Websocket => None,
            HttpWatchTransport::Sse => self.req.session_id.as_deref(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub(crate) struct WatchStage(Mutex<HashMap<WatchId, Spec>>);

impl WatchStage {
    pub(crate) fn publish(&self, http: &LocalHttpPlugin, owners: &BTreeSet<String>) {
        let streams = lock(&http.active_turn_streams);
        let mut active = lock(&http.watches.active);
        active.retain(|(owner, _), _| !owners.contains(owner));
        let Some(ctx) = http.context() else { return };
        for (id, spec) in lock(&self.0).drain() {
            if spec.session().is_some_and(|sid| streams.contains_key(sid)) {
                continue;
            }
            http.arm(&mut active, id, spec, ctx.clone());
        }
    }
}

impl Watches {
    pub(super) fn cancel_owner(&self, owner: &str) {
        lock(&self.active).retain(|(id, _), _| id != owner);
    }

    pub(super) fn cancel_all(&self) {
        lock(&self.active).clear();
    }
}

pub(super) struct TurnWriter {
    streams: Streams,
    session: String,
}

impl Drop for TurnWriter {
    fn drop(&mut self) {
        let mut streams = lock(&self.streams);
        if let Some(count) = streams.get_mut(&self.session) {
            *count -= 1;
            if *count == 0 {
                streams.remove(&self.session);
            }
        }
    }
}

fn supersede(active: &mut Active, session: &str) -> Vec<oneshot::Receiver<()>> {
    active
        .extract_if(|_, watch| watch.session.as_deref() == Some(session))
        .map(|(_, watch)| {
            let _ = watch.cancel.send("superseded");
            watch.stopped
        })
        .collect()
}

fn watch_id(caller: &Caller, key: &str) -> Result<WatchId, KernelError> {
    let owner = caller
        .plugin_id()
        .ok_or_else(|| KernelError::plugin("watch", "Plugin caller required"))?;
    if key.trim().is_empty() {
        return Err(KernelError::plugin("watch", "Missing key"));
    }
    Ok((owner.to_owned(), key.to_owned()))
}

impl LocalHttpPlugin {
    pub(super) async fn begin_turn_stream(
        &self,
        req: &HttpStreamReq,
    ) -> Result<Option<TurnWriter>, KernelError> {
        if req.protocol != "nacho-turn" {
            return Ok(None);
        }
        if staging_context::<PluginStage>().is_some() {
            return Err(KernelError::plugin(
                "staging",
                "Cannot start a turn during staging",
            ));
        }
        let writer = TurnWriter {
            streams: self.active_turn_streams.clone(),
            session: req.session_id.clone(),
        };
        let stopped = {
            let mut streams = lock(&writer.streams);
            *streams.entry(writer.session.clone()).or_default() += 1;
            supersede(&mut lock(&self.watches.active), &writer.session)
        };
        for done in stopped {
            let _ = done.await;
        }
        Ok(Some(writer))
    }

    pub(super) fn watch(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: HttpWatchReq = input.parse_json()?;
        let id = watch_id(caller, &req.key)?;
        let streams = lock(&self.active_turn_streams);
        if req.transport == HttpWatchTransport::Sse {
            let session = req.session_id.as_deref().unwrap_or_default();
            if req.protocol.as_deref() != Some("nacho-turn") || session.trim().is_empty() {
                return Err(KernelError::plugin(
                    "watch",
                    "Expected nacho-turn and session_id",
                ));
            }
            if streams.contains_key(session) {
                return Payload::json(&HttpWatchRes {
                    generation: 0,
                    active_writer: true,
                });
            }
        }
        let generation = self.watches.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let spec = Spec { req, generation };
        if let Some(stage) = staging_context::<PluginStage>() {
            let mut pending = lock(&stage.watches.0);
            if let Some(session) = spec.session() {
                pending.retain(|_, other| other.session() != Some(session));
            }
            pending.insert(id, spec);
        } else {
            let mut active = lock(&self.watches.active);
            let ctx = self
                .context()
                .ok_or_else(|| KernelError::plugin("watch", "Not mounted"))?;
            self.arm(&mut active, id, spec, ctx);
        }
        Payload::json(&HttpWatchRes {
            generation,
            active_writer: false,
        })
    }

    pub(super) fn watch_send(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: HttpWatchSendReq = input.parse_json()?;
        let id = watch_id(caller, &req.key)?;
        if staging_context::<PluginStage>().is_some() {
            return Err(KernelError::plugin("staging", "Cannot send during staging"));
        }
        let message = match req.encoding.as_deref() {
            None | Some("utf8" | "utf-8" | "text") => Message::Text(req.data.into()),
            Some("base64") => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(req.data)
                    .map_err(|_| KernelError::plugin("watch_send", "Invalid base64"))?;
                Message::Binary(bytes.into())
            }
            _ => return Err(KernelError::plugin("watch_send", "Unsupported encoding")),
        };
        let active = lock(&self.watches.active);
        let watch = active
            .get(&id)
            .ok_or_else(|| KernelError::plugin("watch_send", "No active watch"))?;
        if req.generation.is_some_and(|g| g != watch.generation) {
            return Err(KernelError::plugin("watch_send", "Stale generation"));
        }
        let sender = watch
            .outbound
            .as_ref()
            .ok_or_else(|| KernelError::plugin("watch_send", "WebSocket required"))?;
        sender
            .try_send(message)
            .map_err(|err| KernelError::plugin("watch_send", err.to_string()))?;
        Payload::json(&HttpWatchSendRes { sent: true })
    }

    fn arm(&self, active: &mut Active, id: WatchId, spec: Spec, ctx: Context) {
        let client = self.client.clone();
        let gate = self.gate.clone();
        let session = spec.session().map(str::to_owned);
        let previous = session
            .as_deref()
            .map(|sid| supersede(active, sid))
            .unwrap_or_default();
        let generation = spec.generation;
        let (cancel, cancelled) = oneshot::channel();
        let (sender, outbound) = mpsc::channel(64);
        let websocket = spec.req.transport == HttpWatchTransport::Websocket;
        let (stop, stopped) = oneshot::channel();
        if let Some(old) = active.insert(
            id.clone(),
            ActiveWatch {
                outbound: websocket.then_some(sender),
                session,
                generation,
                cancel,
                stopped,
            },
        ) {
            let _ = old.cancel.send("superseded");
        }
        let active = Arc::downgrade(&self.watches.active);
        tokio::spawn(async move {
            let events = transport::Events::new(ctx, &id, generation);
            let run = async {
                for done in previous {
                    let _ = done.await;
                }
                gate.wait().await;
                match client.get_or_init(Self::build_client) {
                    Ok(client) => events.run(client, &spec.req, outbound).await,
                    Err(error) => json!({"reason":"error","error":error}),
                }
            };
            let close = tokio::select! {
                biased;
                reason = cancelled => match reason {
                    Ok(reason) => json!({"reason":reason}),
                    Err(_) => return,
                },
                close = run => close,
            };
            drop(stop);
            if let Some(active) = active.upgrade() {
                lock(&active)
                    .extract_if(|key, entry| key == &id && entry.generation == generation)
                    .next();
            }
            events.emit("closed", close).await;
        });
    }

    pub(super) fn unwatch(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: HttpUnwatchReq = input.parse_json()?;
        let id = watch_id(caller, &req.key)?;
        let matches = |generation| req.generation.is_none_or(|g| g == generation);
        let cancelled = if let Some(stage) = staging_context::<PluginStage>() {
            let mut pending = lock(&stage.watches.0);
            pending.get(&id).is_some_and(|s| matches(s.generation)) && pending.remove(&id).is_some()
        } else {
            let mut active = lock(&self.watches.active);
            if active.get(&id).is_some_and(|s| matches(s.generation))
                && let Some(watch) = active.remove(&id)
            {
                let _ = watch.cancel.send("unwatched");
                true
            } else {
                false
            }
        };
        Payload::json(&json!({"cancelled":cancelled}))
    }

    pub(super) fn stream_state(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: HttpStreamStateReq = input.parse_json()?;
        let streams = lock(&self.active_turn_streams);
        let active_watch = lock(&self.watches.active)
            .values()
            .any(|watch| watch.session.as_ref() == Some(&req.session_id));
        Payload::json(&HttpStreamStateRes {
            active_stream: streams.contains_key(&req.session_id),
            active_watch,
        })
    }
}

#[cfg(test)]
mod tests;
