#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::{Db, INVALID, MAX_INT, Result, valid_key};
use serde_json::{Value, json};

const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;

fn valid_revision(revision: i64) -> bool {
    (0..=MAX_INT).contains(&revision)
}

impl Db {
    pub fn publish_decision_root(
        &self,
        (root, zone): (&str, &str),
        revision: i64,
        has_pending: bool,
        now: i64,
    ) -> Result<bool> {
        if !valid_key(root)
            || root.contains('/')
            || !nacho_contracts::permissions::valid_zone_id(zone)
            || !valid_revision(revision)
        {
            return Err(INVALID);
        }
        let rows = self.rows(
            "INSERT INTO decision_roots(root_session_id,revision,has_pending,updated_at_ms,zone_id)
             VALUES(?,?,?,?,COALESCE((SELECT zone_id FROM threads WHERE session_id=?),?))
             ON CONFLICT(root_session_id) DO UPDATE SET revision=excluded.revision,
             has_pending=excluded.has_pending, updated_at_ms=excluded.updated_at_ms,
             zone_id=excluded.zone_id
             WHERE excluded.revision > decision_roots.revision
             OR (excluded.revision = decision_roots.revision
             AND (excluded.has_pending != decision_roots.has_pending
             OR excluded.zone_id != decision_roots.zone_id))
             RETURNING root_session_id",
            vec![
                root.into(),
                revision.into(),
                i64::from(has_pending).into(),
                now.into(),
                root.into(),
                zone.into(),
            ],
        )?;
        Ok(!rows.is_empty())
    }

    pub fn delete_decision_root(&self, root: &str) -> Result<bool> {
        if !valid_key(root) {
            return Err(INVALID);
        }
        let rows = self.rows(
            "DELETE FROM decision_roots WHERE root_session_id=? RETURNING root_session_id",
            vec![root.into()],
        )?;
        Ok(!rows.is_empty())
    }

    pub fn decision_roots_page(
        &self,
        after: &str,
        limit: Option<usize>,
        allowed_zones: Option<&[String]>,
    ) -> Result<Value> {
        if !after.is_empty() && !valid_key(after) {
            return Err(INVALID);
        }
        let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let rows = self.rows(
            "SELECT zone_id,root_session_id,revision,has_pending,updated_at_ms
             FROM decision_roots WHERE root_session_id>? AND (? OR zone_id IN (SELECT value FROM json_each(?))) ORDER BY root_session_id LIMIT ?",
            vec![after.into(),i32::from(allowed_zones.is_none()).into(),serde_json::json!(allowed_zones).to_string().into(), ((limit + 1) as i64).into()],
        )?;
        let has_more = rows.len() > limit;
        let roots: Vec<Value> = rows
            .into_iter()
            .take(limit)
            .map(|mut row| {
                row["has_pending"] = Value::Bool(row["has_pending"] == 1);
                row
            })
            .collect();
        let next = if has_more {
            roots
                .last()
                .and_then(|row| row["root_session_id"].as_str())
                .map(str::to_owned)
        } else {
            None
        };
        Ok(json!({"roots": roots, "next": next}))
    }

}

pub(super) fn parse_revision(value: &Value) -> Result<i64> {
    value["revision"].as_i64().ok_or(INVALID)
}

pub(super) fn parse_has_pending(value: &Value) -> Result<bool> {
    value["has_pending"].as_bool().ok_or(INVALID)
}

pub(super) fn parse_root(value: &Value) -> Result<&str> {
    value["root_session_id"]
        .as_str()
        .filter(|root| !root.trim().is_empty())
        .ok_or(INVALID)
}
