use std::collections::BTreeMap;

use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use serde_json::json;

use crate::client::{self, BoatConfig};
use crate::gh_bridge;
use crate::host::{Host, HostError};
use crate::hydrate::{self, BoatSessionState, checked_output};

const BOOTSTRAP_SCRIPT: &str = concat!(
    "python3 -I -c 'import json,os,sys\n",
    "os.umask(0o077)\n",
    "data=json.load(sys.stdin)\n",
    "for d,m in data[\"dirs\"]:\n",
    " os.makedirs(d,exist_ok=True)\n",
    " os.chmod(d,m)\n",
    "for p,m,c in data[\"files\"]:\n",
    " os.makedirs(os.path.dirname(p),exist_ok=True)\n",
    " t=p+\".tmp.\"+str(os.getpid())\n",
    " with open(t,\"w\",encoding=\"utf-8\") as f:\n",
    "  f.write(c)\n",
    " os.chmod(t,m)\n",
    " os.replace(t,p)\n",
    "' <<'NACHO_BOOTSTRAP_EOF'\n",
);

pub(crate) struct BootstrapFile {
    pub path: String,
    pub mode: u32,
    pub content: String,
}

pub(crate) struct BootstrapBundle {
    pub dirs: Vec<(String, u32)>,
    pub files: Vec<BootstrapFile>,
}

pub(crate) struct BootstrapInputs<'a> {
    pub sandbox_id: &'a str,
    pub access: Option<&'a WorkspaceGitAccessRes>,
    pub env: &'a BTreeMap<String, String>,
}

pub(crate) fn build_command(bundle: &BootstrapBundle) -> Result<String, HostError> {
    let dirs: Vec<_> = bundle
        .dirs
        .iter()
        .map(|(path, mode)| json!([path, mode]))
        .collect();
    let files: Vec<_> = bundle
        .files
        .iter()
        .map(|file| json!([file.path, file.mode, file.content]))
        .collect();
    let payload = serde_json::to_string(&json!({ "dirs": dirs, "files": files }))
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    Ok(format!(
        "{BOOTSTRAP_SCRIPT}{payload}\nNACHO_BOOTSTRAP_EOF\n"
    ))
}

fn ensure_basics(access: Option<&WorkspaceGitAccessRes>) -> String {
    let mut command = String::from(
        "set -e\nmkdir -p /home/user/workspace /home/user/.nacho/target\n[ -e /workspace ] || ln -s /home/user/workspace /workspace || sudo -n ln -s /home/user/workspace /workspace\n",
    );
    if access.is_none() {
        command.push_str("if command -v git >/dev/null; then\ngit config --global --get user.name >/dev/null || git config --global user.name Nacho\ngit config --global --get user.email >/dev/null || git config --global user.email nacho@local\nfi\n");
    }
    command
}

pub(crate) async fn install_if_needed<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    inputs: &BootstrapInputs<'_>,
    session: &mut BoatSessionState,
) -> Result<(), HostError> {
    let helper = match inputs.access {
        Some(access) => hydrate::pending_helper_install(access, session)?,
        None => None,
    };
    let gh = if gh_bridge::endpoint(inputs.env).is_some() {
        gh_bridge::pending_install(session)
    } else {
        None
    };
    let mut bundle = BootstrapBundle {
        dirs: Vec::new(),
        files: Vec::new(),
    };
    if let Some(ref item) = helper {
        bundle.dirs.extend(item.dirs.iter().cloned());
        bundle
            .files
            .extend(item.files.iter().map(|file| BootstrapFile {
                path: file.path.clone(),
                mode: file.mode,
                content: file.content.clone(),
            }));
    }
    if let Some(ref item) = gh {
        bundle.dirs.extend(item.dirs.iter().cloned());
        bundle
            .files
            .extend(item.files.iter().map(|file| BootstrapFile {
                path: file.path.clone(),
                mode: file.mode,
                content: file.content.clone(),
            }));
    }
    let mut command = ensure_basics(inputs.access);
    if !bundle.files.is_empty() {
        command.push_str(&build_command(&bundle)?);
    }
    let output = client::run_command(
        host,
        cfg,
        inputs.sandbox_id,
        json!({ "command": command, "timeoutSeconds": 30 }),
    )
    .await?;
    checked_output(output)?;
    if let Some(item) = helper {
        session.helper_version = item.version;
        session.helper_signature = item.signature;
    }
    if let Some(item) = gh {
        session.gh_bridge_revision = item.revision;
    }
    Ok(())
}

pub(crate) struct OwnerBinary {
    pub version: String,
    pub capabilities: Vec<String>,
}

const INSTALL_OWNER: &str = r#"set -eu
mkdir -p /home/user/workspace /home/user/.nacho/bin /home/user/.nacho/target
[ -e /workspace ] || ln -s /home/user/workspace /workspace || sudo -n ln -s /home/user/workspace /workspace
bin=/home/user/.nacho/bin/nacho-workspaced
if [ -n "${NACHO_WORKSPACED_BIN:-}" ]; then exec "$NACHO_WORKSPACED_BIN" --version; fi
need_install=1
if [ -x "$bin" ]; then
  if "$bin" --version 2>/dev/null | grep -q '"blob_batch_v1"'; then
    need_install=0
  fi
fi
if [ "$need_install" -eq 1 ]; then
  tmp=$(mktemp -d /home/user/.nacho/bin/install.XXXXXX)
  trap 'rm -rf "$tmp"' EXIT
  asset=nacho-workspaced-linux-$(uname -m)
  url=https://github.com/OlaHulleberg/nacho/releases/download/workspaced-latest
  if (cd "$tmp" && for f in SHA256SUMS "$asset"; do curl --proto '=https' --proto-redir '=https' -fsSL --max-time 8 "$url/$f" -o "$f"; done && awk -v f="$asset" '$2==f {print $1 "  " f}' SHA256SUMS | sha256sum --status -c - && chmod 755 "$asset" && mv "$asset" "$bin"); then
    :
  elif [ ! -x "$bin" ]; then
    exit 1
  fi
fi
"$bin" --version"#;

pub(crate) async fn owner_version(
    host: &impl Host,
    cfg: &BoatConfig,
    vm: &str,
) -> Result<OwnerBinary, HostError> {
    let out = client::run_command(
        host,
        cfg,
        vm,
        json!({"command":INSTALL_OWNER,"timeoutSeconds":25}),
    )
    .await?;
    let v: serde_json::Value = serde_json::from_str(&checked_output(out)?)
        .map_err(|e| HostError::new("workspace_unavailable", e.to_string()))?;
    let version = v["version"]
        .as_str()
        .filter(|version| !version.is_empty())
        .ok_or_else(|| HostError::new("workspace_unavailable", "Workspace v2 required"))?;
    let capabilities: Vec<String> = v["capabilities"]
        .as_array()
        .map(|caps| {
            caps.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if !capabilities.iter().any(|cap| cap == "workspace_v2") {
        return Err(HostError::new(
            "workspace_unavailable",
            "Workspace v2 required",
        ));
    }
    Ok(OwnerBinary {
        version: version.to_owned(),
        capabilities,
    })
}
