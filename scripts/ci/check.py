"""Select CI jobs and run core checks from the same merge-base diff."""

import os
from pathlib import Path
import subprocess
import sys
import tomllib

PROXY = "plugins/acp-remote/proxy"
WORKER = "plugins/runtime-cloudflare/worker"
SANDBOXD = "plugins/runtime-cloudflare/sandboxd"
MOBILE = "plugins/runtime-cloudflare/mobile"
GPUI = "crates/nacho-gpui"
MEMBERS = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["members"]
TOOLCHAIN = "rust-toolchain.toml"


def worker_plugins():
    deps = tomllib.loads(Path(WORKER, "Cargo.toml").read_text())["dependencies"]
    directories = [(Path(WORKER) / d["path"]).resolve() for d in deps.values()
                   if isinstance(d, dict) and "path" in d]
    return tuple(f"plugins/{d.name}/" for d in directories if d.parent == Path("plugins").resolve())


def classify(paths):
    def under(*prefixes):
        return any(p.startswith(prefixes) for p in paths)

    shared = ("crates/nacho-contracts/", "crates/nacho-kernel/")
    shared_core = under(*shared, "crates/nacho-sdk/", "crates/nacho-wit/")
    workspace = shared_core or under("scripts/ci/") or bool(paths & {
        "Cargo.toml", "Cargo.lock", "clippy.toml", TOOLCHAIN, ".github/workflows/ci.yml",
    })
    return dict(
        rust=workspace or under("crates/", "plugins/", "assets/", "scripts/prebuild-test-wasm.sh"),
        workspace=workspace,
        gpui=shared_core or bool(paths & {"Cargo.toml", TOOLCHAIN}) or under(
            GPUI + "/", "crates/nacho-host-local/", "plugins/ui-"),
        android_apk=under("packaging/android/", MOBILE + "/"),
        worker=TOOLCHAIN in paths or under(WORKER + "/", "plugins/runtime-cloudflare/isolate/",
                                          *shared, *worker_plugins()),
        web_js=under("crates/nacho-web/web/"),
        site=under("docs/", "site/") or bool(paths & {"assets/nacho-logo.png", "assets/nacho-spinner.webp"}),
        full=False,
    )


def run(*args, **kwargs):
    print("+", *args, flush=True)
    subprocess.run(args, check=True, **kwargs)


def check_plugin(directory):
    manifest = Path(directory, "Cargo.toml")
    args = ["--manifest-path", str(manifest)]
    if directory not in MEMBERS and not manifest.with_suffix(".lock").exists():
        run("cargo", "generate-lockfile", *args)
    args.append("--locked")
    if "native" in tomllib.loads(manifest.read_text()).get("features", {}):
        args.extend(["--features", "native"])
    run("cargo", "metadata", *args, "--format-version", "1", "--no-deps", stdout=subprocess.DEVNULL)
    targets = ["--target", "wasm32-unknown-unknown", "--lib"] if directory.endswith("/worker") else ["--all-targets"]
    run("cargo", "clippy", *args, *targets, "--", "-D", "warnings")
    run("cargo", "test", *args)


def plugin_dirs(paths):
    plugins = {str(m.parent) for m in Path("plugins").glob("*/Cargo.toml")}
    nested = {str(m.parent) for m in Path("plugins").glob("*/*/Cargo.toml")}
    if paths is None:
        return plugins | nested

    selected = set()
    for path in paths:
        if path.startswith("crates/nacho-workspace/"):
            selected.add(SANDBOXD)
        if path.startswith("plugins/"):
            parts = path.split("/")
            child = "/".join(parts[:3])
            selected.add(child if child in nested else "/".join(parts[:2]))
        if path.startswith("plugins/acp-host-boat/tests/"):
            selected.add(PROXY)
    if "plugins/boat-client" in selected:
        selected.update(["plugins/acp-host-boat", "plugins/sandbox-boat"])
    return selected & (plugins | nested)


def checks(paths):
    flags = classify(set(paths or []))
    full = paths is None
    if full or flags["site"]:
        run("node", "site/build.mjs")
    if full or flags["web_js"]:
        web = Path("crates/nacho-web/web")
        run("node", "--test", *sorted(web.glob("tests/*.test.js")))
        run("npx", "--yes", "-p", "typescript@7.1.2", "tsc", "-p", web / "tsconfig.json", "--noEmit")
    if not (full or flags["rust"]):
        return

    if full or flags["workspace"] or "scripts/prebuild-test-wasm.sh" in paths:
        args = ["--workspace"]
    else:
        args = ["-p", "nacho-kernel"]
        for member in MEMBERS:
            if not member.startswith("crates/"):
                continue
            if any(p.startswith(member + "/") or (member == "crates/nacho-web" and p.startswith("assets/"))
                   for p in paths):
                args.extend(["-p", Path(member).name])
    run("cargo", "clippy", *args, "--locked", "--all-targets", "--", "-D", "warnings")
    env = os.environ.copy()
    if "--workspace" in args or "nacho-host-local" in args:
        run("scripts/prebuild-test-wasm.sh")
        env["NACHO_TEST_WASM_PREBUILT"] = "1"
    run("cargo", "nextest", "run", *args, "--locked", "-j", "2", env=env)

    # The Worker, GPUI and mobile client have dedicated jobs.
    selected = plugin_dirs(None if flags["workspace"] else paths)
    for directory in sorted(selected - {WORKER, MOBILE}):
        check_plugin(directory)


def diff(base):
    names = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", "-z", f"{base}...HEAD"])
    return set(os.fsdecode(names).split("\0")) - {""}


if __name__ == "__main__":
    mode, = sys.argv[1:]
    if mode == "--all":
        checks(None)
    else:
        base = (os.getenv("BASE_SHA") or "HEAD^1") if mode.startswith("--") else mode
        paths = diff(base)
        if mode == "--changes":
            for key, value in classify(paths).items():
                print(f"{key}={str(value or (key == 'full' and os.getenv('FULL') == 'true')).lower()}")
        else:
            checks(paths)
