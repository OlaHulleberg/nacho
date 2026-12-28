use crate::{
    apply::{Apply, kind, open_at},
    cas::Cas,
    manifest::*,
    policy::WorkspacePolicy,
    watch::Watch,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Write},
    path::Path,
};

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Stamp {
    inode: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
    mode: u32,
    kind: EntryKind,
}
impl Stamp {
    fn new(m: &rustix::fs::Stat) -> Option<Self> {
        let kind = kind(m)?;
        Some(Self {
            inode: m.st_ino,
            size: m.st_size as u64,
            mtime_ns: i128::from(m.st_mtime) * 1_000_000_000 + i128::from(m.st_mtime_nsec),
            ctime_ns: i128::from(m.st_ctime) * 1_000_000_000 + i128::from(m.st_ctime_nsec),
            mode: (m.st_mode & 0o777) as _,
            kind,
        })
    }
}
#[derive(Serialize, Deserialize, Clone)]
struct Record {
    stamp: Stamp,
    entry: ManifestEntry,
}
pub struct Index {
    cache: BTreeMap<String, Record>,
    dirty: BTreeSet<String>,
    watch: Watch,
    full: bool,
    pub last_scanned: usize,
}
fn skippable(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::PermissionDenied
    ) || matches!(
        e.raw_os_error(),
        Some(code)
            if code == rustix::io::Errno::LOOP.raw_os_error()
                || code == rustix::io::Errno::ACCESS.raw_os_error()
                || code == rustix::io::Errno::PERM.raw_os_error()
    )
}
fn lookup(a: &Apply, path: &str) -> io::Result<Option<Stamp>> {
    let (dir, p) = a.resolve(path, false)?;
    Ok(Stamp::new(&rustix::fs::statat(
        &dir,
        &p,
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )?))
}
fn descendants(m: &Manifest, path: &str) -> impl Iterator<Item = String> {
    let prefix = format!("{path}/");
    m.entries
        .range(prefix.clone()..)
        .map(|(p, _)| p)
        .take_while(move |p| p.starts_with(&prefix))
        .cloned()
}
impl Index {
    pub fn new() -> Self {
        Self::with_watch(Watch::start())
    }
    pub(crate) fn with_watch(watch: Watch) -> Self {
        Self {
            cache: BTreeMap::new(),
            dirty: BTreeSet::new(),
            watch,
            full: true,
            last_scanned: 0,
        }
    }
    pub(crate) fn load_with_watch(meta: &Path, m: &Manifest, watch: Watch) -> io::Result<Self> {
        use std::io::BufRead;
        let direct = !watch.is_active();
        let mut index = Self::with_watch(watch);
        let file = File::open(meta.join("index"))?;
        for line in io::BufReader::new(file).lines() {
            let (path, row): (String, Option<Record>) = serde_json::from_str(&line?)?;
            match row {
                Some(record) if m.entries.get(&path) == Some(&record.entry) => {
                    index.cache.insert(path, record);
                }
                _ => {
                    index.cache.remove(&path);
                }
            }
        }
        if direct {
            index.full = false;
        }
        Ok(index)
    }
    pub fn mark_dirty(&mut self, paths: impl IntoIterator<Item = String>) {
        self.dirty.extend(paths)
    }
    pub fn drain_dirty(&mut self) -> BTreeSet<String> {
        if self.watch.is_active() {
            self.poll();
        }
        std::mem::take(&mut self.dirty)
    }
    pub fn poll(&mut self) -> usize {
        self.full |= !self.watch.poll(&mut self.dirty) || self.dirty.contains(".nachoignore");
        self.dirty.len().max(usize::from(self.full))
    }
    pub(crate) fn dirty_count(&mut self, a: &Apply, m: &Manifest) -> usize {
        if self.watch.is_active() {
            return self.poll();
        }
        usize::from(self.has_stat_changes(a, m))
    }
    fn has_stat_changes(&self, a: &Apply, m: &Manifest) -> bool {
        let policy = WorkspacePolicy::load(&a.root);
        let mut todo: BTreeSet<String> = match a.fs_list("") {
            Ok(list) => list.into_iter().collect(),
            Err(_) => return true,
        };
        todo.extend(m.entries.keys().cloned());
        while let Some(path) = todo.pop_first() {
            let stamp = match lookup(a, &path) {
                Ok(s) => s,
                Err(e) if skippable(&e) => None,
                Err(_) => return true,
            };
            let dir = stamp.as_ref().is_some_and(|s| s.kind == EntryKind::Dir);
            if !policy.tracks(&path, dir, m.entries.contains_key(&path)) {
                continue;
            }
            if stamp.is_none() != !m.entries.contains_key(&path) {
                if let Some(ref current) = stamp
                    && current.kind == EntryKind::File
                    && a.resolve(&path, false)
                        .and_then(|(d, p)| open_at(&d, &p, false))
                        .is_err_and(|e| skippable(&e))
                {
                    continue;
                }
                return true;
            }
            if let Some(ref current) = stamp
                && self.cache.get(&path).is_none_or(|r| &r.stamp != current)
            {
                return true;
            }
            if dir && let Ok(children) = a.fs_list(&path) {
                todo.extend(children);
            }
        }
        false
    }
    pub fn invalidate(&mut self) {
        self.full = true;
        self.cache.clear()
    }
    fn collect(
        &mut self,
        a: &Apply,
        m: &Manifest,
        policy: &WorkspacePolicy,
        explicit_only: bool,
    ) -> io::Result<BTreeSet<String>> {
        let mut todo = self.drain_dirty();
        if explicit_only {
            let extra: Vec<String> = todo
                .iter()
                .flat_map(|p| {
                    let mut ancestors = Vec::new();
                    let mut cur = p.as_str();
                    while let Some((parent, _)) = cur.rsplit_once('/') {
                        ancestors.push(parent.to_owned());
                        cur = parent;
                    }
                    ancestors
                })
                .collect();
            todo.extend(extra);
        }
        if self.full {
            if self.watch.is_active() {
                self.watch = Watch::start();
                self.watch.add(&a.dir("")?, "");
            }
            todo.extend(a.fs_list("")?);
            todo.extend(m.entries.keys().cloned());
            self.full = false;
        }
        let mut paths = BTreeSet::new();
        while let Some(path) = todo.pop_first() {
            let stamp = match lookup(a, &path) {
                Ok(s) => s,
                Err(e) if skippable(&e) => None,
                Err(e) => return Err(e),
            };
            let dir = stamp.as_ref().is_some_and(|s| s.kind == EntryKind::Dir);
            if !policy.tracks(&path, dir, m.entries.contains_key(&path)) {
                continue;
            }
            if dir {
                if !explicit_only
                    && let Err(e) = self.expand(a, &path, &mut todo)
                    && !skippable(&e)
                {
                    return Err(e);
                }
            } else if m
                .entries
                .get(&path)
                .is_some_and(|e| e.kind == EntryKind::Dir)
            {
                paths.extend(descendants(m, &path));
            }
            paths.insert(path);
        }
        Ok(paths)
    }
    fn expand(&mut self, a: &Apply, path: &str, todo: &mut BTreeSet<String>) -> io::Result<()> {
        if self.watch.is_active() {
            self.watch.add(&a.dir(path)?, path);
        }
        todo.extend(a.fs_list(path)?);
        Ok(())
    }
    fn read(&self, a: &Apply, cas: &Cas, path: &str) -> io::Result<Option<Record>> {
        let Some(stamp) = lookup(a, path)? else {
            return Ok(None);
        };
        if let Some(r) = self.cache.get(path)
            && r.stamp == stamp
        {
            return Ok(Some(r.clone()));
        }
        let (dir, p) = a.resolve(path, false)?;
        let entry = match stamp.kind {
            EntryKind::Dir => cas.ingest(io::empty(), stamp.kind, stamp.mode)?,
            EntryKind::Symlink => cas.ingest(
                rustix::fs::readlinkat(&dir, &p, Vec::new())?.as_bytes(),
                stamp.kind,
                stamp.mode,
            )?,
            EntryKind::File => cas.ingest(
                open_at(&dir, &p, false)?.take(stamp.size),
                stamp.kind,
                stamp.mode,
            )?,
        };
        Ok(Some(Record { stamp, entry }))
    }
    pub(crate) fn scan(
        &mut self,
        a: &Apply,
        m: &Manifest,
        cas: &Cas,
        explicit: bool,
    ) -> io::Result<Vec<crate::rpc::WorkspaceChange>> {
        use crate::rpc::WorkspaceChange;
        let policy = WorkspacePolicy::load(&a.root);
        if self.watch.is_active() {
            self.poll();
        } else if !explicit {
            self.full = true;
        }
        let explicit_only = !self.watch.is_active() && explicit && !self.full;
        let rebuild = self.full;
        let paths = self.collect(a, m, &policy, explicit_only)?;
        self.last_scanned = paths.len();
        if paths.is_empty() && !rebuild {
            return Ok(Vec::new());
        }
        let rows: io::Result<Vec<_>> = paths
            .par_iter()
            .map(|p| match self.read(a, cas, p) {
                Ok(r) => Ok((p, r)),
                Err(e) if skippable(&e) => Ok((p, None)),
                Err(e) => Err(e),
            })
            .collect();
        let mut changes = Vec::new();
        let mut delta = Vec::new();
        for (p, row) in rows? {
            serde_json::to_writer(&mut delta, &(p, &row))?;
            delta.push(b'\n');
            let entry = row.as_ref().map(|r| r.entry.clone());
            if entry.as_ref() != m.entries.get(p) {
                changes.push(WorkspaceChange {
                    path: p.clone(),
                    entry,
                });
            }
            if let Some(r) = row {
                self.cache.insert(p.clone(), r);
            } else {
                self.cache.remove(p);
            }
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        persist(&a.meta, &delta, rebuild)?;
        Ok(changes)
    }
    pub(crate) fn snapshot_baseline(
        &mut self,
        a: &Apply,
        cas: &Cas,
        epoch: u64,
        seq: u64,
    ) -> io::Result<Manifest> {
        self.invalidate();
        let empty = Manifest {
            epoch,
            seq,
            entries: BTreeMap::new(),
        };
        let changes = self.scan(a, &empty, cas, false)?;
        let entries = changes
            .into_iter()
            .filter_map(|c| c.entry.map(|entry| (c.path, entry)))
            .collect();
        Ok(Manifest {
            epoch,
            seq,
            entries,
        })
    }
}
impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}
fn persist(meta: &Path, data: &[u8], rebuild: bool) -> io::Result<()> {
    let path = meta.join("index");
    if rebuild {
        return crate::atomic(&path, data);
    }
    File::options()
        .append(true)
        .create(true)
        .open(path)?
        .write_all(data)
}
