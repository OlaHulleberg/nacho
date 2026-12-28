use super::*;
pub(super) fn migrate_overlay<D: Database>(db: &D) -> Result<()> {
    db.query("UPDATE workspace_state SET owner_kind='isolate',epoch=epoch+1,owner_instance_id=NULL,boot_id=NULL,head_seq=mirror_seq,snapshot_seq=0 WHERE owner_kind='attaching'",&[])?;
    let old = "SELECT name AS data FROM sqlite_master WHERE name IN ('vfs_versions','vfs_clean_state','vfs_dirty_on_insert','vfs_dirty_on_update','vfs_dirty_on_delete')";
    if db.query(old, &[])?.is_empty() {
        return Ok(());
    }
    for drop_trigger in [
        "DROP TRIGGER IF EXISTS vfs_dirty_on_insert",
        "DROP TRIGGER IF EXISTS vfs_dirty_on_update",
        "DROP TRIGGER IF EXISTS vfs_dirty_on_delete",
        "DROP TRIGGER IF EXISTS vfs_ver_on_insert",
        "DROP TRIGGER IF EXISTS vfs_ver_on_update",
        "DROP TRIGGER IF EXISTS vfs_ver_on_delete",
    ] {
        db.query(drop_trigger, &[])?;
    }
    let sessions =
        "SELECT DISTINCT substr(namespace,5) AS data FROM kv WHERE namespace GLOB 'vfs:*'";
    for id in db.query(sessions, &[])? {
        let broker = Broker { db, id: &id };
        let namespace = format!("vfs:{id}");
        if broker.ensure_row()?.owner_kind == "isolate" {
            import_text(db, &broker, &namespace)?;
        }
        db.query("DELETE FROM kv WHERE namespace=?", &[&namespace])?;
    }
    db.query("INSERT OR IGNORE INTO workspace_deleted SELECT k.key,j.key FROM kv k,json_each(k.value,'$.files') j WHERE k.namespace='workspace_receipts' AND NOT EXISTS(SELECT 1 FROM workspace_entries e WHERE e.session_id=k.key AND e.path=j.key)",&[])?;
    db.query("INSERT OR IGNORE INTO workspace_deleted SELECT k.key,j.value FROM kv k,json_each(k.value,'$.deleted_files') j WHERE k.namespace='workspace_receipts' AND NOT EXISTS(SELECT 1 FROM workspace_entries e WHERE e.session_id=k.key AND e.path=j.value)",&[])?;
    db.query("INSERT OR IGNORE INTO workspace_deleted SELECT c.session_id,json_extract(j.value,'$.path') FROM workspace_commits c,json_each(c.changes_json) j WHERE NOT EXISTS(SELECT 1 FROM workspace_entries e WHERE e.session_id=c.session_id AND e.path=json_extract(j.value,'$.path'))",&[])?;
    db.query("DROP TABLE IF EXISTS vfs_clean_state", &[])?;
    db.query("DROP TABLE IF EXISTS vfs_versions", &[])?;
    Ok(())
}

fn import_text<D: Database>(db: &D, broker: &Broker<'_, D>, namespace: &str) -> Result<()> {
    let sql = "SELECT key AS data FROM kv WHERE namespace=? AND key>? ORDER BY key LIMIT 128";
    let mut cursor = String::new();
    loop {
        let keys = db.query(sql, &[namespace, &cursor])?;
        if keys.is_empty() {
            return Ok(());
        }
        for key in keys {
            cursor = key;
            let Some(path) = normalize_workspace_path(&cursor) else {
                continue;
            };
            if broker.lookup(path)?.is_some() {
                continue;
            }
            let Some(raw) = db
                .query(
                    "SELECT value AS data FROM kv WHERE namespace=? AND key=?",
                    &[namespace, &cursor],
                )?
                .pop()
            else {
                continue;
            };
            broker.write(path, &parse::<String>(&raw)?)?;
        }
    }
}
