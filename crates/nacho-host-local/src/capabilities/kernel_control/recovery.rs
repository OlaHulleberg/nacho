use super::*;

impl KernelControlPlugin {
    pub(crate) async fn apply_persisted_wasm(&self) {
        let records = load_persisted_records(&self.kernel).await;
        let meta = sync_persisted_meta_on_boot(&self.kernel, &records).await;
        set_persisted_cache(&self.persisted_cache, meta);
        if records.is_empty() {
            return;
        }
        let mut tasks: JoinSet<CompileOutcome> = JoinSet::new();
        let permits = Arc::new(Semaphore::new(4));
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
                Ok((id, Err(error))) => self.quarantine(&id, saved.get(&id), error),
                Err(error) => tracing::warn!(%error,"WASM compilation failed"),
            }
        }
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
                    self.quarantine(&id, saved.get(&id), error);
                }
            }
        }
    }

    async fn restore_one(&self, record: &StoredWasmRecord) -> Result<(), KernelError> {
        let instance = restore(&self.kernel, self.loader.as_ref(), record).await?;
        self.activate(vec![instance], Vec::new(), None).await
    }

    fn quarantine(&self, id: &str, record: Option<&Arc<StoredWasmRecord>>, error: KernelError) {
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
        if let Err(error) = stage.commit(storage) {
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
    let bytes = decode_wasm(&rec.wasm_base64)?;
    if bytes.len() as u64 != rec.size_bytes || sha256_hex(&bytes) != rec.sha256 {
        return Err(KernelError::plugin(
            "corrupt_override",
            "size or checksum mismatch",
        ));
    }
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
