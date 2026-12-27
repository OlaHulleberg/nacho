"""Describe the verified static binaries at their immutable download URLs."""

from datetime import datetime, timezone
import hashlib
import json
from os import environ as env
from pathlib import Path
import re
import tomllib

source = Path(env["DIR"])
dist = Path("dist")
tag = env["IMMUTABLE_TAG"]
sha = env["GITHUB_SHA"]
manifest = {
    "schema_version": 1,
    "tag": env["RELEASE_TAG"],
    "immutable_tag": tag,
    "version": tomllib.loads((source / "Cargo.toml").read_text())["package"]["version"],
    "git_sha": sha,
    "build_id": sha[:12],
    "built_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "artifacts": {},
}
if env["NAME"] == "acp-proxy":
    api = re.search(r"(?m)^const PROXY_API: u32 = (\d+);", (source / "src/main.rs").read_text())
    manifest.update(proxy_api=int(api[1]), proxy_api_min=15)

for arch in ("x86_64", "aarch64"):
    name = f"nacho-{env['NAME']}-linux-{arch}"
    data = (dist / name).read_bytes()
    if not data:
        raise SystemExit(f"Empty binary: {name}")
    manifest["artifacts"][arch] = {
        "filename": name,
        "url": f"https://github.com/{env['GITHUB_REPOSITORY']}/releases/download/{tag}/{name}",
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
    }

(dist / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
