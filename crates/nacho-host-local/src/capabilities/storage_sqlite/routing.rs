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
                self.authorize_namespace(caller, &req.namespace)?;
                if let Some(hit) = self.cached_get(&req)? {
                    return Ok(hit);
                }
            }
        }
        if stage.is_none() && method == "kv_delete" {
            let mutation: KvMutation<KvDeleteReq> = input.parse_json()?;
            if self.is_indexed(&mutation.request.namespace) {
                self.authorize_namespace(caller, &mutation.request.namespace)?;
                if self.memory_delete(&mutation.request, mutation.ephemeral)? {
                    return ok_payload();
                }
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

    fn is_indexed(&self, ns: &str) -> bool {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .indexed
            .contains(ns)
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
            KvPut | KvComparePut => {
                let req = input.parse_json::<WriteOptions>()?;
                !self.is_indexed(&req.namespace) || !(req.ephemeral || staged && method == "kv_put")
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
