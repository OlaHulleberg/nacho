use std::collections::BTreeMap;
use std::fmt::Write as _;

use nacho_contracts::exec::ExecWorkspaceRes;
use nacho_contracts::workspace::FileFingerprint;
use nacho_kernel::KernelError;
use sha2::{Digest, Sha256};

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn dynamic_worker_id(prefix: &str, parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut id = String::with_capacity(prefix.len() + 1 + 24);
    id.push_str(prefix);
    id.push('-');
    for byte in &digest[..12] {
        let _ = write!(&mut id, "{byte:02x}");
    }
    id
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn is_valid_workspace_path(path: &str) -> bool {
    !(path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.split(['/', '\\']).any(|segment| segment == ".."))
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn validate_workspace_path(path: &str) -> Result<(), KernelError> {
    if is_valid_workspace_path(path) {
        Ok(())
    } else {
        Err(KernelError::plugin(
            "invalid_path",
            format!("unsafe workspace path: {path}"),
        ))
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn validate_workspace_paths(paths: &[String]) -> Result<(), KernelError> {
    for path in paths {
        validate_workspace_path(path)?;
    }
    Ok(())
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn read_file_response(
    path: &str,
    content: Option<&str>,
    start_line: Option<u32>,
    end_line: Option<u32>,
) -> Result<ExecWorkspaceRes, KernelError> {
    validate_workspace_path(path)?;
    let Some(content) = content else {
        return Ok(ExecWorkspaceRes::default());
    };
    let (sliced, total_lines) = slice_lines(content, start_line, end_line);
    Ok(ExecWorkspaceRes {
        content: Some(sliced),
        total_lines: Some(total_lines),
        ..ExecWorkspaceRes::default()
    })
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn write_file_response(
    path: &str,
    previous: &str,
    content: &str,
) -> Result<ExecWorkspaceRes, KernelError> {
    validate_workspace_path(path)?;
    let (additions, deletions) = diff_counts(previous, content);
    Ok(ExecWorkspaceRes {
        additions,
        deletions,
        ..ExecWorkspaceRes::default()
    })
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn edit_file_response(
    path: &str,
    current: &str,
    old_text: &str,
    new_text: &str,
) -> Result<ExecWorkspaceRes, KernelError> {
    validate_workspace_path(path)?;
    if !current.contains(old_text) {
        return Err(KernelError::plugin(
            "old_text_not_found",
            "old_text was not found in the file",
        ));
    }
    let updated = current.replacen(old_text, new_text, 1);
    let (additions, deletions) = diff_counts(old_text, new_text);
    Ok(ExecWorkspaceRes {
        content: Some(updated),
        additions,
        deletions,
        ..ExecWorkspaceRes::default()
    })
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn list_files_response(keys: Vec<String>, prefix: &str) -> ExecWorkspaceRes {
    let mut listed = keys
        .into_iter()
        .filter(|key| key.starts_with(prefix))
        .collect::<Vec<_>>();
    listed.sort();
    listed.dedup();
    ExecWorkspaceRes {
        listed,
        ..ExecWorkspaceRes::default()
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn snapshot_response(
    files: BTreeMap<String, String>,
) -> Result<ExecWorkspaceRes, KernelError> {
    for path in files.keys() {
        validate_workspace_path(path)?;
    }
    Ok(ExecWorkspaceRes {
        files,
        ..ExecWorkspaceRes::default()
    })
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn file_sizes_response(
    file_sizes: BTreeMap<String, usize>,
) -> Result<ExecWorkspaceRes, KernelError> {
    for path in file_sizes.keys() {
        validate_workspace_path(path)?;
    }
    Ok(ExecWorkspaceRes {
        file_sizes,
        ..ExecWorkspaceRes::default()
    })
}

const MAX_CACHED_FINGERPRINT_SESSIONS: usize = 4;

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Default)]
pub(crate) struct FingerprintCache {
    entries: BTreeMap<String, (i64, BTreeMap<String, FileFingerprint>)>,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl FingerprintCache {
    pub(crate) fn get(
        &self,
        session_id: &str,
        version: i64,
    ) -> Option<BTreeMap<String, FileFingerprint>> {
        let (cached_version, files) = self.entries.get(session_id)?;
        (*cached_version == version).then(|| files.clone())
    }

    pub(crate) fn put(
        &mut self,
        session_id: String,
        version: i64,
        files: BTreeMap<String, FileFingerprint>,
    ) {
        if !self.entries.contains_key(&session_id)
            && self.entries.len() >= MAX_CACHED_FINGERPRINT_SESSIONS
            && let Some(first) = self.entries.keys().next().cloned()
        {
            self.entries.remove(&first);
        }
        self.entries.insert(session_id, (version, files));
    }
}

#[cfg(test)]
pub(crate) fn append_fingerprints(
    target: &mut BTreeMap<String, FileFingerprint>,
    files: &BTreeMap<String, String>,
) {
    for (path, content) in files {
        let sha256 = hex_lower(Sha256::digest(content.as_bytes()));
        target.insert(
            path.clone(),
            FileFingerprint {
                sha256,
                size: content.len(),
            },
        );
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn validate_commit_paths(
    files: &BTreeMap<String, String>,
    deleted_files: &[String],
) -> Result<ExecWorkspaceRes, KernelError> {
    let mut modified = Vec::with_capacity(files.len());
    for path in files.keys() {
        validate_workspace_path(path)?;
        modified.push(path.clone());
    }
    let mut deleted = Vec::with_capacity(deleted_files.len());
    for path in deleted_files {
        validate_workspace_path(path)?;
        deleted.push(path.clone());
    }
    Ok(ExecWorkspaceRes {
        modified,
        deleted,
        ..ExecWorkspaceRes::default()
    })
}

fn slice_lines(content: &str, start: Option<u32>, end: Option<u32>) -> (String, u32) {
    let first = start.unwrap_or(1).max(1);
    let last = end.unwrap_or(u32::MAX);
    let mut out = String::new();
    let mut total = 0u32;
    for line in content.lines() {
        total = total.saturating_add(1);
        if total >= first && total <= last {
            if !out.is_empty() || total > first {
                out.push('\n');
            }
            out.push_str(line);
        }
    }
    if first > total || last < first {
        out.clear();
    }
    (out, total)
}

fn diff_counts(old_text: &str, new_text: &str) -> (u32, u32) {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    if old_lines.len() > 1200 || new_lines.len() > 1200 {
        return (new_lines.len() as u32, old_lines.len() as u32);
    }
    let (rows, cols) = if old_lines.len() >= new_lines.len() {
        (&old_lines, &new_lines)
    } else {
        (&new_lines, &old_lines)
    };
    let mut prev = vec![0u32; cols.len() + 1];
    let mut curr = vec![0u32; cols.len() + 1];
    for row_line in rows {
        curr[0] = 0;
        for (col_index, col_line) in cols.iter().enumerate() {
            curr[col_index + 1] = if row_line == col_line {
                prev[col_index] + 1
            } else {
                prev[col_index + 1].max(curr[col_index])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let common = prev[cols.len()];
    (
        new_lines.len() as u32 - common,
        old_lines.len() as u32 - common,
    )
}

#[cfg(test)]
fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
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
    fn dynamic_worker_id_is_deterministic_and_content_addressed() {
        let a = dynamic_worker_id("nacho-isolate", &[b"2026-11-01", b"js", b"wasm"]);
        let b = dynamic_worker_id("nacho-isolate", &[b"2026-11-01", b"js", b"wasm"]);
        let c = dynamic_worker_id("nacho-isolate", &[b"2026-11-01", b"js2", b"wasm"]);
        let split_a = dynamic_worker_id("nacho-js", &[b"ab", b"c"]);
        let split_b = dynamic_worker_id("nacho-js", &[b"a", b"bc"]);
        assert_eq!(a, b);
        assert!(a.starts_with("nacho-isolate-"));
        assert_eq!(a.len(), "nacho-isolate-".len() + 24);
        assert_ne!(a, c);
        assert_ne!(split_a, split_b);
    }

    #[test]
    fn workspace_path_validation_rejects_traversal_and_absolute_paths() {
        assert!(validate_workspace_path("src/lib.rs").is_ok());
        assert!(validate_workspace_path("").is_err());
        assert!(validate_workspace_path("/etc/passwd").is_err());
        assert!(validate_workspace_path("\\windows\\system32").is_err());
        assert!(validate_workspace_path("../secret").is_err());
        assert!(validate_workspace_path("a/../b").is_err());
    }

    #[test]
    fn read_file_slices_lines_in_a_single_pass() {
        let missing = read_file_response("a.txt", None, None, None).unwrap();
        assert_eq!(missing.content, None);
        assert_eq!(missing.total_lines, None);

        let read = read_file_response("a.txt", Some("one\ntwo\nthree"), Some(2), Some(3)).unwrap();
        assert_eq!(read.content.as_deref(), Some("two\nthree"));
        assert_eq!(read.total_lines, Some(3));

        let blank_edges =
            read_file_response("a.txt", Some("\n\ntwo\n"), Some(1), Some(3)).unwrap();
        assert_eq!(blank_edges.content.as_deref(), Some("\n\ntwo"));
        assert_eq!(blank_edges.total_lines, Some(3));

        let out_of_range =
            read_file_response("a.txt", Some("one\ntwo"), Some(5), Some(10)).unwrap();
        assert_eq!(out_of_range.content.as_deref(), Some(""));
        assert_eq!(out_of_range.total_lines, Some(2));
    }

    #[test]
    fn write_edit_and_list_behave_identically_in_process() {
        let written = write_file_response("a.txt", "one\ntwo", "one\nTWO\nthree").unwrap();
        assert_eq!(written.additions, 2);
        assert_eq!(written.deletions, 1);

        let shrunk = write_file_response("a.txt", "one\ntwo\nthree\nfour", "one\nfour").unwrap();
        assert_eq!(shrunk.additions, 0);
        assert_eq!(shrunk.deletions, 2);

        let edited = edit_file_response("a.txt", "alpha beta", "beta", "gamma").unwrap();
        assert_eq!(edited.content.as_deref(), Some("alpha gamma"));
        assert_eq!(edited.additions, 1);
        assert_eq!(edited.deletions, 1);
        assert!(edit_file_response("a.txt", "alpha", "missing", "x").is_err());

        let listed = list_files_response(
            vec![
                "src/b.rs".into(),
                "README.md".into(),
                "src/a.rs".into(),
                "src/a.rs".into(),
            ],
            "src/",
        );
        assert_eq!(listed.listed, vec!["src/a.rs", "src/b.rs"]);
    }

    #[test]
    fn fingerprints_and_commit_validate_and_hash_files() {
        let mut files = BTreeMap::new();
        files.insert("a.txt".to_owned(), "abc".to_owned());
        let mut fps = BTreeMap::new();
        append_fingerprints(&mut fps, &files);
        let fp = &fps["a.txt"];
        assert_eq!(
            fp.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(fp.size, 3);

        let commit = validate_commit_paths(&files, &["old.txt".to_owned()]).unwrap();
        assert_eq!(commit.modified, vec!["a.txt"]);
        assert_eq!(commit.deleted, vec!["old.txt"]);

        let mut bad = BTreeMap::new();
        bad.insert("../escape".to_owned(), "x".to_owned());
        assert!(validate_commit_paths(&bad, &[]).is_err());
        assert!(snapshot_response(bad).is_err());
    }

    #[test]
    fn fingerprint_cache_hits_on_matching_version_and_invalidates_on_bump() {
        let mut cache = FingerprintCache::default();
        let files = BTreeMap::from([(
            "src/lib.rs".to_owned(),
            FileFingerprint {
                sha256: "abc".to_owned(),
                size: 3,
            },
        )]);
        cache.put("sess-1".to_owned(), 7, files.clone());
        let hit = cache.get("sess-1", 7).unwrap();
        assert_eq!(hit["src/lib.rs"].sha256, "abc");
        assert_eq!(hit["src/lib.rs"].size, 3);
        assert!(cache.get("sess-1", 8).is_none());
        for idx in 2..=6 {
            cache.put(format!("sess-{idx}"), 1, files.clone());
        }
        assert!(cache.entries.len() <= MAX_CACHED_FINGERPRINT_SESSIONS);
    }
}
