import contextlib
import hashlib
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import pair

ORIGIN = "https://nacho-host-cf.sample.workers.dev"
ACCOUNT = "0123456789abcdef" * 2

WHOAMI = "auth whoami --json"
GET = "workers get --worker nacho-host-cf"
DEPLOY = "workers deployments list --worker nacho-host-cf --per-page 1"
VERSION = "023e105f-2a42-4f8b-a1c1-73f6a2a30c0f"
DETAILS = f"workers versions get {VERSION} --worker nacho-host-cf"
BINDINGS = [
    {"name": "NACHO_SESSION", "class_name": "NachoSessionDo"},
    {"name": "NACHO_STORAGE", "bucket_name": "nacho-storage"},
]

FAKE_CF = """
import json, os, stat, sys
from pathlib import Path

home = Path.home()
command = " ".join(sys.argv[1:])
with (home / "calls").open("a") as calls:
    print(command, file=calls)
print("private cf diagnostics", file=sys.stderr)
assert not sys.stdin.read()
assert stat.S_IMODE(Path.cwd().stat().st_mode) == 0o700
assert os.environ["CLOUDFLARE_ACCOUNT_ID"] == "0123456789abcdef" * 2
assert os.environ["CLOUDFLARE_AUTH_PROFILE"] == "default"
assert "CF_ACCOUNT_ID" not in os.environ and "CF_API_TOKEN" not in os.environ
assert os.environ["NO_COLOR"] == "1"

if sys.argv[1:4] == ["r2", "objects", "put"]:
    file = Path("proof.json")
    assert stat.S_IMODE(file.stat().st_mode) == 0o600
    (home / "upload").write_text(json.dumps({
        "args": sys.argv[1:],
        "stage": os.getcwd(),
        "proof": json.loads(file.read_text()),
    }))
    print("private cf output")
    sys.exit(int(os.environ.get("FAIL_CF", 0)))

response = json.loads((home / "responses").read_text())[command]
print(response if isinstance(response, str) else json.dumps(response))
"""

FAKE_QR = """
import os, sys
assert "CLOUDFLARE_API_TOKEN" not in os.environ
assert sys.argv[1:] == ["-t", "ANSIUTF8", "-o", "-"]
code = sys.stdin.read()
print(code, file=sys.stderr)
print("QR:" + code)
"""


class PairTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.upload = self.root / "upload"
        self.calls = self.root / "calls"
        self.responses = {
            "--version": "1.3.0",
            WHOAMI: {
                "authenticated": True,
                "tokenValid": True,
                "profile": {"name": "default"},
                "accounts": [{"id": "b" * 32}, {"id": ACCOUNT}],
            },
            GET: {"name": "nacho-host-cf", "url": ORIGIN, "bindings": BINDINGS},
        }
        env = patch.dict(os.environ, {"PATH": temp.name, "HOME": temp.name}, clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.install("cf", FAKE_CF)

    def install(self, name, script):
        path = self.root / name
        path.write_text(f"#!{sys.executable}\n" + script)
        path.chmod(0o700)

    def run_pair(self, *flags, origin=ORIGIN, account=ACCOUNT, status=0, tty=True):
        (self.root / "responses").write_text(json.dumps(self.responses))
        stdout, stderr = io.StringIO(), io.StringIO()
        stdout.isatty = stderr.isatty = lambda: tty
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            try:
                pair.main(["--origin", origin, "--account-id", account, *flags])
            except SystemExit as exc:
                self.assertEqual(exc.code, status)
            else:
                self.assertEqual(status, 0)
        if status:
            self.assertEqual(stdout.getvalue(), "")
            self.assertNotIn("private cf", stderr.getvalue())
        elif "--qr" in flags:
            key = json.loads(self.upload.read_text())["args"][3]
            expected = f"To cancel this unused code delete {key} from nacho-storage.\n"
            self.assertEqual(stderr.getvalue(), expected)
        else:
            self.assertEqual(stderr.getvalue(), "")
        return stdout.getvalue()

    def check_challenge(self, code):
        data = json.loads(code)
        self.assertEqual(list(data), ["origin", "challenge_id", "nonce"])
        self.assertEqual(data["origin"], ORIGIN)
        self.assertEqual(code, json.dumps(data, separators=(",", ":")) + "\n")
        for key in ("challenge_id", "nonce"):
            self.assertRegex(data[key], r"^[A-Za-z0-9_-]{43}$")
        self.assertNotEqual(data["challenge_id"], data["nonce"])
        call = json.loads(self.upload.read_text())
        self.assertEqual(call["args"], [
            "r2", "objects", "put", "nacho/enroll/" + data["challenge_id"],
            "--bucket-name", "nacho-storage", "--file", "proof.json",
        ])
        self.assertFalse(Path(call["stage"]).exists())
        self.assertEqual(call["proof"], {
            "nonce_sha256": hashlib.sha256(data["nonce"].encode()).hexdigest(),
            "expires_at_ms": 1_800_000_300_123,
        })
        return data

    @patch("pair.time.time_ns", return_value=1_800_000_000_123_456_789)
    def test_paste_and_qr_use_fresh_matching_proofs(self, _clock):
        first = self.check_challenge(self.run_pair(origin=ORIGIN.upper() + ":443/"))
        os.environ["CLOUDFLARE_API_TOKEN"] = "fixture-only"
        self.install("qrencode", FAKE_QR)
        qr = self.run_pair("--qr")
        self.assertTrue(qr.startswith("QR:"))
        second = self.check_challenge(qr[3:])
        for key in ("challenge_id", "nonce"):
            self.assertNotEqual(first[key], second[key])

    def test_invalid_inputs_never_upload(self):
        for bad in ("http://example.org", "https://example.org/path", ORIGIN + "?",
                    ORIGIN + "#x", ORIGIN + ":8443", ORIGIN + "@other.example",
                    "https://a..b", "https://a\\b.org", "https://x\n.org",
                    "https://127.0.0.1", "https://localhost", "https://-a.example",
                    "https://nacho.internal", "https://example.org", ORIGIN + ".example.org",
                    ORIGIN.replace("sample", "x" * 64), ORIGIN.replace("sample", "-bad")):
            with self.subTest(origin=bad):
                self.run_pair(origin=bad, status=2)
        for bad in ("not-an-id", "z" * 32, ACCOUNT + "\n"):
            self.run_pair(account=bad, status=2)
        self.run_pair(tty=False, status=2)
        self.run_pair("--qr", status=1)
        os.environ["CLOUDFLARE_ACCOUNT_ID"] = "0" * 32
        self.run_pair(status=2)
        self.assertFalse(self.upload.exists())
        self.assertFalse(self.calls.exists())

    def test_active_version_fallback_with_pinned_account(self):
        os.environ.update(CLOUDFLARE_ACCOUNT_ID=ACCOUNT, CLOUDFLARE_AUTH_PROFILE="other",
                          CF_ACCOUNT_ID="0" * 32, CF_API_TOKEN="ignored")
        self.responses.update({
            "--version": "1.2.0",
            GET: {"name": "nacho-host-cf", "subdomain": {"enabled": True, "url": ORIGIN}},
            DEPLOY: {"deployments": [{"versions": [{"version_id": VERSION, "percentage": 100}]}]},
            DETAILS: {"success": True, "result": {"id": VERSION, "bindings": BINDINGS}},
        })
        self.run_pair(account=ACCOUNT.upper())
        self.assertEqual(self.calls.read_text().splitlines()[:-1],
                         ["--version", WHOAMI, GET, DEPLOY, DETAILS])
        self.assertTrue(self.upload.exists())

    def test_cf_version_policy(self):
        for version in ("1.2.0", "1.2.1", "1.3.0\n", "1.10.0+build.2"):
            self.assertTrue(pair.supported_version(version), version)
        for bad in ("", "1.1.99", "2.0.0", "1.3.0-beta.1", "1.2", "1.02.0", "1.3.0\nother"):
            self.assertFalse(pair.supported_version(bad), bad)
        self.responses["--version"] = "1.4.0-rc.1"
        self.run_pair(status=1)
        self.assertEqual(self.calls.read_text().splitlines(), ["--version"])

    def test_wrong_account_or_invalid_auth_stops_before_worker_lookup(self):
        base = self.responses[WHOAMI]
        for change in ({"profile": {"name": "other"}}, {"authenticated": False},
                       {"tokenValid": False}, {"accounts": [{"id": "b" * 32}]}):
            with self.subTest(change=change):
                self.responses[WHOAMI] = {**base, **change}
                self.run_pair(status=1)
        self.assertNotIn(GET, self.calls.read_text())
        self.assertFalse(self.upload.exists())

    def test_unverified_worker_never_uploads(self):
        base = self.responses[GET]
        for change in ({"name": "other"}, {"subdomain": {"enabled": False}},
                       {"worker_url": ORIGIN.replace("sample", "other")},
                       {"url": None}, {"bindings": []}, {"bindings": BINDINGS[:1]},
                       {"bindings": BINDINGS[1:]}, {"success": False},
                       {"bindings": [BINDINGS[0], dict(BINDINGS[1], bucket_name="wrong")]},
                       {"bindings": [dict(BINDINGS[0], class_name="wrong"), BINDINGS[1]]}):
            with self.subTest(change=change):
                self.responses[GET] = {**base, **change}
                self.run_pair(status=1)
        self.responses[GET] = "private cf output: bad JSON"
        self.run_pair(status=1)
        self.assertNotIn(DEPLOY, self.calls.read_text())
        self.assertFalse(self.upload.exists())

    def test_invalid_or_split_deployment_never_uploads(self):
        self.responses[GET] = {"name": "nacho-host-cf", "subdomain": "sample"}
        self.responses[DETAILS] = {"id": "wrong-version", "bindings": BINDINGS}
        active = {"version_id": VERSION, "percentage": 100}
        for versions in ([], [active, active], [dict(active, percentage=50)],
                         [dict(active, version_id="latest")], [active]):
            with self.subTest(versions=versions):
                self.responses[DEPLOY] = {"deployments": [{"versions": versions}]}
                self.run_pair(status=1)
        self.assertEqual(self.calls.read_text().splitlines().count(DETAILS), 1)
        self.assertFalse(self.upload.exists())

    def test_cli_timeout_or_missing_binary_never_uploads(self):
        (self.root / "cf").unlink()
        self.run_pair(status=1)
        with patch("pair.subprocess.run", side_effect=pair.subprocess.TimeoutExpired("cf", 30)):
            self.run_pair(status=1)
        self.assertFalse(self.upload.exists())

    def test_qr_failure_hides_input_and_skips_upload(self):
        self.install("qrencode", FAKE_QR + "\nsys.exit(1)")
        with patch("pair.secrets.token_urlsafe", side_effect=["challenge", "private cf nonce"]):
            self.run_pair("--qr", status=1)
        self.install("qrencode", 'print("  ")')
        self.run_pair("--qr", status=1)
        self.assertFalse(self.upload.exists())

    def test_cli_failure_is_quiet_and_cleans_up(self):
        os.environ["FAIL_CF"] = "1"
        self.install("qrencode", FAKE_QR)
        for flags in ([], ["--qr"]):
            with self.subTest(flags=flags):
                self.run_pair(*flags, status=1)
                stage = json.loads(self.upload.read_text())["stage"]
                self.assertFalse(Path(stage).exists())
                self.upload.unlink()


if __name__ == "__main__":
    unittest.main()
