use std::collections::BTreeMap;

use nacho_contracts::storage::KvEntry;
use serde_json::Value;

pub(crate) const AGENTS_MD_PATH: &str = "/internal/agents-md";

pub(crate) fn account_path(namespace: &str, key: &str) -> Option<&'static str> {
    match (namespace, key) {
        ("agents_md", "document") => Some(AGENTS_MD_PATH),
        _ => None,
    }
}

pub(crate) const PROVIDERS_NAMESPACE: &str = "providers";
pub(crate) const OVERLAY_TTL_MS: u64 = 30_000;
pub(crate) const FAILURE_RETRY_MS: u64 = 1_000;

pub(crate) fn is_provider_key(key: &str) -> bool {
    key == "active" || key.starts_with("cfg:") || key.starts_with("acct:")
}

pub(crate) fn is_overlay_namespace(namespace: &str) -> bool {
    namespace == PROVIDERS_NAMESPACE
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ProviderOverlay {
    rev: u64,
    fetched_ms: u64,
    failed_ms: u64,
    entries: BTreeMap<String, Value>,
}

impl ProviderOverlay {
    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }

    pub(crate) fn needs_refresh(&self, now_ms: u64, force: bool) -> bool {
        if force || self.fetched_ms == 0 {
            return true;
        }
        if self.failed_ms > 0 {
            return now_ms.saturating_sub(self.failed_ms) >= FAILURE_RETRY_MS;
        }
        now_ms.saturating_sub(self.fetched_ms) >= OVERLAY_TTL_MS
    }

    pub(crate) fn record_failure(&mut self, now_ms: u64) {
        self.failed_ms = now_ms.max(1);
    }

    pub(crate) fn apply_response(&mut self, response: &Value, now_ms: u64) -> bool {
        let Some(rev) = response.get("rev").and_then(Value::as_u64) else {
            self.record_failure(now_ms);
            return false;
        };
        let Some(entries) = response.get("entries").and_then(Value::as_object) else {
            self.record_failure(now_ms);
            return false;
        };
        let normalized = entries
            .iter()
            .filter(|(key, value)| is_provider_key(key) && !value.is_null())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        self.apply_snapshot(rev, normalized, now_ms)
    }

    pub(crate) fn apply_snapshot(
        &mut self,
        rev: u64,
        entries: BTreeMap<String, Value>,
        now_ms: u64,
    ) -> bool {
        if self.fetched_ms != 0 && rev < self.rev {
            self.failed_ms = 0;
            return false;
        }
        let entries: BTreeMap<String, Value> = entries
            .into_iter()
            .filter(|(key, value)| is_provider_key(key) && !value.is_null())
            .collect();
        let changed = self.rev != rev || self.entries != entries;
        self.rev = rev;
        self.entries = entries;
        self.fetched_ms = now_ms.max(1);
        self.failed_ms = 0;
        changed
    }

    pub(crate) fn get(&self, key: &str) -> Option<Value> {
        if !is_provider_key(key) {
            return None;
        }
        self.entries.get(key).cloned()
    }

    pub(crate) fn iter_range<'a>(
        &'a self,
        prefix: &'a str,
        after: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, &'a Value)> + 'a {
        use std::ops::Bound;
        let start = match after {
            Some(cursor) if cursor >= prefix => Bound::Excluded(cursor),
            _ if !prefix.is_empty() => Bound::Included(prefix),
            _ => Bound::Unbounded,
        };
        self.entries
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(move |(key, _)| key.starts_with(prefix))
            .map(|(key, value)| (key.as_str(), value))
    }

    pub(crate) fn list(&self, prefix: &str) -> Vec<KvEntry> {
        self.iter_range(prefix, None)
            .map(|(key, value)| KvEntry {
                key: key.to_owned(),
                value: value.clone(),
            })
            .collect()
    }

    pub(crate) fn put(&mut self, key: &str, value: Value) -> bool {
        if !is_provider_key(key) {
            return false;
        }
        if value.is_null() {
            self.entries.remove(key);
        } else {
            self.entries.insert(key.to_owned(), value);
        }
        true
    }

    pub(crate) fn remove(&mut self, key: &str) -> bool {
        if !is_provider_key(key) {
            return false;
        }
        self.entries.remove(key).is_some()
    }
}
