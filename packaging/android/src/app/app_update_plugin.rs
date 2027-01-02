use super::installer;
use crate::updater::{self, Installed, Latest, settings};
use nacho_contracts::{
    app_update::{CheckUpdateReq, InstallUpdateRes},
    services, topics,
};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::json;
use std::{sync::Arc, time::Instant};
use tokio::sync::{Mutex, watch};

type Release = Result<Option<Latest>, &'static str>;

pub(super) struct AndroidAppUpdatePlugin {
    local: Arc<Installed>,
    cache: Mutex<Option<(Instant, Release)>>,
    context: Mutex<Option<Context>>,
}

impl AndroidAppUpdatePlugin {
    pub(super) fn new(local: Arc<Installed>) -> Self {
        Self {
            local,
            cache: Mutex::default(),
            context: Mutex::default(),
        }
    }

    async fn release(&self, background: bool) -> Result<Option<Latest>, KernelError> {
        if !self.local.automatic() {
            return Ok(None);
        }
        let mut cache = self.cache.lock().await;
        let result = if let Some((at, release)) = cache.as_ref()
            && settings::use_cache(background, at.elapsed())
        {
            release.clone()
        } else {
            let release = updater::check(&self.local).await;
            *cache = Some((Instant::now(), release.clone()));
            release
        };
        result.map_err(|message| KernelError::plugin("check_update", message))
    }

    async fn progress(&self, message: String) {
        let data = json!({"kind":"updates", "app_update_progress":message});
        if let Ok(payload) = Payload::json(&data)
            && let Some(ctx) = self.context.lock().await.clone()
        {
            let _ = ctx.emit(topics::UPDATES_CHANGED, payload).await;
        }
    }

    async fn download(&self, release: Latest) -> Result<(), KernelError> {
        let (send, mut progress) = watch::channel(0);
        let download = async move {
            updater::download(&self.local, release, |percent| {
                send.send_replace(percent);
            })
            .await
        };
        let report = async {
            let mut last = 0;
            self.progress("Downloading 0%".into()).await;
            while progress.changed().await.is_ok() {
                let percent = *progress.borrow_and_update();
                if percent.abs_diff(last) >= 5 || percent == 100 {
                    self.progress(format!("Downloading {percent}%")).await;
                    last = percent;
                }
            }
        };
        let (result, ()) = tokio::join!(download, report);
        result.map_err(|message| KernelError::plugin("download", message))
    }

    async fn install(&self) -> Result<InstallUpdateRes, KernelError> {
        if !self.local.automatic() {
            return Err(KernelError::plugin(
                "unsupported",
                "Debug build — install updates manually.",
            ));
        }
        let _guard = updater::INSTALL
            .try_lock()
            .map_err(|_| KernelError::plugin("busy", "Installation already in progress."))?;
        if !installer::allowed_async()
            .await
            .map_err(|_| KernelError::plugin("settings", "Could not open install settings."))?
        {
            return Err(KernelError::plugin(
                "permission_required",
                "Allow installs from this source in Android settings, then tap Install again.",
            ));
        }
        let release = self
            .release(true)
            .await?
            .ok_or_else(|| KernelError::plugin("no_update", "Release no longer available."))?;
        let installed_version = release.version_name.clone();
        self.download(release).await?;
        self.progress("Waiting for Android installer…".into()).await;
        installer::commit(&self.local)
            .await
            .map_err(|message| KernelError::plugin("install", message))?;
        Ok(InstallUpdateRes {
            installed_version,
            restarted: false,
            message: "Update installed.".into(),
        })
    }
}

impl PluginInstance for AndroidAppUpdatePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.android.app-update".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![services::APP_UPDATE.into()],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::APP_UPDATE)?;
            *self.context.lock().await = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.context.lock().await.take();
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
            if service != services::APP_UPDATE {
                return Err(KernelError::ServiceNotFound(service.into()));
            }
            match method {
                "get_environment" => Payload::json(&settings::environment(&self.local)),
                "check_update" => {
                    let req: CheckUpdateReq = input.parse_json()?;
                    let release = self.release(req.background).await?;
                    Payload::json(&settings::checked(&self.local, release.as_ref()))
                }
                "install_update" => Payload::json(&self.install().await?),
                _ => Err(KernelError::plugin("unknown_method", method)),
            }
        })
    }
}
