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
fn bootstrap_requires_nonempty_secret_and_cannot_be_reused() {
    let db = Db::memory();
    let enroll = |token: &str, expected, now| {
        db.enroll(
            request(json!({"bootstrap_token":token,"device_name":"tablet"})),
            None,
            expected,
            now,
        )
    };
    assert_eq!(enroll("", Some(""), 1), Err(DENIED));
    assert_eq!(enroll("other", Some("setup"), 1), Err(DENIED));
    assert_eq!(enroll("setup", None, 1), Err(DENIED));
    assert!(enroll("setup", Some("setup"), 1).is_ok());
    assert_eq!(enroll("setup", Some("setup"), 99_999_999), Err(DENIED));
    assert!(serde_json::from_value::<enrollment::Enroll>(json!({"device_name":"only"})).is_err());
    assert!(
        serde_json::from_value::<enrollment::Enroll>(
            json!({"device_name":"x","challenge_id":"a_B-1234567890XY","nonce":"y","bootstrap_token":"z"})
        )
        .is_err()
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
fn only_full_hydration_unlocks_device_push() {
    let db = Db::memory();
    let device = db.mint("phone", 1).unwrap();
    let id = device["device_id"].as_str().unwrap();
    let batch = json!({"config_items":[config(15,json!("true"))]});
    let sender = hydrated_device(&db);
    push(&db, batch.clone(), &sender).unwrap();
    db.changes(1, id, 5).unwrap();
    assert_eq!(
        push(&db, batch.clone(), id),
        Err(Failure(409, "hydrate_required"))
    );
    let snapshot = db.changes(0, id, 6).unwrap();
    assert_eq!(snapshot["config_items"][0]["updated_by"], sender);
    assert_eq!(snapshot["rev"], 1);
    assert_eq!(push(&db, batch, id).unwrap()["rev"], 2);
    assert_eq!(
        db.changes(1, id, 8).unwrap()["config_items"][0]["updated_by"],
        device["device_id"]
    );
    let list = db.devices(id).unwrap();
    let current = list["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["current"] == true)
        .unwrap();
    assert_eq!(current["last_seen_ms"], 6);
    let other = db.mint("other", 7).unwrap();
    assert!(!db.active(other["device_id"].as_str().unwrap()).unwrap());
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
fn validates_entire_batch_before_writing() {
    let db = Db::memory();
    let id = &hydrated_device(&db);
    for bad in [json!("invalid"), json!(" ".repeat(65536) + "1")] {
        let batch = json!({"config_items":[config(1,json!("true")),config(2,bad)]});
        assert_eq!(push(&db, batch, id), Err(INVALID));
    }
    let mut missing = config(3, Value::Null);
    missing.as_object_mut().unwrap().remove("value_json");
    assert!(serde_json::from_value::<sync::Push>(json!({"config_items":[missing]})).is_err());
    let batch = json!({"config_items":vec![config(1,Value::Null);257]});
    assert_eq!(push(&db, batch, id), Err(INVALID));
    assert_eq!(db.rev().unwrap(), 0);
}

#[test]
fn title_priority_is_independent_of_timestamp_and_seq() {
    let db = Db::memory();
    let id = &hydrated_device(&db);
    let put = |title: &str, source: &str, time, seq| {
        let item = thread(title, source, time, seq);
        push(&db, json!({"threads":[item]}), id).unwrap();
        db.changes(0, id, 10).unwrap()["threads"][0].clone()
    };
    put("first", "seed", 5, 3);
    assert_eq!(put("auto", "auto", 4, 2)["title"], "auto");
    assert_eq!(put("second", "seed", 6, 5)["title"], "auto");
    assert_eq!(put("chosen", "manual", 7, 3)["last_seq"], 5);
    assert_eq!(put("late", "auto", 8, 8)["title"], "chosen");
    assert_eq!(put("late", "seed", 9, 1)["title_source"], "manual");
    let old = put("old", "manual", 6, 12);
    assert_eq!(old["title"], "chosen");
    assert_eq!(old["last_seq"], 12);
    assert_eq!(old["updated_at_ms"], 9);
    assert_eq!(put("tie", "manual", 9, 1)["title"], "tie");
    assert_eq!(put("last", "manual", 10, 1)["title"], "last");
    let revision = db.rev().unwrap();
    assert_eq!(put("ignored", "seed", 3, 1)["rev"], revision);
}

#[test]
fn fts_tracks_boundaries_renames_and_deletion() {
    let db = Db::memory();
    let id = &hydrated_device(&db);
    let content = format!("needle {} invisible", "🦀".repeat(1100));
    let item = thread("Café", "auto", 2, 1);
    db.upsert(serde_json::from_value(item).unwrap(), Some((content, true)))
        .unwrap();
    assert_eq!(
        db.search("cafe").unwrap()["items"][0]["session_id"],
        "session"
    );
    let length = db
        .rows(
            "SELECT length(cast(title||body AS blob)) AS size FROM thread_fts",
            vec![],
        )
        .unwrap();
    assert!(length[0]["size"].as_u64().unwrap() <= 4096);
    assert_eq!(db.search("invisible").unwrap()["items"], json!([]));
    for query in ["", "*\":^+(-)", "NEAR()", "{a} OR NOT", "👻"] {
        assert!(db.search(query).is_ok());
    }
    let mut renamed = thread("Next", "manual", 3, 2);
    renamed["archived"] = json!(true);
    push(&db, json!({"threads":[renamed]}), id).unwrap();
    assert_eq!(db.search("cafe").unwrap()["items"], json!([]));
    let hit = db.search("needle*\":()").unwrap();
    assert_eq!(hit["items"][0]["title"], "Next");
    assert_eq!(hit["items"][0]["archived"], true);
    assert_eq!(db.thread_count().unwrap(), 1);
    renamed["deleted"] = json!(true);
    push(&db, json!({"threads":[renamed]}), id).unwrap();
    assert_eq!(db.thread_count().unwrap(), 0);
    assert_eq!(db.search("needle").unwrap()["items"], json!([]));
    assert!(
        db.rows("SELECT * FROM thread_fts", vec![])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn session_snapshot_indexes_only_messages_and_preserves_desktop_context() {
    let db = Db::memory();
    let id = &hydrated_device(&db);
    db.0.execute_batch("CREATE TABLE kv(namespace TEXT,key TEXT,value TEXT); CREATE TABLE logs(stream TEXT,seq INTEGER,data TEXT);").unwrap();
    for (seq, kind, content) in [
        (1, "user_message", "first"),
        (2, "assistant_message", "last"),
        (3, "tool", "private"),
    ] {
        let event = json!({"kind":kind,"payload":{"content":content}});
        db.rows(
            "INSERT INTO logs VALUES('session:session',?,?)",
            vec![seq.into(), event.to_string().into()],
        )
        .unwrap();
    }
    let item = thread("Desktop", "manual", 2, 1);
    push(&db, json!({"threads":[item]}), id).unwrap();
    let update = db.snapshot("session", false, 3).unwrap();
    assert_eq!(update.body, "last\nfirst");
    assert_eq!(update.thread.last_seq, 3);
    db.upsert(update.thread, Some((update.body, update.has_meta)))
        .unwrap();
    assert_eq!(
        db.search("first").unwrap()["items"][0]["project_id"],
        "work"
    );
    assert_eq!(db.search("private").unwrap()["items"], json!([]));
    let update = db.snapshot("session", true, 4).unwrap();
    db.upsert(update.thread, Some((update.body, update.has_meta)))
        .unwrap();
    let item = db.changes(3, id, 5).unwrap();
    assert_eq!(item["threads"], json!([]));
    let deleted = db.changes(2, id, 5).unwrap();
    assert_eq!(deleted["threads"][0]["deleted"], true);
    assert_eq!(deleted["threads"][0]["title"], "Desktop");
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
fn starting_again_at_expiry_is_a_new_transition() {
    let db = Db::memory();
    assert!(db.set_active("two", true, 100_000).unwrap());
    assert!(db.set_active("two", true, 190_000).unwrap());
    assert_eq!(db.rev().unwrap(), 2);
}

#[test]
fn only_full_sync_requests_summary() {
    assert!(sync::full_sync(0));
    assert!(!sync::full_sync(1));
    assert!(!sync::full_sync(MAX_INT));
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
fn seed_fills_blank_index_title_and_survives_empty_completion_metadata() {
    let db = Db::memory();
    let id = &hydrated_device(&db);
    let blank = thread("", "seed", 1, 0);
    push(&db, json!({"threads":[blank]}), id).unwrap();
    for (title, now, has_meta) in [("Prompt", 2, false), ("", 3, true)] {
        let item = serde_json::from_value(thread(title, "seed", now, now)).unwrap();
        db.upsert(item, Some((String::new(), has_meta))).unwrap();
        assert_eq!(
            db.changes(0, id, now).unwrap()["threads"][0]["title"],
            "Prompt"
        );
    }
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

#[test]
fn decision_roots_track_revisions_page_and_delete() {
    let db = Db::memory();
    assert!(db.publish_decision_root("root-a", 5, true, 10).unwrap());
    assert!(!db.publish_decision_root("root-a", 4, false, 11).unwrap());
    assert!(!db.publish_decision_root("root-a", 5, true, 12).unwrap());
    assert!(db.publish_decision_root("root-a", 6, false, 13).unwrap());
    assert!(db.publish_decision_root("root-b", 1, true, 14).unwrap());
    for bad in ["", "../x", "a/b", "x\0"] {
        assert!(db.publish_decision_root(bad, 1, true, 15).is_err());
    }
    assert_decision_root_pages(&db);
    assert!(db.delete_decision_root("root-a").unwrap());
    assert!(!db.delete_decision_root("root-a").unwrap());
    let after = db.decision_roots_page("", None).unwrap();
    assert_eq!(after["roots"].as_array().unwrap().len(), 1);
}

fn assert_decision_root_pages(db: &Db) {
    let page = db.decision_roots_page("", Some(1)).unwrap();
    assert_eq!(page["roots"].as_array().unwrap().len(), 1);
    assert_eq!(page["roots"][0]["root_session_id"], "root-a");
    assert_eq!(page["roots"][0]["has_pending"], false);
    assert_eq!(page["next"], "root-a");
    let second = db.decision_roots_page("root-a", Some(1)).unwrap();
    assert_eq!(second["roots"][0]["root_session_id"], "root-b");
    assert_eq!(second["roots"][0]["has_pending"], true);
    assert!(second["next"].is_null());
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
fn session_snapshot_fills_missing_context_without_clobbering_synced_updates() {
    let tid = "thread-aaaabbbbccccddddeeeeffff00001111";
    let initial_model = json!({
        "provider_id": "anthropic",
        "model": "claude-sonnet"
    });
    let session_db = seed_session_do_db(tid, &initial_model);
    let account_db = Db::memory();

    let bare = serde_json::from_value(json!({
        "session_id": tid,
        "title": "Initial",
        "title_source": "seed",
        "kind": "thread",
        "runtime_id": "cloudflare",
        "created_at_ms": 100,
        "updated_at_ms": 100,
        "last_seq": 0
    }))
    .unwrap();
    account_db.upsert(bare, None).unwrap();

    let first_snap = session_db.snapshot(tid, false, 200).unwrap();
    account_db
        .upsert(first_snap.thread, Some((first_snap.body, first_snap.has_meta)))
        .unwrap();
    let filled = account_db.get_thread(tid).unwrap();
    assert_eq!(filled["thread"]["project_id"], "project-nacho");
    assert_eq!(
        serde_json::from_str::<Value>(filled["thread"]["model_json"].as_str().unwrap()).unwrap(),
        initial_model
    );

    let updated_model = json!({
        "provider_id": "anthropic",
        "model": "claude-opus"
    });
    let desktop_sync = serde_json::from_value(json!({
        "session_id": tid,
        "title": "Initial",
        "title_source": "seed",
        "kind": "thread",
        "runtime_id": "cloudflare",
        "project_id": "project-rebound",
        "model_json": updated_model.to_string(),
        "created_at_ms": 100,
        "updated_at_ms": 300,
        "last_seq": 1
    }))
    .unwrap();
    account_db.upsert(desktop_sync, None).unwrap();

    let later_snap = session_db.snapshot(tid, false, 400).unwrap();
    account_db
        .upsert(later_snap.thread, Some((later_snap.body, later_snap.has_meta)))
        .unwrap();
    let preserved = account_db.get_thread(tid).unwrap();
    assert_eq!(preserved["thread"]["project_id"], "project-rebound");
    assert_eq!(
        serde_json::from_str::<Value>(preserved["thread"]["model_json"].as_str().unwrap()).unwrap(),
        updated_model
    );
}
