use crate::{
    invalid,
    manifest::{Manifest, advance},
    rpc::WorkspaceCommit,
};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    path::Path,
};
pub struct Journal {
    file: File,
    base: Manifest,
    commits: Vec<WorkspaceCommit>,
}
impl Journal {
    pub fn open(meta: &Path, seed: Manifest) -> io::Result<Self> {
        let dir = meta.join("journal");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.wal", seed.epoch));
        if !path.exists() {
            let mut bytes = serde_json::to_vec(&seed)?;
            bytes.push(b'\n');
            crate::atomic(&path, &bytes)?;
        }
        let file = File::options().read(true).append(true).open(path)?;
        file.try_lock()?;
        let mut reader = BufReader::new(&file);
        let mut row = Vec::new();
        reader.read_until(b'\n', &mut row)?;
        let base: Manifest = serde_json::from_slice(&row)?;
        let mut offset = row.len() as u64;
        let mut commits = Vec::new();
        let mut head = base.seq;
        loop {
            row.clear();
            if reader.read_until(b'\n', &mut row)? == 0 {
                break;
            }
            if !row.ends_with(b"\n") {
                file.set_len(offset)?;
                file.sync_all()?;
                break;
            }
            let commit: WorkspaceCommit = serde_json::from_slice(&row)?;
            if commit.parent_seq != head || commit.seq != head + 1 || commit.epoch != base.epoch {
                return Err(invalid("broken journal"));
            }
            head = commit.seq;
            commits.push(commit);
            offset += row.len() as u64;
        }
        Ok(Self {
            file,
            base,
            commits,
        })
    }
    pub(crate) fn base(&self) -> &Manifest {
        &self.base
    }
    pub fn head(&self) -> u64 {
        self.commits.last().map_or(self.base.seq, |c| c.seq)
    }
    pub fn append(&mut self, c: WorkspaceCommit) -> io::Result<()> {
        if c.epoch != self.base.epoch || c.parent_seq != self.head() || c.seq != self.head() + 1 {
            return Err(invalid("invalid commit"));
        }
        let mut bytes = serde_json::to_vec(&c)?;
        bytes.push(b'\n');
        let before = self.file.metadata()?.len();
        if let Err(err) = self
            .file
            .write_all(&bytes)
            .and_then(|()| self.file.sync_all())
        {
            self.file.set_len(before)?;
            self.file.sync_all()?;
            return Err(err);
        }
        self.commits.push(c);
        Ok(())
    }
    pub fn changes_since(&self, seq: u64) -> &[WorkspaceCommit] {
        &self.commits[self.commits.partition_point(|c| c.seq <= seq)..]
    }
    pub fn replay(&self) -> Manifest {
        let mut m = self.base.clone();
        for c in &self.commits {
            advance(&mut m, c)
        }
        m
    }
}
