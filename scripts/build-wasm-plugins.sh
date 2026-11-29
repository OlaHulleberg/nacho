#!/usr/bin/env bash
set -euo pipefail

OUT_DIR="${1:-target/wasm-plugins}"
mkdir -p "$OUT_DIR"

for dir in plugins/*; do
  if [ ! -f "$dir/Cargo.toml" ]; then
    continue
  fi
  if ! grep -q 'cdylib' "$dir/Cargo.toml"; then
    continue
  fi
  echo "==> Building $dir (wasm32-wasip2)"
  cargo build --manifest-path "$dir/Cargo.toml" --target wasm32-wasip2 --release
  for wasm in "$dir"/target/wasm32-wasip2/release/*.wasm; do
    if [ -f "$wasm" ]; then
      cp "$wasm" "$OUT_DIR/"
    fi
  done
done

echo "==> Built WASM plugins in $OUT_DIR:"
ls -lh "$OUT_DIR"/*.wasm
