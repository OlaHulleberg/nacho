use super::*;
use nacho_kernel::dispatch::staging_context;

#[derive(serde::Deserialize)]
struct Namespace {
    namespace: String,
}

#[derive(serde::Deserialize)]
struct WriteOptions {
    namespace: String,
    #[serde(default)]
    ephemeral: bool,
}

impl SqliteStoragePlugin {
    pub(super) fn try_execute_sync(
        &self,
        caller: &Caller,
        method: &str,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        if staging_context::<super::super::kernel_control::PluginStage>().is_some() {
            return Err(input);
        }
        match method {
            "meta" => Ok(Payload::json(&nacho_contracts::storage::StorageMeta {
                fresh_install: self.fresh_install,
            })),
            "kv_get" => self.try_sync_kv_get(caller, input),
            "kv_put" => self.try_sync_kv_put_noop(caller, input),
            "kv_list" => self.try_sync_kv_list(caller, input),
            "kv_list_keys" | "kv_list_page" | "kv_list_sizes" | "kv_list_hashes" => {
                self.try_sync_kv_paginated(caller, method, input)
            }
            "log_read" => self.try_sync_log_read(caller, input),
            "log_tail" => self.try_sync_log_tail(caller, input),
            _ => Err(input),
        }
    }

    fn try_sync_kv_get(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        let req: KvGetReq = match input.parse_json() {
            Ok(req) => req,
            Err(err) => return Ok(Err(err)),
        };
        if !self.is_indexed(&req.namespace) {
            return Err(input);
        }
        if let Err(err) = self.authorize_namespace_policy(caller, &req.namespace) {
            return Ok(Err(err));
        }
        match self.cached_get(&req) {
            Ok(Some(hit)) => Ok(Ok(hit)),
            Ok(None) => Err(input),
            Err(err) => Ok(Err(err)),
        }
    }

    fn try_sync_kv_put_noop(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        let mutation: KvMutation<KvPutReq> = match input.parse_json() {
            Ok(m) => m,
            Err(err) => return Ok(Err(err)),
        };
        if mutation.ephemeral || mutation.lease.is_some() {
            return Err(input);
        }
        let req = &mutation.request;
        if let Err(err) = self.authorize_namespace_policy(caller, &req.namespace) {
            return Ok(Err(err));
        }
        let is_noop = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            guard.indexed.contains(&req.namespace)
                && guard.kv.get(&req.namespace).and_then(|ns| ns.get(&req.key)) == Some(&req.value)
                && !guard
                    .overlay
                    .get(&req.namespace)
                    .is_some_and(|ns| ns.contains_key(&req.key))
        };
        if is_noop {
            Ok(ok_payload())
        } else {
            Err(input)
        }
    }

    fn try_sync_kv_list(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        let req: KvListReq = match input.parse_json() {
            Ok(req) => req,
            Err(err) => return Ok(Err(err)),
        };
        if !self.is_warm_namespace(&req.namespace) {
            return Err(input);
        }
        if let Err(err) = self.authorize_namespace_policy(caller, &req.namespace) {
            return Ok(Err(err));
        }
        Ok(self.kv_list_req(req))
    }

    fn try_sync_kv_paginated(
        &self,
        caller: &Caller,
        method: &str,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        match method {
            "kv_list_keys" => {
                let req: KvListKeysReq = match input.parse_json() {
                    Ok(r) => r,
                    Err(err) => return Ok(Err(err)),
                };
                if !self.is_indexed(&req.namespace) {
                    return Err(input);
                }
                if let Err(err) = self.authorize_namespace_policy(caller, &req.namespace) {
                    return Ok(Err(err));
                }
                Ok(self.kv_list_keys_req(&req))
            }
            "kv_list_page" => {
                let req: KvListPageReq = match input.parse_json() {
                    Ok(r) => r,
                    Err(err) => return Ok(Err(err)),
                };
                if !self.is_warm_namespace(&req.namespace) {
                    return Err(input);
                }
                if let Err(err) = self.authorize_namespace_policy(caller, &req.namespace) {
                    return Ok(Err(err));
                }
                Ok(self.kv_list_page_warm(&req))
            }
            "kv_list_sizes" => {
                let req: KvListSizesReq = match input.parse_json() {
                    Ok(r) => r,
                    Err(err) => return Ok(Err(err)),
                };
                if !self.is_warm_namespace(&req.namespace) {
                    return Err(input);
                }
                if let Err(err) = self.authorize_namespace_policy(caller, &req.namespace) {
                    return Ok(Err(err));
                }
                Ok(self.kv_list_sizes_warm(&req))
            }
            "kv_list_hashes" => {
                let req: KvListHashesReq = match input.parse_json() {
                    Ok(r) => r,
                    Err(err) => return Ok(Err(err)),
                };
                if !self.is_warm_namespace(&req.namespace) {
                    return Err(input);
                }
                if let Err(err) = self.authorize_namespace_policy(caller, &req.namespace) {
                    return Ok(Err(err));
                }
                Ok(self.kv_list_hashes_warm(&req))
            }
            _ => Err(input),
        }
    }

    fn try_sync_log_read(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        let req: LogReadReq = match input.parse_json() {
            Ok(req) => req,
            Err(err) => return Ok(Err(err)),
        };
        if let Err(err) = check_stream(caller, &req.stream) {
            return Ok(Err(err));
        }
        let cacheable = req.after_seq == 0 && req.limit.is_none();
        let (payload, observed_gen) = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if cacheable
                && let Some(bytes) = guard.log_full_bytes.get(&req.stream)
            {
                return Ok(Ok(json_payload(bytes)));
            }
            let Some(all) = guard.logs.get(&req.stream) else {
                return Err(input);
            };
            let limit = req.limit.unwrap_or(DEFAULT_LOG_LIMIT);
            let start = all.partition_point(|entry| entry.seq <= req.after_seq);
            let end = all.len().min(start.saturating_add(limit));
            (
                raw_log_entries_payload(&all[start..end], false),
                guard.generation,
            )
        };
        if cacheable {
            let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
            guard.cache_log_full_bytes(req.stream, observed_gen, payload.body.as_slice());
        }
        Ok(Ok(payload))
    }

    fn try_sync_log_tail(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        let req: nacho_contracts::storage::LogTailQuery = match input.parse_json() {
            Ok(req) => req,
            Err(err) => return Ok(Err(err)),
        };
        if let Err(err) = check_stream(caller, &req.tail.stream) {
            return Ok(Err(err));
        }
        let Some(through) = req
            .before_seq
            .map_or(Some(i64::MAX as u64), |seq| seq.checked_sub(1))
        else {
            return Ok(Ok(json_payload(br#"{"entries":[]}"#)));
        };
        if through == 0 || req.tail.limit == 0 {
            return Ok(Ok(json_payload(br#"{"entries":[]}"#)));
        }
        let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
        let Some(all) = guard.logs.get(&req.tail.stream) else {
            return Err(input);
        };
        let end = all.partition_point(|entry| entry.seq <= through);
        let start = end.saturating_sub(req.tail.limit);
        Ok(Ok(raw_log_entries_payload(
            &all[start..end],
            req.sequence_only,
        )))
    }

    pub(super) async fn execute(
        &self,
        caller: &Caller,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let stage = staging_context::<super::super::kernel_control::PluginStage>();
        if let Some(stage) = &stage {
            stage.kv.bind(self);
        }
        if stage.is_none() && method == "kv_get" {
            let req: KvGetReq = input.parse_json()?;
            if self.is_indexed(&req.namespace) {
                self.authorize_namespace_policy(caller, &req.namespace)?;
                if let Some(hit) = self.cached_get(&req)? {
                    return Ok(hit);
                }
            }
        }
        if stage.is_none() && method == "kv_delete" {
            let mutation: KvMutation<KvDeleteReq> = input.parse_json()?;
            if self.is_indexed(&mutation.request.namespace) {
                self.authorize_namespace_policy(caller, &mutation.request.namespace)?;
                if self.memory_delete(&mutation.request, mutation.ephemeral)? {
                    return ok_payload();
                }
            }
        }
        if stage.is_none() && matches!(method, "kv_put" | "kv_compare_put") {
            let req = input.parse_json::<WriteOptions>()?;
            if req.ephemeral {
                self.prepare_ephemeral(caller, req.namespace).await?;
                return self.dispatch(caller, method, input);
            }
        }
        let io = self.needs_io(method, &input, stage.is_some())?;
        if !io || tokio::runtime::Handle::try_current().is_err() {
            return match stage {
                Some(stage) => stage.kv.dispatch(self, caller, method, input),
                None => self.dispatch(caller, method, input),
            };
        }
        let storage = self.clone();
        let caller = caller.clone();
        let method = method.to_owned();
        tokio::task::spawn_blocking(move || match stage {
            Some(stage) => stage.kv.dispatch(&storage, &caller, &method, input),
            None => storage.dispatch(&caller, &method, input),
        })
        .await
        .map_err(|err| KernelError::plugin("storage", err.to_string()))?
    }

    async fn prepare_ephemeral(
        &self,
        caller: &Caller,
        namespace: String,
    ) -> Result<(), KernelError> {
        if self.is_indexed(&namespace) || tokio::runtime::Handle::try_current().is_err() {
            return Ok(());
        }
        let storage = self.clone();
        let caller = caller.clone();
        tokio::task::spawn_blocking(move || storage.authorize_namespace(&caller, &namespace))
            .await
            .map_err(|err| KernelError::plugin("storage", err.to_string()))?
    }

    fn is_indexed(&self, ns: &str) -> bool {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .indexed
            .contains(ns)
    }

    fn is_warm_namespace(&self, ns: &str) -> bool {
        let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
        guard.indexed.contains(ns) && !guard.cold.contains_key(ns)
    }

    pub(super) fn needs_io(
        &self,
        method: &str,
        input: &Payload,
        staged: bool,
    ) -> Result<bool, KernelError> {
        use StorageMethod::*;
        let read = || self.cache.read().unwrap_or_else(|e| e.into_inner());
        Ok(match StorageMethod::parse(method)? {
            KvGet if !staged => true,
            KvGet => {
                let req: KvGetReq = input.parse_json()?;
                let cache = read();
                !cache.indexed.contains(&req.namespace) || cache.cold_key(&req.namespace, &req.key)
            }
            KvList | KvListPage | KvListSizes | KvListHashes | KvListKeys => {
                let ns = input.parse_json::<Namespace>()?.namespace;
                let cache = read();
                !cache.indexed.contains(&ns)
                    || (method != "kv_list_keys" && cache.cold.contains_key(&ns))
            }
            KvPut | KvComparePut if !staged => true,
            KvPut | KvComparePut => {
                let req = input.parse_json::<WriteOptions>()?;
                !self.is_indexed(&req.namespace) || (!req.ephemeral && method == "kv_compare_put")
            }
            KvDelete => !staged || !self.is_indexed(&input.parse_json::<Namespace>()?.namespace),
            LogRead => !read()
                .logs
                .contains_key(&input.parse_json::<LogReadReq>()?.stream),
            LogTail => !read().logs.contains_key(
                &input
                    .parse_json::<nacho_contracts::storage::LogTailReq>()?
                    .stream,
            ),
            LogAppend | LogCompareAppend | LogCompareAppendBatch | LogComparePutBatch => true,
            Meta | ScopeNamespace | UnscopeNamespace => false,
        })
    }
}
