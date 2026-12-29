use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub struct StoredConfigItem {
    pub collection: String,
    pub item_key: String,
    pub value_json: Option<String>,
    pub updated_at_ms: i64,
    pub updated_by: String,
    pub rev: u64,
}

#[derive(Clone)]
pub struct StoredDevice {
    pub device_id: String,
    pub device_name: String,
    pub token: String,
    pub created_at_ms: i64,
    pub last_seen_ms: i64,
    pub revoked_at_ms: Option<i64>,
    pub hydrated: bool,
}

pub struct AccountStore {
    pub deployment_id: String,
    pub rev: u64,
    pub next_seq: u64,
    pub devices: BTreeMap<String, StoredDevice>,
    pub token_to_device: BTreeMap<String, String>,
    pub challenges: BTreeMap<String, Value>,
    pub config_items: BTreeMap<(String, String), StoredConfigItem>,
    pub threads: BTreeMap<String, Value>,
    pub active_sessions: BTreeSet<String>,
    pub signed_in_harnesses: Vec<String>,
    pub boat_ready: bool,
}

impl Default for AccountStore {
    fn default() -> Self {
        Self {
            deployment_id: "b".repeat(32),
            rev: 1,
            next_seq: 1,
            devices: BTreeMap::new(),
            token_to_device: BTreeMap::new(),
            challenges: BTreeMap::new(),
            config_items: BTreeMap::new(),
            threads: BTreeMap::new(),
            active_sessions: BTreeSet::new(),
            signed_in_harnesses: vec![
                "codex".to_owned(),
                "claude".to_owned(),
                "opencode".to_owned(),
                "vibe".to_owned(),
            ],
            boat_ready: true,
        }
    }
}

fn title_rank(row: &Value) -> u8 {
    match row["title_source"].as_str() {
        Some("manual") => 2,
        Some("auto") => 1,
        _ => 0,
    }
}

fn thread_time(row: &Value) -> i64 {
    row["updated_at_ms"].as_i64().unwrap_or(0)
}

fn thread_seq(row: &Value) -> u64 {
    row["last_seq"].as_u64().unwrap_or(0)
}

fn preserve_context(newer: &mut Value, older: &Value) {
    for key in ["created_at_ms", "model_json", "project_id"] {
        if newer[key].is_null() && !older[key].is_null() {
            newer[key] = older[key].clone();
        }
    }
}

fn merge_thread_rows(existing: &Value, incoming: Value) -> Option<Value> {
    let incoming_newer = thread_time(&incoming) >= thread_time(existing);
    if !incoming_newer
        && thread_seq(&incoming) <= thread_seq(existing)
        && title_rank(&incoming) <= title_rank(existing)
    {
        return None;
    }
    let (mut newer, older) = if incoming_newer {
        (incoming, existing.clone())
    } else {
        (existing.clone(), incoming)
    };
    if title_rank(&older) > title_rank(&newer) {
        newer["title"] = older["title"].clone();
        newer["title_source"] = older["title_source"].clone();
    }
    let seq = thread_seq(&newer).max(thread_seq(&older));
    newer["last_seq"] = json!(seq);
    preserve_context(&mut newer, &older);
    Some(newer)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl AccountStore {
    pub fn summary(&self) -> Value {
        let count = self
            .threads
            .values()
            .filter(|row| row["deleted"] != true)
            .count();
        json!({
            "thread_count": count,
            "boat_ready": self.boat_ready,
            "signed_in_harnesses": self.signed_in_harnesses,
        })
    }

    pub fn verify_token(&self, token: &str) -> Option<String> {
        let id = self.token_to_device.get(token)?;
        let dev = self.devices.get(id)?;
        if dev.revoked_at_ms.is_some() {
            None
        } else {
            Some(dev.device_id.clone())
        }
    }

    pub fn enroll(&mut self, body: &Value) -> Result<Value, (u16, &'static str)> {
        let name = body["device_name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Desktop");
        let (Some(cid), Some(nonce)) = (body["challenge_id"].as_str(), body["nonce"].as_str())
        else {
            return Err((400, "invalid_request"));
        };
        let key = format!("nacho/enroll/{cid}");
        let proof = self
            .challenges
            .remove(&key)
            .ok_or((401, "invalid_challenge"))?;
        let expected = hex_lower(Sha256::digest(nonce.as_bytes()));
        if proof["nonce_sha256"].as_str() != Some(expected.as_str()) {
            return Err((401, "invalid_nonce"));
        }
        self.issue_device(name)
    }

    fn issue_device(&mut self, name: &str) -> Result<Value, (u16, &'static str)> {
        let seq = self.next_seq;
        self.next_seq += 1;
        let device_id = format!("dev_{seq:04}");
        let token = format!("ndev_mock_token_{seq:04}_{:08x}", now_ms());
        let now = now_ms();
        let dev = StoredDevice {
            device_id: device_id.clone(),
            device_name: name.to_owned(),
            token: token.clone(),
            created_at_ms: now,
            last_seen_ms: now,
            revoked_at_ms: None,
            hydrated: false,
        };
        self.token_to_device.insert(token.clone(), device_id.clone());
        self.devices.insert(device_id.clone(), dev);
        Ok(json!({
            "device_id": device_id,
            "device_token": token,
            "deployment_id": self.deployment_id,
            "summary": self.summary(),
        }))
    }

    pub fn list_devices(&self, current_id: &str) -> Value {
        let items: Vec<Value> = self
            .devices
            .values()
            .map(|dev| {
                json!({
                    "device_id": dev.device_id,
                    "name": dev.device_name,
                    "hydrated": dev.hydrated,
                    "created_at_ms": dev.created_at_ms,
                    "last_seen_ms": dev.last_seen_ms,
                    "revoked_at_ms": dev.revoked_at_ms,
                    "current": dev.device_id == current_id,
                })
            })
            .collect();
        json!({ "devices": items })
    }

    pub fn revoke_device(&mut self, id: &str) -> Value {
        if let Some(dev) = self.devices.get_mut(id)
            && dev.revoked_at_ms.is_none()
        {
            dev.revoked_at_ms = Some(now_ms());
        }
        json!({ "ok": true })
    }

    pub fn changes(&mut self, after_rev: u64, device_id: &str) -> Value {
        if after_rev == 0
            && let Some(dev) = self.devices.get_mut(device_id)
        {
            dev.hydrated = true;
        }
        let config_items: Vec<Value> = self
            .config_items
            .values()
            .filter(|item| item.rev > after_rev)
            .map(|item| {
                json!({
                    "collection": item.collection,
                    "item_key": item.item_key,
                    "value_json": item.value_json,
                    "updated_at_ms": item.updated_at_ms,
                    "updated_by": item.updated_by,
                    "rev": item.rev,
                })
            })
            .collect();
        let threads: Vec<Value> = self
            .threads
            .values()
            .filter(|row| row["rev"].as_u64().unwrap_or(0) > after_rev)
            .cloned()
            .collect();
        let active: Vec<String> = self.active_sessions.iter().cloned().collect();
        json!({
            "rev": self.rev,
            "config_items": config_items,
            "threads": threads,
            "active_sessions": active,
            "summary": self.summary(),
        })
    }

    pub fn push(&mut self, body: &Value, device_id: &str) -> Result<(Value, bool), (u16, &'static str)> {
        let Some(dev) = self.devices.get(device_id) else {
            return Err((401, "unauthorized"));
        };
        if !dev.hydrated {
            return Err((409, "hydrate_required"));
        }
        let start_rev = self.rev;
        let applied_config = self.apply_pushed_config(body, device_id);
        let applied_threads = self.apply_pushed_threads(body);
        let changed = self.rev > start_rev;
        Ok((
            json!({
                "rev": self.rev,
                "applied_config": applied_config,
                "applied_threads": applied_threads,
            }),
            changed,
        ))
    }

    fn apply_pushed_config(&mut self, body: &Value, device_id: &str) -> usize {
        let mut count = 0;
        let Some(items) = body["config_items"].as_array() else {
            return 0;
        };
        for item in items {
            let Some(collection) = item["collection"].as_str() else {
                continue;
            };
            let Some(item_key) = item["item_key"].as_str() else {
                continue;
            };
            let updated_at_ms = item["updated_at_ms"].as_i64().unwrap_or_else(now_ms);
            let key = (collection.to_owned(), item_key.to_owned());
            if self
                .config_items
                .get(&key)
                .is_some_and(|existing| existing.updated_at_ms > updated_at_ms)
            {
                continue;
            }
            self.rev += 1;
            count += 1;
            self.config_items.insert(
                key,
                StoredConfigItem {
                    collection: collection.to_owned(),
                    item_key: item_key.to_owned(),
                    value_json: item["value_json"].as_str().map(str::to_owned),
                    updated_at_ms,
                    updated_by: device_id.to_owned(),
                    rev: self.rev,
                },
            );
        }
        count
    }

    fn apply_pushed_threads(&mut self, body: &Value) -> usize {
        let mut count = 0;
        let Some(threads) = body["threads"].as_array() else {
            return 0;
        };
        for thread in threads {
            let Some(sid) = thread["session_id"].as_str() else {
                continue;
            };
            let mut row = thread.clone();
            if row["archived"].is_null() {
                row["archived"] = json!(false);
            }
            if row["deleted"].is_null() {
                row["deleted"] = json!(false);
            }
            let merged = match self.threads.get(sid) {
                Some(existing) => merge_thread_rows(existing, row),
                None => Some(row),
            };
            let Some(mut merged) = merged else {
                continue;
            };
            self.rev += 1;
            count += 1;
            merged["rev"] = json!(self.rev);
            self.threads.insert(sid.to_owned(), merged);
        }
        count
    }

    pub fn upsert_thread_from_turn(
        &mut self,
        session_id: &str,
        title: &str,
        last_seq: u64,
    ) -> u64 {
        self.rev += 1;
        let now = now_ms();
        let entry = self
            .threads
            .entry(session_id.to_owned())
            .or_insert_with(|| {
                json!({
                    "session_id": session_id,
                    "title": title,
                    "title_source": "seed",
                    "kind": "thread",
                    "runtime_id": "cloudflare",
                    "archived": false,
                    "deleted": false,
                    "created_at_ms": now,
                    "updated_at_ms": now,
                    "last_seq": last_seq,
                    "rev": self.rev,
                })
            });
        let previous_seq = entry["last_seq"].as_u64().unwrap_or(0);
        entry["updated_at_ms"] = json!(now);
        entry["last_seq"] = json!(previous_seq.max(last_seq));
        entry["rev"] = json!(self.rev);
        self.rev
    }

    pub fn set_session_active(&mut self, session_id: &str, running: bool) -> u64 {
        if running {
            self.active_sessions.insert(session_id.to_owned());
        } else {
            self.active_sessions.remove(session_id);
        }
        self.rev += 1;
        self.rev
    }

    pub fn search_threads(&self, query: &str) -> Value {
        let needle = query.to_ascii_lowercase();
        let matches: Vec<Value> = self
            .threads
            .values()
            .filter(|row| {
                row["deleted"] != true
                    && row["title"]
                        .as_str()
                        .is_some_and(|title| title.to_ascii_lowercase().contains(&needle))
            })
            .cloned()
            .collect();
        json!({ "threads": matches })
    }
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
