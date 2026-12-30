use super::{Result, STORAGE};
#[cfg(target_arch = "wasm32")]
use serde_json::Value;
#[cfg(target_arch = "wasm32")]
use worker::SqlStorageValue as Param;

#[cfg(target_arch = "wasm32")]
pub(super) struct Db(pub worker::SqlStorage);
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Db(pub rusqlite::Connection);

impl Db {
    pub fn initialize(&self) -> Result<()> {
        for stmt in include_str!("schema.sql")
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.rows(stmt, vec![])?;
        }
        for table in ["threads", "decision_roots"] {
            let columns = self.rows(&format!("PRAGMA table_info({table})"), vec![])?;
            if !columns.iter().any(|v| v["name"] == "zone_id") {
                self.rows(
                    &format!("ALTER TABLE {table} ADD COLUMN zone_id TEXT NOT NULL DEFAULT 'root'"),
                    vec![],
                )?;
            }
            self.rows(
                &format!("CREATE INDEX IF NOT EXISTS {table}_zone ON {table}(zone_id)"),
                vec![],
            )?;
        }
        self.rows(
            "DELETE FROM config_items WHERE collection='github' AND item_key='config'",
            vec![],
        )?;
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub fn rows(&self, sql: &str, params: Vec<Param>) -> Result<Vec<Value>> {
        self.0
            .exec(sql, params)
            .and_then(|cursor| cursor.to_array())
            .map_err(|_| STORAGE)
    }

    pub fn rev(&self) -> Result<i64> {
        self.rows("SELECT rev FROM sync_meta WHERE id=1", vec![])?
            .first()
            .and_then(|row| row["rev"].as_i64())
            .ok_or(STORAGE)
    }

    pub fn advance(&self) -> Result<()> {
        self.rows("UPDATE sync_meta SET rev=rev+1 WHERE id=1", vec![])?;
        Ok(())
    }

    pub fn set_rev(&self, rev: i64) -> Result<()> {
        self.rows("UPDATE sync_meta SET rev=? WHERE id=1", vec![rev.into()])?;
        Ok(())
    }
}
