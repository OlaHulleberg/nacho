use base64::{Engine, engine::general_purpose::STANDARD};
use nacho_contracts::workspace::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;

#[cfg(target_arch = "wasm32")]
mod durable;
mod files;
#[cfg(target_arch = "wasm32")]
pub(crate) use durable::*;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

type Result<T> = std::result::Result<T, String>;
type Blobs = BTreeMap<String, Vec<u8>>;
fn err(e: impl ToString) -> String {
    e.to_string()
}
fn parse<T: DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(s).map_err(err)
}
fn encode(t: &impl Serialize) -> Result<String> {
    serde_json::to_string(t).map_err(err)
}
fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub(crate) fn is_fencing_error(err: &str) -> bool {
    matches!(
        err,
        "owner fenced"
            | "stale_epoch"
            | "stale commit"
            | "stale boat"
            | "boat owner mismatch"
            | "stale or invalid commit"
            | "journal fork"
            | "stale adoption"
    ) || err.contains("stale_epoch")
}

trait Database {
    fn query(&self, sql: &str, args: &[&str]) -> Result<Vec<String>>;
    fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T>;
    fn now(&self) -> u64;
}
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Status {
    pub epoch: u64,
    pub owner_kind: String,
    pub owner_instance_id: Option<String>,
    pub boot_id: Option<String>,
    pub head_seq: u64,
    pub mirror_seq: u64,
    pub snapshot_seq: u64,
}
struct Owner<'a> {
    kind: &'a str,
    instance: &'a str,
    info: &'a WorkspaceInfo,
}
struct Broker<'a, D> {
    db: &'a D,
    id: &'a str,
}
impl<D: Database> Broker<'_, D> {
    fn state(&self) -> Result<Option<Status>> {
        self.db.query("SELECT json_object('epoch',epoch,'owner_kind',owner_kind,'owner_instance_id',owner_instance_id,'boot_id',boot_id,'head_seq',head_seq,'mirror_seq',mirror_seq,'snapshot_seq',snapshot_seq) AS data FROM workspace_state WHERE session_id=?", &[self.id])?.first().map(|s|parse(s)).transpose()
    }
    fn status(&self) -> Result<Status> {
        self.state()?.ok_or_else(|| "missing workspace".into())
    }
    fn ensure_state(&self) -> Result<Status> {
        for sql in [
            "CREATE TABLE IF NOT EXISTS workspace_state (session_id TEXT PRIMARY KEY, epoch INTEGER NOT NULL CHECK(epoch>=1), owner_kind TEXT NOT NULL, owner_instance_id TEXT, boot_id TEXT, head_seq INTEGER NOT NULL, mirror_seq INTEGER NOT NULL, snapshot_seq INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS workspace_commits (session_id TEXT NOT NULL, epoch INTEGER NOT NULL, seq INTEGER NOT NULL, parent_seq INTEGER NOT NULL, commit_id TEXT NOT NULL, actor TEXT NOT NULL, reason TEXT NOT NULL, created_at_ms INTEGER NOT NULL, changes_json TEXT NOT NULL, PRIMARY KEY (session_id, epoch, seq))",
            "CREATE TABLE IF NOT EXISTS workspace_adoptions (session_id TEXT PRIMARY KEY, epoch INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS workspace_entries (session_id TEXT, path TEXT, entry TEXT, PRIMARY KEY(session_id,path))",
            "CREATE TABLE IF NOT EXISTS workspace_blobs (session_id TEXT, hash TEXT, part INTEGER, bytes TEXT, PRIMARY KEY(session_id,hash,part))",
        ] {
            self.db.query(sql, &[])?;
        }
        self.db.query(
            "INSERT OR IGNORE INTO workspace_state VALUES (?,1,'isolate',NULL,NULL,0,0,0,?)",
            &[self.id, &self.db.now().to_string()],
        )?;
        self.status()
    }
    fn blob(&self, key: &str) -> Result<Vec<u8>> {
        let parts = self.db.query(
            "SELECT bytes AS data FROM workspace_blobs WHERE session_id=? AND hash=? ORDER BY part",
            &[self.id, key],
        )?;
        let bytes = STANDARD.decode(parts.concat()).map_err(err)?;
        if parts.is_empty() || hash(&bytes) != key {
            return Err("missing or corrupt blob".into());
        }
        Ok(bytes)
    }
    fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        if hash(data) != key {
            return Err("invalid blob".into());
        }
        let b64 = STANDARD.encode(data);
        for i in 0..b64.len().max(1).div_ceil(500000) {
            self.db.query(
                "INSERT OR IGNORE INTO workspace_blobs VALUES(?,?,?,?)",
                &[
                    self.id,
                    key,
                    &i.to_string(),
                    &b64[i * 500000..b64.len().min((i + 1) * 500000)],
                ],
            )?;
        }
        Ok(())
    }
    fn can_reclaim_isolate(&self) -> Result<()> {
        let state = self.ensure_state()?;
        if state.owner_kind != "isolate" && state.head_seq != state.mirror_seq {
            return Err("owner journal catch-up required before replacement".into());
        }
        Ok(())
    }
    fn reclaim_isolate_in_tx(&self) -> Result<()> {
        let state = self.ensure_state()?;
        if state.owner_kind == "isolate" {
            return Ok(());
        }
        if state.head_seq != state.mirror_seq {
            return Err("owner journal catch-up required before replacement".into());
        }
        let sql = "UPDATE workspace_state SET owner_kind='isolate',owner_instance_id=NULL,boot_id=NULL,epoch=epoch+1,head_seq=0,mirror_seq=0,snapshot_seq=0,updated_at_ms=? WHERE session_id=?";
        self.db.query(sql, &[&self.db.now().to_string(), self.id])?;
        Ok(())
    }
    fn reclaim_isolate(&self) -> Result<()> {
        self.db.atomic(|| self.reclaim_isolate_in_tx())
    }
    fn freeze(&self) -> Result<()> {
        self.db.query(
            "DELETE FROM workspace_entries WHERE session_id=?",
            &[self.id],
        )?;
        for row in self.db.query(
            "SELECT json_array(key,value) AS data FROM kv WHERE namespace=?",
            &[&format!("vfs:{}", self.id)],
        )? {
            let (path, value): (String, String) = parse(&row)?;
            let text: String = parse(&value)?;
            let key = hash(text.as_bytes());
            self.put(&key, text.as_bytes())?;
            let entry = ManifestEntry {
                kind: EntryKind::File,
                size: text.len() as u64,
                hash: key,
                mode: 0o644,
                chunks: vec![],
            };
            self.entry(&path, &entry)?;
        }
        Ok(())
    }
    fn entry(&self, path: &str, e: &ManifestEntry) -> Result<()> {
        self.db.query(
            "INSERT OR REPLACE INTO workspace_entries VALUES(?,?,?)",
            &[self.id, path, &encode(e)?],
        )?;
        Ok(())
    }
    fn manifest(&self) -> Result<Manifest> {
        let s = self.status()?;
        let mut m = Manifest {
            epoch: s.epoch,
            seq: s.mirror_seq,
            ..Manifest::default()
        };
        for row in self.db.query(
            "SELECT json_array(path,entry) AS data FROM workspace_entries WHERE session_id=?",
            &[self.id],
        )? {
            let (path, value): (String, String) = parse(&row)?;
            m.entries.insert(path, parse(&value)?);
        }
        Ok(m)
    }
    fn reserve(&self, o: Owner<'_>) -> Result<Option<Manifest>> {
        self.db.atomic(|| {
            let seed = self.attach(o)?;
            if seed.is_some() {
                self.db.query(
                    "UPDATE workspace_state SET owner_kind='attaching' WHERE session_id=?",
                    &[self.id],
                )?;
            }
            Ok(seed)
        })
    }
    fn activate(&self, o: Owner<'_>, migration: bool) -> Result<()> {
        self.db.atomic(|| {
            let s = self.status()?;
            let info = o.info;
            if s.owner_kind != "attaching"
                || s.epoch != info.epoch
                || s.owner_instance_id.as_deref() != Some(o.instance)
                || info.head_seq < s.mirror_seq
            {
                return Err("owner fenced".into());
            }
            if migration {
                return self.begin_adoption(o, info);
            }
            self.db.query(
                "UPDATE workspace_state SET owner_kind=?,boot_id=?,head_seq=? WHERE session_id=?",
                &[o.kind, &info.boot_id, &info.head_seq.to_string(), self.id],
            )?;
            Ok(())
        })
    }
    fn attach(&self, o: Owner<'_>) -> Result<Option<Manifest>> {
        let s = self.ensure_state()?;
        let info = o.info;
        let now = self.db.now().to_string();
        if s.owner_kind == o.kind
            && s.owner_instance_id.as_deref() == Some(o.instance)
            && s.epoch == info.epoch
            && info.head_seq >= s.head_seq
        {
            let sql = "UPDATE workspace_state SET head_seq=?,boot_id=?,updated_at_ms=? WHERE session_id=?";
            self.db.query(
                sql,
                &[&info.head_seq.to_string(), &info.boot_id, &now, self.id],
            )?;
            return Ok(None);
        }
        if s.head_seq != s.mirror_seq {
            return Err("owner journal catch-up required before replacement".into());
        }
        if s.owner_kind == "isolate" {
            self.freeze()?;
        }
        let epoch = s
            .epoch
            .max(info.epoch)
            .checked_add(1)
            .ok_or("epoch exhausted")?;
        let sql = "UPDATE workspace_state SET epoch=?,owner_kind=?,owner_instance_id=?,boot_id=?,snapshot_seq=0,updated_at_ms=? WHERE session_id=?";
        self.db.query(
            sql,
            &[
                &epoch.to_string(),
                o.kind,
                o.instance,
                &info.boot_id,
                &now,
                self.id,
            ],
        )?;
        Ok(Some(self.manifest()?))
    }
    fn apply_commit(&self, c: &WorkspaceCommit, blobs: &Blobs) -> Result<()> {
        self.db.atomic(|| self.publish(c, blobs))
    }
    fn publish(&self, c: &WorkspaceCommit, blobs: &Blobs) -> Result<()> {
        let s = self.status()?;
        if s.epoch != c.epoch || c.seq == 0 || c.parent_seq != c.seq - 1 {
            return Err("stale or invalid commit".into());
        }
        for (key, data) in blobs {
            self.put(key, data)?;
        }
        let epoch = c.epoch.to_string();
        let seq = c.seq.to_string();
        let insert = "INSERT OR IGNORE INTO workspace_commits VALUES (?,?,?,?,?,?,?,?,?)";
        self.db.query(
            insert,
            &[
                self.id,
                &epoch,
                &seq,
                &c.parent_seq.to_string(),
                &c.id,
                &c.actor,
                &c.reason,
                &c.created_at_ms.to_string(),
                &encode(&c.changes)?,
            ],
        )?;
        let identity = "SELECT commit_id AS data FROM workspace_commits WHERE session_id=? AND epoch=? AND seq=?";
        let stored = self.db.query(identity, &[self.id, &epoch, &seq])?;
        if stored.first() != Some(&c.id) {
            return Err("journal fork".into());
        }
        let mut mirror = s.mirror_seq;
        let next = "SELECT changes_json AS data FROM workspace_commits WHERE session_id=? AND epoch=? AND seq=?";
        while let Some(row) = self
            .db
            .query(next, &[self.id, &epoch, &(mirror + 1).to_string()])?
            .first()
        {
            let pending =
                "SELECT session_id AS data FROM workspace_adoptions WHERE session_id=? AND epoch=?";
            if mirror == 0 && !self.db.query(pending, &[self.id, &epoch])?.is_empty() {
                self.reset_mirror()?;
            }
            for change in parse::<Vec<WorkspaceChange>>(row)? {
                self.mirror(change)?;
            }
            mirror += 1;
        }
        let update = "UPDATE workspace_state SET head_seq=max(head_seq,CAST(? AS INTEGER)),mirror_seq=?,updated_at_ms=? WHERE session_id=?";
        self.db.query(
            update,
            &[
                &seq,
                &mirror.to_string(),
                &self.db.now().to_string(),
                self.id,
            ],
        )?;
        Ok(())
    }
    fn reset_mirror(&self) -> Result<()> {
        self.db.query(
            "DELETE FROM workspace_entries WHERE session_id=?",
            &[self.id],
        )?;
        self.db.query(
            "DELETE FROM kv WHERE namespace=?",
            &[&format!("vfs:{}", self.id)],
        )?;
        self.db.query(
            "DELETE FROM workspace_adoptions WHERE session_id=?",
            &[self.id],
        )?;
        Ok(())
    }
    fn adopt(&self, owner: Owner<'_>) -> Result<()> {
        let info = owner.info;
        self.db.atomic(|| self.begin_adoption(owner, info))
    }
    fn begin_adoption(&self, owner: Owner<'_>, info: &WorkspaceInfo) -> Result<()> {
        let state = self.status()?;
        if info.epoch < state.epoch {
            return Err("stale adoption".into());
        }
        let sql = "UPDATE workspace_state SET epoch=?,owner_kind=?,owner_instance_id=?,boot_id=?,head_seq=?,mirror_seq=0,snapshot_seq=0,updated_at_ms=? WHERE session_id=?";
        self.db.query(
            sql,
            &[
                &info.epoch.to_string(),
                owner.kind,
                owner.instance,
                &info.boot_id,
                &info.head_seq.to_string(),
                &self.db.now().to_string(),
                self.id,
            ],
        )?;
        if info.head_seq == 0 {
            self.reset_mirror()?;
        } else {
            self.db.query(
                "INSERT OR REPLACE INTO workspace_adoptions VALUES(?,?)",
                &[self.id, &info.epoch.to_string()],
            )?;
        }
        Ok(())
    }
    fn mirror(&self, c: WorkspaceChange) -> Result<()> {
        let ns = format!("vfs:{}", self.id);
        let path = &c.path;
        if let Some(e) = c.entry {
            self.entry(path, &e)?;
            if e.kind == EntryKind::File
                && e.size <= 1_000_000
                && let Ok(text) = String::from_utf8(self.blob(&e.hash)?)
            {
                self.db.query(
                    "INSERT OR REPLACE INTO kv(namespace,key,value) VALUES(?,?,?)",
                    &[&ns, path, &encode(&text)?],
                )?;
                return Ok(());
            }
        } else {
            self.db.query(
                "DELETE FROM workspace_entries WHERE session_id=? AND path=?",
                &[self.id, path],
            )?;
        }
        self.db
            .query("DELETE FROM kv WHERE namespace=? AND key=?", &[&ns, path])?;
        Ok(())
    }
}

impl<D: Database> Broker<'_, D> {
    fn delta(&self, cursor: Option<(u64, u64)>) -> Result<Option<serde_json::Value>> {
        let state = self.ensure_state()?;
        if state.owner_kind == "isolate" {
            return Ok(None);
        }
        let mut entries = BTreeMap::new();
        let incremental =
            cursor.filter(|&(epoch, seq)| epoch == state.epoch && seq <= state.mirror_seq);
        if let Some((epoch, seq)) = incremental {
            for row in self.db.query("SELECT changes_json AS data FROM workspace_commits WHERE session_id=? AND epoch=? AND seq>? AND seq<=? ORDER BY seq",&[self.id,&epoch.to_string(),&seq.to_string(),&state.mirror_seq.to_string()])?{
                for c in parse::<Vec<WorkspaceChange>>(&row)?{entries.insert(c.path,c.entry);}
            }
        } else {
            entries.extend(
                self.manifest()?
                    .entries
                    .into_iter()
                    .map(|(p, e)| (p, Some(e))),
            );
        }
        let mut files = BTreeMap::new();
        let mut deleted = Vec::new();
        let mut skipped = Vec::new();
        for (path, entry) in entries {
            if path.starts_with(".nacho/") {
                continue;
            }
            match entry {
                None => deleted.push(path),
                Some(e)
                    if e.kind == EntryKind::File
                        && e.size <= 2 * 1024 * 1024
                        && e.chunks.is_empty() =>
                {
                    if let Ok(text) = String::from_utf8(self.blob(&e.hash)?) {
                        files.insert(path, text);
                    } else {
                        skipped.push(path);
                    }
                }
                _ => skipped.push(path),
            }
        }
        Ok(Some(
            serde_json::json!({"cursor":[state.epoch,state.mirror_seq],"full":incremental.is_none(),"files":files,"deleted_files":deleted,"skipped":skipped}),
        ))
    }
}
