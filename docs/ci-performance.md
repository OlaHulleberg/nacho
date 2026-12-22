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

Every PR runs one required job, `workspace-and-guardrails`. It compares the merge commit with its first parent, so later pushes still check the whole PR. A failed command fails the job. CI doesn't repeat on merge. Publishing, deployment and release workflows have their own triggers.

- Even docs-only PRs run strict kernel Clippy and the kernel tests, including the architecture guardrails.
- Plugin changes run Clippy and tests for the changed crates, with `native` where available. Nested services such as the ACP proxy have their own manifests. Worker checks target WASM; the deployment workflow owns release packaging and verification.
- Host, workspace lockfile and WASM inventory/build changes run workspace Clippy, prebuild the components once and run the entire workspace with nextest. Shared Rust APIs, root manifest and toolchain/lint changes also check all plugins, services and GPUI.
- GPUI and host source changes check GPUI. TUI, web, site and docs changes select their corresponding checks.

For cross-cutting changes, use **Actions → CI → Run workflow** on the branch to run everything. From the repo root, with the Rust toolchain, cargo-nextest, Node and Linux GUI development packages installed:

```bash
python3 -B scripts/ci/test_ci.py          # selection and prebuild tests
python3 -B scripts/ci/check.py origin/main # committed diff against a local ref
python3 -B scripts/ci/check.py --all       # full check
```
