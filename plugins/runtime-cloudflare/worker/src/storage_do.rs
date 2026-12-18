use futures_util::lock::Mutex as AsyncMutex;
use nacho_contracts::storage::{KvComparePutReq, KvListReq, KvListRes};
use nacho_contracts::{services, storage};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use worker::{SqlStorage, SqlStorageValue};

use crate::storage_overlay::{ProviderOverlay, is_overlay_namespace, PROVIDERS_NAMESPACE};
use crate::stream_cf::StreamHub;

pub(crate) const SCHEMA_VERSION: u32 = 1;
const PLUGIN_ID: &str = "nacho.cf.storage-do";
const VERSION: &str = "0.1.0";
const DEFAULT_LOG_LIMIT: usize = 512;
const MAX_LOG_LIMIT: usize = 4096;
const CREATE_KV: &str = "CREATE TABLE IF NOT EXISTS kv (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (namespace, key))";
const CREATE_LOGS: &str = "CREATE TABLE IF NOT EXISTS logs (stream TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (stream, seq))";

pub struct DoSqliteStoragePlugin {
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
        Some("nacho.github") => lower == "github",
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

impl DoSqliteStoragePlugin {
    pub fn new(sql: SqlStorage, hub: StreamHub, env: worker::Env) -> Self {
        Self {
            sql,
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
        if versions.first().is_some_and(|row| row.seq != i64::from(SCHEMA_VERSION)) {
            return Err(KernelError::plugin("storage", "Unsupported Durable Object schema"));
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

    async fn kv_get(
        &self,
        caller: &Caller,
        req: storage::KvGetReq,
    ) -> Result<storage::KvGetRes, KernelError> {
        check_namespace(caller, &req.namespace)?;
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

    fn log_append(&self, req: storage::LogAppendReq) -> Result<storage::LogAppendRes, KernelError> {
        let data = encode(&req.data)?;
        let stream = req.stream;
        let rows: Vec<SeqRow> = self.rows(
            "INSERT INTO logs (stream, seq, data) VALUES (?, (SELECT COALESCE(MAX(seq), 0) + 1 FROM logs WHERE stream = ?), ?) RETURNING seq",
            vec![stream.clone().into(), stream.into(), data.into()],
        )?;
        let seq = rows.first().map_or(0, |row| row.seq) as u64;
        Ok(storage::LogAppendRes { seq })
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
        "log_append" => Payload::json(&plugin.log_append(input.parse_json()?)?),
        "log_read" => Payload::json(&plugin.log_read(input.parse_json()?)?),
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
