"""Issue one Nacho Android enrollment code for an existing R2-backed Worker."""

import argparse
import hashlib
import json
import os
import re
import secrets
import subprocess
import sys
import tempfile
import time
from pathlib import Path

WORKER = "nacho-host-cf"
BUCKET = "nacho-storage"


def origin(value):
    match = re.fullmatch(
        r"https://nacho-host-cf\.([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)\.workers\.dev(?::443)?/?",
        value, re.ASCII | re.I,
    )
    if not match:
        raise argparse.ArgumentTypeError("expected https://nacho-host-cf.<subdomain>.workers.dev")
    return f"https://{WORKER}.{match[1].lower()}.workers.dev"


def account_id(value):
    if not re.fullmatch(r"[0-9a-fA-F]{32}", value):
        raise argparse.ArgumentTypeError("expected a 32-digit hexadecimal account ID")
    return value.lower()


def compact(data):
    return json.dumps(data, separators=(",", ":"))


def supported_version(version):
    match = re.fullmatch(
        r"1\.([1-9][0-9]{0,19})\.(0|[1-9][0-9]{0,19})(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?",
        version.strip(),
    )
    return bool(match and 2 <= int(match[1]) < 2**64 and int(match[2]) < 2**64)


class Cloudflare:
    def __init__(self, stage, account):
        self.stage = Path(stage)
        self.account = account
        self.env = os.environ.copy()
        self.env.pop("CF_ACCOUNT_ID", None)
        self.env.pop("CF_API_TOKEN", None)
        self.env.update(
            CLOUDFLARE_ACCOUNT_ID=account, CLOUDFLARE_AUTH_PROFILE="default", NO_COLOR="1",
        )

    def run(self, *args):
        return subprocess.run(
            ["cf", *args], cwd=self.stage, env=self.env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=30, check=True,
        ).stdout

    def metadata(self, *args):
        data = json.loads(self.run(*args))
        if not isinstance(data, dict) or data.get("success") is False:
            raise ValueError
        result = data.get("result", data)
        if not isinstance(result, dict):
            raise ValueError
        return result

    def check_account(self):
        identity = self.metadata("auth", "whoami", "--json")
        if (identity.get("authenticated") is not True or identity.get("tokenValid") is not True
                or identity["profile"]["name"] != "default"
                or not any(row["id"] == self.account for row in identity["accounts"])):
            raise ValueError

    def active_version(self):
        deployments = self.metadata("workers", "deployments", "list", "--worker", WORKER,
                                    "--per-page", "1")
        active, = deployments["deployments"][0]["versions"]
        version = active["version_id"]
        if active["percentage"] != 100 or not re.fullmatch(
            r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", version, re.I,
        ):
            raise ValueError
        details = self.metadata("workers", "versions", "get", version, "--worker", WORKER)
        if details["id"] != version:
            raise ValueError
        return details

    def check_worker(self, expected):
        worker = self.metadata("workers", "get", "--worker", WORKER)
        urls = [worker.get("url"), worker.get("worker_url")]
        sub = worker.get("subdomain")
        if isinstance(sub, str):
            urls.append(f"https://{WORKER}.{sub}.workers.dev")
        elif isinstance(sub, dict):
            if sub.get("enabled") is False:
                raise ValueError
            urls.append(sub.get("url"))
        origins = {origin(url) for url in urls if url is not None}
        if worker["name"] != WORKER or origins != {expected}:
            raise ValueError

        if not isinstance(worker.get("bindings"), list):
            worker = self.active_version()
        bindings = {row["name"]: row for row in worker["bindings"]}
        if (bindings["NACHO_SESSION"]["class_name"] != "NachoSessionDo"
                or bindings["NACHO_STORAGE"]["bucket_name"] != BUCKET):
            raise ValueError

    def upload(self, key, nonce):
        proof = compact({
            "nonce_sha256": hashlib.sha256(nonce.encode("ascii")).hexdigest(),
            "expires_at_ms": time.time_ns() // 1_000_000 + 300_000,
        })
        with (self.stage / "proof.json").open("x", encoding="ascii") as f:
            os.chmod(f.name, 0o600)
            f.write(proof)
        self.run("r2", "objects", "put", key, "--bucket-name", BUCKET, "--file", "proof.json")


def render_qr(code):
    result = subprocess.run(
        ["qrencode", "-t", "ANSIUTF8", "-o", "-"],
        input=code.encode("ascii"), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        env={"PATH": os.environ.get("PATH", os.defpath)}, timeout=10, check=True,
    )
    qr = result.stdout.decode("utf-8").rstrip("\n")
    if not qr.strip():
        raise ValueError
    qr.encode(sys.stdout.encoding or "utf-8")
    return qr


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--origin", required=True, type=origin,
                        help="https://nacho-host-cf.<subdomain>.workers.dev")
    parser.add_argument("--account-id", required=True, type=account_id,
                        help="32-digit hexadecimal Cloudflare account ID")
    parser.add_argument("--qr", action="store_true", help="display a local QR instead of JSON")
    args = parser.parse_args(argv)
    if not sys.stdout.isatty():
        parser.error("use a private terminal; refusing to redirect a pairing secret")
    pinned = os.environ.get("CLOUDFLARE_ACCOUNT_ID")
    if pinned and pinned.lower() != args.account_id:
        parser.error("CLOUDFLARE_ACCOUNT_ID does not match --account-id")

    challenge_id = secrets.token_urlsafe(32)
    nonce = secrets.token_urlsafe(32)
    key = "nacho/enroll/" + challenge_id
    code = compact({"origin": args.origin, "challenge_id": challenge_id, "nonce": nonce})
    try:
        if args.qr:
            failure = "Local qrencode failed. Use a UTF-8 terminal with qrencode or omit --qr."
            code = render_qr(code)

        failure = "Install stable Cloudflare cf 1.x (1.2.0 or newer) on PATH."
        with tempfile.TemporaryDirectory(prefix="nacho-pair-") as stage:
            cf = Cloudflare(stage, args.account_id)
            if not supported_version(cf.run("--version").decode("ascii")):
                raise ValueError
            failure = "Check cf auth whoami, the default profile and --account-id."
            cf.check_account()
            failure = "Cannot verify Worker URL and bindings. Check --origin and Worker read access."
            cf.check_worker(args.origin)
            failure = "R2 upload failed. Check nacho-storage write access."
            cf.upload(key, nonce)
    except (OSError, ValueError, TypeError, LookupError, argparse.ArgumentTypeError,
            subprocess.SubprocessError):
        parser.exit(1, failure + "\n")

    if args.qr and sys.stderr.isatty():
        print(f"To cancel this unused code delete {key} from {BUCKET}.", file=sys.stderr)
    print(code)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
