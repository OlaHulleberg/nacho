use std::cell::Cell;
use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::plugin_abi::{PluginCallReq, PluginRecord, PluginScope};
use nacho_contracts::relay::RelayError;
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use worker::send::SendWrapper;
use worker::{Env, Method, Request, RequestInit, Response, State};

use crate::github_authority::internal::INTERNAL_HEADER;
use crate::worker_app::{SESSION_BINDING, UI_OBJECT, json_response, worker_failure};
use crate::{account, peer_threads, sandbox_cf};

pub(crate) const PREFIX: &str = "/internal/plugin/";
pub(crate) const CALL_PATH: &str = "/internal/plugin/call";
pub(crate) const EVENT_PATH: &str = "/internal/plugin/event";
pub(crate) const RECONCILE_PATH: &str = "/internal/plugin/reconcile";
pub(crate) const RELAY_PREFIX: &str = "/sync/internal/relay/";
pub(crate) const RELAY_CALL_PATH: &str = "/sync/internal/relay/call";
pub(crate) const RELAY_EVENT_PATH: &str = "/sync/internal/relay/event";
const HOP_HEADER: &str = "x-nacho-plugin-hop";
const MAX_HOPS: u32 = 8;
const MAX_PENDING: usize = 1024;
const MAX_ANCESTRY: usize = 16;
const RELAYED: &str = ";nacho-relayed=1";

thread_local! {
    static HOP: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn hop() -> u32 {
    HOP.get()
}

pub(crate) async fn with_hop<T>(hop: u32, work: impl Future<Output = T>) -> T {
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|cx| {
        let outer = HOP.replace(hop);
        let polled = work.as_mut().poll(cx);
        HOP.set(outer);
        polled
    })
    .await
}

pub(crate) fn strip_relayed(content_type: &str) -> &str {
    content_type.strip_suffix(RELAYED).unwrap_or(content_type)
}

pub(crate) fn object(plugin_id: &str) -> String {
    format!("plugin:{plugin_id}")
}

#[derive(Serialize, Deserialize)]
struct WireError {
    code: String,
    error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
}

impl From<&KernelError> for WireError {
    fn from(error: &KernelError) -> Self {
        let (code, subject) = match error {
            KernelError::Plugin { code, message } => {
                return Self {
                    code: code.clone(),
                    error: message.clone(),
                    subject: None,
                };
            }
            KernelError::ServiceNotFound(service) => ("service_not_found", Some(service.clone())),
            KernelError::PluginNotFound(plugin) => ("plugin_not_found", Some(plugin.clone())),
            KernelError::AccessDenied { .. } => ("access_denied", None),
            KernelError::PluginOverloaded { .. } => ("overloaded", None),
            KernelError::CallTimeout { .. } => ("timeout", None),
            _ => ("kernel", None),
        };
        Self {
            code: code.to_owned(),
            error: error.to_string(),
            subject,
        }
    }
}

impl From<WireError> for KernelError {
    fn from(wire: WireError) -> Self {
        match (wire.code.as_str(), wire.subject) {
            ("service_not_found", Some(service)) => Self::ServiceNotFound(service),
            ("plugin_not_found", Some(plugin)) => Self::PluginNotFound(plugin),
            _ => Self::plugin(wire.code, wire.error),
        }
    }
}

pub(crate) fn relay_error(error: &KernelError) -> RelayError {
    let wire = WireError::from(error);
    RelayError {
        code: wire.code,
        message: wire.error,
    }
}

pub(crate) fn error_response(error: &KernelError) -> Result<Response, KernelError> {
    let status = match error {
        KernelError::ServiceNotFound(_) | KernelError::PluginNotFound(_) => 404,
        KernelError::Plugin { code, .. } if code == "device_offline" => 404,
        _ => 500,
    };
    json_response(&WireError::from(error), status)
}

pub(crate) fn inbound_hop(req: &Request) -> Option<u32> {
    let header = |name: &str| req.headers().get(name).ok().flatten();
    if req.method() != Method::Post || header(INTERNAL_HEADER).as_deref() != Some("1") {
        return None;
    }
    header(HOP_HEADER)?
        .parse()
        .ok()
        .filter(|hop| (1..=MAX_HOPS).contains(hop))
}

pub(crate) async fn post<T: DeserializeOwned>(
    env: &Env,
    target: &str,
    path: &str,
    body: &impl Serialize,
) -> Result<T, KernelError> {
    let next = hop() + 1;
    if next > MAX_HOPS {
        return Err(KernelError::plugin(
            "plugin_hop_limit",
            "Plugin call chain is too deep",
        ));
    }
    let body =
        serde_json::to_string(body).map_err(|e| KernelError::Serialization(e.to_string()))?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    for (name, value) in [
        (INTERNAL_HEADER, "1"),
        (HOP_HEADER, next.to_string().as_str()),
        ("content-type", Payload::JSON),
    ] {
        init.headers.set(name, value).map_err(worker_failure)?;
    }
    init.with_body(Some(body.into()));
    let url = format!("https://nacho.internal{path}");
    let req = Request::new_with_init(&url, &init).map_err(worker_failure)?;
    let stub = env
        .durable_object(SESSION_BINDING)
        .and_then(|ns| ns.id_from_name(target).and_then(|id| id.get_stub()))
        .map_err(worker_failure)?;
    let mut res = stub.fetch_with_request(req).await.map_err(worker_failure)?;
    let status = res.status_code();
    let raw = res.text().await.map_err(worker_failure)?;
    if status >= 400 {
        return Err(match serde_json::from_str::<WireError>(&raw) {
            Ok(wire) => wire.into(),
            Err(_) => KernelError::plugin("plugin_proxy", format!("{target} returned {status}")),
        });
    }
    serde_json::from_str(&raw).map_err(|e| KernelError::Serialization(e.to_string()))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct CallBody {
    pub call: PluginCallReq,
    pub caller: Caller,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WirePayload {
    pub content_type: String,
    pub body_base64: String,
}

impl From<Payload> for WirePayload {
    fn from(payload: Payload) -> Self {
        Self {
            content_type: payload.content_type,
            body_base64: STANDARD.encode(payload.body),
        }
    }
}

impl TryFrom<WirePayload> for Payload {
    type Error = KernelError;

    fn try_from(wire: WirePayload) -> Result<Self, KernelError> {
        Ok(Self {
            content_type: wire.content_type,
            body: STANDARD
                .decode(wire.body_base64)
                .map_err(|e| KernelError::plugin("invalid_base64", e.to_string()))?,
        })
    }
}

impl CallBody {
    fn new(plugin_id: &str, (service, method): (&str, &str), input: Payload) -> Self {
        Self {
            call: PluginCallReq {
                plugin_id: plugin_id.to_owned(),
                service: service.to_owned(),
                method: method.to_owned(),
                content_type: input.content_type,
                body_base64: STANDARD.encode(input.body),
            },
            caller: Caller::Host,
            sha256: None,
        }
    }

    pub(crate) fn take_input(&mut self) -> Result<Payload, KernelError> {
        WirePayload {
            content_type: std::mem::take(&mut self.call.content_type),
            body_base64: std::mem::take(&mut self.call.body_base64),
        }
        .try_into()
    }

    async fn send(&self, env: &Env, target: &str) -> Result<Payload, KernelError> {
        post::<WirePayload>(env, target, CALL_PATH, self)
            .await?
            .try_into()
    }
}

async fn session_owner(env: &Env, session_id: &str) -> Result<String, KernelError> {
    let mut owner = session_id.to_owned();
    for _ in 0..MAX_ANCESTRY {
        let row = account::get_thread(env, &owner).await;
        let nested = owner.starts_with("sub-") || owner.starts_with("swarm-");
        let parent = row
            .as_ref()
            .filter(|_| nested)
            .and_then(peer_threads::indexed_parent);
        let Some(parent) = parent else {
            peer_threads::check_account_thread(&owner, row.as_ref())?;
            return Ok(owner);
        };
        parent.clone_into(&mut owner);
    }
    Err(KernelError::plugin(
        "invalid_request",
        "Invalid subagent ancestry",
    ))
}

fn reserved_object(name: &str) -> bool {
    matches!(
        name,
        UI_OBJECT | account::edge::OBJECT | sandbox_cf::SANDBOX_POOL_OBJECT
    ) || name.starts_with("zone:")
        || name.starts_with("plugin:")
}

async fn forward_target(env: &Env, input: &Payload) -> Result<String, KernelError> {
    let value: Value = input.parse_json().unwrap_or_default();
    match value["session_id"].as_str().map(str::trim) {
        Some(id) if !id.is_empty() => {
            if reserved_object(id) {
                return Err(KernelError::plugin(
                    "thread_not_found",
                    "Session id is reserved",
                ));
            }
            session_owner(env, id).await
        }
        _ => Ok(UI_OBJECT.to_owned()),
    }
}

pub(crate) async fn forward(
    env: &Env,
    plugin_id: &str,
    route: (&str, &str),
    input: Payload,
) -> Result<Payload, KernelError> {
    let target = forward_target(env, &input).await?;
    let mut body = CallBody::new(plugin_id, route, input);
    body.caller = Caller::Plugin(plugin_id.to_owned());
    body.send(env, &target).await
}

pub(crate) struct Event {
    pub topic: String,
    pub payload: Payload,
    pub hop: u32,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WireEvent {
    pub topic: String,
    pub payload: WirePayload,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct EventBody {
    pub plugin_id: String,
    pub sha256: String,
    pub events: Vec<WireEvent>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RelayCall {
    #[serde(default)]
    pub device_id: Option<String>,
    pub call: PluginCallReq,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RelayEvents {
    #[serde(default)]
    pub device_id: Option<String>,
    pub events: Vec<WireEvent>,
}

#[derive(Default)]
struct Pending {
    events: VecDeque<Event>,
    draining: bool,
}

type Backlog = Arc<Mutex<Pending>>;

fn pending(backlog: &Backlog) -> MutexGuard<'_, Pending> {
    backlog.lock().unwrap_or_else(PoisonError::into_inner)
}

struct DrainGuard(Backlog);

impl DrainGuard {
    fn take(&self) -> Vec<Event> {
        let mut state = pending(&self.0);
        state.draining = !state.events.is_empty();
        state.events.drain(..).collect()
    }
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        pending(&self.0).draining = false;
    }
}

pub(crate) struct EventQueue {
    state: SendWrapper<Arc<State>>,
    backlog: Backlog,
}

impl EventQueue {
    pub(crate) fn new(state: Arc<State>) -> Self {
        Self {
            state: SendWrapper::new(state),
            backlog: Backlog::default(),
        }
    }

    pub(crate) fn clear(&self) {
        pending(&self.backlog).events.clear();
    }

    fn enqueue(&self, event: Event) -> bool {
        let mut state = pending(&self.backlog);
        if state.events.len() >= MAX_PENDING {
            worker::console_warn!("Dropped plugin event {}", event.topic);
            return false;
        }
        state.events.push_back(event);
        !std::mem::replace(&mut state.draining, true)
    }

    pub(crate) fn push<F, Fut>(&self, topic: &str, payload: Payload, deliver: F)
    where
        F: Fn(Vec<Event>) -> Fut + 'static,
        Fut: Future<Output = ()>,
    {
        let event = Event {
            topic: topic.to_owned(),
            payload,
            hop: hop(),
        };
        if !self.enqueue(event) {
            return;
        }
        let guard = DrainGuard(self.backlog.clone());
        self.state.wait_until(async move {
            loop {
                let batch = guard.take();
                if batch.is_empty() {
                    break;
                }
                deliver(batch).await;
            }
        });
    }
}

struct Target {
    env: Env,
    record: PluginRecord,
}

impl Target {
    async fn relay(&self, events: Vec<Event>) {
        let hop = events.iter().map(|event| event.hop).max().unwrap_or(0);
        let events = events
            .into_iter()
            .map(|event| WireEvent {
                topic: event.topic,
                payload: Payload {
                    content_type: format!("{}{RELAYED}", event.payload.content_type),
                    body: event.payload.body,
                }
                .into(),
            })
            .collect();
        if let Err(error) = with_hop(hop, self.send_events(events)).await {
            let id = &self.record.plugin_id;
            worker::console_warn!("Event relay to {} failed: {}", id, error);
        }
    }

    async fn send_events(&self, events: Vec<WireEvent>) -> Result<Value, KernelError> {
        let record = &self.record;
        if record.scope == PluginScope::Client {
            let body = RelayEvents {
                device_id: record.device_id.clone(),
                events,
            };
            return post(&self.env, account::edge::OBJECT, RELAY_EVENT_PATH, &body).await;
        }
        let body = EventBody {
            plugin_id: record.plugin_id.clone(),
            sha256: record.sha256.clone(),
            events,
        };
        post(&self.env, &object(&record.plugin_id), EVENT_PATH, &body).await
    }
}

pub(crate) struct RemotePlugin {
    target: Arc<Target>,
    events: EventQueue,
}

impl RemotePlugin {
    pub(crate) fn new(env: Env, record: PluginRecord, events: EventQueue) -> Self {
        Self {
            target: Arc::new(Target { env, record }),
            events,
        }
    }
}

impl PluginInstance for RemotePlugin {
    fn describe(&self) -> Manifest {
        let record = &self.target.record;
        Manifest {
            id: record.plugin_id.clone(),
            version: record.version.clone(),
            provides: record.provides.clone(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let record = &self.target.record;
            for service in &record.provides {
                ctx.provide_service(service.clone())?;
            }
            if matches!(record.scope, PluginScope::Singleton | PluginScope::Client) {
                for topic in &record.events {
                    ctx.subscribe(topic.clone())?;
                }
            }
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        self.events.clear();
        Box::pin(async { Ok(()) })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let record = &self.target.record;
            let env = &self.target.env;
            let mut body = CallBody::new(&record.plugin_id, (service, method), input);
            if record.scope == PluginScope::Client {
                let body = RelayCall {
                    device_id: record.device_id.clone(),
                    call: body.call,
                };
                return post::<WirePayload>(env, account::edge::OBJECT, RELAY_CALL_PATH, &body)
                    .await?
                    .try_into();
            }
            body.caller = caller.clone();
            body.sha256 = Some(record.sha256.clone());
            body.send(env, &object(&record.plugin_id)).await
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        if !data.content_type.ends_with(RELAYED) {
            let target = self.target.clone();
            self.events.push(topic, data, move |batch| {
                let target = target.clone();
                async move { target.relay(batch).await }
            });
        }
        Box::pin(async { Ok(()) })
    }
}
