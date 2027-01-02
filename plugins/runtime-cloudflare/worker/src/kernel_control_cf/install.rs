use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::plugin_abi::{
    PluginDescribe, PluginRecord, PluginScope, is_component_module, is_core_module,
};
use nacho_contracts::protocol::{
    PersistedPluginEntry, PersistedPluginsRes, PluginArtifact, PluginBatchReq, PluginBatchRes,
    PluginLoadReq, PluginReloadReq,
};
use nacho_contracts::storage::KvPutReq;
use nacho_contracts::{CONTRACTS_VERSION, services};
use nacho_kernel::{Caller, KernelError, Payload};
use serde_json::json;

use super::CfKernelControlPlugin;
use crate::plugin_cf::probe_describe;
use crate::plugin_store::{self, Failures, Registry, is_reserved, sha256_hex, valid_id};

enum Expected {
    Any,
    Id(String),
    Artifact { id: String, version: String },
}

struct Upload {
    expected: Expected,
    bytes: Vec<u8>,
    sha256: String,
}

#[derive(Default)]
struct Transaction {
    uploads: Vec<String>,
    records: Vec<PluginRecord>,
    committed: bool,
}

struct Written {
    record: PluginRecord,
    present: bool,
}

fn decode_module(encoded: &str) -> Result<Vec<u8>, KernelError> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| KernelError::plugin("invalid_base64", error.to_string()))?;
    if is_core_module(&bytes) {
        return Ok(bytes);
    }
    if is_component_module(&bytes) {
        return Err(KernelError::plugin(
            "component_unsupported",
            "Cloudflare runs core wasm plugins built for wasm32-unknown-unknown",
        ));
    }
    Err(KernelError::plugin(
        "invalid_wasm",
        "Not a WebAssembly core module",
    ))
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
    matches!((parse(min), parse(CONTRACTS_VERSION)), (Some(min), Some(host)) if min <= host)
}

fn check_id(plugin_id: &str) -> Result<(), KernelError> {
    if !valid_id(plugin_id) {
        return Err(KernelError::plugin(
            "invalid_plugin_id",
            format!("Invalid plugin id {plugin_id}"),
        ));
    }
    if is_reserved(plugin_id) {
        return Err(KernelError::plugin(
            "bundled_plugin",
            format!("{plugin_id} belongs to a bundled plugin"),
        ));
    }
    Ok(())
}

fn check_failures(failures: &Failures, records: &[PluginRecord]) -> Result<(), KernelError> {
    let failed = records
        .iter()
        .find_map(|record| Some((record, failures.get(&record.plugin_id)?)));
    match failed {
        Some((record, error)) => Err(KernelError::plugin(
            "mount_failed",
            format!("{}: {error}", record.plugin_id),
        )),
        None => Ok(()),
    }
}

impl Expected {
    fn id(&self) -> Option<&str> {
        match self {
            Self::Any => None,
            Self::Id(id) | Self::Artifact { id, .. } => Some(id),
        }
    }

    fn check(&self, describe: &PluginDescribe) -> Result<(), KernelError> {
        match self {
            Self::Id(id) if *id != describe.id => Err(KernelError::PluginIdMismatch {
                expected: id.clone(),
                actual: describe.id.clone(),
            }),
            Self::Artifact { id, version }
                if *id != describe.id || *version != describe.version =>
            {
                Err(KernelError::plugin(
                    "manifest_mismatch",
                    format!(
                        "expected {id} {version}, got {} {}",
                        describe.id, describe.version
                    ),
                ))
            }
            _ => Ok(()),
        }
    }
}

impl Upload {
    fn new(encoded: &str, expected: Expected) -> Result<Self, KernelError> {
        let bytes = decode_module(encoded)?;
        Ok(Self {
            sha256: sha256_hex(&bytes),
            expected,
            bytes,
        })
    }

    fn artifact(artifact: PluginArtifact) -> Result<Self, KernelError> {
        let id = artifact.plugin_id;
        let min = artifact.min_contracts_version.trim();
        if !min.is_empty() && !compatible(min) {
            return Err(KernelError::plugin(
                "incompatible_host",
                format!("{id} requires contracts {min}, host has {CONTRACTS_VERSION}"),
            ));
        }
        let expected = Expected::Artifact {
            id: id.clone(),
            version: artifact.version,
        };
        let upload = Self::new(&artifact.wasm_base64, expected)?;
        if !upload.sha256.eq_ignore_ascii_case(&artifact.sha256) {
            return Err(KernelError::plugin("checksum_mismatch", id));
        }
        Ok(upload)
    }
}

impl CfKernelControlPlugin {
    pub(super) async fn load_plugin(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let request: PluginLoadReq = input.parse_json()?;
        let upload = Upload::new(&request.wasm_base64, Expected::Any)?;
        let installed = self.install(caller, vec![upload], None).await?;
        let (id, reloaded) = installed.into_iter().next().unwrap_or_default();
        Payload::json(&json!({"plugin_id": id, "reloaded": reloaded}))
    }

    pub(super) async fn reload_plugin(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let request: PluginReloadReq = input.parse_json()?;
        check_id(&request.plugin_id)?;
        if self.record(&request.plugin_id).await?.is_none() {
            return Err(KernelError::PluginNotFound(request.plugin_id));
        }
        let expected = Expected::Id(request.plugin_id.clone());
        let upload = Upload::new(&request.wasm_base64, expected)?;
        self.install(caller, vec![upload], None).await?;
        Payload::json(&json!({"reloaded": request.plugin_id}))
    }

    pub(super) async fn install_batch(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let request: PluginBatchReq = input.parse_json()?;
        if request.plugins.is_empty() {
            return Err(KernelError::plugin("empty_batch", "no plugins supplied"));
        }
        let deferred = request.defer_if_busy && (!self.kernel.is_idle() || self.plugins.busy());
        if !deferred {
            let uploads = request
                .plugins
                .into_iter()
                .map(Upload::artifact)
                .collect::<Result<Vec<_>, _>>()?;
            self.install(caller, uploads, request.receipt).await?;
        }
        Payload::json(&PluginBatchRes {
            committed: !deferred,
            deferred,
        })
    }

    pub(super) async fn list_persisted(&self) -> Result<Payload, KernelError> {
        let (registry, _) = self.plugins.registry(true).await?;
        Payload::json(&PersistedPluginsRes {
            contracts_version: CONTRACTS_VERSION.to_owned(),
            plugins: registry
                .plugins
                .into_iter()
                .map(|record| PersistedPluginEntry {
                    plugin_id: record.plugin_id,
                    sha256: record.sha256,
                    size_bytes: record.size_bytes,
                })
                .collect(),
        })
    }

    pub(super) async fn record(
        &self,
        plugin_id: &str,
    ) -> Result<Option<PluginRecord>, KernelError> {
        if is_reserved(plugin_id) {
            return Ok(None);
        }
        let (registry, _) = self.plugins.registry(true).await?;
        Ok(registry.find(plugin_id).cloned())
    }

    async fn install(
        &self,
        caller: &Caller,
        uploads: Vec<Upload>,
        receipt: Option<KvPutReq>,
    ) -> Result<Vec<(String, bool)>, KernelError> {
        let (registry, _) = self.plugins.registry(true).await?;
        let mut transaction = Transaction::default();
        let result = async {
            for upload in uploads {
                self.stage(&registry, &mut transaction, upload).await?;
            }
            self.commit(caller, &registry, &mut transaction, receipt)
                .await
        }
        .await;
        if let Err(error) = result {
            if let Err(failure) = self.rollback(&registry, &transaction).await {
                worker::console_error!("Plugin rollback failed: {}", failure);
            }
            return Err(error);
        }
        Ok(transaction
            .records
            .into_iter()
            .map(|record| {
                let reloaded = registry.find(&record.plugin_id).is_some();
                (record.plugin_id, reloaded)
            })
            .collect())
    }

    fn check_services(
        &self,
        registry: &Registry,
        transaction: &Transaction,
        describe: &PluginDescribe,
    ) -> Result<(), KernelError> {
        let id = &describe.id;
        if transaction.records.iter().any(|r| r.plugin_id == *id) {
            return Err(KernelError::plugin("duplicate_plugin", id.clone()));
        }
        let replaced = |other: &str| transaction.records.iter().any(|r| r.plugin_id == other);
        let taken = registry
            .plugins
            .iter()
            .filter(|record| !replaced(&record.plugin_id))
            .chain(&transaction.records)
            .filter(|record| record.plugin_id != *id)
            .find(|record| record.provides.iter().any(|s| describe.provides.contains(s)))
            .map(|record| record.plugin_id.clone());
        let bundled = || {
            self.kernel
                .providers_for_services(&describe.provides)
                .into_iter()
                .find(|owner| owner != id && registry.find(owner).is_none())
        };
        match taken.or_else(bundled) {
            Some(owner) => Err(KernelError::plugin(
                "service_conflict",
                format!("{id} provides a service owned by {owner}"),
            )),
            None => Ok(()),
        }
    }

    async fn stage(
        &self,
        registry: &Registry,
        transaction: &mut Transaction,
        upload: Upload,
    ) -> Result<(), KernelError> {
        if let Some(id) = upload.expected.id() {
            check_id(id)?;
        }
        let env = self.plugins.env();
        let Upload {
            expected,
            bytes,
            sha256,
        } = upload;
        if !plugin_store::has_wasm(env, &sha256).await? {
            transaction.uploads.push(sha256.clone());
            plugin_store::put_wasm(env, &sha256, &bytes).await?;
        }
        let describe = probe_describe(env, &sha256, &bytes).await?;
        check_id(&describe.id)?;
        expected.check(&describe)?;
        self.check_services(registry, transaction, &describe)?;
        let previous = registry.find(&describe.id);
        let mut record = PluginRecord {
            plugin_id: describe.id,
            version: describe.version,
            sha256,
            size_bytes: bytes.len() as u64,
            scope: describe.scope,
            provides: describe.provides,
            requires: describe.requires,
            events: previous.map(|p| p.events.clone()).unwrap_or_default(),
            enabled: previous.is_none_or(|p| p.enabled),
            device_id: previous.and_then(|p| p.device_id.clone()),
        };
        transaction.records.push(record.clone());
        if record.scope == PluginScope::Singleton && record.enabled {
            let id = record.plugin_id.clone();
            record.events = self
                .plugins
                .sync_singleton(&self.kernel, &id, Some(record.clone()))
                .await?;
            transaction.records.pop();
            transaction.records.push(record);
        }
        Ok(())
    }

    async fn commit(
        &self,
        caller: &Caller,
        registry: &Registry,
        transaction: &mut Transaction,
        receipt: Option<KvPutReq>,
    ) -> Result<(), KernelError> {
        let records = &transaction.records;
        let body = json!({"plugins": records, "expected_rev": registry.rev});
        plugin_store::mutate(self.plugins.env(), "upsert", &body).await?;
        transaction.committed = true;
        for record in records {
            let moved = record.scope != PluginScope::Singleton || !record.enabled;
            if moved
                && registry
                    .find(&record.plugin_id)
                    .is_some_and(|previous| previous.scope == PluginScope::Singleton)
            {
                self.plugins
                    .sync_singleton(&self.kernel, &record.plugin_id, None)
                    .await?;
            }
        }
        check_failures(&self.plugins.publish(&self.kernel).await?, records)?;
        if let Some(receipt) = receipt {
            self.kernel
                .forward_service(caller, services::STORAGE, "kv_put", Payload::json(&receipt)?)
                .await?;
        }
        Ok(())
    }

    async fn revert_registry(
        &self,
        registry: &Registry,
        written: &[Written],
    ) -> Result<(), KernelError> {
        let env = self.plugins.env();
        let (current, _) = self.plugins.registry(true).await?;
        let mut previous = Vec::new();
        for item in written {
            let id = &item.record.plugin_id;
            if current.find(id) != item.present.then_some(&item.record) {
                continue;
            }
            match registry.find(id) {
                wanted if wanted == current.find(id) => {}
                Some(wanted) => previous.push(wanted.clone()),
                None => plugin_store::mutate(env, "remove", &json!({"plugin_id": id})).await?,
            }
        }
        if !previous.is_empty() {
            plugin_store::mutate(env, "upsert", &json!({"plugins": previous})).await?;
        }
        Ok(())
    }

    async fn restore(
        &self,
        registry: &Registry,
        written: &[Written],
        committed: bool,
    ) -> Result<Registry, KernelError> {
        if committed {
            self.revert_registry(registry, written).await?;
        }
        for item in written {
            let singleton = |r: &PluginRecord| r.scope == PluginScope::Singleton;
            if singleton(&item.record)
                || registry.find(&item.record.plugin_id).is_some_and(singleton)
            {
                self.plugins
                    .sync_singleton(&self.kernel, &item.record.plugin_id, None)
                    .await?;
            }
        }
        self.plugins.publish(&self.kernel).await?;
        Ok(self.plugins.registry(true).await?.0)
    }

    async fn rollback(
        &self,
        registry: &Registry,
        transaction: &Transaction,
    ) -> Result<(), KernelError> {
        let written: Vec<Written> = transaction
            .records
            .iter()
            .cloned()
            .map(|record| Written {
                record,
                present: true,
            })
            .collect();
        let current = self
            .restore(registry, &written, transaction.committed)
            .await?;
        for sha256 in &transaction.uploads {
            if !current.plugins.iter().any(|r| r.sha256 == *sha256) {
                plugin_store::delete_wasm(self.plugins.env(), sha256).await?;
            }
        }
        Ok(())
    }

    async fn guarded(
        &self,
        previous: PluginRecord,
        written: Written,
        committed: bool,
        result: Result<(), KernelError>,
    ) -> Result<(), KernelError> {
        let Err(error) = result else {
            return Ok(());
        };
        let registry = Registry {
            plugins: vec![previous],
            ..Registry::default()
        };
        if let Err(failure) = self.restore(&registry, &[written], committed).await {
            worker::console_error!("Plugin rollback failed: {}", failure);
        }
        Err(error)
    }

    pub(super) async fn toggle(
        &self,
        previous: PluginRecord,
        enabled: bool,
    ) -> Result<(), KernelError> {
        let mut target = previous.clone();
        let mut committed = false;
        let result = self
            .apply_toggle(&mut target, enabled, &mut committed)
            .await;
        let written = Written {
            record: target,
            present: true,
        };
        self.guarded(previous, written, committed, result).await
    }

    async fn apply_toggle(
        &self,
        record: &mut PluginRecord,
        enabled: bool,
        committed: &mut bool,
    ) -> Result<(), KernelError> {
        record.enabled = enabled;
        let env = self.plugins.env();
        let id = record.plugin_id.clone();
        let singleton = record.scope == PluginScope::Singleton;
        if singleton && enabled {
            record.events = self
                .plugins
                .sync_singleton(&self.kernel, &id, Some(record.clone()))
                .await?;
            plugin_store::mutate(env, "upsert", &json!({"plugins": [&*record]})).await?;
            *committed = true;
        } else {
            let body = json!({"plugin_id": id, "enabled": enabled});
            plugin_store::mutate(env, "enabled", &body).await?;
            *committed = true;
            if singleton {
                self.plugins.sync_singleton(&self.kernel, &id, None).await?;
            }
        }
        check_failures(
            &self.plugins.publish(&self.kernel).await?,
            std::slice::from_ref(record),
        )
    }

    pub(super) async fn remove(&self, previous: PluginRecord) -> Result<(), KernelError> {
        let mut committed = false;
        let result = self.apply_remove(&previous, &mut committed).await;
        let written = Written {
            record: previous.clone(),
            present: false,
        };
        self.guarded(previous, written, committed, result).await
    }

    async fn apply_remove(
        &self,
        record: &PluginRecord,
        committed: &mut bool,
    ) -> Result<(), KernelError> {
        let body = json!({"plugin_id": record.plugin_id});
        plugin_store::mutate(self.plugins.env(), "remove", &body).await?;
        *committed = true;
        if record.scope == PluginScope::Singleton {
            self.plugins
                .sync_singleton(&self.kernel, &record.plugin_id, None)
                .await?;
        }
        self.plugins.publish(&self.kernel).await.map(|_| ())
    }
}
