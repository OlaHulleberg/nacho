use super::{Db, Failure, INVALID, Result, STORAGE, flag, valid_key};
use nacho_contracts::plugin_abi::{PluginRecord, PluginScope};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) const CONFLICT: Failure = Failure(409, "plugin_conflict");

#[derive(Deserialize)]
pub(super) struct Upsert {
    plugins: Vec<PluginRecord>,
    #[serde(default)]
    expected_rev: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct Toggle {
    plugin_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
pub(super) struct Remove {
    plugin_id: String,
}

fn valid(record: &PluginRecord) -> bool {
    valid_key(&record.plugin_id)
        && valid_key(&record.version)
        && record.sha256.len() == 64
        && record.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        && record.device_id.as_deref().is_none_or(valid_key)
}

fn decode(mut row: Value) -> Result<PluginRecord> {
    for name in ["provides", "requires", "events"] {
        row[name] = row[name]
            .as_str()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .ok_or(STORAGE)?;
    }
    flag(&mut row, "enabled");
    serde_json::from_value(row).map_err(|_| STORAGE)
}

impl Db {
    fn plugins_rev(&self) -> Result<i64> {
        self.rows("SELECT rev FROM plugin_meta WHERE id=1", vec![])?
            .first()
            .and_then(|row| row["rev"].as_i64())
            .ok_or(STORAGE)
    }

    fn advance_plugins(&self) -> Result<Value> {
        self.rows("UPDATE plugin_meta SET rev=rev+1 WHERE id=1", vec![])?;
        Ok(json!({"ok": true, "rev": self.plugins_rev()?}))
    }

    pub fn plugins(&self, known: Option<i64>) -> Result<Value> {
        let rev = self.plugins_rev()?;
        if known == Some(rev) {
            return Ok(json!({"rev": rev, "unchanged": true}));
        }
        Ok(json!({"rev": rev, "plugins": self.plugin_records()?}))
    }

    fn plugin_records(&self) -> Result<Vec<PluginRecord>> {
        self.rows(
            "SELECT plugin_id,version,sha256,size_bytes,scope,provides,requires,events,enabled,device_id
             FROM plugins ORDER BY plugin_id",
            vec![],
        )?
        .into_iter()
        .map(decode)
        .collect()
    }

    pub fn client_plugins(&self) -> Result<Vec<PluginRecord>> {
        let mut records = self.plugin_records()?;
        records.retain(|record| record.enabled && record.scope == PluginScope::Client);
        Ok(records)
    }

    pub fn upsert_plugins(&self, input: Upsert, now: i64) -> Result<Value> {
        if input.plugins.is_empty() || !input.plugins.iter().all(valid) {
            return Err(INVALID);
        }
        let rev = self.plugins_rev()?;
        if input.expected_rev.is_some_and(|expected| expected != rev) {
            return Ok(json!({"conflict": true}));
        }
        for record in input.plugins {
            self.upsert_plugin(record, now)?;
        }
        self.advance_plugins()
    }

    fn upsert_plugin(&self, record: PluginRecord, now: i64) -> Result<()> {
        let scope = json!(record.scope);
        self.rows(
            "INSERT INTO plugins(plugin_id,version,sha256,size_bytes,scope,provides,requires,events,enabled,device_id,updated_at_ms)
             VALUES(?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(plugin_id) DO UPDATE SET version=excluded.version, sha256=excluded.sha256,
             size_bytes=excluded.size_bytes, scope=excluded.scope, provides=excluded.provides,
             requires=excluded.requires, events=excluded.events, enabled=excluded.enabled,
             device_id=excluded.device_id, updated_at_ms=excluded.updated_at_ms",
            vec![
                record.plugin_id.into(),
                record.version.into(),
                record.sha256.into(),
                i64::try_from(record.size_bytes).map_err(|_| INVALID)?.into(),
                scope.as_str().ok_or(INVALID)?.into(),
                json!(record.provides).to_string().into(),
                json!(record.requires).to_string().into(),
                json!(record.events).to_string().into(),
                i64::from(record.enabled).into(),
                record.device_id.into(),
                now.into(),
            ],
        )?;
        Ok(())
    }

    pub fn toggle_plugin(&self, input: Toggle, now: i64) -> Result<Value> {
        let rows = self.rows(
            "UPDATE plugins SET enabled=?, updated_at_ms=? WHERE plugin_id=? RETURNING plugin_id",
            vec![
                i64::from(input.enabled).into(),
                now.into(),
                input.plugin_id.into(),
            ],
        )?;
        if rows.is_empty() {
            return Err(INVALID);
        }
        self.advance_plugins()
    }

    pub fn remove_plugin(&self, input: Remove) -> Result<Value> {
        self.rows(
            "DELETE FROM plugins WHERE plugin_id=?",
            vec![input.plugin_id.into()],
        )?;
        self.advance_plugins()
    }
}
