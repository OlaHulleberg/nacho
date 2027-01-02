use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use js_sys::{Array, Object, Promise, Reflect, Uint8Array};
use nacho_contracts::plugin_abi::{
    GuestRequest, HostRequest, PluginDescribe, PluginRecord, Reply, decode_frame, encode_frame,
};
use nacho_contracts::services;
use nacho_kernel::{
    BoxFuture, Caller, CallerPolicy, Context, Handle, InterceptOutcome, KernelError, Manifest,
    Payload, PluginInstance,
};
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::future_to_promise;
use worker::Env;

use crate::container_cf::{await_js, call_js, lookup_binding};
use crate::exec_cf::{COMPATIBILITY_DATE, LOADER_BINDING};
use crate::plugin_proxy::{self, EventQueue};
use crate::{deadline, plugin_store, workspace_ops};

const GLUE_VERSION: &str = "1";
const GLUE_MODULE: &str = "nacho-plugin.js";
const WASM_MODULE: &str = "plugin.wasm";
const PROBE_MS: u64 = 30_000;
const MOUNT_MS: u64 = 30_000;
const UNMOUNT_MS: u64 = 5_000;
const MAX_IN_FLIGHT: usize = 8;
const GLUE: &str = r#"import { WorkerEntrypoint } from "cloudflare:workers";
import module from "./plugin.wasm";
const MAX_IDLE = 8;
const idle = [];
function view(slot, ptr, len) {
  return new Uint8Array(slot.exports.memory.buffer, ptr >>> 0, len >>> 0);
}
function write(slot, frame) {
  const ptr = slot.exports.nacho_alloc(frame.byteLength) >>> 0;
  if (ptr === 0) throw new Error("Guest allocation failed");
  view(slot, ptr, frame.byteLength).set(frame);
  return ptr;
}
async function create() {
  const slot = { exports: null, call: null, host: null };
  const nacho = {
    host_call: new WebAssembly.Suspending(async (ptr, len) => {
      const reply = await slot.host(view(slot, ptr, len).slice());
      const out = write(slot, reply);
      return (BigInt(out) << 32n) | BigInt(reply.byteLength);
    }),
    now_ms: () => Date.now(),
    random: (ptr, len) => {
      const bytes = view(slot, ptr, len);
      for (let at = 0; at < bytes.byteLength; at += 65536) {
        crypto.getRandomValues(bytes.subarray(at, at + 65536));
      }
    },
  };
  const instance = await WebAssembly.instantiate(module, { nacho });
  slot.exports = instance.exports;
  slot.call = WebAssembly.promising(instance.exports.nacho_call);
  return slot;
}
async function run(slot, frame) {
  const ptr = write(slot, frame);
  const packed = BigInt.asUintN(64, await slot.call(ptr, frame.byteLength));
  slot.exports.nacho_free(ptr, frame.byteLength);
  const out = Number(packed >> 32n);
  const len = Number(packed & 0xffffffffn);
  const reply = view(slot, out, len).slice();
  slot.exports.nacho_free(out, len);
  return reply;
}
export default class extends WorkerEntrypoint {
  async exchange(frame, host) {
    const slot = idle.pop() || (await create());
    slot.host = host;
    const reply = await run(slot, frame);
    slot.host = null;
    if (idle.length < MAX_IDLE) idle.push(slot);
    return reply;
  }
}
"#;

type Request = GuestRequest<Caller>;
type Frame = (Reply, Vec<u8>);

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn trap(message: String) -> KernelError {
    KernelError::plugin("wasm_trap", message)
}

fn invalid_reply() -> KernelError {
    KernelError::plugin("abi", "Invalid guest response")
}

fn inactive() -> KernelError {
    KernelError::plugin("no_context", "plugin context is not active")
}

pub(crate) fn local_service(service: &str) -> bool {
    matches!(
        service,
        services::STORAGE | services::HTTP | services::TIMER | services::KERNEL_CONTROL
    )
}

fn set(target: &Object, name: &str, value: &JsValue) -> Result<(), JsValue> {
    Reflect::set(target, &JsValue::from_str(name), value).map(|_| ())
}

fn loader_options(bytes: &[u8]) -> Result<JsValue, JsValue> {
    let wasm = Object::new();
    set(&wasm, "wasm", &Uint8Array::from(bytes).buffer().into())?;
    let modules = Object::new();
    set(&modules, GLUE_MODULE, &JsValue::from_str(GLUE))?;
    set(&modules, WASM_MODULE, &wasm)?;
    let options = Object::new();
    set(
        &options,
        "compatibilityDate",
        &JsValue::from_str(COMPATIBILITY_DATE),
    )?;
    set(&options, "mainModule", &JsValue::from_str(GLUE_MODULE))?;
    set(&options, "modules", &modules)?;
    set(&options, "globalOutbound", &JsValue::NULL)?;
    Ok(options.into())
}

fn worker_id(sha256: &str) -> String {
    workspace_ops::dynamic_worker_id(
        "nacho-plugin",
        &[
            COMPATIBILITY_DATE.as_bytes(),
            GLUE_VERSION.as_bytes(),
            sha256.as_bytes(),
        ],
    )
}

struct Artifact {
    env: Env,
    sha256: String,
    bytes: Option<Arc<[u8]>>,
}

impl Artifact {
    fn code(&self) -> Closure<dyn FnMut() -> Promise> {
        let env = self.env.clone();
        let sha256 = self.sha256.clone();
        let bytes = self.bytes.clone();
        Closure::wrap(Box::new(move || {
            let env = env.clone();
            let sha256 = sha256.clone();
            let bytes = bytes.clone();
            future_to_promise(async move {
                if let Some(bytes) = bytes {
                    return loader_options(&bytes);
                }
                let stored = plugin_store::get_wasm(&env, &sha256)
                    .await
                    .map_err(|e| JsValue::from_str(&e.to_string()))?;
                loader_options(&stored)
            })
        }) as Box<dyn FnMut() -> Promise>)
    }

    async fn exchange(
        &self,
        host: HostBridge,
        op: &Request,
        body: &[u8],
    ) -> Result<Frame, KernelError> {
        let header =
            serde_json::to_vec(op).map_err(|e| KernelError::Serialization(e.to_string()))?;
        let frame = Uint8Array::from(encode_frame(&header, body).as_slice());
        let callback = host.callback();
        let code = self.code();
        let loader =
            lookup_binding(&JsValue::from(self.env.clone()), LOADER_BINDING).map_err(trap)?;
        let id = JsValue::from_str(&worker_id(&self.sha256));
        let worker = call_js(&loader, "get", &Array::of2(&id, code.as_ref())).map_err(trap)?;
        let entry = call_js(&worker, "getEntrypoint", &Array::new()).map_err(trap)?;
        let args = Array::of2(&frame, callback.as_ref());
        let pending = call_js(&entry, "exchange", &args).map_err(trap)?;
        let reply = await_js(Promise::resolve(&pending).into())
            .await
            .map_err(trap)?;
        drop(code);
        drop(callback);
        let bytes = Uint8Array::new(&reply).to_vec();
        let (header, body) = decode_frame(&bytes).ok_or_else(invalid_reply)?;
        match serde_json::from_slice(header).map_err(|_| invalid_reply())? {
            Reply::Error { code, message } => Err(KernelError::Plugin { code, message }),
            reply => Ok((reply, body.to_vec())),
        }
    }
}

pub(crate) async fn probe_describe(
    env: &Env,
    sha256: &str,
    bytes: &[u8],
) -> Result<PluginDescribe, KernelError> {
    let artifact = Artifact {
        env: env.clone(),
        sha256: sha256.to_owned(),
        bytes: Some(Arc::from(bytes)),
    };
    let call = artifact.exchange(HostBridge::detached(), &Request::Describe, &[]);
    match deadline::within(PROBE_MS, call).await {
        Some(Ok((Reply::Describe(describe), _))) => Ok(describe),
        Some(Ok(_)) => Err(invalid_reply()),
        Some(Err(error)) => Err(error),
        None => Err(KernelError::plugin(
            "lifecycle_timeout",
            "WASM describe timed out",
        )),
    }
}

type Topics = Arc<Mutex<BTreeMap<u64, String>>>;

#[derive(Clone)]
struct HostBridge {
    ctx: Option<Context>,
    remote: Option<Env>,
    topics: Topics,
    hop: u32,
}

impl HostBridge {
    fn detached() -> Self {
        Self {
            ctx: None,
            remote: None,
            topics: Topics::default(),
            hop: 0,
        }
    }

    fn callback(self) -> Closure<dyn Fn(Uint8Array) -> Promise> {
        Closure::wrap(Box::new(move |frame: Uint8Array| {
            let host = self.clone();
            future_to_promise(async move {
                let hop = host.hop;
                let reply = plugin_proxy::with_hop(hop, host.answer(frame.to_vec())).await;
                Ok(Uint8Array::from(reply.as_slice()).into())
            })
        }) as Box<dyn Fn(Uint8Array) -> Promise>)
    }

    async fn answer(&self, frame: Vec<u8>) -> Vec<u8> {
        let (reply, body) = match self.dispatch(&frame).await {
            Ok(reply) => reply,
            Err(error) => {
                let (code, message) = guest_error(error);
                (Reply::Error { code, message }, Vec::new())
            }
        };
        encode_frame(&serde_json::to_vec(&reply).unwrap_or_default(), &body)
    }

    fn ctx(&self) -> Result<&Context, KernelError> {
        self.ctx.as_ref().ok_or_else(inactive)
    }

    async fn dispatch(&self, frame: &[u8]) -> Result<Frame, KernelError> {
        let (header, body) =
            decode_frame(frame).ok_or_else(|| KernelError::plugin("abi", "Invalid frame"))?;
        let op: HostRequest<CallerPolicy> = serde_json::from_slice(header)
            .map_err(|e| KernelError::plugin("abi", e.to_string()))?;
        let input = |content_type| Payload {
            content_type,
            body: body.to_vec(),
        };
        let handle = match op {
            HostRequest::ProvideService { service } => self.ctx()?.provide_service(service)?,
            HostRequest::ProvideServiceScoped { service, policy } => {
                self.ctx()?.provide_service_with_policy(service, policy)?
            }
            HostRequest::Subscribe { topic } => self.subscribe(topic)?,
            HostRequest::Intercept { topic, priority } => self.ctx()?.intercept(topic, priority)?,
            HostRequest::CallService {
                service,
                method,
                content_type,
            } => {
                return self
                    .call(&service, &method, input(content_type))
                    .await
                    .map(output);
            }
            HostRequest::Emit {
                topic,
                content_type,
            } => {
                return self
                    .ctx()?
                    .emit(&topic, input(content_type))
                    .await
                    .map(output);
            }
            HostRequest::Dispose { handle } => {
                lock(&self.topics).remove(&handle);
                self.ctx()?.dispose(Handle(handle));
                return Ok((Reply::Ok, Vec::new()));
            }
            HostRequest::Log { level, message } => {
                self.log(&level, &message);
                return Ok((Reply::Ok, Vec::new()));
            }
        };
        Ok((Reply::Handle { handle: handle.0 }, Vec::new()))
    }

    fn subscribe(&self, topic: String) -> Result<Handle, KernelError> {
        let handle = self.ctx()?.subscribe(topic.clone())?;
        lock(&self.topics).insert(handle.0, topic);
        Ok(handle)
    }

    async fn call(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let ctx = self.ctx()?;
        let Some(env) = self.remote.as_ref().filter(|_| !local_service(service)) else {
            return ctx.call_service(service, method, input).await;
        };
        match ctx.call_service(service, method, input.clone()).await {
            Err(KernelError::ServiceNotFound(missing)) if missing == service => {
                plugin_proxy::forward(env, ctx.owner(), (service, method), input).await
            }
            result => result,
        }
    }

    fn log(&self, level: &str, message: &str) {
        let plugin = self.ctx.as_ref().map_or("wasm", Context::owner);
        match level {
            "error" => worker::console_error!("[{}] {}", plugin, message),
            "warn" => worker::console_warn!("[{}] {}", plugin, message),
            _ => worker::console_log!("[{}] {}", plugin, message),
        }
    }
}

fn guest_error(error: KernelError) -> (String, String) {
    let code = match error {
        KernelError::Plugin { code, message } => return (code, message),
        KernelError::AccessDenied { .. } => "access_denied",
        KernelError::CallTimeout { .. } => "timeout",
        KernelError::PluginOverloaded { .. } => "overloaded",
        _ => "kernel",
    };
    (code.to_owned(), error.to_string())
}

fn output(payload: Payload) -> Frame {
    (
        Reply::Payload {
            content_type: payload.content_type,
        },
        payload.body,
    )
}

struct Shared {
    artifact: Artifact,
    manifest: Manifest,
    remote: bool,
    ctx: Mutex<Option<Context>>,
    topics: Topics,
}

impl Shared {
    fn host(&self) -> Result<HostBridge, KernelError> {
        let ctx = lock(&self.ctx).clone().ok_or_else(inactive)?;
        Ok(HostBridge {
            ctx: Some(ctx),
            remote: self.remote.then(|| self.artifact.env.clone()),
            topics: self.topics.clone(),
            hop: plugin_proxy::hop(),
        })
    }

    async fn call(&self, op: Request, body: &[u8]) -> Result<Frame, KernelError> {
        self.artifact.exchange(self.host()?, &op, body).await
    }

    async fn notify(&self, op: Request, body: &[u8]) -> Result<(), KernelError> {
        match self.call(op, body).await? {
            (Reply::Ok, _) => Ok(()),
            _ => Err(invalid_reply()),
        }
    }

    async fn lifecycle(&self, ms: u64, op: Request, body: &[u8]) -> Result<(), KernelError> {
        deadline::within(ms, self.notify(op, body))
            .await
            .unwrap_or_else(|| {
                Err(KernelError::plugin(
                    "lifecycle_timeout",
                    "WASM lifecycle call timed out",
                ))
            })
    }

    fn reset(&self) {
        lock(&self.ctx).take();
        lock(&self.topics).clear();
    }

    async fn deliver(&self, events: Vec<plugin_proxy::Event>) {
        for event in events {
            let op = Request::Event {
                topic: event.topic.clone(),
                content_type: plugin_proxy::strip_relayed(&event.payload.content_type).to_owned(),
            };
            let call = self.notify(op, &event.payload.body);
            if let Err(error) = plugin_proxy::with_hop(event.hop, call).await {
                worker::console_warn!(
                    "Plugin {} failed on {}: {}",
                    self.manifest.id,
                    event.topic,
                    error
                );
            }
        }
    }
}

pub(crate) struct CfWasmPlugin {
    shared: Arc<Shared>,
    events: EventQueue,
}

impl CfWasmPlugin {
    pub(crate) fn new(env: Env, record: &PluginRecord, events: EventQueue, remote: bool) -> Self {
        let requires = record
            .requires
            .iter()
            .filter(|service| !remote || local_service(service))
            .cloned()
            .collect();
        Self {
            shared: Arc::new(Shared {
                artifact: Artifact {
                    env,
                    sha256: record.sha256.clone(),
                    bytes: None,
                },
                manifest: Manifest {
                    id: record.plugin_id.clone(),
                    version: record.version.clone(),
                    provides: record.provides.clone(),
                    requires,
                },
                remote,
                ctx: Mutex::new(None),
                topics: Topics::default(),
            }),
            events,
        }
    }

    pub(crate) fn topics(&self) -> Vec<String> {
        let topics = lock(&self.shared.topics);
        let unique: BTreeSet<&String> = topics.values().collect();
        unique.into_iter().cloned().collect()
    }
}

impl PluginInstance for CfWasmPlugin {
    fn describe(&self) -> Manifest {
        self.shared.manifest.clone()
    }

    fn max_concurrency(&self) -> Option<usize> {
        Some(MAX_IN_FLIGHT)
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            *lock(&self.shared.ctx) = Some(ctx);
            let op = Request::Mount {
                content_type: config.content_type,
            };
            let mounted = self.shared.lifecycle(MOUNT_MS, op, &config.body).await;
            if mounted.is_err() {
                self.shared.reset();
            }
            mounted
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.events.clear();
            let result = self
                .shared
                .lifecycle(UNMOUNT_MS, Request::Unmount, &[])
                .await;
            self.shared.reset();
            result
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        self.invoke_service_with_caller(&Caller::Host, service, method, input)
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let op = Request::Invoke {
                service: service.to_owned(),
                method: method.to_owned(),
                caller: caller.clone(),
                content_type: input.content_type,
            };
            match self.shared.call(op, &input.body).await? {
                (Reply::Payload { content_type }, body) => Ok(Payload { content_type, body }),
                _ => Err(invalid_reply()),
            }
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let shared = self.shared.clone();
        self.events.push(topic, data, move |batch| {
            let shared = shared.clone();
            async move { shared.deliver(batch).await }
        });
        Box::pin(async { Ok(()) })
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(async move {
            let op = Request::Intercept {
                topic: topic.to_owned(),
                content_type: plugin_proxy::strip_relayed(&data.content_type).to_owned(),
            };
            match self.shared.call(op, &data.body).await? {
                (Reply::Payload { content_type }, body) => {
                    Ok(InterceptOutcome::Pass(Payload { content_type, body }))
                }
                (Reply::Halt { content_type }, body) => {
                    Ok(InterceptOutcome::Halt(Payload { content_type, body }))
                }
                _ => Err(invalid_reply()),
            }
        })
    }
}
