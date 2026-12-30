use std::future::Future;

use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
    LogAppendReq, LogAppendRes, LogEntry, LogReadReq, LogReadRes,
};
use nacho_sdk::{Payload, PluginCtx};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::fault::Fault;

const READ_PAGE: usize = 1_000;

#[cfg(target_arch = "wasm32")]
pub trait MaybeSend {}

#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSend for T {}

#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSend: Send {}

#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + ?Sized> MaybeSend for T {}

pub trait Store {
    fn allowed(&self, query: Value) -> impl Future<Output = Result<bool, Fault>> + MaybeSend;
    fn kv_get(
        &self,
        namespace: &str,
        key: &str,
    ) -> impl Future<Output = Result<Option<Value>, Fault>> + MaybeSend;

    fn kv_put(
        &self,
        namespace: &str,
        key: &str,
        value: Value,
    ) -> impl Future<Output = Result<(), Fault>> + MaybeSend;

    fn kv_compare_put(
        &self,
        request: KvComparePutReq,
    ) -> impl Future<Output = Result<bool, Fault>> + MaybeSend;

    fn kv_delete(
        &self,
        namespace: &str,
        key: &str,
    ) -> impl Future<Output = Result<(), Fault>> + MaybeSend;

    fn kv_list(
        &self,
        namespace: &str,
        prefix: &str,
    ) -> impl Future<Output = Result<Vec<KvEntry>, Fault>> + MaybeSend;

    fn log_compare_append(
        &self,
        request: nacho_contracts::storage::LogCompareAppendReq,
    ) -> impl Future<Output = Result<u64, Fault>> + MaybeSend;

    fn log_compare_put_batch(
        &self,
        _request: &nacho_contracts::storage::LogComparePutBatchReq,
    ) -> impl Future<Output = Result<nacho_contracts::storage::LogComparePutBatchRes, Fault>> + MaybeSend
    {
        async { Err(Fault::new("unknown_method", "log_compare_put_batch")) }
    }

    fn log_compare_append_batch(
        &self,
        _request: &nacho_contracts::storage::LogCompareAppendBatchReq,
    ) -> impl Future<Output = Result<Vec<u64>, Fault>> + MaybeSend {
        async { Err(Fault::new("unknown_method", "log_compare_append_batch")) }
    }

    fn log_append(
        &self,
        stream: &str,
        data: Value,
    ) -> impl Future<Output = Result<u64, Fault>> + MaybeSend;

    fn log_read(
        &self,
        stream: &str,
        after_seq: u64,
        limit: Option<usize>,
    ) -> impl Future<Output = Result<Vec<LogEntry>, Fault>> + MaybeSend;

    fn log_tail(
        &self,
        stream: &str,
        before_seq: Option<u64>,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<LogEntry>, Fault>> + MaybeSend;

    fn log_read_before(
        &self,
        stream: &str,
        after_seq: u64,
        before_seq: u64,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<LogEntry>, Fault>> + MaybeSend
    where
        Self: Sync,
    {
        async move {
            if limit == 0 || before_seq <= after_seq.saturating_add(1) {
                return Ok(Vec::new());
            }
            let tail = self.log_tail(stream, Some(before_seq), limit).await?;
            if tail.last().is_none_or(|entry| entry.seq < before_seq) {
                return Ok(tail
                    .into_iter()
                    .filter(|entry| entry.seq > after_seq)
                    .collect());
            }
            let mut collected = Vec::new();
            let mut upper = before_seq;
            let mut window = limit.max(16);
            while upper > after_seq.saturating_add(1) && collected.len() < limit {
                let start = upper.saturating_sub(window as u64 + 1).max(after_seq);
                let page = self.log_read(stream, start, Some(window)).await?;
                let mut chunk: Vec<LogEntry> = page
                    .into_iter()
                    .filter(|entry| entry.seq > after_seq && entry.seq < upper)
                    .collect();
                if !chunk.is_empty() {
                    chunk.extend(collected);
                    collected = chunk;
                }
                if start == after_seq {
                    break;
                }
                upper = start.saturating_add(1);
                window = window.saturating_mul(2).min(512);
            }
            if collected.len() > limit {
                let excess = collected.len() - limit;
                collected.drain(..excess);
            }
            Ok(collected)
        }
    }

    fn log_read_all(
        &self,
        stream: &str,
        after_seq: u64,
        limit: Option<usize>,
    ) -> impl Future<Output = Result<Vec<LogEntry>, Fault>> + MaybeSend
    where
        Self: Sync,
    {
        async move {
            if limit.is_some() {
                return self.log_read(stream, after_seq, limit).await;
            }
            let mut entries = Vec::new();
            let mut cursor = after_seq;
            loop {
                let page = self.log_read(stream, cursor, Some(READ_PAGE)).await?;
                let Some(last) = page.last().filter(|entry| entry.seq > cursor) else {
                    break;
                };
                cursor = last.seq;
                entries.extend(page);
            }
            Ok(entries)
        }
    }

    fn emit(&self, topic: &str, data: Value)
    -> impl Future<Output = Result<(), Fault>> + MaybeSend;
}

pub struct GuestStore {
    ctx: PluginCtx,
}

impl GuestStore {
    pub fn new(ctx: PluginCtx) -> Self {
        Self { ctx }
    }

    fn call<Req: Serialize, Res: DeserializeOwned>(
        &self,
        method: &str,
        request: &Req,
    ) -> Result<Res, Fault> {
        Ok(self.ctx.call_json(services::STORAGE, method, request)?)
    }

    fn send<Req: Serialize>(&self, method: &str, request: &Req) -> Result<(), Fault> {
        let payload = Payload::json(request)?;
        self.ctx.call_service(services::STORAGE, method, payload)?;
        Ok(())
    }

    pub(crate) fn log_tail_seq(&self, stream: &str) -> Result<Option<u64>, Fault> {
        let request = nacho_contracts::storage::LogTailReq {
            stream: stream.to_owned(),
            limit: 1,
        };
        let response: LogReadRes = self.call("log_tail", &request)?;
        Ok(response.entries.last().map(|entry| entry.seq))
    }
}

impl Store for GuestStore {
    async fn allowed(&self, query: Value) -> Result<bool, Fault> {
        let value: Value = self
            .ctx
            .call_json(services::PERMISSIONS, "evaluate", &query)?;
        Ok(value["allowed"] == true)
    }
    async fn kv_get(&self, namespace: &str, key: &str) -> Result<Option<Value>, Fault> {
        let request = KvGetReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
        };
        let response: KvGetRes = self.call("kv_get", &request)?;
        Ok(response.value)
    }

    async fn kv_put(&self, namespace: &str, key: &str, value: Value) -> Result<(), Fault> {
        let request = KvPutReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
            value,
        };
        self.send("kv_put", &request)
    }

    async fn kv_compare_put(&self, request: KvComparePutReq) -> Result<bool, Fault> {
        self.call("kv_compare_put", &request)
    }

    async fn kv_delete(&self, namespace: &str, key: &str) -> Result<(), Fault> {
        let request = KvDeleteReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
        };
        self.send("kv_delete", &request)
    }

    async fn kv_list(&self, namespace: &str, prefix: &str) -> Result<Vec<KvEntry>, Fault> {
        let request = KvListReq {
            namespace: namespace.to_owned(),
            prefix: prefix.to_owned(),
        };
        let response: KvListRes = self.call("kv_list", &request)?;
        Ok(response.entries)
    }

    async fn log_compare_append(
        &self,
        request: nacho_contracts::storage::LogCompareAppendReq,
    ) -> Result<u64, Fault> {
        self.call("log_compare_append", &request)
    }

    async fn log_compare_put_batch(
        &self,
        request: &nacho_contracts::storage::LogComparePutBatchReq,
    ) -> Result<nacho_contracts::storage::LogComparePutBatchRes, Fault> {
        self.call("log_compare_put_batch", request)
    }

    async fn log_compare_append_batch(
        &self,
        request: &nacho_contracts::storage::LogCompareAppendBatchReq,
    ) -> Result<Vec<u64>, Fault> {
        self.call("log_compare_append_batch", request)
    }

    async fn log_append(&self, stream: &str, data: Value) -> Result<u64, Fault> {
        let request = LogAppendReq {
            stream: stream.to_owned(),
            data,
        };
        let response: LogAppendRes = self.call("log_append", &request)?;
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
        let response: LogReadRes = self.call("log_read", &request)?;
        Ok(response.entries)
    }

    async fn log_tail(
        &self,
        stream: &str,
        before_seq: Option<u64>,
        limit: usize,
    ) -> Result<Vec<LogEntry>, Fault> {
        let request = nacho_contracts::storage::LogTailQuery {
            tail: nacho_contracts::storage::LogTailReq {
                stream: stream.to_owned(),
                limit,
            },
            sequence_only: false,
            before_seq,
        };
        let response: LogReadRes = self.call("log_tail", &request)?;
        Ok(response.entries)
    }

    async fn emit(&self, topic: &str, data: Value) -> Result<(), Fault> {
        self.ctx.emit_json(topic, &data)?;
        Ok(())
    }
}
