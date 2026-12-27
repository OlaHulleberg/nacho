use crate::{
    apply::{Apply, open},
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
    fs::{self, File},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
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
    fn new(m: &fs::Metadata) -> Option<Self> {
        let kind = if m.is_file() {
            EntryKind::File
        } else if m.is_dir() {
            EntryKind::Dir
        } else if m.is_symlink() {
            EntryKind::Symlink
        } else {
            return None;
        };
        Some(Self {
            inode: m.ino(),
            size: m.len(),
            mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
            ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()),
            mode: m.mode() & 0o777,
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
fn absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory
    ) || e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
}
fn lookup(a: &Apply, path: &str) -> io::Result<Option<Stamp>> {
    let (_dir, p) = a.resolve(path, false)?;
    Ok(Stamp::new(&p.symlink_metadata()?))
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
        Self {
            cache: BTreeMap::new(),
            dirty: BTreeSet::new(),
            watch: Watch::start(),
            full: true,
            last_scanned: 0,
        }
    }
    pub(crate) fn load(meta: &Path, m: &Manifest) -> io::Result<Self> {
        use std::io::BufRead;
        let mut index = Self::new();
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
        Ok(index)
    }
    pub fn mark_dirty(&mut self, paths: impl IntoIterator<Item = String>) {
        self.dirty.extend(paths)
    }
    pub fn drain_dirty(&mut self) -> BTreeSet<String> {
        self.poll();
        std::mem::take(&mut self.dirty)
    }
    pub fn poll(&mut self) -> usize {
        self.full |= !self.watch.poll(&mut self.dirty) || self.dirty.contains(".nachoignore");
        self.dirty.len().max(usize::from(self.full))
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
    ) -> io::Result<BTreeSet<String>> {
        let mut todo = self.drain_dirty();
        if self.full {
            self.watch = Watch::start();
            self.watch.add(&a.dir("")?, "");
            todo.extend(a.fs_list("")?);
            todo.extend(m.entries.keys().cloned());
            self.full = false;
        }
        let mut paths = BTreeSet::new();
        while let Some(path) = todo.pop_first() {
            let stamp = match lookup(a, &path) {
                Ok(s) => s,
                Err(e) if absent(&e) => None,
                Err(e) => return Err(e),
            };
            let dir = stamp.as_ref().is_some_and(|s| s.kind == EntryKind::Dir);
            if !policy.tracks(&path, dir, m.entries.contains_key(&path)) {
                continue;
            }
            if dir {
                if let Err(e) = self.expand(a, &path, &mut todo)
                    && !absent(&e)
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
        self.watch.add(&a.dir(path)?, path);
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
        let (_dir, p) = a.resolve(path, false)?;
        let entry = match stamp.kind {
            EntryKind::Dir => cas.ingest(io::empty(), stamp.kind, stamp.mode)?,
            EntryKind::Symlink => cas.ingest(
                fs::read_link(p)?.as_os_str().as_bytes(),
                stamp.kind,
                stamp.mode,
            )?,
            EntryKind::File => {
                cas.ingest(open(&p, false)?.take(stamp.size), stamp.kind, stamp.mode)?
            }
        };
        Ok(Some(Record { stamp, entry }))
    }
    pub(crate) fn scan(
        &mut self,
        a: &Apply,
        m: &Manifest,
        cas: &Cas,
    ) -> io::Result<Vec<crate::rpc::WorkspaceChange>> {
        use crate::rpc::WorkspaceChange;
        let policy = WorkspacePolicy::load(&a.root);
        self.poll();
        let rebuild = self.full;
        let paths = self.collect(a, m, &policy)?;
        self.last_scanned = paths.len();
        if paths.is_empty() && !rebuild {
            return Ok(Vec::new());
        }
        let rows: io::Result<Vec<_>> = paths
            .par_iter()
            .map(|p| match self.read(a, cas, p) {
                Ok(r) => Ok((p, r)),
                Err(e) if absent(&e) => Ok((p, None)),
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
