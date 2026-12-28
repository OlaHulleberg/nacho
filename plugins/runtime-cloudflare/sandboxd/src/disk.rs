use crate::state::AppState;
use rustix::fs::{AtFlags, Dir, Mode, OFlags, open, openat, unlinkat};
use std::ffi::CString;
use std::os::fd::{AsFd, OwnedFd};

pub fn ensure_headroom(state: &AppState) {
    static PRUNING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_guard) = PRUNING.try_lock() else {
        return;
    };
    let root = &state.cargo_home;
    if root.starts_with("/persist")
        || root.starts_with(&state.workspace_dir)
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
    let dir = openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    if rustix::fs::statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW).err()
        != Some(rustix::io::Errno::NOENT)
    {
        return Err(rustix::io::Errno::PERM);
    }
    Ok(dir)
}

fn prune_registry(root: &std::path::Path) -> rustix::io::Result<()> {
    let home = open("/", OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?;
    let home = root.iter().skip(1).try_fold(home, |parent, name| {
        directory(parent, name.to_str().ok_or(rustix::io::Errno::INVAL)?)
    })?;
    let cache = directory(directory(&home, "registry")?, "cache")?;
    for item in Dir::read_from(&cache)? {
        let item = item?;
        if let Some(index) = item.file_name().to_str().ok().filter(|s| {
            s.strip_prefix("index.crates.io-")
                .or_else(|| s.strip_prefix("github.com-"))
                .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        }) {
            let dir = directory(&cache, index)?;
            let files = archives(&dir)?;
            for name in files {
                prune_candidate(&cache, &dir, &name)?;
            }
        }
    }
    Ok(())
}

fn archives(dir: &OwnedFd) -> rustix::io::Result<Vec<CString>> {
    let mut files = Vec::new();
    for item in Dir::read_from(dir)? {
        let item = item?;
        let name = item.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if item.file_type() == rustix::fs::FileType::Directory
            && name
                .to_bytes()
                .strip_prefix(b".prune-")
                .is_some_and(|s| s.len() == 16 && s.iter().all(u8::is_ascii_hexdigit))
        {
            continue;
        }
        if !name.to_bytes().ends_with(b".crate")
            || item.file_type() != rustix::fs::FileType::RegularFile
        {
            return Ok(Vec::new());
        }
        files.push(name.to_owned());
    }
    Ok(files)
}

fn prune_candidate(
    cache: &OwnedFd,
    dir: &OwnedFd,
    name: &std::ffi::CStr,
) -> rustix::io::Result<()> {
    use rustix::fs::{RenameFlags, mkdirat, renameat_with};
    let nonce = getrandom::u64().map_err(|_| rustix::io::Errno::IO)?;
    let stage_name = format!(".prune-{nonce:016x}");
    mkdirat(cache, stage_name.as_str(), Mode::RWXU)?;
    let stage = directory(cache, &stage_name)?;
    renameat_with(dir, name, &stage, "archive", RenameFlags::NOREPLACE)?;
    let valid = name
        .to_str()
        .ok()
        .and_then(|s| s.strip_suffix(".crate"))
        .is_some_and(|package| validate(&stage, package).is_ok());
    if valid {
        unlinkat(&stage, "archive", AtFlags::empty())?;
    } else {
        renameat_with(&stage, "archive", dir, name, RenameFlags::NOREPLACE)?;
    }
    unlinkat(cache, stage_name.as_str(), AtFlags::REMOVEDIR)
}

fn matches_package(mut entry: impl std::io::Read, package: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Manifest {
        package: Package,
    }
    #[derive(serde::Deserialize)]
    struct Package {
        name: String,
        version: String,
    }
    let mut text = String::new();
    if entry.read_to_string(&mut text).is_err() {
        return false;
    }
    let Ok(Manifest {
        package: Package { name, version },
    }) = toml::from_str(&text)
    else {
        return false;
    };
    !name.is_empty() && !version.is_empty() && format!("{name}-{version}") == package
}

fn validate(stage: &OwnedFd, package: &str) -> std::io::Result<()> {
    use std::io::{ErrorKind, Read};
    let file = std::fs::File::from(openat(
        stage,
        "archive",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() || !package.contains('-') {
        return Err(ErrorKind::InvalidData.into());
    }
    let limit = 128 * 1024 * 1024;
    let stream = flate2::bufread::GzDecoder::new(std::io::BufReader::new(file)).take(limit);
    let mut archive = tar::Archive::new(stream);
    let mut manifest = false;
    for item in archive.entries()? {
        let entry = item?;
        let path = entry.path()?;
        let relative = path
            .strip_prefix(package)
            .map_err(|_| ErrorKind::InvalidData)?;
        if !relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if entry.header().entry_type().is_dir() {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            return Err(ErrorKind::InvalidData.into());
        }
        if relative == std::path::Path::new("Cargo.toml") {
            if manifest || entry.size() > 1024 * 1024 || !matches_package(entry, package) {
                return Err(ErrorKind::InvalidData.into());
            }
            manifest = true;
        }
    }
    let mut stream = archive.into_inner();
    std::io::copy(&mut stream, &mut std::io::sink())?;
    if !manifest || stream.limit() == 0 || stream.into_inner().into_inner().bytes().next().is_some()
    {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(file: &std::path::Path, data: &str) -> std::io::Result<()> {
        let encoder =
            flate2::write::GzEncoder::new(std::fs::File::create(file)?, Default::default());
        let mut tar = tar::Builder::new(encoder);
        let mut dir = tar::Header::new_gnu();
        dir.set_entry_type(tar::EntryType::Directory);
        dir.set_size(0);
        dir.set_cksum();
        tar.append_data(&mut dir, "generated-1.0.0/src/", std::io::empty())?;
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_cksum();
        tar.append_data(&mut header, "generated-1.0.0/Cargo.toml", data.as_bytes())?;
        tar.into_inner()?.finish()?;
        Ok(())
    }

    #[test]
    fn cache_prune_rejects_mixed_and_linked_trees() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let cache = root
            .path()
            .join("registry/cache/index.crates.io-0123456789abcdef");
        std::fs::create_dir_all(cache.join(".git"))?;
        std::fs::create_dir(cache.join(".prune-deadbeefdeadbeef"))?;
        let file = cache.join("generated-1.0.0.crate");
        std::fs::write(&file, [31, 139, 8])?;
        let _ = prune_registry(root.path());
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
        assert!(file.exists());
        for manifest in [
            "[package]",
            "[package]\nname='other'\nversion='1.0.0'",
            "[package]\nname='generated'\nversion='1.0.1'",
        ] {
            fixture(&file, manifest)?;
            prune_registry(root.path())?;
            assert!(file.exists());
        }
        fixture(&file, "[package]\nname='generated'\nversion='1.0.0'")?;
        std::fs::create_dir(root.path().join(".git"))?;
        let _ = prune_registry(root.path());
        assert!(file.exists());
        std::fs::remove_dir(root.path().join(".git"))?;
        prune_registry(root.path())?;
        assert!(!file.exists());
        Ok(())
    }
}
