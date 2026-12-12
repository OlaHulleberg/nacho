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

    fn sample_entry(id: &str, version: &str, sha256: &str, url: &str) -> RepoPluginEntry {
        RepoPluginEntry {
            id: id.to_owned(),
            name: id.to_owned(),
            version: version.to_owned(),
            summary: String::new(),
            category: "core".to_owned(),
            provides: Vec::new(),
            requires: Vec::new(),
            min_contracts_version: "0.1.0".to_owned(),
            wasm_url: url.to_owned(),
            auth_wasm_url: None,
            auth_accept: None,
            sha256: sha256.to_owned(),
            size_bytes: 10,
            source_url: String::new(),
            icon: None,
        }
    }

    #[test]
    fn skips_unchanged_bumps_changed_and_preserves_unbuilt_plugins() {
        let base = std::env::temp_dir().join(format!("nacho-pub-merge-{}", std::process::id()));
        let artifacts = base.join("artifacts");
        let upload = base.join("upload");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&artifacts).expect("create artifacts");
        fs::write(artifacts.join("p_changed.wasm"), b"new-bytes").expect("write changed");
        fs::write(artifacts.join("p_same.wasm"), b"same-bytes").expect("write same");

        let existing = vec![
            sample_entry("p.untouched", "0.1.3", "aaaa1111", "https://r/p_untouched-aaaa1111.wasm"),
            sample_entry("p.same", "0.1.2", "bbbb2222", "https://r/p_same-bbbb2222.wasm"),
            sample_entry("p.changed", "0.1.4", "cccc3333", "https://r/p_changed-cccc3333.wasm"),
            sample_entry("p.deleted", "0.1.0", "dddd4444", "https://r/p_deleted-dddd4444.wasm"),
        ];
        let active_ids = BTreeMap::from([
            ("p.untouched".to_owned(), "untouched".to_owned()),
            ("p.same".to_owned(), "same".to_owned()),
            ("p.changed".to_owned(), "changed".to_owned()),
        ]);
        let scanned = vec![
            (
                sample_entry("p.same", "0.1.0", "bbbb2222", "https://r/p_same.wasm"),
                "p_same.wasm".to_owned(),
            ),
            (
                sample_entry("p.changed", "0.1.0", "eeee55559999", "https://r/p_changed.wasm"),
                "p_changed.wasm".to_owned(),
            ),
        ];
        let opts = MergeOptions {
            existing: &existing,
            active_ids: &active_ids,
            artifacts_dir: &artifacts,
            upload_dir: Some(&upload),
            release_base_url: "https://r",
            content_hash: true,
        };
        let out = merge_plugins(scanned, &opts).expect("merge");
        assert_eq!(out.plugins.len(), 3);
        assert_eq!(out.changed.len(), 1);
        assert_eq!(out.changed[0].id, "p.changed");
        assert_eq!(out.changed[0].version, "0.1.5");
        assert_eq!(out.changed[0].artifact_name, "p_changed-eeee5555.wasm");
        assert!(upload.join("p_changed-eeee5555.wasm").is_file());
        assert!(!upload.join("p_same-bbbb2222.wasm").exists());

        let untouched = out.plugins.iter().find(|p| p.id == "p.untouched").expect("untouched");
        assert_eq!(untouched.version, "0.1.3");
        let same = out.plugins.iter().find(|p| p.id == "p.same").expect("same");
        assert_eq!(same.version, "0.1.2");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn refreshes_metadata_without_republishing_unchanged_wasm() {
        let existing = sample_entry("p", "0.1.4", "aaaa", "https://r/released.wasm");
        let mut candidate = sample_entry("p", "0.1.0", "aaaa", "https://r/new.wasm");
        candidate.provides.push("service.llm".to_owned());
        candidate.category = "providers".to_owned();
        candidate.summary = "Model requests".to_owned();
        let opts = MergeOptions {
            existing: std::slice::from_ref(&existing),
            active_ids: &BTreeMap::from([("p".to_owned(), "p".to_owned())]),
            artifacts_dir: Path::new("."),
            upload_dir: None,
            release_base_url: "https://r",
            content_hash: true,
        };
        let out = merge_plugins(vec![(candidate, "p.wasm".to_owned())], &opts).unwrap();
        assert!(out.changed.is_empty());
        assert_eq!(out.plugins[0].version, existing.version);
        assert_eq!(out.plugins[0].wasm_url, existing.wasm_url);
        assert_eq!(out.plugins[0].provides, ["service.llm"]);
        assert_eq!(out.plugins[0].category, "providers");
        assert_eq!(out.plugins[0].summary, "Model requests");
    }

    #[test]
    fn manual_version_bump_takes_precedence_over_patch_increment() {
        assert_eq!(next_version("0.2.0", "0.1.9"), "0.2.0");
        assert_eq!(next_version("0.1.0", "0.1.4"), "0.1.5");
    }
}
