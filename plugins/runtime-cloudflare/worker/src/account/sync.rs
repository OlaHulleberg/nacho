use super::{Db, Failure, INVALID, MAX_INT, Result, flag, threads::Thread, valid_key};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_JSON_BYTES: usize = 65_536;
const ACTIVE_TTL_MS: i64 = 90_000;

#[derive(Deserialize)]
pub(super) struct Push {
    #[serde(default)]
    config_items: Vec<Config>,
    #[serde(default)]
    threads: Vec<Thread>,
}

#[derive(Deserialize)]
struct Config {
    collection: String,
    item_key: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    value_json: Option<String>,
    updated_at_ms: i64,
}

pub(super) fn valid_json(text: &str) -> bool {
    text.len() <= MAX_JSON_BYTES && serde_json::from_str::<Value>(text).is_ok()
}

impl Config {
    fn forbidden_secret(&self) -> bool {
        self.collection == "github" && self.item_key == "config"
    }

    fn valid(&self) -> bool {
        valid_key(&self.collection)
            && valid_key(&self.item_key)
            && (0..=MAX_INT).contains(&self.updated_at_ms)
            && self.value_json.as_deref().is_none_or(valid_json)
    }
}

impl Push {
    fn valid(&self) -> bool {
        self.config_items.len() + self.threads.len() <= 256
            && self.config_items.iter().all(Config::valid)
            && self.threads.iter().all(Thread::valid)
    }
}

pub(super) fn full_sync(after: i64) -> bool {
    after == 0
}

impl Db {
    pub fn active_sessions(
        &self,
        now: i64,
        allowed_zones: Option<&[String]>,
    ) -> Result<Vec<String>> {
        self.rows(
            "SELECT session_id FROM active_runs WHERE expires_at_ms > ?
            AND (? OR session_id IN (SELECT session_id FROM threads WHERE zone_id IN (SELECT value FROM json_each(?)) AND deleted=0))
            ORDER BY session_id",
            vec![now.into(), i32::from(allowed_zones.is_none()).into(),serde_json::json!(allowed_zones).to_string().into()],
        )?
        .into_iter()
        .map(|row| {
            row["session_id"]
                .as_str()
                .map(str::to_owned)
                .ok_or(super::STORAGE)
        })
        .collect()
    }

    pub fn set_active(&self, sid: &str, running: bool, now: i64) -> Result<bool> {
        self.rows(
            "DELETE FROM active_runs WHERE expires_at_ms <= ?",
            vec![now.into()],
        )?;
        let changed = if running {
            let expiry = now + ACTIVE_TTL_MS;
            let inserted = self.rows(
                "INSERT OR IGNORE INTO active_runs(session_id,expires_at_ms) VALUES(?,?) RETURNING session_id",
                vec![sid.into(), expiry.into()],
            )?;
            if inserted.is_empty() {
                self.renew_active(sid, now)?;
            }
            !inserted.is_empty()
        } else {
            !self
                .rows(
                    "DELETE FROM active_runs WHERE session_id=? RETURNING session_id",
                    vec![sid.into()],
                )?
                .is_empty()
        };
        if changed {
            self.advance()?;
        }
        Ok(changed)
    }

    pub fn renew_active(&self, sid: &str, now: i64) -> Result<()> {
        let expiry = now + ACTIVE_TTL_MS;
        self.rows(
            "UPDATE active_runs SET expires_at_ms=? WHERE session_id=? AND expires_at_ms>?",
            vec![expiry.into(), sid.into(), now.into()],
        )?;
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub fn output_retention(&self) -> Result<Value> {
        let rows = self.rows(
            "SELECT value_json FROM config_items WHERE collection='ui_prefs' AND item_key='attachment_retention_days'",
            vec![],
        )?;
        let days = rows
            .first()
            .and_then(|row| row["value_json"].as_str())
            .and_then(|raw| serde_json::from_str::<u64>(raw).ok());
        Ok(json!({"days":days}))
    }

    pub fn agents_md(&self, input: Value, now: i64) -> Result<Value> {
        let rows = self.rows(
            "SELECT value_json, updated_at_ms FROM config_items WHERE collection='agents_md' AND item_key='document'",
            vec![],
        )?;
        if let Some(value) = input.get("value") {
            let value_json = value.to_string();
            if value_json.len() > MAX_JSON_BYTES {
                return Err(Failure(413, "payload_too_large"));
            }
            let updated_at_ms = rows
                .first()
                .and_then(|row| row["updated_at_ms"].as_i64())
                .unwrap_or(now)
                .max(now);
            let item = Config {
                collection: "agents_md".into(),
                item_key: "document".into(),
                value_json: Some(value_json),
                updated_at_ms,
            };
            let rev = self.rev()? + 1;
            if !value.is_string() || !item.valid() || !self.config_at(item, "cloud", rev)? {
                return Err(INVALID);
            }
            self.set_rev(rev)?;
            return Ok(json!({"ok":true,"rev":rev}));
        }
        let value = rows.first()
            .and_then(|row| row["value_json"].as_str())
            .and_then(|raw| serde_json::from_str::<String>(raw).ok());
        Ok(json!({"value":value}))
    }

    pub fn provider_config(&self) -> Result<Value> {
        let rows = self.rows(
            "SELECT item_key, value_json FROM config_items WHERE collection='providers' AND value_json IS NOT NULL AND (item_key='active' OR item_key LIKE 'cfg:%' OR item_key LIKE 'acct:%') ORDER BY item_key",
            vec![],
        )?;
        let mut entries = serde_json::Map::new();
        for row in rows {
            let Some(key) = row["item_key"].as_str() else {
                continue;
            };
            let Some(raw) = row["value_json"].as_str() else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            entries.insert(key.to_owned(), value);
        }
        Ok(json!({"rev":self.rev()?,"entries":entries}))
    }

    pub fn changes(
        &self,
        after: i64,
        device: &str,
        now: i64,
        allowed_zones: Option<&[String]>,
    ) -> Result<Value> {
        if !(0..=MAX_INT).contains(&after) {
            return Err(INVALID);
        }
        let config = self.rows(
            "SELECT * FROM config_items WHERE rev>? ORDER BY rev",
            vec![after.into()],
        )?;
        let mut threads = self.rows(
            "SELECT * FROM threads WHERE rev>? AND (? OR zone_id IN (SELECT value FROM json_each(?))) ORDER BY rev",
            vec![after.into(),i32::from(allowed_zones.is_none()).into(),serde_json::json!(allowed_zones).to_string().into()],
        )?;
        for thread in &mut threads {
            flag(thread, "archived");
            flag(thread, "deleted");
        }
        let rev = self.rev()?;
        if full_sync(after) {
            self.rows("UPDATE devices SET hydrated=1,last_seen_ms=? WHERE device_id=? AND revoked_at_ms IS NULL",
                vec![now.into(),device.into()])?;
        }
        Ok(
            json!({"rev":rev,"config_items":config,"threads":threads,"active_sessions":self.active_sessions(now,allowed_zones)?}),
        )
    }

    pub fn thread_count(&self) -> Result<Value> {
        let row = self
            .rows("SELECT COUNT(*) AS n FROM threads WHERE deleted=0", vec![])?
            .pop()
            .ok_or(super::STORAGE)?;
        Ok(row["n"].clone())
    }

    fn config_at(&self, item: Config, author: &str, rev: i64) -> Result<bool> {
        let rows = self.rows(
            "INSERT INTO config_items(collection,item_key,value_json,updated_at_ms,updated_by,rev)
            VALUES(?,?,?,?,?,?)
            ON CONFLICT(collection,item_key) DO UPDATE SET value_json=excluded.value_json,
            updated_at_ms=excluded.updated_at_ms,updated_by=excluded.updated_by,rev=excluded.rev
            WHERE excluded.updated_at_ms >= config_items.updated_at_ms RETURNING rev",
            vec![
                item.collection.into(),
                item.item_key.into(),
                item.value_json.into(),
                item.updated_at_ms.into(),
                author.into(),
                rev.into(),
            ],
        )?;
        Ok(!rows.is_empty())
    }

    pub fn push(&self, push: Push, device: &str) -> Result<Value> {
        if !self.active(device)? {
            return Err(Failure(409, "hydrate_required"));
        }
        if !push.valid() {
            return Err(INVALID);
        }
        let start_rev = self.rev()?;
        let mut rev = start_rev;
        let mut config = 0;
        let mut threads = 0;
        for item in push.config_items {
            if item.forbidden_secret() {
                continue;
            }
            if self.config_at(item, device, rev + 1)? {
                rev += 1;
                config += 1;
            }
        }
        let mut thread_heads = Vec::new();
        for thread in push.threads {
            let session_id = thread.session_id.clone();
            let outcome = self.upsert_at(thread, None, Some(rev + 1))?;
            if outcome.applied {
                rev += 1;
                threads += 1;
            }
            if let Some((updated_at_ms, last_seq)) = outcome.higher_head {
                thread_heads.push(json!({
                    "session_id": session_id,
                    "updated_at_ms": updated_at_ms,
                    "last_seq": last_seq,
                }));
            }
        }
        if rev > start_rev {
            self.set_rev(rev)?;
        }
        Ok(json!({
            "rev": rev,
            "applied_config": config,
            "applied_threads": threads,
            "thread_heads": thread_heads,
        }))
    }
}
