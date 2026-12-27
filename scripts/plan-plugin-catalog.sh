#!/usr/bin/env bash
set -euo pipefail

mkdir -p target/merge
baseline=target/merge/existing-index.json
live=target/merge/live-index.json
bundled=plugins/plugin-repos/worker/repo-index.json
catalog_stale=false

curl -fsSL --max-time 30 https://repo.nachoapp.dev/index.json -o "$live" || rm -f "$live"
if gh release download "$1" -p repo-index.json -O "$baseline" 2>/dev/null; then
  echo "Loaded existing index from release $1"
  if ! cmp -s "$baseline" "$live"; then
    catalog_stale=true
  fi
elif [ -s "$live" ]; then
  mv "$live" "$baseline"
  echo "Loaded existing index from repo.nachoapp.dev"
elif [ -f "$bundled" ]; then
  cp "$bundled" "$baseline"
  echo "Loaded baseline index from repo"
fi

if [ "$(jq -r .repo.public_key "$baseline")" != "$(jq -r .repo.public_key "$bundled")" ]; then
  echo "::error::Release index does not match the official signing key."
  exit 1
fi
echo "catalog_stale=$catalog_stale" >> "$GITHUB_OUTPUT"
if [[ ${2:-} != --plan-only ]]; then
  cargo run --manifest-path plugins/plugin-repos/publisher/Cargo.toml --release -- verify "$baseline"
  exit 0
fi

detect="$(dirname "$0")/detect-changed-plugins.sh"
removed=target/merge/removed-ids
if [[ $REBUILD == true ]]; then
  bash "$detect" --all > candidates
else
  bash "$detect" --bumped "$baseline" "$removed" > candidates
fi
if [[ $GITHUB_EVENT_NAME == workflow_dispatch || $REBUILD == true ]] ||
   ! git diff --quiet "$BEFORE" HEAD -- plugins/plugin-repos/worker; then
  echo "worker_changed=true" >> "$GITHUB_OUTPUT"
elif [[ ! -s candidates && ! -s $removed && $catalog_stale == false ]]; then
  echo "No bumps, removals, worker changes or catalog drift"
  exit 0
fi
echo "publish=true" >> "$GITHUB_OUTPUT"
