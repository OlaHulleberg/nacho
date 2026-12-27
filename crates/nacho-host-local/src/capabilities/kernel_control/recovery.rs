use super::*;

impl KernelControlPlugin {
    pub(crate) async fn apply_persisted_wasm(&self) {
        let records = load_persisted_records(&self.kernel, self.storage.as_deref()).await;
        if records.is_empty() {
            set_persisted_cache(&self.persisted_cache, BTreeMap::new());
            return;
        }
        let meta = sync_persisted_meta_on_boot(&self.kernel, &records).await;
        set_persisted_cache(&self.persisted_cache, meta);
        let mut tasks: JoinSet<CompileOutcome> = JoinSet::new();
        let permits = Arc::new(Semaphore::new(wasm_parallelism()));
        let mut saved = BTreeMap::new();
        for rec in records {
            let kernel = self.kernel.clone();
            let loader = self.loader.clone();
            let permits = permits.clone();
            let id = rec.plugin_id.clone();
            let rec = Arc::new(rec);
            saved.insert(id.clone(), rec.clone());
            tasks.spawn(async move {
                let _permit = permits.acquire().await;
                (id, restore(&kernel, loader.as_ref(), &rec).await)
            });
        }
        let mut instances = Vec::new();
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok((_, Ok(instance))) => instances.push(instance),
                Ok((id, Err(error))) => self.quarantine(&id, saved.get(&id), error).await,
                Err(error) => tracing::warn!(%error,"WASM compilation failed"),
            }
        }
        self.restore_candidates(instances, &saved).await;
    }

    async fn restore_candidates(
        &self,
        instances: Vec<Arc<dyn PluginInstance>>,
        saved: &BTreeMap<String, Arc<StoredWasmRecord>>,
    ) {
        let ordered = order_by_dependencies(instances);
        if ordered.is_empty() {
            return;
        }
        let ids: Vec<_> = ordered.iter().map(|i| i.describe().id).collect();
        if let Err(error) = self.activate(ordered, Vec::new(), None).await {
            tracing::warn!(%error,"Override set failed validation, isolating plugins");
            for id in ids {
                if let Some(record) = saved.get(&id)
                    && let Err(error) = self.restore_one(record).await
                {
                    self.quarantine(&id, saved.get(&id), error).await;
                }
            }
        }
    }

    async fn restore_one(&self, record: &StoredWasmRecord) -> Result<(), KernelError> {
        let instance = restore(&self.kernel, self.loader.as_ref(), record).await?;
        self.activate(vec![instance], Vec::new(), None).await
    }

    async fn quarantine(
        &self,
        id: &str,
        record: Option<&Arc<StoredWasmRecord>>,
        error: KernelError,
    ) {
        tracing::warn!(plugin=%id,%error,"Rejected saved override, keeping previous services");
        self.recovery
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("{id}: {error}"));
        let Some(storage) = &self.storage else {
            return;
        };
        let stage = KvStage::default();
        stage.delete(WASM_NAMESPACE, id);
        stage.delete(WASM_META_NAMESPACE, id);
        let rejected = json!({"reason":error.to_string(),"record":record.map(Arc::as_ref)});
        if let Ok(report) = activation::put("kernel_wasm_quarantine", id, &rejected) {
            stage.put(report);
        }
        let storage = storage.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || stage.commit(&storage))
            .await
            .map_err(|e| KernelError::plugin("storage", e.to_string()))
            .and_then(|r| r)
        {
            tracing::warn!(%error,"Could not persist quarantine");
        }
        remove_persisted_cache(&self.persisted_cache, id);
    }
}

async fn restore(
    kernel: &Kernel,
    loader: Option<&Arc<WasmtimeLoader>>,
    rec: &StoredWasmRecord,
) -> Result<Arc<dyn PluginInstance>, KernelError> {
    if rec
        .contracts_version
        .as_deref()
        .is_some_and(|version| version != CONTRACTS_VERSION)
    {
        return Err(KernelError::plugin(
            "incompatible_contracts",
            "host contracts changed",
        ));
    }
    let encoded = rec.wasm_base64.clone();
    let expected_size = rec.size_bytes;
    let expected_sha = rec.sha256.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        let bytes = decode_wasm(&encoded)?;
        if bytes.len() as u64 != expected_size || sha256_hex(&bytes) != expected_sha {
            return Err(KernelError::plugin(
                "corrupt_override",
                "size or checksum mismatch",
            ));
        }
        Ok(bytes)
    })
    .await
    .map_err(|err| KernelError::Loader(format!("wasm decode task failed: {err}")))??;
    let instance = load_wasm_instance(kernel, loader, &bytes).await?;
    let actual = instance.describe().id;
    if actual != rec.plugin_id {
        return Err(KernelError::PluginIdMismatch {
            expected: rec.plugin_id.clone(),
            actual,
        });
    }
    Ok(instance)
}
