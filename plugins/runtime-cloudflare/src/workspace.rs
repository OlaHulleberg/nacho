use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::exec::RepoHydration;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub type Files = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    sha256: String,
    size: usize,
}

impl Stamp {
    pub fn new(content: &str) -> Self {
        Self {
            sha256: format!("{:x}", Sha256::digest(content.as_bytes())),
            size: content.len(),
        }
    }
}

pub fn stamps(files: &Files) -> BTreeMap<String, Stamp> {
    files
        .iter()
        .map(|(k, v)| (k.clone(), Stamp::new(v)))
        .collect()
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub revision: String,
    pub files: Files,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub revision: String,
    pub staged: BTreeMap<String, Stamp>,
}

impl Batch {
    pub fn ack(&self) -> Ack {
        Ack {
            revision: self.revision.clone(),
            staged: stamps(&self.files),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub revision: String,
    pub parent: String,
    pub project: String,
    pub files: BTreeMap<String, Stamp>,
    pub deleted_files: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Commit {
    pub manifest: Receipt,
    pub hydration: Option<RepoHydration>,
}

impl Commit {
    pub fn revision(&self, session: &str) -> Result<String, serde_json::Error> {
        let m = &self.manifest;
        let data = serde_json::to_vec(&(
            session,
            &m.parent,
            &m.project,
            &m.files,
            &m.deleted_files,
            &self.hydration,
        ))?;
        Ok(format!("{:x}", Sha256::digest(data)))
    }
}

pub fn valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && !path
            .split('/')
            .any(|p| matches!(p, "" | "." | ".." | ".git"))
}
