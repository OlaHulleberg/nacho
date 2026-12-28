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
impl Broker<'_, Connection> {
    fn attach_owner(&self, o: Owner<'_>) -> Result<Option<Manifest>> {
        let Owner {
            kind,
            instance,
            info,
        } = o;
        let seed = self.reserve(o)?;
        if let Some(m) = &seed {
            let attached = WorkspaceInfo {
                epoch: m.epoch,
                head_seq: m.seq,
                ..info.clone()
            };
            self.activate(Owner {
                kind,
                instance,
                info: &attached,
            })?;
        }
        Ok(seed)
    }
}
fn setup() -> Result<Connection> {
    let db = Connection::open_in_memory().map_err(err)?;
    let b = Broker { db: &db, id: "s" };
    b.ensure_state()?;
    b.write("log", "old")?;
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
    assert_eq!(b.blob(&b.lookup("log")?.ok_or("log")?.hash)?, b"new");
    assert_eq!(
        db.query("SELECT commit_id FROM workspace_commits ORDER BY seq", &[])?,
        ["1", "2"]
    );
    b.apply_commit(&commit(3, None), &Blobs::new())?;
    assert!(b.lookup("log")?.is_none());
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
    assert_eq!(b.blob(&b.lookup("log")?.ok_or("log")?.hash)?, b"old");
    Ok(())
}

#[test]
fn failed_replay_preserves_overlay() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    b.ensure_state()?;
    b.attach_owner(owner(&remote(0, 0)))?;
    assert!(
        b.apply_commit(&commit(1, Some("bad")), &Blobs::new())
            .is_err()
    );
    assert_eq!(b.blob(&b.lookup("log")?.ok_or("log")?.hash)?, b"old");
    b.apply_commit(&commit(1, None), &Blobs::new())?;
    assert!(b.lookup("log")?.is_none());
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

fn exercise(
    b: &Broker<'_, Connection>,
    engine: &mut nacho_workspace::WorkspaceEngine,
    op: &str,
    data: serde_json::Value,
) -> Result<nacho_contracts::exec::ExecWorkspaceRes> {
    let mut q = nacho_contracts::exec::ExecWorkspaceReq {
        op: op.into(),
        path: Some("log".into()),
        content: Some("written".into()),
        old_text: Some("written".into()),
        new_text: Some("edited".into()),
        ..Default::default()
    };
    if op == "commit" {
        q.files.insert("log".into(), "local".into());
    }
    let (method, mut body) = files::request(&q, b.status()?.epoch).map_err(err)?;
    body["device"] = data;
    let mut v = engine.fs_rpc(method, body).map_err(err)?;
    if let Some(journal) = v.get_mut("journal") {
        let reply: WorkspaceCommitRes = serde_json::from_value(journal.take()).map_err(err)?;
        b.apply_commit(&reply.commit.ok_or("no commit")?, &reply.inline_blobs)?;
    }
    files::response(&q, v, "").map_err(err)
}

fn verify_upload(
    b: &Broker<'_, Connection>,
    engine: &mut nacho_workspace::WorkspaceEngine,
) -> Result<()> {
    exercise(b, engine, "commit", "laptop".into())?;
    let backup = engine
        .manifest()
        .entries
        .keys()
        .find(|path| path.starts_with(".nacho/conflicts/laptop/") && path.ends_with("/log"))
        .ok_or("missing preserved change")?;
    assert_eq!(engine.fs.fs_read(backup).map_err(err)?, b"edited");
    let delta = b.delta(Some((2, 2)), None)?.ok_or("delta")?;
    assert_eq!(delta["cursor"], serde_json::json!([2, 3]));
    assert_eq!(delta["files"], serde_json::json!({"log":"local"}));
    Ok(())
}

#[test]
fn owner_tools_and_device_upload_share_a_committed_cursor() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    let tmp = tempfile::tempdir().map_err(err)?;
    let mut engine = nacho_workspace::WorkspaceEngine::open(
        &tmp.path().join("ws"),
        &tmp.path().join("meta"),
        "boot".into(),
    )
    .map_err(err)?;
    let seed = b.reserve(owner(&engine.info()))?.ok_or("seed")?;
    assert_eq!(b.status()?.owner_kind, "isolate");
    let key = &seed.entries["log"].hash;
    engine.cas.put(key, &b.blob(key)?).map_err(err)?;
    let attached = engine.attach(seed.epoch, Some(seed)).map_err(err)?;
    b.activate(owner(&attached))?;
    assert_eq!(attached.epoch, 2);
    let mut tool = |op| exercise(&b, &mut engine, op, serde_json::Value::Null);
    tool("write_file")?;
    tool("edit_file")?;
    assert_eq!(tool("read_file")?.content.as_deref(), Some("edited"));
    assert_eq!(tool("stat")?.file_sizes["log"], 6);
    assert_eq!(tool("list_files")?.listed, ["log"]);
    assert_eq!(b.blob(&b.lookup("log")?.ok_or("log")?.hash)?, b"edited");
    verify_upload(&b, &mut engine)?;
    exercise(&b, &mut engine, "delete_file", serde_json::Value::Null)?;
    assert_eq!(
        b.delta(Some((2, 3)), None)?.ok_or("delta")?["deleted_files"],
        serde_json::json!(["log"])
    );
    assert!(b.lookup("log")?.is_none());
    b.demote(2)?;
    assert_eq!(b.status()?.epoch, 3);
    let sparse = b.delta(None, None)?.ok_or("overlay")?;
    assert_eq!(sparse["full"], false);
    assert_eq!(sparse["deleted_files"], serde_json::json!(["log"]));
    assert!(b.apply_commit(&commit(5, None), &Blobs::new()).is_err());
    Ok(())
}

#[test]
fn session_gates_allow_sibling_concurrency_and_serialize_same_session() -> Result<()> {
    use futures_util::FutureExt;
    let gates = SessionGates::default();
    let command = gates
        .execution("root")
        .now_or_never()
        .ok_or("command blocked")?;
    assert!(gates.idle("root").is_none());
    let g_root = gates.lock("root").now_or_never().ok_or("root unlocked")?;
    let g_child = gates
        .lock("isolated-child")
        .now_or_never()
        .ok_or("sibling session blocked")?;
    let mut blocked = Box::pin(gates.lock("root"));
    assert!(blocked.as_mut().now_or_never().is_none());
    drop(g_root);
    let g_root2 = blocked
        .as_mut()
        .now_or_never()
        .ok_or("root gate did not release")?;
    drop(g_root2);
    drop(g_child);
    drop(command);
    assert!(gates.idle("root").is_some());
    Ok(())
}

#[test]
fn interrupted_attach_keeps_overlay_and_recovers_missing_paths() -> Result<()> {
    let db = setup()?;
    db.execute_batch("CREATE TABLE kv(namespace TEXT,key TEXT,value TEXT);
        CREATE TABLE vfs_clean_state(session_id TEXT);
        CREATE TRIGGER vfs_dirty_on_delete AFTER DELETE ON kv BEGIN DELETE FROM vfs_clean_state; END;
        UPDATE workspace_state SET owner_kind='attaching',owner_instance_id='old';
        INSERT INTO kv VALUES('workspace_receipts','s','{\"files\":{\"gone\":{},\"log\":{}},\"deleted_files\":[\"removed\"]}');
        INSERT INTO kv VALUES('vfs:s','extra','\"kept\"');
        INSERT INTO workspace_commits VALUES('s',1,1,0,'x','a','r',0,'[{\"path\":\"deleted\",\"entry\":null}]')").map_err(err)?;
    migration::migrate_overlay(&db)?;
    migration::migrate_overlay(&db)?;
    let b = Broker { db: &db, id: "s" };
    let status = b.status()?;
    assert_eq!(status.owner_kind, "isolate");
    assert_eq!(status.epoch, 2);
    assert!(status.owner_instance_id.is_none());
    assert_eq!(b.manifest()?.entries.len(), 2);
    let mut paths = b.deleted()?;
    paths.sort();
    assert_eq!(paths, ["deleted", "gone", "removed"]);
    Ok(())
}

#[test]
fn sparse_pages_cover_more_than_eight_mib() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    let text = "x".repeat(1024 * 1024);
    for i in 0..9 {
        b.write(&format!("f{i}"), &text)?;
    }
    let first = b.delta(None, None)?.ok_or("page")?;
    let key = first["next"].as_str().ok_or("next")?;
    let second = b.delta(None, Some(key))?.ok_or("second")?;
    assert!(second["next"].is_null());
    let one = first["files"].as_object().ok_or("files")?;
    let two = second["files"].as_object().ok_or("files")?;
    assert!(one.keys().all(|k| !two.contains_key(k)));
    assert_eq!(one.len() + two.len(), 10);
    Ok(())
}

#[test]
fn isolate_snapshot_wins_over_stale_vm_entries() -> Result<()> {
    let db = setup()?;
    let b = Broker { db: &db, id: "s" };
    b.write("removed", "stale")?;
    db.execute_batch(
        "CREATE TABLE kv(namespace TEXT,key TEXT,value TEXT);
        CREATE TABLE vfs_versions(session_id TEXT,version INTEGER);
        INSERT INTO vfs_versions VALUES('s',2);
        INSERT INTO kv VALUES('vfs:s','log','\"updated\"')",
    )
    .map_err(err)?;
    migration::migrate_overlay(&db)?;
    assert_eq!(b.blob(&b.lookup("log")?.ok_or("log")?.hash)?, b"updated");
    assert_eq!(b.deleted()?, ["removed"]);
    assert!(b.lookup("removed")?.is_none());
    Ok(())
}
