use std::collections::BTreeSet;
use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::workspace_git::{WorkspaceGitProofCommit, WorkspaceGitProofRes};
use sha1::{Digest, Sha1};

pub const MAX_PROOF_COMMITS: usize = 128;
pub const MAX_PROOF_DECODED_BYTES: usize = 512 * 1024;
pub const MAX_PROOF_REQUEST_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAncestry {
    pub new_oid: String,
    pub old_oid: Option<String>,
    pub chain: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofError {
    code: &'static str,
    message: String,
}

impl ProofError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("proof_invalid", message)
    }

    fn too_large(message: impl Into<String>) -> Self {
        Self::new("proof_too_large", message)
    }

    fn incomplete(message: impl Into<String>) -> Self {
        Self::new("proof_incomplete", message)
    }
}

impl fmt::Display for ProofError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for ProofError {}

struct ParsedCommit {
    oid: String,
    parents: Vec<String>,
}

pub fn verify_ancestry(proof: &WorkspaceGitProofRes) -> Result<VerifiedAncestry, ProofError> {
    validate_proof_shape(proof)?;
    let encoded_bytes: usize = proof
        .commits
        .iter()
        .map(|commit| commit.raw_commit_base64.len())
        .sum();
    if encoded_bytes > MAX_PROOF_REQUEST_BYTES {
        return Err(ProofError::too_large(
            "Ancestry proof exceeds the request limit; push a smaller update.",
        ));
    }
    let parsed = parse_commits(&proof.commits)?;
    verify_chain(proof, &parsed)?;
    Ok(VerifiedAncestry {
        new_oid: proof.new_oid.clone(),
        old_oid: proof.old_oid.clone().filter(|oid| !is_zero_oid(oid)),
        chain: parsed.into_iter().map(|commit| commit.oid).collect(),
    })
}

fn validate_proof_shape(proof: &WorkspaceGitProofRes) -> Result<(), ProofError> {
    validate_oid(&proof.new_oid, "new commit")?;
    if is_zero_oid(&proof.new_oid) {
        return Err(ProofError::invalid(
            "Ancestry proof new commit must not be the all-zero OID.",
        ));
    }
    if let Some(old_oid) = proof.old_oid.as_deref() {
        validate_oid(old_oid, "old commit")?;
        if old_oid == proof.new_oid {
            return Err(ProofError::invalid(
                "Ancestry proof cannot use the same old and new commit.",
            ));
        }
    }
    if proof.commits.is_empty() {
        return Err(ProofError::invalid("Ancestry proof contains no commits."));
    }
    if proof.commits.len() > MAX_PROOF_COMMITS {
        return Err(ProofError::too_large(
            "Ancestry proof exceeds the commit limit; push a smaller update.",
        ));
    }
    if is_creation(proof.old_oid.as_deref()) && proof.commits.len() != 1 {
        return Err(ProofError::invalid(
            "Branch creation proof must contain only the new commit.",
        ));
    }
    Ok(())
}

fn is_zero_oid(raw: &str) -> bool {
    raw.len() == 40 && raw.bytes().all(|byte| byte == b'0')
}

fn is_creation(old_oid: Option<&str>) -> bool {
    old_oid.is_none_or(is_zero_oid)
}

fn parse_commits(commits: &[WorkspaceGitProofCommit]) -> Result<Vec<ParsedCommit>, ProofError> {
    let mut remaining = MAX_PROOF_DECODED_BYTES;
    let mut parsed = Vec::with_capacity(commits.len());
    for commit in commits {
        validate_oid(&commit.oid, "proof commit")?;
        let raw = decode_raw(commit, &mut remaining)?;
        let computed = commit_oid(&raw);
        if computed != commit.oid {
            return Err(ProofError::invalid(format!(
                "Commit {} does not match its raw object bytes.",
                commit.oid
            )));
        }
        let parents = parse_commit_headers(&raw)?;
        parsed.push(ParsedCommit {
            oid: commit.oid.clone(),
            parents,
        });
    }
    Ok(parsed)
}

fn decode_raw(
    commit: &WorkspaceGitProofCommit,
    remaining: &mut usize,
) -> Result<Vec<u8>, ProofError> {
    let raw = STANDARD
        .decode(commit.raw_commit_base64.as_bytes())
        .map_err(|_| ProofError::invalid("Ancestry proof contains invalid base64."))?;
    if raw.len() > *remaining {
        return Err(ProofError::too_large(
            "Ancestry proof exceeds the decoded size limit; push a smaller update.",
        ));
    }
    *remaining -= raw.len();
    Ok(raw)
}

fn verify_chain(proof: &WorkspaceGitProofRes, parsed: &[ParsedCommit]) -> Result<(), ProofError> {
    let first = parsed
        .first()
        .ok_or_else(|| ProofError::invalid("Ancestry proof contains no commits."))?;
    if first.oid != proof.new_oid {
        return Err(ProofError::invalid(
            "Ancestry proof does not start at the new commit.",
        ));
    }
    let mut seen = BTreeSet::new();
    for (index, commit) in parsed.iter().enumerate() {
        if !seen.insert(commit.oid.as_str()) {
            return Err(ProofError::invalid(
                "Ancestry proof contains a duplicate commit.",
            ));
        }
        if index > 0 && !parsed[index - 1].parents.contains(&commit.oid) {
            return Err(ProofError::invalid(
                "Ancestry proof is not a contiguous parent chain.",
            ));
        }
    }
    verify_endpoints(proof, parsed)
}

fn verify_endpoints(
    proof: &WorkspaceGitProofRes,
    parsed: &[ParsedCommit],
) -> Result<(), ProofError> {
    match proof.old_oid.as_deref() {
        Some(old_oid) if !is_zero_oid(old_oid) => {
            let last = parsed
                .last()
                .map(|commit| commit.oid.as_str())
                .unwrap_or_default();
            if last != old_oid {
                return Err(ProofError::incomplete(
                    "Ancestry proof does not reach the expected remote commit; deepen the clone and retry or push a smaller update.",
                ));
            }
        }
        _ => {
            if parsed.len() != 1 {
                return Err(ProofError::invalid(
                    "Branch creation proof must contain only the new commit.",
                ));
            }
        }
    }
    Ok(())
}

fn validate_oid(raw: &str, label: &str) -> Result<(), ProofError> {
    let valid = raw.len() == 40
        && raw
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(())
    } else {
        Err(ProofError::invalid(format!(
            "{label} must be a 40-character lowercase hex SHA."
        )))
    }
}

fn commit_oid(raw: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("commit {}\0", raw.len()).as_bytes());
    hasher.update(raw);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(40);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn parse_commit_headers(raw: &[u8]) -> Result<Vec<String>, ProofError> {
    let end = header_end(raw)
        .ok_or_else(|| ProofError::invalid("Commit object is truncated or missing headers."))?;
    let mut lines = raw[..end].split(|byte| *byte == b'\n');
    let first = lines
        .next()
        .ok_or_else(|| ProofError::invalid("Commit object has no headers."))?;
    let mut parents = parse_tree_header(first)?;
    let mut parent_phase = false;
    let mut previous_contiguous = false;
    for line in lines {
        if line.first() == Some(&b' ') {
            if !previous_contiguous {
                return Err(ProofError::invalid(
                    "Commit object has an ambiguous continuation header.",
                ));
            }
            continue;
        }
        let (name, value) = split_header(line)?;
        if name == b"parent" {
            if parent_phase {
                return Err(ProofError::invalid(
                    "Commit object has non-contiguous parent headers.",
                ));
            }
            previous_contiguous = false;
            let parent = parse_oid_value(value, "parent")?;
            if parents.contains(&parent) {
                return Err(ProofError::invalid(
                    "Commit object has duplicate parent headers.",
                ));
            }
            parents.push(parent);
        } else {
            parent_phase = true;
            previous_contiguous = true;
            validate_header_name(name)?;
            if name == b"tree" {
                return Err(ProofError::invalid(
                    "Commit object has a duplicate or misplaced tree header.",
                ));
            }
        }
    }
    Ok(parents)
}

fn header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(2).position(|window| window == b"\n\n")
}

fn parse_tree_header(first: &[u8]) -> Result<Vec<String>, ProofError> {
    let (name, value) = split_header(first)?;
    if name != b"tree" {
        return Err(ProofError::invalid(
            "Commit object must start with a tree header.",
        ));
    }
    let _ = parse_oid_value(value, "tree")?;
    Ok(Vec::new())
}

fn parse_oid_value(value: &[u8], label: &str) -> Result<String, ProofError> {
    let text = std::str::from_utf8(value).map_err(|_| {
        ProofError::invalid(format!("Commit object has an invalid {label} header."))
    })?;
    validate_oid(text, label).map_err(|_| {
        ProofError::invalid(format!("Commit object has an invalid {label} header."))
    })?;
    Ok(text.to_owned())
}

fn split_header(line: &[u8]) -> Result<(&[u8], &[u8]), ProofError> {
    if line.is_empty() || line.contains(&b'\r') || line.contains(&0) {
        return Err(ProofError::invalid("Commit object has a malformed header."));
    }
    let space = line
        .iter()
        .position(|byte| *byte == b' ')
        .ok_or_else(|| ProofError::invalid("Commit object has a malformed header."))?;
    let name = &line[..space];
    validate_header_name(name)?;
    Ok((name, &line[space + 1..]))
}

fn validate_header_name(name: &[u8]) -> Result<(), ProofError> {
    let valid = !name.is_empty()
        && name
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-');
    if valid {
        Ok(())
    } else {
        Err(ProofError::invalid(
            "Commit object has an ambiguous header name.",
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;

    fn oid(raw: &[u8]) -> String {
        let mut hasher = Sha1::new();
        hasher.update(format!("commit {}\0", raw.len()).as_bytes());
        hasher.update(raw);
        let digest = hasher.finalize();
        let mut out = String::with_capacity(40);
        for byte in digest {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    fn tree() -> String {
        "a".repeat(40)
    }

    fn commit_raw(parent: Option<&str>, extra: &str, message: &str) -> Vec<u8> {
        let mut text = format!("tree {}\n", tree());
        if let Some(parent) = parent {
            text.push_str(&format!("parent {parent}\n"));
        }
        text.push_str("author Test <test@example.test> 1 +0000\n");
        text.push_str("committer Test <test@example.test> 1 +0000\n");
        text.push_str(extra);
        text.push('\n');
        text.push_str(message);
        text.into_bytes()
    }

    fn entry(raw: &[u8]) -> WorkspaceGitProofCommit {
        WorkspaceGitProofCommit {
            oid: oid(raw),
            raw_commit_base64: STANDARD.encode(raw),
        }
    }

    fn proof(
        old_oid: Option<String>,
        commits: Vec<WorkspaceGitProofCommit>,
    ) -> WorkspaceGitProofRes {
        WorkspaceGitProofRes {
            new_oid: commits
                .first()
                .map(|commit| commit.oid.clone())
                .unwrap_or_default(),
            old_oid,
            commits,
            shallow: false,
        }
    }

    fn chain() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<WorkspaceGitProofCommit>) {
        let old_raw = commit_raw(None, "", "old\n");
        let mid_raw = commit_raw(Some(&oid(&old_raw)), "", "mid\n");
        let new_raw = commit_raw(Some(&oid(&mid_raw)), "", "new\n");
        let entries = vec![entry(&new_raw), entry(&mid_raw), entry(&old_raw)];
        (old_raw, mid_raw, new_raw, entries)
    }

    #[test]
    fn verifies_update_chain_from_new_to_old() {
        let (_, _, _, entries) = chain();
        let old = entries.last().unwrap().oid.clone();
        let verified = verify_ancestry(&proof(Some(old.clone()), entries)).unwrap();
        assert_eq!(verified.old_oid.as_deref(), Some(old.as_str()));
        assert_eq!(verified.chain.len(), 3);
    }

    #[test]
    fn verifies_merge_commit_through_non_first_parent() {
        let old_raw = commit_raw(None, "", "old\n");
        let side_raw = commit_raw(None, "", "side\n");
        let merge_raw = format!(
            "tree {}\nparent {}\nparent {}\nauthor Test <test@example.test> 1 +0000\ncommitter Test <test@example.test> 1 +0000\n\nmerge\n",
            tree(),
            oid(&side_raw),
            oid(&old_raw)
        )
        .into_bytes();
        let entries = vec![entry(&merge_raw), entry(&old_raw)];
        let verified = verify_ancestry(&proof(Some(oid(&old_raw)), entries)).unwrap();
        assert_eq!(verified.chain, vec![oid(&merge_raw), oid(&old_raw)]);
    }

    #[test]
    fn verifies_creation_with_only_new_commit() {
        let raw = commit_raw(None, "", "create\n");
        let entries = vec![entry(&raw)];
        let verified = verify_ancestry(&proof(None, entries.clone())).unwrap();
        assert_eq!(verified.old_oid, None);
        assert_eq!(verified.chain, vec![oid(&raw)]);
        let zero_old = "0".repeat(40);
        let verified = verify_ancestry(&proof(Some(zero_old), entries)).unwrap();
        assert_eq!(verified.old_oid, None);
        assert_eq!(verified.chain, vec![oid(&raw)]);
    }

    #[test]
    fn rejects_creation_with_parent_chain() {
        let (_, _, _, entries) = chain();
        let err = verify_ancestry(&proof(None, entries)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");
    }

    #[test]
    fn rejects_tampered_commit_bytes() {
        let (_, _, _, mut entries) = chain();
        let raw = commit_raw(Some(&entries[0].oid), "", "tampered\n");
        entries[0].raw_commit_base64 = STANDARD.encode(raw);
        let old = entries.last().unwrap().oid.clone();
        let err = verify_ancestry(&proof(Some(old), entries)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");
    }

    #[test]
    fn rejects_non_commit_object() {
        let raw = b"hello blob".to_vec();
        let mut hasher = Sha1::new();
        hasher.update(format!("blob {}\0", raw.len()).as_bytes());
        hasher.update(&raw);
        let digest = hasher.finalize();
        let mut blob_oid = String::new();
        for byte in digest {
            blob_oid.push_str(&format!("{byte:02x}"));
        }
        let entries = vec![WorkspaceGitProofCommit {
            oid: blob_oid,
            raw_commit_base64: STANDARD.encode(&raw),
        }];
        let err = verify_ancestry(&proof(None, entries)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");
    }

    #[test]
    fn message_parent_text_does_not_create_ancestry() {
        let old_raw = commit_raw(None, "", "old\n");
        let fake_message = format!("parent {}\n", oid(&old_raw));
        let new_raw = commit_raw(None, "", &fake_message);
        let entries = vec![entry(&new_raw), entry(&old_raw)];
        let err = verify_ancestry(&proof(Some(oid(&old_raw)), entries)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");
    }

    #[test]
    fn gpgsig_continuation_fake_header_is_ignored() {
        let old_raw = commit_raw(None, "", "old\n");
        let extra = "gpgsig -----BEGIN PGP SIGNATURE-----\n parent 0000000000000000000000000000000000000000\n -----END PGP SIGNATURE-----\n";
        let new_raw = commit_raw(Some(&oid(&old_raw)), extra, "signed\n");
        let entries = vec![entry(&new_raw), entry(&old_raw)];
        let verified = verify_ancestry(&proof(Some(oid(&old_raw)), entries)).unwrap();
        assert_eq!(verified.chain.len(), 2);
    }

    #[test]
    fn rejects_duplicate_and_truncated_chains() {
        let (_, _, _, entries) = chain();
        let old = entries.last().unwrap().oid.clone();
        let duplicate = vec![entries[0].clone(), entries[1].clone(), entries[1].clone()];
        let err = verify_ancestry(&proof(Some(old.clone()), duplicate)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");

        let mut truncated = commit_raw(Some(&old), "", "missing separator");
        let separator = header_end(&truncated).unwrap();
        truncated.truncate(separator + 1);
        let entries = vec![WorkspaceGitProofCommit {
            oid: oid(&truncated),
            raw_commit_base64: STANDARD.encode(&truncated),
        }];
        let err = verify_ancestry(&proof(None, entries)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");
    }

    #[test]
    fn accepts_shallow_complete_chain_and_rejects_missing_history_or_unrelated_force() {
        let (_, _, _, entries) = chain();
        let old = entries.last().unwrap().oid.clone();
        let mut shallow_proof = proof(Some(old.clone()), entries.clone());
        shallow_proof.shallow = true;
        let verified = verify_ancestry(&shallow_proof).unwrap();
        assert_eq!(verified.chain.len(), 3);

        let new_raw = commit_raw(None, "", "new\n");
        let err = verify_ancestry(&proof(Some(old), vec![entry(&new_raw)])).unwrap_err();
        assert_eq!(err.code(), "proof_incomplete");

        let unrelated_raw = commit_raw(None, "", "unrelated\n");
        let err = verify_ancestry(&proof(
            Some(oid(&unrelated_raw)),
            vec![entry(&new_raw), entry(&unrelated_raw)],
        ))
        .unwrap_err();
        assert_eq!(err.code(), "proof_invalid");
    }

    #[test]
    fn rejects_malformed_headers_and_enforces_limits() {
        let raw = b"tree aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nauthor Test\nparent 1111111111111111111111111111111111111111\n\nmsg\n".to_vec();
        let entries = vec![WorkspaceGitProofCommit {
            oid: oid(&raw),
            raw_commit_base64: STANDARD.encode(&raw),
        }];
        let err = verify_ancestry(&proof(None, entries)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");

        let raw = b"author Test <test@example.test> 1 +0000\n\nmsg\n".to_vec();
        let entries = vec![WorkspaceGitProofCommit {
            oid: oid(&raw),
            raw_commit_base64: STANDARD.encode(&raw),
        }];
        let err = verify_ancestry(&proof(None, entries)).unwrap_err();
        assert_eq!(err.code(), "proof_invalid");

        let raw = commit_raw(None, "", "new\n");
        let many = vec![entry(&raw); MAX_PROOF_COMMITS + 1];
        let mut too_many = proof(None, many);
        too_many.new_oid = oid(&raw);
        let err = verify_ancestry(&too_many).unwrap_err();
        assert_eq!(err.code(), "proof_too_large");

        let mut big_raw = commit_raw(None, "", "big\n");
        big_raw.extend(std::iter::repeat_n(b'x', MAX_PROOF_DECODED_BYTES));
        let entries = vec![WorkspaceGitProofCommit {
            oid: oid(&big_raw),
            raw_commit_base64: STANDARD.encode(&big_raw),
        }];
        let err = verify_ancestry(&proof(None, entries)).unwrap_err();
        assert_eq!(err.code(), "proof_too_large");
    }
}
