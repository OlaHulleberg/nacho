use std::collections::BTreeMap;

use nacho_contracts::exec::{RepoHydration, hydration_branch, hydration_oid, hydration_remote};
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use serde_json::json;

use crate::client::{self, BoatConfig};
use crate::host::{Host, HostError};
use crate::hydrate::checked_output;
use crate::manifest::WORKSPACE_ROOT;

pub(crate) const HYDRATE_SCRIPT: &str = r#"set -efu
ws="$NACHO_HYDRATE_WS"
mkdir -p "$ws" /home/user/.nacho
remote="${NACHO_GIT_REMOTE_URL:-${NACHO_HYDRATE_REMOTE:-}}"
origin="${NACHO_GIT_CANONICAL_URL:-$remote}"
branch="${NACHO_HYDRATE_BRANCH:-}"
commit="${NACHO_HYDRATE_COMMIT:-}"
bundle="${NACHO_HYDRATE_BUNDLE_PATH:-}"
patch="${NACHO_HYDRATE_PATCH_PATH:-}"
if [ -z "$remote" ] && [ -z "$bundle" ]; then
  printf 'no_source\n'
  exit 0
fi
stage=$(mktemp -d /home/user/.nacho/clone.XXXXXX)
pin_root="refs/nacho/hydrate/${stage##*/}"
pins=""
clear_pins() {
  for oid in $pins; do
    git -C "$stage" update-ref --no-deref -d "$pin_root/$oid" "$oid" || true
  done
  pins=""
}
cleanup() {
  clear_pins
  if [ "$stage" != "$ws" ]; then rm -rf "$stage"; fi
  if [ -n "$bundle" ]; then rm -f -- "$bundle"; fi
  if [ -n "$patch" ]; then rm -f -- "$patch"; fi
}
trap cleanup EXIT
clone_once() {
  rm -rf "$stage"
  mkdir -p "$stage"
  if [ -n "$bundle" ]; then
    git -C "$stage" init -q
    return $?
  fi
  if [ -n "$branch" ] && [ "$branch" != "HEAD" ]; then
    if git clone --depth 50 --no-tags --single-branch --branch "$branch" -- "$remote" "$stage"; then
      return 0
    fi
    rm -rf "$stage"
    mkdir -p "$stage"
  fi
  git clone --depth 50 --no-tags -- "$remote" "$stage"
}
existing=0
if [ -e "$ws/.git" ]; then
  rmdir "$stage"
  stage="$ws"
  existing=1
else
cloned=0
for attempt in 1 2 3; do
  if clone_once; then
    cloned=1
    break
  fi
  if [ "$attempt" -lt 3 ]; then
    sleep "$attempt"
  fi
done
if [ "$cloned" -ne 1 ]; then
  exit 1
fi
fi
if [ -n "$remote" ]; then
  if git -C "$stage" remote get-url origin >/dev/null 2>&1; then
    git -C "$stage" remote set-url -- origin "$remote"
  else
    git -C "$stage" remote add -- origin "$remote"
  fi
elif [ -n "$bundle" ]; then
  git -C "$stage" remote remove origin >/dev/null 2>&1 || true
fi
if [ "$existing" = 0 ] && [ -n "$bundle" ] && [ -n "$remote" ]; then
  git -C "$stage" fetch --depth 50 --no-tags -- origin '+refs/heads/*:refs/remotes/origin/*'
fi
prerequisites="${NACHO_HYDRATE_PREREQUISITES:-}"
if [ -n "$bundle" ]; then
  header=$(LC_ALL=C sed -n '/^$/q;s/^-\([[:xdigit:]]\{40\}\) .*/\1/p' "$bundle")
  prerequisites="$prerequisites $header"
fi
for oid in $prerequisites; do
  pins="$pins $oid"
  if git -C "$stage" cat-file -e "$oid" 2>/dev/null; then
    git -C "$stage" update-ref --no-deref "$pin_root/$oid" "$oid"
  else
    git -C "$stage" fetch --no-tags -- origin "$oid:$pin_root/$oid"
  fi
done
if [ -n "$bundle" ]; then
  heads=$(git -C "$stage" bundle unbundle "$bundle")
  if [ -z "$commit" ]; then
    ref=HEAD
    if [ -n "$branch" ] && [ "$branch" != HEAD ]; then ref="refs/heads/$branch"; fi
    commit=$(printf '%s\n' "$heads" | awk -v ref="$ref" '$2==ref { print $1; exit }')
    [ -n "$commit" ] || exit 1
  fi
fi
if [ -n "$commit" ]; then
  if ! git -C "$stage" cat-file -e "${commit}^{commit}" 2>/dev/null; then
    git -C "$stage" fetch --depth 50 --no-tags -- origin "$commit" || git -C "$stage" fetch --no-tags -- origin "$commit"
  fi
  if [ -n "$branch" ] && [ "$branch" != "HEAD" ]; then
    git -C "$stage" checkout --force -B "$branch" "$commit" --
  else
    git -C "$stage" checkout --force --detach "$commit" --
  fi
elif [ -n "$branch" ] && [ "$branch" != "HEAD" ]; then
  if [ "$existing" = 1 ] && [ -n "$origin" ]; then
    if git -C "$stage" fetch --depth 50 --no-tags -- origin "refs/heads/$branch"; then
      git -C "$stage" checkout --force -B "$branch" FETCH_HEAD --
    fi
  elif git -C "$stage" rev-parse --verify "refs/heads/$branch" >/dev/null 2>&1; then
    git -C "$stage" checkout --force "$branch" --
  elif git -C "$stage" rev-parse --verify "refs/remotes/origin/$branch" >/dev/null 2>&1; then
    git -C "$stage" checkout --force -B "$branch" "refs/remotes/origin/$branch" --
  fi
fi
if [ -n "$origin" ]; then
  git -C "$stage" remote set-url -- origin "$origin"
fi
if [ -n "$patch" ]; then
  if git -C "$stage" apply --check "$patch"; then
    git -C "$stage" apply --whitespace=nowarn "$patch"
  else
    git -C "$stage" apply --reverse --check "$patch"
  fi
fi
set_default() {
  if ! git -C "$stage" config --get "$1" >/dev/null 2>&1; then
    git -C "$stage" config "$1" "$2"
  fi
}
set_default user.name "${NACHO_GIT_USER_NAME:-Nacho}"
set_default user.email "${NACHO_GIT_USER_EMAIL:-nacho@local}"
set_default push.autoSetupRemote true
if git -C "$stage" config --get remote.origin.url >/dev/null 2>&1; then
  cur_branch=$(git -C "$stage" symbolic-ref --short HEAD 2>/dev/null || true)
  if [ -n "$cur_branch" ]; then
    set_default "branch.${cur_branch}.remote" origin
    set_default "branch.${cur_branch}.merge" "refs/heads/${cur_branch}"
  fi
fi
clear_pins
if [ "$existing" = 1 ]; then
  printf 'already_hydrated\n'
  exit 0
fi
python3 -I -c 'import os,shutil,sys
src,dst=sys.argv[1],sys.argv[2]
for name in os.listdir(src):
 sp=os.path.join(src,name)
 dp=os.path.join(dst,name)
 if not os.path.lexists(dp):
  shutil.move(sp,dp)
' "$stage" "$ws"
printf 'hydrated\n'
"#;

pub(crate) fn repo_key(
    hydration: Option<&RepoHydration>,
    access: Option<&WorkspaceGitAccessRes>,
) -> Option<String> {
    if let Some(h) = hydration {
        if h.bundle_base64.is_some() || h.patch.is_some() || !h.prerequisites.is_empty() {
            return Some(nacho_boat_client::ownership::digest(
                serde_json::to_vec(h).ok()?,
            ));
        }
        if let Some(remote) = h
            .remote_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(format!(
                "remote:{remote}:{}:{}",
                h.branch.as_deref().unwrap_or_default(),
                h.commit.as_deref().unwrap_or_default()
            ));
        }
    }
    access
        .and_then(|a| {
            a.remote_url
                .as_deref()
                .or_else(|| a.env.get("NACHO_GIT_REMOTE_URL").map(String::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|remote| format!("access:{remote}"))
}

struct StageInput<'a> {
    prefix: &'a str,
    content: &'a str,
    decode_base64: bool,
}

async fn stage_temp_file(
    host: &impl Host,
    cfg: &BoatConfig,
    vm: &str,
    input: StageInput<'_>,
) -> Result<String, HostError> {
    let mk = client::run_command(
        host,
        cfg,
        vm,
        json!({"command":format!("mktemp /tmp/nacho-{}.XXXXXXXXXX", input.prefix),"timeoutSeconds":10}),
    )
    .await?;
    let path = checked_output(mk)?.trim().to_owned();
    let expected = format!("/tmp/nacho-{}.", input.prefix);
    if !path
        .strip_prefix(&expected)
        .is_some_and(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(HostError::new("boat_workspace", "Invalid staging path"));
    }
    if input.decode_base64 {
        let b64_path = format!("{path}.b64");
        client::write_file(host, cfg, vm, &b64_path, input.content).await?;
        let decode_cmd = format!(
            "trap 'rm -f {b64_path}' EXIT; python3 -I -c 'import base64,sys; open(sys.argv[2],\"wb\").write(base64.b64decode(open(sys.argv[1]).read().strip(),validate=True))' {b64_path} {path}"
        );
        checked_output(
            client::run_command(
                host,
                cfg,
                vm,
                json!({"command":decode_cmd,"timeoutSeconds":30}),
            )
            .await?,
        )?;
    } else {
        client::write_file(host, cfg, vm, &path, input.content).await?;
    }
    Ok(path)
}

fn source_env(h: &RepoHydration, env: &mut BTreeMap<String, String>) -> Result<(), HostError> {
    if h.prerequisites.iter().any(|s| !hydration_oid(s))
        || h.branch.as_deref().is_some_and(|s| !hydration_branch(s))
        || h.commit.as_deref().is_some_and(|s| !hydration_oid(s))
        || h.remote_url
            .as_deref()
            .is_some_and(|s| !hydration_remote(s))
    {
        return Err(HostError::new(
            "invalid_hydration",
            "Invalid repository source",
        ));
    }
    env.insert(
        "NACHO_HYDRATE_PREREQUISITES".into(),
        h.prerequisites.join(" "),
    );
    if let Some(remote) = h
        .remote_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        env.insert("NACHO_HYDRATE_REMOTE".to_owned(), remote.to_owned());
    }
    if let Some(branch) = h.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env.insert("NACHO_HYDRATE_BRANCH".to_owned(), branch.to_owned());
    }
    if let Some(commit) = h.commit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env.insert("NACHO_HYDRATE_COMMIT".to_owned(), commit.to_owned());
    }
    Ok(())
}

async fn hydration_env(
    host: &impl Host,
    cfg: &BoatConfig,
    vm: &str,
    hydration: Option<&RepoHydration>,
    base_env: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, HostError> {
    let mut env = base_env.clone();
    env.retain(|key, _| !key.starts_with("NACHO_HYDRATE_"));
    for name in ["NACHO_GIT_REMOTE_URL", "NACHO_GIT_CANONICAL_URL"] {
        if env.get(name).is_some_and(|s| !hydration_remote(s)) {
            return Err(HostError::new("invalid_hydration", "Invalid remote URL"));
        }
    }
    env.insert("NACHO_HYDRATE_WS".to_owned(), WORKSPACE_ROOT.to_owned());
    if let Some(h) = hydration {
        source_env(h, &mut env)?;
        if let Some(bundle) = h
            .bundle_base64
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let path = stage_temp_file(
                host,
                cfg,
                vm,
                StageInput {
                    prefix: "bundle",
                    content: bundle,
                    decode_base64: true,
                },
            )
            .await?;
            env.insert("NACHO_HYDRATE_BUNDLE_PATH".to_owned(), path);
        }
        if let Some(patch) = h.patch.as_deref().filter(|s| !s.trim().is_empty()) {
            let path = stage_temp_file(
                host,
                cfg,
                vm,
                StageInput {
                    prefix: "patch",
                    content: patch,
                    decode_base64: false,
                },
            )
            .await?;
            env.insert("NACHO_HYDRATE_PATCH_PATH".to_owned(), path);
        }
    }
    Ok(env)
}

pub(crate) async fn ensure_hydrated(
    host: &impl Host,
    cfg: &BoatConfig,
    vm: &str,
    hydration: Option<&RepoHydration>,
    base_env: &BTreeMap<String, String>,
) -> Result<bool, HostError> {
    let env = hydration_env(host, cfg, vm, hydration, base_env).await?;
    let command = crate::api::helper_path_command(HYDRATE_SCRIPT, &env);
    let out = client::run_command(
        host,
        cfg,
        vm,
        json!({"command":command,"env":env,"timeoutSeconds":180}),
    )
    .await?;
    let stdout = checked_output(out)?;
    Ok(stdout.lines().last().map(str::trim) == Some("hydrated"))
}
