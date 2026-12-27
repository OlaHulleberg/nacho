# Running the workspace tests

Use Rust 1.100.1 from the repository root. A normal `cargo test --workspace --locked` builds components on demand. Parallel test processes take a shared file lock before starting Cargo. The test profile optimizes Cranelift and its register allocator so that a cold Wasmtime cache is practical. The application release profile is unchanged.

For a repeated run of the host integration tests, build all test components once.

```bash
scripts/prebuild-test-wasm.sh
NACHO_TEST_WASM_PREBUILT=1 cargo nextest run --workspace --locked --no-fail-fast
```

Rerun the script after editing component sources. Prebuilt mode reads files directly and fails on a missing artifact. The inventory in `scripts/ci/wasm-artifacts.txt` pairs each crate directory with its library name. Keep it in sync with the test callers.

## What to test

Start with a behavior a user or plugin can observe. For example, after a dropped connection, check that the tool did not run twice and the session did not record a successful answer. Prefer extending an existing scenario over adding another mock of the same call chain.

- Run the [full-app harness](e2e-harness.md) for onboarding, cloud turns, hot-swap, restart, and multi-device sync. Host integration tests also exercise real HTTP and WebSocket connections, SQLite, local Git repositories, and compiled WASM plugins.
- Use focused tests for boundaries the happy path cannot exercise, such as denied access, conflicting writes, invalid signatures, and unsafe file paths. Use a table for multiple inputs to the same contract.
- Avoid tests that only restate a manifest, label, styling constant, or the exact calls made to a mock. The nine core architecture guardrails remain mandatory.

## CI selection

The required `workspace-and-guardrails` check aggregates core, Worker and GPUI/Android jobs. Rust changes run kernel Clippy and tests plus affected packages. Shared changes run the workspace and prebuild WASM fixtures. Site and web changes select their own Node checks. Manual runs use the last commit unless **full** is checked.

From the repository root:

```bash
python3 -m unittest scripts/ci/test_ci.py
BASE_SHA=origin/main python3 scripts/ci/check.py --changes
BASE_SHA=origin/main python3 scripts/ci/check.py --pr
python3 scripts/ci/check.py --all  # full core job; see ci.yml for platform jobs
```
