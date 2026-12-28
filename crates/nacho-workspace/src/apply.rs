use crate::{cas::Cas, invalid, manifest::*, rpc::WorkspaceFsStatRes};
use std::{
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
};

pub struct Apply {
    pub(crate) root: PathBuf,
    pub(crate) meta: PathBuf,
    pub seq: u64,
}

pub(crate) fn validate(path: &str) -> io::Result<()> {
    if path.split('/').any(|s| matches!(s, "" | "." | "..")) || path.contains(['\\', '\0']) {
        return Err(invalid("invalid relative path"));
    }
    Ok(())
}

use rustix::fs::{self as at, AtFlags, CWD, FileType, Mode, OFlags};

pub(crate) fn open(path: &Path, dir: bool) -> io::Result<File> {
    open_at(CWD, path, dir)
}
pub(crate) fn open_at(parent: impl std::os::fd::AsFd, path: &Path, dir: bool) -> io::Result<File> {
    let mut flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::RDONLY;
    if dir {
        flags |= OFlags::DIRECTORY;
    }
    Ok(at::openat(parent, path, flags, Mode::empty())?.into())
}
pub(crate) fn kind(m: &at::Stat) -> Option<EntryKind> {
    match FileType::from_raw_mode(m.st_mode) {
        FileType::RegularFile => Some(EntryKind::File),
        FileType::Directory => Some(EntryKind::Dir),
        FileType::Symlink => Some(EntryKind::Symlink),
        _ => None,
    }
}
pub(crate) fn stat(dir: &File, path: &Path) -> io::Result<WorkspaceFsStatRes> {
    let m = at::statat(dir, path, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(WorkspaceFsStatRes {
        kind: kind(&m).ok_or_else(|| invalid("unsupported file type"))?,
        size: m.st_size as u64,
        mode: (m.st_mode & 0o777) as _,
    })
}
pub(crate) fn names(dir: &File) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for item in at::Dir::read_from(dir)? {
        let item = item?;
        let Ok(name) = item.file_name().to_str() else {
            continue;
        };
        if !matches!(name, "." | "..") {
            names.push(name.to_owned())
        }
    }
    Ok(names)
}
struct Temp<'a> {
    parent: &'a File,
    owned: bool,
    name: String,
}
impl<'a> Temp<'a> {
    fn new(parent: &'a File) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            parent,
            owned: false,
            name: format!(".nacho-tmp-{}-{seq}", std::process::id()),
        }
    }
    fn create_file(parent: &'a File) -> io::Result<(Self, File)> {
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::WRONLY;
        for _ in 0..64 {
            let mut tmp = Self::new(parent);
            match at::openat(parent, tmp.name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                Ok(fd) => {
                    tmp.owned = true;
                    return Ok((tmp, File::from(fd)));
                }
                Err(rustix::io::Errno::EXIST) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "temporary file collision",
        ))
    }
    fn create_symlink(parent: &'a File, target: &std::ffi::OsStr) -> io::Result<Self> {
        for _ in 0..64 {
            let mut tmp = Self::new(parent);
            match at::symlinkat(target, parent, tmp.name.as_str()) {
                Ok(()) => {
                    tmp.owned = true;
                    return Ok(tmp);
                }
                Err(rustix::io::Errno::EXIST) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "temporary symlink collision",
        ))
    }
    fn install(mut self, path: &Path) -> io::Result<()> {
        at::renameat(self.parent, self.name.as_str(), self.parent, path)?;
        self.owned = false;
        self.parent.sync_all()
    }
}
impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if !self.owned {
            return;
        }
        let _ = at::unlinkat(self.parent, self.name.as_str(), AtFlags::empty());
    }
}

impl Apply {
    pub fn new(root: &Path, meta: &Path, seq: u64) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        fs::create_dir_all(meta)?;
        let root = root.canonicalize()?;
        let meta = meta.canonicalize()?;
        if meta.starts_with(&root) {
            return Err(invalid("metadata must be outside workspace"));
        }
        Ok(Self { root, meta, seq })
    }
    fn trash(&self, dir: &File, path: &Path, rel: &str) -> io::Result<()> {
        let base = self.meta.join("trash").join(self.seq.to_string());
        fs::create_dir_all(&base)?;
        let mut parent = base.clone();
        let mut parts = rel.split('/').peekable();
        while let Some(name) = parts.next() {
            let dst = parent.join(name);
            if parts.peek().is_none() {
                if dst.symlink_metadata().is_err() {
                    return crate::trash::move_entry(dir, path, &dst);
                }
                break;
            }
            if fs::create_dir(&dst).is_err() && !dst.symlink_metadata().is_ok_and(|s| s.is_dir()) {
                break;
            }
            parent = dst;
        }
        crate::trash::move_entry(dir, path, &tempfile::tempdir_in(base)?.keep().join("entry"))
    }
    fn directory(&self, dir: &File, path: &Path, rel: &str) -> io::Result<File> {
        if let Ok(dir) = open_at(dir, path, true) {
            return Ok(dir);
        }
        if at::statat(dir, path, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
            self.trash(dir, path, rel)?;
        }
        at::mkdirat(dir, path, Mode::RWXU)?;
        open_at(dir, path, true)
    }
    pub(crate) fn resolve(&self, rel: &str, create: bool) -> io::Result<(File, PathBuf)> {
        validate(rel)?;
        let mut dir = open(&self.root, true)?;
        let mut prefix = String::new();
        let mut parts = rel.split('/').peekable();
        while let Some(name) = parts.next() {
            let path = PathBuf::from(name);
            if parts.peek().is_none() {
                return Ok((dir, path));
            }
            prefix.push_str(name);
            dir = if create {
                self.directory(&dir, &path, &prefix)?
            } else {
                open_at(&dir, &path, true)?
            };
            prefix.push('/');
        }
        Err(invalid("empty path"))
    }
    fn replace(
        &self,
        rel: &str,
        mode: Option<u32>,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        let (dir, path) = self.resolve(rel, true)?;
        let (tmp, mut file) = Temp::create_file(&dir)?;
        write(&mut file)?;
        let existing = stat(&dir, &path).ok();
        let mode = mode
            .or_else(|| {
                existing
                    .as_ref()
                    .filter(|s| s.kind == EntryKind::File)
                    .map(|s| s.mode)
            })
            .unwrap_or(0o644);
        file.set_permissions(Permissions::from_mode(mode & 0o777))?;
        file.sync_all()?;
        if existing.is_some_and(|s| s.kind == EntryKind::Dir) {
            self.trash(&dir, &path, rel)?;
        }
        tmp.install(&path)
    }
    pub fn fs_write(&self, rel: &str, data: &[u8], mode: Option<u32>) -> io::Result<()> {
        self.replace(rel, mode, |f| f.write_all(data))
    }
    pub fn fs_edit(&self, rel: &str, old: &str, new: &str) -> io::Result<bool> {
        let data = self.fs_read(rel)?;
        let text = std::str::from_utf8(&data).map_err(|_| invalid("invalid text"))?;
        if !text.contains(old) {
            return Ok(false);
        }
        self.fs_write(rel, text.replacen(old, new, 1).as_bytes(), None)?;
        Ok(true)
    }
    pub fn fs_delete(&self, rel: &str) -> io::Result<()> {
        let result = self.resolve(rel, false).and_then(|(dir, path)| {
            self.trash(&dir, &path, rel)?;
            dir.sync_all()
        });
        match result {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(())
            }
            other => other,
        }
    }
    pub fn fs_stat(&self, rel: &str) -> io::Result<WorkspaceFsStatRes> {
        let (dir, path) = self.resolve(rel, false)?;
        stat(&dir, &path)
    }
    pub fn fs_read(&self, rel: &str) -> io::Result<Vec<u8>> {
        let (dir, path) = self.resolve(rel, false)?;
        let mut file = open_at(&dir, &path, false)?;
        if !file.metadata()?.is_file() {
            return Err(invalid("not a file"));
        }
        let mut data = Vec::new();
        io::Read::read_to_end(&mut file, &mut data)?;
        Ok(data)
    }
    pub(crate) fn dir(&self, rel: &str) -> io::Result<File> {
        if rel.is_empty() {
            return open(&self.root, true);
        }
        let (dir, path) = self.resolve(rel, false)?;
        open_at(&dir, &path, true)
    }
    pub fn fs_list(&self, rel: &str) -> io::Result<Vec<String>> {
        let dir = self.dir(rel)?;
        let mut paths = Vec::new();
        for name in names(&dir)? {
            paths.push(if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            });
        }
        paths.sort();
        Ok(paths)
    }
    fn install(&self, cas: &Cas, rel: &str, e: &ManifestEntry) -> io::Result<()> {
        match e.kind {
            EntryKind::File => self.replace(rel, Some(e.mode), |f| cas.restore(e, f)),
            EntryKind::Dir => {
                let (dir, path) = self.resolve(rel, true)?;
                self.directory(&dir, &path, rel)?;
                Ok(())
            }
            EntryKind::Symlink => {
                let mut bytes = Vec::new();
                cas.restore(e, &mut bytes)?;
                let (dir, path) = self.resolve(rel, true)?;
                let tmp = Temp::create_symlink(&dir, std::ffi::OsStr::from_bytes(&bytes))?;
                if stat(&dir, &path).is_ok_and(|m| m.kind == EntryKind::Dir) {
                    self.trash(&dir, &path, rel)?;
                }
                tmp.install(&path)
            }
        }
    }
    pub fn verify_manifest(&self, cas: &Cas, m: &Manifest) -> io::Result<()> {
        for (rel, e) in &m.entries {
            validate(rel)?;
            for parent in Path::new(rel).ancestors().skip(1) {
                if parent
                    .to_str()
                    .and_then(|p| m.entries.get(p))
                    .is_some_and(|p| p.kind != EntryKind::Dir)
                {
                    return Err(invalid("invalid manifest tree"));
                }
            }
            if e.kind != EntryKind::Dir {
                cas.restore(e, io::sink())?;
            }
        }
        Ok(())
    }
    pub fn materialize_manifest(&self, cas: &Cas, m: &Manifest) -> io::Result<()> {
        self.verify_manifest(cas, m)?;
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            for rel in self.fs_list(&dir)? {
                if rel == ".git" || rel.ends_with("/.git") {
                    continue;
                }
                let prefix = format!("{rel}/");
                let needed = m
                    .entries
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|(k, _)| k.starts_with(&prefix));
                if !needed && !m.entries.contains_key(&rel) {
                    self.fs_delete(&rel)?;
                } else if self.fs_stat(&rel).is_ok_and(|s| s.kind == EntryKind::Dir)
                    && (needed
                        || m.entries
                            .get(&rel)
                            .is_some_and(|e| e.kind == EntryKind::Dir))
                {
                    dirs.push(rel);
                }
            }
        }
        self.apply_manifest_entries(cas, m)
    }
    pub fn overlay_manifest(&self, cas: &Cas, m: &Manifest) -> io::Result<()> {
        self.verify_manifest(cas, m)?;
        self.apply_manifest_entries(cas, m)
    }
    fn apply_manifest_entries(&self, cas: &Cas, m: &Manifest) -> io::Result<()> {
        for (rel, e) in &m.entries {
            self.install(cas, rel, e)?;
        }
        for (rel, e) in m.entries.iter().rev() {
            if e.kind == EntryKind::Dir {
                self.dir(rel)?
                    .set_permissions(Permissions::from_mode(e.mode & 0o777))?;
            }
        }
        Ok(())
    }
}
