pub const PAUSED: &str = "CREATE TABLE IF NOT EXISTS paused_for_update(session_id TEXT PRIMARY KEY,root_id TEXT NOT NULL,update_id TEXT NOT NULL,kind TEXT NOT NULL,harness_id TEXT,paused_at_ms INTEGER NOT NULL)";
pub const ACTIVE: &str = "CREATE TABLE IF NOT EXISTS active_turns(session_id TEXT PRIMARY KEY,root_id TEXT NOT NULL,harness_id TEXT,last_seen_ms INTEGER NOT NULL)";
pub const RECORD: &str = "INSERT OR REPLACE INTO active_turns VALUES(?,?,NULLIF(?,''),?)";
pub const FINISH: &str = "DELETE FROM active_turns WHERE session_id=?";
pub const QUEUE: &str = "INSERT OR REPLACE INTO paused_for_update(session_id,root_id,update_id,kind,harness_id,paused_at_ms) VALUES(?,?,?,?,NULLIF(?,''),?)";
pub const LIST: &str = "SELECT session_id,root_id,kind,update_id FROM paused_for_update WHERE update_id=? ORDER BY paused_at_ms ASC";
pub const UNQUEUE: &str = "DELETE FROM paused_for_update WHERE session_id=? AND update_id=?";
pub const INTENTS: &str = "CREATE TABLE IF NOT EXISTS pending_turn_intents(session_id TEXT PRIMARY KEY,method TEXT NOT NULL,payload TEXT NOT NULL,kind TEXT NOT NULL,turn_id INTEGER NOT NULL,update_id TEXT NOT NULL DEFAULT '',resumed_id TEXT NOT NULL DEFAULT '')";
pub const PERSIST: &str = "INSERT INTO pending_turn_intents(session_id,method,payload,kind,turn_id)
    VALUES(?,?,?,?,?)
    ON CONFLICT(session_id) DO UPDATE SET method=excluded.method,payload=excluded.payload,
        kind=excluded.kind,turn_id=excluded.turn_id,resumed_id=''
    WHERE pending_turn_intents.update_id=''";
pub const CLEAR: &str = "DELETE FROM pending_turn_intents WHERE session_id=?";
pub const PAUSE: &str = "UPDATE pending_turn_intents SET method='resume',kind='paused_mid_turn',payload=? WHERE session_id=?";

pub fn check_persisted(written: usize) -> Result<(), nacho_kernel::KernelError> {
    if written == 0 {
        return Err(nacho_kernel::KernelError::plugin(
            "turn_busy",
            "Thread already has a pending turn",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::updates::{DurableUpdateState, UpdatePhase, UpdateTarget};
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};

    fn database() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        for schema in [ACTIVE, PAUSED, INTENTS] {
            db.execute(schema, []).unwrap();
        }
        db
    }
    fn pending(db: &Connection, id: &str) -> Vec<String> {
        db.prepare(LIST)
            .unwrap()
            .query_map([id], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
    #[test]
    fn heartbeat_replaces_and_finish_removes_the_durable_record() {
        let db = database();
        for now in [100, 101] {
            db.execute(RECORD, params!["s", "root", "codex", now])
                .unwrap();
        }
        let row: (i64, String) = db
            .query_row(
                "SELECT last_seen_ms,harness_id FROM active_turns",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, (101, "codex".into()));
        assert_eq!(db.execute(FINISH, ["s"]).unwrap(), 1);
    }
    #[test]
    fn restart_replaces_stale_intents_but_preserves_update_queues() {
        for method in ["resume", "run_turn"] {
            for kind in ["queued_turn", "queued_launch", "paused_mid_turn"] {
                let db = database();
                db.execute(PERSIST, params!["s", "run_turn", "old", kind, 1])
                    .unwrap();
                let persist = || {
                    let written = db
                        .execute(PERSIST, params!["s", method, "new", "queued_turn", 2])
                        .unwrap();
                    check_persisted(written)
                };
                let stored = || -> (String, String, String, i64, String, String) {
                    db.query_row(
                        "SELECT method,payload,kind,turn_id,update_id,resumed_id FROM pending_turn_intents",
                        [],
                        |row| row.try_into(),
                    )
                    .unwrap()
                };
                db.execute("UPDATE pending_turn_intents SET update_id='u'", [])
                    .unwrap();
                let queued = stored();
                assert!(matches!(
                    persist(),
                    Err(nacho_kernel::KernelError::Plugin { code, .. }) if code == "turn_busy"
                ));
                assert_eq!(stored(), queued);

                db.execute(
                    "UPDATE pending_turn_intents SET resumed_id=update_id,update_id=''",
                    [],
                )
                .unwrap();
                persist().unwrap();
                assert_eq!(
                    json!(stored()),
                    json!([method, "new", "queued_turn", 2, "", ""])
                );
            }
        }
    }
    #[test]
    fn manual_stop_removes_both_intents_and_old_acks_are_fenced() {
        let db = database();
        db.execute(PERSIST, params!["s", "run_turn", "{}", "queued_turn", 0])
            .unwrap();
        db.execute(QUEUE, params!["s", "root", "new", "queued_turn", "", 1])
            .unwrap();
        assert_eq!(db.execute(UNQUEUE, ["s", "old"]).unwrap(), 0);
        assert_eq!(db.execute(CLEAR, ["s"]).unwrap(), 1);
        assert_eq!(db.execute(UNQUEUE, ["s", "new"]).unwrap(), 1);
        assert!(pending(&db, "new").is_empty());
    }
    #[test]
    fn replay_paused_and_queued_turns_in_order_after_restart() {
        let db = database();
        let mut a = DurableUpdateState::new(UpdateTarget::Worker, 100, 1, "one".into());
        let id = a.update_id.clone();
        for (sid, kind, at) in [
            ("child", "queued_launch", 120),
            ("root", "paused_mid_turn", 100),
        ] {
            db.execute(QUEUE, params![sid, "root", id, kind, "", at])
                .unwrap();
            db.execute(
                PERSIST,
                params![
                    sid,
                    "run_turn",
                    json!({"session_id":sid,"prompt":"hello"}).to_string(),
                    kind,
                    0
                ],
            )
            .unwrap();
        }
        db.execute(PAUSE, params![r#"{"session_id":"root"}"#, "root"])
            .unwrap();
        for phase in [
            UpdatePhase::Pausing,
            UpdatePhase::Updating,
            UpdatePhase::Resuming,
        ] {
            a.phase = phase;
            let restored: DurableUpdateState = serde_json::from_value(json!(a)).unwrap();
            assert!(restored.recover(125, "one", None, false));
            assert_eq!(pending(&db, &id), ["root", "child"]);
        }
        for sid in pending(&db, &id) {
            let (method, payload): (String, String) = db
                .query_row(
                    "SELECT method,payload FROM pending_turn_intents WHERE session_id=?",
                    [&sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let request: Value = serde_json::from_str(&payload).unwrap();
            let start =
                crate::approval_resume::restart_method(&json!({"method":method,"turn_id":0}), 0);
            if sid == "child" {
                assert_eq!(start, "run_turn");
                assert_eq!(request["prompt"], "hello");
            } else {
                assert_eq!(start, "resume");
            }
            assert_eq!(db.execute(UNQUEUE, [&sid, &id]).unwrap(), 1);
        }
        assert!(pending(&db, &id).is_empty());
    }
}
