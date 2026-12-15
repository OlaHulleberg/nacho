# Nacho Full-App E2E Harness & Interactive Agent Driver

Nacho ships a full-app end-to-end test harness and an interactive agent driver CLI so CI, sandboxed coding agents, and local developers can exercise the real Nacho kernel, real SQLite persistence, real `wasm32-wasip2` plugins, real UI rendering/actions, and realistic cloud/Boat/multi-device flows without needing live credentials.

## 1. Automated Full-App E2E Suite

Run all full-app user journeys (hermetic, zero external credentials):

```bash
cargo test -p nacho-host-local --test full_app_e2e -- --test-threads=1
```

> Run with `--test-threads=1` so the per-process `DiagnosticLogLayer` slice cleanly attributes `diagnostics.jsonl` entries to each scenario.

### Covered Scenarios

1. **Dispatch Policy & Long-Running Cloud Pool Operations:** verifies `service.runtime.cloudflare.pool_operation` and `sync_now` use `CallClass::LongRunning` (`>= 120s`) rather than the 30s standard timeout.
2. **Fresh Wipe -> Cloud Onboarding -> Concurrent WASM Plugin Mount -> Cloud Turn:** boots a clean SQLite profile, completes real `ui-onboarding`, hydrates cloud ACP providers (`acp_codex`, `acp_claude`, `acp_opencode`, `acp_vibe`), compiles & batch-installs real `wasm32-wasip2` `acp-remote` + `acp-harness-codex` while `pool_operation` is slow, and verifies cloud ACP providers stay visible and a cloud turn streams cleanly.
3. **WASM Plugin Hot-Swap Under Active Cloud Turn:** starts a streaming cloud turn, hot-reloads real WASM `acp-remote` and `acp-harness-codex` mid-turn, and verifies the turn completes and model picker providers remain intact.
4. **Resync (`sync_now`) & Full Host Restart Recovery:** runs a turn with persisted WASM plugins, resyncs, reboots the kernel against the same SQLite DB, and verifies `cloudflare` stays default with ACP providers and threads immediately available.
5. **Multi-Device Realtime Sync & Live Turn Watching:** boots two isolated `AppDriver` instances against one shared mock cloud server, enrolls each device through onboarding with its own R2 challenge, runs a turn on Device A, and verifies Device B receives the thread via WebSocket `/sync/watch` and replays the assistant response.
6. **Simulated AppImage Launch (`/tmp/.mount_Nacho.*/usr`):** boots with simulated AppImage env vars and no `OWD`, verifies `service.env.detect_providers` returns `cwd: null`, runs a `"No workspace"` cloud turn, and asserts zero `fs_local.read` / `fs_local.list` calls against the mount directory and zero workspace manifest uploads.
7. **WASM `runtime-cloudflare` Slow `pool_operation` Concurrency:** loads real WASM `runtime-cloudflare`, injects `500ms` pool latency, and verifies `ui.get_snapshot` completes without blocking behind `pool_operation`.

### Continuous Invariants

Every scenario asserts against `diagnostics.jsonl` and the workspace FS spy:
- Zero `ERROR` diagnostic entries.
- Zero `timed out after 30000ms` timeouts.
- Zero `recovered interrupted wasm plugin instance` faults.
- Zero `hermetic_egress_blocked` accidental external requests.
- Zero `fs_local.read` / `fs_local.list` touches inside `/tmp/.mount_*`.

## 2. Interactive Agent Driver CLI (`nacho_driver`)

The driver lets coding agents and developers interactively drive the full Nacho app over JSON commands (one-shot `--cmd` flags or stdin/stdout NDJSON REPL), or expose the full Nacho HTTP/WS/Web UI server via `--serve`.

### Hermetic Mode (Sandbox & CI Safe)

Zero credentials required. Boots an in-process mock Cloudflare Worker (enrollment, sync, WebSocket `/sync/watch`, Boat/ACP `/pool/manage`, SSE `/sessions/:id/turn/stream` + passive watcher) on loopback and blocks unexpected external HTTP egress:

```bash
cargo run -p nacho-host-local --example nacho_driver -- \
  --mode hermetic --onboard-cloud --appimage-cwd --pool-delay-ms 150 \
  --cmd '{"cmd":"status"}' \
  --cmd '{"cmd":"observe","view":"model_picker"}' \
  --cmd '{"cmd":"act","service":"service.ui.conversation","action_id":"set_model","payload":{"provider_id":"acp_codex","model":"gpt-6-luna"}}' \
  --cmd '{"cmd":"act","service":"service.ui.conversation","action_id":"send_prompt","payload":{"prompt":"Verify E2E flow"}}' \
  --cmd '{"cmd":"observe","view":"sidebar"}' \
  --cmd '{"cmd":"restart"}' \
  --cmd '{"cmd":"diagnostics","assert_clean":true}'
```

To also compile and hot-load real `wasm32-wasip2` `acp-remote` and `acp-harness-codex` on boot, add `--wasm`. To attach a browser or desktop/TUI client to the hermetic session, add `--serve 127.0.0.1:8787`.

### Live Mode (Isolated Real Profile)

Exercises real Cloudflare/Boat infrastructure against an isolated profile directory. `nacho_driver` explicitly refuses to run against the default `~/.local/share/nacho` profile:

```bash
cargo run -p nacho-host-local --example nacho_driver -- \
  --mode live --profile-dir /tmp/nacho-live-e2e \
  --cmd '{"cmd":"status"}' \
  --cmd '{"cmd":"observe","view":"onboarding"}' \
  --cmd '{"cmd":"diagnostics","assert_clean":true}'
```

Always remove temporary `--profile-dir` folders after live verification.

### Command Reference

| Command | Description |
| --- | --- |
| `{"cmd":"status"}` | Profile paths, mock cloud URL (if hermetic), and UI/runtime/provider summary. |
| `{"cmd":"observe","view":"summary\|full\|model_picker\|sidebar\|onboarding\|composer"}` | Inspect rendered `UiSnapshot`, providers, runtimes, threads, or visible UI actions. |
| `{"cmd":"act","service":"...","action_id":"...","payload":{}}` | Dispatch a real `service.ui.dispatch_action` call. |
| `{"cmd":"call","service":"...","method":"...","input":{}}` | Invoke any kernel service directly. |
| `{"cmd":"onboard_cloud"}` | Step through real `ui-onboarding` against the mock cloud and hydrate ACP providers. |
| `{"cmd":"wait","kind":"providers_ready\|threads\|onboarding_done","timeout_ms":10000,"min":1}` | Poll until condition holds or return timeout + current UI summary. |
| `{"cmd":"load_wasm","plugin":"acp-remote\|acp-harness-codex\|runtime-cloudflare"}` | Compile and live-reload a real `wasm32-wasip2` plugin component. |
| `{"cmd":"restart"}` | Drop and reboot the kernel against the same SQLite database. |
| `{"cmd":"diagnostics","assert_clean":true}` | Evaluate `diagnostics.jsonl` + AppImage FS spy invariants. |
| `{"cmd":"quit"}` | Exit the REPL cleanly. |
