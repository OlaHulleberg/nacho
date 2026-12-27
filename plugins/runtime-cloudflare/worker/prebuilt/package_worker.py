"""Build and round-trip the account-neutral cf release."""

import argparse
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

from verify import CONTAINER_CONFIG, OUTPUT, PINS, WORKER, check_neutral, check_output, js_inputs, require, sha256

HERE = Path(__file__).resolve().parent
IMAGE = "cf-sandbox-image.tar.gz"


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def stage_project(project, env):
    for name in (
        "package.json", "package-lock.json", "cloudflare.config.ts", "smoke.mjs",
        "account.mjs", "leases.mjs", "pool.mjs", "ownership.mjs",
        "reattach.mjs", "retention.mjs", "git_fixture.mjs",
    ):
        shutil.copyfile(HERE / name, project / name)
    helper = WORKER.parent.parent / "github" / "sandbox" / "git_access.py"
    shutil.copyfile(helper, project / "git_access.py")
    for name in (*js_inputs(), "build/index_bg.wasm", "build/package.json"):
        check_neutral(WORKER / name)
        (project / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(WORKER / name, project / name)
    subprocess.run(["npm", "ci", "--ignore-scripts", "--no-fund", "--no-audit"], cwd=project, env=env, check=True)
    cf = project / "node_modules/.bin/cf"
    version = subprocess.check_output([cf, "--version"], cwd=project, env=env, text=True)
    require(version.strip() == PINS["cf"], "Wrong cf version")
    return cf


def stage_container(project):
    source = WORKER.parent / "sandboxd"
    dest = project / "sandboxd"
    root = source.parents[2]
    dest.mkdir(parents=True)
    check_neutral(source / "Dockerfile")
    shutil.copyfile(source / "Dockerfile", dest / "Dockerfile")
    files = [root / "Cargo.toml", source / "Cargo.lock"]
    for crate in (source, root / "crates/nacho-contracts", root / "crates/nacho-workspace"):
        files.append(crate / "Cargo.toml")
        files.extend(path for path in (crate / "src").rglob("*") if path.is_file())
    for path in files:
        check_neutral(path)
        target = dest / path.relative_to(root)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, target)


def save_image(dist, tag, env):
    def inspect():
        return subprocess.check_output([
            "docker", "image", "inspect", "--format", "{{.Os}}/{{.Architecture}} {{.Id}}", tag
        ], text=True, env=env).strip()

    original = inspect()
    require(re.fullmatch(r"linux/amd64 sha256:[0-9a-f]{64}", original), "Wrong image platform")
    path = dist / IMAGE
    if archive := os.getenv("NACHO_IMAGE_ARCHIVE"):
        shutil.copyfile(archive, path)
    else:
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
    if variant == "container" and (reference := env.get("NACHO_IMAGE_TAG")):
        # cf accepts an existing reference as input. Prebuilt deploys load it locally.
        config = project / CONTAINER_CONFIG
        data = json.loads(config.read_bytes())
        require(data["image"] == {"reference": reference}, "Unexpected prebuilt image")
        data["image"] = {"localReference": reference}
        write_json(config, data)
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
            observed = Path(clean) / "release.json"
            subprocess.run(["node", project / "smoke.mjs", observed], cwd=clean, env=env, check=True)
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
    variants = {}
    with tempfile.TemporaryDirectory() as temp:
        project = Path(temp)
        env = {"PATH": os.environ["PATH"], "HOME": temp, "CI": "true", "WRANGLER_SEND_METRICS": "false"}
        cf = stage_project(project, env)
        for variant in ("isolate", "r2"):
            variants[variant] = build_variant(project, cf, env, variant, dist)
        release = json.loads((project / "release.json").read_bytes())
        if not desktop_only:
            if tag := os.getenv("NACHO_IMAGE_TAG"):
                env["NACHO_IMAGE_TAG"] = tag
            else:
                stage_container(project)
            variants["container"] = build_variant(project, cf, env, "container", dist)
    write_json(dist / "cf-build-output.json", {
        "worker_api": release["worker_api"], "release": release, "tools": PINS, "root": str(OUTPUT), "variants": variants,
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
