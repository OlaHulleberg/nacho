use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::sync::Arc;

use serde_json::Value;

const MAX_CACHED_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct RawLogEntry {
    pub(super) seq: u64,
    pub(super) data: Arc<str>,
}

#[derive(Default)]
pub(super) struct MemoryCache {
    pub(super) indexed: HashSet<String>,
    pub(super) generation: u64,
    pub(super) kv: HashMap<String, BTreeMap<String, Value>>,
    pub(super) cold: HashMap<String, HashSet<String>>,
    pub(super) reserved: HashSet<(String, String)>,
    pub(super) overlay: HashMap<String, BTreeMap<String, Value>>,
    pub(super) leases: HashMap<(String, String), u64>,
    pub(super) kv_get_bytes: HashMap<String, HashMap<String, Arc<[u8]>>>,
    pub(super) kv_list_bytes: HashMap<String, HashMap<String, Arc<[u8]>>>,
    pub(super) logs: HashMap<String, Vec<RawLogEntry>>,
    pub(super) log_full_bytes: HashMap<String, Arc<[u8]>>,
}

pub(super) fn prefix_upper_bound(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(ch) = chars.pop() {
        let code = ch as u32;
        if let Some(next) = next_scalar(code) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn next_scalar(code: u32) -> Option<char> {
    let next = code.checked_add(1)?;
    if (0xD800..=0xDFFF).contains(&next) {
        char::from_u32(0xE000)
    } else {
        char::from_u32(next)
    }
}

fn range_bounds<'a>(
    prefix: &'a str,
    after: Option<&'a str>,
    upper: &'a Option<String>,
) -> Option<(Bound<&'a str>, Bound<&'a str>)> {
    if let (Some(cursor), Some(end)) = (after, upper.as_deref())
        && cursor >= end
    {
        return None;
    }
    let lower = match after {
        Some(cursor) if cursor >= prefix => Bound::Excluded(cursor),
        _ if prefix.is_empty() => Bound::Unbounded,
        _ => Bound::Included(prefix),
    };
    let end = match upper.as_deref() {
        Some(end) => Bound::Excluded(end),
        None => Bound::Unbounded,
    };
    Some((lower, end))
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

    pub(super) fn get_kv_bytes(&self, ns: &str, key: &str) -> Option<&Arc<[u8]>> {
        self.kv_get_bytes.get(ns)?.get(key)
    }

    pub(super) fn get_kv_list_bytes(&self, ns: &str, prefix: &str) -> Option<&Arc<[u8]>> {
        self.kv_list_bytes.get(ns)?.get(prefix)
    }

    pub(super) fn might_persist(&self, ns: &str, key: &str) -> bool {
        self.cold_key(ns, key) || self.kv.get(ns).is_some_and(|map| map.contains_key(key))
    }

    pub(super) fn write(&mut self, ns: &str, key: &str, value: Option<Value>, ephemeral: bool) {
        self.bump_generation();
        let pair = (ns.to_owned(), key.to_owned());
        self.leases.remove(&pair);
        if let Some(map) = self.kv_get_bytes.get_mut(ns) {
            map.remove(key);
        }
        self.invalidate_namespace_lists(ns, key);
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

    pub(super) fn keys_page(
        &self,
        ns: &str,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> (Vec<String>, Option<String>) {
        let upper = prefix_upper_bound(prefix);
        let Some(bounds) = range_bounds(prefix, after, &upper) else {
            return (Vec::new(), None);
        };
        if !self.cold.contains_key(ns) && !self.overlay.contains_key(ns) {
            let Some(map) = self.kv.get(ns) else {
                return (Vec::new(), None);
            };
            let mut keys = Vec::with_capacity(limit.min(64));
            let mut has_more = false;
            for key in map.range::<str, _>(bounds).map(|(k, _)| k) {
                if keys.len() == limit {
                    has_more = true;
                    break;
                }
                keys.push(key.clone());
            }
            let next = has_more.then(|| keys[limit - 1].clone());
            return (keys, next);
        }
        self.keys_page_merged((ns, prefix, after), bounds, limit)
    }

    fn keys_page_merged(
        &self,
        (ns, prefix, after): (&str, &str, Option<&str>),
        bounds: (Bound<&str>, Bound<&str>),
        limit: usize,
    ) -> (Vec<String>, Option<String>) {
        let mut keys = BTreeSet::new();
        if let Some(cold) = self.cold.get(ns) {
            for key in cold {
                if key.starts_with(prefix) && after.is_none_or(|cursor| key.as_str() > cursor) {
                    keys.insert(key.as_str());
                }
            }
        }
        for map in [self.kv.get(ns), self.overlay.get(ns)].into_iter().flatten() {
            for (key, _) in map.range::<str, _>(bounds).take(limit + 1) {
                keys.insert(key.as_str());
            }
        }
        let mut out = Vec::with_capacity(limit.min(keys.len()));
        let mut has_more = false;
        for key in keys {
            if out.len() == limit {
                has_more = true;
                break;
            }
            out.push(key.to_owned());
        }
        let next = has_more.then(|| out[limit - 1].clone());
        (out, next)
    }

    pub(super) fn entries_refs<'a>(&'a self, ns: &str, prefix: &str) -> Vec<(&'a str, &'a Value)> {
        let upper = prefix_upper_bound(prefix);
        let Some(bounds) = range_bounds(prefix, None, &upper) else {
            return Vec::new();
        };
        let kv = self.kv.get(ns);
        let overlay = self.overlay.get(ns);
        match (kv, overlay) {
            (None, None) => Vec::new(),
            (Some(map), None) | (None, Some(map)) => map
                .range::<str, _>(bounds)
                .map(|(k, v)| (k.as_str(), v))
                .collect(),
            (Some(base), Some(over)) => {
                let mut merged: BTreeMap<&'a str, &'a Value> = base
                    .range::<str, _>(bounds)
                    .map(|(k, v)| (k.as_str(), v))
                    .collect();
                for (k, v) in over.range::<str, _>(bounds) {
                    merged.insert(k.as_str(), v);
                }
                merged.into_iter().collect()
            }
        }
    }

    pub(super) fn entries_page_refs<'a>(
        &'a self,
        ns: &str,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> (Vec<(&'a str, &'a Value)>, Option<String>) {
        let upper = prefix_upper_bound(prefix);
        let Some(bounds) = range_bounds(prefix, after, &upper) else {
            return (Vec::new(), None);
        };
        let kv = self.kv.get(ns);
        let overlay = self.overlay.get(ns);
        match (kv, overlay) {
            (None, None) => (Vec::new(), None),
            (Some(map), None) | (None, Some(map)) => {
                let mut rows = Vec::with_capacity(limit.min(64));
                let mut has_more = false;
                for (k, v) in map.range::<str, _>(bounds) {
                    if rows.len() == limit {
                        has_more = true;
                        break;
                    }
                    rows.push((k.as_str(), v));
                }
                let next = has_more.then(|| rows[limit - 1].0.to_owned());
                (rows, next)
            }
            (Some(base), Some(over)) => {
                let mut merged: BTreeMap<&'a str, &'a Value> = base
                    .range::<str, _>(bounds)
                    .take(limit + 1)
                    .map(|(k, v)| (k.as_str(), v))
                    .collect();
                for (k, v) in over.range::<str, _>(bounds).take(limit + 1) {
                    merged.insert(k.as_str(), v);
                }
                let mut rows = Vec::with_capacity(limit.min(merged.len()));
                let mut has_more = false;
                for pair in merged {
                    if rows.len() == limit {
                        has_more = true;
                        break;
                    }
                    rows.push(pair);
                }
                let next = has_more.then(|| rows[limit - 1].0.to_owned());
                (rows, next)
            }
        }
    }

    pub(super) fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn invalidate_namespace_lists(&mut self, namespace: &str, key: &str) {
        if let Some(prefixes) = self.kv_list_bytes.get_mut(namespace) {
            prefixes.retain(|prefix, _| !key.starts_with(prefix.as_str()));
            if prefixes.is_empty() {
                self.kv_list_bytes.remove(namespace);
            }
        }
    }

    pub(super) fn cache_kv_get_bytes(
        &mut self,
        ns: String,
        key: String,
        observed_gen: u64,
        bytes: &[u8],
    ) {
        if self.generation == observed_gen && bytes.len() <= MAX_CACHED_BYTES {
            self.kv_get_bytes
                .entry(ns)
                .or_default()
                .insert(key, Arc::from(bytes));
        }
    }

    pub(super) fn cache_kv_list_bytes(
        &mut self,
        ns: String,
        prefix: String,
        observed_gen: u64,
        bytes: &[u8],
    ) {
        if self.generation == observed_gen && bytes.len() <= MAX_CACHED_BYTES {
            self.kv_list_bytes
                .entry(ns)
                .or_default()
                .insert(prefix, Arc::from(bytes));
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
