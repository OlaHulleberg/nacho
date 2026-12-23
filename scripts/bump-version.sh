#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 << 'EOF'
Usage:
  scripts/bump-version.sh desktop [patch|minor|major|X.Y.Z]
  scripts/bump-version.sh <plugin-dir> [patch|minor|major|X.Y.Z]

Examples:
  scripts/bump-version.sh desktop            # bumps desktop manifests and both GPUI lockfiles
  scripts/bump-version.sh desktop 0.2.0      # sets Nacho desktop version to 0.2.0
  scripts/bump-version.sh ui-sidebar         # bumps plugins/ui-sidebar/Cargo.toml patch
  scripts/bump-version.sh ui-sidebar minor   # bumps plugins/ui-sidebar/Cargo.toml minor
EOF
  exit 1
}

TARGET="${1:-}"
BUMP="${2:-patch}"
[ -n "$TARGET" ] || usage

python3 - "$TARGET" "$BUMP" << 'PY'
import pathlib, re, sys

target, bump = sys.argv[1], sys.argv[2]

def next_semver(cur: str, spec: str) -> str:
    if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", spec):
        return spec
    m = re.match(r"^([0-9]+)\.([0-9]+)\.([0-9]+)", cur)
    if not m:
        sys.exit(f"Invalid current SemVer: {cur}")
    maj, mino, pat = int(m.group(1)), int(m.group(2)), int(m.group(3))
    if spec == "patch":
        return f"{maj}.{mino}.{pat + 1}"
    if spec == "minor":
        return f"{maj}.{mino + 1}.0"
    if spec == "major":
        return f"{maj + 1}.0.0"
    sys.exit(f"Invalid bump specifier '{spec}' (use patch, minor, major, or X.Y.Z)")

def bump_file(path: pathlib.Path, spec: str):
    if not path.is_file():
        sys.exit(f"File not found: {path}")
    txt = path.read_text()
    m = re.search(r'^version\s*=\s*"([^"]+)"', txt, re.M)
    if not m:
        sys.exit(f"No version field found in {path}")
    old = m.group(1)
    new = next_semver(old, spec)
    updated = re.sub(r'^(version\s*=\s*)"[^"]+"', rf'\1"{new}"', txt, count=1, flags=re.M)
    path.write_text(updated)
    print(f"{path}: {old} -> {new}")
    return new

def sync_renderer_lock(path: pathlib.Path, version: str):
    pattern = r'^(name = "nacho-gpui"\nversion = ")[^"]+("\ndependencies = \[)'
    updated, count = re.subn(pattern, rf'\g<1>{version}\g<2>', path.read_text(), flags=re.M)
    if count != 1:
        sys.exit(f"Expected one local nacho-gpui package in {path}")
    path.write_text(updated)
    print(f"{path}: nacho-gpui -> {version}")

if target == "desktop":
    new_ver = bump_file(pathlib.Path("Packager.toml"), bump)
    bump_file(pathlib.Path("crates/nacho-gpui/Cargo.toml"), new_ver)
    for directory in ("crates/nacho-gpui", "packaging/android"):
        sync_renderer_lock(pathlib.Path(directory) / "Cargo.lock", new_ver)
else:
    plugin_dir = target.removeprefix("plugins/").rstrip("/")
    bump_file(pathlib.Path("plugins") / plugin_dir / "Cargo.toml", bump)
PY
