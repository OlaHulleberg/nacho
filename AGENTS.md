# Nacho Core Rules (Strict)

These rules are mandatory for all humans and coding agents working in this repository. They are mechanically enforced by `crates/nacho-kernel/tests/core_architecture_guardrails.rs` (run on every `cargo test --workspace`), `clippy.toml`, and `.github/workflows/ci.yml`.

## 1. Core (`crates/`) Is Primitives Only

- `crates/` may ONLY contain these 6 crates:
  - `nacho-wit` — canonical WIT plugin interface definitions
  - `nacho-contracts` — generic zero-logic JSON contracts & UI primitives
  - `nacho-kernel` — pure Cordis microkernel (scopes, LIFO disposables, reactive DI, event bus, plugin lifecycle)
  - `nacho-sdk` — Rust plugin author SDK
  - `nacho-host-local` — generic host primitives (`storage`, `http`, `exec`, `env`, `fs_local`, `git_local`, `shell_local`, `kernel_control`) and unified RPC/WS + HTTP/SSE server
  - `nacho-gpui` — pure primitive GPU renderer with zero domain/vendor logic
- **Never add vendor, cloud, host, provider, or feature crates under `crates/`.**
  - Adding a new remote host (Hetzner, Fly, Docker, SSH, Cloudflare, etc.) MUST be a plugin under `plugins/runtime-<name>/` (with any target-specific worker/daemon code nested inside that plugin directory).
  - Adding a new model provider MUST be a plugin under `plugins/provider-<name>/`.
  - Adding an external directory, catalog, or third-party metadata source (e.g., `models.dev`) MUST be a standalone plugin under `plugins/catalog-<name>/` behind a generic service contract (e.g., `service.model_catalog`), NEVER baked into a registry or core crate.
  - Never add marketplaces, example plugins, placeholder plugins, or demo subcommands.
- **Zero vendor/cloud/provider/marketplace leakage in core crates:**
  - `crates/nacho-wit`, `crates/nacho-contracts`, `crates/nacho-kernel`, `crates/nacho-sdk`, `crates/nacho-gpui`, and `crates/nacho-host-local/src/capabilities/` MUST NOT reference cloud/host vendors (`cloudflare`, `wrangler`, `hetzner`, `digitalocean`, `vercel`), marketplaces, or provider-specific probing (`ollama`, etc.).
  - Build generic primitives in the host (`service.http`, `service.shell_local` with `stdin`, `service.storage`, unified `/sessions/{id}/...` HTTP+SSE wire protocol) so plugins compose them without modifying the harness.
- **`nacho-kernel` and `nacho-contracts` dependency isolation:**
  - Neither crate may depend on any `plugins/*` crate, HTTP client, SQLite, Axum, Wasmtime, GPUI, or `worker`.

## 2. Zero Protected or Special-Cased Plugins

- Every plugin registered in the kernel is equal.
- Never introduce `PROTECTED_PLUGINS`, `is_protected`, or lockouts preventing users from disabling, enabling, unloading, modifying, or hot-swapping any plugin.
- Every UI panel, runtime, provider, account, and tool must degrade cleanly if another plugin is disabled or unloaded.

## 3. Registries & UI Plugins Stay Vendor-Agnostic

- `plugins/runtime-registry`, `plugins/providers`, `plugins/accounts`, `plugins/ui-shell`, `plugins/ui-sidebar`, `plugins/ui-conversation`, and `plugins/ui-workbench` MUST NOT hardcode external catalog URLs (`models.dev`, etc.) or branch on cloud/runtime vendor IDs (e.g., `if target.id == "cloudflare"`).
- Consume optional enrichment services (such as `service.model_catalog`) through generic `nacho-contracts` traits/payloads and degrade cleanly when those plugins are disabled or unloaded.
- Render everything dynamically from generic contract metadata (`RuntimeTarget`, `ProviderPreset`, `AccountProvider`, `PluginInfo`).

## 4. Strict Code Hygiene

- **Zero comments** (`//` or `/*`) in `.rs` files. Keep code self-documenting through clear naming and small functions.
- Keep modules focused by concern (e.g., split distinct renderer features into dedicated modules like `media.rs` and `render_composer.rs` instead of growing monolith files).
- **Zero Clippy warnings** with `-D warnings` and `clippy.toml` limits:
  - `cognitive_complexity <= 15`
  - `too_many_lines <= 60`
  - `too_many_arguments <= 5`
  - `max_struct_bools <= 2`
  - `unwrap_used`, `expect_used`, `panic`, `todo`, `dbg_macro` denied outside tests
- Always run plugin tests with `--features native` when touching plugins, `crates/nacho-gpui` Clippy + tests when touching GPUI, plus `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.
