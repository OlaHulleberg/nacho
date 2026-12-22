#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

target=target/wasm-test-builds/shared
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_STRIP=symbols CARGO_INCREMENTAL=0
while read -r directory artifact; do
  cargo build --locked --lib --manifest-path "$directory/Cargo.toml" \
    --target wasm32-wasip2 --target-dir "$target"
  test -s "$target/wasm32-wasip2/debug/$artifact.wasm"
done < scripts/ci/wasm-artifacts.txt
