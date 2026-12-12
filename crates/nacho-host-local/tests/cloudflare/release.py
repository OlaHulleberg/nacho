"""Create a signed fixture with the same layout as the release publisher."""

import base64
import hashlib
import io
import json
import subprocess
import sys
import tarfile
from pathlib import Path


def digest(data):
    return hashlib.sha256(data).hexdigest()


sequence = {"upgrade": 2, "failed-update": 3, "incompatible": 4, "wrong-build": 5}.get(sys.argv[2], 1)
sha = digest(str(sequence).encode())[:40]
api = 6 if sys.argv[2] == "incompatible" else 5
release = {
    "tag": "cf-worker-latest", "sequence": sequence, "git_sha": sha,
    "build_id": f"cf-{sequence}-{sha}", "worker_api": api,
    "min_api": api, "max_api": api, "do_schema": 1,
}
root = Path(".cloudflare/output/v1")
worker = root / "workers/default"
bundle = worker / "bundle"
data = {
    root / "config.json": b"{}",
    worker / "worker.config.json": b'{"name":"nacho-host-cf"}',
    bundle / "entry.js": f"export default {json.dumps(release)}".encode(),
    bundle / "entry.js.map": b"{}",
    bundle / ("a" * 40 + "-index_bg.wasm"): b"\x00asm" * 65536,
}
dist = Path("release")
dist.mkdir(exist_ok=True)
variant = sys.argv[1]
asset = dist / f"cf-build-output-{variant}.tar.gz"
with tarfile.open(asset, "w:gz") as archive:
    for path, content in data.items():
        member = tarfile.TarInfo(str(path))
        member.size = len(content)
        member.mtime = 1234.5
        archive.addfile(member, io.BytesIO(content))
    if sys.argv[2] == "extra-entry":
        archive.addfile(tarfile.TarInfo("../unexpected"))
files = {str(path): digest(content) for path, content in data.items()}
if sys.argv[2] == "bad-file":
    files[str(root / "config.json")] = "0" * 64
index = dist / "cf-build-output.json"
index.write_text(json.dumps({
    "root": str(root), "worker_api": api, "release": release, "tools": {"cf": "1.1.0"},
    "variants": {variant: {"asset": asset.name, "files": files}},
}))
sums = dist / "SHA256SUMS"
sums.write_text("".join(f"{digest(path.read_bytes())}  {path.name}\n" for path in [index, asset]))
subprocess.run(["openssl", "genpkey", "-algorithm", "EC", "-pkeyopt",
                "ec_paramgen_curve:P-256", "-out", "private.pem"], check=True)
subprocess.run(["openssl", "pkey", "-in", "private.pem", "-pubout", "-out", "public.pem"], check=True)
signature = subprocess.check_output(["openssl", "dgst", "-sha256", "-sign", "private.pem", sums])
(dist / "SHA256SUMS.sigstore.json").write_bytes(base64.b64encode(signature))
if sys.argv[2] == "bad-archive":
    asset.write_bytes(asset.read_bytes() + b"tampered")
if sys.argv[2] == "bad-signature":
    sums.write_text(sums.read_text() + "\n")
if sys.argv[2] == "bad-index":
    index.write_text(index.read_text() + " ")
