"""Check the pinned cf output against the existing deployment contract."""

import hashlib
import json
import re
import tomllib
from pathlib import Path

WORKER = Path(__file__).resolve().parents[1]
PINS = json.loads((WORKER / "prebuilt/package.json").read_bytes())["dependencies"]
OUTPUT = Path(".cloudflare/output/v1")
DEFAULT = OUTPUT / "workers/default"
CONTAINER = "nacho-host-cf-sandboxcontainer"
CONTAINER_CONFIG = OUTPUT / f"containers/{CONTAINER}/container.config.json"
CLASSES = {"NACHO_SESSION": "NachoSessionDo", "SANDBOX_CONTAINER": "SandboxContainer"}


def js_inputs():
    yield from ("entry.mjs", "attachments.mjs", "git_proxy.mjs", "gh_proxy.mjs")
    yield "build/index.js"
    yield "build/index_bg.js"
    for snippet in sorted((WORKER / "build/snippets").glob("*/inline*.js")):
        yield snippet.relative_to(WORKER)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check_neutral(path):
    data = path.read_bytes()
    if path.suffix == ".rs":
        data = re.sub(rb"(?m)^\s*pub ((?:active_)?account_id|secret): (Option<String>|bool|String),\s*$", b"", data)
        data = data.replace(b"account_id: Option<&str>", b"")
    forbidden = (
        rb"(?<![0-9a-fA-F])[0-9a-fA-F]{32}(?![0-9a-fA-F])",
        rb"(?i)(?:account_?id|(?:cloudflare|cf|nacho)_api_(?:token|key)|secret|password)"
        rb"""["']?\s*[:=]\s*["']?[\w./+-]+""",
        rb"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----|(?:gh[pousr]_|github_pat_|cfat_)[\w-]{20,}",
        rb"[\w-]+\.workers\.dev",
    )
    for pattern in forbidden:
        require(not re.search(pattern, data), f"Potential account data or secret in {path.name}")


def check_wrangler_config():
    config = tomllib.loads((WORKER / "wrangler.toml").read_text())
    require(config["name"] == "nacho-host-cf" and config["main"] == "entry.mjs", "Worker changed")
    require(config["durable_objects"]["bindings"] == [
        {"name": name, "class_name": cls} for name, cls in CLASSES.items()
    ], "Durable Object bindings changed")
    require(config["migrations"] == [
        {"tag": "v1", "new_sqlite_classes": ["NachoSessionDo"]},
        {"tag": "v2", "new_sqlite_classes": ["SandboxContainer"]},
    ], "Review Durable Object lifecycle before publishing new migrations")
    require(config["worker_loaders"] == [{"binding": "LOADER"}], "Worker loader changed")
    require(config["r2_buckets"] == [
        {"binding": "NACHO_STORAGE", "bucket_name": "nacho-storage"}
    ], "R2 binding changed")
    require(config["vars"] == {"NACHO_CONTAINER_SIZE": "2 vCPU / 8 GiB / 20 GB"}, "Size changed")
    require(config["containers"] == [{
        "class_name": "SandboxContainer", "image": "../sandboxd/Dockerfile",
        "image_build_context": "../../..",
        "instance_type": {"vcpu": 2, "memory_mib": 8192, "disk_mb": 20000}, "max_instances": 10,
    }], "Sandbox image or resources changed")
    return config


def expected_worker(variant, wasm):
    config = check_wrangler_config()
    env = {
        name: {"type": "durable-object", "worker": config["name"], "exportName": cls}
        for name, cls in CLASSES.items()
    }
    env["LOADER"] = {"type": "worker-loader"}
    env["NACHO_CONTAINER_SIZE"] = {"type": "text", "value": config["vars"]["NACHO_CONTAINER_SIZE"]}
    if variant != "isolate":
        env["NACHO_STORAGE"] = {"type": "r2", "name": "nacho-storage"}
    exports = {cls: {"type": "durable-object", "storage": "sqlite"} for cls in CLASSES.values()}
    if variant == "container":
        exports["SandboxContainer"]["container"] = CONTAINER
    return {
        "name": config["name"],
        "compatibilityDate": config["compatibility_date"],
        "compatibilityFlags": config["compatibility_flags"],
        "workersDev": True,
        "observability": {"enabled": True},
        "env": env,
        "exports": exports,
        "manifest": {
            "type": "complete",
            "mainModule": "entry.js",
            "modules": {
                "entry.js": {"type": "esm"},
                "entry.js.map": {"type": "sourcemap"},
                wasm: {"type": "wasm"},
            },
        },
    }


def check_container(path):
    config = json.loads(path.read_bytes())
    tag = config["image"]["localReference"]
    require(re.fullmatch(rf"cloudflare-build/[a-f0-9]{{12}}/{CONTAINER}:[a-f0-9]{{12}}", tag),
            "Expected a local cf-built image")
    require(config == {
        "name": CONTAINER,
        "maxInstances": 10,
        "instanceType": {"vcpu": 2, "memoryMib": 8192, "diskMb": 20000},
        "image": {"localReference": tag},
    }, "Unexpected container configuration")
    return tag


def check_output(root, variant):
    source = WORKER / "build/index_bg.wasm"
    # Wrangler's module filename uses SHA-1. Release integrity uses SHA-256.
    wasm = hashlib.sha1(source.read_bytes()).hexdigest() + "-index_bg.wasm"
    expected = expected_worker(variant, wasm)
    files = {OUTPUT / "config.json", DEFAULT / "worker.config.json"}
    files.update(DEFAULT / "bundle" / name for name in expected["manifest"]["modules"])
    if variant == "container":
        files.add(CONTAINER_CONFIG)
    actual = set()
    for path in (root / OUTPUT).rglob("*"):
        require(not path.is_symlink(), "Symlink in Build Output")
        if not path.is_dir():
            require(path.is_file(), "Non-file in Build Output")
            actual.add(path.relative_to(root))
    require(actual == files, "Missing or unexpected Build Output files")
    require(json.loads((root / OUTPUT / "config.json").read_bytes()) == {
        "producer": {"name": "wrangler", "version": PINS["wrangler"]},
        "buildContext": {"isPreview": False},
    }, "Unexpected producer, preview or account settings")
    require(json.loads((root / DEFAULT / "worker.config.json").read_bytes()) == expected,
            "Worker bindings, exports, routes or module manifest changed")
    bundle = root / DEFAULT / "bundle"
    require(sha256(bundle / wasm) == sha256(source), "Bundled WASM differs from worker-build")
    entry = (bundle / "entry.js").read_text()
    require(f'from "./{wasm}"' in entry, "WASM import missing")
    exports = re.search(r"export\s*\{([^{}]+)\};", entry)
    require(exports and {item.split()[-1] for item in exports[1].split(",")} ==
            {*CLASSES.values(), "default"}, "Missing Worker entrypoint or Durable Object export")
    source_map = json.loads((bundle / "entry.js.map").read_bytes())
    expected_sources = sorted((WORKER / name).read_text() for name in js_inputs())
    require(sorted(source_map["sourcesContent"]) == expected_sources, "Unexpected source map inputs")
    for path in files:
        check_neutral(root / path)
    tag = check_container(root / CONTAINER_CONFIG) if variant == "container" else None
    return {str(path): sha256(root / path) for path in sorted(files)}, tag
