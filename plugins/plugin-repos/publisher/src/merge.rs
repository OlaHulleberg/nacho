use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::crypto::{RepoPluginEntry, SignedRepoIndex};

pub struct MergeOptions<'a> {
    pub existing: &'a [RepoPluginEntry],
    pub active_ids: &'a BTreeMap<String, String>,
    pub artifacts_dir: &'a Path,
    pub upload_dir: Option<&'a Path>,
    pub release_base_url: &'a str,
    pub content_hash: bool,
}

pub struct MergeOutput {
    pub plugins: Vec<RepoPluginEntry>,
    pub changed: Vec<ChangedPlugin>,
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedPlugin {
    pub id: String,
    pub version: String,
    pub artifact_name: String,
}

pub fn load_existing_plugins(path: Option<&str>) -> Result<Vec<RepoPluginEntry>, String> {
    let Some(raw_path) = path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    if !Path::new(raw_path).is_file() {
        return Ok(Vec::new());
    }
    let content =
        fs::read_to_string(raw_path).map_err(|err| format!("read merge index {raw_path}: {err}"))?;
    let parsed: SignedRepoIndex = serde_json::from_str(&content)
        .map_err(|err| format!("parse merge index {raw_path}: {err}"))?;
    Ok(parsed.plugins)
}

pub fn merge_plugins(
    scanned: Vec<(RepoPluginEntry, String)>,
    opts: &MergeOptions<'_>,
) -> Result<MergeOutput, String> {
    if let Some(dir) = opts.upload_dir {
        fs::create_dir_all(dir)
            .map_err(|err| format!("create upload dir {}: {err}", dir.display()))?;
    }
    let prev_by_id: BTreeMap<&str, &RepoPluginEntry> = opts
        .existing
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let removed: Vec<String> = opts
        .existing
        .iter()
        .filter(|entry| !opts.active_ids.contains_key(&entry.id))
        .map(|entry| entry.id.clone())
        .collect();
    let mut final_by_id: BTreeMap<String, RepoPluginEntry> = opts
        .existing
        .iter()
        .filter(|entry| opts.active_ids.contains_key(&entry.id))
        .map(|entry| (entry.id.clone(), entry.clone()))
        .collect();
    let mut changed = Vec::new();
    for (candidate, source_artifact) in scanned {
        let prev = prev_by_id.get(candidate.id.as_str()).copied();
        if let Some(existing) = prev
            && existing.sha256.eq_ignore_ascii_case(&candidate.sha256)
            && parse_semver(&candidate.version) <= parse_semver(&existing.version)
        {
            let refreshed = RepoPluginEntry {
                name: candidate.name,
                summary: candidate.summary,
                category: candidate.category,
                provides: candidate.provides,
                requires: candidate.requires,
                icon: candidate.icon.or_else(|| existing.icon.clone()),
                ..existing.clone()
            };
            final_by_id.insert(refreshed.id.clone(), refreshed);
            continue;
        }
        let updated = finalize_changed_entry(candidate, prev, &source_artifact, opts)?;
        let asset_name = updated
            .wasm_url
            .rsplit('/')
            .next()
            .unwrap_or(&source_artifact)
            .to_owned();
        changed.push(ChangedPlugin {
            id: updated.id.clone(),
            version: updated.version.clone(),
            artifact_name: asset_name,
        });
        final_by_id.insert(updated.id.clone(), updated);
    }
    Ok(MergeOutput {
        plugins: final_by_id.into_values().collect(),
        changed,
        removed,
    })
}

fn finalize_changed_entry(
    mut entry: RepoPluginEntry,
    prev: Option<&RepoPluginEntry>,
    source_artifact: &str,
    opts: &MergeOptions<'_>,
) -> Result<RepoPluginEntry, String> {
    if let Some(existing) = prev {
        entry.version = next_version(&entry.version, &existing.version);
    }
    let final_artifact = if opts.content_hash {
        hashed_artifact_name(source_artifact, &entry.sha256)
    } else {
        source_artifact.to_owned()
    };
    let release_base = opts.release_base_url.trim_end_matches('/');
    entry.wasm_url = format!("{release_base}/{final_artifact}");
    if let Some(upload_dir) = opts.upload_dir {
        let src = opts.artifacts_dir.join(source_artifact);
        let dst = upload_dir.join(&final_artifact);
        fs::copy(&src, &dst).map_err(|err| {
            format!(
                "stage {} -> {}: {err}",
                src.display(),
                dst.display()
            )
        })?;
    }
    Ok(entry)
}

pub fn hashed_artifact_name(artifact_name: &str, sha256: &str) -> String {
    let stem = artifact_name.strip_suffix(".wasm").unwrap_or(artifact_name);
    let short: String = sha256.chars().take(8).collect();
    format!("{stem}-{short}.wasm")
}

pub fn next_version(manifest_version: &str, previous_version: &str) -> String {
    let manifest = parse_semver(manifest_version);
    let prev = parse_semver(previous_version);
    if manifest > prev {
        format!("{}.{}.{}", manifest.0, manifest.1, manifest.2)
    } else {
        format!("{}.{}.{}", prev.0, prev.1, prev.2.saturating_add(1))
    }
}

fn parse_semver(version: &str) -> (u64, u64, u64) {
    let core = version
        .trim()
        .trim_start_matches('v')
        .split('-')
        .next()
        .unwrap_or_default();
    let mut parts = core.split('.').map(|part| part.parse::<u64>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (major, minor, patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(id: &str) -> RepoPluginEntry {
        RepoPluginEntry {
            id: id.to_owned(),
            name: id.to_owned(),
            version: "0.1.2".to_owned(),
            summary: String::new(),
            category: "tool".to_owned(),
            provides: Vec::new(),
            requires: Vec::new(),
            min_contracts_version: "0.1.0".to_owned(),
            wasm_url: format!("https://example.invalid/{id}.wasm"),
            auth_wasm_url: None,
            auth_accept: None,
            sha256: "deadbeef".to_owned(),
            size_bytes: 128,
            source_url: "https://example.invalid/src".to_owned(),
            icon: None,
        }
    }

    #[test]
    fn merge_reports_and_prunes_inactive_plugins_without_new_artifacts() {
        let existing = vec![sample_entry("nacho.automations"), sample_entry("nacho.github")];
        let mut active_ids = BTreeMap::new();
        active_ids.insert("nacho.github".to_owned(), "github".to_owned());
        let output = merge_plugins(
            Vec::new(),
            &MergeOptions {
                existing: &existing,
                active_ids: &active_ids,
                artifacts_dir: Path::new("nonexistent-artifacts-dir"),
                upload_dir: None,
                release_base_url: "https://example.invalid",
                content_hash: true,
            },
        )
        .expect("merge succeeds");
        assert!(output.changed.is_empty());
        assert_eq!(output.removed, vec!["nacho.automations".to_owned()]);
        assert_eq!(output.plugins.len(), 1);
        assert_eq!(output.plugins[0].id, "nacho.github");
    }
}
