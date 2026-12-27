use crate::{cas::Cas, invalid, manifest::*, rpc::WorkspaceFsStatRes};
use std::{
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt, symlink},
        io::AsRawFd,
    },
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

pub(crate) fn fd_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

pub(crate) fn open(path: &Path, dir: bool) -> io::Result<File> {
    use rustix::fs::OFlags;
    let mut flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
    if dir {
        flags |= OFlags::DIRECTORY;
    }
    File::options()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
}

pub(crate) fn stat(path: &Path) -> io::Result<WorkspaceFsStatRes> {
    let m = path.symlink_metadata()?;
    let kind = if m.is_dir() {
        EntryKind::Dir
    } else if m.is_symlink() {
        EntryKind::Symlink
    } else if m.is_file() {
        EntryKind::File
    } else {
        return Err(invalid("unsupported file type"));
    };
    Ok(WorkspaceFsStatRes {
        kind,
        size: m.len(),
        mode: m.permissions().mode() & 0o777,
    })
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
    fn trash(&self, path: &Path, rel: &str) -> io::Result<()> {
        let base = self.meta.join("trash").join(self.seq.to_string());
        fs::create_dir_all(&base)?;
        let mut parent = base.clone();
        let mut parts = rel.split('/').peekable();
        while let Some(name) = parts.next() {
            let dst = parent.join(name);
            if parts.peek().is_none() {
                if dst.symlink_metadata().is_err() {
                    return crate::trash::move_entry(path, &dst);
                }
                break;
            }
            if fs::create_dir(&dst).is_err() && !dst.symlink_metadata().is_ok_and(|s| s.is_dir()) {
                break;
            }
            parent = dst;
        }
        crate::trash::move_entry(path, &tempfile::tempdir_in(base)?.keep().join("entry"))
    }
    fn directory(&self, path: &Path, rel: &str) -> io::Result<File> {
        if let Ok(dir) = open(path, true) {
            return Ok(dir);
        }
        if path.symlink_metadata().is_ok() {
            self.trash(path, rel)?;
        }
        fs::create_dir(path)?;
        open(path, true)
    }
    pub(crate) fn resolve(&self, rel: &str, create: bool) -> io::Result<(File, PathBuf)> {
        validate(rel)?;
        let mut dir = open(&self.root, true)?;
        let mut prefix = String::new();
        let mut parts = rel.split('/').peekable();
        while let Some(name) = parts.next() {
            let path = fd_path(&dir).join(name);
            if parts.peek().is_none() {
                return Ok((dir, path));
            }
            prefix.push_str(name);
            dir = if create {
                self.directory(&path, &prefix)?
            } else {
                open(&path, true)?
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
        let mut tmp = tempfile::Builder::new()
            .prefix(".nacho-tmp-")
            .tempfile_in(fd_path(&dir))?;
        write(tmp.as_file_mut())?;
        let existing = stat(&path).ok();
        let mode = mode
            .or_else(|| {
                existing
                    .as_ref()
                    .filter(|s| s.kind == EntryKind::File)
                    .map(|s| s.mode)
            })
            .unwrap_or(0o644);
        tmp.as_file()
            .set_permissions(Permissions::from_mode(mode & 0o777))?;
        tmp.as_file().sync_all()?;
        if existing.is_some_and(|s| s.kind == EntryKind::Dir) {
            self.trash(&path, rel)?;
        }
        tmp.persist(path)?;
        dir.sync_all()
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
            self.trash(&path, rel)?;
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
        let (_dir, path) = self.resolve(rel, false)?;
        stat(&path)
    }
    pub fn fs_read(&self, rel: &str) -> io::Result<Vec<u8>> {
        let (_dir, path) = self.resolve(rel, false)?;
        let mut file = open(&path, false)?;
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
        let (_parent, path) = self.resolve(rel, false)?;
        open(&path, true)
    }
    pub fn fs_list(&self, rel: &str) -> io::Result<Vec<String>> {
        let dir = self.dir(rel)?;
        let mut paths = Vec::new();
        for item in fs::read_dir(fd_path(&dir))? {
            let name = item?
                .file_name()
                .into_string()
                .map_err(|_| invalid("invalid name"))?;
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
                let (_parent, path) = self.resolve(rel, true)?;
                self.directory(&path, rel)?;
                Ok(())
            }
            EntryKind::Symlink => {
                let mut bytes = Vec::new();
                cas.restore(e, &mut bytes)?;
                let (dir, path) = self.resolve(rel, true)?;
                let tmp = tempfile::tempdir_in(fd_path(&dir))?;
                let source = tmp.path().join("link");
                symlink(std::ffi::OsStr::from_bytes(&bytes), &source)?;
                if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    self.trash(&path, rel)?;
                }
                fs::rename(source, path)?;
                dir.sync_all()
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
                let prefix = format!("{rel}/");
                let needed = m
                    .entries
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|(k, _)| k.starts_with(&prefix));
                if !needed && !m.entries.contains_key(&rel) {
                    self.fs_delete(&rel)?;
                } else if self.fs_stat(&rel)?.kind == EntryKind::Dir
                    && (needed
                        || m.entries
                            .get(&rel)
                            .is_some_and(|e| e.kind == EntryKind::Dir))
                {
                    dirs.push(rel);
                }
            }
        }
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
