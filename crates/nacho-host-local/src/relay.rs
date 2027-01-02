use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::capabilities::kernel_control::sha256_hex;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use nacho_contracts::plugin_abi::{PluginCallReq, PluginRecord, PluginScope};
use nacho_contracts::relay::{RelayError, RelayFrame};
use nacho_kernel::{Kernel, KernelError, Payload};
use reqwest::{
    Url,
    header::{AUTHORIZATION, HeaderValue},
};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::WasmtimeLoader;
use crate::capabilities::{KernelControlPlugin, LocalHttpPlugin, LocalTimerPlugin};

mod bridge;
mod cli;
use bridge::{Outbound, RelayBridgePlugin, Reply};
pub use cli::{is_headless_invocation, run_cli};
#[cfg(test)]
mod tests;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
const TIMEOUT: Duration = Duration::from_secs(30);

fn relay_error(error: impl std::fmt::Display) -> KernelError {
    KernelError::plugin("relay", error.to_string())
}

pub async fn boot_headless_kernel(db: Option<&Path>) -> Result<Kernel, KernelError> {
    boot(db, Arc::new(RelayBridgePlugin::new())).await
}

async fn boot(db: Option<&Path>, bridge: Arc<RelayBridgePlugin>) -> Result<Kernel, KernelError> {
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader.clone());
    let storage = crate::server::mount_storage(&kernel, db).await?;
    let timers = Arc::new(LocalTimerPlugin::new(kernel.clone()));
    let http = Arc::new(LocalHttpPlugin::new());
    let control = KernelControlPlugin::with_loader(
        kernel.clone(),
        loader,
        storage,
        timers.clone(),
        http.clone(),
    );
    kernel
        .register_plugins(vec![http, timers, Arc::new(control), bridge])
        .await?;
    Ok(kernel)
}

pub struct RelayClient {
    http: reqwest::Client,
    base: Url,
    socket: Url,
    auth: HeaderValue,
    device_id: String,
}

impl RelayClient {
    pub fn new(url: &str, token: &str, device_id: String) -> Result<Self, KernelError> {
        let mut base = Url::parse(url).map_err(relay_error)?;
        let scheme = match base.scheme() {
            "http" => "ws",
            "https" => "wss",
            _ => return Err(relay_error("expected an HTTP or HTTPS server URL")),
        };
        if !base.username().is_empty() || base.password().is_some() {
            return Err(relay_error("credentials are not allowed in server URL"));
        }
        if token.trim().is_empty() || device_id.trim().is_empty() {
            return Err(relay_error("device token and ID are required"));
        }
        base.path_segments_mut()
            .map_err(|_| relay_error("invalid URL"))?
            .pop_if_empty()
            .push("");
        base.set_query(None);
        base.set_fragment(None);
        let mut socket = base.join("devices/ws").map_err(relay_error)?;
        socket
            .set_scheme(scheme)
            .map_err(|_| relay_error("invalid socket URL"))?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).map_err(relay_error)?;
        auth.set_sensitive(true);
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .build()
            .map_err(relay_error)?;
        Ok(Self {
            http,
            base,
            socket,
            auth,
            device_id,
        })
    }

    async fn connect(&self) -> Result<Socket, KernelError> {
        let mut request = self
            .socket
            .as_str()
            .into_client_request()
            .map_err(relay_error)?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.auth.clone());
        let (mut socket, _) = connect_async(request).await.map_err(relay_error)?;
        send(
            &mut socket,
            RelayFrame::Hello {
                device_id: self.device_id.clone(),
            },
        )
        .await?;
        Ok(socket)
    }

    pub async fn run(
        &self,
        db: Option<&Path>,
        shutdown: impl Future<Output = std::io::Result<()>>,
    ) -> Result<(), KernelError> {
        let bridge = Arc::new(RelayBridgePlugin::new());
        let kernel = boot(db, bridge.clone()).await?;
        let mut device = Device {
            client: self,
            kernel,
            mounted: BTreeMap::new(),
        };
        let result = device.reconnect(&bridge, shutdown).await;
        device.remove_missing(&[]).await?;
        for plugin in device.kernel.status().plugins {
            device.kernel.unload(&plugin.id).await?;
        }
        result.map_err(relay_error)
    }
}

struct Device<'a> {
    client: &'a RelayClient,
    kernel: Kernel,
    mounted: BTreeMap<String, String>,
}

impl Device<'_> {
    async fn reconnect(
        &mut self,
        bridge: &RelayBridgePlugin,
        shutdown: impl Future<Output = std::io::Result<()>>,
    ) -> std::io::Result<()> {
        let mut shutdown = std::pin::pin!(shutdown);
        let mut delay = Duration::from_secs(1);
        loop {
            let connected = tokio::select! {
                result = &mut shutdown => break result,
                result = timeout(TIMEOUT, self.client.connect()) => result.map_err(relay_error).and_then(|r| r),
            };
            match connected {
                Ok(mut socket) => {
                    let start = Instant::now();
                    let outcome = self.session(&mut socket, bridge, &mut shutdown).await;
                    let _ = timeout(Duration::from_secs(2), socket.close(None)).await;
                    if let Some(stop) = outcome {
                        break stop;
                    }
                    if start.elapsed() >= TIMEOUT {
                        delay = Duration::from_secs(1);
                    }
                }
                Err(error) => tracing::warn!(%error, "relay connection failed"),
            }
            tokio::select! {
                result = &mut shutdown => break result,
                () = sleep(delay) => {}
            }
            delay = (delay * 2).min(TIMEOUT);
        }
    }

    async fn session(
        &mut self,
        socket: &mut Socket,
        bridge: &RelayBridgePlugin,
        shutdown: impl Future<Output = std::io::Result<()>>,
    ) -> Option<std::io::Result<()>> {
        let (incoming, work) = mpsc::channel(64);
        let (outgoing, frames) = mpsc::channel(64);
        bridge.link.send_replace(Some(outgoing.clone()));
        let transport = async {
            let stop = tokio::select! {
                result = shutdown => Some(result),
                result = exchange(socket, incoming, frames) => {
                    if let Err(error) = result {
                        tracing::warn!(%error, "relay disconnected");
                    }
                    None
                }
            };
            bridge.link.send_replace(None);
            stop
        };
        let (stop, ()) = tokio::join!(transport, self.dispatch(work, outgoing));
        stop
    }

    async fn dispatch(
        &mut self,
        mut work: mpsc::Receiver<RelayFrame>,
        outgoing: mpsc::Sender<Outbound>,
    ) {
        while let Some(frame) = work.recv().await {
            if outgoing.is_closed() {
                break;
            }
            let result = match frame {
                RelayFrame::Plugins { plugins } => self.reconcile(plugins).await,
                RelayFrame::Call { id, request } => {
                    let response = self.invoke(id, request).await;
                    outgoing
                        .send(Outbound::Frame(response))
                        .await
                        .map_err(relay_error)
                }
                RelayFrame::Event {
                    topic,
                    content_type,
                    body_base64,
                } => self.event(&topic, content_type, body_base64).await,
                _ => continue,
            };
            if let Err(error) = result {
                tracing::warn!(%error, "relay dispatch failed");
            }
        }
    }

    async fn invoke(&self, id: String, request: PluginCallReq) -> RelayFrame {
        let result = match decode(request.content_type, request.body_base64) {
            Ok(input) => {
                self.kernel
                    .call_service(&request.service, &request.method, input)
                    .await
            }
            Err(error) => Err(error),
        };
        let (payload, error) = match result {
            Ok(payload) => (payload, None),
            Err(error) => (Payload::empty(), Some(wire_error(error))),
        };
        RelayFrame::Result {
            id,
            content_type: payload.content_type,
            body_base64: STANDARD.encode(payload.body),
            error,
        }
    }

    async fn event(
        &self,
        topic: &str,
        content_type: String,
        body: String,
    ) -> Result<(), KernelError> {
        self.kernel.emit(topic, decode(content_type, body)?).await?;
        Ok(())
    }

    async fn reconcile(&mut self, mut plugins: Vec<PluginRecord>) -> Result<(), KernelError> {
        plugins.retain(|plugin| {
            plugin.enabled
                && plugin.scope == PluginScope::Client
                && plugin
                    .device_id
                    .as_ref()
                    .is_none_or(|id| id == &self.client.device_id)
        });
        self.remove_missing(&plugins).await?;
        for plugin in plugins {
            let id = &plugin.plugin_id;
            if self.kernel.has_plugin(id) && self.mounted.get(id) == Some(&plugin.sha256) {
                continue;
            }
            match self.install(&plugin).await {
                Ok(()) => {
                    self.mounted.insert(plugin.plugin_id, plugin.sha256);
                }
                Err(error) => {
                    tracing::warn!(%error, plugin = id, "relay plugin installation failed")
                }
            }
        }
        Ok(())
    }

    async fn remove_missing(&mut self, plugins: &[PluginRecord]) -> Result<(), KernelError> {
        let removed: Vec<_> = self
            .mounted
            .keys()
            .filter(|id| !plugins.iter().any(|p| &p.plugin_id == *id))
            .cloned()
            .collect();
        for id in removed {
            if self.kernel.has_plugin(&id) {
                self.kernel.unload(&id).await?;
            }
            self.mounted.remove(&id);
        }
        Ok(())
    }

    async fn install(&self, plugin: &PluginRecord) -> Result<(), KernelError> {
        let bytes = self.client.download(plugin).await?;
        let kernel = self.kernel.clone();
        let instance = tokio::task::spawn_blocking(move || kernel.load_instance_bytes(&bytes))
            .await
            .map_err(relay_error)??;
        let id = &plugin.plugin_id;
        if self.mounted.contains_key(id) && self.kernel.has_plugin(id) {
            return self.kernel.reload_plugin(id, instance, None).await;
        }
        let actual = instance.describe().id;
        if actual != *id {
            return Err(KernelError::PluginIdMismatch {
                expected: id.clone(),
                actual,
            });
        }
        self.kernel
            .register_plugin(instance, Payload::empty())
            .await?;
        Ok(())
    }
}

impl RelayClient {
    async fn download(&self, plugin: &PluginRecord) -> Result<Vec<u8>, KernelError> {
        let hash = &plugin.sha256;
        if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(relay_error("invalid plugin digest"));
        }
        let path = format!("devices/plugins/{hash}.wasm");
        let url = self.base.join(&path).map_err(relay_error)?;
        let mut response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.auth.clone())
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(relay_error)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(relay_error)? {
            if (bytes.len() + chunk.len()) as u64 > plugin.size_bytes {
                return Err(relay_error("plugin exceeds declared size"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let digest = sha256_hex(&bytes);
        if bytes.len() as u64 != plugin.size_bytes || !hash.eq_ignore_ascii_case(&digest) {
            return Err(relay_error("plugin size or SHA-256 mismatch"));
        }
        Ok(bytes)
    }
}

fn wire_error(error: KernelError) -> RelayError {
    match error {
        KernelError::Plugin { code, message } => RelayError { code, message },
        error => RelayError {
            code: "local_call".into(),
            message: error.to_string(),
        },
    }
}

fn decode(content_type: String, body: String) -> Result<Payload, KernelError> {
    Ok(Payload {
        content_type,
        body: STANDARD.decode(body).map_err(relay_error)?,
    })
}

async fn send(socket: &mut Socket, frame: RelayFrame) -> Result<(), KernelError> {
    let text = serde_json::to_string(&frame).map_err(relay_error)?;
    timeout(TIMEOUT, socket.send(Message::Text(text.into())))
        .await
        .map_err(relay_error)?
        .map_err(relay_error)
}

async fn exchange(
    socket: &mut Socket,
    incoming: mpsc::Sender<RelayFrame>,
    mut frames: mpsc::Receiver<Outbound>,
) -> Result<(), KernelError> {
    let mut pending = HashMap::<String, Reply>::new();
    let mut sequence = 0_u64;
    let mut last_received = Instant::now();
    let mut heartbeat = tokio::time::interval(TIMEOUT);
    heartbeat.tick().await;
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if last_received.elapsed() >= TIMEOUT * 2 {
                    return Err(relay_error("relay heartbeat timed out"));
                }
                timeout(TIMEOUT, socket.send(Message::Ping(Default::default())))
                    .await.map_err(relay_error)?.map_err(relay_error)?;
            }
            Some(outbound) = frames.recv() => {
                let frame = match outbound {
                    Outbound::Frame(frame) => frame,
                    Outbound::Call(request, reply) => {
                        if reply.is_closed() {
                            continue;
                        }
                        sequence += 1;
                        let id = format!("device-{sequence}");
                        pending.retain(|_, reply| !reply.is_closed());
                        pending.insert(id.clone(), reply);
                        RelayFrame::Call { id, request }
                    }
                };
                send(socket, frame).await?;
            }
            message = socket.next() => {
                last_received = Instant::now();
                let data = match message.transpose().map_err(relay_error)? {
                    None | Some(Message::Close(_)) => return Ok(()),
                    Some(message @ (Message::Text(_) | Message::Binary(_))) => message.into_data(),
                    _ => continue,
                };
                let frame = serde_json::from_slice(&data).map_err(relay_error)?;
                route(frame, &incoming, &mut pending)?;
            }
        }
    }
}

fn route(
    frame: RelayFrame,
    incoming: &mpsc::Sender<RelayFrame>,
    pending: &mut HashMap<String, Reply>,
) -> Result<(), KernelError> {
    if let RelayFrame::Result {
        id,
        content_type,
        body_base64,
        error,
    } = frame
    {
        if let Some(reply) = pending.remove(&id) {
            let result = match error {
                Some(error) => Err(KernelError::plugin(error.code, error.message)),
                None => decode(content_type, body_base64),
            };
            let _ = reply.send(result);
        }
        Ok(())
    } else {
        incoming.try_send(frame).map_err(relay_error)
    }
}
