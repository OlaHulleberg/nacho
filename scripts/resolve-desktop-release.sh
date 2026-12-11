#!/usr/bin/env bash
set -euo pipefail

EVENT_NAME="${EVENT_NAME:-push}"
REF_TYPE="${REF_TYPE:-branch}"
REF_NAME="${REF_NAME:-main}"
INPUT_VERSION="${INPUT_VERSION:-}"
INPUT_CHANNEL="${INPUT_CHANNEL:-desktop-latest}"
INPUT_PRERELEASE="${INPUT_PRERELEASE:-false}"
PACKAGER_FILE="${PACKAGER_FILE:-Packager.toml}"

emit() {
  local key="$1"
  local val="$2"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "${key}=${val}" >> "$GITHUB_OUTPUT"
  else
    echo "${key}=${val}"
  fi
}

resolve_next_version() {
  local packager_ver
  packager_ver=$(python3 -c '
import pathlib, re, sys
txt = pathlib.Path(sys.argv[1]).read_text()
m = re.search(r"^version\s*=\s*\"([0-9]+\.[0-9]+\.[0-9]+)\"", txt, re.M)
print(m.group(1) if m else "0.1.0")
' "$PACKAGER_FILE")

  local tags
  tags=$(git tag -l 'desktop-v*')

  python3 -c '
import re, sys
packager_ver = sys.argv[1]
tags = [t.strip() for t in sys.argv[2].splitlines() if t.strip()]

def parse(v):
    return tuple(int(x) for x in v.split("."))

stable = []
for t in tags:
    m = re.fullmatch(r"desktop-v([0-9]+\.[0-9]+\.[0-9]+)", t)
    if m:
        stable.append((parse(m.group(1)), m.group(1), t))

if not stable:
    print(f"{packager_ver}|")
    sys.exit(0)

stable.sort(key=lambda x: x[0])
last_tuple, last_ver, last_tag = stable[-1]
pkg_tuple = parse(packager_ver)

if pkg_tuple > last_tuple:
    next_ver = packager_ver
else:
    next_ver = f"{last_tuple[0]}.{last_tuple[1]}.{last_tuple[2] + 1}"

print(f"{next_ver}|{last_tag}")
' "$packager_ver" "$tags"
}

has_desktop_changes_since() {
  local base_ref="$1"
  if [ -z "$base_ref" ]; then
    return 0
  fi
  local base_sha head_sha
  base_sha=$(git rev-parse "${base_ref}^{commit}" 2>/dev/null || true)
  head_sha=$(git rev-parse "HEAD^{commit}")
  if [ -n "$base_sha" ] && [ "$base_sha" = "$head_sha" ]; then
    return 1
  fi
  local changed
  changed=$(git diff --name-only "$base_ref" HEAD -- \
    crates/ Packager.toml packaging/ assets/icons/ Cargo.toml Cargo.lock)
  [ -n "$changed" ]
}

if [ "$EVENT_NAME" = "workflow_dispatch" ]; then
  if [ -n "$INPUT_VERSION" ]; then
    VERSION="${INPUT_VERSION#desktop-v}"
    VERSION="${VERSION#v}"
  else
    IFS='|' read -r VERSION _ <<< "$(resolve_next_version)"
  fi
  emit "should_release" "true"
  emit "version" "$VERSION"
  emit "tag" "desktop-v${VERSION}"
  emit "channel" "$INPUT_CHANNEL"
  emit "prerelease" "$INPUT_PRERELEASE"
  exit 0
fi

if [ "$REF_TYPE" = "tag" ]; then
  VERSION="${REF_NAME#desktop-v}"
  if [[ "$VERSION" == *-* ]]; then
    CHANNEL="desktop-beta"
    PRE="true"
  else
    CHANNEL="desktop-latest"
    PRE="false"
  fi
  emit "should_release" "true"
  emit "version" "$VERSION"
  emit "tag" "desktop-v${VERSION}"
  emit "channel" "$CHANNEL"
  emit "prerelease" "$PRE"
  exit 0
fi

IFS='|' read -r VERSION LAST_TAG <<< "$(resolve_next_version)"
if ! has_desktop_changes_since "$LAST_TAG"; then
  emit "should_release" "false"
  emit "version" ""
  emit "tag" ""
  emit "channel" "desktop-latest"
  emit "prerelease" "false"
  exit 0
fi

emit "should_release" "true"
emit "version" "$VERSION"
emit "tag" "desktop-v${VERSION}"
emit "channel" "desktop-latest"
emit "prerelease" "false"
