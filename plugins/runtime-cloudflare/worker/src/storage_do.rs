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

use crate::storage_overlay::{PROVIDERS_NAMESPACE, ProviderOverlay, is_overlay_namespace};
use crate::stream_cf::StreamHub;

pub(crate) const SCHEMA_VERSION: u32 = 1;
const PLUGIN_ID: &str = "nacho.cf.storage-do";
const VERSION: &str = "0.1.0";
const LOG_PAGE_BYTES: usize = 2 * 1024 * 1024;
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

fn prefix_upper_bound(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    for (idx, ch) in prefix.char_indices().rev() {
        let code = u32::from(ch);
        let next = if code == 0xD7FF {
            Some('\u{E000}')
        } else if code < 0x10_FFFF {
            char::from_u32(code + 1)
        } else {
            None
        };
        if let Some(next_ch) = next {
            let mut out = String::with_capacity(idx + next_ch.len_utf8());
            out.push_str(&prefix[..idx]);
            out.push(next_ch);
            return Some(out);
        }
    }
    None
}

fn kv_range_sql(
    select_cols: &str,
    namespace: String,
    prefix: &str,
    after: Option<&str>,
    limit_plus_one: Option<usize>,
) -> (String, Vec<SqlStorageValue>) {
    let mut sql = format!("SELECT {select_cols} FROM kv WHERE namespace = ?");
    let mut params: Vec<SqlStorageValue> = vec![namespace.into()];
    match after {
        Some(cursor) if !cursor.is_empty() && cursor >= prefix => {
            sql.push_str(" AND key > ?");
            params.push(cursor.to_owned().into());
        }
        _ if !prefix.is_empty() => {
            sql.push_str(" AND key >= ?");
            params.push(prefix.to_owned().into());
        }
        _ => {}
    }
    if let Some(upper) = prefix_upper_bound(prefix) {
        sql.push_str(" AND key < ?");
        params.push(upper.into());
    }
    sql.push_str(" ORDER BY key");
    if let Some(limit) = limit_plus_one {
        sql.push_str(" LIMIT ?");
        params.push((limit as i64).into());
    }
    (sql, params)
}

fn value_fingerprint(value_json: &str) -> (String, usize) {
    if let Ok(text) = serde_json::from_str::<String>(value_json) {
        return (hex_lower(Sha256::digest(text.as_bytes())), text.len());
    }
    (
        hex_lower(Sha256::digest(value_json.as_bytes())),
        value_json.len(),
    )
}

fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}


fn check_stream(caller:&Caller,stream:&str)->Result<(),KernelError>{
 if stream.starts_with("channel:") && !caller.is_host() && caller.plugin_id()!=Some("nacho.channels"){
 return Err(KernelError::plugin("forbidden_stream","Private channel stream"))
 }
 Ok(())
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
        Some("nacho.channels") => lower.starts_with("channels_")||lower=="orchestration_mailbox",
        Some("nacho.permissions") => {
            matches!(
                lower.as_str(),
                "permissions_meta" | "permissions_specs" | "permissions_zones"
            )
        }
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
    let rows: Vec<ValueRow> = sql
        .exec(
            "SELECT value FROM kv WHERE namespace = ? AND key = ? LIMIT 1",
            vec![namespace.into(), key.into()],
        )
        .and_then(|cursor| cursor.to_array())
        .map_err(storage_failure)?;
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
        }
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
        if versions
            .first()
            .is_some_and(|row| row.seq != i64::from(SCHEMA_VERSION))
        {
            return Err(KernelError::plugin(
                "storage",
                "Unsupported Durable Object schema",
            ));
        }
        self.exec(CREATE_KV, Vec::new())?;
        self.exec(CREATE_LOGS, Vec::new())?;
        if !self.pool {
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
            }
            None => overlay.record_failure(now),
        }
    }

    async fn provider_get(
        &self,
        caller: &Caller,
        req: storage::KvGetReq,
    ) -> Result<storage::KvGetRes, KernelError> {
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
            return Ok(KvListKeysRes {
                keys: Vec::new(),
                next: None,
            });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        let after = req.after.as_deref();
        let limit = req
            .limit
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);
        let mut keys: Vec<String> = overlay
            .iter_range(&req.prefix, after)
            .take(limit + 1)
            .map(|(key, _)| key.to_owned())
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
        let limit = req
            .limit
            .unwrap_or(DEFAULT_PAGE_LIMIT)
            .clamp(1, MAX_PAGE_LIMIT);
        let mut rows: Vec<(&str, &Value)> = overlay
            .iter_range(&req.prefix, after)
            .take(limit + 1)
            .collect();
        let next = (rows.len() > limit).then(|| rows[limit - 1].0.to_owned());
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .map(|(key, value)| KvEntry {
                key: key.to_owned(),
                value: value.clone(),
            })
            .collect();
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
        let limit = req
            .limit
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);
        let mut rows: Vec<(&str, &Value)> = overlay
            .iter_range(&req.prefix, after)
            .take(limit + 1)
            .collect();
        let next = (rows.len() > limit).then(|| rows[limit - 1].0.to_owned());
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .filter_map(|(key, value)| {
                value.as_str().map(|content| KvEntrySize {
                    key: key.to_owned(),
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
        let mut rows: Vec<(&str, &Value)> = overlay
            .iter_range(&req.prefix, after)
            .take(limit + 1)
            .collect();
        let next = (rows.len() > limit).then(|| rows[limit - 1].0.to_owned());
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .map(|(key, value)| {
                let (sha256, size_bytes) = match value.as_str() {
                    Some(text) => (hex_lower(Sha256::digest(text.as_bytes())), text.len()),
                    None => {
                        let raw = serde_json::to_string(value).unwrap_or_default();
                        (hex_lower(Sha256::digest(raw.as_bytes())), raw.len())
                    }
                };
                KvEntryHash {
                    key: key.to_owned(),
                    sha256,
                    size_bytes,
                }
            })
            .collect();
        Ok(KvListHashesRes { entries, next })
    }

    async fn provider_list(
        &self,
        caller: &Caller,
        req: KvListReq,
    ) -> Result<KvListRes, KernelError> {
        if !provider_caller(caller) {
            return Ok(KvListRes {
                entries: Vec::new(),
            });
        }
        self.refresh_provider_overlay(false).await;
        let overlay = self.overlay.lock().await;
        Ok(KvListRes {
            entries: overlay.list(&req.prefix),
        })
    }

    async fn provider_write(
        &self,
        caller: &Caller,
        req: storage::KvPutReq,
    ) -> Result<serde_json::Value, KernelError> {
        if provider_caller(caller) {
            let mut overlay = self.overlay.lock().await;
            overlay.put(&req.key, req.value);
        }
        Ok(json!({ "ok": true }))
    }

    async fn provider_delete(
        &self,
        caller: &Caller,
        req: storage::KvDeleteReq,
    ) -> Result<serde_json::Value, KernelError> {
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
            return Err(KernelError::plugin(
                "unknown_method",
                "providers_overlay_refresh",
            ));
        }
        if !caller.is_host() && !provider_caller(caller) {
            return Err(KernelError::plugin(
                "forbidden",
                "provider overlay refresh is internal",
            ));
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
        let limit = req
            .limit
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);
        let (sql, params) = kv_range_sql(
            "key",
            req.namespace,
            &req.prefix,
            req.after.as_deref(),
            Some(limit + 1),
        );
        let rows: Vec<KeyRow> = self.rows(&sql, params)?;
        let mut keys: Vec<String> = rows.into_iter().map(|row| row.key).collect();
        let next = (keys.len() > limit).then(|| keys[limit - 1].clone());
        keys.truncate(limit);
        Ok(KvListKeysRes { keys, next })
    }

    fn kv_list_page_sync(&self, req: storage::KvListPageReq) -> Result<KvListPageRes, KernelError> {
        let limit = req
            .limit
            .unwrap_or(DEFAULT_PAGE_LIMIT)
            .clamp(1, MAX_PAGE_LIMIT);
        let (sql, params) = kv_range_sql(
            "key, value",
            req.namespace,
            &req.prefix,
            req.after.as_deref(),
            Some(limit + 1),
        );
        let rows: Vec<KvRow> = self.rows(&sql, params)?;
        let has_more = rows.len() > limit;
        let mut entries = Vec::with_capacity(rows.len().min(limit));
        for row in rows.into_iter().take(limit) {
            entries.push(KvEntry {
                key: row.key,
                value: decode(&row.value)?,
            });
        }
        let next = has_more
            .then(|| entries.last().map(|entry| entry.key.clone()))
            .flatten();
        Ok(KvListPageRes { entries, next })
    }

    fn kv_list_sizes_sync(&self, req: KvListSizesReq) -> Result<KvListSizesRes, KernelError> {
        let limit = req
            .limit
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);
        let (sql, params) = kv_range_sql(
            "key, CASE WHEN json_type(value) = 'text' THEN length(CAST(json_extract(value, '$') AS BLOB)) ELSE 0 END AS size_bytes",
            req.namespace,
            &req.prefix,
            req.after.as_deref(),
            Some(limit + 1),
        );
        let rows: Vec<KeySizeRow> = self.rows(&sql, params)?;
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
        let (sql, params) = kv_range_sql(
            "key, value",
            req.namespace,
            &req.prefix,
            req.after.as_deref(),
            Some(limit + 1),
        );
        let rows: Vec<KvRow> = self.rows(&sql, params)?;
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
        let next = has_more
            .then(|| entries.last().map(|entry| entry.key.clone()))
            .flatten();
        Ok(KvListHashesRes { entries, next })
    }

    fn kv_list_sync(&self, req: storage::KvListReq) -> Result<storage::KvListRes, KernelError> {
        let (sql, params) = kv_range_sql("key, value", req.namespace, &req.prefix, None, None);
        let rows: Vec<KvRow> = self.rows(&sql, params)?;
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

    async fn account_kv(&self, path: &str, input: Value) -> Result<Value, KernelError> {
        let result = crate::account::edge::internal(&self.env, path, None, &input)
            .await
            .map_err(storage_failure)?;
        if result["error"] == "payload_too_large" {
            return Err(KernelError::plugin(
                "storage",
                "AGENTS.md exceeds the 64 KiB encoded limit",
            ));
        }
        if result.get("value").is_none() && result["ok"] != true {
            return Err(KernelError::plugin(
                "storage",
                "Cannot access account setting",
            ));
        }
        Ok(result)
    }

    async fn kv_get(
        &self,
        caller: &Caller,
        req: storage::KvGetReq,
    ) -> Result<storage::KvGetRes, KernelError> {
        check_namespace(caller, &req.namespace)?;
        if self.session
            && req.namespace == nacho_contracts::permissions::ZONES_NAMESPACE
            && nacho_contracts::permissions::valid_zone_id(&req.key)
        {
            let stored = self.kv_get_sync(caller, req.clone())?;
            if stored
                .value
                .as_ref()
                .is_some_and(|v| v["named"] != true && req.key != "root")
            {
                return Ok(stored);
            }
            refresh_zones(&self.env, &self.sql).await?;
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
        check_namespace(caller, &req.namespace)?;
        if let Some(path) = crate::storage_overlay::account_path(&req.namespace, &req.key) {
            return self.account_kv(path, json!({"value":req.value})).await;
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
        check_namespace(caller, &req.namespace)?;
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
        check_namespace(caller, &req.namespace)?;
        if self.session && is_overlay_namespace(&req.namespace) {
            return self.provider_list(caller, req).await;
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
        let shared_zone = !self.session && !self.pool
            && req.write.namespace == nacho_contracts::permissions::ZONES_NAMESPACE;
        if shared_zone && req.write.key != "root" && req.write.value["named"] == false
            && req.write.value["parent_zone_id"].is_null()
        {
            let body = json!({"zone_id":req.write.key});
            let result = crate::account::edge::internal(&self.env, "/internal/zone-in-use", None, &body)
                .await.map_err(storage_failure)?;
            if result["in_use"] != false {
                return Err(KernelError::plugin("zone_in_use", "Zone has active threads"));
            }
        }
        let current = read_kv(&self.sql, &req.write.namespace, &req.write.key)?;
        if current != req.expected {
            return Ok(false);
        }
        if shared_zone && !self.rows::<Value>(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='github_cloud_account'", vec![]
        )?.is_empty() {
            self.sql
                .exec(
                    "UPDATE github_cloud_account SET policy_revision=policy_revision+1 WHERE id=1",
                    vec![],
                )
                .map_err(storage_failure)?;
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
        check_stream(caller,&req.append.stream)?;
        if namespace!="channels_meta" && !crate::pool::access::log_cursor(namespace) {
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

    fn log_page(
        &self,
        query: &str,
        bindings: Vec<SqlStorageValue>,
    ) -> Result<storage::LogReadRes, KernelError> {
        let cursor = self.exec(query, bindings)?;
        let mut entries = Vec::new();
        let mut remaining = LOG_PAGE_BYTES;
        for row in cursor.next::<LogRow>() {
            let row = row.map_err(storage_failure)?;
            if !entries.is_empty() && row.data.len() > remaining {
                break;
            }
            remaining = remaining.saturating_sub(row.data.len());
            entries.push(storage::LogEntry {
                seq: row.seq as u64,
                data: decode(&row.data)?,
            });
            if remaining == 0 {
                break;
            }
        }
        Ok(storage::LogReadRes { entries })
    }

    fn log_read(&self, req: storage::LogReadReq) -> Result<storage::LogReadRes, KernelError> {
        let limit = req.limit.unwrap_or(DEFAULT_LOG_LIMIT).min(MAX_LOG_LIMIT);
        self.log_page(
            "SELECT seq, data FROM logs WHERE stream = ? AND seq > ? ORDER BY seq LIMIT ?",
            vec![
                req.stream.into(),
                (req.after_seq as i64).into(),
                (limit as i64).into(),
            ],
        )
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
        let mut page = self.log_page(
            sql,
            vec![req.tail.stream.into(), cursor.into(), (limit as i64).into()],
        )?;
        page.entries.reverse();
        Ok(page)
    }
}

async fn dispatch(
    plugin: &DoSqliteStoragePlugin,
    caller: &Caller,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    if matches!(method,"log_read"|"log_append"|"log_tail"){
        let req=input.parse_json::<storage::LogReadReq>()?;
        check_stream(caller,&req.stream)?;
    }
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
                && data.get("namespace").and_then(serde_json::Value::as_str)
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
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut out = vec![0u8; bytes.len() * 2];
    for (idx, &byte) in bytes.iter().enumerate() {
        out[idx * 2] = HEX[usize::from(byte >> 4)];
        out[idx * 2 + 1] = HEX[usize::from(byte & 0x0f)];
    }
    String::from_utf8(out).unwrap_or_default()
}

pub(crate) async fn refresh_zones(env: &worker::Env, sql: &SqlStorage) -> Result<(), KernelError> {
    use nacho_contracts::permissions::{ListZonesRes, ZONES_NAMESPACE};
    let fetch = || -> worker::Result<_> {
        let stub = env
            .durable_object("NACHO_SESSION")?
            .id_from_name("ui")?
            .get_stub()?;
        Ok(stub)
    };
    let stub = fetch().map_err(storage_failure)?;
    let mut response = stub
        .fetch_with_str("https://nacho.internal/internal/named-zones")
        .await
        .map_err(storage_failure)?;
    let list: ListZonesRes = response.json().await.map_err(storage_failure)?;
    if !list.zones.iter().any(|z| z.zone_id == "root") {
        return Err(KernelError::plugin("zone_unavailable", "Missing root"));
    }
    ensure_tables(sql)?;
    sql.exec("DELETE FROM kv WHERE namespace='permissions_zones' AND (key='root' OR json_extract(value,'$.named')=1)",vec![]).map_err(storage_failure)?;
    for z in list.zones {
        write_rows(sql, &[(ZONES_NAMESPACE, &z.zone_id, json!(z))])?
    }
    Ok(())
}
