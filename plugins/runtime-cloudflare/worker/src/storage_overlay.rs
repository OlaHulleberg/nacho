use std::collections::BTreeMap;

use nacho_contracts::storage::KvEntry;
use serde_json::Value;

pub(crate) const PROVIDERS_NAMESPACE: &str = "providers";
#[cfg(test)]
pub(crate) const PROVIDERS_REG_NAMESPACE: &str = "providers_reg";
pub(crate) const OVERLAY_TTL_MS: u64 = 5_000;
pub(crate) const FAILURE_RETRY_MS: u64 = 1_000;

pub(crate) fn is_provider_key(key: &str) -> bool {
    key == "active" || key.starts_with("cfg:") || key.starts_with("acct:")
}

pub(crate) fn is_overlay_namespace(namespace: &str) -> bool {
    namespace == PROVIDERS_NAMESPACE
}

#[cfg(test)]
pub(crate) fn is_local_namespace(namespace: &str) -> bool {
    namespace == PROVIDERS_REG_NAMESPACE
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

    pub(crate) fn list(&self, prefix: &str) -> Vec<KvEntry> {
        self.entries
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, value)| KvEntry {
                key: key.clone(),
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

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &BTreeMap<String, Value> {
        &self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn first_snapshot() -> Value {
        json!({
            "rev": 4,
            "entries": {
                "active": {"provider_id": "openai", "model": "gpt-4.1"},
                "cfg:openai": {"api_key": "sk-live", "connected": true},
                "acct:openai:work": {"api_key": "sk-work", "connected": true},
                "cfg:missing": null,
                "unknown": {"api_key": "ignored"}
            }
        })
    }

    fn second_snapshot() -> Value {
        json!({
            "rev": 5,
            "entries": {
                "active": {"provider_id": "openai", "model": "gpt-4.1"},
                "acct:openai:work": {"api_key": "sk-work", "connected": true}
            }
        })
    }

    #[test]
    fn overlay_merges_only_provider_keys_and_replaces_removed_credentials() {
        let mut overlay = ProviderOverlay::default();
        assert!(overlay.needs_refresh(10, false));
        assert!(overlay.apply_response(&first_snapshot(), 100));
        assert_eq!(overlay.rev(), 4);
        assert_eq!(overlay.get("active").unwrap()["provider_id"], "openai");
        assert_eq!(overlay.get("cfg:openai").unwrap()["api_key"], "sk-live");
        assert_eq!(overlay.get("cfg:missing"), None);
        assert_eq!(overlay.get("unknown"), None);
        let accounts = overlay.list("acct:");
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].key, "acct:openai:work");

        assert!(overlay.apply_response(&second_snapshot(), 200));
        assert_eq!(overlay.get("cfg:openai"), None);
        assert!(!overlay.entries().contains_key("cfg:openai"));
        assert_eq!(overlay.rev(), 5);
    }

    #[test]
    fn overlay_rejects_stale_revisions_and_invalid_payloads() {
        let mut overlay = ProviderOverlay::default();
        assert!(overlay.apply_response(&second_snapshot(), 200));
        let stale = json!({"rev": 3, "entries": {"cfg:openai": {"api_key": "old"}}});
        assert!(!overlay.apply_response(&stale, 300));
        assert_eq!(overlay.rev(), 5);
        assert_eq!(overlay.get("cfg:openai"), None);
        assert!(!overlay.apply_response(&json!({"entries": {}}), 300));
        assert_eq!(overlay.rev(), 5);
    }

    #[test]
    fn overlay_refreshes_on_ttl_failure_retry_and_revision_rollover() {
        let mut overlay = ProviderOverlay::default();
        assert!(overlay.needs_refresh(100, false));
        assert!(overlay.apply_response(&json!({"rev": 1, "entries": {}}), 100));
        assert!(!overlay.needs_refresh(100 + OVERLAY_TTL_MS - 1, false));
        assert!(overlay.needs_refresh(100 + OVERLAY_TTL_MS, false));
        assert!(overlay.needs_refresh(101, true));

        overlay.record_failure(100 + OVERLAY_TTL_MS);
        assert!(!overlay.needs_refresh(100 + OVERLAY_TTL_MS + FAILURE_RETRY_MS - 1, false));
        assert!(overlay.needs_refresh(100 + OVERLAY_TTL_MS + FAILURE_RETRY_MS, false));

        let mut tombstoned = BTreeMap::new();
        tombstoned.insert("cfg:openai".to_owned(), json!({"api_key": "x"}));
        overlay.apply_snapshot(2, tombstoned, 500);
        let mut removed = BTreeMap::new();
        removed.insert("cfg:openai".to_owned(), Value::Null);
        assert!(overlay.apply_snapshot(3, removed, 600));
        assert_eq!(overlay.get("cfg:openai"), None);
    }

    #[test]
    fn provider_registry_stays_local_outside_the_overlay_namespace() {
        assert!(is_overlay_namespace(PROVIDERS_NAMESPACE));
        assert!(!is_overlay_namespace(PROVIDERS_REG_NAMESPACE));
        assert!(is_local_namespace(PROVIDERS_REG_NAMESPACE));
        assert!(!is_local_namespace(PROVIDERS_NAMESPACE));
        assert!(is_provider_key("active"));
        assert!(is_provider_key("cfg:openai"));
        assert!(is_provider_key("acct:openai:work"));
        assert!(!is_provider_key("acp_claude"));
        let mut overlay = ProviderOverlay::default();
        assert!(!overlay.put("providers_reg", json!({"id": "openai"})));
        assert!(overlay.get("providers_reg").is_none());
        assert!(overlay.put("active", json!({"provider_id": "openai"})));
        assert!(overlay.put("cfg:openai", json!({"api_key": "sk"})));
        assert!(overlay.remove("cfg:openai"));
        assert_eq!(overlay.get("cfg:openai"), None);
    }
}
