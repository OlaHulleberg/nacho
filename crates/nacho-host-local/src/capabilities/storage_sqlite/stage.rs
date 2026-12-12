use super::*;

type Writes = BTreeMap<(String, String), Option<serde_json::Value>>;

#[derive(Default)]
pub(crate) struct KvStage {
    writes: Mutex<Writes>,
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

    fn writes(&self) -> MutexGuard<'_, Writes> {
        self.writes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn put(&self, req: KvPutReq) {
        self.writes()
            .insert((req.namespace, req.key), Some(req.value));
    }

    pub(crate) fn delete(&self, namespace: &str, key: &str) {
        self.writes()
            .insert((namespace.to_owned(), key.to_owned()), None);
    }

    pub(crate) fn commit(&self, storage: &SqliteStoragePlugin) -> Result<(), KernelError> {
        let writes = self.writes();
        let mut connection = storage.connection()?;
        let tx = connection.transaction().map_err(storage_err)?;
        for ((ns, key), value) in writes.iter() {
            if let Some(value) = value {
                let text = serde_json::to_string(value).map_err(json_err)?;
                tx.execute(
                    "INSERT OR REPLACE INTO kv(namespace,key,value) VALUES(?1,?2,?3)",
                    params![ns, key, text],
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
        let mut cache = storage.cache.write().unwrap_or_else(|e| e.into_inner());
        tx.commit().map_err(storage_err)?;
        cache.bump_generation();
        for (ns, key) in writes.keys() {
            cache.kv.remove(ns);
            cache.kv_get_bytes.remove(&(ns.clone(), key.clone()));
            cache.invalidate_namespace_lists(ns);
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
        match method {
            "kv_put" => {
                let req: KvPutReq = input.parse_json()?;
                storage.authorize_namespace(caller, &req.namespace)?;
                self.put(req);
                ok_payload()
            }
            "kv_delete" => {
                let req: KvDeleteReq = input.parse_json()?;
                storage.authorize_namespace(caller, &req.namespace)?;
                self.delete(&req.namespace, &req.key);
                ok_payload()
            }
            "kv_get" => {
                let req: KvGetReq = input.parse_json()?;
                storage.authorize_namespace(caller, &req.namespace)?;
                if let Some(value) = self.writes().get(&(req.namespace, req.key)).cloned() {
                    return Payload::json(&KvGetRes { value });
                }
                storage.kv_get(caller, input)
            }
            "kv_list" => {
                let req: KvListReq = input.parse_json()?;
                let res: KvListRes = storage.kv_list(caller, input)?.parse_json()?;
                let mut map: BTreeMap<_, _> =
                    res.entries.into_iter().map(|e| (e.key, e.value)).collect();
                for ((ns, key), value) in self.writes().iter() {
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
            "log_read" => storage.log_read(input),
            _ => Err(KernelError::plugin(
                "staging",
                format!("cannot stage storage.{method}"),
            )),
        }
    }
}
