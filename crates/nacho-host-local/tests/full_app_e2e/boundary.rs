use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nacho_contracts::providers::{DetectEnvRes, ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_host_local::capabilities::env_local::resolve_cwd;
use nacho_host_local::{LocalHttpPlugin, LocalWorkspacePlugin};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

use crate::harness::mock_cloud::{MOCK_REPO_URL, MOCK_WORKER_URL, MockCloudServer};

#[derive(Clone, Default)]
pub struct AppImageEnvSim {
    pub cwd: Option<PathBuf>,
    pub owd: Option<PathBuf>,
    pub appimage: Option<String>,
    pub appdir: Option<PathBuf>,
}

#[derive(Clone, Default)]
pub struct WorkspaceAccessSpy {
    pub fs_reads: Arc<Mutex<Vec<(String, String)>>>,
    pub fs_lists: Arc<Mutex<Vec<String>>>,
}

impl WorkspaceAccessSpy {
    pub fn record_read(&self, root: &str, path: &str) {
        if let Ok(mut guard) = self.fs_reads.lock() {
            guard.push((root.to_owned(), path.to_owned()));
        }
    }

    pub fn record_list(&self, root: &str) {
        if let Ok(mut guard) = self.fs_lists.lock() {
            guard.push(root.to_owned());
        }
    }

    pub fn reads(&self) -> Vec<(String, String)> {
        self.fs_reads
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    pub fn lists(&self) -> Vec<String> {
        self.fs_lists
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }
}

pub struct BoundaryHttpPlugin {
    pub inner: Arc<LocalHttpPlugin>,
    http_base: String,
    ws_base: String,
}

impl BoundaryHttpPlugin {
    pub fn new(inner: Arc<LocalHttpPlugin>, cloud: &MockCloudServer) -> Self {
        Self {
            inner,
            http_base: cloud.http_base(),
            ws_base: cloud.ws_base(),
        }
    }

    fn rewrite_url(&self, raw: &str) -> Result<String, KernelError> {
        if let Some(rest) = raw.strip_prefix(MOCK_WORKER_URL) {
            return Ok(format!("{}{rest}", self.http_base));
        }
        let ws_mock = MOCK_WORKER_URL.replacen("https://", "wss://", 1);
        if let Some(rest) = raw.strip_prefix(&ws_mock) {
            return Ok(format!("{}{rest}", self.ws_base));
        }
        if let Some(rest) = raw.strip_prefix(MOCK_REPO_URL) {
            return Ok(format!("{}{rest}", self.http_base));
        }
        if let Some(rest) = raw.strip_prefix("https://repo.nachoapp.dev") {
            return Ok(format!("{}/repo{rest}", self.http_base));
        }
        if raw.starts_with("https://models.dev/") {
            return Ok(format!("{}/mock/models.json", self.http_base));
        }
        if raw.starts_with("http://127.0.0.1:") || raw.starts_with("ws://127.0.0.1:") {
            return Ok(raw.to_owned());
        }
        Err(KernelError::plugin(
            "hermetic_egress_blocked",
            format!("Blocked external URL in hermetic mode: {raw}"),
        ))
    }

    fn rewrite_payload(&self, method: &str, input: Payload) -> Result<Payload, KernelError> {
        if !matches!(
            method,
            "request"
                | "request_multipart"
                | "request_stream"
                | "replay_session"
                | "replay_tail"
                | "replay_before"
                | "watch"
        ) {
            return Ok(input);
        }
        let mut val: Value = input.parse_json()?;
        if let Some(raw) = val["url"].as_str() {
            let rewritten = self.rewrite_url(raw)?;
            val["url"] = json!(rewritten);
        }
        Payload::json(&val)
    }
}

impl PluginInstance for BoundaryHttpPlugin {
    fn describe(&self) -> Manifest {
        self.inner.describe()
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        self.inner.mount(ctx, config)
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        self.inner.unmount()
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let rewritten = self.rewrite_payload(method, input)?;
            self.inner.invoke_service(service, method, rewritten).await
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let rewritten = self.rewrite_payload(method, input)?;
            self.inner
                .invoke_service_with_caller(caller, service, method, rewritten)
                .await
        })
    }
}

pub struct BoundaryEnvPlugin {
    sim: AppImageEnvSim,
}

impl BoundaryEnvPlugin {
    pub fn new(sim: AppImageEnvSim) -> Self {
        Self { sim }
    }
}

impl PluginInstance for BoundaryEnvPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.host.env-local".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::ENV.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::ENV)?;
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
            if service != services::ENV {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "detect_providers" => {
                    let cwd = resolve_cwd(
                        self.sim.cwd.as_deref(),
                        self.sim.owd.as_deref(),
                        self.sim.appimage.as_deref().map(OsStr::new),
                        self.sim.appdir.as_deref(),
                    );
                    Payload::json(&DetectEnvRes {
                        detected: Vec::new(),
                        cwd,
                    })
                }
                "read_env_key" => {
                    let key = input.parse_json::<ReadEnvKeyReq>()?.env_var;
                    let value = key.ends_with("_BUNDLE_URL").then(|| MOCK_REPO_URL.to_owned());
                    Payload::json(&ReadEnvKeyRes { value })
                }
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown env method: {other}"),
                )),
            }
        })
    }
}

pub struct BoundaryWorkspacePlugin {
    inner: LocalWorkspacePlugin,
    cloud: Arc<MockCloudServer>,
    spy: WorkspaceAccessSpy,
}

impl BoundaryWorkspacePlugin {
    pub fn new(cloud: Arc<MockCloudServer>, spy: WorkspaceAccessSpy) -> Self {
        Self {
            inner: LocalWorkspacePlugin::new(),
            cloud,
            spy,
        }
    }

    fn maybe_handle_cf_cli(&self, req: &Value) -> Option<Value> {
        let cmd = req["command"].as_str()?;
        if cmd.starts_with("gh ") || cmd.contains(" gh ") {
            return Some(json!({
                "stdout": "",
                "stderr": "gh disabled in hermetic mode",
                "exit_code": 1,
            }));
        }
        if !cmd.contains("cf ") {
            return None;
        }
        let stdout = if cmd.contains("cf auth whoami") {
            json!({
                "authenticated": true,
                "tokenValid": true,
                "profile": { "name": "default" },
                "accounts": [{ "id": "b".repeat(32), "name": "Mock Account" }]
            })
        } else if cmd.contains("cf workers get --worker nacho-host-cf") {
            json!({
                "name": "nacho-host-cf",
                "url": MOCK_WORKER_URL,
                "bindings": [
                    { "name": "NACHO_SESSION", "class_name": "NachoSessionDo" },
                    { "name": "NACHO_STORAGE", "bucket_name": "nacho-storage" }
                ]
            })
        } else if let Some(after) = cmd.split("cf r2 objects put ").nth(1) {
            let key = after.split_whitespace().next().unwrap_or_default();
            if let Some(stdin) = req["stdin"].as_str()
                && let Some((_, body)) = stdin.split_once('\n')
                && let Ok(proof) = serde_json::from_str::<Value>(body)
            {
                self.cloud.set_r2_challenge(key.to_owned(), proof);
            }
            json!({ "ok": true })
        } else if cmd.contains("cf workers secret") {
            json!({ "ok": true })
        } else {
            return None;
        };
        Some(json!({
            "stdout": stdout.to_string(),
            "stderr": "",
            "exit_code": 0,
        }))
    }
}

impl PluginInstance for BoundaryWorkspacePlugin {
    fn describe(&self) -> Manifest {
        self.inner.describe()
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        self.inner.mount(ctx, config)
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        self.inner.unmount()
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service == services::FS_LOCAL {
                if let Ok(val) = input.parse_json::<Value>() {
                    let root = val["root"].as_str().unwrap_or_default();
                    let path = val["path"].as_str().unwrap_or_default();
                    if method == "read" {
                        self.spy.record_read(root, path);
                    } else if method == "list" {
                        self.spy.record_list(root);
                    }
                }
            } else if service == services::SHELL_LOCAL && method == "run" {
                let req: Value = input.parse_json()?;
                if let Some(mocked) = self.maybe_handle_cf_cli(&req) {
                    return Payload::json(&mocked);
                }
            }
            self.inner.invoke_service(service, method, input).await
        })
    }
}

pub fn create_fake_appimage_mount_dir(base: &Path) -> Result<PathBuf, String> {
    let usr = base.join("usr");
    let bin = usr.join("bin");
    std::fs::create_dir_all(&bin).map_err(|e| format!("create fake appimage dir: {e}"))?;
    std::fs::write(bin.join("nacho-gpui"), b"appimage-binary")
        .map_err(|e| format!("write fake binary: {e}"))?;
    Ok(usr)
}
