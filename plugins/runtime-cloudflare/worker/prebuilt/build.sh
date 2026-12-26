#!/usr/bin/env bash
set -euo pipefail

destination="${1:?pass a new directory for the release assets}"
destination="$(realpath -m "$destination")"
cd "$(dirname "$0")/.."

if [[ "$(worker-build --version 2>/dev/null || true)" != "0.10.0" ]]; then
  cargo install --locked --version 0.10.0 worker-build
fi
node --test prebuilt/test_attachments.mjs
node --test prebuilt/test_gh_proxy.mjs
worker-build --release
python3 -B prebuilt/package_worker.py "$destination"
python3 -B prebuilt/test_prebuilt.py "$destination"
