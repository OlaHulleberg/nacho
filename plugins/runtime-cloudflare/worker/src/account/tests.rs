#![cfg(not(target_arch = "wasm32"))]

use super::*;
use serde_json::json;

impl Db {
    pub(super) fn memory() -> Self {
        let db = Db(rusqlite::Connection::open_in_memory().unwrap());
        db.initialize().unwrap();
        db
    }
    pub fn rows(&self, sql: &str, params: Vec<Value>) -> Result<Vec<Value>> {
        use rusqlite::{params_from_iter, types::Value as Bound};
        let values = params.into_iter().map(|p| match p {
            Value::Null => Bound::Null,
            Value::Number(n) => Bound::Integer(n.as_i64().unwrap()),
            Value::String(s) => Bound::Text(s),
            _ => panic!("unsupported binding"),
        });
        let mut stmt = self.0.prepare(sql).unwrap();
        let names: Vec<_> = stmt.column_names().map(str::to_owned).collect();
        let rows = stmt
            .query_map(params_from_iter(values), |row| {
                let mut item = serde_json::json!({});
                for (index, name) in names.iter().enumerate() {
                    item[name] = match row.get::<_, Bound>(index)? {
                        Bound::Null => Value::Null,
                        Bound::Integer(n) => n.into(),
                        Bound::Text(s) => s.into(),
                        _ => panic!("unexpected column"),
                    };
                }
                Ok(item)
            })
            .unwrap();
        Ok(rows.map(|row| row.unwrap()).collect())
    }
}

fn request(body: Value) -> enrollment::Enroll {
    serde_json::from_value(body).unwrap()
}

fn config(updated: i64, value: Value) -> Value {
    json!({"collection":"projects","item_key":"current","updated_at_ms":updated,"value_json":value,"updated_by":"spoof"})
}

fn thread(title: &str, source: &str, time: i64, seq: i64) -> Value {
    json!({"session_id":"session","title":title,"title_source":source,"runtime_id":"cloudflare",
        "created_at_ms":1,"updated_at_ms":time,"last_seq":seq,"project_id":"work","model_json":"{}"})
}

fn push(db: &Db, body: Value, device: &str) -> Result<Value> {
    db.push(serde_json::from_value(body).unwrap(), device)
}

#[test]
fn r2_validates_path_expiration_and_single_use() {
    let db = Db::memory();
    db.initialize().unwrap();
    let id = "a_B-1234567890XY";
    let input =
        |id: &str| request(json!({"challenge_id":id,"nonce":"private","device_name":"laptop"}));
    assert_eq!(
        input(id).challenge_key().unwrap().unwrap(),
        format!("nacho/enroll/{id}")
    );
    for bad in [
        "tooshort",
        "../unsafe-abcdefghij",
        "ab%2fdefghijklmn",
        "aécdefghijklmnop",
        &"a".repeat(129),
    ] {
        assert_eq!(input(bad).challenge_key(), Err(INVALID));
    }
    let proof = |nonce: &str, expires| {
        Some(enrollment::Challenge {
            nonce_sha256: devices::hash(nonce),
            expires_at_ms: expires,
        })
    };
    assert_eq!(db.enroll(input(id), None, None, 1), Err(DENIED));
    assert_eq!(db.enroll(input(id), proof("bad", 2), None, 1), Err(DENIED));
    assert_eq!(
        db.enroll(input(id), proof("private", 1), None, 1),
        Err(DENIED)
    );
    let device = db.enroll(input(id), proof("private", 2), None, 1).unwrap();
    assert!(device["device_id"].as_str().unwrap().starts_with("dev_"));
    assert_eq!(device["device_id"].as_str().unwrap().len(), 20);
    assert_eq!(
        db.enroll(input(id), proof("private", 2), None, 1),
        Err(DENIED)
    );
    db.prune(2).unwrap();
    assert!(
        db.rows("SELECT * FROM used_nonces", vec![])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn device_auth_throttle_and_revoke() {
    let db = Db::memory();
    let result = db.mint("phone", 1).unwrap();
    let id = result["device_id"].as_str().unwrap();
    let token = result["device_token"].as_str().unwrap();
    assert!(token.starts_with("ndev_"));
    assert_eq!(token.len(), 69);
    assert_eq!(
        db.verify("ndev_invalid", 99).unwrap(),
        json!({"valid":false})
    );
    assert_eq!(
        db.verify(token, 60_000).unwrap(),
        json!({"device_id":id,"valid":true,"hydrated":false})
    );
    let list = db.devices(id).unwrap();
    assert_eq!(list["devices"][0]["last_seen_ms"], 1);
    assert_eq!(list["devices"][0]["current"], true);
    assert!(!list.to_string().contains("token"));
    assert!(
        !db.rows("SELECT * FROM devices", vec![]).unwrap()[0]
            .to_string()
            .contains(token)
    );
    db.verify(token, 60_001).unwrap();
    db.revoke(id, 60_002).unwrap();
    assert_eq!(db.verify(token, 60_003).unwrap(), json!({"valid":false}));
    assert_eq!(db.active(id), Err(DENIED));
    let list = db.devices(id).unwrap();
    assert_eq!(list["devices"][0]["last_seen_ms"], 60_001);
    assert_eq!(list["devices"][0]["revoked_at_ms"], 60_002);
}

fn hydrated_device(db: &Db) -> String {
    let device = db.mint("desktop", 1).unwrap();
    let id = device["device_id"].as_str().unwrap();
    db.changes(0, id, 1).unwrap();
    id.to_owned()
}

#[test]
fn delta_uses_one_ordered_clock_and_retains_tombstones() {
    let db = Db::memory();
    let id = &hydrated_device(&db);
    let initial =
        json!({"config_items":[config(5,json!("{}"))],"threads":[thread("Seed","seed",5,1)]});
    assert_eq!(
        push(&db, initial, id).unwrap(),
        json!({"rev":2,"applied_config":1,"applied_threads":1})
    );
    let mut other = config(1, json!("42"));
    other["item_key"] = json!("other");
    let items = json!({"config_items":[config(4,Value::Null),other,config(5,Value::Null)]});
    assert_eq!(push(&db, items, id).unwrap()["applied_config"], 2);
    let changes = db.changes(2, id, 10).unwrap();
    assert_eq!(changes["threads"], json!([]));
    assert_eq!(changes["config_items"][0]["rev"], 3);
    assert_eq!(changes["config_items"][1]["rev"], 4);
    assert!(changes["config_items"][1]["value_json"].is_null());
    let stale = json!({"config_items":[config(4,json!("{}"))]});
    assert_eq!(push(&db, stale, id).unwrap()["rev"], 4);
    assert_eq!(db.changes(4, id, 11).unwrap()["config_items"], json!([]));
}

#[test]
fn live_session_transitions_and_heartbeats_have_distinct_revision_semantics() {
    let db = Db::memory();
    let id = &hydrated_device(&db);
    db.initialize().unwrap();
    assert_eq!(db.changes(0, id, 0).unwrap()["active_sessions"], json!([]));
    assert!(!db.set_active("one", false, 1).unwrap());
    assert!(db.set_active("one", true, 2).unwrap());
    assert!(!db.set_active("one", true, 3).unwrap());
    assert_eq!(db.rev().unwrap(), 1);
    assert!(db.set_active("two", true, 4).unwrap());
    db.renew_active("one", 30_000).unwrap();
    db.renew_active("unknown", 30_000).unwrap();
    assert_eq!(db.rev().unwrap(), 2);
    assert_eq!(db.active_sessions(90_003).unwrap(), ["one", "two"]);
    assert_eq!(
        db.changes(2, id, 90_004).unwrap()["active_sessions"],
        json!(["one"])
    );
    db.renew_active("two", 90_005).unwrap();
    assert!(!db.set_active("two", false, 90_006).unwrap());
    assert!(db.set_active("one", false, 90_007).unwrap());
    assert!(!db.set_active("one", false, 90_008).unwrap());
    db.renew_active("one", 90_009).unwrap();
    assert!(db.active_sessions(90_010).unwrap().is_empty());
    assert_eq!(db.rev().unwrap(), 3);
}

#[test]
fn publication_seeds_only_missing_titles() {
    let mut update: index::Update = serde_json::from_value(json!({
        "thread":thread("", "seed", 1, 2), "body":"", "has_meta":false
    }))
    .unwrap();
    assert_eq!(update.running, None);
    for title in ["First", "Second"] {
        update.prepare(index::Publication {
            deleted: false,
            running: Some(true),
            fallback_title: Some(title.into()),
            ..Default::default()
        });
        assert_eq!(update.thread.title, "First");
        assert_eq!(update.running, Some(true));
    }
}

#[test]
fn cloud_ui_and_sessions_share_the_account_document_without_a_desktop() {
    let db = Db::memory();
    assert_eq!(db.agents_md(json!({}), 1).unwrap()["value"], Value::Null);
    let text = "# Global\n- Run tests";
    let saved = db.agents_md(json!({"value":text}), 2).unwrap();
    assert_eq!(saved["rev"], 1);
    assert_eq!(db.agents_md(json!({}), 3).unwrap()["value"], text);
    let changes = db.changes(0, "reader", 3).unwrap();
    let row = &changes["config_items"][0];
    assert_eq!(row["collection"], "agents_md");
    assert_eq!(row["item_key"], "document");
    assert_eq!(row["value_json"], json!(text).to_string());
    assert_eq!(db.agents_md(json!({"value":""}), 4).unwrap()["rev"], 2);
    assert_eq!(db.agents_md(json!({}), 5).unwrap()["value"], "");
}

#[test]
fn cloud_agents_md_edit_wins_over_a_fast_desktop_clock() {
    let db = Db::memory();
    let id = hydrated_device(&db);
    let item = json!({
        "collection":"agents_md","item_key":"document",
        "value_json":json!("desktop").to_string(),"updated_at_ms":200
    });
    let pushed = push(&db, json!({"config_items":[item]}), &id).unwrap();
    let rev = pushed["rev"].as_i64().unwrap();
    let saved = db.agents_md(json!({"value":"cloud"}), 100).unwrap();
    assert_eq!(saved["rev"], rev + 1);
    assert_eq!(db.agents_md(json!({}), 100).unwrap()["value"], "cloud");
    let changes = db.changes(rev, &id, 100).unwrap();
    let row = &changes["config_items"][0];
    assert_eq!(row["value_json"], json!("cloud").to_string());
    assert_eq!(row["updated_at_ms"], 200);
    assert_eq!(row["rev"], rev + 1);
}

#[test]
fn cloud_agents_md_reports_oversized_encoded_documents() {
    let db = Db::memory();
    let input = json!({"value":"x".repeat(65_535)});
    assert_eq!(db.agents_md(input, 1), Err(Failure(413, "payload_too_large")));
    assert_eq!(db.rev().unwrap(), 0);
}

#[test]
fn provider_config_returns_only_live_provider_rows() {
    let db = Db::memory();
    db.initialize().unwrap();
    db.set_rev(9).unwrap();
    for (collection, key, value) in [
        ("providers", "active", json!(r#"{"provider_id":"openai","model":"gpt-4.1"}"#)),
        ("providers", "cfg:openai", json!(r#"{"api_key":"sk-live","connected":true}"#)),
        ("providers", "acct:openai:work", json!(r#"{"api_key":"sk-work","connected":true}"#)),
        ("providers", "cfg:gone", Value::Null),
        ("providers", "other", json!(r#"{"api_key":"ignored"}"#)),
        ("github", "config", json!(r#"{"token":"ignored"}"#)),
    ] {
        db.rows(
            "INSERT INTO config_items(collection,item_key,value_json,updated_at_ms,updated_by,rev) VALUES(?,?,?,?,?,?)",
            vec![collection.into(), key.into(), value, 1.into(), "dev".into(), 1.into()],
        )
        .unwrap();
    }
    let result = db.provider_config().unwrap();
    assert_eq!(result["rev"], 9);
    let entries = result["entries"].as_object().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries["active"]["provider_id"], "openai");
    assert_eq!(entries["cfg:openai"]["api_key"], "sk-live");
    assert_eq!(entries["acct:openai:work"]["api_key"], "sk-work");
    assert!(!entries.contains_key("cfg:gone"));
    assert!(!entries.contains_key("other"));
}

fn seed_session_do_db(tid: &str, model: &Value) -> Db {
    let session_db = Db(rusqlite::Connection::open_in_memory().unwrap());
    session_db
        .0
        .execute_batch(
            "CREATE TABLE kv (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (namespace, key));
             CREATE TABLE logs (stream TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (stream, seq));",
        )
        .unwrap();
    let rows = [
        (
            "sessions",
            json!({
                "id": tid,
                "title": "Fix Boat Open PR flow",
                "title_source": "seed",
                "kind": "thread",
                "archived": false,
                "created_at_ms": 100,
                "updated_at_ms": 100
            })
            .to_string(),
        ),
        ("project_sessions", json!("project-nacho").to_string()),
        ("thread_model", model.to_string()),
    ];
    for (namespace, value) in rows {
        session_db
            .0
            .execute(
                "INSERT INTO kv(namespace, key, value) VALUES(?, ?, ?)",
                rusqlite::params![namespace, tid, value],
            )
            .unwrap();
    }
    session_db
}

#[test]
fn session_snapshot_includes_project_and_thread_model_and_list_threads_reads_live_state() {
    let tid = "thread-11112222333344445555666677778888";
    let model = json!({
        "provider_id": "acp_opencode",
        "model": "deepseek-v4",
        "reasoning_effort": "high"
    });
    let update = seed_session_do_db(tid, &model).snapshot(tid, false, 500).unwrap();
    assert_eq!(update.thread.project_id.as_deref(), Some("project-nacho"));
    assert_eq!(
        serde_json::from_str::<Value>(update.thread.model_json.as_deref().unwrap()).unwrap(),
        model
    );

    let account_db = Db::memory();
    account_db
        .upsert(update.thread, Some((update.body, update.has_meta)))
        .unwrap();
    account_db.set_active(tid, true, 500).unwrap();

    let sub = serde_json::from_value(json!({
        "session_id": "sub-abc-1",
        "title": "Child helper",
        "title_source": "seed",
        "kind": "subagent",
        "parent_session_id": tid,
        "runtime_id": "cloudflare",
        "created_at_ms": 501,
        "updated_at_ms": 501,
        "last_seq": 1
    }))
    .unwrap();
    account_db.upsert(sub, Some((String::new(), true))).unwrap();

    let fetched = account_db.get_thread(tid).unwrap();
    assert_eq!(fetched["thread"]["project_id"], "project-nacho");
    assert_eq!(
        serde_json::from_str::<Value>(fetched["thread"]["model_json"].as_str().unwrap()).unwrap(),
        model
    );

    let top_only = account_db.list_threads(None, 50, false, 600).unwrap();
    let items = top_only["threads"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["session"]["id"], tid);
    assert_eq!(items[0]["running"], true);
    assert_eq!(account_db.list_threads(None, 50, true, 600).unwrap()["threads"].as_array().unwrap().len(), 2);
    assert_eq!(account_db.list_threads(Some("boat"), 50, true, 600).unwrap()["threads"].as_array().unwrap().len(), 1);
}

#[test]
fn session_storage_reads_the_synced_document_from_the_account() {
    use nacho_contracts::storage::KvGetRes;

    let db = Db::memory();
    db.agents_md(json!({"value":"# Shared"}), 1).unwrap();
    let response = db.agents_md(json!({}), 2).unwrap();
    let read: KvGetRes = serde_json::from_value(response).unwrap();
    assert_eq!(read.value, Some(json!("# Shared")));
}

#[test]
fn challenge_issuance_requires_safe_keys_and_lowercase_sha256() {
    use enrollment::IssueChallenge;
    let id = "aB0_-".repeat(4);
    let digest = "a0".repeat(32);
    let mut input = IssueChallenge {
        challenge_id: id.clone(),
        nonce_sha256: digest.clone(),
    };
    assert_eq!(input.validate(), Ok(format!("nacho/enroll/{id}")));
    assert_eq!(enrollment::CHALLENGE_TTL_MS, 300_000);
    for bad in [
        digest.to_uppercase(),
        "0".repeat(63),
        "0".repeat(65),
        "g".repeat(64),
    ] {
        input.nonce_sha256 = bad;
        assert_eq!(input.validate(), Err(INVALID));
    }
    input.nonce_sha256 = digest.clone();
    for bad in [
        format!("{id}!"),
        format!("../{id}"),
        "a".repeat(15),
        "a".repeat(129),
    ] {
        input.challenge_id = bad;
        assert_eq!(input.validate(), Err(INVALID));
    }
    let extra = json!({"challenge_id":id,"nonce_sha256":digest,"expires_at_ms":1});
    assert!(serde_json::from_value::<IssueChallenge>(extra).is_err());
}
