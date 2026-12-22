"""Classify the checked-out PR merge against its first parent."""

import json
import subprocess
import sys
import tomllib
from pathlib import Path

WORKER = Path("plugins/runtime-cloudflare/worker")
GLOBAL = {"Cargo.toml", "clippy.toml", "rust-toolchain.toml", ".github/workflows/ci.yml"}
SHARED = ("crates/nacho-contracts/", "crates/nacho-sdk/", "crates/nacho-wit/")
SHARDS = 4


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def external_packages(revision):
    packages = tomllib.loads(git("show", f"{revision}:Cargo.lock"))["package"]
    return {(p["name"], p["version"], p["source"]): p for p in packages if "source" in p}


def embedded_plugins():
    manifest = tomllib.loads((WORKER / "Cargo.toml").read_text())
    return {
        (WORKER / dep["path"]).resolve()
        for dep in manifest["dependencies"].values()
        if isinstance(dep, dict) and "path" in dep
    }


def classify(base):
    paths = git("diff", "--no-renames", "--name-only", "-z", base, "HEAD").split("\0") if base else []
    global_change = not base or any(p in GLOBAL or p.startswith("scripts/ci/") for p in paths)
    all_rust = global_change or any(p.startswith(SHARED) for p in paths)
    if not all_rust and "Cargo.lock" in paths:
        all_rust = external_packages(base) != external_packages("HEAD")

    workspace = proxy = gpui = workers = repos = all_rust
    web = global_change
    native = {str(p.parent) for p in Path("plugins").glob("*/Cargo.toml")
              if "native" in tomllib.loads(p.read_text()).get("features", {})}
    touched = set()
    embedded = embedded_plugins()
    for path in paths:
        if path.startswith(("site/", "docs/", "assets/", "crates/nacho-web/")):
            web = True
        if path.startswith(("crates/", "plugins/")) or path in {"Cargo.lock", "scripts/prebuild-test-wasm.sh"}:
            workspace = True
        if path.startswith(("crates/nacho-gpui/", "crates/nacho-host-local/", "crates/nacho-kernel/")):
            gpui = True
        if path.startswith(("plugins/runtime-cloudflare/worker/", "plugins/runtime-cloudflare/isolate/",
                            "plugins/runtime-cloudflare/sandboxd/", "crates/nacho-kernel/")):
            workers = True
        elif path.startswith(("plugins/plugin-repos/worker/", "plugins/plugin-repos/publisher/")):
            repos = True
        elif path.startswith("plugins/acp-remote/proxy/"):
            proxy = True
        elif path.startswith("plugins/"):
            directory = Path(*Path(path).parts[:2])
            if directory.resolve() in embedded:
                workers = True
            touched.add(str(directory))
            if path.startswith("plugins/boat-client/"):
                touched.update(["plugins/acp-host-boat", "plugins/sandbox-boat"])

    selected = sorted(native if all_rust else touched & native)
    count = min(SHARDS, len(selected))
    return {
        "rust_workspace": workspace,
        "plugins_scope": "all" if all_rust else " ".join(selected) or "none",
        "plugin_shards": [{"index": i, "plugins": selected[i::count]} for i in range(count)] or [{}],
        "acp_proxy": proxy,
        "gpui": gpui,
        "workers": workers,
        "plugin_repos": repos,
        "web": web,
    }


if __name__ == "__main__":
    for key, value in classify(sys.argv[1] if len(sys.argv) > 1 else None).items():
        print(f"{key}={value if isinstance(value, str) else json.dumps(value)}")
