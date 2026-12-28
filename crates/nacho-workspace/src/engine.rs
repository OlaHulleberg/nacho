use crate::{
    apply::{Apply, validate},
    atomic,
    cas::{Cas, hash},
    index::Index,
    journal::Journal,
    manifest::advance,
    rpc::*,
    watch::Watch,
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub struct WorkspaceEngine {
    pub fs: Apply,
    pub cas: Cas,
    pub index: Index,
    journal: Journal,
    manifest: Manifest,
    boot_id: String,
    _owner: fs::File,
}
impl WorkspaceEngine {
    pub fn open(root: &Path, meta: &Path, boot_id: String) -> io::Result<Self> {
        Self::open_inner(root, meta, boot_id, false)
    }
    pub fn open_direct(root: &Path, meta: &Path, boot_id: String) -> io::Result<Self> {
        Self::open_inner(root, meta, boot_id, true)
    }
    fn open_inner(root: &Path, meta: &Path, boot_id: String, direct: bool) -> io::Result<Self> {
        let fs = Apply::new(root, meta, 1)?;
        let owner = fs::File::options()
            .create(true)
            .append(true)
            .open(meta.join("owner"))?;
        if direct {
            owner.lock()?;
        } else {
            owner.try_lock()?;
        }
        let epoch = match fs::read(meta.join("epoch")) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        let journal = Journal::open(
            meta,
            Manifest {
                epoch,
                ..Manifest::default()
            },
        )?;
        let manifest = journal.replay();
        let watch = if direct { Watch::inactive() } else { Watch::start() };
        let index = Index::load_with_watch(meta, &manifest, watch)
            .unwrap_or_else(|_| Index::with_watch(if direct { Watch::inactive() } else { Watch::start() }));
        let mut engine = Self {
            fs,
            cas: Cas::new(meta),
            index,
            journal,
            manifest,
            boot_id,
            _owner: owner,
        };
        if meta.join("pending").exists() {
            let seed: Manifest = serde_json::from_slice(&fs::read(meta.join("pending"))?)?;
            engine.attach(seed.epoch, Some(seed))?;
        } else if !direct {
            engine.commit("recovered", "system", Vec::new())?;
        }
        Ok(engine)
    }
    pub fn info(&mut self) -> WorkspaceInfo {
        WorkspaceInfo {
            epoch: self.manifest.epoch,
            head_seq: self.manifest.seq,
            boot_id: self.boot_id.clone(),
            dirty_count: self.index.dirty_count(&self.fs, &self.manifest),
        }
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn attach(&mut self, epoch: u64, seed: Option<Manifest>) -> io::Result<WorkspaceInfo> {
        self.attach_with_mode(epoch, seed, false)
    }
    pub fn attach_with_mode(
        &mut self,
        epoch: u64,
        seed: Option<Manifest>,
        overlay: bool,
    ) -> io::Result<WorkspaceInfo> {
        if epoch == 0 {
            return Err(crate::invalid("invalid_epoch"));
        }
        if epoch < self.manifest.epoch {
            return Err(crate::invalid("stale_epoch"));
        }
        let meta = self.fs.meta.clone();
        let pending = meta.join("pending");
        if epoch != self.manifest.epoch {
            if overlay {
                return self.attach_overlay_epoch(&meta, &pending, epoch, seed);
            }
            let restore = seed.is_some();
            let mut base = seed.unwrap_or_default();
            base.epoch = epoch;
            if restore {
                self.fs.verify_manifest(&self.cas, &base)?;
                atomic(&pending, &serde_json::to_vec(&base)?)?;
            }
            let journal = Journal::open(&meta, base)?;
            let manifest = journal.replay();
            if restore {
                self.fs.materialize_manifest(&self.cas, &manifest)?;
            }
            atomic(&meta.join("epoch"), &serde_json::to_vec(&epoch)?)?;
            self.journal = journal;
            self.manifest = manifest;
        }
        if pending.exists() {
            fs::remove_file(pending)?;
        }
        self.recover()?;
        Ok(self.info())
    }
    fn attach_overlay_epoch(
        &mut self,
        meta: &Path,
        pending: &Path,
        epoch: u64,
        seed: Option<Manifest>,
    ) -> io::Result<WorkspaceInfo> {
        let seq = seed.as_ref().map_or(0, |s| s.seq);
        if let Some(ref seed_manifest) = seed
            && !seed_manifest.entries.is_empty()
        {
            self.fs.overlay_manifest(&self.cas, seed_manifest)?;
        }
        let base = self
            .index
            .snapshot_baseline(&self.fs, &self.cas, epoch, seq)?;
        let journal = Journal::open(meta, base)?;
        let manifest = journal.replay();
        atomic(&meta.join("epoch"), &serde_json::to_vec(&epoch)?)?;
        self.journal = journal;
        self.manifest = manifest;
        if pending.exists() {
            fs::remove_file(pending)?;
        }
        Ok(self.info())
    }
    pub fn recover(&mut self) -> io::Result<WorkspaceCommitRes> {
        self.index.invalidate();
        self.commit("recovered", "system", Vec::new())
    }
    pub fn changes_since(&self, seq: u64) -> WorkspaceChangesRes {
        WorkspaceChangesRes {
            head_seq: self.manifest.seq,
            commits: self.journal.changes_since(seq).to_vec(),
        }
    }
    pub fn commit(
        &mut self,
        reason: &str,
        actor: &str,
        paths: Vec<String>,
    ) -> io::Result<WorkspaceCommitRes> {
        for p in &paths {
            validate(p)?;
        }
        let explicit = !paths.is_empty();
        self.index.mark_dirty(paths);
        let result = self.flush(reason, actor, explicit);
        if result.is_err() {
            self.index.invalidate();
        }
        result
    }
    fn flush(
        &mut self,
        reason: &str,
        actor: &str,
        explicit: bool,
    ) -> io::Result<WorkspaceCommitRes> {
        let changes = self.index.scan(&self.fs, &self.manifest, &self.cas, explicit)?;
        let mut inline_blobs = BTreeMap::new();
        let mut remaining = 65536;
        for c in &changes {
            if let Some(e) = &c.entry
                && e.kind != EntryKind::Dir
                && e.size <= remaining
                && !inline_blobs.contains_key(&e.hash)
            {
                inline_blobs.insert(e.hash.clone(), self.cas.get(&e.hash)?);
                remaining -= e.size;
            }
        }
        let commit = if changes.is_empty() {
            None
        } else {
            Some(self.record(reason, actor, changes)?)
        };
        self.fs.seq = self.manifest.seq.saturating_add(1);
        Ok(WorkspaceCommitRes {
            head_seq: self.manifest.seq,
            commit,
            inline_blobs,
        })
    }
    fn record(
        &mut self,
        reason: &str,
        actor: &str,
        changes: Vec<WorkspaceChange>,
    ) -> io::Result<WorkspaceCommit> {
        let parent_seq = self.manifest.seq;
        let seq = parent_seq
            .checked_add(1)
            .ok_or_else(|| crate::invalid("sequence exhausted"))?;
        let mut commit = WorkspaceCommit {
            epoch: self.manifest.epoch,
            seq,
            parent_seq,
            id: String::new(),
            actor: actor.to_owned(),
            reason: reason.to_owned(),
            created_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            changes,
        };
        commit.id = hash(&serde_json::to_vec(&commit)?);
        self.journal.append(commit.clone())?;
        advance(&mut self.manifest, &commit);
        Ok(commit)
    }
}

impl WorkspaceEngine {
    pub fn journal_base(&self) -> &Manifest {
        self.journal.base()
    }

    pub fn restore_journal(
        &mut self,
        base: Manifest,
        commits: Vec<WorkspaceCommit>,
    ) -> io::Result<WorkspaceInfo> {
        if self.manifest.epoch != 0 || base.epoch == 0 {
            return Err(crate::invalid("stale_epoch"));
        }
        let epoch = base.epoch;
        let mut journal = Journal::open(&self.fs.meta, base.clone())?;
        if journal.base() != &base {
            return Err(crate::invalid("seed mismatch"));
        }
        for commit in commits {
            if commit.seq <= journal.head() {
                if journal
                    .changes_since(commit.parent_seq)
                    .first()
                    .map(|c| &c.id)
                    != Some(&commit.id)
                {
                    return Err(crate::invalid("journal fork"));
                }
            } else {
                journal.append(commit)?;
            }
        }
        let manifest = journal.replay();
        drop(journal);
        self.attach(epoch, Some(manifest))
    }
}
