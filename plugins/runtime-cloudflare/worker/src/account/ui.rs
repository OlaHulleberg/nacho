use super::{DENIED, Db, INVALID, Result, flag, valid_key};
use nacho_contracts::providers::ResolveModelReq;
use serde_json::{Value, json};

#[derive(serde::Deserialize)]
pub(super) struct ModelChange {
    device_id: String,
    session_id: String,
    model: ResolveModelReq,
}

impl Db {
    pub(super) fn device_model(&self, change: ModelChange, now: i64) -> Result<Value> {
        self.active(&change.device_id)?;
        let mut model = change.model;
        if !model.provider_id.as_deref().is_some_and(valid_key)
            || !model.model.as_deref().is_some_and(valid_key)
            || !valid_key(&change.session_id)
        {
            return Err(INVALID);
        }
        model.account_id = None;
        model.permission_mode = None;
        let encoded = serde_json::to_string(&model).map_err(|_| INVALID)?;
        if encoded.len() > 4096 {
            return Err(INVALID);
        }
        let rev = self.rev()? + 1;
        let updated = self.rows(
            "UPDATE threads SET model_json=?,updated_at_ms=max(updated_at_ms,?),rev=?
             WHERE session_id=? AND deleted=0 AND runtime_id='cloudflare'
             AND (kind='fork' OR (kind='thread' AND (parent_session_id IS NULL OR forked_from_seq IS NOT NULL)))
             RETURNING session_id",
            vec![encoded.as_str().into(), now.into(), rev.into(), change.session_id.as_str().into()],
        )?;
        if updated.is_empty() {
            return Err(DENIED);
        }
        self.set_rev(rev)?;
        Ok(json!({"session_id":change.session_id,"rev":rev,"model_json":encoded}))
    }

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
            if let Some(after) = since {
                state["providers_changed"] = json!(!self.rows(
                    "SELECT rev FROM config_items WHERE collection='providers' AND rev>? LIMIT 1",
                    vec![after.into()],
                )?.is_empty());
            }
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

    #[test]
    fn session_storage_reads_the_synced_document_from_the_account() {
        use crate::storage_overlay::{AGENTS_MD_PATH, account_path};
        use nacho_contracts::storage::{KvGetReq, KvGetRes};

        let db = Db::memory();
        let req = KvGetReq { namespace: "agents_md".into(), key: "document".into() };
        let path = account_path(&req.namespace, &req.key).unwrap();
        assert_eq!(path, AGENTS_MD_PATH);
        assert_eq!(account_path("agents_md", "other"), None);
        db.agents_md(json!({"value":"# Shared"}), 1).unwrap();
        let response = db.agents_md(json!({}), 2).unwrap();
        let read: KvGetRes = serde_json::from_value(response).unwrap();
        assert_eq!(read.value, Some(json!("# Shared")));
    }

    fn fixture() -> (Db, String) {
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
        (db, id.to_owned())
    }

    #[test]
    fn device_model_mutates_only_the_existing_cloud_root_and_advances_sync() {
        let (db, owner) = fixture();
        let input = |id: &str| {
            serde_json::from_value(json!({
                "device_id":owner,"session_id":id,"model":{"provider_id":"provider","model":"model",
                "account_id":"ignore","extra":"ignore"}
            }))
            .unwrap()
        };
        let rev = db.rev().unwrap();
        for id in ["local", "gone", "unknown"] {
            assert_eq!(db.device_model(input(id), 2), Err(DENIED));
        }
        assert_eq!(db.rev().unwrap(), rev);
        let result = db.device_model(input("mine"), 3).unwrap();
        assert_eq!(result["rev"], rev + 1);
        let peer = db.mint("peer", 3).unwrap();
        let state = db
            .device_ui(peer["device_id"].as_str().unwrap(), Some(rev), 4)
            .unwrap();
        let model: Value =
            serde_json::from_str(state["threads"][0]["model_json"].as_str().unwrap()).unwrap();
        assert_eq!(model, json!({"provider_id":"provider","model":"model"}));
        assert_eq!(state["providers_changed"], false);
        db.revoke(&owner, 5).unwrap();
        assert_eq!(db.device_model(input("mine"), 6), Err(DENIED));
    }

    #[test]
    fn only_exact_live_cloud_roots_can_supply_missing_session_metadata() {
        use crate::device_ui::account_meta;
        let (db, _) = fixture();
        let row = |id: &str| db.get_thread(id).unwrap()["thread"].clone();
        let mut live = row("mine");
        let meta = account_meta("mine", live.clone()).unwrap();
        assert_eq!(meta.id, "mine");
        assert_eq!(meta.title, "Thread");
        assert!(account_meta("other", live.clone()).is_err());
        for id in ["local", "gone", "unknown"] {
            assert!(account_meta(id, row(id)).is_err());
        }
        live["parent_session_id"] = json!("parent");
        assert!(account_meta("mine", live).is_err());
    }

    #[test]
    fn device_index_checks_revocation_even_when_up_to_date() {
        let (db, owner) = fixture();
        let id = owner.as_str();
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
