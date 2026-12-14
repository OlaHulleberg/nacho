"""Build and round-trip the legacy assets and account-neutral cf release."""

import argparse
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

from verify import OUTPUT, PINS, WORKER, check_legacy_config, check_neutral, check_output, require, sha256

HERE = Path(__file__).resolve().parent
IMAGE = "cf-sandbox-image.tar.gz"


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def package_legacy(dist):
    config = check_legacy_config()
    source = (WORKER / "src/worker_app.rs").read_text()
    api = int(re.search(r"const\s+WORKER_API_VERSION:\s*u32\s*=\s*(\d+)", source)[1])
    modules = []
    for name, kind in {
        "entry.mjs": "application/javascript+module",
        "build/index.js": "application/javascript+module",
        "build/index_bg.wasm": "application/wasm",
        "build/package.json": "application/json",
        "build/worker/shim.mjs": "application/javascript+module",
    }.items():
        asset = name.removeprefix("build/").replace("/", "__")
        check_neutral(WORKER / name)
        shutil.copyfile(WORKER / name, dist / asset)
        modules.append({"name": name, "asset": asset, "content_type": kind})
    write_json(dist / "manifest.json", {
        "worker_api": api,
        "main_module": config["main"],
        "compatibility_date": config["compatibility_date"],
        "compatibility_flags": config["compatibility_flags"],
        "modules": modules,
    })
    return api


def stage_project(project, env):
    for name in ("package.json", "package-lock.json", "cloudflare.config.ts", "smoke.mjs", "account.mjs", "leases.mjs", "pool.mjs", "ownership.mjs", "reattach.mjs"):
        shutil.copyfile(HERE / name, project / name)
    (project / "build").mkdir()
    for name in ("entry.mjs", "build/index.js", "build/index_bg.wasm", "build/package.json"):
        shutil.copyfile(WORKER / name, project / name)
    subprocess.run(["npm", "ci", "--ignore-scripts", "--no-fund", "--no-audit"], cwd=project, env=env, check=True)
    cf = project / "node_modules/.bin/cf"
    version = subprocess.check_output([cf, "--version"], cwd=project, env=env, text=True)
    require(version.strip() == PINS["cf"], "Wrong cf version")
    return cf


def stage_container(project):
    source = WORKER.parent / "sandboxd"
    dest = project / "sandboxd"
    (dest / "src").mkdir(parents=True)
    files = [source / name for name in ("Dockerfile", "Cargo.toml", "clippy.toml")]
    for path in files + sorted((source / "src").glob("*.rs")):
        check_neutral(path)
        shutil.copyfile(path, dest / path.relative_to(source))


def save_image(dist, tag, env):
    def inspect():
        return subprocess.check_output([
            "docker", "image", "inspect", "--format", "{{.Os}}/{{.Architecture}} {{.Id}}", tag
        ], text=True, env=env).strip()

    original = inspect()
    require(re.fullmatch(r"linux/amd64 sha256:[0-9a-f]{64}", original), "Wrong image platform")
    path = dist / IMAGE
    with path.open("wb") as stream:
        subprocess.run(["bash", "-eo", "pipefail", "-c", 'docker image save "$1" | gzip -1', "_", tag],
                       stdout=stream, env=env, check=True)
    # The tag belongs to this temporary cf project. Test restoration without it.
    subprocess.run(["docker", "image", "rm", tag], env=env, check=True)
    subprocess.run(["docker", "image", "load", "-i", path], env=env, check=True)
    require(inspect() == original, "Docker archive restored a different image")
    return {"asset": IMAGE, "localReference": tag, "id": original.split()[1]}


def restore(archive, hashes, dest):
    with tarfile.open(archive, "r:gz") as tar:
        members = tar.getmembers()
        require(sorted(item.name for item in members) == sorted(hashes), "Unexpected archive entries")
        for item in members:
            path = Path(item.name)
            require(item.isfile() and path.is_relative_to(OUTPUT) and ".." not in path.parts,
                    "Unsafe Build Output archive member")
            target = dest / item.name
            target.parent.mkdir(parents=True, exist_ok=True)
            with tar.extractfile(item) as source, target.open("xb") as out:
                shutil.copyfileobj(source, out)
            require(sha256(target) == hashes[item.name], "Archive checksum mismatch")


def build_variant(project, cf, env, variant, dist):
    subprocess.run([cf, "build"], cwd=project, env={**env, "NACHO_BUILD_VARIANT": variant}, check=True)
    hashes, tag = check_output(project, variant)
    archive = dist / f"cf-build-output-{variant}.tar.gz"
    with tarfile.open(archive, "w:gz", compresslevel=6) as tar:
        for name in hashes:
            tar.add(project / name, arcname=name)
    record = {"asset": archive.name, "files": hashes}
    if tag:
        record["image"] = save_image(dist, tag, env)
    with tempfile.TemporaryDirectory() as clean:
        restore(archive, hashes, Path(clean))
        subprocess.run([cf, "deploy", "--prebuilt", "--dry-run"], cwd=clean, env=env, check=True)
        if not tag:
            api = json.loads((dist / "manifest.json").read_bytes())["worker_api"]
            observed = Path(clean) / "release.json"
            subprocess.run(["node", project / "smoke.mjs", str(api), observed], cwd=clean, env=env, check=True)
            release = json.loads(observed.read_bytes())
            require(release["git_sha"] == os.environ.get("GITHUB_SHA", "local")
                    and release["sequence"] == int(os.environ.get("GITHUB_RUN_NUMBER", 0))
                    and release["tag"] == os.environ.get("NACHO_CF_RELEASE_TAG", "cf-worker-latest"),
                    "Worker identity differs from release source")
            identity = project / "release.json"
            if identity.exists():
                require(json.loads(identity.read_bytes()) == release, "Worker variants disagree")
            write_json(identity, release)
    if tag:
        subprocess.run(["docker", "image", "rm", tag], env=env, check=True)
    return record


def package(dist, desktop_only):
    dist.mkdir(parents=True, exist_ok=False)
    api = package_legacy(dist)
    variants = {}
    with tempfile.TemporaryDirectory() as temp:
        project = Path(temp)
        env = {"PATH": os.environ["PATH"], "HOME": temp, "CI": "true", "WRANGLER_SEND_METRICS": "false"}
        cf = stage_project(project, env)
        for variant in ("isolate", "r2"):
            variants[variant] = build_variant(project, cf, env, variant, dist)
        release = json.loads((project / "release.json").read_bytes())
        if not desktop_only:
            stage_container(project)
            variants["container"] = build_variant(project, cf, env, "container", dist)
    write_json(dist / "cf-build-output.json", {
        "worker_api": api, "release": release, "tools": PINS, "root": str(OUTPUT), "variants": variants,
    })
    sums = "".join(f"{sha256(path)}  {path.name}\n" for path in sorted(dist.iterdir()))
    (dist / "SHA256SUMS").write_text(sums)
    subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=dist, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path, help="new directory for the release files")
    parser.add_argument("--desktop-only", action="store_true", help="local checks without Docker")
    args = parser.parse_args()
    package(args.destination.resolve(), args.desktop_only)
