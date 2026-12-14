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
    if not (home / "worker-secret-hash").exists():
        sys.exit("404 Not Found")
    print(json.dumps({"name":"nacho-host-cf","url":"https://nacho-host-cf.fixture.workers.dev"}))
elif args == ["workers", "list", "--per-page", "100"]:
    assert os.environ["CLOUDFLARE_ACCOUNT_ID"] in ["b" * 32, "c" * 32]
    print('[{"name":"nacho-host-cf"}]')
elif args == ["r2", "buckets", "list", "--name-contains", "nacho-storage"]:
    if not headless:
        sys.exit(1)
    print('{"buckets":[]}')
elif args == ["--version"]:
    print("1.1.0")
elif args[:2] == ["deploy", "--prebuilt"]:
    index = json.loads((home / "release/cf-build-output.json").read_text())
    files = index["variants"]["r2" if headless else "isolate"]["files"]
    for path, expected in files.items():
        assert hashlib.sha256(Path(path).read_bytes()).hexdigest() == expected
    secret = Path("secrets.json")
    if args[2:]:
        assert args[2:] == ["--secrets-file", "secrets.json"]
        assert secret.stat().st_mode & 0o777 == 0o600
        token = json.loads(secret.read_text())["NACHO_API_TOKEN"]
        assert len(bytes.fromhex(token)) == 32 and token not in sys.argv
        if scenario == "deploy-error":
            sys.exit("sensitive-output " + token)
        (home / "worker-secret-hash").write_text(hashlib.sha256(token.encode()).hexdigest())
    else:
        assert not secret.exists() and (home / "worker-secret-hash").is_file()
    if scenario == "failed-update":
        sys.exit("sensitive-output")
    if scenario != "wrong-build":
        (home / "health").write_text(json.dumps({
            "ok": True, "worker_api": index["worker_api"], "release": index["release"],
        }))
    print("Deployed https://nacho-host-cf.fixture.workers.dev")
else:
    sys.exit("unexpected cf command")
