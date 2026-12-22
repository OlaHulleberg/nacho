"""Check the commands selected for each diff without compiling Rust."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from check import checks, plugin_dirs

ROOT = Path(__file__).resolve().parents[2]


def commands(paths):
    with patch("check.run") as run:
        checks(paths)
    return [" ".join(map(str, call.args)) for call in run.call_args_list]


class Selection(unittest.TestCase):
    def test_docs_still_run_guardrails(self):
        self.assertEqual(commands(["docs/index.md"]), [
            "node site/build.mjs",
            "cargo clippy --locked -p nacho-kernel --all-targets -- -D warnings",
            "cargo test --locked -p nacho-kernel",
        ])

    def test_proxy_only(self):
        args = "--manifest-path plugins/acp-remote/proxy/Cargo.toml --locked"
        self.assertEqual(commands(["plugins/acp-remote/proxy/tests/fixtures/print-path.sh"]),
                         commands([]) + [f"cargo clippy {args} --all-targets -- -D warnings",
                                         f"cargo test {args}"])

    def test_native_plugin_and_dependents(self):
        self.assertEqual(plugin_dirs(["plugins/boat-client/src/lib.rs"]),
                         {"plugins/boat-client", "plugins/acp-host-boat", "plugins/sandbox-boat"})
        self.assertEqual(plugin_dirs(["plugins/plugin-repos/publisher/Cargo.lock"]),
                         {"plugins/plugin-repos/publisher"})
        plan = commands(["plugins/ui-sidebar/src/lib.rs", "plugins/ui-sidebar/Cargo.toml"])
        self.assertEqual(len(plan), 4)
        self.assertIn("plugins/ui-sidebar/Cargo.toml --locked --features native", plan[-1])

    def test_workspace_builds_wasm_once_and_runs_all_tests(self):
        for path in ("Cargo.lock", "crates/nacho-host-local/tests/full_app_e2e.rs"):
            plan = commands([path])
            self.assertEqual(plan.count("scripts/prebuild-test-wasm.sh"), 1)
            self.assertIn("cargo nextest run --workspace --locked -j 2", plan)
            self.assertFalse(any("--manifest-path" in cmd for cmd in plan))

    def test_shared_contracts_and_manual_run(self):
        for paths in (["crates/nacho-contracts/src/lib.rs"], None):
            plan = "\n".join(commands(paths))
            for expected in ("--workspace", "nacho-gpui/", "acp-remote/proxy/", "ui-sidebar/",
                             "plugin-repos/worker/", "runtime-cloudflare/worker/", "wasm32-unknown-unknown"):
                self.assertIn(expected, plan)
        self.assertIn("typescript@", " ".join(commands(None)))

    def test_failure_stops_the_job(self):
        with patch("check.subprocess.run", side_effect=subprocess.CalledProcessError(1, "cargo")) as run:
            with self.assertRaises(subprocess.CalledProcessError):
                checks([])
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
