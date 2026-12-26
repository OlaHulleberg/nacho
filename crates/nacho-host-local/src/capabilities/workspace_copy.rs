use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::file_store::{MAX_INLINE_OUTPUT_BYTES, MAX_OUTPUT_FILE_BYTES, ReadBytesRes};
use nacho_kernel::{KernelError, Payload};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(untagged)]
enum Source {
    File { root: String, path: String },
    Inline(ReadBytesRes),
}

#[derive(Deserialize)]
struct Request {
    source: Source,
    root: String,
    path: String,
}

fn validate(path: &str) -> io::Result<()> {
    if path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| p.is_empty() || p.starts_with('.'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn source(input: Source) -> io::Result<(Box<dyn Read>, u64)> {
    match input {
        Source::File { root, path } => {
            validate(&path)?;
            let file = super::binary::open(Path::new(&root), &path)?;
            let info = file.metadata()?;
            if !info.is_file() || info.len() > MAX_OUTPUT_FILE_BYTES {
                return Err(io::Error::other("Expected a regular file up to 512 MiB"));
            }
            Ok((Box::new(file), info.len()))
        }
        Source::Inline(data) => {
            if data.size_bytes > MAX_INLINE_OUTPUT_BYTES
                || data.bytes_base64.len() != 4 * (data.size_bytes as usize).div_ceil(3)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let bytes = STANDARD
                .decode(data.bytes_base64)
                .map_err(io::Error::other)?;
            Ok((Box::new(io::Cursor::new(bytes)), data.size_bytes))
        }
    }
}

#[cfg(unix)]
fn create(root: &Path, path: &str) -> io::Result<(File, impl FnOnce())> {
    use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, openat, unlinkat};
    use rustix::io::Errno;

    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = rustix::fs::open(root, flags | OFlags::RDONLY, Mode::empty())?;
    let mut parts = path.split('/');
    let name = parts
        .next_back()
        .ok_or(io::ErrorKind::InvalidInput)?
        .to_owned();
    for part in parts {
        match mkdirat(&parent, part, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        parent = openat(&parent, part, flags | OFlags::RDONLY, Mode::empty())?;
    }
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = openat(&parent, name.as_str(), flags, Mode::RUSR | Mode::WUSR)?;
    Ok((file.into(), move || {
        let _ = unlinkat(parent, name, AtFlags::empty());
    }))
}

#[cfg(not(unix))]
fn create(root: &Path, path: &str) -> io::Result<(File, impl FnOnce())> {
    let mut target = root.canonicalize()?;
    let mut parts = path.split('/');
    let name = parts.next_back().ok_or(io::ErrorKind::InvalidInput)?;
    for part in parts {
        target.push(part);
        if !target.try_exists()? {
            std::fs::create_dir(&target)?;
        }
        if target.canonicalize()? != target {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    target.push(name);
    let file = File::create_new(&target)?;
    Ok((file, move || {
        let _ = std::fs::remove_file(target);
    }))
}

pub(super) fn run(input: Payload) -> Result<Payload, KernelError> {
    let req: Request = input.parse_json()?;
    validate(&req.path).map_err(super::io_err)?;
    let (file, size) = source(req.source).map_err(super::io_err)?;
    let (mut output, cleanup) = create(Path::new(&req.root), &req.path).map_err(super::io_err)?;
    let copied = io::copy(&mut file.take(size + 1), &mut output);
    drop(output);
    if !matches!(copied, Ok(n) if n == size) {
        cleanup();
        return Err(KernelError::plugin(
            "copy_failed",
            "File changed or copy interrupted",
        ));
    }
    Payload::json(&size)
}
