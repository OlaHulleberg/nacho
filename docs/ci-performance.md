# Running the workspace tests

Use Rust 1.100.1 from the repository root. A normal `cargo test --workspace --locked` builds components on demand. Parallel test processes take a shared file lock before starting Cargo. The test profile optimizes Cranelift and its register allocator so that a cold Wasmtime cache is practical. The application release profile is unchanged.

For a repeated run of the host integration tests, build all 19 components once.

```bash
scripts/prebuild-test-wasm.sh
NACHO_TEST_WASM_PREBUILT=1 cargo nextest run --workspace --locked --no-fail-fast
```

Rerun the script after editing component sources. Prebuilt mode reads files directly and fails on a missing artifact. The inventory in `scripts/ci/wasm-artifacts.txt` pairs each crate directory with its library name. Keep it in sync with the test callers and the binary filter in the CI workflow. CI runs that filter and its complement on separate runners. Running `python3 -B scripts/ci/test_ci.py` checks the prebuild command, cache freshness, change classification and sharding.

## What changed in the tests

No tests were deleted, merged or newly ignored. All nine architecture guardrails stay in the fast group.

- The full-app harness, durable agent, external turn and other host tests use one builder. The durable agent and external turn share their four-component bundle. Both still exercise their own persistence, recovery and turn behavior.
- Startup slot, UI streaming, UI sync and progress use the same stripped debug components as the other tests. Their assertions cover behavior, concurrency and deadlines. None asserts a release-specific property. The real shell still runs in both native and compiled combinations.
- Deployment modes keep separate homes and credentials. They share compiled Wasmtime code and the same component bytes. Startup fixtures suppress unrelated automatic installations. The update test explicitly enables updates against its local server and checks rollback, commit and restart. Staged-provider tests still load the production providers.
- The cloud hot-swap scenario holds the stream open through both reloads. The registry sync test releases the HTTP response only after the selection and read assertions. The stalled-slot test advances Tokio time while preserving its lower and upper bounds. The CPU-spin test still enforces a real CPU deadline.
- The questionnaire test checks for removed controls and headings even when the assistant quotes the answers. Lease, questionnaire and UI fixtures cancel the background updater. Three SQLite pagination tests use independent on-disk databases and still reopen each one.

## CI selection and caches

The PR classifier compares the merge tree to its first parent. Root lockfile changes always run the workspace. Changes to sourced packages also run every native plugin, the proxy, GPUI and workers. Web checks have independent inputs. The worker manifest determines which plugins it embeds, including UI sidebar and thread titles.

Main populates the shared component cache. On a new CI checkout, unchanged source contents recover their prior timestamps for Cargo freshness checks. Cargo still checks each locked manifest. Only main writes the large Rust and WASM caches. A failed or cancelled job fails the required `workspace-and-guardrails` check. Job timeouts bound runner execution and do not bound queue time.
