use super::{Db, Result, flag};
use serde_json::{Value, json};

impl Db {
    pub(super) fn device_ui(&self, device: &str, since: Option<i64>, now: i64) -> Result<Value> {
        self.active(device)?;
        let rev = self.rev()?;
        let mut state = json!({
            "rev": rev,
            "running": self.active_sessions(now)?,
            "pending": self.rows(
                "SELECT root_session_id,revision FROM decision_roots WHERE has_pending=1 ORDER BY root_session_id",
                vec![],
            )?,
        });
        if since != Some(rev) {
            let mut rows = self.rows(
                "SELECT session_id AS id,title,title_source,kind,parent_session_id,forked_from_seq,
                 archived,created_at_ms,updated_at_ms,model_json,project_id
                 FROM threads WHERE deleted=0 AND runtime_id='cloudflare'
                 ORDER BY updated_at_ms DESC,session_id",
                vec![],
            )?;
            for row in &mut rows {
                flag(row, "archived");
            }
            state["threads"] = Value::Array(rows);
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::DENIED;

    #[test]
    fn device_index_checks_revocation_even_when_up_to_date() {
        let db = Db::memory();
        let device = db.mint("test", 0).unwrap();
        let id = device["device_id"].as_str().unwrap();
        assert_eq!(db.device_ui("other", None, 1), Err(DENIED));
        for (name, runtime, deleted) in [
            ("mine", "cloudflare", false),
            ("local", "local", false),
            ("gone", "cloudflare", true),
        ] {
            let row = json!({"session_id":name,"runtime_id":runtime,"deleted":deleted,
                "title":"Thread","title_source":"seed","created_at_ms":1,"updated_at_ms":1,"last_seq":0});
            db.upsert(serde_json::from_value(row).unwrap(), None)
                .unwrap();
        }
        let page = db.device_ui(id, None, 1).unwrap();
        let threads = page["threads"].as_array().unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0]["id"], "mine");
        let rev = page["rev"].as_i64();
        db.publish_decision_root("mine", 1, true, 2).unwrap();
        let next = db.device_ui(id, rev, 2).unwrap();
        assert!(next["threads"].is_null());
        assert_eq!(next["pending"][0]["root_session_id"], "mine");
        db.revoke(id, 3).unwrap();
        assert_eq!(db.device_ui(id, rev, 4), Err(DENIED));
    }
}
