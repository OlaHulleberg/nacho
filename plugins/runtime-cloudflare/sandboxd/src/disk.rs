use crate::state::AppState;
use rustix::fs::{AtFlags, Dir, Mode, OFlags, open, openat, unlinkat};
use std::ffi::CString;
use std::os::fd::{AsFd, OwnedFd};

pub fn ensure_headroom(state: &AppState) {
    let root = &state.cargo_home;
    if root.starts_with("/persist")
        || !root.is_absolute()
        || !root.canonicalize().is_ok_and(|p| p == *root)
    {
        return;
    }
    let Ok(stats) = rustix::fs::statvfs(root) else {
        return;
    };
    if stats.f_bavail.saturating_mul(stats.f_frsize) < 1 << 30 {
        let _ = prune_registry(root);
    }
}

fn directory(parent: impl AsFd, name: &str) -> rustix::io::Result<OwnedFd> {
    openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )
}

fn prune_registry(root: &std::path::Path) -> rustix::io::Result<()> {
    let home = open("/", OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?;
    let home = root.iter().skip(1).try_fold(home, |parent, name| {
        directory(parent, name.to_str().ok_or(rustix::io::Errno::INVAL)?)
    })?;
    let cache = directory(directory(&home, "registry")?, "cache")?;
    for item in Dir::read_from(&cache)? {
        let item = item?;
        if let Some(index) = item
            .file_name()
            .to_str()
            .ok()
            .filter(|s| s.starts_with("index.crates.io-") || s.starts_with("github.com-"))
        {
            let dir = directory(&cache, index)?;
            let files = archives(&dir)?;
            for name in files {
                unlinkat(&dir, name.as_c_str(), AtFlags::empty())?;
            }
        }
    }
    Ok(())
}

fn archives(dir: &OwnedFd) -> rustix::io::Result<Vec<CString>> {
    use std::io::Read;
    let mut files = Vec::new();
    for item in Dir::read_from(dir)? {
        let item = item?;
        let name = item.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if !name.to_bytes().ends_with(b".crate")
            || item.file_type() != rustix::fs::FileType::RegularFile
        {
            return Ok(Vec::new());
        }
        let fd = openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
        let mut magic = [0; 3];
        if std::fs::File::from(fd).read_exact(&mut magic).is_err() || magic != [31, 139, 8] {
            return Ok(Vec::new());
        }
        files.push(name.to_owned());
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_prune_rejects_mixed_and_linked_trees() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let cache = root.path().join("registry/cache/index.crates.io-a");
        std::fs::create_dir_all(cache.join(".git"))?;
        let file = cache.join("generated-1.0.0.crate");
        std::fs::write(&file, [31, 139, 8])?;
        prune_registry(root.path())?;
        assert!(file.exists());
        std::fs::remove_dir(cache.join(".git"))?;
        std::fs::write(cache.join("main.rs"), "source")?;
        prune_registry(root.path())?;
        assert!(file.exists());
        std::fs::remove_file(cache.join("main.rs"))?;
        std::os::unix::fs::symlink(root.path(), cache.join("link"))?;
        prune_registry(root.path())?;
        assert!(file.exists());
        std::fs::remove_file(cache.join("link"))?;
        prune_registry(root.path())?;
        assert!(!file.exists());
        Ok(())
    }
}
