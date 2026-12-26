use futures_util::lock::Mutex as AsyncMutex;
use nacho_contracts::storage::{
    KvComparePutReq, KvEntry, KvEntryHash, KvEntrySize, KvListHashesReq, KvListHashesRes,
    KvListKeysReq, KvListKeysRes, KvListPageReq, KvListPageRes, KvListReq, KvListRes,
    KvListSizesReq, KvListSizesRes,
};
use nacho_contracts::{services, storage};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::{SqlStorage, SqlStorageValue};

use crate::device_ui::access::{self, Operation};
use crate::storage_overlay::{ProviderOverlay, is_overlay_namespace, PROVIDERS_NAMESPACE};
use crate::stream_cf::StreamHub;

pub(crate) const SCHEMA_VERSION: u32 = 1;
const PLUGIN_ID: &str = "nacho.cf.storage-do";
const VERSION: &str = "0.1.0";
const DEFAULT_LOG_LIMIT: usize = 512;
const MAX_LOG_LIMIT: usize = 4096;
const DEFAULT_LIST_LIMIT: usize = 1024;
const MAX_LIST_LIMIT: usize = 10_000;
const DEFAULT_PAGE_LIMIT: usize = 32;
const MAX_PAGE_LIMIT: usize = 512;
const DEFAULT_HASH_LIMIT: usize = 64;
const MAX_HASH_LIMIT: usize = 256;
const CREATE_KV: &str = "CREATE TABLE IF NOT EXISTS kv (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (namespace, key))";
const CREATE_LOGS: &str = "CREATE TABLE IF NOT EXISTS logs (stream TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (stream, seq))";

pub struct DoSqliteStoragePlugin {
    state: std::sync::Arc<worker::State>,
    sql: SqlStorage,
    hub: StreamHub,
    pool: bool,
    session: bool,
    env: worker::Env,
    overlay: AsyncMutex<ProviderOverlay>,
    device_ui: Option<std::sync::Arc<crate::device_ui::DeviceUi>>,
}

#[derive(Deserialize)]
struct ValueRow {
    value: String,
}

#[derive(Deserialize)]
struct KvRow {
    key: String,
    value: String,
}

#[derive(Deserialize)]
struct KeyRow {
    key: String,
}

#[derive(Deserialize)]
struct KeySizeRow {
    key: String,
    size_bytes: i64,
}

#[derive(Deserialize)]
struct SeqRow {
    seq: i64,
}

#[derive(Deserialize)]
struct LogRow {
    seq: i64,
    data: String,
}

fn storage_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("storage", error.to_string())
}

fn json_failure(error: serde_json::Error) -> KernelError {
    KernelError::Serialization(error.to_string())
}

fn decode<T: DeserializeOwned>(raw: &str) -> Result<T, KernelError> {
    serde_json::from_str(raw).map_err(json_failure)
}

fn encode<T: serde::Serialize>(value: &T) -> Result<String, KernelError> {
    serde_json::to_string(value).map_err(json_failure)
}

fn char_count(text: &str) -> i64 {
    text.chars().count() as i64
}

fn value_fingerprint(value_json: &str) -> (String, usize) {
    if let Ok(text) = serde_json::from_str::<String>(value_json) {
        return (
            hex_lower(Sha256::digest(text.as_bytes())),
            text.len(),
        );
    }
    (
        hex_lower(Sha256::digest(value_json.as_bytes())),
        value_json.len(),
    )
}

fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}


fn namespace_allowed(caller: &Caller, namespace: &str) -> bool {
    if !crate::pool::access::protected_namespace(namespace) {
        return true;
    }
    if caller.is_host() {
        return true;
    }
    let lower = namespace.to_ascii_lowercase();
    if lower.starts_with("loop_") {
        return matches!(
            caller.plugin_id(),
            Some(
                "nacho.durable-loop"
                    | "nacho.cf.http"
                    | "nacho.ui-conversation"
                    | "nacho.ui-sidebar"
                    | "nacho.ui-workbench"
                    | "nacho.orchestration"
                    | "nacho.swarm"
                    | "nacho.acp-remote"
                    | "nacho.acp-host.boat"
            )
        );
    }
    match caller.plugin_id() {
        Some("nacho.orchestration") => lower == "orchestration_launchers",
        Some("nacho.tools.core") => matches!(
            lower.as_str(),
            "tool_outputs_v1" | "tool_output_due" | "session_output_changes"
        ),
        Some("nacho.session-log") => matches!(
            lower.as_str(),
            "session_frame_cursor"
                | "session_output_changes"
                | "session_output_copies"
                | "session_output_origins"
        ),
        Some("nacho.github") => lower == "github",
        Some("nacho.automations") => lower == "automation_listeners",
        Some("nacho.decisions") => lower == "decisions" || lower == "decision_projections",
        Some("nacho.cf.github-authority") => {
            lower == "github_authority" || lower == "github_cloud_account"
        }
        _ => false,
    }
}

fn check_namespace(caller: &Caller, namespace: &str) -> Result<(), KernelError> {
    if namespace_allowed(caller, namespace) {
        Ok(())
    } else {
        Err(KernelError::plugin(
            "forbidden_namespace",
            "This storage namespace is private to its owning plugin.",
        ))
    }
}

fn provider_caller(caller: &Caller) -> bool {
    matches!(
        caller.plugin_id(),
        Some("nacho.providers" | "nacho.acp-remote")
    )
}

pub(crate) fn ensure_vfs_version_triggers(sql: &SqlStorage) -> Result<(), KernelError> {
    for stmt in [
        "CREATE TABLE IF NOT EXISTS vfs_versions (session_id TEXT PRIMARY KEY, version INTEGER NOT NULL)",
        "CREATE TRIGGER IF NOT EXISTS vfs_ver_on_insert AFTER INSERT ON kv WHEN NEW.namespace LIKE 'vfs:%' BEGIN INSERT INTO vfs_versions (session_id, version) VALUES (substr(NEW.namespace, 5), 1) ON CONFLICT (session_id) DO UPDATE SET version = version + 1; END",
        "CREATE TRIGGER IF NOT EXISTS vfs_ver_on_update AFTER UPDATE ON kv WHEN NEW.namespace LIKE 'vfs:%' BEGIN INSERT INTO vfs_versions (session_id, version) VALUES (substr(NEW.namespace, 5), 1) ON CONFLICT (session_id) DO UPDATE SET version = version + 1; END",
        "CREATE TRIGGER IF NOT EXISTS vfs_ver_on_delete AFTER DELETE ON kv WHEN OLD.namespace LIKE 'vfs:%' BEGIN INSERT INTO vfs_versions (session_id, version) VALUES (substr(OLD.namespace, 5), 1) ON CONFLICT (session_id) DO UPDATE SET version = version + 1; END",
    ] {
        sql.exec(stmt, Vec::new()).map_err(storage_failure)?;
    }
    Ok(())
}

pub(crate) fn vfs_version(sql: &SqlStorage, session_id: &str) -> Result<i64, KernelError> {
    let rows: Vec<SeqRow> = sql
        .exec(
            "SELECT version AS seq FROM vfs_versions WHERE session_id = ? LIMIT 1",
            vec![session_id.into()],
        )
        .and_then(|cursor| cursor.to_array())
        .map_err(storage_failure)?;
    Ok(rows.first().map_or(0, |row| row.seq))
}

pub(crate) fn ensure_tables(sql: &SqlStorage) -> Result<(), KernelError> {
    sql.exec(CREATE_KV, Vec::new()).map_err(storage_failure)?;
    sql.exec(CREATE_LOGS, Vec::new()).map_err(storage_failure)?;
    Ok(())
}

pub(crate) fn read_kv<T: DeserializeOwned>(
    sql: &SqlStorage,
    namespace: &str,
    key: &str,
) -> Result<Option<T>, KernelError> {
    let rows: Vec<ValueRow> = sql.exec(
        "SELECT value FROM kv WHERE namespace = ? AND key = ? LIMIT 1",
        vec![namespace.into(), key.into()],
    ).and_then(|cursor| cursor.to_array()).map_err(storage_failure)?;
    rows.first().map(|row| decode(&row.value)).transpose()
}

pub(crate) fn write_rows(
    sql: &SqlStorage,
    rows: &[(&str, &str, serde_json::Value)],
) -> Result<(), KernelError> {
    let placeholders = vec!["(?, ?, ?)"; rows.len()].join(",");
    let query = format!(
        "INSERT INTO kv (namespace, key, value) VALUES {placeholders} ON CONFLICT (namespace, key) DO UPDATE SET value = excluded.value"
    );
    let mut bindings = Vec::with_capacity(rows.len() * 3);
    for (ns, key, value) in rows {
        bindings.push(SqlStorageValue::from(*ns));
        bindings.push((*key).into());
        bindings.push(encode(value)?.into());
    }
    sql.exec(&query, bindings).map_err(storage_failure)?;
    Ok(())
}

fn insert_log(
    sql: &SqlStorage,
    req: storage::LogAppendReq,
) -> Result<storage::LogAppendRes, KernelError> {
    let data = encode(&req.data)?;
    let stream = req.stream;
    let rows: Vec<SeqRow> = sql.exec(
        "INSERT INTO logs (stream, seq, data) VALUES (?, (SELECT COALESCE(MAX(seq), 0) + 1 FROM logs WHERE stream = ?), ?) RETURNING seq",
        vec![stream.clone().into(), stream.into(), data.into()],
    ).and_then(|cursor| cursor.to_array()).map_err(storage_failure)?;
    let row = rows
        .first()
        .ok_or_else(|| KernelError::plugin("storage", "Missing event sequence"))?;
    Ok(storage::LogAppendRes {
        seq: row.seq as u64,
    })
}

fn compare_append(sql: &SqlStorage, req: storage::LogCompareAppendReq) -> Result<u64, KernelError> {
    let write = req.checkpoint.write;
    if read_kv::<Value>(sql, &write.namespace, &write.key)? != req.checkpoint.expected {
        return Ok(0);
    }
    let seq = insert_log(sql, req.append)?.seq;
    write_rows(sql, &[(&write.namespace, &write.key, write.value)])?;
    Ok(seq)
}

impl DoSqliteStoragePlugin {
    pub fn new(state: std::sync::Arc<worker::State>, hub: StreamHub, env: worker::Env) -> Self {
        Self {
            sql: state.storage().sql(),
            state,
            hub,
            pool: false,
            session: false,
            env,
            overlay: AsyncMutex::new(ProviderOverlay::default()),
            device_ui: None,
        }
    }

    pub(crate) fn with_device_ui(
        mut self,
        ui: Option<std::sync::Arc<crate::device_ui::DeviceUi>>,
    ) -> Self {
        self.device_ui = ui;
        self
    }

    pub(crate) fn for_pool(mut self) -> Self {
        self.pool = true;
        self
    }

    pub(crate) fn for_session(mut self) -> Self {
        self.session = true;
        self
    }

    fn exec(
        &self,
        query: &str,
        bindings: Vec<SqlStorageValue>,
    ) -> Result<worker::SqlCursor, KernelError> {
        self.sql.exec(query, bindings).map_err(storage_failure)
    }

    fn rows<T: DeserializeOwned>(
        &self,
        query: &str,
        bindings: Vec<SqlStorageValue>,
    ) -> Result<Vec<T>, KernelError> {
        self.exec(query, bindings)?
            .to_array()
            .map_err(storage_failure)
    }

    fn open_schema(&self) -> Result<(), KernelError> {
        self.exec(
            "CREATE TABLE IF NOT EXISTS nacho_schema (id INTEGER PRIMARY KEY, version INTEGER NOT NULL)",
            Vec::new(),
        )?;
        let versions: Vec<SeqRow> = self.rows(
            "SELECT version AS seq FROM nacho_schema WHERE id = 1",
            Vec::new(),
        )?;
        if versions.first().is_some_and(|row| row.seq != i64::from(SCHEMA_VERSION)) {
            return Err(KernelError::plugin("storage", "Unsupported Durable Object schema"));
        }
        self.exec(CREATE_KV, Vec::new())?;
        self.exec(CREATE_LOGS, Vec::new())?;
        if !self.pool {
            ensure_vfs_version_triggers(&self.sql)?;
            self.exec(
                "DELETE FROM kv WHERE namespace='acp_host_boat' OR (namespace='acp_remote' AND key IN ('config','hosts'))",
                Vec::new(),
            )?;
            self.exec(
                "UPDATE kv SET value=json_remove(value,'$.api_key') WHERE namespace='sandbox_boat' AND key='config' AND json_extract(value,'$.api_key') IS NOT NULL",
                Vec::new(),
            )?;
        }
        if self.session {
            self.exec(
                "DELETE FROM kv WHERE namespace = ?",
                vec![PROVIDERS_NAMESPACE.into()],
            )?;
        }
        if versions.is_empty() {
            self.exec(
                "INSERT INTO nacho_schema (id, version) VALUES (1, ?)",
                vec![i64::from(SCHEMA_VERSION).into()],
            )?;
        }
        Ok(())
    }

    async fn refresh_provider_overlay(&self, force: bool) {
        let now = now_ms();
        let mut overlay = self.overlay.lock().await;
        if !overlay.needs_refresh(now, force) {
            return;
        }
        match crate::account::fetch_provider_config(&self.env).await {
            Some(response) => {
                overlay.apply_response(&response, now);
                if self.device_ui.is_some()
                    && let Ok(Some(active)) = read_kv(&self.sql, PROVIDERS_NAMESPACE, "active")
                {
                    overlay.put("active", active);
                }
            }
            None => overlay.record_failure(now),
        }
    }

    async fn provider_get(&self, caller: &Caller, req: storage::KvGetReq) -> Result<storage::KvGetRes, KernelError> {
        if !provider_caller(caller) {
            return Ok(storage::KvGetRes { value: None });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        Ok(storage::KvGetRes {
            value: overlay.get(&req.key),
        })
    }

    async fn provider_list_keys(
        &self,
        caller: &Caller,
        req: KvListKeysReq,
    ) -> Result<KvListKeysRes, KernelError> {
        if !provider_caller(caller) {
            return Ok(KvListKeysRes { keys: Vec::new(), next: None });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
        let mut keys: Vec<String> = overlay
            .list(&req.prefix)
            .into_iter()
            .map(|entry| entry.key)
            .filter(|key| after.is_none_or(|cursor| key.as_str() > cursor))
            .collect();
        let next = (keys.len() > limit).then(|| keys[limit - 1].clone());
        keys.truncate(limit);
        Ok(KvListKeysRes { keys, next })
    }

    async fn provider_list_page(
        &self,
        caller: &Caller,
        req: KvListPageReq,
    ) -> Result<KvListPageRes, KernelError> {
        if !provider_caller(caller) {
            return Ok(KvListPageRes {
                entries: Vec::new(),
                next: None,
            });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
        let mut entries: Vec<KvEntry> = overlay
            .list(&req.prefix)
            .into_iter()
            .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
            .collect();
        let next = (entries.len() > limit).then(|| entries[limit - 1].key.clone());
        entries.truncate(limit);
        Ok(KvListPageRes { entries, next })
    }

    async fn provider_list_sizes(
        &self,
        caller: &Caller,
        req: KvListSizesReq,
    ) -> Result<KvListSizesRes, KernelError> {
        if !provider_caller(caller) {
            return Ok(KvListSizesRes {
                entries: Vec::new(),
                next: None,
            });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
        let mut rows: Vec<KvEntry> = overlay
            .list(&req.prefix)
            .into_iter()
            .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
            .collect();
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
        Ok(KvListSizesRes { entries, next })
    }

    async fn provider_list_hashes(
        &self,
        caller: &Caller,
        req: KvListHashesReq,
    ) -> Result<KvListHashesRes, KernelError> {
        if !provider_caller(caller) {
            return Ok(KvListHashesRes {
                entries: Vec::new(),
                next: None,
            });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        let after = req.after.as_deref();
        let limit = req
            .limit
            .unwrap_or(DEFAULT_HASH_LIMIT)
            .clamp(1, MAX_HASH_LIMIT);
        let mut rows: Vec<KvEntry> = overlay
            .list(&req.prefix)
            .into_iter()
            .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
            .collect();
        let next = (rows.len() > limit).then(|| rows[limit - 1].key.clone());
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .map(|entry| {
                let (sha256, size_bytes) = match entry.value.as_str() {
                    Some(text) => (
                        hex_lower(Sha256::digest(text.as_bytes())),
                        text.len(),
                    ),
                    None => {
                        let raw = serde_json::to_string(&entry.value).unwrap_or_default();
                        (
                            hex_lower(Sha256::digest(raw.as_bytes())),
                            raw.len(),
                        )
                    }
                };
                KvEntryHash {
                    key: entry.key,
                    sha256,
                    size_bytes,
                }
            })
            .collect();
        Ok(KvListHashesRes { entries, next })
    }

    async fn provider_list(&self, caller: &Caller, req: KvListReq) -> Result<KvListRes, KernelError> {
        if !provider_caller(caller) {
            return Ok(KvListRes { entries: Vec::new() });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        Ok(KvListRes {
            entries: overlay.list(&req.prefix),
        })
    }

    async fn provider_write(&self, caller: &Caller, req: storage::KvPutReq) -> Result<serde_json::Value, KernelError> {
        if provider_caller(caller) {
            if self.device_ui.is_some() && req.key == "active" {
                self.kv_put_sync(req.clone())?;
            }
            let mut overlay = self.overlay.lock().await;
            overlay.put(&req.key, req.value);
        }
        Ok(json!({ "ok": true }))
    }

    async fn provider_delete(&self, caller: &Caller, req: storage::KvDeleteReq) -> Result<serde_json::Value, KernelError> {
        if provider_caller(caller) {
            let mut overlay = self.overlay.lock().await;
            overlay.remove(&req.key);
        }
        Ok(json!({ "ok": true }))
    }

    async fn provider_compare_put(
        &self,
        caller: &Caller,
        req: KvComparePutReq,
    ) -> Result<bool, KernelError> {
        if !provider_caller(caller) {
            return Ok(false);
        }
        let mut overlay = self.overlay.lock().await;
        let current = overlay.get(&req.write.key);
        if current != req.expected {
            return Ok(false);
        }
        overlay.put(&req.write.key, req.write.value);
        Ok(true)
    }

    async fn overlay_refresh(
        &self,
        caller: &Caller,
        force: bool,
    ) -> Result<serde_json::Value, KernelError> {
        if !self.session {
            return Err(KernelError::plugin("unknown_method", "providers_overlay_refresh"));
        }
        if !caller.is_host() && !provider_caller(caller) {
            return Err(KernelError::plugin("forbidden", "provider overlay refresh is internal"));
        }
        self.refresh_provider_overlay(force).await;
        let rev = self.overlay.lock().await.rev();
        Ok(json!({ "rev": rev }))
    }

    fn kv_get_sync(
        &self,
        caller: &Caller,
        req: storage::KvGetReq,
    ) -> Result<storage::KvGetRes, KernelError> {
        let mut value = read_kv(&self.sql, &req.namespace, &req.key)?;
        if value.is_none()
            && let Some(ui) = &self.device_ui
        {
            value = ui.value(&req.namespace, &req.key);
        }
        match (req.namespace.as_str(), req.key.as_str()) {
            ("runtimes", "default") => value = (!self.pool).then(|| json!("pool")),
            ("sandbox_boat", "config")
                if matches!(
                    caller.plugin_id(),
                    Some("nacho.sandbox-boat" | "nacho.acp-host-boat")
                ) =>
            {
                value = crate::pool::connection(&self.env, value);
            }
            _ => {}
        }
        Ok(storage::KvGetRes { value })
    }

    fn kv_put_sync(&self, mut req: storage::KvPutReq) -> Result<serde_json::Value, KernelError> {
        if req.namespace == "sandbox_boat"
            && req.key == "config"
            && let Some(obj) = req.value.as_object_mut()
        {
            obj.remove("api_key");
        }
        let handled = self.pool
            && crate::pool::legacy_change(&self.sql, &req.namespace, &req.key, Some(&req.value))?;
        if !handled {
            let value = encode(&req.value)?;
            self.exec(
                "INSERT INTO kv (namespace, key, value) VALUES (?, ?, ?) ON CONFLICT (namespace, key) DO UPDATE SET value = excluded.value",
                vec![req.namespace.clone().into(), req.key.clone().into(), value.into()],
            )?;
        }
        if req.namespace == "loop_status" && self.hub.is_root_session(&req.key) {
            let status = nacho_contracts::tools::TurnStatusRes {
                session_id: req.key,
                running: req.value["running"].as_bool().unwrap_or_default(),
                step: req.value["step"].as_u64().unwrap_or_default() as u32,
                detail: req.value["detail"].as_str().map(str::to_owned),
            };
            self.hub.broadcast_status(&status.session_id, json!(status));
        }
        Ok(serde_json::json!({ "ok": true }))
    }

    fn kv_delete_sync(&self, req: storage::KvDeleteReq) -> Result<serde_json::Value, KernelError> {
        if self.pool && crate::pool::legacy_change(&self.sql, &req.namespace, &req.key, None)? {
            return Ok(json!({ "ok": true }));
        }
        self.exec(
            "DELETE FROM kv WHERE namespace = ? AND key = ?",
            vec![req.namespace.clone().into(), req.key.clone().into()],
        )?;
        Ok(serde_json::json!({ "ok": true }))
    }

    fn kv_list_keys_sync(&self, req: storage::KvListKeysReq) -> Result<KvListKeysRes, KernelError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
        let rows: Vec<KeyRow> = self.rows(
            "SELECT key FROM kv WHERE namespace = ? AND substr(key, 1, ?) = ? AND key > ? ORDER BY key LIMIT ?",
            vec![
                req.namespace.into(),
                char_count(&req.prefix).into(),
                req.prefix.into(),
                req.after.unwrap_or_default().into(),
                ((limit + 1) as i64).into(),
            ],
        )?;
        let mut keys: Vec<String> = rows.into_iter().map(|row| row.key).collect();
        let next = (keys.len() > limit).then(|| keys[limit - 1].clone());
        keys.truncate(limit);
        Ok(KvListKeysRes { keys, next })
    }

    fn kv_list_page_sync(&self, req: storage::KvListPageReq) -> Result<KvListPageRes, KernelError> {
        let limit = req.limit.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
        let rows: Vec<KvRow> = self.rows(
            "SELECT key, value FROM kv WHERE namespace = ? AND substr(key, 1, ?) = ? AND key > ? ORDER BY key LIMIT ?",
            vec![
                req.namespace.into(),
                char_count(&req.prefix).into(),
                req.prefix.into(),
                req.after.unwrap_or_default().into(),
                ((limit + 1) as i64).into(),
            ],
        )?;
        let has_more = rows.len() > limit;
        let mut entries = Vec::with_capacity(rows.len().min(limit));
        for row in rows.into_iter().take(limit) {
            entries.push(KvEntry {
                key: row.key,
                value: decode(&row.value)?,
            });
        }
        let next = has_more.then(|| entries.last().map(|entry| entry.key.clone())).flatten();
        Ok(KvListPageRes { entries, next })
    }

    fn kv_list_sizes_sync(&self, req: KvListSizesReq) -> Result<KvListSizesRes, KernelError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
        let rows: Vec<KeySizeRow> = self.rows(
            "SELECT key, CASE WHEN json_type(value) = 'text' THEN length(CAST(json_extract(value, '$') AS BLOB)) ELSE 0 END AS size_bytes FROM kv WHERE namespace = ? AND substr(key, 1, ?) = ? AND key > ? ORDER BY key LIMIT ?",
            vec![
                req.namespace.into(),
                char_count(&req.prefix).into(),
                req.prefix.into(),
                req.after.unwrap_or_default().into(),
                ((limit + 1) as i64).into(),
            ],
        )?;
        let mut entries = rows
            .into_iter()
            .map(|row| KvEntrySize {
                key: row.key,
                size_bytes: row.size_bytes.max(0) as usize,
            })
            .collect::<Vec<_>>();
        let next = (entries.len() > limit).then(|| entries[limit - 1].key.clone());
        entries.truncate(limit);
        Ok(KvListSizesRes { entries, next })
    }

    fn kv_list_hashes_sync(&self, req: KvListHashesReq) -> Result<KvListHashesRes, KernelError> {
        let limit = req
            .limit
            .unwrap_or(DEFAULT_HASH_LIMIT)
            .clamp(1, MAX_HASH_LIMIT);
        let rows: Vec<KvRow> = self.rows(
            "SELECT key, value FROM kv WHERE namespace = ? AND substr(key, 1, ?) = ? AND key > ? ORDER BY key LIMIT ?",
            vec![
                req.namespace.into(),
                char_count(&req.prefix).into(),
                req.prefix.into(),
                req.after.unwrap_or_default().into(),
                ((limit + 1) as i64).into(),
            ],
        )?;
        let has_more = rows.len() > limit;
        let mut entries = Vec::with_capacity(rows.len().min(limit));
        for row in rows.into_iter().take(limit) {
            let (sha256, size_bytes) = value_fingerprint(&row.value);
            entries.push(KvEntryHash {
                key: row.key,
                sha256,
                size_bytes,
            });
        }
        let next = has_more.then(|| entries.last().map(|entry| entry.key.clone())).flatten();
        Ok(KvListHashesRes { entries, next })
    }

    fn kv_list_sync(&self, req: storage::KvListReq) -> Result<storage::KvListRes, KernelError> {
        let rows: Vec<KvRow> = if req.prefix.is_empty() {
            self.rows(
                "SELECT key, value FROM kv WHERE namespace = ? ORDER BY key",
                vec![req.namespace.into()],
            )?
        } else {
            self.rows(
                "SELECT key, value FROM kv WHERE namespace = ? AND substr(key, 1, ?) = ? ORDER BY key",
                vec![
                    req.namespace.into(),
                    char_count(&req.prefix).into(),
                    req.prefix.into(),
                ],
            )?
        };
        let entries = rows
            .into_iter()
            .map(|row| {
                Ok(storage::KvEntry {
                    key: row.key,
                    value: decode(&row.value)?,
                })
            })
            .collect::<Result<Vec<_>, KernelError>>()?;
        Ok(storage::KvListRes { entries })
    }

    fn check_access(
        &self,
        caller: &Caller,
        namespace: &str,
        operation: Operation,
    ) -> Result<(), KernelError> {
        if access::allowed(self.device_ui.is_some(), caller.plugin_id(), namespace, operation) {
            return Ok(());
        }
        check_namespace(caller, namespace)
    }

    async fn account_kv(&self, path: &str, input: Value) -> Result<Value, KernelError> {
        let result = crate::account::edge::internal(&self.env, path, None, &input)
            .await
            .map_err(storage_failure)?;
        if result["error"] == "payload_too_large" {
            return Err(KernelError::plugin("storage", "AGENTS.md exceeds the 64 KiB encoded limit"));
        }
        if result.get("value").is_none() && result["ok"] != true {
            return Err(KernelError::plugin("storage", "Cannot access account setting"));
        }
        Ok(result)
    }

    async fn kv_get(
        &self,
        caller: &Caller,
        req: storage::KvGetReq,
    ) -> Result<storage::KvGetRes, KernelError> {
        self.check_access(caller, &req.namespace, Operation::Get)?;
        if req.namespace == crate::device_ui::WINDOW
            && let Some(ui) = &self.device_ui
        {
            return Ok(storage::KvGetRes { value: ui.value(&req.namespace, &req.key) });
        }
        if let Some(path) = crate::storage_overlay::account_path(&req.namespace, &req.key) {
            let result = self.account_kv(path, json!({})).await?;
            return serde_json::from_value(result).map_err(json_failure);
        }
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_get(caller, req).await;
        }
        self.kv_get_sync(caller, req)
    }

    async fn kv_put(
        &self,
        caller: &Caller,
        req: storage::KvPutReq,
    ) -> Result<serde_json::Value, KernelError> {
        self.check_access(caller, &req.namespace, Operation::Put)?;
        if let Some(path) = crate::storage_overlay::account_path(&req.namespace, &req.key) {
            return self.account_kv(path, json!({"value":req.value})).await;
        }
        if matches!(req.namespace.as_str(), "thread_model" | crate::device_ui::WINDOW)
            && let Some(ui) = &self.device_ui
        {
            if caller.plugin_id() != Some("nacho.ui.conversation") {
                return Err(KernelError::plugin("forbidden", "Thread setting is private."));
            }
            if req.namespace == crate::device_ui::WINDOW {
                return ui.set_window(req.key, req.value);
            }
            return ui.save_model(&self.env, &req).await;
        }
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_write(caller, req).await;
        }
        self.kv_put_sync(req)
    }

    async fn kv_delete(
        &self,
        caller: &Caller,
        req: storage::KvDeleteReq,
    ) -> Result<serde_json::Value, KernelError> {
        self.check_access(caller, &req.namespace, Operation::Delete)?;
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_delete(caller, req).await;
        }
        self.kv_delete_sync(req)
    }

    async fn kv_list(
        &self,
        caller: &Caller,
        req: storage::KvListReq,
    ) -> Result<storage::KvListRes, KernelError> {
        self.check_access(caller, &req.namespace, Operation::List)?;
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_list(caller, req).await;
        }
        if let Some(ui) = &self.device_ui
            && let Some(entries) = ui.list(&req.namespace, &req.prefix)
        {
            return Ok(entries);
        }
        self.kv_list_sync(req)
    }

    async fn kv_list_keys(
        &self,
        caller: &Caller,
        req: KvListKeysReq,
    ) -> Result<KvListKeysRes, KernelError> {
        check_namespace(caller, &req.namespace)?;
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_list_keys(caller, req).await;
        }
        self.kv_list_keys_sync(req)
    }

    async fn kv_list_page(
        &self,
        caller: &Caller,
        req: KvListPageReq,
    ) -> Result<KvListPageRes, KernelError> {
        check_namespace(caller, &req.namespace)?;
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_list_page(caller, req).await;
        }
        self.kv_list_page_sync(req)
    }

    async fn kv_list_sizes(
        &self,
        caller: &Caller,
        req: KvListSizesReq,
    ) -> Result<KvListSizesRes, KernelError> {
        check_namespace(caller, &req.namespace)?;
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_list_sizes(caller, req).await;
        }
        self.kv_list_sizes_sync(req)
    }

    async fn kv_list_hashes(
        &self,
        caller: &Caller,
        req: KvListHashesReq,
    ) -> Result<KvListHashesRes, KernelError> {
        check_namespace(caller, &req.namespace)?;
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_list_hashes(caller, req).await;
        }
        self.kv_list_hashes_sync(req)
    }

    async fn kv_compare_put(
        &self,
        caller: &Caller,
        req: KvComparePutReq,
    ) -> Result<bool, KernelError> {
        check_namespace(caller, &req.write.namespace)?;
        if self.session && is_overlay_namespace(&req.write.namespace) {
            return self.provider_compare_put(caller, req).await;
        }
        let current = read_kv(&self.sql, &req.write.namespace, &req.write.key)?;
        if current != req.expected {
            return Ok(false);
        }
        self.kv_put(caller, req.write).await?;
        Ok(true)
    }

    fn log_compare_append(
        &self,
        caller: &Caller,
        req: storage::LogCompareAppendReq,
    ) -> Result<u64, KernelError> {
        use wasm_bindgen::{JsCast, JsValue, closure::Closure};

        let namespace = &req.checkpoint.write.namespace;
        check_namespace(caller, namespace)?;
        if !crate::pool::access::log_cursor(namespace) {
            return Err(KernelError::plugin(
                "invalid_checkpoint",
                "Log checkpoints must be session event cursors.",
            ));
        }
        let sql = self.sql.clone();
        let transaction = Closure::once(move || {
            compare_append(&sql, req)
                .map(|seq| seq.to_string())
                .map_err(|error| JsValue::from_str(&error.to_string()))
        });
        let failure = |err: JsValue| KernelError::plugin("storage", format!("{err:?}"));
        let storage = self.state.as_raw().storage().map_err(failure)?;
        let method = js_sys::Reflect::get(&storage, &"transactionSync".into()).map_err(failure)?;
        let function = method.dyn_into::<js_sys::Function>().map_err(failure)?;
        let seq = function
            .call1(&storage, transaction.as_ref())
            .map_err(failure)?;
        seq.as_string()
            .and_then(|raw| raw.parse().ok())
            .ok_or_else(|| KernelError::plugin("storage", "Missing transaction result"))
    }

    fn log_read(&self, req: storage::LogReadReq) -> Result<storage::LogReadRes, KernelError> {
        let limit = req.limit.unwrap_or(DEFAULT_LOG_LIMIT).min(MAX_LOG_LIMIT);
        let rows: Vec<LogRow> = self.rows(
            "SELECT seq, data FROM logs WHERE stream = ? AND seq > ? ORDER BY seq LIMIT ?",
            vec![
                req.stream.into(),
                (req.after_seq as i64).into(),
                (limit as i64).into(),
            ],
        )?;
        let entries = rows
            .into_iter()
            .map(|row| {
                Ok(storage::LogEntry {
                    seq: row.seq as u64,
                    data: decode(&row.data)?,
                })
            })
            .collect::<Result<Vec<_>, KernelError>>()?;
        Ok(storage::LogReadRes { entries })
    }

    fn log_tail(&self, req: storage::LogTailQuery) -> Result<storage::LogReadRes, KernelError> {
        let limit = req.tail.limit.min(MAX_LOG_LIMIT);
        let Some(through) = req
            .before_seq
            .map_or(Some(i64::MAX as u64), |seq| seq.checked_sub(1))
        else {
            return Ok(storage::LogReadRes {
                entries: Vec::new(),
            });
        };
        if limit == 0 || through == 0 {
            return Ok(storage::LogReadRes {
                entries: Vec::new(),
            });
        }
        let cursor = i64::try_from(through).unwrap_or(i64::MAX);
        let sql = if req.sequence_only {
            "SELECT seq, 'null' AS data FROM logs WHERE stream = ? AND seq <= ? ORDER BY seq DESC LIMIT ?"
        } else {
            "SELECT seq, data FROM logs WHERE stream = ? AND seq <= ? ORDER BY seq DESC LIMIT ?"
        };
        let mut rows: Vec<LogRow> = self.rows(
            sql,
            vec![
                req.tail.stream.into(),
                cursor.into(),
                (limit as i64).into(),
            ],
        )?;
        rows.reverse();
        let entries = rows
            .into_iter()
            .map(|row| {
                Ok(storage::LogEntry {
                    seq: row.seq as u64,
                    data: decode(&row.data)?,
                })
            })
            .collect::<Result<Vec<_>, KernelError>>()?;
        Ok(storage::LogReadRes { entries })
    }
}

async fn dispatch(
    plugin: &DoSqliteStoragePlugin,
    caller: &Caller,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "kv_compare_put" => {
            let req: KvComparePutReq = input.parse_json()?;
            Payload::json(&plugin.kv_compare_put(caller, req).await?)
        }
        "kv_get" => Payload::json(&plugin.kv_get(caller, input.parse_json()?).await?),
        "kv_put" => Payload::json(&plugin.kv_put(caller, input.parse_json()?).await?),
        "kv_delete" => Payload::json(&plugin.kv_delete(caller, input.parse_json()?).await?),
        "kv_list" => Payload::json(&plugin.kv_list(caller, input.parse_json()?).await?),
        "kv_list_keys" => Payload::json(&plugin.kv_list_keys(caller, input.parse_json()?).await?),
        "kv_list_page" => Payload::json(&plugin.kv_list_page(caller, input.parse_json()?).await?),
        "kv_list_sizes" => Payload::json(&plugin.kv_list_sizes(caller, input.parse_json()?).await?),
        "kv_list_hashes" => {
            Payload::json(&plugin.kv_list_hashes(caller, input.parse_json()?).await?)
        }
        "providers_overlay_refresh" => {
            let request = if input.body.is_empty() {
                Value::Null
            } else {
                input.parse_json::<Value>()?
            };
            let force = request
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            Payload::json(&plugin.overlay_refresh(caller, force).await?)
        }
        "log_append" => Payload::json(&insert_log(&plugin.sql, input.parse_json()?)?),
        "log_compare_append" => {
            Payload::json(&plugin.log_compare_append(caller, input.parse_json()?)?)
        }
        "log_read" => Payload::json(&plugin.log_read(input.parse_json()?)?),
        "log_tail" if let Some(ui) = &plugin.device_ui => {
            ui.history_tail(caller.plugin_id(), input.parse_json()?).await
        }
        "log_tail" => Payload::json(&plugin.log_tail(input.parse_json()?)?),
        other => Err(KernelError::plugin("unknown_method", other)),
    }
}

impl PluginInstance for DoSqliteStoragePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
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
            self.open_schema()?;
            ctx.provide_service(services::STORAGE)?;
            tracing::debug!(plugin = PLUGIN_ID, "mounted");
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if !self.pool
                && caller.plugin_id() == Some("nacho.sandbox-boat")
                && matches!(method, "kv_get" | "kv_compare_put")
                && let Some(data) = input.parse_json::<serde_json::Value>()?.as_object()
                && data
                    .get("namespace")
                    .and_then(serde_json::Value::as_str)
                    == Some("boat_lifecycle")
                && data
                    .get("key")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| s.starts_with("workspace:"))
            {
                let result: serde_json::Value = crate::sandbox_cf::pool_request(
                    &self.env,
                    "https://nacho.internal/internal/workspace-proof",
                    &json!({"method":method,"input":data}),
                )
                .await
                .map_err(|_| KernelError::plugin("pool", "Workspace evidence unavailable"))?;
                return Payload::json(&result);
            }
            dispatch(self, caller, method, input).await
        })
    }
}

pub(crate) fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
