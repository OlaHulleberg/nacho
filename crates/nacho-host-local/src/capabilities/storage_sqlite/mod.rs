mod ephemeral;
mod routing;
mod stage;
pub(crate) use stage::KvStage;
mod cache;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, RwLock};

use nacho_contracts::services;
use nacho_contracts::storage::{
    KvCallLease, KvComparePutReq, KvDeleteReq, KvEntry, KvEntryHash, KvEntrySize, KvGetReq,
    KvGetRes, KvListHashesReq, KvListHashesRes, KvListKeysReq, KvListKeysRes, KvListPageReq,
    KvListPageRes, KvListReq, KvListRes, KvListSizesReq, KvListSizesRes, KvMutation, KvPutReq,
    LogAppendReq, LogAppendRes, LogEntry, LogReadReq, LogReadRes, NamespaceScopeReq,
    NamespaceUnscopeReq,
};
use nacho_kernel::{
    BoxFuture, Caller, CallerPolicy, Context, KernelError, Manifest, Payload, PluginInstance,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use cache::MemoryCache;

const PLUGIN_ID: &str = "nacho.host.storage-sqlite";
const DEFAULT_LOG_LIMIT: usize = 1_000;
const JSON_CT: &str = "application/json";

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum StorageMethod {
    Meta,
    KvGet,
    KvPut,
    KvComparePut,
    KvDelete,
    KvList,
    KvListKeys,
    KvListPage,
    KvListSizes,
    KvListHashes,
    LogAppend,
    LogCompareAppend,
    LogCompareAppendBatch,
    LogComparePutBatch,
    LogRead,
    LogTail,
    ScopeNamespace,
    UnscopeNamespace,
}

impl StorageMethod {
    fn parse(method: &str) -> Result<Self, KernelError> {
        use serde::de::value::{Error, StrDeserializer};
        serde::Deserialize::deserialize(StrDeserializer::<Error>::new(method)).map_err(|_| {
            KernelError::plugin(
                "unknown_method",
                format!("unknown storage method: {method}"),
            )
        })
    }
}

struct NamespacePolicyEntry {
    owner: Caller,
    policy: CallerPolicy,
}

#[derive(Clone)]
pub struct SqliteStoragePlugin {
    fresh_install: bool,
    context: std::sync::Arc<RwLock<Option<Context>>>,
    connection: std::sync::Arc<Mutex<Connection>>,
    cache: std::sync::Arc<RwLock<MemoryCache>>,
    namespace_policies: std::sync::Arc<RwLock<HashMap<String, NamespacePolicyEntry>>>,
}

impl SqliteStoragePlugin {
    pub fn in_memory() -> Result<Self, KernelError> {
        let connection = Connection::open_in_memory().map_err(storage_err)?;
        Self::from_connection(connection, false)
    }

    pub fn in_memory_fresh() -> Result<Self, KernelError> {
        Self::from_connection(Connection::open_in_memory().map_err(storage_err)?, true)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, KernelError> {
        let connection = Connection::open(path).map_err(storage_err)?;
        let fresh_install = connection
            .pragma_query_value(None, "schema_version", |row| row.get::<_, i64>(0))
            .map_err(storage_err)?
            == 0;
        Self::from_connection(connection, fresh_install)
    }

    pub fn with_namespace_policy(self, namespace: impl Into<String>, policy: CallerPolicy) -> Self {
        self.namespace_policies
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                namespace.into(),
                NamespacePolicyEntry {
                    owner: Caller::Host,
                    policy,
                },
            );
        self
    }

    fn from_connection(connection: Connection, fresh_install: bool) -> Result<Self, KernelError> {
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA mmap_size = 268435456;
                 PRAGMA cache_size = -32000;
                 PRAGMA busy_timeout = 5000;
                 CREATE TABLE IF NOT EXISTS kv (
                    namespace TEXT NOT NULL,
                    key TEXT NOT NULL,
                    value TEXT NOT NULL,
                    PRIMARY KEY(namespace, key)
                );
                CREATE TABLE IF NOT EXISTS logs (
                    stream TEXT NOT NULL,
                    seq INTEGER NOT NULL,
                    data TEXT NOT NULL,
                    PRIMARY KEY(stream, seq)
                );",
            )
            .map_err(storage_err)?;
        let cache = MemoryCache::default();
        Ok(Self {
            context: Default::default(),
            fresh_install,
            connection: Mutex::new(connection).into(),
            cache: RwLock::new(cache).into(),
            namespace_policies: RwLock::new(HashMap::new()).into(),
        })
    }

    pub(crate) fn authorize_namespace(
        &self,
        caller: &Caller,
        namespace: &str,
    ) -> Result<(), KernelError> {
        check_channel_namespace(caller,namespace)?;
        let allowed = self
            .namespace_policies
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(namespace)
            .is_none_or(|entry| entry.policy.allows(caller));
        if !allowed {
            return Err(KernelError::AccessDenied {
                service: format!("{}:{namespace}", services::STORAGE),
                caller: caller.clone(),
            });
        }
        self.index_namespace(namespace)
    }

    fn index_namespace(&self, namespace: &str) -> Result<(), KernelError> {
        if self
            .cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .indexed
            .contains(namespace)
        {
            return Ok(());
        }
        let connection = self.connection()?;
        let mut stmt = connection
            .prepare_cached("SELECT key FROM kv WHERE namespace = ?1")
            .map_err(storage_err)?;
        let keys = stmt
            .query_map([namespace], |row| row.get::<_, String>(0))
            .map_err(storage_err)?
            .collect::<Result<std::collections::HashSet<_>, _>>()
            .map_err(storage_err)?;
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if cache.indexed.insert(namespace.to_owned()) && !keys.is_empty() {
            cache.cold.insert(namespace.to_owned(), keys);
        }
        Ok(())
    }

    fn scope_namespace(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: NamespaceScopeReq = input.parse_json()?;
        check_channel_namespace(caller,&req.namespace)?;
        let mut guard = self
            .namespace_policies
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(&req.namespace)
            && existing.owner != *caller
            && !caller.is_host()
        {
            return Err(KernelError::AccessDenied {
                service: format!("{}:{}", services::STORAGE, req.namespace),
                caller: caller.clone(),
            });
        }
        let policy = CallerPolicy::allow_list(req.allow_host, req.allowed_plugins);
        let owner = guard
            .get(&req.namespace)
            .map(|existing| existing.owner.clone())
            .unwrap_or_else(|| caller.clone());
        guard.insert(req.namespace, NamespacePolicyEntry { owner, policy });
        ok_payload()
    }

    fn unscope_namespace(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: NamespaceUnscopeReq = input.parse_json()?;
        check_channel_namespace(caller,&req.namespace)?;
        let mut guard = self
            .namespace_policies
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(&req.namespace)
            && existing.owner != *caller
            && !caller.is_host()
        {
            return Err(KernelError::AccessDenied {
                service: format!("{}:{}", services::STORAGE, req.namespace),
                caller: caller.clone(),
            });
        }
        guard.remove(&req.namespace);
        ok_payload()
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, KernelError> {
        self.connection
            .lock()
            .map_err(|_| KernelError::plugin("storage", "sqlite mutex is poisoned"))
    }

    fn ensure_namespace(&self, namespace: &str) -> Result<(), KernelError> {
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if !guard.cold.contains_key(namespace) {
                return Ok(());
            }
        }
        let connection = self.connection()?;
        let mut stmt = connection
            .prepare_cached("SELECT key, value FROM kv WHERE namespace = ?1 ORDER BY key")
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![namespace], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(storage_err)?;
        let mut loaded = BTreeMap::new();
        for row in rows {
            let (key, text) = row.map_err(storage_err)?;
            loaded.insert(key, serde_json::from_str(&text).map_err(json_err)?);
        }
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(cold) = guard.cold.remove(namespace) {
            let warm = guard.kv.entry(namespace.to_owned()).or_default();
            for (key, value) in loaded {
                if cold.contains(&key) {
                    warm.entry(key).or_insert(value);
                }
            }
        }
        Ok(())
    }

    fn ensure_stream(&self, stream: &str) -> Result<(), KernelError> {
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if guard.logs.contains_key(stream) {
                return Ok(());
            }
        }
        let connection = self.connection()?;
        let mut stmt = connection
            .prepare_cached("SELECT seq, data FROM logs WHERE stream = ?1 ORDER BY seq")
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![stream], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(storage_err)?;
        let mut loaded = Vec::new();
        for row in rows {
            let (seq, data) = row.map_err(storage_err)?;
            loaded.push(LogEntry {
                seq: seq as u64,
                data: serde_json::from_str(&data).map_err(json_err)?,
            });
        }
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.logs.entry(stream.to_owned()).or_insert(loaded);
        Ok(())
    }

    fn kv_get(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: KvGetReq = input.parse_json()?;
        self.authorize_namespace(caller, &req.namespace)?;
        if let Some(hit) = self.cached_get(&req)? {
            return Ok(hit);
        }
        self.ensure_namespace(&req.namespace)?;
        self.cached_get(&req)?
            .ok_or_else(|| KernelError::plugin("storage", "Namespace unavailable"))
    }

    fn cached_get(&self, req: &KvGetReq) -> Result<Option<Payload>, KernelError> {
        let cache_key = (req.namespace.clone(), req.key.clone());
        let (value, observed_gen) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = guard.kv_get_bytes.get(&cache_key) {
                return Ok(Some(json_payload(bytes)));
            }
            let value = guard.value(&req.namespace, &req.key);
            if value.is_none() && guard.cold_key(&req.namespace, &req.key) {
                return Ok(None);
            }
            (value.cloned(), guard.generation)
        };
        let payload = Payload::json(&KvGetRes { value })?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.cache_kv_get_bytes(cache_key, observed_gen, payload.body.as_slice());
        Ok(Some(payload))
    }

    fn kv_put(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let mutation: KvMutation<KvPutReq> = input.parse_json()?;
        let req = mutation.request;
        self.authorize_namespace(caller, &req.namespace)?;
        if mutation.ephemeral {
            self.memory_write(req, None, mutation.lease)?;
            return ok_payload();
        }
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if guard.kv.get(&req.namespace).and_then(|ns| ns.get(&req.key)) == Some(&req.value)
                && !guard
                    .overlay
                    .get(&req.namespace)
                    .is_some_and(|ns| ns.contains_key(&req.key))
            {
                return ok_payload();
            }
        }
        let text = serde_json::to_string(&req.value).map_err(json_err)?;
        let connection = self.connection()?;
        {
            let mut stmt = connection
                .prepare_cached(
                    "INSERT INTO kv (namespace, key, value) VALUES (?1, ?2, ?3)
                     ON CONFLICT(namespace, key) DO UPDATE SET value = excluded.value",
                )
                .map_err(storage_err)?;
            stmt.execute(params![req.namespace, req.key, text])
                .map_err(storage_err)?;
        }
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.write(&req.namespace, &req.key, Some(req.value), false);
        ok_payload()
    }

    fn compare_write(
        &self,
        caller: &Caller,
        request: nacho_contracts::storage::KvComparePutReq,
        append: Option<LogAppendReq>,
    ) -> Result<Payload, KernelError> {
        if let Some(entry) = &append {
            check_stream(caller, &entry.stream)?;
        }
        let req = request.write;
        self.authorize_namespace(caller, &req.namespace)?;
        let mut connection = self.connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_err)?;
        let value = stored_value(&tx, &req.namespace, &req.key)?;
        if value != request.expected {
            return if append.is_some() {
                Payload::json(&0_u64)
            } else {
                Payload::json(&false)
            };
        }
        let seq = append
            .as_ref()
            .map(|entry| insert_log(&tx, &entry.stream, &entry.data.to_string()))
            .transpose()?;
        tx.execute(
            "INSERT INTO kv (namespace, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(namespace, key) DO UPDATE SET value = excluded.value",
            params![req.namespace, req.key, req.value.to_string()],
        )
        .map_err(storage_err)?;
        tx.commit().map_err(storage_err)?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.write(&req.namespace, &req.key, Some(req.value), false);
        if let (Some(entry), Some(seq)) = (append, seq) {
            if let Some(entries) = guard.logs.get_mut(&entry.stream) {
                entries.push(LogEntry {
                    seq,
                    data: entry.data,
                });
            }
            guard.log_full_bytes.remove(&entry.stream);
            return Payload::json(&seq);
        }
        Payload::json(&true)
    }

    fn put_window(
        &self,
        caller: &Caller,
        request: nacho_contracts::storage::LogComparePutBatchReq,
    ) -> Result<Payload, KernelError> {
        check_stream(caller, &request.stream)?;
        use nacho_contracts::storage::LogComparePutBatchRes;
        if let Some(check) = &request.checkpoint {
            self.authorize_namespace(caller, &check.write.namespace)?;
        }
        let mut connection = self.connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_err)?;
        let stream = request.stream;
        if let Some(check) = &request.checkpoint {
            let req = &check.write;
            if stored_value(&tx, &req.namespace, &req.key)? != check.expected {
                return Payload::json(&LogComparePutBatchRes {
                    floor: log_floor(&tx, &stream)?,
                    ..Default::default()
                });
            }
        }
        let mut prev = 0;
        let mut inserted = 0;
        for entry in request.entries {
            if entry.seq <= prev || entry.seq > i64::MAX as u64 {
                return Err(KernelError::plugin("storage", "Invalid sequence order"));
            }
            prev = entry.seq;
            inserted += tx
                .execute(
                    "INSERT OR IGNORE INTO logs(stream,seq,data) VALUES(?1,?2,?3)",
                    params![stream, entry.seq as i64, entry.data.to_string()],
                )
                .map_err(storage_err)? as u32;
        }
        let floor = log_floor(&tx, &stream)?;
        let write = request.checkpoint.map(|check| check.write);
        if let Some(req) = &write {
            tx.execute(
                "INSERT OR REPLACE INTO kv(namespace,key,value) VALUES(?1,?2,?3)",
                params![req.namespace, req.key, req.value.to_string()],
            )
            .map_err(storage_err)?;
        }
        tx.commit().map_err(storage_err)?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(req) = write {
            guard.write(&req.namespace, &req.key, Some(req.value), false);
        }
        guard.logs.remove(&stream);
        guard.log_full_bytes.remove(&stream);
        Payload::json(&LogComparePutBatchRes {
            matched: true,
            inserted,
            floor,
        })
    }

    fn compare_write_batch(
        &self,
        caller: &Caller,
        request: nacho_contracts::storage::LogCompareAppendBatchReq,
    ) -> Result<Payload, KernelError> {
        for entry in &request.appends {
            check_stream(caller, &entry.stream)?;
        }
        let req = request.checkpoint.write;
        self.authorize_namespace(caller, &req.namespace)?;
        if request.appends.is_empty() {
            return Payload::json(&Vec::<u64>::new());
        }
        let mut connection = self.connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_err)?;
        if stored_value(&tx, &req.namespace, &req.key)? != request.checkpoint.expected {
            return Payload::json(&Vec::<u64>::new());
        }
        let mut seqs = Vec::with_capacity(request.appends.len());
        let mut positions: HashMap<&str, u64> = HashMap::new();
        for entry in &request.appends {
            let next = match positions.get(entry.stream.as_str()).copied() {
                Some(prev) => next_log_seq(prev)?,
                None => next_log_seq(log_position(&tx, &entry.stream)?)?,
            };
            insert_log_at(&tx, &entry.stream, next, &entry.data.to_string())?;
            positions.insert(entry.stream.as_str(), next);
            seqs.push(next);
        }
        tx.execute(
            "INSERT INTO kv (namespace, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(namespace, key) DO UPDATE SET value = excluded.value",
            params![req.namespace, req.key, req.value.to_string()],
        )
        .map_err(storage_err)?;
        tx.commit().map_err(storage_err)?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.write(&req.namespace, &req.key, Some(req.value), false);
        for (entry, &seq) in request.appends.into_iter().zip(&seqs) {
            if let Some(entries) = guard.logs.get_mut(&entry.stream) {
                entries.push(LogEntry {
                    seq,
                    data: entry.data,
                });
            }
            guard.log_full_bytes.remove(&entry.stream);
        }
        Payload::json(&seqs)
    }

    fn kv_delete(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let mutation: KvMutation<KvDeleteReq> = input.parse_json()?;
        let req = mutation.request;
        self.authorize_namespace(caller, &req.namespace)?;
        if self.memory_delete(&req, mutation.ephemeral)? {
            return ok_payload();
        }
        let connection = self.connection()?;
        {
            let mut stmt = connection
                .prepare_cached("DELETE FROM kv WHERE namespace = ?1 AND key = ?2")
                .map_err(storage_err)?;
            stmt.execute(params![req.namespace, req.key])
                .map_err(storage_err)?;
        }
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.write(&req.namespace, &req.key, None, false);
        ok_payload()
    }

    fn kv_list(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: KvListReq = input.parse_json()?;
        self.authorize_namespace(caller, &req.namespace)?;
        let cache_key = (req.namespace.clone(), req.prefix.clone());
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = guard.kv_list_bytes.get(&cache_key) {
                return Ok(json_payload(bytes));
            }
        }
        self.ensure_namespace(&req.namespace)?;
        let (entries, observed_gen): (Vec<KvEntry>, u64) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            let items = guard.entries(&req.namespace, &req.prefix);
            (items, guard.generation)
        };
        let payload = Payload::json(&KvListRes { entries })?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.cache_kv_list_bytes(cache_key, observed_gen, payload.body.as_slice());
        Ok(payload)
    }

    fn kv_list_keys(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: KvListKeysReq = input.parse_json()?;
        self.authorize_namespace(caller, &req.namespace)?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(1024).clamp(1, 10_000);
        let (keys, next) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            let matching = guard.keys(&req.namespace, &req.prefix);
            let mut keys = matching
                .into_iter()
                .filter(|key| after.is_none_or(|cursor| key.as_str() > cursor))
                .collect::<Vec<_>>();
            let next = (keys.len() > limit).then(|| keys[limit - 1].clone());
            keys.truncate(limit);
            (keys, next)
        };
        Payload::json(&KvListKeysRes { keys, next })
    }

    fn kv_list_page(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: KvListPageReq = input.parse_json()?;
        self.authorize_namespace(caller, &req.namespace)?;
        self.ensure_namespace(&req.namespace)?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(32).clamp(1, 512);
        let (entries, next) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            let mut entries = guard
                .entries(&req.namespace, &req.prefix)
                .into_iter()
                .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
                .collect::<Vec<_>>();
            let next = (entries.len() > limit).then(|| entries[limit - 1].key.clone());
            entries.truncate(limit);
            (entries, next)
        };
        Payload::json(&KvListPageRes { entries, next })
    }

    fn kv_list_sizes(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: KvListSizesReq = input.parse_json()?;
        self.authorize_namespace(caller, &req.namespace)?;
        self.ensure_namespace(&req.namespace)?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(1024).clamp(1, 10_000);
        let (entries, next) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            let mut rows = guard
                .entries(&req.namespace, &req.prefix)
                .into_iter()
                .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
                .collect::<Vec<_>>();
            let next = (rows.len() > limit).then(|| rows[limit - 1].key.clone());
            rows.truncate(limit);
            let entries = rows
                .into_iter()
                .filter_map(|entry| {
                    entry.value.as_str().map(|content| KvEntrySize {
                        key: entry.key,
                        size_bytes: content.len(),
                    })
                })
                .collect();
            (entries, next)
        };
        Payload::json(&KvListSizesRes { entries, next })
    }

    fn kv_list_hashes(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: KvListHashesReq = input.parse_json()?;
        self.authorize_namespace(caller, &req.namespace)?;
        self.ensure_namespace(&req.namespace)?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(64).clamp(1, 512);
        let (entries, next) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            let mut rows = guard
                .entries(&req.namespace, &req.prefix)
                .into_iter()
                .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
                .collect::<Vec<_>>();
            let next = (rows.len() > limit).then(|| rows[limit - 1].key.clone());
            rows.truncate(limit);
            let entries = rows
                .into_iter()
                .map(|entry| {
                    let (sha256, size_bytes) = value_fingerprint(&entry.value);
                    KvEntryHash {
                        key: entry.key,
                        sha256,
                        size_bytes,
                    }
                })
                .collect();
            (entries, next)
        };
        Payload::json(&KvListHashesRes { entries, next })
    }

    fn log_append(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: LogAppendReq = input.parse_json()?;
        check_stream(caller, &req.stream)?;
        let data_text = serde_json::to_string(&req.data).map_err(json_err)?;
        let mut connection = self.connection()?;
        let seq = append_log_tx(&mut connection, &req.stream, &data_text)?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.bump_generation();
        if let Some(entries) = guard.logs.get_mut(&req.stream) {
            entries.push(LogEntry {
                seq,
                data: req.data,
            });
        }
        guard.log_full_bytes.remove(&req.stream);
        Payload::json(&LogAppendRes { seq })
    }

    fn log_tail(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: nacho_contracts::storage::LogTailQuery = input.parse_json()?;
        check_stream(caller, &req.tail.stream)?;
        let Some(through) = req
            .before_seq
            .map_or(Some(i64::MAX as u64), |seq| seq.checked_sub(1))
        else {
            return Ok(json_payload(br#"{"entries":[]}"#));
        };
        if through == 0 {
            return Ok(json_payload(br#"{"entries":[]}"#));
        }
        self.tail_payload(&req.tail.stream, through, req.tail.limit, req.sequence_only)
    }

    pub(crate) fn raw_kv_namespace(
        &self,
        namespace: &str,
    ) -> Result<Vec<(String, String)>, KernelError> {
        let connection = self.connection()?;
        let mut stmt = connection
            .prepare_cached("SELECT key, value FROM kv WHERE namespace = ?1 ORDER BY key ASC")
            .map_err(storage_err)?;
        let mut rows = stmt.query(params![namespace]).map_err(storage_err)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(storage_err)? {
            out.push((
                row.get::<_, String>(0).map_err(storage_err)?,
                row.get::<_, String>(1).map_err(storage_err)?,
            ));
        }
        Ok(out)
    }

    fn tail_entries(
        &self,
        stream: &str,
        through: u64,
        limit: usize,
        sequence_only: bool,
    ) -> Result<Vec<LogEntry>, KernelError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(all) = guard.logs.get(stream) {
                let end = all.partition_point(|entry| entry.seq <= through);
                let start = end.saturating_sub(limit);
                return Ok(copy_entries(&all[start..end], sequence_only));
            }
        }
        let sql = if sequence_only {
            "SELECT seq, 'null' FROM logs WHERE stream = ?1 AND seq <= ?2 ORDER BY seq DESC LIMIT ?3"
        } else {
            "SELECT seq, data FROM logs WHERE stream = ?1 AND seq <= ?2 ORDER BY seq DESC LIMIT ?3"
        };
        let mut entries = self.log_page(sql, stream, through, limit)?;
        entries.reverse();
        Ok(entries)
    }

    fn log_page(
        &self,
        sql: &str,
        stream: &str,
        cursor: u64,
        limit: usize,
    ) -> Result<Vec<LogEntry>, KernelError> {
        let connection = self.connection()?;
        let mut stmt = connection.prepare_cached(sql).map_err(storage_err)?;
        let cursor = i64::try_from(cursor).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut rows = stmt
            .query(params![stream, cursor, limit])
            .map_err(storage_err)?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next().map_err(storage_err)? {
            entries.push(LogEntry {
                seq: row.get::<_, i64>(0).map_err(storage_err)? as u64,
                data: serde_json::from_str(&row.get::<_, String>(1).map_err(storage_err)?)
                    .map_err(json_err)?,
            });
        }
        Ok(entries)
    }

    fn tail_payload(
        &self,
        stream: &str,
        through: u64,
        limit: usize,
        sequence_only: bool,
    ) -> Result<Payload, KernelError> {
        if limit == 0 {
            return Ok(json_payload(br#"{"entries":[]}"#));
        }
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(all) = guard.logs.get(stream) {
                let end = all.partition_point(|entry| entry.seq <= through);
                let start = end.saturating_sub(limit);
                let entries = copy_entries(&all[start..end], sequence_only);
                return Payload::json(&LogReadRes { entries });
            }
        }
        let sql = if sequence_only {
            "SELECT seq, 'null' FROM logs WHERE stream = ?1 AND seq <= ?2 ORDER BY seq DESC LIMIT ?3"
        } else {
            "SELECT seq, data FROM logs WHERE stream = ?1 AND seq <= ?2 ORDER BY seq DESC LIMIT ?3"
        };
        let connection = self.connection()?;
        let mut stmt = connection.prepare_cached(sql).map_err(storage_err)?;
        let cursor = i64::try_from(through).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut rows = stmt
            .query(params![stream, cursor, limit])
            .map_err(storage_err)?;
        let mut items = Vec::new();
        while let Some(row) = rows.next().map_err(storage_err)? {
            items.push((
                row.get::<_, i64>(0).map_err(storage_err)? as u64,
                row.get::<_, String>(1).map_err(storage_err)?,
            ));
        }
        items.reverse();
        let mut body = Vec::with_capacity(256);
        body.extend_from_slice(br#"{"entries":["#);
        for (idx, (seq, data)) in items.iter().enumerate() {
            append_raw_log_entry(&mut body, idx > 0, *seq, data);
        }
        body.extend_from_slice(b"]}");
        Ok(Payload {
            content_type: JSON_CT.to_owned(),
            body,
        })
    }

    fn log_page_payload(
        &self,
        stream: &str,
        after_seq: u64,
        limit: usize,
    ) -> Result<Payload, KernelError> {
        if limit == 0 {
            return Ok(json_payload(br#"{"entries":[]}"#));
        }
        let connection = self.connection()?;
        let mut stmt = connection
            .prepare_cached(
                "SELECT seq, data FROM logs WHERE stream = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
            )
            .map_err(storage_err)?;
        let cursor = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut rows = stmt
            .query(params![stream, cursor, limit])
            .map_err(storage_err)?;
        let mut body = Vec::with_capacity(1024);
        body.extend_from_slice(br#"{"entries":["#);
        let mut comma = false;
        while let Some(row) = rows.next().map_err(storage_err)? {
            let seq = row.get::<_, i64>(0).map_err(storage_err)? as u64;
            let data = row
                .get_ref(1)
                .map_err(storage_err)?
                .as_str()
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            append_raw_log_entry(&mut body, comma, seq, data);
            comma = true;
        }
        body.extend_from_slice(b"]}");
        Ok(Payload {
            content_type: JSON_CT.to_owned(),
            body,
        })
    }

    fn log_read(&self, caller: &Caller, input: Payload) -> Result<Payload, KernelError> {
        let req: LogReadReq = input.parse_json()?;
        check_stream(caller, &req.stream)?;
        let cacheable = req.after_seq == 0 && req.limit.is_none();
        if cacheable {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = guard.log_full_bytes.get(&req.stream) {
                return Ok(json_payload(bytes));
            }
        }
        if let Some(limit) = req.limit {
            let warm = self
                .cache
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .logs
                .contains_key(&req.stream);
            if !warm {
                return self.log_page_payload(&req.stream, req.after_seq, limit);
            }
        }
        self.ensure_stream(&req.stream)?;
        let limit = req.limit.unwrap_or(DEFAULT_LOG_LIMIT);
        let (entries, observed_gen): (Vec<LogEntry>, u64) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            let items = match guard.logs.get(&req.stream) {
                Some(all) => {
                    let start = all.partition_point(|entry| entry.seq <= req.after_seq);
                    all[start..].iter().take(limit).cloned().collect()
                }
                None => Vec::new(),
            };
            (items, guard.generation)
        };
        let payload = Payload::json(&LogReadRes { entries })?;
        if cacheable {
            let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
            guard.cache_log_full_bytes(req.stream, observed_gen, payload.body.as_slice());
        }
        Ok(payload)
    }

    fn dispatch(
        &self,
        caller: &Caller,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        match StorageMethod::parse(method)? {
            StorageMethod::Meta => Payload::json(&nacho_contracts::storage::StorageMeta {
                fresh_install: self.fresh_install,
            }),
            StorageMethod::KvGet => self.kv_get(caller, input),
            StorageMethod::KvPut => self.kv_put(caller, input),
            StorageMethod::KvComparePut => {
                let mutation: KvMutation<KvComparePutReq> = input.parse_json()?;
                let req = mutation.request;
                if mutation.ephemeral {
                    self.authorize_namespace(caller, &req.write.namespace)?;
                    return Payload::json(&self.memory_write(
                        req.write,
                        Some(req.expected),
                        mutation.lease,
                    )?);
                }
                self.compare_write(caller, req, None)
            }
            StorageMethod::LogCompareAppend => {
                let req: nacho_contracts::storage::LogCompareAppendReq = input.parse_json()?;
                self.compare_write(caller, req.checkpoint, Some(req.append))
            }
            StorageMethod::LogCompareAppendBatch => {
                self.compare_write_batch(caller, input.parse_json()?)
            }
            StorageMethod::LogComparePutBatch => self.put_window(caller, input.parse_json()?),
            StorageMethod::LogTail => self.log_tail(caller, input),
            StorageMethod::KvDelete => self.kv_delete(caller, input),
            StorageMethod::KvList => self.kv_list(caller, input),
            StorageMethod::KvListKeys => self.kv_list_keys(caller, input),
            StorageMethod::KvListPage => self.kv_list_page(caller, input),
            StorageMethod::KvListSizes => self.kv_list_sizes(caller, input),
            StorageMethod::KvListHashes => self.kv_list_hashes(caller, input),
            StorageMethod::ScopeNamespace => self.scope_namespace(caller, input),
            StorageMethod::UnscopeNamespace => self.unscope_namespace(caller, input),
            StorageMethod::LogAppend => self.log_append(caller, input),
            StorageMethod::LogRead => self.log_read(caller, input),
        }
    }
}

impl PluginInstance for SqliteStoragePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icons/storage_sqlite.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::STORAGE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            *self.context.write().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.context
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        self.invoke_service_with_caller(&Caller::Host, service, method, input)
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::STORAGE {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            self.execute(caller, method, input).await
        })
    }
}

fn check_channel_namespace(caller:&Caller,namespace:&str)->Result<(),KernelError>{
 if (namespace.to_ascii_lowercase().starts_with("channels_")||namespace=="orchestration_mailbox")
    &&!caller.is_host()&&caller.plugin_id()!=Some("nacho.channels"){
    return Err(KernelError::plugin("forbidden_namespace","Private channel namespace"))
 }
 Ok(())
}

fn check_stream(caller: &Caller, stream: &str) -> Result<(), KernelError> {
    if stream.starts_with("channel:")
        && !caller.is_host()
        && caller.plugin_id() != Some("nacho.channels")
    {
        return Err(KernelError::plugin(
            "forbidden_stream",
            "Private channel stream",
        ));
    }
    Ok(())
}
fn append_log_tx(
    connection: &mut Connection,
    stream: &str,
    data_text: &str,
) -> Result<u64, KernelError> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_err)?;
    let next_seq = insert_log(&tx, stream, data_text)?;
    tx.commit().map_err(storage_err)?;
    Ok(next_seq)
}

fn log_floor(tx: &rusqlite::Transaction<'_>, stream: &str) -> Result<u64, KernelError> {
    tx.query_row(
        "SELECT COALESCE(MIN(seq),0) FROM logs WHERE stream=?1",
        params![stream],
        |row| row.get::<_, i64>(0),
    )
    .map(|v| v as u64)
    .map_err(storage_err)
}

fn stored_value(
    connection: &Connection,
    namespace: &str,
    key: &str,
) -> Result<Option<serde_json::Value>, KernelError> {
    let current = connection
        .query_row(
            "SELECT value FROM kv WHERE namespace=?1 AND key=?2",
            params![namespace, key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_err)?;
    current
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(json_err)
}

fn log_position(connection: &Connection, stream: &str) -> Result<u64, KernelError> {
    connection
        .prepare_cached("SELECT COALESCE(MAX(seq), 0) FROM logs WHERE stream = ?1")
        .map_err(storage_err)?
        .query_row(params![stream], |row| row.get::<_, i64>(0))
        .map(|seq| seq as u64)
        .map_err(storage_err)
}

fn copy_entries(entries: &[LogEntry], sequence_only: bool) -> Vec<LogEntry> {
    if !sequence_only {
        return entries.to_vec();
    }
    entries
        .iter()
        .map(|entry| LogEntry {
            seq: entry.seq,
            data: serde_json::Value::Null,
        })
        .collect()
}

fn next_log_seq(current: u64) -> Result<u64, KernelError> {
    if current >= i64::MAX as u64 {
        return Err(KernelError::plugin("storage", "log sequence exhausted"));
    }
    Ok(current + 1)
}

fn insert_log_at(
    tx: &rusqlite::Transaction<'_>,
    stream: &str,
    next_seq: u64,
    data_text: &str,
) -> Result<(), KernelError> {
    let mut ins_stmt = tx
        .prepare_cached("INSERT INTO logs (stream, seq, data) VALUES (?1, ?2, ?3)")
        .map_err(storage_err)?;
    ins_stmt
        .execute(params![stream, next_seq as i64, data_text])
        .map_err(storage_err)?;
    Ok(())
}

fn insert_log(
    tx: &rusqlite::Transaction<'_>,
    stream: &str,
    data_text: &str,
) -> Result<u64, KernelError> {
    let next_seq = next_log_seq(log_position(tx, stream)?)?;
    insert_log_at(tx, stream, next_seq, data_text)?;
    Ok(next_seq)
}

fn append_raw_log_entry(body: &mut Vec<u8>, comma: bool, seq: u64, data: &str) {
    use std::io::Write as _;
    if comma {
        body.push(b',');
    }
    let _ = write!(body, r#"{{"seq":{seq},"data":"#);
    body.extend_from_slice(data.as_bytes());
    body.push(b'}');
}

fn json_payload(bytes: &[u8]) -> Payload {
    Payload {
        content_type: JSON_CT.to_owned(),
        body: bytes.to_vec(),
    }
}

fn ok_payload() -> Result<Payload, KernelError> {
    Payload::json(&serde_json::json!({ "ok": true }))
}

fn storage_err(error: rusqlite::Error) -> KernelError {
    KernelError::plugin("storage", error.to_string())
}

fn json_err(error: serde_json::Error) -> KernelError {
    KernelError::Serialization(error.to_string())
}

fn value_fingerprint(value: &serde_json::Value) -> (String, usize) {
    if let Some(text) = value.as_str() {
        return (hex_lower(Sha256::digest(text.as_bytes())), text.len());
    }
    let raw = serde_json::to_vec(value).unwrap_or_default();
    (hex_lower(Sha256::digest(&raw)), raw.len())
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
