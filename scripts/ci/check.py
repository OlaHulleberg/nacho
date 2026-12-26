"""Run the bounded PR checks (--pr), affected suites (base ref), or everything (--all)."""

import os
from pathlib import Path
import subprocess
import sys
import tomllib

PROXY = "plugins/acp-remote/proxy"
WORKER = "plugins/runtime-cloudflare/worker"
GPUI = "crates/nacho-gpui"
MEMBERS = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["members"]
SHARED = ("crates/nacho-contracts/", "crates/nacho-kernel/", "crates/nacho-sdk/", "crates/nacho-wit/")
WORKSPACE = ("Cargo.lock", "crates/nacho-host-local/", "scripts/prebuild-test-wasm.sh", "scripts/ci/wasm-artifacts.txt")


def run(*args, **kwargs):
    print("+", *args, flush=True)
    subprocess.run(args, check=True, **kwargs)


def rust(*args):
    run("cargo", "clippy", *args, "--all-targets", "--", "-D", "warnings")
    run("cargo", "test", *args)


def check_crate(directory, quick):
    manifest = Path(directory) / "Cargo.toml"
    args = ["--manifest-path", str(manifest)]
    if directory in MEMBERS or manifest.with_suffix(".lock").exists():
        args.append("--locked")
    if "native" in tomllib.loads(manifest.read_text()).get("features", {}):
        args.extend(["--features", "native"])
    if quick:
        run("cargo", "metadata", *args, "--format-version", "1", "--no-deps", "--offline",
            stdout=subprocess.DEVNULL)
    elif directory.endswith("/worker"):
        run("cargo", "clippy", *args, "--target", "wasm32-unknown-unknown", "--", "-D", "warnings")
        run("cargo", "test", *args)
    else:
        rust(*args)
    if directory == WORKER:
        run("node", "--test", f"{WORKER}/prebuilt/test_attachments.mjs")
        run("node", "--test", f"{WORKER}/prebuilt/test_gh_proxy.mjs")


def plugin_dirs(paths):
    plugins = {str(m.parent) for m in Path("plugins").glob("*/Cargo.toml")}
    nested = {str(m.parent) for m in Path("plugins").glob("*/*/Cargo.toml")}
    if paths is None:
        return plugins | nested

    selected = set()
    for path in paths:
        if path.startswith("plugins/"):
            parts = path.split("/")
            child = "/".join(parts[:3])
            selected.add(child if child in nested else "/".join(parts[:2]))
        if path.startswith("plugins/acp-host-boat/tests/"):
            selected.add(PROXY)
    if "plugins/boat-client" in selected:
        selected.update(["plugins/acp-host-boat", "plugins/sandbox-boat"])
    return selected & (plugins | nested)


def checks(paths, *, quick=False):
    def changed(*prefixes):
        return paths is None or any(path.startswith(prefixes) for path in paths)

    if changed("docs/", "site/", "assets/"):
        run("node", "site/build.mjs")
    if changed("crates/nacho-web/web/"):
        web = Path("crates/nacho-web/web")
        run("node", "--test", *sorted(web.glob("tests/*.test.js")))
        run("npx", "--yes", "-p", "typescript@7.1.2", "tsc", "-p", web / "tsconfig.json", "--noEmit")

    broad = changed(*SHARED, "Cargo.toml", "clippy.toml", "rust-toolchain.toml",
                    ".github/workflows/ci.yml", "scripts/ci/")
    if not quick and (broad or changed(*WORKSPACE)):
        run("cargo", "clippy", "--workspace", "--locked", "--all-targets", "--", "-D", "warnings")
        run("scripts/prebuild-test-wasm.sh")
        run("cargo", "nextest", "run", "--workspace", "--locked", "-j", "2",
            env=dict(os.environ, NACHO_TEST_WASM_PREBUILT="1"))
    else:
        args = ["--locked", "-p", "nacho-kernel"]
        if changed("crates/nacho-web/", "assets/"):
            args.extend(["-p", "nacho-web"])
        if not quick and changed("crates/nacho-tui/"):
            args.extend(["-p", "nacho-tui"])
        run("cargo", "clippy", *args, "--all-targets", "--", "-D", "warnings")
        run("cargo", "nextest", "run", *args)

    for directory in sorted(plugin_dirs(None if broad else paths)):
        check_crate(directory, quick)

    if broad or changed(f"{GPUI}/", "crates/nacho-host-local/src/", "crates/nacho-host-local/Cargo.toml"):
        if not quick and os.environ.get("GITHUB_ACTIONS"):
            run("sudo", "apt-get", "update")
            run("sudo", "apt-get", "install", "-y", "--no-install-recommends", "pkg-config",
                "libasound2-dev", "libfontconfig1-dev", "libvulkan-dev", "libwayland-dev", "libx11-dev",
                "libxcb1-dev", "libxcb-render0-dev", "libxcb-shape0-dev", "libxcb-xfixes0-dev",
                "libxkbcommon-dev", "libxkbcommon-x11-dev")
        check_crate(GPUI, quick)


if __name__ == "__main__":
    base, = sys.argv[1:]
    if base == "--all":
        checks(None)
    else:
        quick = base == "--pr"
        ref = "HEAD^1" if quick else base
        diff = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", "-z", ref, "HEAD"])
        checks(os.fsdecode(diff).split("\0"), quick=quick)
