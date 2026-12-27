"""Exercise the real Android publication script against an in-memory release."""

from contextlib import chdir
import hashlib
import io
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

PUBLISH = Path(__file__).resolve().parents[2] / "packaging/android/publish.py"
APK = "Nacho-arm64.apk"


class Channel(unittest.TestCase):
    def setUp(self):
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        Path(APK).write_bytes(b"signed")
        self.enterContext(patch.dict("os.environ", VERSION_CODE="42", VERSION_NAME="0.1.42",
                                     GITHUB_REPOSITORY="test/repo", GITHUB_SHA="a" * 40,
                                     SIGNED_SHA256=hashlib.sha256(b"signed").hexdigest(), GH_TOKEN="test"))
        self.enterContext(patch("urllib.request.urlopen", self.request))
        self.assets = {1: {"id": 1, "name": APK}}
        self.channel = dict(id=10, tag_name="android-latest", body="versionCode: 41", draft=False,
                            html_url="test", assets=list(self.assets.values()))
        self.promotions = []
        self.reserved_tag = "android-latest"
        self.fail_at = None

    def request(self, req, timeout):
        url = req.full_url
        if req.method == "GET":
            result = [self.channel]
        elif req.method == "POST":
            name = url.split("?name=")[1]
            digest = hashlib.sha256(req.data).hexdigest()
            key = len(self.assets) + 1
            result = self.assets[key] = dict(id=key, name=name, state="uploaded", digest="sha256:" + digest)
        elif "/assets/" in url:
            key = int(url.rsplit("/", 1)[1])
            if req.method == "DELETE":
                result = self.assets.pop(key)
            else:
                name = json.loads(req.data)["name"]
                if name == self.fail_at:
                    raise OSError("promotion failed")
                self.promotions.append(name)
                result = self.assets[key]
                result["name"] = name
        else:
            update = json.loads(req.data)
            self.assertEqual(update["tag_name"], "android-latest")
            self.assertIn("versionCode: 42", update["body"])
            self.channel.update(update, assets=list(self.assets.values()))
            self.channel["tag_name"] = self.reserved_tag
            result = self.channel
        response = io.BytesIO(json.dumps(result).encode())
        response.status = 200
        return response

    def test_manifest_last(self):
        runpy.run_path(str(PUBLISH))
        self.assertEqual(self.promotions, [APK + ".previous", APK, APK + ".sha256", "latest.json"])

    def test_stale_code(self):
        self.channel["body"] = "versionCode: 42"
        with self.assertRaisesRegex(SystemExit, "stale"):
            runpy.run_path(str(PUBLISH))
        self.assertEqual(len(self.assets), 1)

    def test_wrong_reservation_tag(self):
        self.reserved_tag = "other"
        with self.assertRaisesRegex(SystemExit, "tag_name"):
            runpy.run_path(str(PUBLISH))
        self.assertFalse(self.promotions)

    def test_rollback(self):
        self.fail_at = "latest.json"
        with self.assertRaisesRegex(OSError, "promotion failed"):
            runpy.run_path(str(PUBLISH))
        self.assertEqual(self.assets[1]["name"], APK)
        self.assertTrue(all(a["name"].endswith(".next") for k, a in self.assets.items() if k != 1))
