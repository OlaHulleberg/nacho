import fcntl
import hashlib
import http.client
import json
import os
import platform
import re
import secrets
import selectors
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def request(port, token, drain=False):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        headers = {"Authorization": "Bearer " + token} if token else {}
        conn.request("POST" if drain else "GET", "/v1/drain" if drain else "/health", headers=headers)
        response = conn.getresponse()
        if drain:
            return response.status
        data = json.loads(response.read(65536))
        if response.status == 200 and isinstance(data, dict) and data.get("ok") is True:
            return data
    except (OSError, ValueError, http.client.HTTPException):
        pass
    finally:
        conn.close()
    return None


def matches(health, expected):
    return (health and isinstance(health.get("instance_generation"), str)
            and health["instance_generation"].strip()
            and all(health.get(k) == expected[k] for k in ("version", "build_id", "proxy_api")))


def download(url, file, timeout):
    result = subprocess.run(["curl", "-qfsSL", "--proto", "=http,https", "--connect-timeout", "10",
                             "--max-time", str(timeout), "-o", str(file), "--", url])
    require(result.returncode == 0, "failed to download release asset")


def version_numbers(version):
    if re.fullmatch(r"\d+\.\d+\.\d+", version):
        return tuple(map(int, version.split(".")))
    return ()


def select_release(known):
    manifest = spec.get("release")
    if not manifest:
        return False
    if known and known["proxy_api"] >= minimum:
        current = version_numbers(known["version"])
        target = version_numbers(manifest["version"])
        if (known["proxy_api"] > manifest["proxy_api"] or current and target and current > target
                or all(known[k] == manifest[k] for k in ("version", "build_id", "proxy_api"))):
            return False
    asset = manifest["artifacts"].get(architecture())
    if not asset:
        return False
    spec.update(binary_url=asset["url"], expected_sha256=asset["sha256"],
                checksums_url=asset["url"].rsplit("/", 1)[0] + "/SHA256SUMS",
                metadata=dict(size=asset["size"], version=manifest["version"],
                              build_id=manifest["build_id"], proxy_api=manifest["proxy_api"]))
    return True


def architecture():
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(platform.machine(), platform.machine())
    require(arch in ("x86_64", "aarch64"), "unsupported architecture")
    return arch


def release(stage):
    arch = architecture()
    url = spec["binary_url"].replace("{arch}", arch)
    if spec["expected_sha256"]:
        metadata = spec.get("metadata", {})
        if metadata:
            verify_sums(stage, spec["checksums_url"], spec["expected_sha256"], url.rsplit("/", 1)[1])
        return url, dict(metadata, sha256=spec["expected_sha256"])
    base, name = urlsplit(url)._replace(query="", fragment="").geturl().rsplit("/", 1)
    download(base + "/manifest.json", stage / "manifest", 15)
    manifest = json.loads((stage / "manifest").read_text())
    artifact = manifest["artifacts"][arch]
    build = manifest["build_id"]
    require(manifest["schema_version"] == 1 and artifact["filename"] == name
            and 0 < manifest.get("proxy_api_min", 1) <= minimum <= manifest["proxy_api"]
            and artifact["size"] > 0
            and re.fullmatch("[0-9a-f]{40}", manifest["git_sha"])
            and build == manifest["git_sha"][:12], "invalid proxy release manifest")
    sums = spec["checksums_url"].replace("{arch}", arch)
    tag = manifest.get("immutable_tag")
    if base.endswith("/acp-proxy-latest"):
        require(manifest["tag"] == "acp-proxy-latest" and tag and tag != manifest["tag"],
                "missing immutable release tag")
        require(re.fullmatch("[a-zA-Z0-9_-][a-zA-Z0-9._-]*", tag), "invalid immutable tag")
        pinned = base.rsplit("/", 1)[0] + "/" + tag
        url = pinned + "/" + name
        require(artifact["url"] == url, "manifest URL mismatch")
        if sums == base + "/SHA256SUMS":
            sums = pinned + "/SHA256SUMS"
    digest = artifact["sha256"]
    verify_sums(stage, sums, digest, name)
    return url, dict(sha256=digest, size=artifact["size"], version=manifest["version"],
                     build_id=build, proxy_api=manifest["proxy_api"])


def verify_sums(stage, sums, digest, name):
    download(sums, stage / "sums", 15)
    require(re.fullmatch("[0-9a-f]{64}", digest)
            and any(line.split() in ([digest, name], [digest, "*" + name])
                    for line in (stage / "sums").read_text().splitlines()), "SHA-256 manifest mismatch")


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def smoke(binary, metadata):
    env = dict(service_env, NACHO_ACP_TOKEN=secrets.token_hex(32), NACHO_ACP_PORT="0",
               TMPDIR=str(binary.parent))
    info = subprocess.check_output([binary, "--version"], timeout=5, env=env, text=True).strip()
    match = re.fullmatch(r"nacho-acp-proxy (\S+) \(proxy_api=(\d+), build_id=([\w.-]+)\)", info)
    require(match and int(match[2]) >= minimum, "invalid candidate version or API")
    identity = dict(version=match[1], proxy_api=int(match[2]), build_id=match[3])
    require(all(metadata.get(k, v) == v for k, v in identity.items()), "manifest identity mismatch")
    with subprocess.Popen([binary, "--bind", "127.0.0.1", "--port", "0"], env=env,
                          stdout=subprocess.PIPE, text=True) as child:
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(child.stdout, selectors.EVENT_READ)
                require(selector.select(5), "candidate smoke timeout")
                line = os.read(child.stdout.fileno(), 1024).decode().strip()
            match = re.fullmatch(r"nacho-acp-proxy listening on 127\.0\.0\.1:(\d+)", line)
            require(match, "candidate did not bind loopback")
            port = int(match[1])
            health = request(port, env["NACHO_ACP_TOKEN"])
            require(matches(health, identity) and not matches(request(port, None), identity)
                    and child.poll() is None, "candidate authenticated health mismatch")
            return identity, health["instance_generation"]
        finally:
            child.kill()


def stage_release():
    with tempfile.TemporaryDirectory(prefix=".candidate-", dir=root) as temp:
        stage = Path(temp)
        url, metadata = release(stage)
        binary = stage / "proxy"
        download(url, binary, 100)
        require(sha256(binary) == metadata["sha256"], "SHA-256 mismatch for candidate")
        require(metadata.get("size", binary.stat().st_size) == binary.stat().st_size,
                "manifest size mismatch")
        binary.chmod(0o700)
        identity, generation = smoke(binary, metadata)
        identity["sha256"] = metadata["sha256"]
        (stage / "identity").write_text(json.dumps(identity))
        destination = root / ("release-" + secrets.token_hex(8))
        (stage / "manifest").unlink(missing_ok=True)
        (stage / "sums").unlink(missing_ok=True)
        stage.rename(destination)
        return destination, generation
