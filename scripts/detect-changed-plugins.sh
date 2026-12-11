#!/usr/bin/env bash
set -euo pipefail

list_all_cdylib_plugins() {
  for dir in plugins/*; do
    if [ -f "$dir/Cargo.toml" ] && grep -q 'cdylib' "$dir/Cargo.toml"; then
      echo "$dir"
    fi
  done | sort
}

if [ "${1:-}" = "--all" ]; then
  list_all_cdylib_plugins
  exit 0
fi

BASE_SHA="${1:-}"
HEAD_SHA="${2:-HEAD}"

if [ -z "$BASE_SHA" ] || [ "$BASE_SHA" = "0000000000000000000000000000000000000000" ] || ! git cat-file -e "$BASE_SHA^{commit}" 2>/dev/null; then
  list_all_cdylib_plugins
  exit 0
fi

CHANGED_FILES="$(git diff --name-only "$BASE_SHA" "$HEAD_SHA")"
if [ -z "$CHANGED_FILES" ]; then
  exit 0
fi

if echo "$CHANGED_FILES" | grep -Eq '^(crates/(nacho-contracts|nacho-sdk|nacho-wit)/|scripts/build-wasm-plugins\.sh$)'; then
  list_all_cdylib_plugins
  exit 0
fi

echo "$CHANGED_FILES" \
  | sed -n 's#^plugins/\([^/]*\)/.*#plugins/\1#p' \
  | sort -u \
  | while IFS= read -r dir; do
      if [ -f "$dir/Cargo.toml" ] && grep -q 'cdylib' "$dir/Cargo.toml"; then
        echo "$dir"
      fi
    done
