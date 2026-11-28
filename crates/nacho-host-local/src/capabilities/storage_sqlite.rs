use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq, LogAppendReq,
    LogAppendRes, LogEntry, LogReadReq, LogReadRes,
};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use rusqlite::{Connection, OptionalExtension, params};

const PLUGIN_ID: &str = "nacho.host.storage-sqlite";
const DEFAULT_LOG_LIMIT: usize = 1_000;

pub struct SqliteStoragePlugin {
    connection: Mutex<Connection>,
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
        })
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, KernelError> {
        self.connection
            .lock()
            .map_err(|_| KernelError::plugin("storage", "sqlite mutex is poisoned"))
    }

    fn kv_get(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvGetReq = input.parse_json()?;
        let connection = self.connection()?;
        let stored: Option<String> = connection
            .query_row(
                "SELECT value FROM kv WHERE namespace = ?1 AND key = ?2",
                params![req.namespace, req.key],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        let value = match stored {
            Some(text) => Some(serde_json::from_str(&text).map_err(json_err)?),
            None => None,
        };
        Payload::json(&KvGetRes { value })
    }

    fn kv_put(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvPutReq = input.parse_json()?;
        let text = serde_json::to_string(&req.value).map_err(json_err)?;
        let connection = self.connection()?;
        connection
            .execute(
                "INSERT INTO kv (namespace, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT(namespace, key) DO UPDATE SET value = excluded.value",
                params![req.namespace, req.key, text],
            )
            .map_err(storage_err)?;
        ok_payload()
    }

    fn kv_delete(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvDeleteReq = input.parse_json()?;
        let connection = self.connection()?;
        connection
            .execute(
                "DELETE FROM kv WHERE namespace = ?1 AND key = ?2",
                params![req.namespace, req.key],
            )
            .map_err(storage_err)?;
        ok_payload()
    }

    fn kv_list(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: KvListReq = input.parse_json()?;
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT key, value FROM kv WHERE namespace = ?1 ORDER BY key")
            .map_err(storage_err)?;
        let rows = statement
            .query_map(params![req.namespace], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(storage_err)?;
        let mut entries = Vec::new();
        for row in rows {
            let (key, text) = row.map_err(storage_err)?;
            if key.starts_with(&req.prefix) {
                entries.push(KvEntry {
                    key,
                    value: serde_json::from_str(&text).map_err(json_err)?,
                });
            }
        }
        Payload::json(&KvListRes { entries })
    }

    fn log_append(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: LogAppendReq = input.parse_json()?;
        let data = serde_json::to_string(&req.data).map_err(json_err)?;
        let connection = self.connection()?;
        let seq: i64 = connection
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM logs WHERE stream = ?1",
                params![req.stream],
                |row| row.get(0),
            )
            .map_err(storage_err)?;
        connection
            .execute(
                "INSERT INTO logs (stream, seq, data) VALUES (?1, ?2, ?3)",
                params![req.stream, seq, data],
            )
            .map_err(storage_err)?;
        Payload::json(&LogAppendRes {
            seq: seq as u64,
        })
    }

    fn log_read(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: LogReadReq = input.parse_json()?;
        let limit = req.limit.unwrap_or(DEFAULT_LOG_LIMIT);
        let after = i64::try_from(req.after_seq).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT seq, data FROM logs
                 WHERE stream = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
            )
            .map_err(storage_err)?;
        let rows = statement
            .query_map(params![req.stream, after, limit], |row| {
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
        Payload::json(&LogReadRes { entries })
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