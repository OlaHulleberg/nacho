use super::{Credentials, HostBackend, device};
use nacho_contracts::{
    runtime::{ListRuntimesRes, RuntimeReadiness},
    services,
};
use nacho_gpui::{UiTransport, recovery_notice};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{broadcast::error::RecvError, oneshot, watch};

const SERVICE: &str = "service.runtime.cloudflare";

impl PluginInstance for device::Observer {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.android.session-observer".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe(device::UNAUTHORIZED)?;
            ctx.subscribe(device::SIGNED_OUT)?;
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.report(topic, &data.parse_json()?);
            Ok(())
        })
    }
}

pub(super) struct Mounted {
    pub kernel: Kernel,
    pub backend: HostBackend,
    pub signals: oneshot::Receiver<device::SessionSignal>,
    pub origin: String,
    pub notice: Option<String>,
}

async fn ready(kernel: &Kernel) -> Result<bool, KernelError> {
    let payload = kernel
        .call_service(services::RUNTIMES, "list", Payload::empty())
        .await?;
    let list: ListRuntimesRes = payload.parse_json()?;
    Ok(list
        .runtimes
        .iter()
        .any(|r| r.id == "cloudflare" && r.readiness == RuntimeReadiness::Ready))
}

async fn enroll(
    kernel: &Kernel,
    credentials: &mut Credentials,
    root: &Path,
) -> Result<(), KernelError> {
    let input = json!({"api_token":credentials.token,"worker_url":credentials.origin,"device_id":credentials.device_id});
    let response = kernel
        .call_service(SERVICE, "adopt_device", Payload::json(&input)?)
        .await?;
    let value: Value = response.parse_json()?;
    credentials.device_id = value["device_id"].as_str().map(str::to_owned);
    if credentials.device_id.is_none() {
        return Err(KernelError::plugin("missing_device", "No device ID"));
    }
    device::save(root, credentials).map_err(|_| KernelError::plugin("save", "Cannot save device"))
}

async fn connect(
    kernel: &Kernel,
    credentials: &mut Credentials,
    root: &Path,
    fresh: bool,
) -> Result<oneshot::Receiver<device::SessionSignal>, KernelError> {
    if fresh || credentials.device_id.is_none() || !ready(kernel).await.unwrap_or(false) {
        enroll(kernel, credentials, root).await?;
    }
    let id = credentials
        .device_id
        .as_deref()
        .ok_or_else(|| KernelError::plugin("missing_device", "No device ID"))?;
    let (observer, signals) = device::Observer::channel(&credentials.origin, id);
    kernel
        .register_plugin(Arc::new(observer), Payload::empty())
        .await?;
    Ok(signals)
}

pub(super) async fn start(
    root: PathBuf,
    mut credentials: Credentials,
    fresh: bool,
    local: Option<Arc<crate::updater::Installed>>,
) -> Result<Mounted, String> {
    if fresh {
        device::forget(&root).map_err(|_| "Could not reset private storage.")?;
        device::save(&root, &credentials)
            .map_err(|_| "Could not save login. Revoke this device on desktop and pair again.")?;
    }
    let profile = root.join("nacho");
    let db = profile.join("nacho.sqlite");
    let files = profile.join("files");
    let cache = profile.join("wasm-cache");
    for path in [&files, &cache] {
        std::fs::create_dir_all(path).map_err(|_| "Could not prepare private storage.")?;
    }
    let app_update = local.map(|app| {
        Arc::new(super::app_update_plugin::AndroidAppUpdatePlugin::new(app))
            as Arc<dyn PluginInstance>
    });
    let (kernel, rpc) =
        nacho_host_local::boot_cloud_kernel_with_app_update(&db, &files, &cache, app_update)
            .await
            .map_err(|_| "Could not start Nacho.")?;
    let signals = match connect(&kernel, &mut credentials, &root, fresh).await {
        Ok(signals) => signals,
        Err(error) => {
            stop(kernel, false).await;
            if matches!(error, KernelError::Plugin { ref code, .. } if code == "device_unauthorized")
            {
                device::forget(&root).map_err(|_| "Could not clear private storage.")?;
                return Err("Device access expired or revoked. Pair this phone again.".into());
            }
            return Err(
                "Could not connect to Nacho Cloud. Check your connection and restart Nacho.".into(),
            );
        }
    };
    let updates = notifications(rpc.subscribe_notifications());
    let transport = UiTransport::InProcess {
        kernel: kernel.clone(),
    };
    let notice = recovery_notice(&transport).await;
    Ok(Mounted {
        kernel,
        backend: HostBackend { transport, updates },
        signals,
        origin: credentials.origin,
        notice,
    })
}

fn notifications<T: Clone + Send + 'static>(
    mut notifications: tokio::sync::broadcast::Receiver<T>,
) -> watch::Receiver<u64> {
    let (tx, updates) = watch::channel(0u64);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                event = notifications.recv() => match event {
                    Err(RecvError::Closed) => break,
                    _ => tx.send_modify(|n| *n = n.wrapping_add(1)),
                }
            }
        }
    });
    updates
}

pub(super) async fn stop(kernel: Kernel, sign_out: bool) {
    if sign_out {
        let request = kernel.call_service(SERVICE, "sign_out", Payload::empty());
        let _ = tokio::time::timeout(Duration::from_secs(2), request).await;
    }
    for plugin in kernel.status().plugins {
        let _ = kernel.unload(&plugin.id).await;
    }
}
