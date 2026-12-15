use super::*;
use nacho_contracts::storage::{
    KvComparePutReq, LogCompareAppendBatchReq, LogCompareAppendReq, LogTailReq,
};
use serde_json::Value;

type Writes = BTreeMap<(String, String), Option<Value>>;

#[derive(Default)]
struct Pending {
    writes: Writes,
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
            .writes
            .insert((req.namespace, req.key), Some(req.value));
    }

    pub(crate) fn delete(&self, namespace: &str, key: &str) {
        self.pending()
            .writes
            .insert((namespace.to_owned(), key.to_owned()), None);
    }

    pub(crate) fn commit(&self, storage: &SqliteStoragePlugin) -> Result<(), KernelError> {
        let pending = self.pending();
        let mut connection = storage.connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_err)?;
        pending.persist(&tx)?;
        let mut cache = storage.cache.write().unwrap_or_else(|e| e.into_inner());
        tx.commit().map_err(storage_err)?;
        cache.bump_generation();
        for (ns, key) in pending.writes.keys() {
            cache.kv.remove(ns);
            cache.kv_get_bytes.remove(&(ns.clone(), key.clone()));
            cache.invalidate_namespace_lists(ns);
        }
        for (stream, entries) in &pending.logs {
            if let Some(cached) = cache.logs.get_mut(stream) {
                cached.extend_from_slice(entries);
            }
            cache.log_full_bytes.remove(stream);
        }
        Ok(())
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
                let req: KvPutReq = input.parse_json()?;
                storage.authorize_namespace(caller, &req.namespace)?;
                self.put(req);
                ok_payload()
            }
            StorageMethod::KvDelete => {
                let req: KvDeleteReq = input.parse_json()?;
                storage.authorize_namespace(caller, &req.namespace)?;
                self.delete(&req.namespace, &req.key);
                ok_payload()
            }
            StorageMethod::KvGet => {
                let req: KvGetReq = input.parse_json()?;
                storage.authorize_namespace(caller, &req.namespace)?;
                if let Some(value) = self
                    .pending()
                    .writes
                    .get(&(req.namespace, req.key))
                    .cloned()
                {
                    return Payload::json(&KvGetRes { value });
                }
                storage.kv_get(caller, input)
            }
            StorageMethod::KvList => self.pending().list(storage, caller, input),
            StorageMethod::KvComparePut => {
                self.pending()
                    .compare(storage, caller, input.parse_json()?, None)
            }
            StorageMethod::LogCompareAppend => {
                let req: LogCompareAppendReq = input.parse_json()?;
                self.pending()
                    .compare(storage, caller, req.checkpoint, Some(req.append))
            }
            StorageMethod::LogCompareAppendBatch => {
                let req: LogCompareAppendBatchReq = input.parse_json()?;
                self.pending().compare_batch(storage, caller, req)
            }
            StorageMethod::LogAppend => {
                let seq = self.pending().append(storage, input.parse_json()?)?;
                Payload::json(&LogAppendRes { seq })
            }
            StorageMethod::LogRead => self.pending().read(storage, input),
            StorageMethod::LogTail => self.pending().tail(storage, input.parse_json()?),
            StorageMethod::ScopeNamespace | StorageMethod::UnscopeNamespace => Err(
                KernelError::plugin("staging", format!("cannot stage storage.{method}")),
            ),
        }
    }
}

impl Pending {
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
        self.writes.insert(key, Some(req.write.value));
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
            None => stored_value(&*storage.connection()?, &key.0, &key.1)? == req.checkpoint.expected,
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
        self.writes.insert(key, Some(req.checkpoint.write.value));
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
            .any(|(ns, key)| *ns == req.namespace && key.starts_with(&req.prefix));
        if !has_overlay {
            return storage.kv_list(caller, input);
        }
        let res: KvListRes = storage.kv_list(caller, input)?.parse_json()?;
        let mut map: BTreeMap<_, _> = res.entries.into_iter().map(|e| (e.key, e.value)).collect();
        for ((ns, key), value) in &self.writes {
            if *ns == req.namespace && key.starts_with(&req.prefix) {
                if let Some(v) = value {
                    map.insert(key.clone(), v.clone());
                } else {
                    map.remove(key);
                }
            }
        }
        let entries = map
            .into_iter()
            .map(|(key, value)| KvEntry { key, value })
            .collect();
        Payload::json(&KvListRes { entries })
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

    fn read(&self, storage: &SqliteStoragePlugin, input: Payload) -> Result<Payload, KernelError> {
        let req: LogReadReq = input.parse_json()?;
        let result = storage.log_read(input)?;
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

    fn tail(&self, storage: &SqliteStoragePlugin, req: LogTailReq) -> Result<Payload, KernelError> {
        let pending = self.logs.get(&req.stream).map_or(&[][..], Vec::as_slice);
        let mut entries = if req.limit > pending.len() {
            let through = pending
                .first()
                .map_or(i64::MAX as u64, |entry| entry.seq - 1);
            storage.tail_entries(&req.stream, through, req.limit - pending.len())?
        } else {
            Vec::new()
        };
        entries.extend_from_slice(&pending[pending.len().saturating_sub(req.limit)..]);
        Payload::json(&LogReadRes { entries })
    }
}
