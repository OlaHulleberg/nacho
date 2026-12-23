#!/usr/bin/env python3
"""Exercise the CLI boundary without network access or a user keychain."""

import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

home = Path.home()
stage = Path.cwd()
assert stage.stat().st_mode & 0o777 == 0o700
assert os.environ["CLOUDFLARE_AUTH_PROFILE"] == "default"
account = os.getenv("CLOUDFLARE_ACCOUNT_ID", "b" * 32)
scenario = (home / "scenario").read_text()
credential = home / "default.enc"
headless = os.getenv("CLOUDFLARE_API_TOKEN")
assert not headless or headless == "fixture-token"
args = sys.argv[1:]
with (home / "log").open("a") as log:
    print(*args, file=log)
with (home / "stages").open("a") as log:
    print(stage, file=log)

cipher = ["openssl", "enc", "-aes-256-cbc", "-pbkdf2", "-pass", "pass:test-keychain"]
if args == ["auth", "whoami", "--json"]:
    if not headless and not credential.exists():
        print(json.dumps({"authenticated": False, "profile": {"name": "default"}}, indent=2))
        sys.exit()
    if not headless:
        assert subprocess.check_output(cipher + ["-d", "-in", credential]) in (b"first", b"rotated")
    result = {
        "authenticated": True, "tokenValid": scenario not in ("revoked", "invalid"),
        "profile": {"name": "default", "overridden": bool(headless)},
        "accounts": [{"name": "Fixture", "id": "c" * 32 if scenario == "mismatch" else account}],
    }
    if scenario == "ambiguous":
        result["accounts"].append({"name": "Another", "id": "c" * 32})
    if not headless:
        result.update(scopes=["workers_scripts:write"], expiresAt="2099-01-01T00:00:00Z")
    print(json.dumps(result, indent=2))
elif args == ["auth", "login", "--browser", "--no-device", "--force", "--use-keyring"]:
    assert not headless
    if scenario == "revoked":
        sys.exit("forbidden sensitive-output")
    subprocess.run(cipher + ["-out", credential], input=b"first", check=True)
elif args == ["workers", "get", "--worker", "nacho-host-cf"]:
    if not (home / "health").exists():
        sys.exit(json.dumps({"error": {"kind": "api", "status": 404, "errors": [{"code": 10007}]}}))
    print(json.dumps({"name":"nacho-host-cf","url":"https://nacho-host-cf.fixture.workers.dev"}))
elif args == ["r2", "buckets", "list", "--name-contains", "nacho-storage"]:
    if not headless:
        sys.exit(1)
    print('{"buckets":[]}')
elif args == ["--version"]:
    print("1.3.0" if scenario == "upgrade" else "1.2.0")
elif args == ["deploy", "--prebuilt"]:
    assert not Path("secrets.json").exists()
    index = json.loads((home / "release/cf-build-output.json").read_text())
    files = index["variants"]["r2" if headless else "isolate"]["files"]
    for path, expected in files.items():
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
