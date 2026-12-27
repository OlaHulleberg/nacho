use super::*;
use rusqlite::{Connection, params_from_iter};

impl Database for Connection {
    fn query(&self, sql: &str, args: &[&str]) -> Result<Vec<String>> {
        let mut stmt = self.prepare(sql).map_err(err)?;
        if stmt.column_count() == 0 {
            stmt.execute(params_from_iter(args)).map_err(err)?;
            return Ok(vec![]);
        }
        stmt.query_map(params_from_iter(args), |r| r.get(0))
            .map_err(err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(err)
    }
    fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let tx = self.unchecked_transaction().map_err(err)?;
        let v = f()?;
        tx.commit().map_err(err)?;
        Ok(v)
    }
    fn now(&self) -> u64 {
        123
    }
}
fn setup() -> Result<Connection> {
    let db = Connection::open_in_memory().map_err(err)?;
    db.execute_batch("CREATE TABLE kv(namespace TEXT,key TEXT,value TEXT,PRIMARY KEY(namespace,key));INSERT INTO kv VALUES('vfs:s','log','\"old\"')").map_err(err)?;
    Ok(db)
}
fn remote(epoch: u64, head_seq: u64) -> WorkspaceInfo {
    WorkspaceInfo {
        epoch,
        head_seq,
        boot_id: "boot".into(),
        dirty_count: 0,
    }
}
fn owner(info: &WorkspaceInfo) -> Owner<'_> {
    Owner {
        instance: "vm",
        kind: "container",
        info,
    }
}
fn commit(seq: u64, value: Option<&str>) -> WorkspaceCommit {
    WorkspaceCommit {
        epoch: 2,
        seq,
        parent_seq: seq - 1,
        id: seq.to_string(),
        actor: "test".into(),
        reason: "exec".into(),
        created_at_ms: 1,
        changes: vec![WorkspaceChange {
            path: "log".into(),
            entry: value.map(|s| ManifestEntry {
                kind: EntryKind::File,
                mode: 420,
                size: s.len() as u64,
                hash: hash(s.as_bytes()),
                chunks: vec![],
            }),
        }],
    }
}
#[test]
fn handoff_freezes_and_wake_does_not_seed() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    assert_eq!(b.ensure_state()?.epoch, 1);
    let m = b
        .attach_owner(owner(&remote(0, 0)))?
        .ok_or("missing seed")?;
    assert_eq!(m.epoch, 2);
    assert_eq!(b.blob(&m.entries["log"].hash)?, b"old");
    assert!(b.attach_owner(owner(&remote(2, 0)))?.is_none());
    let info = remote(2, 0);
    let mut replacement = owner(&info);
    replacement.instance = "new";
    assert_eq!(b.attach_owner(replacement)?.ok_or("missing")?.epoch, 3);
    assert!(b.apply_commit(&commit(1, None), &Blobs::new()).is_err());
    Ok(())
}
#[test]
fn behind_and_reordered_journal_drains_in_order() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    b.attach_owner(owner(&remote(0, 0)))?;
    b.attach_owner(owner(&remote(2, 2)))?;
    let blobs = Blobs::from([(hash(b"new"), b"new".to_vec())]);
    b.apply_commit(&commit(2, Some("new")), &blobs)?;
    assert_eq!(b.status()?.mirror_seq, 0);
    b.apply_commit(&commit(1, None), &Blobs::new())?;
    assert_eq!(b.status()?.mirror_seq, 2);
    assert_eq!(db.query("SELECT value FROM kv", &[])?, ["\"new\""]);
    assert_eq!(
        db.query("SELECT commit_id FROM workspace_commits ORDER BY seq", &[])?,
        ["1", "2"]
    );
    b.apply_commit(&commit(3, None), &Blobs::new())?;
    assert!(db.query("SELECT value FROM kv", &[])?.is_empty());
    Ok(())
}
#[test]
fn rollback_on_failed_mirror() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    b.attach_owner(owner(&remote(0, 0)))?;
    assert!(
        b.apply_commit(&commit(1, Some("missing")), &Blobs::new())
            .is_err()
    );
    assert!(
        db.query("SELECT commit_id FROM workspace_commits", &[])?
            .is_empty()
    );
    assert_eq!(b.status()?.head_seq, 0);
    assert_eq!(db.query("SELECT value FROM kv", &[])?, ["\"old\""]);
    Ok(())
}

#[test]
fn disk_adoption_does_not_clear_vfs_until_replay_succeeds() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    b.ensure_state()?;
    b.adopt(owner(&remote(2, 1)))?;
    assert!(
        b.apply_commit(&commit(1, Some("bad")), &Blobs::new())
            .is_err()
    );
    assert_eq!(db.query("SELECT value FROM kv", &[])?, ["\"old\""]);
    b.apply_commit(&commit(1, None), &Blobs::new())?;
    assert!(db.query("SELECT value FROM kv", &[])?.is_empty());
    Ok(())
}

#[test]
fn subsequent_isolate_edits_fence_the_former_owner() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    b.attach_owner(owner(&remote(0, 0)))?;
    b.reclaim_isolate()?;
    db.query(
        "UPDATE kv SET value=? WHERE key='log'",
        &[&encode(&"edited")?],
    )?;
    assert!(b.apply_commit(&commit(1, None), &Blobs::new()).is_err());
    let seed = b.attach_owner(owner(&remote(2, 0)))?.ok_or("missing")?;
    assert_eq!(seed.epoch, 4);
    assert_eq!(b.blob(&seed.entries["log"].hash)?, b"edited");
    Ok(())
}

#[test]
fn reclaim_isolate_blocks_while_unmirrored_commits_pending() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    b.attach_owner(owner(&remote(0, 0)))?;
    b.attach_owner(owner(&remote(2, 1)))?;
    assert!(b.can_reclaim_isolate().is_err());
    assert!(b.reclaim_isolate().is_err());
    assert_eq!(b.status()?.owner_kind, "container");
    assert_eq!(b.status()?.epoch, 2);
    b.apply_commit(&commit(1, Some("synced")), &Blobs::from([(hash(b"synced"), b"synced".to_vec())]))?;
    b.can_reclaim_isolate()?;
    b.reclaim_isolate()?;
    let st = b.status()?;
    assert_eq!(st.owner_kind, "isolate");
    assert_eq!(st.epoch, 3);
    assert_eq!(st.head_seq, 0);
    assert_eq!(st.mirror_seq, 0);
    Ok(())
}

#[test]
fn fencing_error_classification_matches_owner_and_epoch_errors() {
    assert!(is_fencing_error("owner fenced"));
    assert!(is_fencing_error("stale boat"));
    assert!(is_fencing_error("boat owner mismatch"));
    assert!(is_fencing_error("stale_epoch"));
    assert!(is_fencing_error("rpc failed: stale_epoch"));
    assert!(is_fencing_error("journal fork"));
    assert!(!is_fencing_error("r2 timeout"));
}
