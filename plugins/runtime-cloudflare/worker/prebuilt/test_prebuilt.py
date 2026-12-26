"""Exercise the rejection paths using a real, freshly built release."""

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from package_worker import restore, stage_project
from verify import DEFAULT, OUTPUT, PINS, WORKER, check_output


class ReleaseTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dist = Path(sys.argv[1])
        cls.index = json.loads((cls.dist / "cf-build-output.json").read_bytes())

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def unpack(self, variant):
        record = self.index["variants"][variant]
        restore(self.dist / record["asset"], record["files"], self.root)

    def test_release_assets(self):
        assets = {"cf-build-output.json", "SHA256SUMS"}
        for variant in self.index["variants"].values():
            assets.add(variant["asset"])
            if "image" in variant:
                assets.add(variant["image"]["asset"])
        self.assertEqual({path.name for path in self.dist.iterdir()}, assets)

    def test_stage_generated_glue(self):
        with patch("package_worker.subprocess.run"), patch(
            "package_worker.subprocess.check_output", return_value=PINS["cf"]
        ):
            stage_project(self.root, {})
        snippets = list((WORKER / "build/snippets").rglob("*.js"))
        self.assertTrue(snippets)
        for source in [WORKER / "build/index_bg.js", *snippets]:
            with self.subTest(source=source):
                staged = self.root / source.relative_to(WORKER)
                self.assertEqual(staged.read_bytes(), source.read_bytes())

    def test_missing_generated_glue_in_source_map(self):
        self.unpack("isolate")
        path = self.root / DEFAULT / "bundle/entry.js.map"
        source_map = json.loads(path.read_bytes())
        source_map["sourcesContent"].remove((WORKER / "build/index_bg.js").read_text())
        path.write_text(json.dumps(source_map))
        with self.assertRaisesRegex(ValueError, "Unexpected source map inputs"):
            check_output(self.root, "isolate")

    def test_worker_contract(self):
        self.unpack("r2")
        config = self.root / DEFAULT / "worker.config.json"
        for location, key, value in [
            (None, "accountId", "unexpected"),
            (None, "domains", ["worker.example.com"]),
            ("env", "LOADER", {"type": "secret"}),
            ("env", "NACHO_STORAGE", {"type": "r2", "name": "another-bucket"}),
            ("exports", "NachoSessionDo", {"type": "durable-object", "storage": "legacy-kv"}),
        ]:
            with self.subTest(key=key):
                data = json.loads(config.read_bytes())
                (data[location] if location else data)[key] = value
                original = config.read_bytes()
                config.write_text(json.dumps(data))
                with self.assertRaisesRegex(ValueError, "Worker bindings"):
                    check_output(self.root, "r2")
                config.write_bytes(original)

    def test_unexpected_files(self):
        self.unpack("isolate")
        (self.root / OUTPUT / ".env").touch()
        with self.assertRaisesRegex(ValueError, "unexpected Build Output files"):
            check_output(self.root, "isolate")

    def test_embedded_credentials(self):
        self.unpack("isolate")
        entry = self.root / DEFAULT / "bundle/entry.js"
        original = entry.read_text()
        for extra in ('CLOUDFLARE_API_TOKEN = "test-value"', "1a" * 16):
            entry.write_text(original + "\n" + extra)
            with self.assertRaisesRegex(ValueError, "Potential account data"):
                check_output(self.root, "isolate")

    def test_wrong_digest(self):
        record = self.index["variants"]["r2"]
        hashes = dict(record["files"])
        hashes[str(OUTPUT / "config.json")] = "0" * 64
        with self.assertRaisesRegex(ValueError, "checksum mismatch"):
            restore(self.dist / record["asset"], hashes, self.root)


if __name__ == "__main__":
    unittest.main(argv=sys.argv[:1])
