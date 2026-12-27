use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use nacho_contracts::storage::LogEntry;
use serde_json::Value;

const MAX_CACHED_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct MemoryCache {
    pub(super) indexed: HashSet<String>,
    pub(super) generation: u64,
    pub(super) kv: HashMap<String, BTreeMap<String, Value>>,
    pub(super) cold: HashMap<String, HashSet<String>>,
    pub(super) reserved: HashSet<(String, String)>,
    pub(super) overlay: HashMap<String, BTreeMap<String, Value>>,
    pub(super) leases: HashMap<(String, String), u64>,
    pub(super) kv_get_bytes: HashMap<(String, String), Arc<[u8]>>,
    pub(super) kv_list_bytes: HashMap<(String, String), Arc<[u8]>>,
    pub(super) logs: HashMap<String, Vec<LogEntry>>,
    pub(super) log_full_bytes: HashMap<String, Arc<[u8]>>,
}

impl MemoryCache {
    pub(super) fn cold_key(&self, ns: &str, key: &str) -> bool {
        self.cold.get(ns).is_some_and(|keys| keys.contains(key))
    }

    pub(super) fn value(&self, ns: &str, key: &str) -> Option<&Value> {
        self.overlay
            .get(ns)
            .and_then(|map| map.get(key))
            .or_else(|| self.kv.get(ns)?.get(key))
    }

    pub(super) fn might_persist(&self, ns: &str, key: &str) -> bool {
        self.cold_key(ns, key) || self.kv.get(ns).is_some_and(|map| map.contains_key(key))
    }

    pub(super) fn write(&mut self, ns: &str, key: &str, value: Option<Value>, ephemeral: bool) {
        self.bump_generation();
        let pair = (ns.to_owned(), key.to_owned());
        self.leases.remove(&pair);
        self.kv_get_bytes.remove(&pair);
        self.invalidate_namespace_lists(ns);
        if let Some(map) = self.overlay.get_mut(ns) {
            map.remove(key);
            if map.is_empty() {
                self.overlay.remove(ns);
            }
        }
        if ephemeral {
            if let Some(value) = value {
                self.overlay
                    .entry(pair.0)
                    .or_default()
                    .insert(pair.1, value);
            }
        } else {
            if let Some(keys) = self.cold.get_mut(ns) {
                keys.remove(key);
                if keys.is_empty() {
                    self.cold.remove(ns);
                }
            }
            let map = self.kv.entry(pair.0).or_default();
            if let Some(value) = value {
                map.insert(pair.1, value);
            } else {
                map.remove(key);
            }
        }
    }

    pub(super) fn available(&self, key: &(String, String)) -> Result<(), super::KernelError> {
        if self.reserved.contains(key) {
            return Err(super::KernelError::plugin(
                "busy",
                "Checkpoint commit in progress",
            ));
        }
        Ok(())
    }

    pub(super) fn keys(&self, ns: &str, prefix: &str) -> Vec<String> {
        let mut keys = BTreeSet::new();
        if let Some(cold) = self.cold.get(ns) {
            keys.extend(cold.iter().filter(|key| key.starts_with(prefix)).cloned());
        }
        for map in [self.kv.get(ns), self.overlay.get(ns)].into_iter().flatten() {
            keys.extend(
                map.keys()
                    .filter(|key| key.starts_with(prefix))
                    .cloned(),
            );
        }
        keys.into_iter().collect()
    }

    pub(super) fn entries(&self, ns: &str, prefix: &str) -> Vec<super::KvEntry> {
        let merged: BTreeMap<_, _> = [self.kv.get(ns), self.overlay.get(ns)]
            .into_iter()
            .flatten()
            .flatten()
            .filter(|(key, _)| key.starts_with(prefix))
            .collect();
        merged
            .into_iter()
            .map(|(key, value)| super::KvEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect()
    }

    pub(super) fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn invalidate_namespace_lists(&mut self, namespace: &str) {
        self.kv_list_bytes.retain(|(ns, _), _| ns != namespace);
    }

    pub(super) fn cache_kv_get_bytes(
        &mut self,
        key: (String, String),
        observed_gen: u64,
        bytes: &[u8],
    ) {
        if self.generation == observed_gen && bytes.len() <= MAX_CACHED_BYTES {
            self.kv_get_bytes.insert(key, Arc::from(bytes));
        }
    }

    pub(super) fn cache_kv_list_bytes(
        &mut self,
        key: (String, String),
        observed_gen: u64,
        bytes: &[u8],
    ) {
        if self.generation == observed_gen && bytes.len() <= MAX_CACHED_BYTES {
            self.kv_list_bytes.insert(key, Arc::from(bytes));
        }
    }

    pub(super) fn cache_log_full_bytes(&mut self, stream: String, observed_gen: u64, bytes: &[u8]) {
        if self.generation == observed_gen {
            self.log_full_bytes.insert(stream, Arc::from(bytes));
        }
    }

    pub(super) fn matches(&self, key: &(String, String), expected: &Option<Value>) -> bool {
        let value = self.value(&key.0, &key.1);
        (value.is_some() || !self.cold_key(&key.0, &key.1)) && value == expected.as_ref()
    }
}

#[test]
fn opening_does_not_index_unrelated_namespaces() -> Result<(), Box<dyn std::error::Error>> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE kv(namespace TEXT,key TEXT,value TEXT,PRIMARY KEY(namespace,key)); INSERT INTO kv VALUES('a','present','true'),('b','other','false');")?;
    let storage = super::SqliteStoragePlugin::from_connection(db, false)?;
    let read = || storage.cache.read().unwrap_or_else(|e| e.into_inner());
    assert!(read().cold.is_empty());
    storage.authorize_namespace(&nacho_kernel::Caller::Host, "a")?;
    assert!(read().cold_key("a", "present"));
    assert!(!read().cold_key("a", "missing"));
    assert!(!read().indexed.contains("b"));
    Ok(())
}
