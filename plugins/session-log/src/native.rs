use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use nacho_contracts::services;
use nacho_contracts::session::{GetEventsQuery, GetEventsRes};
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
    LogAppendReq, LogAppendRes, LogEntry, LogReadReq, LogReadRes, LogTailQuery, LogTailReq,
};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::api;
use crate::codec;
use crate::fault::Fault;
use crate::store::Store;

pub struct NativeStore<'a> {
    ctx: &'a Context,
}

impl<'a> NativeStore<'a> {
    pub fn new(ctx: &'a Context) -> Self {
        Self { ctx }
    }

    async fn call<Req: Serialize, Res: DeserializeOwned>(
        &self,
        method: &str,
        request: &Req,
    ) -> Result<Res, Fault> {
        let input = Payload::json(request)?;
        let output = self
            .ctx
            .call_service(services::STORAGE, method, input)
            .await?;
        Ok(output.parse_json()?)
    }

    async fn send<Req: Serialize>(&self, method: &str, request: &Req) -> Result<(), Fault> {
        let input = Payload::json(request)?;
        self.ctx
            .call_service(services::STORAGE, method, input)
            .await?;
        Ok(())
    }

    async fn log_tail_seq(&self, stream: &str) -> Result<Option<u64>, Fault> {
        let request = LogTailReq {
            stream: stream.to_owned(),
            limit: 1,
        };
        let response: LogReadRes = self.call("log_tail", &request).await?;
        Ok(response.entries.last().map(|entry| entry.seq))
    }
}

impl Store for NativeStore<'_> {
    async fn allowed(&self, query: Value) -> Result<bool, Fault> {
        let value: Value = self
            .ctx
            .call_service(services::PERMISSIONS, "evaluate", Payload::json(&query)?)
            .await?
            .parse_json()?;
        Ok(value["allowed"] == true)
    }
    async fn kv_get(&self, namespace: &str, key: &str) -> Result<Option<Value>, Fault> {
        let request = KvGetReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
        };
        let response: KvGetRes = self.call("kv_get", &request).await?;
        Ok(response.value)
    }

    async fn kv_put(&self, namespace: &str, key: &str, value: Value) -> Result<(), Fault> {
        let request = KvPutReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
            value,
        };
        self.send("kv_put", &request).await
    }

    async fn kv_compare_put(&self, request: KvComparePutReq) -> Result<bool, Fault> {
        self.call("kv_compare_put", &request).await
    }

    async fn kv_delete(&self, namespace: &str, key: &str) -> Result<(), Fault> {
        let request = KvDeleteReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
        };
        self.send("kv_delete", &request).await
    }

    async fn kv_list(&self, namespace: &str, prefix: &str) -> Result<Vec<KvEntry>, Fault> {
        let request = KvListReq {
            namespace: namespace.to_owned(),
            prefix: prefix.to_owned(),
        };
        let response: KvListRes = self.call("kv_list", &request).await?;
        Ok(response.entries)
    }

    async fn log_compare_append(
        &self,
        request: nacho_contracts::storage::LogCompareAppendReq,
    ) -> Result<u64, Fault> {
        self.call("log_compare_append", &request).await
    }

    async fn log_compare_put_batch(
        &self,
        request: &nacho_contracts::storage::LogComparePutBatchReq,
    ) -> Result<nacho_contracts::storage::LogComparePutBatchRes, Fault> {
        self.call("log_compare_put_batch", request).await
    }

    async fn log_compare_append_batch(
        &self,
        request: &nacho_contracts::storage::LogCompareAppendBatchReq,
    ) -> Result<Vec<u64>, Fault> {
        self.call("log_compare_append_batch", request).await
    }

    async fn log_append(&self, stream: &str, data: Value) -> Result<u64, Fault> {
        let request = LogAppendReq {
            stream: stream.to_owned(),
            data,
        };
        let response: LogAppendRes = self.call("log_append", &request).await?;
        Ok(response.seq)
    }

    async fn log_read(
        &self,
        stream: &str,
        after_seq: u64,
        limit: Option<usize>,
    ) -> Result<Vec<LogEntry>, Fault> {
        let request = LogReadReq {
            stream: stream.to_owned(),
            after_seq,
            limit,
        };
        let response: LogReadRes = self.call("log_read", &request).await?;
        Ok(response.entries)
    }

    async fn log_tail(
        &self,
        stream: &str,
        before_seq: Option<u64>,
        limit: usize,
    ) -> Result<Vec<LogEntry>, Fault> {
        let request = LogTailQuery {
            tail: LogTailReq {
                stream: stream.to_owned(),
                limit,
            },
            sequence_only: false,
            before_seq,
        };
        let response: LogReadRes = self.call("log_tail", &request).await?;
        Ok(response.entries)
    }

    async fn emit(&self, topic: &str, data: Value) -> Result<(), Fault> {
        self.ctx.emit(topic, Payload::json(&data)?).await?;
        Ok(())
    }
}

struct CachedEvents {
    last_seq: u64,
    bytes: Arc<[u8]>,
}

pub struct SessionLogNativePlugin {
    context: Mutex<Option<Context>>,
    events_cache: RwLock<HashMap<String, CachedEvents>>,
}

impl SessionLogNativePlugin {
    pub fn new() -> Self {
        Self {
            context: Mutex::new(None),
            events_cache: RwLock::new(HashMap::new()),
        }
    }

    fn recovered(&self) -> MutexGuard<'_, Option<Context>> {
        self.context
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn mounted(&self) -> Result<Context, KernelError> {
        self.recovered().clone().ok_or_else(|| {
            KernelError::plugin("not_mounted", "session-log native plugin is not mounted")
        })
    }

    async fn cached_get_events(
        &self,
        store: &NativeStore<'_>,
        body: &[u8],
    ) -> Result<Payload, KernelError> {
        let query: GetEventsQuery = codec::decode(body)?;
        let req = query.req;
        let cacheable = req.after_seq == 0 && req.limit.is_none() && query.before_seq.is_none();
        let stream = codec::stream(&req.session_id);
        let tail_seq = if cacheable {
            store.log_tail_seq(&stream).await.ok()
        } else {
            None
        };
        if let Some(latest) = tail_seq {
            let expected = latest.unwrap_or(0);
            let guard = self.events_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get(&req.session_id)
                && entry.last_seq == expected
            {
                return Ok(json_payload(&entry.bytes));
            }
        }
        let entries = if let Some(before_seq) = query.before_seq {
            store
                .log_read_before(&stream, req.after_seq, before_seq, req.limit.unwrap_or(100))
                .await?
        } else {
            store
                .log_read_all(&stream, req.after_seq, req.limit)
                .await?
        };
        let last_seq = entries.last().map_or(0, |entry| entry.seq);
        let events = entries
            .into_iter()
            .map(|entry| codec::event_from_record_owned(entry.seq, &req.session_id, entry.data))
            .collect();
        let payload = Payload::json(&GetEventsRes { events })?;
        if cacheable {
            let mut guard = self.events_cache.write().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                req.session_id,
                CachedEvents {
                    last_seq,
                    bytes: Arc::from(payload.body.as_slice()),
                },
            );
        }
        Ok(payload)
    }

    fn invalidate_from_input(&self, method: &str, body: &[u8]) {
        if !matches!(
            method,
            "project_remote"
                | "project_remote_batch"
                | "project_remote_tail"
                | "project_remote_before"
                | "append_event"
                | "delete_session"
                | "fork_session"
        ) {
            return;
        }
        if self
            .events_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return;
        }
        let target = codec::extract_target_session(body);
        let mut guard = self.events_cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = target {
            guard.remove(&id);
        } else {
            guard.clear();
        }
    }
}

fn json_payload(bytes: &[u8]) -> Payload {
    Payload {
        content_type: "application/json".to_owned(),
        body: bytes.to_vec(),
    }
}

impl Default for SessionLogNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for SessionLogNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

    fn describe(&self) -> Manifest {
        crate::kernel_manifest()
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::SESSION)?;
            *self.recovered() = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.recovered().take();
            self.events_cache
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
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
            if service != services::SESSION {
                return Err(KernelError::plugin(
                    "unknown_service",
                    format!("unsupported service {service}"),
                ));
            }
            let context = self.mounted()?;
            let store = NativeStore::new(&context);
            if method == "get_events" {
                return self.cached_get_events(&store, &input.body).await;
            }
            let output = api::handle(&store, method, &input.body).await?;
            self.invalidate_from_input(method, &input.body);
            Payload::json(&output)
        })
    }
}
