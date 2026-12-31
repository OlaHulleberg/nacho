use super::{Credentials, HostBackend, device};
use nacho_contracts::ui::{UiClientContext, UiSnapshot};
use nacho_gpui::{UiTransport, recovery_notice};
use nacho_host_local::BootGate;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{broadcast::error::RecvError, mpsc, watch};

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
    pub snapshot: UiSnapshot,
    pub setup: Option<tokio::task::JoinHandle<()>>,
    pub backend: HostBackend,
    pub signals: mpsc::UnboundedReceiver<device::SessionSignal>,
    pub origin: String,
    pub notice: Option<String>,
}

pub(super) use device::StartError;

async fn needs_setup(
    gate: &BootGate,
    kernel: &Kernel,
    credentials: &mut Credentials,
    root: &Path,
) -> Result<bool, StartError> {
    let request = Payload::json(&json!({"api_token":credentials.token}))?;
    let read = || kernel.call_service(SERVICE, "device_identity", request.clone());
    let response = match read().await {
        Err(KernelError::Plugin { code, .. }) if code == "unknown_method" => {
            log::error!("device_identity: unknown_method; restoring bundled runtime");
            nacho_host_local::server::restore_cloud_runtime(kernel, gate).await?;
            read().await
        }
        result => result,
    };
    let identity: Value = response
        .inspect_err(|e| device::log_failure("device_identity", e))?
        .parse_json()?;
    device::needs_setup(root, credentials, &identity)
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

async fn prepare(
    kernel: &Kernel,
    credentials: &Credentials,
    setup: bool,
    client: &UiClientContext,
) -> Result<Prepared, StartError> {
    let (observer, signals) = device::Observer::channel(
        &credentials.origin,
        credentials.device_id.as_deref().unwrap_or_default(),
    );
    let sender = observer.tx.clone();
    kernel
        .register_plugin(Arc::new(super::browser_auth::AndroidBrowserAuthPlugin), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(observer), Payload::empty())
        .await?;
    let transport = UiTransport::InProcess {
        kernel: kernel.clone(),
    };
    let snapshot = transport
        .get_ui_snapshot_with_context(client)
        .await
        .map_err(|error| {
            use nacho_host_local::client::ClientError;
            match error {
                ClientError::Kernel(_) => log::error!("Saved UI snapshot: kernel call failed"),
                ClientError::Decode(_) => log::error!("Saved UI snapshot: invalid payload"),
                ClientError::Rpc { code, .. } => log::error!("Saved UI snapshot: RPC {code}"),
                ClientError::HttpStatus { status, .. } => {
                    log::error!("Saved UI snapshot: HTTP {status}")
                }
                ClientError::Network(_) => log::error!("Saved UI snapshot: network failure"),
            }
            "Could not open the saved view."
        })?;
    if snapshot.root.is_none() {
        return Err("No saved view available.".into());
    }
    Ok(Prepared {
        snapshot,
        transport,
        signals,
        setup: setup.then_some(sender),
    })
}

struct Prepared {
    snapshot: UiSnapshot,
    transport: UiTransport,
    signals: mpsc::UnboundedReceiver<device::SessionSignal>,
    setup: Option<mpsc::UnboundedSender<device::SessionSignal>>,
}

fn schedule_setup(
    kernel: Kernel,
    gate: Arc<BootGate>,
    root: PathBuf,
    mut credentials: Credentials,
    sender: mpsc::UnboundedSender<device::SessionSignal>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        gate.wait().await;
        if let Err(error) = enroll(&kernel, &mut credentials, &root).await {
            let signal = match StartError::from(error) {
                StartError::Revoked => device::SessionSignal::Unauthorized,
                _ => device::SessionSignal::SetupFailed,
            };
            let _ = sender.send(signal);
        }
    })
}

fn prepare_storage(
    root: &Path,
    credentials: &Credentials,
    fresh: bool,
) -> Result<(PathBuf, PathBuf, PathBuf), StartError> {
    if fresh {
        device::forget(root).map_err(|_| "Could not reset private storage.")?;
        device::save(root, credentials)
            .map_err(|_| "Could not save login. Revoke this device on desktop and pair again.")?;
    }
    let profile = root.join("nacho");
    let files = profile.join("files");
    std::fs::create_dir_all(&files).map_err(|_| "Could not prepare private storage.")?;
    Ok((
        profile.join("nacho.sqlite"),
        files,
        profile.join("wasm-cache"),
    ))
}

pub(super) async fn start(
    root: PathBuf,
    mut credentials: Credentials,
    fresh: bool,
    local: Option<Arc<crate::updater::Installed>>,
    client: UiClientContext,
) -> Result<Mounted, StartError> {
    let (db, files, cache) = prepare_storage(&root, &credentials, fresh)?;
    let app_update = local.map(|app| {
        Arc::new(super::app_update_plugin::AndroidAppUpdatePlugin::new(app))
            as Arc<dyn PluginInstance>
    });
    let gate = Arc::new(BootGate::closed());
    let (kernel, rpc) = nacho_host_local::boot_cloud_kernel_with_options(
        &db,
        &files,
        &cache,
        app_update,
        gate.clone(),
    )
    .await
    .map_err(|error| {
        device::log_failure("Boot cloud kernel", &error);
        "Could not start Nacho."
    })?;
    let updates = notifications(rpc.subscribe_notifications());
    let prepared = async {
        let setup = fresh || needs_setup(&gate, &kernel, &mut credentials, &root).await?;
        prepare(&kernel, &credentials, setup, &client).await
    }
    .await;
    let Prepared {
        snapshot,
        transport,
        signals,
        setup,
    } = match prepared {
        Ok(result) => result,
        Err(error) => {
            stop(kernel, false).await;
            return Err(error);
        }
    };
    let notice = recovery_notice(&transport).await;
    let origin = credentials.origin.clone();
    let setup =
        setup.map(|sender| schedule_setup(kernel.clone(), gate.clone(), root, credentials, sender));
    Ok(Mounted {
        kernel,
        backend: HostBackend {
            gate,
            transport,
            updates,
        },
        signals,
        snapshot,
        setup,
        origin,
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
