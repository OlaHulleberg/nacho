"""Exercise the same git comparisons and build inventory as CI, without compiling Rust."""

import contextlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from changes import WORKER, classify, git
from wasm_cache import restore

ROOT = Path(__file__).resolve().parents[2]


class Changes(unittest.TestCase):
    def setUp(self):
        self.enterContext(contextlib.chdir(self.enterContext(tempfile.TemporaryDirectory())))
        git("init", "-q")
        for file in ["Cargo.lock", WORKER / "Cargo.toml", *ROOT.glob("plugins/*/Cargo.toml")]:
            path = Path(os.path.relpath(ROOT / file, ROOT))
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / path, path)
        self.commit()

    def commit(self):
        git("add", ".")
        git("-c", "user.name=CI", "-c", "user.email=ci@example.invalid", "commit", "-qm", "test")

    def changed(self):
        self.commit()
        return classify("HEAD^1")

    def test_cache_preserves_only_unchanged_source_times(self):
        same = Path("plugins/app-updater/Cargo.toml")
        changed = WORKER / "Cargo.toml"
        restore()
        stamp = int(same.stat().st_mtime)
        changed.write_text(changed.read_text() + "\n")
        for path in (same, changed):
            os.utime(path, (stamp + 60, stamp + 60))
        restore()
        self.assertEqual(same.stat().st_mtime, stamp)
        self.assertEqual(changed.stat().st_mtime, stamp + 60)

    def test_path_version(self):
        for file in ("Cargo.lock", "plugins/app-updater/Cargo.toml"):
            path = Path(file)
            name = 'name = "nacho-app-updater"\nversion = "'
            self.assertIn(name, path.read_text())
            path.write_text(path.read_text().replace(name, name + "1"))
        checks = self.changed()
        self.assertTrue(checks["rust_workspace"])
        self.assertEqual(checks["plugins_scope"], "plugins/app-updater")
        for key in ("workers", "plugin_repos", "acp_proxy", "gpui", "web"):
            self.assertFalse(checks[key], key)

    def test_external_lock_change(self):
        path = Path("Cargo.lock")
        path.write_text(path.read_text().replace('checksum = "', 'checksum = "a', 1))
        checks = self.changed()
        self.assertEqual(checks["plugins_scope"], "all")
        self.assertFalse(checks["web"])
        for key in ("workers", "plugin_repos", "acp_proxy", "gpui"):
            self.assertTrue(checks[key], key)

    def test_manifest_and_shards(self):
        Path("Cargo.toml").touch()
        checks = self.changed()
        self.assertEqual(checks, classify(None))
        self.assertTrue(checks["web"])
        self.assertEqual(len(checks["plugin_shards"]), 4)
        dirs = [p for shard in checks["plugin_shards"] for p in shard["plugins"]]
        self.assertEqual(len(dirs), len(set(dirs)))
        self.assertIn("plugins/ui-sidebar", dirs)

    def test_embedded_plugin(self):
        for plugin in ("ui-sidebar", "thread-titles"):
            Path(f"plugins/{plugin}/source.rs").touch()
            checks = self.changed()
            self.assertTrue(checks["workers"])
            self.assertFalse(checks["plugin_repos"])
            self.assertEqual(checks["plugins_scope"], f"plugins/{plugin}")

    def test_publisher(self):
        path = Path("plugins/plugin-repos/publisher")
        path.mkdir()
        (path / "Cargo.toml").touch()
        checks = self.changed()
        self.assertTrue(checks["plugin_repos"])
        self.assertFalse(checks["workers"])


class Prebuild(unittest.TestCase):
    def test_build_once(self):
        temp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        inventory = Path("scripts/ci/wasm-artifacts.txt")
        script = Path("scripts/prebuild-test-wasm.sh")
        (temp / inventory.parent).mkdir(parents=True)
        for file in (inventory, script):
            shutil.copy(ROOT / file, temp / file)
        cargo = temp / "cargo"
        cargo.write_text("""#!/usr/bin/env bash
set -euo pipefail
[[ "$*" == "build --locked --lib --manifest-path $5 --target wasm32-wasip2 --target-dir target/wasm-test-builds/shared" ]]
dir=${5%/Cargo.toml}
echo "$dir" >> calls
name=$(awk -v dir="$dir" '$1 == dir {print $2}' scripts/ci/wasm-artifacts.txt)
mkdir -p "$9/wasm32-wasip2/debug"
echo wasm > "$9/wasm32-wasip2/debug/$name.wasm"
""")
        cargo.chmod(0o755)
        env = dict(os.environ, PATH=f"{temp}:{os.environ['PATH']}")
        subprocess.run([temp / script], env=env, check=True)
        entries = [line.split() for line in (temp / inventory).read_text().splitlines()]
        dirs, names = zip(*entries)
        self.assertEqual(len(names), len(set(names)))
        self.assertCountEqual((temp / "calls").read_text().splitlines(), set(dirs))
        for directory in dirs:
            self.assertTrue((ROOT / directory / "Cargo.toml").is_file(), directory)


if __name__ == "__main__":
    unittest.main()
