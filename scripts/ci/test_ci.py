"""Check the commands selected for each diff without compiling Rust."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from scripts.ci import check

ROOT = Path(__file__).resolve().parents[2]


def commands(paths):
    with patch.object(check, "run") as run:
        check.checks(paths)
    return [" ".join(map(str, call.args)) for call in run.call_args_list]


class Selection(unittest.TestCase):
    def test_site_and_web_guardrails(self):
        self.assertEqual(commands(["docs/index.md"]), ["node site/build.mjs"])
        self.assertEqual(commands(["README.md"]), [])
        node, typescript, clippy, tests = commands(["crates/nacho-web/web/app.js"])
        self.assertIn("-p nacho-kernel", clippy)
        self.assertIn("nextest run -p nacho-kernel -p nacho-web", tests)
        self.assertTrue(node.startswith("node --test"))
        self.assertIn("--noEmit", typescript)
        self.assertTrue(check.classify({"assets/nacho-spinner.webp"})["site"])
        self.assertFalse(check.classify({"assets/other"})["site"])

    def test_worker_release_tracks_exact_dependencies(self):
        workflow = (ROOT / ".github/workflows/deploy-cf-worker.yml").read_text()
        paths = {line.strip()[3:-3] for line in workflow.splitlines()
                 if line.strip().startswith('- "plugins/') and line.endswith('/**"')}
        extra = {"plugins/runtime-cloudflare/" + part + "/" for part in ("worker", "isolate", "sandboxd")}
        self.assertEqual(paths, set(check.worker_plugins()) | extra | {"plugins/github/sandbox/"})

    def test_worker_filter(self):
        for path in ["plugins/accounts/src/lib.rs", "plugins/runtime-cloudflare/isolate/Cargo.toml",
                     "crates/nacho-kernel/src/lib.rs", "rust-toolchain.toml"]:
            self.assertTrue(check.classify({path})["worker"], path)
        for path in ["plugins/voice-local/src/lib.rs", "plugins/runtime-cloudflare/src/lib.rs",
                     "Cargo.toml", "crates/nacho-workspace/src/lib.rs"]:
            self.assertFalse(check.classify({path})["worker"], path)

    def test_android_and_gpui_separate(self):
        for path in ["packaging/android/build.sh", check.MOBILE + "/src/lib.rs"]:
            self.assertTrue(check.classify({path})["android_apk"])
        for path in ["plugins/ui-shell/Cargo.toml", "crates/nacho-contracts/src/ui/button.rs"]:
            flags = check.classify({path})
            self.assertTrue(flags["gpui"])
            self.assertFalse(flags["android_apk"])

    def test_native_plugin_and_kernel(self):
        self.assertEqual(check.plugin_dirs(["plugins/boat-client/src/lib.rs"]),
                         {"plugins/boat-client", "plugins/acp-host-boat", "plugins/sandbox-boat"})
        plan = commands(["plugins/ui-sidebar/src/lib.rs"])
        args = "--manifest-path plugins/ui-sidebar/Cargo.toml --locked --features native"
        self.assertTrue(plan[0].startswith("cargo clippy -p nacho-kernel"))
        self.assertTrue(plan[1].startswith("cargo nextest run -p nacho-kernel"))
        self.assertTrue(plan[2].startswith("cargo metadata " + args))
        self.assertEqual(plan[3:], [f"cargo clippy {args} --all-targets -- -D warnings", f"cargo test {args}"])

    def test_workspace_member(self):
        plan = commands(["crates/nacho-workspace/src/lib.rs"])
        self.assertIn(f"cargo test --manifest-path {check.SANDBOXD}/Cargo.toml --locked", plan)
        for cmd in plan[:2]:
            self.assertIn("-p nacho-workspace", cmd)
            self.assertNotIn("--workspace", cmd)

    def test_workspace_sweep(self):
        shared = [[f"crates/nacho-{name}/src/lib.rs"] for name in ("contracts", "kernel", "sdk", "wit")]
        for paths in shared:
            self.assertTrue(check.classify(set(paths))["gpui"], paths)
        for paths in [*shared, ["Cargo.lock"], ["scripts/ci/check.py"], [".github/workflows/ci.yml"], None]:
            plan = commands(paths)
            self.assertEqual(plan.count("scripts/prebuild-test-wasm.sh"), 1)
            self.assertIn("cargo nextest run --workspace --locked -j 2", plan)
            self.assertIn("cargo clippy --workspace --locked --all-targets -- -D warnings", plan)
            for plugin in (check.PROXY, check.SANDBOXD, "plugins/sandbox-boat", "plugins/plugin-repos/publisher"):
                self.assertIn(f"cargo test --manifest-path {plugin}/Cargo.toml", " ".join(plan), paths)
            self.assertNotIn(check.WORKER, " ".join(plan))

    def test_failure_stops_the_job(self):
        with patch.object(subprocess, "run", side_effect=subprocess.CalledProcessError(1, "cargo")) as run:
            with self.assertRaises(subprocess.CalledProcessError):
                check.checks(["Cargo.lock"])
            self.assertTrue(run.call_args.kwargs["check"])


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
