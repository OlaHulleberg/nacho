use super::*;
use nacho_contracts::protocol::{PluginArtifact, PluginBatchReq, PluginBatchRes};
use nacho_contracts::ui::{UiSnapshot, UiSurface};
use nacho_kernel::kernel::BatchOptions;

#[derive(Default)]
pub(crate) struct PluginStage {
    pub(crate) timers: TimerStage,
    pub(crate) watches: WatchStage,
    pub(crate) kv: KvStage,
    ids: BTreeSet<String>,
    render_error: Mutex<Option<String>>,
}

impl PluginStage {
    fn prepare_writes(
        &self,
        records: Vec<StoredWasmRecord>,
        receipt: Option<KvPutReq>,
    ) -> Result<Vec<PersistedPluginEntry>, KernelError> {
        let mut entries = Vec::new();
        for record in records {
            let meta = record.meta();
            self.kv
                .put(put(WASM_NAMESPACE, &record.plugin_id, &record)?);
            self.kv
                .put(put(WASM_META_NAMESPACE, &record.plugin_id, &meta)?);
            self.kv.delete("kernel_wasm_quarantine", &record.plugin_id);
            entries.push(meta);
        }
        if let Some(receipt) = receipt {
            self.kv.put(receipt);
        }
        Ok(entries)
    }

    pub(crate) fn check_render(&self, id: &str, result: &Result<Payload, KernelError>) {
        if !self.ids.contains(id) {
            return;
        }
        let error = match result {
            Ok(payload) => payload.parse_json::<Option<UiSurface>>().err(),
            Err(KernelError::Plugin { code, .. }) if code == "unknown_method" => None,
            Err(KernelError::ServiceNotFound(_)) => None,
            Err(error) => Some(error.clone()),
        };
        if let Some(error) = error {
            self.render_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(|| format!("{id}: {error}"));
        }
    }

    async fn snapshot(kernel: &Kernel, bypass_cache: bool) -> Result<UiSnapshot, KernelError> {
        let req = Payload::json(&json!({
            "include_surfaces": false,
            "bypass_cache": bypass_cache,
        }))?;
        let response = kernel
            .call_service(services::UI, "get_snapshot", req)
            .await?;
        response.parse_json()
    }

    async fn needs_root(kernel: &Kernel) -> bool {
        let status = kernel.status();
        if !status.active_services.iter().any(|s| s == services::UI) {
            return false;
        }
        let disabled = status
            .plugins
            .iter()
            .any(|p| p.state == nacho_kernel::PluginState::Disabled);
        !disabled
            || !Self::snapshot(kernel, false)
                .await
                .is_ok_and(|snapshot| snapshot.root.is_none())
    }

    async fn validate(&self, kernel: &Kernel) -> Result<(), KernelError> {
        let snapshot = Self::snapshot(kernel, true).await?;
        if let Some(error) = self
            .render_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Err(KernelError::plugin("invalid_surface", error));
        }
        if snapshot.root.is_none() {
            return Err(KernelError::plugin(
                "empty_root",
                "No UI root rendered with the proposed plugins",
            ));
        }
        Ok(())
    }
}

impl KernelControlPlugin {
    pub(super) fn bundled_versions(&self) -> &HashMap<String, semver::Version> {
        self.bundled.get_or_init(|| {
            self.kernel
                .status()
                .plugins
                .into_iter()
                .filter_map(|plugin| {
                    Some((plugin.id, semver::Version::parse(&plugin.version).ok()?))
                })
                .collect()
        })
    }

    pub(super) fn check_version(&self, manifest: &Manifest) -> Result<(), KernelError> {
        let Some(native) = self.bundled_versions().get(&manifest.id) else {
            return Ok(());
        };
        let version = semver::Version::parse(&manifest.version)
            .map_err(|_| KernelError::plugin("invalid_version", manifest.id.clone()))?;
        if version.cmp_precedence(native).is_lt() {
            return Err(KernelError::plugin(
                "superseded_by_bundled",
                format!("{} {version} superseded by bundled {native}", manifest.id),
            ));
        }
        Ok(())
    }

    pub(super) async fn load_bytes(
        &self,
        bytes: Vec<u8>,
        expected: Option<String>,
    ) -> Result<Payload, KernelError> {
        let instance = load_wasm_instance(&self.kernel, self.loader.as_ref(), &bytes).await?;
        let manifest = instance.describe();
        self.check_version(&manifest)?;
        let id = manifest.id;
        if let Some(expected) = &expected
            && *expected != id
        {
            return Err(KernelError::PluginIdMismatch {
                expected: expected.clone(),
                actual: id,
            });
        }
        let reloaded = self.kernel.has_plugin(&id);
        let record = StoredWasmRecord {
            plugin_id: id.clone(),
            wasm_base64: STANDARD.encode(&bytes),
            sha256: sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
            contracts_version: Some(CONTRACTS_VERSION.to_owned()),
        };
        self.activate(vec![instance], vec![record], None).await?;
        if expected.is_some() {
            Payload::json(&json!({"reloaded":id}))
        } else {
            Payload::json(&json!({"plugin_id":id, "reloaded":reloaded}))
        }
    }

    pub(super) async fn install_batch(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: PluginBatchReq = input.parse_json()?;
        if req.plugins.is_empty() {
            return Err(KernelError::plugin("empty_batch", "no plugins supplied"));
        }
        if let Some(receipt) = &req.receipt {
            self.storage
                .as_ref()
                .ok_or_else(|| KernelError::plugin("storage", "atomic storage unavailable"))?
                .authorize_namespace(caller, &receipt.namespace)?;
        }
        if req.defer_if_busy && !self.kernel.is_idle() {
            return Payload::json(&PluginBatchRes {
                committed: false,
                deferred: true,
            });
        }
        let (instances, records) = self.prepare_artifacts(req.plugins).await?;
        let committed = self
            .activate_batch(instances, records, req.receipt, req.defer_if_busy)
            .await?;
        Payload::json(&PluginBatchRes {
            committed,
            deferred: !committed,
        })
    }

    async fn prepare_artifacts(
        &self,
        plugins: Vec<PluginArtifact>,
    ) -> Result<(Vec<Arc<dyn PluginInstance>>, Vec<StoredWasmRecord>), KernelError> {
        use futures_util::{StreamExt, stream};

        let mut prepared = vec![None; plugins.len()];
        let mut tasks = stream::iter(plugins.into_iter().enumerate())
            .map(|(idx, artifact)| async move { (idx, self.prepare_artifact(artifact).await) })
            .buffer_unordered(wasm_parallelism());
        while let Some((idx, result)) = tasks.next().await {
            prepared[idx] = Some(result?);
        }
        let mut instances = Vec::with_capacity(prepared.len());
        let mut records = Vec::with_capacity(prepared.len());
        for (record, instance) in prepared.into_iter().flatten() {
            records.push(record);
            instances.push(instance);
        }
        Ok((instances, records))
    }

    async fn prepare_artifact(
        &self,
        artifact: PluginArtifact,
    ) -> Result<(StoredWasmRecord, Arc<dyn PluginInstance>), KernelError> {
        let id = artifact.plugin_id;
        let min = artifact.min_contracts_version.trim();
        if !min.is_empty() && !compatible(min) {
            return Err(KernelError::plugin(
                "incompatible_host",
                format!("{id} requires contracts {min}, host has {CONTRACTS_VERSION}"),
            ));
        }
        let b64 = artifact.wasm_base64;
        let expected_sha = artifact.sha256;
        let id_clone = id.clone();
        let (bytes, b64, sha256) = tokio::task::spawn_blocking(move || {
            let bytes = decode_wasm(&b64)?;
            let actual_sha = sha256_hex(&bytes);
            if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
                return Err(KernelError::plugin("checksum_mismatch", id_clone));
            }
            Ok((bytes, b64, actual_sha))
        })
        .await
        .map_err(|err| KernelError::Loader(format!("wasm decode task failed: {err}")))??;
        let instance = load_wasm_instance(&self.kernel, self.loader.as_ref(), &bytes).await?;
        let manifest = instance.describe();
        if manifest.id != id || manifest.version != artifact.version {
            return Err(KernelError::plugin(
                "manifest_mismatch",
                format!(
                    "expected {id} {}, got {} {}",
                    artifact.version, manifest.id, manifest.version
                ),
            ));
        }
        self.check_version(&manifest)?;
        let record = StoredWasmRecord {
            plugin_id: id,
            wasm_base64: b64,
            sha256,
            size_bytes: bytes.len() as u64,
            contracts_version: Some(CONTRACTS_VERSION.to_owned()),
        };
        Ok((record, instance))
    }

    pub(super) async fn activate(
        &self,
        instances: Vec<Arc<dyn PluginInstance>>,
        records: Vec<StoredWasmRecord>,
        receipt: Option<KvPutReq>,
    ) -> Result<(), KernelError> {
        self.activate_batch(instances, records, receipt, false)
            .await?;
        Ok(())
    }

    async fn activate_batch(
        &self,
        instances: Vec<Arc<dyn PluginInstance>>,
        records: Vec<StoredWasmRecord>,
        receipt: Option<KvPutReq>,
        defer_if_busy: bool,
    ) -> Result<bool, KernelError> {
        let stage = Arc::new(PluginStage {
            ids: instances
                .iter()
                .map(|plugin| plugin.describe().id)
                .collect(),
            ..PluginStage::default()
        });
        let entries = stage.prepare_writes(records, receipt)?;
        let check_root = PluginStage::needs_root(&self.kernel).await;
        let options = BatchOptions {
            context: stage.clone(),
            defer_if_busy,
        };
        let commit = self.commit_stage(stage.clone(), entries);
        let batch = self.kernel.replace_batch_with_options(
            order_by_dependencies(instances),
            options,
            async {
                if self.storage.is_none() {
                    let probe = KvGetReq {
                        namespace: STORAGE_NAMESPACE.to_owned(),
                        key: DISABLED_KEY.to_owned(),
                    };
                    self.kernel
                        .call_service(services::STORAGE, "kv_get", Payload::json(&probe)?)
                        .await?;
                }
                if check_root {
                    stage.validate(&self.kernel).await?;
                }
                Ok(())
            },
            commit,
        );
        let committed = batch.await?;
        if committed {
            emit_ui_updated(&self.kernel).await;
        }
        Ok(committed)
    }

    fn commit_stage(
        &self,
        stage: Arc<PluginStage>,
        entries: Vec<PersistedPluginEntry>,
    ) -> impl FnOnce() -> Result<(), KernelError> + Send + 'static + use<> {
        let storage = self.storage.clone();
        let timers = self.timers.clone();
        let http = self.http.clone();
        let cache = self.persisted_cache.clone();
        move || {
            let storage = match storage.as_deref() {
                Some(storage) => storage,
                None => stage.kv.bound_storage()?,
            };
            stage.kv.commit(storage)?;
            if let Some(timers) = timers {
                stage.timers.publish(&timers, &stage.ids);
            }
            if let Some(http) = http {
                stage.watches.publish(&http, &stage.ids);
            }
            for entry in entries {
                upsert_persisted_cache(&cache, entry);
            }
            Ok(())
        }
    }
}

pub(super) fn put(
    namespace: &str,
    key: &str,
    value: &impl Serialize,
) -> Result<KvPutReq, KernelError> {
    Ok(KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: serde_json::to_value(value)
            .map_err(|e| KernelError::plugin("encode", e.to_string()))?,
    })
}

fn compatible(min: &str) -> bool {
    let parse = |s: &str| -> Option<[u64; 3]> {
        s.trim_start_matches('v')
            .split('.')
            .map(|part| part.parse().ok())
            .collect::<Option<Vec<_>>>()?
            .try_into()
            .ok()
    };
    matches!((parse(min),parse(CONTRACTS_VERSION)),(Some(required),Some(host)) if required <= host)
}
