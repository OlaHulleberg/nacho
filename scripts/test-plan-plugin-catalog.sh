#!/usr/bin/env bash
set -euo pipefail

root=$(pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
ln -s "$root/rust-toolchain.toml" .
mkdir -p plugins/plugin-repos/worker plugins/example artifacts
ln -s "$root/plugins/plugin-repos/publisher" plugins/plugin-repos/publisher
cat > plugins/example/Cargo.toml <<'EOF'
[package]
name = "example"
version = "1.0.0"
[lib]
crate-type = ["cdylib"]
EOF
export NACHO_REPO_SIGNING_KEY
NACHO_REPO_SIGNING_KEY=$(printf '%064d' 1)
export GITHUB_OUTPUT="$tmp/output"

build_index() {
  cargo run --manifest-path plugins/plugin-repos/publisher/Cargo.toml --release -- build-index \
    --plugins-dir plugins --artifacts-dir artifacts --release-base-url https://example.org \
    --changed-out changed --removed-out removed "$@"
}

build_index --out hosted.json
cp hosted.json plugins/plugin-repos/worker/repo-index.json
echo wasm > artifacts/example.wasm
build_index --out release.json
rm artifacts/example.wasm

gh() { cp release.json "${!#}"; }
curl() { [[ -f hosted.json ]] && cp hosted.json "${!#}"; }
export -f gh curl

check_retry() {
  : > "$GITHUB_OUTPUT"
  bash "$root/scripts/plan-plugin-catalog.sh" plugins-latest
  grep -qx "catalog_stale=$1" "$GITHUB_OUTPUT"
  baseline=target/merge/existing-index.json
  cmp release.json "$baseline"
  candidates=$(bash "$root/scripts/detect-changed-plugins.sh" --bumped "$baseline")
  [[ -z "$candidates" ]]
  build_index --merge-index "$baseline" --out retry.json
  [[ ! -s changed && ! -s removed ]]
}

# No-op, retry, and removal detection cannot invoke the Rust publisher.
check_plan() (
  cargo() { exit 1; }
  git() { [[ $1 == diff ]] || exit 1; }
  export -f cargo git
  export REBUILD=false GITHUB_EVENT_NAME=push BEFORE=previous
  : > "$GITHUB_OUTPUT"
  bash "$root/scripts/plan-plugin-catalog.sh" plugins-latest --plan-only
  cmp release.json target/merge/existing-index.json
  [[ ! -s candidates ]]
  if [[ $1 == publish ]]; then
    grep -qx publish=true "$GITHUB_OUTPUT"
  else
    ! grep -qx publish=true "$GITHUB_OUTPUT" || exit 1
  fi
)
check_plan publish
check_retry true
cp release.json hosted.json
check_plan skip
check_retry false
mv plugins/example example
check_plan publish
grep -qx example target/merge/removed-ids
build_index --merge-index target/merge/existing-index.json --out pruned.json
grep -qx example removed
mv example plugins/example
rm hosted.json
check_plan publish
check_retry true

sed -i 's/1\.0\.0/2.0.0/' release.json
if bash "$root/scripts/plan-plugin-catalog.sh" plugins-latest; then
  echo "Accepted a tampered release index" >&2
  exit 1
fi
