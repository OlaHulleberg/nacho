use crate::{
    atomic, invalid,
    manifest::{EntryKind, ManifestEntry},
};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
pub const CHUNK: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct Cas(PathBuf);
pub fn hash(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}
impl Cas {
    pub fn new(meta: &Path) -> Self {
        Self(meta.join("blobs"))
    }
    fn path(&self, key: &str) -> io::Result<PathBuf> {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("invalid hash"));
        }
        Ok(self.0.join(&key[..2]).join(key))
    }
    pub fn get(&self, key: &str) -> io::Result<Vec<u8>> {
        let data = fs::read(self.path(key)?)?;
        if hash(&data) != key {
            return Err(invalid("corrupt blob"));
        }
        Ok(data)
    }
    pub fn put(&self, key: &str, data: &[u8]) -> io::Result<()> {
        if hash(data) != key {
            return Err(invalid("hash mismatch"));
        }
        let path = self.path(key)?;
        if self.get(key).is_ok() {
            return Ok(());
        }
        fs::create_dir_all(self.0.join(&key[..2]))?;
        atomic(&path, data)
    }
    pub fn ingest(
        &self,
        mut reader: impl Read,
        kind: EntryKind,
        mode: u32,
    ) -> io::Result<ManifestEntry> {
        let mut sum = blake3::Hasher::new();
        let mut chunks = Vec::new();
        let mut size = 0;
        let mut data = Vec::new();
        loop {
            data.clear();
            reader.by_ref().take(CHUNK as u64).read_to_end(&mut data)?;
            size += data.len() as u64;
            if data.is_empty() && size > 0 {
                break;
            }
            sum.update(&data);
            let key = hash(&data);
            if kind != EntryKind::Dir {
                self.put(&key, &data)?;
            }
            chunks.push(key);
            if data.len() < CHUNK {
                break;
            }
        }
        if chunks.len() == 1 {
            chunks.clear()
        }
        Ok(ManifestEntry {
            kind,
            mode,
            size,
            hash: sum.finalize().to_hex().to_string(),
            chunks,
        })
    }
    pub fn restore(&self, e: &ManifestEntry, mut out: impl Write) -> io::Result<()> {
        let mut sum = blake3::Hasher::new();
        let keys = if e.chunks.is_empty() {
            std::slice::from_ref(&e.hash)
        } else {
            &e.chunks
        };
        for key in keys {
            let data = self.get(key)?;
            sum.update(&data);
            out.write_all(&data)?;
        }
        if sum.count() != e.size || sum.finalize().to_hex().as_str() != e.hash {
            return Err(invalid("invalid content"));
        }
        Ok(())
    }
}
