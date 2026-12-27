#!/usr/bin/env bash
# Fail closed: the caller builds a fresh image on any missing or inconsistent input.
set -euo pipefail
cd "$RUNNER_TEMP"
image=cf-sandbox-image.tar.gz
index=cf-build-output.json
gh release download cf-worker-latest -R "$GITHUB_REPOSITORY" -p SHA256SUMS -p SHA256SUMS.sigstore.json -p "$index"
gh attestation verify SHA256SUMS --bundle SHA256SUMS.sigstore.json --repo "$GITHUB_REPOSITORY" \
  --source-ref refs/heads/main --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/deploy-cf-worker.yml"
verify() {
  grep -Fx "$(sha256sum "$1")" SHA256SUMS
}
verify "$index"
# Compare with the actual published source, even after a failed or skipped run.
base=$(jq -er '.release.git_sha' "$index")
[[ $base =~ ^[a-f0-9]{40}$ ]]
git -C "$GITHUB_WORKSPACE" diff --quiet "$base" HEAD -- plugins/runtime-cloudflare/sandboxd \
  crates/nacho-workspace crates/nacho-contracts Cargo.toml Cargo.lock
tag=$(jq -er '.variants.container.image.localReference' "$index")
[[ $tag =~ ^cloudflare-build/[0-9a-f]{12}/nacho-host-cf-sandboxcontainer:[0-9a-f]{12}$ ]]
gh release download cf-worker-latest -R "$GITHUB_REPOSITORY" -p "$image"
verify "$image"
docker image load -i "$image"
actual=$(docker image inspect --format '{{.Os}}/{{.Architecture}} {{.Id}}' "$tag")
[[ $actual == "linux/amd64 $(jq -er '.variants.container.image.id' "$index")" ]]
printf 'NACHO_IMAGE_TAG=%s\nNACHO_IMAGE_ARCHIVE=%s/%s\n' "$tag" "$PWD" "$image" >> "$GITHUB_ENV"
