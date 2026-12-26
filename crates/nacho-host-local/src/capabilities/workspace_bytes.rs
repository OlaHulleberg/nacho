use std::fs::File;
use std::io::Read;
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::file_store::{MAX_INLINE_OUTPUT_BYTES, ReadBytesRes};
use nacho_contracts::projects::LocalFsReadReq;
use nacho_kernel::{KernelError, Payload};

#[cfg(unix)]
pub(super) fn open(root: &Path, path: &str) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut file: File = rustix::fs::open(root, flags | OFlags::DIRECTORY, Mode::empty())?.into();
    for part in path.split('/') {
        if part.is_empty() || part.starts_with('.') || part.contains('\\') {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        file = openat(&file, part, flags, Mode::empty())?.into();
    }
    Ok(file)
}

#[cfg(not(unix))]
pub(super) fn open(root: &Path, path: &str) -> std::io::Result<File> {
    let base = root.canonicalize()?;
    let target = base.join(path);
    if !target.starts_with(&base) || target.canonicalize()? != target {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    File::open(target)
}

pub(super) fn read(req: LocalFsReadReq) -> Result<Payload, KernelError> {
    super::resolve_scoped(&req.root, &req.path)?;
    let file = open(Path::new(&req.root), &req.path).map_err(super::io_err)?;
    let meta = file.metadata().map_err(super::io_err)?;
    if !meta.is_file() || meta.len() > MAX_INLINE_OUTPUT_BYTES {
        return Err(KernelError::plugin(
            "invalid_file",
            "Expected a file up to 4 MiB",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_INLINE_OUTPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(super::io_err)?;
    if bytes.len() as u64 != meta.len() {
        return Err(KernelError::plugin(
            "file_changed",
            "File changed during read",
        ));
    }
    Payload::json(&ReadBytesRes {
        bytes_base64: STANDARD.encode(&bytes),
        size_bytes: meta.len(),
    })
}
