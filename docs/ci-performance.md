# Running the workspace tests

Use Rust 1.100.1 from the repository root. A normal `cargo test --workspace --locked` builds components on demand. Parallel test processes take a shared file lock before starting Cargo. The test profile optimizes Cranelift and its register allocator so that a cold Wasmtime cache is practical. The application release profile is unchanged.

For a repeated run of the host integration tests, build all 19 components once.

```bash
scripts/prebuild-test-wasm.sh
NACHO_TEST_WASM_PREBUILT=1 cargo nextest run --workspace --locked --no-fail-fast
```

Rerun the script after editing component sources. Prebuilt mode reads files directly and fails on a missing artifact. The inventory in `scripts/ci/wasm-artifacts.txt` pairs each crate directory with its library name. Keep it in sync with the test callers.

## What changed in the tests

All nine architecture guardrails run as part of the kernel tests or the full workspace suite.

- The full-app harness, durable agent, external turn and other host tests use one builder. The durable agent and external turn share their four-component bundle. Both still exercise their own persistence, recovery and turn behavior.
- Startup slot, UI streaming, UI sync and progress use the same stripped debug components as the other tests. Their assertions cover behavior, concurrency and deadlines. None asserts a release-specific property. The real shell still runs in both native and compiled combinations.
- Deployment modes keep separate homes and credentials. They share compiled Wasmtime code and the same component bytes. Startup fixtures suppress unrelated automatic installations. The update test explicitly enables updates against its local server and checks rollback, commit and restart. Staged-provider tests still load the production providers.
- The cloud hot-swap scenario holds the stream open through both reloads. The registry sync test releases the HTTP response only after the selection and read assertions. The stalled-slot test advances Tokio time while preserving its lower and upper bounds. The CPU-spin test still enforces a real CPU deadline.
- The questionnaire test checks for removed controls and headings even when the assistant quotes the answers. Lease, questionnaire and UI fixtures cancel the background updater. Three SQLite pagination tests use independent on-disk databases and still reopen each one.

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
