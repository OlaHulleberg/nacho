use std::collections::BTreeMap;

use nacho_contracts::exec::{ExecRequest, RepoHydration};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::{self, BoatConfig};
use crate::host::{Host, HostError};
use crate::manifest::WORKSPACE_ROOT;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct BoatSessionState {
    pub sandbox_id: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub machine_type: String,
    #[serde(default)]
    pub hydrated: bool,
    #[serde(default)]
    pub synced_hashes: BTreeMap<String, u64>,
}

pub(crate) fn content_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub(crate) async fn ensure_workspace_synced<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &ExecRequest,
    pending_deletes: &[String],
) -> Result<(), HostError> {
    if !session.hydrated {
        hydrate_initial(host, cfg, &session.sandbox_id, req).await?;
        session.hydrated = true;
        session.synced_hashes = req
            .workspace_files
            .iter()
            .map(|(k, v)| (k.clone(), content_hash(v)))
            .collect();
        return Ok(());
    }
    for (rel, content) in &req.workspace_files {
        let hash = content_hash(content);
        if session.synced_hashes.get(rel) != Some(&hash)
            && let Some(full) = workspace_path(rel)
        {
            client::write_file(host, cfg, &session.sandbox_id, &full, content).await?;
            session.synced_hashes.insert(rel.clone(), hash);
        }
    }
    for rel in pending_deletes {
        if let Some(full) = workspace_path(rel) {
            let _ = client::delete_file(host, cfg, &session.sandbox_id, &full).await;
            session.synced_hashes.remove(rel);
        }
    }
    Ok(())
}

async fn hydrate_initial<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    req: &ExecRequest,
) -> Result<(), HostError> {
    let prep = json!({
        "command": format!("mkdir -p {WORKSPACE_ROOT}"),
        "timeoutSeconds": 60
    });
    let _ = client::run_command(host, cfg, sandbox_id, prep).await?;
    if let Some(hydration) = &req.hydration {
        apply_git_hydration(host, cfg, sandbox_id, hydration).await?;
    }
    let mut files = req.workspace_files.clone();
    if let Some(hydration) = &req.hydration {
        for (k, v) in &hydration.untracked_files {
            files.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    for (rel, content) in &files {
        if let Some(full) = workspace_path(rel) {
            client::write_file(host, cfg, sandbox_id, &full, content).await?;
        }
    }
    Ok(())
}

async fn apply_git_hydration<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    hydration: &RepoHydration,
) -> Result<(), HostError> {
    let mut cmds = vec![format!("mkdir -p {WORKSPACE_ROOT} && cd {WORKSPACE_ROOT}")];
    if let Some(bundle_b64) = &hydration.bundle_base64 {
        client::write_file(host, cfg, sandbox_id, "/tmp/nacho.bundle.b64", bundle_b64).await?;
        cmds.push(
            "base64 -d /tmp/nacho.bundle.b64 > /tmp/nacho.bundle && \
             if [ ! -d .git ]; then git clone /tmp/nacho.bundle . ; fi && \
             rm -f /tmp/nacho.bundle /tmp/nacho.bundle.b64"
                .to_owned(),
        );
    } else if let Some(remote_url) = &hydration.remote_url {
        let quoted = shell_quote(remote_url);
        cmds.push(format!(
            "if [ ! -d .git ]; then git clone --depth 50 {quoted} . ; fi"
        ));
    }
    if let Some(commit) = &hydration.commit {
        let quoted = shell_quote(commit);
        cmds.push(format!("git checkout -f {quoted} 2>/dev/null || true"));
    }
    if let Some(patch) = &hydration.patch {
        client::write_file(host, cfg, sandbox_id, "/tmp/nacho.patch", patch).await?;
        cmds.push("git apply --whitespace=nowarn /tmp/nacho.patch 2>/dev/null || true; rm -f /tmp/nacho.patch".to_owned());
    }
    let body = json!({
        "command": cmds.join(" && "),
        "timeoutSeconds": 180
    });
    let _ = client::run_command(host, cfg, sandbox_id, body).await?;
    Ok(())
}

pub(crate) async fn collect_changes<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
) -> Result<Value, HostError> {
    let script = format!(
        "cd {WORKSPACE_ROOT} 2>/dev/null || exit 0; \
         if [ ! -d .git ]; then printf '{{\"is_repo\":false}}'; exit 0; fi; \
         branch=$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo ''); \
         status=$(git status --porcelain -uall 2>/dev/null || true); \
         printf 'BRANCH:%s\\n%s' \"$branch\" \"$status\""
    );
    let out = client::run_command(
        host,
        cfg,
        sandbox_id,
        json!({ "command": script, "timeoutSeconds": 30 }),
    )
    .await?;
    Ok(parse_git_changes(&out.stdout))
}

fn parse_git_changes(raw: &str) -> Value {
    let mut lines = raw.lines();
    let Some(first) = lines.next() else {
        return empty_changes();
    };
    let Some(branch) = first.strip_prefix("BRANCH:") else {
        return empty_changes();
    };
    let mut status_files = Vec::new();
    let mut deleted = Vec::new();
    for line in lines {
        if line.len() < 4 {
            continue;
        }
        let code = line[..2].trim();
        let path = line[3..].trim();
        if path.is_empty() {
            continue;
        }
        if code.contains('D') {
            deleted.push(path.to_owned());
        }
        status_files.push(json!({
            "path": path,
            "status": code,
            "additions": 0,
            "deletions": 0
        }));
    }
    json!({
        "source": "boat_vm",
        "files": {},
        "deleted_files": deleted,
        "status": {
            "is_repo": true,
            "branch": if branch.is_empty() { Value::Null } else { Value::String(branch.to_owned()) },
            "files": status_files,
            "total_additions": 0,
            "total_deletions": 0
        },
        "diffs": {}
    })
}

fn empty_changes() -> Value {
    json!({
        "source": "boat_vm",
        "files": {},
        "deleted_files": [],
        "status": {
            "is_repo": false,
            "branch": null,
            "files": [],
            "total_additions": 0,
            "total_deletions": 0
        },
        "diffs": {}
    })
}

pub(crate) fn workspace_path(rel: &str) -> Option<String> {
    let trimmed = rel.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.split('/').any(|seg| seg == "..") {
        return None;
    }
    Some(format!("{WORKSPACE_ROOT}/{trimmed}"))
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
