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
            sha256: hex_lower(Sha256::digest(content.as_bytes())),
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl Commit {
    pub fn revision(&self, session: &str) -> Result<String, serde_json::Error> {
        let m = &self.manifest;
        let data = match &self.origin {
            Some(origin) => serde_json::to_vec(&(
                session,
                &m.parent,
                &m.project,
                &m.files,
                &m.deleted_files,
                &self.hydration,
                origin,
            ))?,
            None => serde_json::to_vec(&(
                session,
                &m.parent,
                &m.project,
                &m.files,
                &m.deleted_files,
                &self.hydration,
            ))?,
        };
        Ok(hex_lower(Sha256::digest(data)))
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn normalize_github_origin(raw: &str) -> Option<String> {
    let input = raw.trim();
    if input.is_empty()
        || input.len() > 512
        || input
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '?' | '#' | '\\'))
        || input.contains("..")
        || input.to_ascii_lowercase().contains("%2")
    {
        return None;
    }
    let path = if let Some(rest) = input.strip_prefix("https://") {
        let (authority, path) = rest.split_once('/')?;
        if authority != "github.com" || authority.contains('@') {
            return None;
        }
        path
    } else if let Some(path) = input.strip_prefix("git@github.com:") {
        path
    } else {
        let rest = input.strip_prefix("ssh://")?;
        let (authority, path) = rest.split_once('/')?;
        if authority != "git@github.com" {
            return None;
        }
        path
    };
    if path.starts_with('/') || path.ends_with('/') || path.contains("//") {
        return None;
    }
    let without_git = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = without_git.split_once('/')?;
    let valid = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment.len() <= 100
            && segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
            && !segment.ends_with(".git")
    };
    if repo.contains('/') || !valid(owner) || !valid(repo) {
        return None;
    }
    Some(format!("https://github.com/{owner}/{repo}.git"))
}

pub fn valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && !path
            .split('/')
            .any(|p| matches!(p, "" | "." | ".." | ".git"))
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_revision_preserves_legacy_hash_without_origin_and_changes_with_origin() {
        let manifest = Receipt {
            revision: String::new(),
            parent: "parent".to_owned(),
            project: "project".to_owned(),
            files: BTreeMap::new(),
            deleted_files: BTreeSet::new(),
        };
        let legacy = Commit {
            manifest: manifest.clone(),
            hydration: None,
            origin: None,
        };
        let encoded = serde_json::to_vec(&(
            "session",
            &manifest.parent,
            &manifest.project,
            &manifest.files,
            &manifest.deleted_files,
            &legacy.hydration,
        ))
        .unwrap();
        let expected = hex_lower(Sha256::digest(encoded));
        assert_eq!(legacy.revision("session").unwrap(), expected);
        let with_origin = Commit {
            manifest,
            hydration: None,
            origin: Some("https://github.com/octocat/demo.git".to_owned()),
        };
        assert_ne!(with_origin.revision("session").unwrap(), expected);
    }

    #[test]
    fn github_origin_normalization_rejects_lookalikes_and_downgrades() {
        assert_eq!(
            normalize_github_origin("git@github.com:octocat/demo").as_deref(),
            Some("https://github.com/octocat/demo.git")
        );
        for raw in [
            "http://github.com/octocat/demo.git",
            "https://github.com.evil/octocat/demo.git",
            "https://user:pass@github.com/octocat/demo.git",
            "https://github.com/octocat/demo.git?x=1",
            "ssh://git@github.com:22/octocat/demo.git",
        ] {
            assert!(normalize_github_origin(raw).is_none(), "{raw}");
        }
    }
}

