use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use nacho_contracts::services;
use nacho_contracts::workspace::SnapshotReq;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::vfs;

pub struct CodeModeNativePlugin {
    ctx: Mutex<Option<Context>>,
    sizes_cache: RwLock<HashMap<String, Arc<[u8]>>>,
    defer_workspace: bool,
}

impl CodeModeNativePlugin {
    pub fn new() -> Self {
        Self::with_deferred_workspace(false)
    }

    pub fn new_deferred() -> Self {
        Self::with_deferred_workspace(true)
    }

    fn with_deferred_workspace(defer_workspace: bool) -> Self {
        Self {
            ctx: Mutex::new(None),
            sizes_cache: RwLock::new(HashMap::new()),
            defer_workspace,
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "codemode plugin is not mounted"))
    }

    async fn cached_file_sizes(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        let req: SnapshotReq = input.parse_json()?;
        let session = api::resolve_workspace_session_id(host, &req.session_id).await;
        {
            let guard = self.sizes_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = guard.get(&session) {
                return Ok(Payload {
                    content_type: "application/json".to_owned(),
                    body: bytes.to_vec(),
                });
            }
        }
        let sizes = vfs::file_sizes(host, &session)
            .await
            .map_err(kernel_error)?;
        let payload = Payload::json(&json!({ "files": sizes }))?;
        let mut guard = self.sizes_cache.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(session, Arc::from(payload.body.as_slice()));
        Ok(payload)
    }

    async fn invalidate_sizes(
        &self,
        host: &ContextHost,
        service: &str,
        method: &str,
        value: &Value,
    ) {
        let mutates = (service == services::WORKSPACE
            && matches!(method, "write_file" | "delete_file"))
            || (service == services::CODEMODE && method == "run");
        if !mutates {
            return;
        }
        let raw = value
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let resolved = match raw.as_deref() {
            Some(sid) => Some(api::resolve_workspace_session_id(host, sid).await),
            None => None,
        };
        let mut guard = self.sizes_cache.write().unwrap_or_else(|e| e.into_inner());
        match resolved {
            Some(session) => {
                guard.remove(&session);
                if let Some(raw) = raw {
                    guard.remove(&raw);
                }
            }
            None => guard.clear(),
        }
    }
}

impl Default for CodeModeNativePlugin {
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
}

impl PluginInstance for CodeModeNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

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
            let _ = ctx.provide_service(services::WORKSPACE)?;
            let _ = ctx.provide_service(services::CODEMODE)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = None;
            self.sizes_cache
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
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
            if service == services::WORKSPACE && method == "file_sizes" {
                return self.cached_file_sizes(&host, &input).await;
            }
            let value = request_json(&input)?;
            let output = if self.defer_workspace {
                api::dispatch_with(&host, service, method, value.clone(), true).await
            } else {
                api::dispatch(&host, service, method, value.clone()).await
            }
            .map_err(kernel_error)?;
            self.invalidate_sizes(&host, service, method, &value).await;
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
