use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq, LogAppendReq,
    LogAppendRes, LogEntry, LogReadReq, LogReadRes,
};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use rusqlite::{Connection, params};
use serde_json::Value;

const PLUGIN_ID: &str = "nacho.host.storage-sqlite";
const DEFAULT_LOG_LIMIT: usize = 1_000;
const JSON_CT: &str = "application/json";

#[derive(Default)]
struct MemoryCache {
    kv: HashMap<String, BTreeMap<String, Value>>,
    kv_get_bytes: HashMap<(String, String), Arc<[u8]>>,
    kv_list_bytes: HashMap<(String, String), Arc<[u8]>>,
    logs: HashMap<String, Vec<LogEntry>>,
    log_full_bytes: HashMap<String, Arc<[u8]>>,
}

impl MemoryCache {
    fn invalidate_namespace_lists(&mut self, namespace: &str) {
        self.kv_list_bytes.retain(|(ns, _), _| ns != namespace);
    }
}

pub struct SqliteStoragePlugin {
    connection: Mutex<Connection>,
    cache: RwLock<MemoryCache>,
}

impl SqliteStoragePlugin {
    pub fn in_memory() -> Result<Self, KernelError> {
        let connection = Connection::open_in_memory().map_err(storage_err)?;
        Self::from_connection(connection)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, KernelError> {
        let connection = Connection::open(path).map_err(storage_err)?;
        Self::from_connection(connection)
    }

    fn from_connection(connection: Connection) -> Result<Self, KernelError> {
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
        Ok(Self {
            connection: Mutex::new(connection),
            cache: RwLock::new(MemoryCache::default()),
        })
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, KernelError> {
        self.connection
            .lock()
            .map_err(|_| KernelError::plugin("storage", "sqlite mutex is poisoned"))
    }

    fn ensure_namespace(&self, namespace: &str) -> Result<(), KernelError> {
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if guard.kv.contains_key(namespace) {
                return Ok(());
            }
        }
        let loaded = {
            let connection = self.connection()?;
            let mut stmt = connection
                .prepare_cached("SELECT key, value FROM kv WHERE namespace = ?1 ORDER BY key")
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(params![namespace], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(storage_err)?;
            let mut map = BTreeMap::new();
            for row in rows {
                let (key, text) = row.map_err(storage_err)?;
                map.insert(key, serde_json::from_str(&text).map_err(json_err)?);
            }
            map
        };
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.kv.entry(namespace.to_owned()).or_insert(loaded);
        Ok(())
    }

    fn ensure_stream(&self, stream: &str) -> Result<(), KernelError> {
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if guard.logs.contains_key(stream) {
                return Ok(());
            }
        }
        let loaded = {
            let connection = self.connection()?;
            let mut stmt = connection
                .prepare_cached("SELECT seq, data FROM logs WHERE stream = ?1 ORDER BY seq")
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(params![stream], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(storage_err)?;
            let mut entries = Vec::new();
            for row in rows {
                let (seq, data) = row.map_err(storage_err)?;
                entries.push(LogEntry {
                    seq: seq as u64,
                    data: serde_json::from_str(&data).map_err(json_err)?,
                });
            }
            entries
        };
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.logs.entry(stream.to_owned()).or_insert(loaded);
        Ok(())
    }

    fn kv_get(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvGetReq = input.parse_json()?;
        let cache_key = (req.namespace.clone(), req.key.clone());
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = guard.kv_get_bytes.get(&cache_key) {
                return Ok(json_payload(bytes));
            }
        }
        self.ensure_namespace(&req.namespace)?;
        let value = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            guard
                .kv
                .get(&req.namespace)
                .and_then(|ns| ns.get(&req.key))
                .cloned()
        };
        let payload = Payload::json(&KvGetRes { value })?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard
            .kv_get_bytes
            .insert(cache_key, Arc::from(payload.body.as_slice()));
        Ok(payload)
    }

    fn kv_put(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvPutReq = input.parse_json()?;
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if guard
                .kv
                .get(&req.namespace)
                .and_then(|ns| ns.get(&req.key))
                == Some(&req.value)
            {
                return ok_payload();
            }
        }
        let text = serde_json::to_string(&req.value).map_err(json_err)?;
        {
            let connection = self.connection()?;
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
        if let Some(ns) = guard.kv.get_mut(&req.namespace) {
            ns.insert(req.key.clone(), req.value);
        }
        guard.kv_get_bytes.remove(&(req.namespace.clone(), req.key));
        guard.invalidate_namespace_lists(&req.namespace);
        ok_payload()
    }

    fn kv_delete(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvDeleteReq = input.parse_json()?;
        {
            let connection = self.connection()?;
            let mut stmt = connection
                .prepare_cached("DELETE FROM kv WHERE namespace = ?1 AND key = ?2")
                .map_err(storage_err)?;
            stmt.execute(params![req.namespace, req.key])
                .map_err(storage_err)?;
        }
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(ns) = guard.kv.get_mut(&req.namespace) {
            ns.remove(&req.key);
        }
        guard.kv_get_bytes.remove(&(req.namespace.clone(), req.key));
        guard.invalidate_namespace_lists(&req.namespace);
        ok_payload()
    }

    fn kv_list(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvListReq = input.parse_json()?;
        let cache_key = (req.namespace.clone(), req.prefix.clone());
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = guard.kv_list_bytes.get(&cache_key) {
                return Ok(json_payload(bytes));
            }
        }
        self.ensure_namespace(&req.namespace)?;
        let entries: Vec<KvEntry> = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            guard
                .kv
                .get(&req.namespace)
                .map(|ns| {
                    ns.iter()
                        .filter(|(k, _)| k.starts_with(&req.prefix))
                        .map(|(k, v)| KvEntry {
                            key: k.clone(),
                            value: v.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let payload = Payload::json(&KvListRes { entries })?;
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard
            .kv_list_bytes
            .insert(cache_key, Arc::from(payload.body.as_slice()));
        Ok(payload)
    }

    fn log_append(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: LogAppendReq = input.parse_json()?;
        let data_text = serde_json::to_string(&req.data).map_err(json_err)?;
        let seq = {
            let connection = self.connection()?;
            let mut max_stmt = connection
                .prepare_cached("SELECT COALESCE(MAX(seq), 0) + 1 FROM logs WHERE stream = ?1")
                .map_err(storage_err)?;
            let seq: i64 = max_stmt
                .query_row(params![req.stream], |row| row.get(0))
                .map_err(storage_err)?;
            let mut ins_stmt = connection
                .prepare_cached("INSERT INTO logs (stream, seq, data) VALUES (?1, ?2, ?3)")
                .map_err(storage_err)?;
            ins_stmt
                .execute(params![req.stream, seq, data_text])
                .map_err(storage_err)?;
            seq as u64
        };
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = guard.logs.get_mut(&req.stream) {
            entries.push(LogEntry {
                seq,
                data: req.data,
            });
        }
        guard.log_full_bytes.remove(&req.stream);
        Payload::json(&LogAppendRes { seq })
    }

    fn log_read(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: LogReadReq = input.parse_json()?;
        let cacheable = req.after_seq == 0 && req.limit.is_none();
        if cacheable {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = guard.log_full_bytes.get(&req.stream) {
                return Ok(json_payload(bytes));
            }
        }
        self.ensure_stream(&req.stream)?;
        let limit = req.limit.unwrap_or(DEFAULT_LOG_LIMIT);
        let entries: Vec<LogEntry> = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            match guard.logs.get(&req.stream) {
                Some(all) => {
                    let start = all.partition_point(|entry| entry.seq <= req.after_seq);
                    all[start..].iter().take(limit).cloned().collect()
                }
                None => Vec::new(),
            }
        };
        let payload = Payload::json(&LogReadRes { entries })?;
        if cacheable {
            let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
            guard
                .log_full_bytes
                .insert(req.stream, Arc::from(payload.body.as_slice()));
        }
        Ok(payload)
    }

    fn dispatch(&self, method: &str, input: Payload) -> Result<Payload, KernelError> {
        match method {
            "kv_get" => self.kv_get(input),
            "kv_put" => self.kv_put(input),
            "kv_delete" => self.kv_delete(input),
            "kv_list" => self.kv_list(input),
            "log_append" => self.log_append(input),
            "log_read" => self.log_read(input),
            other => Err(KernelError::plugin(
                "unknown_method",
                format!("unknown storage method: {other}"),
            )),
        }
    }
}

impl PluginInstance for SqliteStoragePlugin {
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
            if service != services::STORAGE {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            self.dispatch(method, input)
        })
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn put(plugin: &SqliteStoragePlugin, namespace: &str, key: &str, value: serde_json::Value) {
        let req = KvPutReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
            value,
        };
        plugin.kv_put(Payload::json(&req).unwrap()).unwrap();
    }

    fn get(plugin: &SqliteStoragePlugin, namespace: &str, key: &str) -> Option<serde_json::Value> {
        let req = KvGetReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
        };
        plugin
            .kv_get(Payload::json(&req).unwrap())
            .unwrap()
            .parse_json::<KvGetRes>()
            .unwrap()
            .value
    }

    #[test]
    fn kv_survives_put_get_delete_and_prefix_listing() {
        let plugin = SqliteStoragePlugin::in_memory().unwrap();
        put(&plugin, "sessions", "a", json!({"n": 1}));
        put(&plugin, "sessions", "ab", json!("two"));
        put(&plugin, "sessions", "b", json!(3));
        assert_eq!(get(&plugin, "sessions", "a"), Some(json!({"n": 1})));
        put(&plugin, "sessions", "a", json!({"n": 2}));
        assert_eq!(get(&plugin, "sessions", "a"), Some(json!({"n": 2})));

        let list = KvListReq {
            namespace: "sessions".to_owned(),
            prefix: "a".to_owned(),
        };
        let listed: KvListRes = plugin
            .kv_list(Payload::json(&list).unwrap())
            .unwrap()
            .parse_json()
            .unwrap();
        let keys: Vec<&str> = listed.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["a", "ab"]);

        let delete = KvDeleteReq {
            namespace: "sessions".to_owned(),
            key: "a".to_owned(),
        };
        plugin.kv_delete(Payload::json(&delete).unwrap()).unwrap();
        assert_eq!(get(&plugin, "sessions", "a"), None);
    }

    #[test]
    fn logs_append_and_read_after_sequence() {
        let plugin = SqliteStoragePlugin::in_memory().unwrap();
        for (index, value) in [10, 20, 30].into_iter().enumerate() {
            let req = LogAppendReq {
                stream: "main".to_owned(),
                data: json!({ "index": index, "value": value }),
            };
            let res: LogAppendRes = plugin
                .log_append(Payload::json(&req).unwrap())
                .unwrap()
                .parse_json()
                .unwrap();
            assert_eq!(res.seq, index as u64 + 1);
        }

        let read = LogReadReq {
            stream: "main".to_owned(),
            after_seq: 1,
            limit: Some(10),
        };
        let res: LogReadRes = plugin
            .log_read(Payload::json(&read).unwrap())
            .unwrap()
            .parse_json()
            .unwrap();
        let seqs: Vec<u64> = res.entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![2, 3]);
        assert_eq!(res.entries[1].data, json!({ "index": 2, "value": 30 }));
    }

    #[test]
    fn files_are_persisted_across_reopen() {
        let dir = std::env::temp_dir().join(format!("nacho-storage-{}", std::process::id()));
        let path = dir.join("store.sqlite");
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(&path);
        {
            let plugin = SqliteStoragePlugin::open(&path).unwrap();
            put(&plugin, "ns", "persisted", json!("yes"));
        }
        {
            let plugin = SqliteStoragePlugin::open(&path).unwrap();
            assert_eq!(get(&plugin, "ns", "persisted"), Some(json!("yes")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
