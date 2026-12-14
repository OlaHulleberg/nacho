import functools
import hashlib
import http.client
import http.server
import json
import os
import platform
import re
import shlex
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from urllib.request import urlopen


DEPLOY = Path(__file__).resolve().parents[1] / "deploy"
SCRIPT = "".join((DEPLOY / name).read_text() for name in ("release.py", "supervisor.py", "activate.py"))
COMMAND = os.environ.get("DEPLOY_COMMAND", "exec python3 -I - <<'NACHO_DEPLOY'\n" + SCRIPT + "NACHO_DEPLOY\n")
TOKEN = "local-integration-test"
ARCH = platform.machine()
ASSET = "nacho-acp-proxy-linux-" + ARCH


class Server(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.requests.append(self.path)
        super().do_GET()


class Deployment(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.root = self.home / ".local/share/nacho-acp-proxy"
        self.dist = self.home / "dist"
        self.dist.mkdir()
        self.asset = self.dist / ASSET
        server = http.server.HTTPServer(("127.0.0.1", 0), functools.partial(Server, directory=self.dist))
        server.requests = []
        self.requests = server.requests
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            self.port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{server.server_port}/"
        self.spec = dict(binary_url=url + ASSET, checksums_url=url + "SHA256SUMS",
                         expected_sha256=None, port=self.port, minimum=16, idle=60,
                         start_command="nacho-acp-proxy")
        self.addCleanup(self.stop)

    def stop(self):
        pid_file = self.root / "supervisor.pid"
        if pid_file.exists():
            pid = int(pid_file.read_text())
            cmd = Path(f"/proc/{pid}/cmdline")
            if cmd.exists() and os.fsencode(self.root / "supervisor.py") in cmd.read_bytes().split(b"\0"):
                os.kill(pid, signal.SIGTERM)
                for _ in range(100):
                    if not cmd.exists() or not cmd.read_bytes():
                        return
                    time.sleep(0.05)
                self.fail("supervisor did not exit")

    def deploy(self, error=None):
        env = dict(HOME=str(self.home), PATH="/usr/bin:/bin", NACHO_ACP_TOKEN=TOKEN,
                   NACHO_ACP_DEPLOY=json.dumps(self.spec))
        script = COMMAND.replace("SYSTEMD = Path(", "SYSTEMD = False and Path(")
        self.assertIn("SYSTEMD = False", script)
        result = subprocess.run(["/bin/sh", "-c", script], env=env, cwd=self.home,
                                capture_output=True, text=True, timeout=45)
        self.assertNotIn(TOKEN, result.stderr + result.stdout)
        if error:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(error, result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)

    def manifest(self, digest, size, build="abcdef123456", version="0.1.1", proxy_api=16):
        item = dict(filename=ASSET, sha256=digest, size=size)
        data = dict(schema_version=1, proxy_api=proxy_api, version=version, build_id=build,
                    git_sha=build.ljust(40, "0"), artifacts={ARCH: item})
        (self.dist / "manifest.json").write_text(json.dumps(data))
        (self.dist / "SHA256SUMS").write_text(f"{digest}  {ASSET}\n")


class ReleaseTests(Deployment):
    def publish(self, version, build, bad=False):
        source = (DEPLOY.parent / "tests/simulated_proxy.py").read_text()
        source = source.replace("0.1.2", version).replace("old-1", build)
        if bad:
            source = source.replace("FAIL_LIVE = False", "FAIL_LIVE = True")
        self.asset.write_text(source)
        digest = hashlib.sha256(self.asset.read_bytes()).hexdigest()
        item = dict(filename=ASSET, url=self.spec["binary_url"], sha256=digest,
                    size=self.asset.stat().st_size)
        data = dict(schema_version=1, proxy_api=16, proxy_api_min=15, version=version,
                    build_id=build, artifacts={ARCH: item})
        (self.dist / "manifest.json").write_text(json.dumps(data))
        (self.dist / "SHA256SUMS").write_text(f"{digest}  {ASSET}\n")
        with urlopen(self.spec["binary_url"].rsplit("/", 1)[0] + "/manifest.json", timeout=2) as res:
            self.spec["release"] = json.load(res)
        return digest

    def test_same_api_roll_forward_busy_noop_and_rollback(self):
        self.publish("0.1.2", "old-1")
        old = self.deploy()
        self.assertEqual(old["build_id"], "old-1")
        self.assertEqual(old["proxy_api"], 16)
        digest = self.publish("0.1.3", "new-2")
        busy = self.home / "busy"
        busy.touch()
        self.assertEqual(self.deploy(), old)
        busy.unlink()
        self.spec["release"]["artifacts"][ARCH]["sha256"] = "0" * 64
        self.assertEqual(self.deploy(), old)
        self.spec["release"]["artifacts"][ARCH]["sha256"] = digest
        current = self.deploy()
        self.assertEqual((current["version"], current["build_id"], current["proxy_api"]),
                         ("0.1.3", "new-2", 16))
        metadata = self.root / "current/identity"
        self.assertEqual(json.loads(metadata.read_text())["sha256"], digest)
        requests = len(self.requests)
        self.assertEqual(self.deploy(), current)
        self.assertEqual(len(self.requests), requests)
        self.publish("0.1.3", "new-3", bad=True)
        self.deploy("upgrade rolled back; previous healthy")
        self.assertEqual(json.loads(metadata.read_text())["build_id"], "new-2")
        self.assertEqual(self.http_identity()["build_id"], "new-2")

    def http_identity(self):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=2)
        try:
            conn.request("GET", "/health", headers={"Authorization": "Bearer " + TOKEN})
            return json.load(conn.getresponse())
        finally:
            conn.close()

    def test_reject_bad_assets_before_replacing_legacy(self):
        legacy = self.home / ".local/bin/nacho-acp-proxy"
        legacy.parent.mkdir(parents=True)
        legacy.write_text("old-api-14")
        bad = b"unrunnable"
        digest = hashlib.sha256(bad).hexdigest()
        self.manifest(digest, len(bad))
        self.deploy("failed to download")
        self.asset.write_bytes(b"corrupt")
        self.deploy("SHA-256 mismatch")
        self.asset.write_bytes(bad)
        self.manifest(digest, len(bad) + 1)
        self.deploy("manifest size mismatch")
        self.manifest(digest, len(bad))
        self.deploy("Exec format error")
        self.assertFalse((self.root / "current").exists())
        self.assertFalse(list(self.root.glob(".candidate-*")))
        self.assertEqual(legacy.read_text(), "old-api-14")

    def test_unit_installed_once(self):
        scope = {"root": self.root, "UNIT_DIR": self.home}
        self.root.mkdir(parents=True)
        exec(SCRIPT.split("spec = json.loads(os.environ")[0], scope)
        calls = []
        scope.update(UNIT_DIR=self.home, SUDO=[], control=lambda verb, *args: calls.append(verb) or True)
        self.assertTrue(scope["configure_unit"]())
        self.assertFalse(scope["configure_unit"]())
        self.assertEqual(calls, ["daemon-reload", "enable", "is-enabled"])
        unit = (self.home / scope["UNIT"]).read_text()
        for field in (f"User={os.getuid()}", "Restart=always", "StartLimitBurst=",
                      "--bind 127.0.0.1", "StandardOutput=journal", "EnvironmentFile="):
            self.assertIn(field, unit)
        self.assertNotIn(TOKEN, unit)


class SupervisorTests(Deployment):
    def http(self, path, payload=None, token=TOKEN):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
            conn.request("GET" if payload is None else "POST", path,
                         None if payload is None else json.dumps(payload), headers)
            res = conn.getresponse()
            return res.status, res.read().decode()
        finally:
            conn.close()

    def health(self, after=None):
        for _ in range(100):
            try:
                status, data = self.http("/health")
                if status == 200 and json.loads(data).get("instance_generation") not in (None, after):
                    return json.loads(data)
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(0.05)
        self.fail("proxy did not recover")

    def turn(self, external=None):
        harness = dict(id="test", label="test", command="local-cli", protocol="cli_json_stream",
                       launch=dict(resume_flag="--resume", jsonl_dialect="assistant_content_stream"))
        payload = dict(session_id="s1", turn_id=1 if not external else 2, prompt="hello",
                       harness=harness, external_session_id=external, fresh=not external)
        status, data = self.http("/v1/turns/stream", payload)
        self.assertEqual(status, 200, data)
        result = json.loads(data.strip().split("data: ")[-1])
        self.assertEqual(result["type"], "done", data)
        self.assertEqual(result["answer"], "logged-in")
        return result["external_session_id"]

    def test_mismatched_release_metadata_never_activates(self):
        binary = Path(os.environ["NACHO_E2E_PROXY_BIN"]).resolve()
        shutil.copyfile(binary, self.asset)
        digest = hashlib.sha256(self.asset.read_bytes()).hexdigest()
        self.manifest(digest, self.asset.stat().st_size)
        self.deploy("manifest identity mismatch")
        self.assertFalse((self.root / "current").exists())
        self.assertFalse((self.root / "supervisor.pid").exists())

    def test_restart_resume_and_rollback(self):
        binary = Path(os.environ["NACHO_E2E_PROXY_BIN"]).resolve()
        shutil.copyfile(binary, self.asset)
        digest = hashlib.sha256(self.asset.read_bytes()).hexdigest()
        info = subprocess.check_output([binary, "--version"], text=True)
        build = re.search(r"build_id=([\w.-]+)", info)[1]
        proxy_api = int(re.search(r"proxy_api=(\d+)", info)[1])
        if re.fullmatch("[0-9a-f]{12}", build):
            self.manifest(digest, self.asset.stat().st_size, build, info.split()[1], proxy_api)
        else:
            self.spec["expected_sha256"] = digest
        login = self.home / ".login"
        login.write_text("logged-in")
        cli = self.home / ".local/bin/local-cli"
        cli.parent.mkdir(parents=True)
        cli.write_text('''#!/bin/sh
set -eu
if [ -e "$HOME/.session" ]; then
    test "$1" = --resume && test "$2" = "$(cat "$HOME/.session")" || exit 1
else
    echo "external-42" > "$HOME/.session"
fi
printf '{"type":"result","result":"%s","session_id":"%s"}\\n' "$(cat "$HOME/.login")" "$(cat "$HOME/.session")"
''')
        cli.chmod(0o700)
        first = self.deploy()
        self.assertEqual((self.root / "service.env").stat().st_mode & 0o777, 0o600)
        self.assertEqual(first["instance_generation"], self.health()["instance_generation"])
        public = json.loads(self.http("/health", token="wrong")[1])
        self.assertFalse({"version", "build_id", "instance_generation"} & public.keys())
        self.assertEqual(self.http("/v1/drain", {}, "wrong")[0], 401)
        external = self.turn()
        self.assertEqual(external, "external-42")
        supervisor = int((self.root / "supervisor.pid").read_text())
        restart = first
        for sig in (signal.SIGKILL, signal.SIGTERM):
            child = int(Path(f"/proc/{supervisor}/task/{supervisor}/children").read_text())
            os.kill(child, sig)
            restart = self.health(after=restart["instance_generation"])
            self.assertEqual(self.turn(external), external)
        self.assertEqual(self.deploy()["instance_generation"], restart["instance_generation"])
        self.stop()
        cold = self.deploy()
        self.assertNotEqual(cold["instance_generation"], restart["instance_generation"])
        self.assertEqual(self.turn(external), external)
        self.assertEqual(self.requests.count("/" + ASSET), 1)
        old = (self.root / "current").resolve()
        self.asset.write_text(f"""#!/bin/sh
if [ "$NACHO_ACP_PORT" != 0 ]; then
    echo live > "$HOME/attempted"
    export NACHO_ACP_TOKEN=wrong
fi
exec {shlex.quote(str(binary))} "$@"
""")
        self.spec["expected_sha256"] = hashlib.sha256(self.asset.read_bytes()).hexdigest()
        self.deploy("upgrade rolled back; previous healthy")
        self.assertTrue((self.home / "attempted").exists())
        self.assertEqual((self.root / "previous").resolve(), old)
        self.assertEqual((self.root / "current").resolve(), old)
        self.assertEqual(list(self.root.glob("release-*")), [old])
        recovered = self.health(after=cold["instance_generation"])
        for field in ("version", "build_id", "proxy_api"):
            self.assertEqual(recovered[field], first[field])
        self.assertEqual(self.turn(external), external)
        self.assertEqual(login.read_text(), "logged-in")


if __name__ == "__main__":
    unittest.main()
