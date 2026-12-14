use super::{Db, Failure, INVALID, MAX_INT, Result, flag, threads::Thread, valid_key};
use serde::Deserialize;
use serde_json::{Value, json};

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
    text.len() <= 65_536 && serde_json::from_str::<Value>(text).is_ok()
}

impl Config {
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

impl Db {
    pub fn changes(&self, after: i64, device: Option<&str>, now: i64) -> Result<Value> {
        if !(0..=MAX_INT).contains(&after) {
            return Err(INVALID);
        }
        let config = self.rows(
            "SELECT * FROM config_items WHERE rev>? ORDER BY rev",
            vec![after.into()],
        )?;
        let mut threads = self.rows(
            "SELECT * FROM threads WHERE rev>? ORDER BY rev",
            vec![after.into()],
        )?;
        for thread in &mut threads {
            flag(thread, "archived");
            flag(thread, "deleted");
        }
        let rev = self.rev()?;
        if after == 0
            && let Some(id) = device
        {
            self.rows("UPDATE devices SET hydrated=1,last_seen_ms=? WHERE device_id=? AND revoked_at_ms IS NULL",
                vec![now.into(),id.into()])?;
        }
        Ok(json!({"rev":rev,"config_items":config,"threads":threads}))
    }

    pub fn thread_count(&self) -> Result<Value> {
        let row = self
            .rows("SELECT COUNT(*) AS n FROM threads WHERE deleted=0", vec![])?
            .pop()
            .ok_or(super::STORAGE)?;
        Ok(row["n"].clone())
    }

    fn config(&self, item: Config, author: &str) -> Result<bool> {
        let rows = self.rows(
            "INSERT INTO config_items(collection,item_key,value_json,updated_at_ms,updated_by,rev)
            VALUES(?,?,?,?,?,(SELECT rev+1 FROM sync_meta))
            ON CONFLICT(collection,item_key) DO UPDATE SET value_json=excluded.value_json,
            updated_at_ms=excluded.updated_at_ms,updated_by=excluded.updated_by,rev=excluded.rev
            WHERE excluded.updated_at_ms >= config_items.updated_at_ms RETURNING rev",
            vec![
                item.collection.into(),
                item.item_key.into(),
                item.value_json.into(),
                item.updated_at_ms.into(),
                author.into(),
            ],
        )?;
        if rows.is_empty() {
            return Ok(false);
        }
        self.advance()?;
        Ok(true)
    }

    pub fn push(&self, push: Push, device: Option<&str>) -> Result<Value> {
        if let Some(id) = device
            && !self.active(id)?
        {
            return Err(Failure(409, "hydrate_required"));
        }
        if !push.valid() {
            return Err(INVALID);
        }
        let mut config = 0;
        let mut threads = 0;
        for item in push.config_items {
            config += usize::from(self.config(item, device.unwrap_or("legacy"))?);
        }
        for thread in push.threads {
            threads += usize::from(self.upsert(thread, None)?);
        }
        Ok(json!({"rev":self.rev()?,"applied_config":config,"applied_threads":threads}))
    }
}
