#!/usr/bin/env python3
"""Exercise prebuilt deploy and enrollment, sharing the host's login fixture."""

import hashlib
import json
import os
import runpy
import sys
from pathlib import Path

home = Path.home()
args = sys.argv[1:]
scenario = (home / "scenario").read_text()
if args[0] != "deploy" and args[:2] not in (["r2", "objects"], ["workers", "secrets"]):
    runpy.run_path(str(home / "auth.py"))
    sys.exit()

assert Path.cwd().stat().st_mode & 0o777 == 0o700
with (home / "log").open("a") as log:
    print(*args, file=log)
with (home / "stages").open("a") as stages:
    print(Path.cwd(), file=stages)

if args == ["deploy", "--prebuilt"]:
    assert not Path("secrets.json").exists()
    index = json.loads((home / "release/cf-build-output.json").read_text())
    variant = "r2" if os.getenv("CLOUDFLARE_API_TOKEN") else "isolate"
    for path, expected in index["variants"][variant]["files"].items():
        assert hashlib.sha256(Path(path).read_bytes()).hexdigest() == expected
    if scenario in ("deploy-error", "failed-update"):
        sys.exit("sensitive-output")
    if scenario != "wrong-build":
        (home / "health").write_text(json.dumps({
            "ok": True, "worker_api": index["worker_api"], "release": index["release"],
            "capabilities": ["account_sync_v1"],
        }))
    print("Deployed https://nacho-host-cf.fixture.workers.dev")
elif args[:3] == ["r2", "objects", "put"]:
    assert args[3].startswith("nacho/enroll/")
    assert args[4:] == ["--bucket-name", "nacho-storage", "--file", "proof.json"]
    proof = json.loads(Path("proof.json").read_text())
    (home / "challenge").write_text(json.dumps({**proof, "id": args[3].split("/")[-1]}))
elif args[:4] == ["workers", "secrets", "update", "NACHO_BOOTSTRAP_TOKEN"]:
    (home / "bootstrap").write_text(sys.stdin.read())
elif args[:4] == ["workers", "secrets", "delete", "NACHO_BOOTSTRAP_TOKEN"]:
    (home / "bootstrap").unlink()
else:
    sys.exit("unexpected cf command")
