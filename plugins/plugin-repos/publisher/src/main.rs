mod crypto;
mod merge;
mod scan;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use crypto::{
    RepoIndexPayload, RepoMeta, SignedRepoIndex, encode_hex, fingerprint, generate_keypair,
    sign_payload, signing_key_from_hex, verify_signed,
};
use merge::{MergeOptions, MergeOutput, load_existing_plugins, merge_plugins};
use scan::{ScanConfig, scan_plugins_with_artifacts};

fn main() {
    let args: Vec<String> = env::args().collect();
    let result = match args.get(1).map(String::as_str) {
        Some("keygen") => cmd_keygen(),
        Some("build-index") => cmd_build_index(&args[2..]),
        Some("resign") => cmd_resign(&args[2..]),
        Some("verify") => cmd_verify(&args[2..]),
        _ => Err("usage: nacho-plugin-publisher <keygen|build-index|resign|verify>".to_owned()),
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        process::exit(1);
    }
}

fn cmd_keygen() -> Result<(), String> {
    let (priv_hex, pub_hex, fp) = generate_keypair()?;
    let output = serde_json::json!({
        "private_key": priv_hex,
        "public_key": pub_hex,
        "fingerprint": fp
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&output).map_err(|err| err.to_string())?
    );
    Ok(())
}

struct BuildIndexArgs {
    cfg: ScanConfig,
    repo_url: String,
    repo_name: String,
    repo_owner: String,
    repo_desc: String,
    out_path: String,
    merge_index: Option<String>,
    upload_dir: Option<String>,
    changed_out: Option<String>,
    removed_out: Option<String>,
    content_hash: bool,
    auth: Option<serde_json::Value>,
}

fn parse_build_args(args: &[String]) -> Result<BuildIndexArgs, String> {
    let plugins_dir = flag(args, "--plugins-dir").unwrap_or_else(|| "plugins".to_owned());
    let artifacts_dir = flag(args, "--artifacts-dir")
        .ok_or_else(|| "missing --artifacts-dir".to_owned())?;
    let release_base_url = flag(args, "--release-base-url")
        .ok_or_else(|| "missing --release-base-url".to_owned())?;
    let source_base_url = flag(args, "--source-base-url")
        .unwrap_or_else(|| "https://github.com/OlaHulleberg/nacho/tree/main/plugins".to_owned());
    let min_contracts_version =
        flag(args, "--min-contracts-version").unwrap_or_else(|| "0.1.0".to_owned());
    let (auth_asset_urls, auth_accept) = load_github_release_assets(args)?;
    Ok(BuildIndexArgs {
        cfg: ScanConfig {
            plugins_dir,
            artifacts_dir,
            release_base_url,
            source_base_url,
            min_contracts_version,
            auth_asset_urls,
            auth_accept,
        },
        repo_url: flag(args, "--repo-url")
            .unwrap_or_else(|| "https://repo.nachoapp.dev".to_owned()),
        repo_name: flag(args, "--repo-name").unwrap_or_else(|| "Nacho Official".to_owned()),
        repo_owner: flag(args, "--repo-owner").unwrap_or_else(|| "Ola Hulleberg".to_owned()),
        repo_desc: flag(args, "--repo-description").unwrap_or_else(|| {
            "Official signed WASM plugin repository for Nacho.".to_owned()
        }),
        out_path: flag(args, "--out").ok_or_else(|| "missing --out".to_owned())?,
        merge_index: flag(args, "--merge-index"),
        upload_dir: flag(args, "--upload-dir"),
        changed_out: flag(args, "--changed-out"),
        removed_out: flag(args, "--removed-out"),
        content_hash: has_flag(args, "--content-hash"),
        auth: load_auth_config(args)?,
    })
}

fn cmd_build_index(args: &[String]) -> Result<(), String> {
    let parsed = parse_build_args(args)?;
    let key_hex = load_signing_key(args)?;
    let signing_key = signing_key_from_hex(&key_hex)?;
    let pub_bytes = signing_key.verifying_key().to_bytes();
    let mut scan = scan_plugins_with_artifacts(&parsed.cfg)?;
    let mut existing = load_existing_plugins(parsed.merge_index.as_deref())?;
    for entry in &mut existing {
        if let Some(icon) = scan.unbuilt_icons.remove(&entry.id) {
            entry.icon = Some(icon);
        }
    }
    let merged = merge_plugins(
        scan.scanned,
        &MergeOptions {
            existing: &existing,
            active_ids: &scan.active_ids,
            artifacts_dir: Path::new(&parsed.cfg.artifacts_dir),
            upload_dir: parsed.upload_dir.as_deref().map(Path::new),
            release_base_url: &parsed.cfg.release_base_url,
            content_hash: parsed.content_hash,
        },
    )?;
    write_diff_reports(
        parsed.changed_out.as_deref(),
        parsed.removed_out.as_deref(),
        &merged,
    )?;
    let payload = RepoIndexPayload {
        format_version: 1,
        repo: RepoMeta {
            name: parsed.repo_name,
            owner: parsed.repo_owner,
            description: parsed.repo_desc,
            url: parsed.repo_url,
            public_key: encode_hex(&pub_bytes),
            auth: parsed.auth,
        },
        generated_at: iso_timestamp(),
        plugins: merged.plugins,
    };
    let signed = sign_payload(payload, &signing_key)?;
    let json = serde_json::to_string_pretty(&signed).map_err(|err| err.to_string())?;
    fs::write(&parsed.out_path, json)
        .map_err(|err| format!("write {}: {err}", parsed.out_path))?;
    println!(
        "signed {} plugins ({} changed, {} removed) -> {} (fingerprint: {})",
        signed.plugins.len(),
        merged.changed.len(),
        merged.removed.len(),
        parsed.out_path,
        fingerprint(&pub_bytes)
    );
    Ok(())
}

fn write_diff_reports(
    changed_out: Option<&str>,
    removed_out: Option<&str>,
    merged: &MergeOutput,
) -> Result<(), String> {
    if let Some(path) = changed_out {
        let lines: Vec<String> = merged
            .changed
            .iter()
            .map(|c| format!("{}\t{}\t{}", c.id, c.version, c.artifact_name))
            .collect();
        fs::write(path, lines.join("\n")).map_err(|err| format!("write {path}: {err}"))?;
    }
    if let Some(path) = removed_out {
        fs::write(path, merged.removed.join("\n"))
            .map_err(|err| format!("write {path}: {err}"))?;
    }
    Ok(())
}

fn cmd_resign(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .ok_or_else(|| "usage: nacho-plugin-publisher resign <index.json> [--repo-url URL]".to_owned())?;
    let raw = fs::read_to_string(path).map_err(|err| format!("read {path}: {err}"))?;
    let index: SignedRepoIndex =
        serde_json::from_str(&raw).map_err(|err| format!("parse {path}: {err}"))?;
    let key_hex = load_signing_key(&args[1..])?;
    let signing_key = signing_key_from_hex(&key_hex)?;
    let pub_bytes = signing_key.verifying_key().to_bytes();
    let mut repo = index.repo;
    if let Some(url) = flag(&args[1..], "--repo-url") {
        repo.url = url;
    }
    if let Some(owner) = flag(&args[1..], "--repo-owner") {
        repo.owner = owner;
    }
    repo.public_key = encode_hex(&pub_bytes);
    let payload = RepoIndexPayload {
        format_version: index.format_version,
        repo,
        generated_at: iso_timestamp(),
        plugins: index.plugins,
    };
    let signed = sign_payload(payload, &signing_key)?;
    let json = serde_json::to_string_pretty(&signed).map_err(|err| err.to_string())?;
    fs::write(path, json).map_err(|err| format!("write {path}: {err}"))?;
    println!(
        "resigned {} plugins -> {} (url: {}, fingerprint: {})",
        signed.plugins.len(),
        path,
        signed.repo.url,
        fingerprint(&pub_bytes)
    );
    Ok(())
}

fn cmd_verify(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .ok_or_else(|| "usage: nacho-plugin-publisher verify <index.json>".to_owned())?;
    let raw = fs::read_to_string(path).map_err(|err| format!("read {path}: {err}"))?;
    let index: SignedRepoIndex =
        serde_json::from_str(&raw).map_err(|err| format!("parse {path}: {err}"))?;
    let fp = verify_signed(&index)?;
    println!(
        "OK: {} ({} plugins, fingerprint: {})",
        index.repo.name,
        index.plugins.len(),
        fp
    );
    Ok(())
}

fn load_auth_config(args: &[String]) -> Result<Option<serde_json::Value>, String> {
    let Some(path) = flag(args, "--auth-config") else {
        return Ok(None);
    };
    let raw = fs::read_to_string(&path).map_err(|err| format!("read {path}: {err}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| format!("parse {path}: {err}"))?;
    Ok(Some(val))
}

fn load_github_release_assets(
    args: &[String],
) -> Result<(BTreeMap<String, String>, Option<String>), String> {
    let Some(path) = flag(args, "--github-release-json") else {
        return Ok((BTreeMap::new(), None));
    };
    let raw = fs::read_to_string(&path).map_err(|err| format!("read {path}: {err}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| format!("parse {path}: {err}"))?;
    let mut map = BTreeMap::new();
    if let Some(assets) = val.get("assets").and_then(serde_json::Value::as_array) {
        for asset in assets {
            let name = asset.get("name").and_then(serde_json::Value::as_str);
            let api_url = asset
                .get("apiUrl")
                .or_else(|| asset.get("url"))
                .and_then(serde_json::Value::as_str)
                .filter(|u| u.contains("/releases/assets/"));
            if let (Some(n), Some(u)) = (name, api_url) {
                map.insert(n.to_owned(), u.to_owned());
            }
        }
    }
    let accept = (!map.is_empty()).then(|| "application/octet-stream".to_owned());
    Ok((map, accept))
}

fn load_signing_key(args: &[String]) -> Result<String, String> {
    if let Some(path) = flag(args, "--key-file") {
        return fs::read_to_string(&path)
            .map(|s| s.trim().to_owned())
            .map_err(|err| format!("read {path}: {err}"));
    }
    env::var("NACHO_REPO_SIGNING_KEY")
        .map(|s| s.trim().to_owned())
        .map_err(|_| "set --key-file or NACHO_REPO_SIGNING_KEY".to_owned())
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == name {
            return iter.next().cloned();
        }
    }
    None
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

fn iso_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}
