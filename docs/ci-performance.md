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

The required `workspace-and-guardrails` PR job has a **one-minute runner timeout**. Queue time is separate. A failed command or timeout blocks the PR. CI doesn't repeat on merge.

- Every PR runs the CI script tests, strict kernel Clippy and kernel tests (including the nine guardrails). Site, web and worker attachment tests run for their respective changes.
- For affected standalone crates, the PR job checks Cargo manifests offline, not Rust builds. CI configuration changes exercise all manifests, including native plugins, both workers and GPUI, plus the worker attachment tests. The WASM prebuild test checks the script against the inventory using a stub compiler.
- Use **Actions → CI → Run workflow** to opt into the longer builds. This runs the workspace and WASM suite, native plugins, standalone services, GPUI and web checks. Both workers get WASM Clippy **and** host Rust tests. Only manual runs on `main` save the Rust cache; PRs neither restore the large build cache nor upload their own.

From the repo root, with the Rust toolchain, cargo-nextest, Node and Linux GUI development packages installed:

```bash
python3 -B scripts/ci/test_ci.py           # selection and prebuild tests
python3 -B scripts/ci/check.py --pr       # quick checks against HEAD^1 (PR merge commit)
python3 -B scripts/ci/check.py origin/main # affected builds and tests against a local ref
python3 -B scripts/ci/check.py --all       # full check
```
