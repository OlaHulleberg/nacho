pub mod observe;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use nacho_contracts::services;
use nacho_contracts::ui::UiActionReq;
use nacho_host_local::diagnostics::{DEFAULT_MAX_LOG_BYTES, default_data_dir};
use nacho_host_local::{
    DiagnosticLogLayer, HostBootOverrides, LocalHttpPlugin, boot_full_kernel_with_options,
    boot_full_kernel_with_overrides, default_host_dispatch_policy,
};
use nacho_kernel::{Kernel, Payload};
use rpc_acp::RpcAcpPlugin;
use serde_json::{Value, json};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::harness::boundary::{
    AppImageEnvSim, BoundaryEnvPlugin, BoundaryHttpPlugin, BoundaryWorkspacePlugin,
    WorkspaceAccessSpy,
};
use crate::harness::invariants::{DiagnosticsMonitor, InvariantReport};
use crate::harness::mock_cloud::{MOCK_WORKER_URL, MockCloudServer};
use crate::harness::wasm_plugins::{
    WasmPluginBundle, WasmPluginSpec, build_wasm_bytes, install_wasm_batch, load_wasm_plugin,
    reload_wasm_plugin,
};

pub use observe::ObserveView;

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_DIAG_PATH: OnceLock<PathBuf> = OnceLock::new();

fn ensure_tracing_path(preferred: PathBuf) -> PathBuf {
    ACTIVE_DIAG_PATH
        .get_or_init(|| {
            let filter =
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
            let fmt_layer = tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(filter);
            let diag_layer = DiagnosticLogLayer::new(preferred.clone(), DEFAULT_MAX_LOG_BYTES);
            let _ = tracing_subscriber::registry()
                .with(fmt_layer)
                .with(diag_layer)
                .try_init();
            preferred
        })
        .clone()
}

#[derive(Clone, Default)]
pub struct HermeticConfig {
    pub profile_dir: Option<PathBuf>,
    pub cloud: Option<Arc<MockCloudServer>>,
    pub appimage_env: AppImageEnvSim,
}

enum DriverMode {
    Hermetic {
        cloud: Arc<MockCloudServer>,
        appimage_env: AppImageEnvSim,
        spy: WorkspaceAccessSpy,
    },
    Live,
}

pub struct AppDriver {
    pub kernel: Kernel,
    pub rpc: Arc<RpcAcpPlugin>,
    pub profile_dir: PathBuf,
    pub db_path: PathBuf,
    pub diagnostics: DiagnosticsMonitor,
    owns_dir: bool,
    mode: DriverMode,
}

impl AppDriver {
    pub async fn start_hermetic(cfg: HermeticConfig) -> Result<Self, String> {
        let cloud = match cfg.cloud {
            Some(existing) => existing,
            None => Arc::new(MockCloudServer::start().await?),
        };
        let (profile_dir, owns_dir) = resolve_profile_dir(cfg.profile_dir)?;
        let db_path = profile_dir.join("nacho.sqlite");
        let diag_candidate = if owns_dir {
            std::env::temp_dir().join(format!("nacho-e2e-diag-{}.jsonl", std::process::id()))
        } else {
            profile_dir.join("diagnostics.jsonl")
        };
        let diag_path = ensure_tracing_path(diag_candidate);
        let diagnostics = DiagnosticsMonitor::new(diag_path);
        let spy = WorkspaceAccessSpy::default();
        let (kernel, rpc) = boot_hermetic_kernel(&db_path, &cloud, &cfg.appimage_env, &spy).await?;
        Ok(Self {
            kernel,
            rpc,
            profile_dir,
            db_path,
            diagnostics,
            owns_dir,
            mode: DriverMode::Hermetic {
                cloud,
                appimage_env: cfg.appimage_env,
                spy,
            },
        })
    }

    pub async fn start_live(profile_dir: PathBuf) -> Result<Self, String> {
        ensure_not_default_live_dir(&profile_dir)?;
        std::fs::create_dir_all(&profile_dir)
            .map_err(|e| format!("create live profile dir: {e}"))?;
        let db_path = profile_dir.join("nacho.sqlite");
        let diag_path = ensure_tracing_path(profile_dir.join("diagnostics.jsonl"));
        let diagnostics = DiagnosticsMonitor::new(diag_path);
        let (kernel, rpc) = boot_full_kernel_with_options(Some(&db_path), false)
            .await
            .map_err(|e| format!("boot live kernel: {e}"))?;
        Ok(Self {
            kernel,
            rpc,
            profile_dir,
            db_path,
            diagnostics,
            owns_dir: false,
            mode: DriverMode::Live,
        })
    }

    pub async fn restart(&mut self) -> Result<(), String> {
        let (kernel, rpc) = match &self.mode {
            DriverMode::Hermetic {
                cloud,
                appimage_env,
                spy,
            } => boot_hermetic_kernel(&self.db_path, cloud, appimage_env, spy).await?,
            DriverMode::Live => boot_full_kernel_with_options(Some(&self.db_path), false)
                .await
                .map_err(|e| format!("restart live kernel: {e}"))?,
        };
        self.kernel = kernel;
        self.rpc = rpc;
        Ok(())
    }

    pub fn cloud(&self) -> Option<&Arc<MockCloudServer>> {
        match &self.mode {
            DriverMode::Hermetic { cloud, .. } => Some(cloud),
            DriverMode::Live => None,
        }
    }

    pub fn workspace_spy(&self) -> Option<&WorkspaceAccessSpy> {
        match &self.mode {
            DriverMode::Hermetic { spy, .. } => Some(spy),
            DriverMode::Live => None,
        }
    }

    pub async fn observe(&self, view: ObserveView) -> Result<Value, String> {
        observe::observe(&self.kernel, view).await
    }

    pub async fn act(
        &self,
        service: &str,
        action_id: &str,
        payload: Value,
    ) -> Result<Value, String> {
        let req = UiActionReq {
            surface_id: "driver".to_owned(),
            plugin_id: String::new(),
            service: service.to_owned(),
            action_id: action_id.to_owned(),
            payload,
        };
        self.call(
            services::UI,
            "dispatch_action",
            serde_json::to_value(req).map_err(|e| format!("encode UiActionReq: {e}"))?,
        )
        .await
    }

    pub async fn call(&self, service: &str, method: &str, input: Value) -> Result<Value, String> {
        let payload = if input.is_null() {
            Payload::empty()
        } else {
            Payload::json(&input).map_err(|e| format!("encode {service}.{method}: {e}"))?
        };
        let out = self
            .kernel
            .call_service(service, method, payload)
            .await
            .map_err(|e| format!("{service}.{method} failed: {e}"))?;
        if out.body.is_empty() {
            return Ok(Value::Null);
        }
        out.parse_json()
            .map_err(|e| format!("decode {service}.{method} response: {e}"))
    }

    pub async fn wait_for<T, F, Fut>(
        &self,
        timeout: Duration,
        label: &str,
        mut check: F,
    ) -> Result<T, String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<Option<T>, String>>,
    {
        let start = Instant::now();
        loop {
            if let Some(value) = check().await? {
                return Ok(value);
            }
            if start.elapsed() >= timeout {
                let summary = self
                    .observe(ObserveView::Summary)
                    .await
                    .unwrap_or_else(|e| json!({ "observe_error": e }));
                return Err(format!(
                    "Timed out after {}ms waiting for {label}. Current summary: {summary}",
                    timeout.as_millis()
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn complete_cloud_onboarding(&self) -> Result<(), String> {
        let disc = self
            .act("service.ui.onboarding", "discover", json!({}))
            .await?;
        if disc["ok"] != true {
            return Err(format!("onboarding discover failed: {disc}"));
        }
        let sync = self.act("service.ui.onboarding", "sync", json!({})).await?;
        if sync["ok"] != true {
            return Err(format!("onboarding sync failed: {sync}"));
        }
        let ob = self.observe(ObserveView::Onboarding).await?;
        if ob["active"] == true {
            let _ = self.act("service.ui.onboarding", "finish", json!({})).await;
        }
        Ok(())
    }

    pub async fn enroll_with_pair_code(&self, pair_code: &str) -> Result<Value, String> {
        let res = self
            .call(
                "service.runtime.cloudflare",
                "enroll_existing_account",
                json!({
                    "pair_code": pair_code,
                    "worker_url": MOCK_WORKER_URL,
                    "device_name": "Device B",
                    "deployment_id": "b".repeat(32),
                }),
            )
            .await?;
        let _ = self.act("service.ui.onboarding", "finish", json!({})).await;
        Ok(res)
    }

    pub async fn ready_providers(&self) -> Result<Vec<String>, String> {
        let state = observe::get_providers(&self.kernel).await?;
        Ok(observe::ready_provider_ids(&state))
    }

    pub async fn load_wasm(&self, spec: &WasmPluginSpec) -> Result<Value, String> {
        let bytes = build_wasm_bytes(spec)?;
        load_wasm_plugin(&self.kernel, &bytes).await
    }

    pub async fn reload_wasm(&self, spec: &WasmPluginSpec, bytes: &[u8]) -> Result<Value, String> {
        reload_wasm_plugin(&self.kernel, spec.plugin_id, bytes).await
    }

    pub async fn install_batch(&self, items: &[WasmPluginBundle]) -> Result<Value, String> {
        install_wasm_batch(&self.kernel, items).await
    }

    pub fn diagnostics_report(&self) -> InvariantReport {
        self.diagnostics.evaluate(self.workspace_spy())
    }

    pub fn assert_invariants(&self) -> Result<(), String> {
        let report = self.diagnostics_report();
        if report.ok {
            Ok(())
        } else {
            Err(format!(
                "Invariant violations ({}):\n{}",
                report.violations.len(),
                report.violations.join("\n")
            ))
        }
    }
}

impl Drop for AppDriver {
    fn drop(&mut self) {
        if self.owns_dir {
            let _ = std::fs::remove_dir_all(&self.profile_dir);
        }
    }
}

async fn boot_hermetic_kernel(
    db_path: &Path,
    cloud: &Arc<MockCloudServer>,
    appimage_env: &AppImageEnvSim,
    spy: &WorkspaceAccessSpy,
) -> Result<(Kernel, Arc<RpcAcpPlugin>), String> {
    let raw_http = Arc::new(LocalHttpPlugin::new());
    let wrapped_http = Arc::new(BoundaryHttpPlugin::new(Arc::clone(&raw_http), cloud));
    let overrides = HostBootOverrides {
        http_plugin: Some((raw_http, wrapped_http)),
        env_plugin: Some(Arc::new(BoundaryEnvPlugin::new(appimage_env.clone()))),
        workspace_plugin: Some(Arc::new(BoundaryWorkspacePlugin::new(
            Arc::clone(cloud),
            spy.clone(),
        ))),
    };
    boot_full_kernel_with_overrides(
        Some(db_path),
        false,
        default_host_dispatch_policy(),
        overrides,
    )
    .await
    .map_err(|e| format!("boot hermetic kernel: {e}"))
}

fn resolve_profile_dir(explicit: Option<PathBuf>) -> Result<(PathBuf, bool), String> {
    if let Some(dir) = explicit {
        ensure_not_default_live_dir(&dir)?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("create profile dir: {e}"))?;
        return Ok((dir, false));
    }
    let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("nacho-e2e-{pid}-{id}"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("create temp e2e dir: {e}"))?;
    Ok((dir, true))
}

fn ensure_not_default_live_dir(dir: &Path) -> Result<(), String> {
    let default_dir = default_data_dir();
    if dir == default_dir || dir.starts_with(&default_dir) {
        return Err(format!(
            "Refusing to run against default user profile directory: {}",
            default_dir.display()
        ));
    }
    Ok(())
}
