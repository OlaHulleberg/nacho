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

if [ "${1:-}" = "--bumped" ]; then
  INDEX_PATH="${2:-}"
  if [ -z "$INDEX_PATH" ] || [ ! -s "$INDEX_PATH" ]; then
    list_all_cdylib_plugins
    exit 0
  fi
  python3 - "$INDEX_PATH" << 'PY'
import json, pathlib, re, sys

idx = json.loads(pathlib.Path(sys.argv[1]).read_text())
published = {p["id"]: p.get("version", "0.0.0") for p in idx.get("plugins", [])}

def parse_semver(v: str):
    core = v.strip().lstrip("v").split("-", 1)[0]
    parts = [int(x) if x.isdigit() else 0 for x in core.split(".")]
    while len(parts) < 3:
        parts.append(0)
    return tuple(parts[:3])

def toml_str(content: str, key: str):
    for line in content.splitlines():
        trimmed = line.strip()
        if trimmed.startswith("[") and not trimmed.startswith("[package"):
            break
        m = re.match(rf'^{re.escape(key)}\s*=\s*"([^"]+)"', trimmed)
        if m:
            return m.group(1)
    return None

def plugin_id(plugin_dir: pathlib.Path, fallback: str):
    for rel in ("src/manifest.rs", "src/lib.rs"):
        fp = plugin_dir / rel
        if fp.is_file():
            m = re.search(r'const\s+ID\s*:\s*&str\s*=\s*"([^"]+)"', fp.read_text())
            if m:
                return m.group(1)
    return fallback

for d in sorted(pathlib.Path("plugins").glob("*")):
    cargo = d / "Cargo.toml"
    if not d.is_dir() or not cargo.is_file():
        continue
    txt = cargo.read_text()
    if "cdylib" not in txt:
        continue
    crate_name = toml_str(txt, "name") or d.name
    pid = plugin_id(d, crate_name)
    local_ver = toml_str(txt, "version") or "0.1.0"
    pub_ver = published.get(pid)
    if pub_ver is None or parse_semver(local_ver) > parse_semver(pub_ver):
        print(f"plugins/{d.name}")
PY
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

if grep -q '^plugins/boat-client/' <<< "$CHANGED_FILES"; then
  CHANGED_FILES+=$'\nplugins/acp-host-boat/Cargo.toml\nplugins/sandbox-boat/Cargo.toml'
fi

echo "$CHANGED_FILES" \
  | sed -n 's#^plugins/\([^/]*\)/.*#plugins/\1#p' \
  | sort -u \
  | while IFS= read -r dir; do
      if [ -f "$dir/Cargo.toml" ] && grep -q 'cdylib' "$dir/Cargo.toml"; then
        echo "$dir"
      fi
    done
