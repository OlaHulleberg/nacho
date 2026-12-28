#![cfg(unix)]
pub mod apply;
pub mod cas;
pub mod engine;
mod handoff;
pub mod index;
pub mod journal;
pub mod manifest;
pub mod policy;
pub mod rpc;
mod trash;
mod watch;
pub use engine::WorkspaceEngine;
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
};

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

fn atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| invalid("missing parent"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    File::open(dir)?.sync_all()
}
