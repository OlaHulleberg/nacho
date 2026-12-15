use super::*;
use crate::dispatch::{RETIRING, STAGE};

pub struct BatchOptions<T> {
    pub context: Arc<T>,
    pub defer_if_busy: bool,
}

struct Stage {
    kernel: Kernel,
    revision: u64,
    closed: bool,
    candidates: Vec<PluginSlot>,
    previous: Vec<PluginSlot>,
}

impl Kernel {
    pub async fn replace_batch<T: std::any::Any + Send + Sync>(
        &self,
        instances: Vec<Arc<dyn PluginInstance>>,
        context: Arc<T>,
        validate: impl Future<Output = Result<(), KernelError>>,
        commit: impl FnOnce() -> Result<(), KernelError> + Send + 'static,
    ) -> Result<(), KernelError> {
        let options = BatchOptions {
            context,
            defer_if_busy: false,
        };
        self.replace_batch_with_options(instances, options, validate, commit)
            .await?;
        Ok(())
    }

    pub async fn replace_batch_with_options<T: std::any::Any + Send + Sync>(
        &self,
        instances: Vec<Arc<dyn PluginInstance>>,
        options: BatchOptions<T>,
        validate: impl Future<Output = Result<(), KernelError>>,
        commit: impl FnOnce() -> Result<(), KernelError> + Send + 'static,
    ) -> Result<bool, KernelError> {
        let committed = STAGE
            .scope(Some(options.context), async {
                let mut stage = Stage::begin(self)?;
                for instance in instances {
                    stage.mount(instance).await?;
                }
                stage.check_dependencies()?;
                validate.await?;
                tokio::task::spawn_blocking(move || {
                    let kernel = stage.kernel.clone();
                    let _exclusive = if options.defer_if_busy {
                        let Some(guard) = kernel.try_hot_swap() else {
                            return Ok(false);
                        };
                        Some(guard)
                    } else {
                        None
                    };
                    stage.publish(commit)?;
                    Ok(true)
                })
                .await
                .map_err(|e| KernelError::plugin("commit", e.to_string()))?
            })
            .await?;
        if committed {
            self.reconcile().await;
        }
        Ok(committed)
    }
}

impl Stage {
    fn begin(kernel: &Kernel) -> Result<Self, KernelError> {
        let mut reg = kernel.inner.write_reg();
        if reg.staged.is_some() {
            return Err(KernelError::plugin(
                "busy",
                "another plugin update is in progress",
            ));
        }
        reg.staged = Some(reg.live.clone());
        Ok(Self {
            kernel: kernel.clone(),
            closed: false,
            revision: reg.revision,
            candidates: Vec::new(),
            previous: Vec::new(),
        })
    }

    fn prepare(&mut self, instance: Arc<dyn PluginInstance>) -> Result<PluginSlot, KernelError> {
        let manifest = instance.describe();
        let id = &manifest.id;
        if id.trim().is_empty() || self.candidates.iter().any(|slot| slot.manifest.id == *id) {
            return Err(KernelError::plugin(
                "invalid_batch",
                format!("empty or duplicate plugin ID: {id}"),
            ));
        }
        let mut reg = self.kernel.inner.write_reg();
        let mut config = Payload::empty();
        let mut disabled = false;
        if let Some(old) = reg.plugins.remove(id) {
            config = old.config.clone();
            disabled = old.state == PluginState::Disabled;
            reg.services.retain(|_, entry| entry.owner != *id);
            for entries in reg.subscriptions.values_mut() {
                entries.retain(|entry| !Arc::ptr_eq(&entry.instance, &old.instance));
            }
            for entries in reg.interceptors.values_mut() {
                entries.retain(|entry| !Arc::ptr_eq(&entry.instance, &old.instance));
            }
            self.previous.push(old);
        }
        let root = reg.scopes.root();
        let slot = PluginSlot {
            lane: self.kernel.inner.make_lane(id, &instance),
            instance,
            config,
            active_scope: if disabled {
                None
            } else {
                Some(reg.scopes.fork(root)?)
            },
            state: if disabled {
                PluginState::Disabled
            } else {
                PluginState::Active
            },
            manifest,
        };
        reg.plugins.insert(slot.manifest.id.clone(), slot.clone());
        self.candidates.push(slot.clone());
        Ok(slot)
    }

    async fn mount(&mut self, instance: Arc<dyn PluginInstance>) -> Result<(), KernelError> {
        let slot = self.prepare(instance)?;
        if let Some(scope) = slot.active_scope {
            let id = &slot.manifest.id;
            let ctx = self.kernel.make_context(scope, id, &slot.instance);
            slot.instance
                .mount(ctx, slot.config)
                .await
                .map_err(|err| KernelError::plugin("mount_failed", format!("{id}: {err}")))?;
        }
        Ok(())
    }

    fn check_dependencies(&self) -> Result<(), KernelError> {
        let reg = self.kernel.inner.read_reg();
        for slot in reg
            .plugins
            .values()
            .filter(|slot| slot.state == PluginState::Active)
        {
            let missing = reg.missing_requires(&slot.manifest);
            if !missing.is_empty() {
                return Err(KernelError::plugin(
                    "missing_dependency",
                    format!("{} requires {missing:?}", slot.manifest.id),
                ));
            }
        }
        for slot in &self.candidates {
            if slot.active_scope.is_none() {
                continue;
            }
            for service in &slot.manifest.provides {
                if reg
                    .services
                    .get(service)
                    .is_none_or(|entry| entry.owner != slot.manifest.id)
                {
                    return Err(KernelError::plugin(
                        "missing_service",
                        format!("{} did not register {service}", slot.manifest.id),
                    ));
                }
            }
        }
        Ok(())
    }

    fn publish(
        &mut self,
        commit: impl FnOnce() -> Result<(), KernelError>,
    ) -> Result<(), KernelError> {
        let inner = &self.kernel.inner;
        let _publication = inner.publication.lock().unwrap_or_else(|e| e.into_inner());
        let mut reg = inner.reg.write();
        if reg.revision != self.revision {
            return Err(KernelError::plugin(
                "conflict",
                "plugin registry changed during update",
            ));
        }
        let routes = reg
            .staged
            .take()
            .ok_or_else(|| KernelError::plugin("conflict", "stage closed"))?;
        self.closed = true;
        drop(reg);
        commit()?;
        let mut reg = inner.reg.write();
        for slot in &self.previous {
            if let Some(scope) = slot.active_scope {
                reg.close_mailbox(scope);
            }
        }
        reg.live = routes;
        reg.revision = reg.revision.wrapping_add(1);
        std::mem::swap(&mut self.candidates, &mut self.previous);
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.closed {
            self.kernel.inner.write_reg().staged = None;
        }
        for slot in self.candidates.drain(..).rev() {
            if let Some(scope) = slot.active_scope {
                self.kernel.inner.dispose_scope(scope);
                let Ok(handle) = tokio::runtime::Handle::try_current() else {
                    continue;
                };
                handle.spawn(RETIRING.scope((), async move {
                    if let Err(error) = slot.instance.unmount().await {
                        warn!(plugin = %slot.manifest.id, %error, "retired plugin cleanup failed");
                    }
                }));
            }
        }
    }
}
