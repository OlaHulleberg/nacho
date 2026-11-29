use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::snapshot;

const SNAPSHOT_CACHE_TTL: Duration = Duration::from_secs(2);
const INVALIDATION_TOPICS: [&str; 13] = [
    topics::UI_UPDATED,
    topics::SESSION_EVENT,
    topics::AGENT_STEP,
    topics::AGENT_THINKING,
    topics::AGENT_DELTA,
    topics::AGENT_TOOL_CALL,
    topics::AGENT_TOOL_RESULT,
    topics::EXEC_OUTPUT,
    topics::AGENT_DONE,
    topics::AGENT_CANCELLED,
    topics::ORCHESTRATION_UPDATED,
    topics::SWARM_UPDATED,
    topics::GITHUB_UPDATED,
];

struct CachedSnapshot {
    version: u64,
    include_surfaces: bool,
    built_at: Instant,
    bytes: Arc<[u8]>,
}

pub struct UiRegistryNativePlugin {
    ctx: Mutex<Option<Context>>,
    version: Arc<AtomicU64>,
    cache: RwLock<Option<CachedSnapshot>>,
}

impl UiRegistryNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            version: Arc::new(AtomicU64::new(1)),
            cache: RwLock::new(None),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "ui-registry plugin is not mounted"))
    }

    fn bump_version(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
    }

    fn cached_snapshot(&self, version: u64, include_surfaces: bool) -> Option<Payload> {
        let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
        let entry = guard.as_ref()?;
        if entry.version == version
            && entry.include_surfaces == include_surfaces
            && entry.built_at.elapsed() < SNAPSHOT_CACHE_TTL
        {
            return Some(Payload {
                content_type: "application/json".to_owned(),
                body: entry.bytes.to_vec(),
            });
        }
        None
    }

    fn store_snapshot(&self, version: u64, include_surfaces: bool, bytes: &[u8]) {
        if self.version.load(Ordering::Acquire) != version {
            return;
        }
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(CachedSnapshot {
            version,
            include_surfaces,
            built_at: Instant::now(),
            bytes: Arc::from(bytes),
        });
    }
}

impl Default for UiRegistryNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
}

impl Host for ContextHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            response_json(&response)
        })
    }

    fn call_bytes<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<Vec<u8>, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload {
                content_type: "application/json".to_owned(),
                body: input,
            };
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            Ok(response.body)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&data).map_err(host_error)?;
            let _ = ctx.emit(topic, payload).await.map_err(host_error)?;
            Ok(())
        })
    }
}

impl PluginInstance for UiRegistryNativePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let _ = ctx.provide_service(services::UI)?;
            for topic in INVALIDATION_TOPICS {
                let _ = ctx.subscribe(topic)?;
            }
            self.bump_version();
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        _topic: &'a str,
        _payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        self.bump_version();
        Box::pin(async { Ok(()) })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = None;
            self.bump_version();
            *self.cache.write().unwrap_or_else(|e| e.into_inner()) = None;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            if service == services::UI && method == "get_snapshot" {
                let value = request_json(&input)?;
                let include_surfaces = value
                    .get("include_surfaces")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let version = self.version.load(Ordering::Acquire);
                if let Some(hit) = self.cached_snapshot(version, include_surfaces) {
                    return Ok(hit);
                }
                let built = snapshot::build(&host, include_surfaces)
                    .await
                    .map_err(kernel_error)?;
                let payload = Payload::json(&built)?;
                self.store_snapshot(version, include_surfaces, &payload.body);
                return Ok(payload);
            }
            let value = request_json(&input)?;
            let output = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            self.bump_version();
            Payload::json(&output)
        })
    }
}

fn request_json(payload: &Payload) -> Result<Value, KernelError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json()
}

fn response_json(payload: &Payload) -> Result<Value, HostError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json().map_err(host_error)
}

fn host_error(error: KernelError) -> HostError {
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}