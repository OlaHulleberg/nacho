use super::*;
use nacho_contracts::storage::{
    KvComparePutReq, LogCompareAppendBatchReq, LogCompareAppendReq, LogTailQuery,
};
use serde_json::Value;

type Writes = BTreeMap<(String, String), Option<Value>>;

#[derive(Default)]
struct Pending {
    writes: Writes,
    overlay: Writes,
    memory_expected: Writes,
    expected: Writes,
    logs: BTreeMap<String, Vec<LogEntry>>,
}

#[derive(Default)]
pub(crate) struct KvStage {
    pending: Mutex<Pending>,
    storage: std::sync::OnceLock<SqliteStoragePlugin>,
}

impl KvStage {
    pub(super) fn bind(&self, storage: &SqliteStoragePlugin) {
        self.storage.get_or_init(|| storage.clone());
    }

    pub(crate) fn bound_storage(&self) -> Result<&SqliteStoragePlugin, KernelError> {
        self.storage
            .get()
            .ok_or_else(|| KernelError::plugin("storage", "atomic storage unavailable"))
    }

    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn put(&self, req: KvPutReq) {
        self.pending()
            .write((req.namespace, req.key), Some(req.value), false);
    }

    pub(crate) fn delete(&self, namespace: &str, key: &str) {
        self.pending()
            .write((namespace.to_owned(), key.to_owned()), None, false);
    }

    pub(crate) fn commit(&self, storage: &SqliteStoragePlugin) -> Result<(), KernelError> {
        let pending = self.pending();
        if pending.writes.is_empty() && pending.logs.is_empty() && pending.expected.is_empty() {
            let mut cache = storage.cache.write().unwrap_or_else(|e| e.into_inner());
            pending.check_memory(&cache)?;
            pending.publish(&mut cache);
            return Ok(());
        }
        let mut connection = storage.connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_err)?;
        pending.persist(&tx)?;
        if !pending.memory_expected.is_empty() {
            let mut cache = storage.cache.write().unwrap_or_else(|e| e.into_inner());
            pending.check_memory(&cache)?;
            cache
                .reserved
                .extend(pending.memory_expected.keys().cloned());
        }
        let result = tx.commit().map_err(storage_err);
        let mut cache = storage.cache.write().unwrap_or_else(|e| e.into_inner());
        for key in pending.memory_expected.keys() {
            cache.reserved.remove(key);
        }
        result?;
        pending.publish(&mut cache);
        Ok(())
    }

    fn stage_get(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: KvGetReq = input.parse_json()?;
        storage.authorize_namespace(caller, &req.namespace)?;
        let key = (req.namespace, req.key);
        let pending = self.pending();
        if !pending.overlay.contains_key(&key) && !pending.writes.contains_key(&key) {
            drop(pending);
            return storage.kv_get(caller, input);
        }
        if pending.overlay.get(&key) == Some(&None)
            && storage
                .cache
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .cold_key(&key.0, &key.1)
        {
            storage.ensure_namespace(&key.0)?;
        }
        let cache = storage.cache.read().unwrap_or_else(|e| e.into_inner());
        let value = pending.visible(&key, &cache).cloned();
        Payload::json(&KvGetRes { value })
    }

    fn stage_delete(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let mutation: KvMutation<KvDeleteReq> = input.parse_json()?;
        let req = mutation.request;
        storage.authorize_namespace(caller, &req.namespace)?;
        let key = (req.namespace, req.key);
        let mut pending = self.pending();
        let cache = storage.cache.read().unwrap_or_else(|e| e.into_inner());
        let ephemeral = mutation.ephemeral
            || (!pending.writes.contains_key(&key) && !cache.might_persist(&key.0, &key.1));
        pending.write(key, None, ephemeral);
        ok_payload()
    }

    fn stage_compare(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let mutation: KvMutation<KvComparePutReq> = input.parse_json()?;
        if mutation.lease.is_some() {
            return Err(KernelError::plugin("staging", "Cannot stage a call lease"));
        }
        if mutation.ephemeral {
            self.pending()
                .compare_memory(storage, caller, mutation.request)
        } else {
            self.pending()
                .compare(storage, caller, mutation.request, None)
        }
    }
    pub(super) fn dispatch(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        match StorageMethod::parse(method)? {
            StorageMethod::Meta => storage.dispatch(caller, method, input),
            StorageMethod::KvPut => {
                let mutation: KvMutation<KvPutReq> = input.parse_json()?;
                if mutation.lease.is_some() {
                    return Err(KernelError::plugin("staging", "Cannot stage a call lease"));
                }
                let req = mutation.request;
                storage.authorize_namespace(caller, &req.namespace)?;
                self.pending().write(
                    (req.namespace, req.key),
                    Some(req.value),
                    mutation.ephemeral,
                );
                ok_payload()
            }
            StorageMethod::KvDelete => self.stage_delete(storage, caller, input),
            StorageMethod::KvGet => self.stage_get(storage, caller, input),
            StorageMethod::KvList => self.pending().list(storage, caller, input),
            StorageMethod::KvListKeys => self.pending().list_keys(storage, caller, input),
            StorageMethod::KvListPage => self.pending().list_page(storage, caller, input),
            StorageMethod::KvListSizes => self.pending().list_sizes(storage, caller, input),
            StorageMethod::KvListHashes => self.pending().list_hashes(storage, caller, input),
            StorageMethod::KvComparePut => self.stage_compare(storage, caller, input),
            StorageMethod::LogCompareAppend => {
                let req: LogCompareAppendReq = input.parse_json()?;
                check_stream(caller, &req.append.stream)?;
                self.pending()
                    .compare(storage, caller, req.checkpoint, Some(req.append))
            }
            StorageMethod::LogCompareAppendBatch => {
                let req: LogCompareAppendBatchReq = input.parse_json()?;
                for entry in &req.appends {
                    check_stream(caller, &entry.stream)?;
                }
                self.pending().compare_batch(storage, caller, req)
            }
            StorageMethod::LogAppend => {
                let req: LogAppendReq = input.parse_json()?;
                check_stream(caller, &req.stream)?;
                let seq = self.pending().append(storage, req)?;
                Payload::json(&LogAppendRes { seq })
            }
            StorageMethod::LogRead => self.pending().read(storage, caller, input),
            StorageMethod::LogTail => {
                let req: LogTailQuery = input.parse_json()?;
                check_stream(caller, &req.tail.stream)?;
                self.pending().tail(storage, req)
            }
            StorageMethod::LogComparePutBatch
            | StorageMethod::ScopeNamespace
            | StorageMethod::UnscopeNamespace => Err(KernelError::plugin(
                "staging",
                format!("cannot stage storage.{method}"),
            )),
        }
    }
}

impl Pending {
    fn visible<'a>(&'a self, key: &(String, String), cache: &'a MemoryCache) -> Option<&'a Value> {
        match self.overlay.get(key) {
            Some(Some(value)) => Some(value),
            _ => match self.writes.get(key) {
                Some(value) => value.as_ref(),
                None => cache.kv.get(&key.0)?.get(&key.1),
            },
        }
    }

    fn write(&mut self, key: (String, String), value: Option<Value>, ephemeral: bool) {
        if ephemeral {
            self.overlay.insert(key, value);
        } else {
            self.overlay.remove(&key);
            self.writes.insert(key, value);
        }
    }

    fn compare_memory(
        &mut self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        req: KvComparePutReq,
    ) -> Result<Payload, KernelError> {
        let key = (req.write.namespace, req.write.key);
        storage.authorize_namespace(caller, &key.0)?;
        let cache = storage.cache.read().unwrap_or_else(|e| e.into_inner());
        if self.overlay.contains_key(&key) || self.writes.contains_key(&key) {
            let visible = self.visible(&key, &cache);
            let cold = visible.is_none()
                && !self.writes.contains_key(&key)
                && cache.cold_key(&key.0, &key.1);
            if cold || visible != req.expected.as_ref() {
                return Payload::json(&false);
            }
        } else {
            if !cache.matches(&key, &req.expected) {
                return Payload::json(&false);
            }
            self.memory_expected.insert(key.clone(), req.expected);
        }
        self.write(key, Some(req.write.value), true);
        Payload::json(&true)
    }

    fn check_memory(&self, cache: &MemoryCache) -> Result<(), KernelError> {
        for key in self.overlay.keys() {
            cache.available(key)?;
        }
        if self
            .memory_expected
            .iter()
            .any(|(key, value)| cache.leases.contains_key(key) || !cache.matches(key, value))
        {
            return Err(KernelError::plugin(
                "staging",
                "checkpoint changed during staging",
            ));
        }
        Ok(())
    }

    fn publish(&self, cache: &mut MemoryCache) {
        cache.bump_generation();
        for (writes, ephemeral) in [(&self.writes, false), (&self.overlay, true)] {
            for ((ns, key), value) in writes {
                cache.write(ns, key, value.clone(), ephemeral);
            }
        }
        for (stream, entries) in &self.logs {
            if let Some(cached) = cache.logs.get_mut(stream) {
                cached.extend(entries.iter().map(|entry| RawLogEntry {
                    seq: entry.seq,
                    data: std::sync::Arc::from(entry.data.to_string()),
                }));
            }
            cache.log_full_bytes.remove(stream);
        }
    }

    fn persist(&self, tx: &rusqlite::Transaction<'_>) -> Result<(), KernelError> {
        for ((ns, key), expected) in &self.expected {
            if &stored_value(tx, ns, key)? != expected {
                return Err(KernelError::plugin(
                    "staging",
                    "checkpoint changed during staging",
                ));
            }
        }
        for ((ns, key), value) in &self.writes {
            if let Some(value) = value {
                tx.execute(
                    "INSERT OR REPLACE INTO kv(namespace,key,value) VALUES(?1,?2,?3)",
                    params![ns, key, value.to_string()],
                )
                .map_err(storage_err)?;
            } else {
                tx.execute(
                    "DELETE FROM kv WHERE namespace=?1 AND key=?2",
                    params![ns, key],
                )
                .map_err(storage_err)?;
            }
        }
        for (stream, entries) in &self.logs {
            for entry in entries {
                if insert_log(tx, stream, &entry.data.to_string())? != entry.seq {
                    return Err(KernelError::plugin("staging", "log changed during staging"));
                }
            }
        }
        Ok(())
    }

    fn compare(
        &mut self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        req: KvComparePutReq,
        append: Option<LogAppendReq>,
    ) -> Result<Payload, KernelError> {
        let key = (req.write.namespace, req.write.key);
        storage.authorize_namespace(caller, &key.0)?;
        let staged = self.writes.get(&key);
        let matches = match staged {
            Some(value) => value == &req.expected,
            None => stored_value(&*storage.connection()?, &key.0, &key.1)? == req.expected,
        };
        if !matches {
            return if append.is_some() {
                Payload::json(&0_u64)
            } else {
                Payload::json(&false)
            };
        }
        let check_at_commit = staged.is_none();
        let result = match append {
            Some(entry) => Payload::json(&self.append(storage, entry)?)?,
            None => Payload::json(&true)?,
        };
        if check_at_commit {
            self.expected.insert(key.clone(), req.expected);
        }
        self.write(key, Some(req.write.value), false);
        Ok(result)
    }

    fn compare_batch(
        &mut self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        req: LogCompareAppendBatchReq,
    ) -> Result<Payload, KernelError> {
        let key = (req.checkpoint.write.namespace, req.checkpoint.write.key);
        storage.authorize_namespace(caller, &key.0)?;
        if req.appends.is_empty() {
            return Payload::json(&Vec::<u64>::new());
        }
        let staged = self.writes.get(&key);
        let matches = match staged {
            Some(value) => value == &req.checkpoint.expected,
            None => {
                stored_value(&*storage.connection()?, &key.0, &key.1)? == req.checkpoint.expected
            }
        };
        if !matches {
            return Payload::json(&Vec::<u64>::new());
        }
        let check_at_commit = staged.is_none();
        let mut seqs = Vec::with_capacity(req.appends.len());
        for entry in req.appends {
            seqs.push(self.append(storage, entry)?);
        }
        if check_at_commit {
            self.expected.insert(key.clone(), req.checkpoint.expected);
        }
        self.write(key, Some(req.checkpoint.write.value), false);
        Payload::json(&seqs)
    }

    fn list(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: KvListReq = input.parse_json()?;
        let has_overlay = self
            .writes
            .keys()
            .chain(self.overlay.keys())
            .any(|(ns, key)| *ns == req.namespace && key.starts_with(&req.prefix));
        if !has_overlay {
            return storage.kv_list(caller, input);
        }
        let res: KvListRes = storage.kv_list(caller, input)?.parse_json()?;
        let mut map: BTreeMap<_, _> = res.entries.into_iter().map(|e| (e.key, e.value)).collect();
        let cache = storage.cache.read().unwrap_or_else(|e| e.into_inner());
        for pair @ (ns, key) in self.writes.keys().chain(self.overlay.keys()) {
            if *ns == req.namespace && key.starts_with(&req.prefix) {
                if let Some(v) = self.visible(pair, &cache) {
                    map.insert(key.clone(), v.clone());
                } else {
                    map.remove(key);
                }
            }
        }
        drop(cache);
        let entries = map
            .into_iter()
            .map(|(key, value)| KvEntry { key, value })
            .collect();
        Payload::json(&KvListRes { entries })
    }

    fn list_keys(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: nacho_contracts::storage::KvListKeysReq = input.parse_json()?;
        storage.authorize_namespace(caller, &req.namespace)?;
        let has_overlay = self
            .writes
            .keys()
            .chain(self.overlay.keys())
            .any(|(ns, key)| *ns == req.namespace && key.starts_with(&req.prefix));
        if !has_overlay {
            return storage.kv_list_keys(caller, input);
        }
        let list_req = KvListReq {
            namespace: req.namespace.clone(),
            prefix: req.prefix.clone(),
        };
        let res: KvListRes = self
            .list(storage, caller, Payload::json(&list_req)?)?
            .parse_json()?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(1024).clamp(1, 10_000);
        let mut keys = res
            .entries
            .into_iter()
            .map(|entry| entry.key)
            .filter(|key| after.is_none_or(|cursor| key.as_str() > cursor))
            .collect::<Vec<_>>();
        let next = (keys.len() > limit).then(|| keys[limit - 1].clone());
        keys.truncate(limit);
        Payload::json(&nacho_contracts::storage::KvListKeysRes { keys, next })
    }

    fn list_page(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: nacho_contracts::storage::KvListPageReq = input.parse_json()?;
        storage.authorize_namespace(caller, &req.namespace)?;
        let has_overlay = self
            .writes
            .keys()
            .chain(self.overlay.keys())
            .any(|(ns, key)| *ns == req.namespace && key.starts_with(&req.prefix));
        if !has_overlay {
            return storage.kv_list_page(caller, input);
        }
        let list_req = KvListReq {
            namespace: req.namespace.clone(),
            prefix: req.prefix.clone(),
        };
        let res: KvListRes = self
            .list(storage, caller, Payload::json(&list_req)?)?
            .parse_json()?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(32).clamp(1, 512);
        let mut entries = res
            .entries
            .into_iter()
            .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
            .collect::<Vec<_>>();
        let next = (entries.len() > limit).then(|| entries[limit - 1].key.clone());
        entries.truncate(limit);
        Payload::json(&nacho_contracts::storage::KvListPageRes { entries, next })
    }

    fn list_sizes(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: nacho_contracts::storage::KvListSizesReq = input.parse_json()?;
        storage.authorize_namespace(caller, &req.namespace)?;
        let has_overlay = self
            .writes
            .keys()
            .chain(self.overlay.keys())
            .any(|(ns, key)| *ns == req.namespace && key.starts_with(&req.prefix));
        if !has_overlay {
            return storage.kv_list_sizes(caller, input);
        }
        let list_req = KvListReq {
            namespace: req.namespace.clone(),
            prefix: req.prefix.clone(),
        };
        let res: KvListRes = self
            .list(storage, caller, Payload::json(&list_req)?)?
            .parse_json()?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(1024).clamp(1, 10_000);
        let mut rows = res
            .entries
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
        Payload::json(&nacho_contracts::storage::KvListSizesRes { entries, next })
    }

    fn list_hashes(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: nacho_contracts::storage::KvListHashesReq = input.parse_json()?;
        storage.authorize_namespace(caller, &req.namespace)?;
        let has_overlay = self
            .writes
            .keys()
            .chain(self.overlay.keys())
            .any(|(ns, key)| *ns == req.namespace && key.starts_with(&req.prefix));
        if !has_overlay {
            return storage.kv_list_hashes(caller, input);
        }
        let list_req = KvListReq {
            namespace: req.namespace.clone(),
            prefix: req.prefix.clone(),
        };
        let res: KvListRes = self
            .list(storage, caller, Payload::json(&list_req)?)?
            .parse_json()?;
        let after = req.after.as_deref();
        let limit = req.limit.unwrap_or(64).clamp(1, 512);
        let mut rows = res
            .entries
            .into_iter()
            .filter(|entry| after.is_none_or(|cursor| entry.key.as_str() > cursor))
            .collect::<Vec<_>>();
        let next = (rows.len() > limit).then(|| rows[limit - 1].key.clone());
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .map(|entry| {
                let (sha256, size_bytes) = super::value_fingerprint(&entry.value);
                KvEntryHash {
                    key: entry.key,
                    sha256,
                    size_bytes,
                }
            })
            .collect();
        Payload::json(&nacho_contracts::storage::KvListHashesRes { entries, next })
    }

    fn append(
        &mut self,
        storage: &SqliteStoragePlugin,
        req: LogAppendReq,
    ) -> Result<u64, KernelError> {
        let current = match self
            .logs
            .get(&req.stream)
            .and_then(|entries| entries.last())
        {
            Some(entry) => entry.seq,
            None => log_position(&*storage.connection()?, &req.stream)?,
        };
        let seq = next_log_seq(current)?;
        self.logs.entry(req.stream).or_default().push(LogEntry {
            seq,
            data: req.data,
        });
        Ok(seq)
    }

    fn read(
        &self,
        storage: &SqliteStoragePlugin,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let req: LogReadReq = input.parse_json()?;
        let result = storage.log_read(caller, input)?;
        let Some(pending) = self.logs.get(&req.stream) else {
            return Ok(result);
        };
        let mut page: LogReadRes = result.parse_json()?;
        page.entries.retain(|entry| entry.seq < pending[0].seq);
        let remaining = req
            .limit
            .unwrap_or(DEFAULT_LOG_LIMIT)
            .saturating_sub(page.entries.len());
        let start = pending.partition_point(|entry| entry.seq <= req.after_seq);
        page.entries
            .extend(pending[start..].iter().take(remaining).cloned());
        Payload::json(&page)
    }

    fn tail(
        &self,
        storage: &SqliteStoragePlugin,
        query: LogTailQuery,
    ) -> Result<Payload, KernelError> {
        let req = query.tail;
        let upper = query
            .before_seq
            .map_or(i64::MAX as u64, |seq| seq.saturating_sub(1));
        if upper == 0 || req.limit == 0 {
            return Payload::json(&LogReadRes {
                entries: Vec::new(),
            });
        }
        let pending = self.logs.get(&req.stream).map_or(&[][..], Vec::as_slice);
        let pending_end = pending.partition_point(|entry| entry.seq <= upper);
        let pending = &pending[..pending_end];
        let mut entries = if req.limit > pending.len() {
            let through = pending
                .first()
                .map_or(upper, |entry| entry.seq.saturating_sub(1).min(upper));
            if through == 0 {
                Vec::new()
            } else {
                storage.tail_entries(
                    &req.stream,
                    through,
                    req.limit - pending.len(),
                    query.sequence_only,
                )?
            }
        } else {
            Vec::new()
        };
        let slice = &pending[pending.len().saturating_sub(req.limit)..];
        entries.extend(super::copy_entries(slice, query.sequence_only));
        Payload::json(&LogReadRes { entries })
    }
}
