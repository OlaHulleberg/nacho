use super::*;
use nacho_kernel::dispatch::on_caller_drop;
use serde_json::Value;

impl SqliteStoragePlugin {
    pub(super) fn memory_delete(
        &self,
        req: &KvDeleteReq,
        ephemeral: bool,
    ) -> Result<bool, KernelError> {
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if !ephemeral && cache.might_persist(&req.namespace, &req.key) {
            return Ok(false);
        }
        cache.available(&(req.namespace.clone(), req.key.clone()))?;
        cache.write(&req.namespace, &req.key, None, true);
        Ok(true)
    }

    pub(super) fn memory_write(
        &self,
        req: KvPutReq,
        expected: Option<Option<Value>>,
        lease: Option<KvCallLease>,
    ) -> Result<bool, KernelError> {
        let key = (req.namespace, req.key);
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        cache.available(&key)?;
        if let Some(expected) = expected
            && !cache.matches(&key, &expected)
        {
            return Ok(false);
        }
        cache.write(&key.0, &key.1, Some(req.value), true);
        if let Some(lease) = lease {
            let generation = cache.generation;
            cache.leases.insert(key.clone(), generation);
            drop(cache);
            let storage = self.clone();
            let leased = key.clone();
            let cleanup = Box::new(move || {
                if storage.expire(&leased, generation) {
                    storage.notify(lease);
                }
            });
            if let Err(error) = on_caller_drop(cleanup) {
                self.expire(&key, generation);
                return Err(error);
            }
        }
        Ok(true)
    }

    fn expire(&self, key: &(String, String), generation: u64) -> bool {
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if cache.leases.get(key) != Some(&generation) {
            return false;
        }
        cache.write(&key.0, &key.1, None, true);
        true
    }

    fn notify(&self, lease: KvCallLease) {
        if let Some(topic) = lease.on_drop
            && let Ok(data) = Payload::json(&lease.event)
            && let Some(ctx) = self
                .context
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = ctx.emit(&topic, data).await;
            });
        }
    }
}
