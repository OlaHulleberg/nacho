#!/usr/bin/env bash
set -euo pipefail

OUT_DIR="${1:-target/wasm-plugins}"
shift || true
mkdir -p "$OUT_DIR"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/wasm-plugins-build}"

if [ "$#" -gt 0 ]; then
  DIRS=("$@")
else
  DIRS=(plugins/*)
fi

TARGET=wasm32-wasip2
FEATURES=()
if [[ "${NACHO_WASM_CORE:-0}" == 1 ]]; then
  TARGET=wasm32-unknown-unknown
  FEATURES=(--features nacho-sdk/core)
fi

BUILT=0
for dir in "${DIRS[@]}"; do
  dir="${dir%/}"
  if [ ! -f "$dir/Cargo.toml" ]; then
    continue
  fi
  if ! grep -q 'cdylib' "$dir/Cargo.toml"; then
    continue
  fi
  crate_name="$(awk -F'"' '/^name[[:space:]]*=/{print $2; exit}' "$dir/Cargo.toml")"
  artifact_name="${crate_name//-/_}.wasm"
  echo "==> Building $dir ($artifact_name, $TARGET)"
  cargo build --manifest-path "$dir/Cargo.toml" --target "$TARGET" "${FEATURES[@]}" --release
  wasm="$CARGO_TARGET_DIR/$TARGET/release/$artifact_name"
  if [ -f "$wasm" ]; then
    cp "$wasm" "$OUT_DIR/$artifact_name"
    BUILT=$((BUILT + 1))
  else
    echo "error: expected $wasm not found after building $dir" >&2
    exit 1
  fi
done

echo "==> Built $BUILT WASM plugin(s) in $OUT_DIR"
if [ "$BUILT" -gt 0 ]; then
  ls -lh "$OUT_DIR"/*.wasm
fi
