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

read_packager_version() {
  python3 -c '
import pathlib, re, sys
txt = pathlib.Path(sys.argv[1]).read_text()
m = re.search(r"^version\s*=\s*\"([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)\"", txt, re.M)
if not m:
    sys.exit("No valid SemVer version found in " + sys.argv[1])
print(m.group(1))
' "$PACKAGER_FILE"
}

tag_exists() {
  local tag="$1"
  git rev-parse -q --verify "refs/tags/${tag}" >/dev/null 2>&1
}

resolve_dispatch_version() {
  local packager_ver="$1"
  if ! tag_exists "desktop-v${packager_ver}"; then
    echo "$packager_ver"
    return 0
  fi
  local tags
  tags=$(git tag -l 'desktop-v*')
  python3 -c '
import re, sys
packager_ver = sys.argv[1]
tags = [t.strip() for t in sys.argv[2].splitlines() if t.strip()]

def parse(v):
    return tuple(int(x) for x in v.split("-")[0].split("."))

stable = []
for t in tags:
    m = re.fullmatch(r"desktop-v([0-9]+\.[0-9]+\.[0-9]+)", t)
    if m:
        stable.append((parse(m.group(1)), m.group(1)))

if not stable:
    print(packager_ver)
    sys.exit(0)

stable.sort(key=lambda x: x[0])
last_tuple, _ = stable[-1]
pkg_tuple = parse(packager_ver)
if pkg_tuple > last_tuple:
    print(packager_ver)
else:
    print(f"{last_tuple[0]}.{last_tuple[1]}.{last_tuple[2] + 1}")
' "$packager_ver" "$tags"
}

if [ "$EVENT_NAME" = "workflow_dispatch" ]; then
  if [ -n "$INPUT_VERSION" ]; then
    VERSION="${INPUT_VERSION#desktop-v}"
    VERSION="${VERSION#v}"
  else
    PACKAGER_VER="$(read_packager_version)"
    VERSION="$(resolve_dispatch_version "$PACKAGER_VER")"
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

VERSION="$(read_packager_version)"
TAG="desktop-v${VERSION}"

if tag_exists "$TAG"; then
  echo "Tag ${TAG} already exists; bump version in ${PACKAGER_FILE} to cut a new desktop release." >&2
  emit "should_release" "false"
  emit "version" ""
  emit "tag" ""
  emit "channel" "desktop-latest"
  emit "prerelease" "false"
  exit 0
fi

if [[ "$VERSION" == *-* ]]; then
  CHANNEL="desktop-beta"
  PRE="true"
else
  CHANNEL="desktop-latest"
  PRE="false"
fi

emit "should_release" "true"
emit "version" "$VERSION"
emit "tag" "$TAG"
emit "channel" "$CHANNEL"
emit "prerelease" "$PRE"
