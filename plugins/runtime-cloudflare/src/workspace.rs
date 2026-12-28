use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::exec::RepoHydration;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub type Files = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub(crate) sha256: String,
    size: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mode: Option<u32>,
}

impl Stamp {
    pub fn new(content: &str) -> Self {
        Self::with_mode(content, None)
    }

    pub fn with_mode(content: &str, mode: Option<u32>) -> Self {
        Self {
            sha256: hex_lower(Sha256::digest(content.as_bytes())),
            size: content.len(),
            mode: mode.map(|m| if m & 0o111 == 0 { 0o100644 } else { 0o100755 }),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_paths: Option<BTreeSet<String>>,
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
        let mut digest = Sha256::new();
        digest.update(data);
        if let Some(paths) = &self.upload_paths {
            digest.update(serde_json::to_vec(paths)?);
        }
        Ok(hex_lower(digest.finalize()))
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
    nacho_contracts::workspace::normalize_workspace_path(path)
        .is_some_and(|v| v == path && !v.split('/').any(|s| s == ".git"))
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
