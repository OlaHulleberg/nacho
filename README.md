<p align="center">
  <img src="./assets/nacho-logo.png" alt="Nacho — the orange dumbo" width="168" />
</p>

<h1 align="center">Nacho</h1>

<p align="center">
  <strong>An AI agent app you can reshape while it's running.</strong><br/>
  Swap its brain, tools, sandboxes, theme, panels, or entire UI — live, with zero restarts.
</p>

<p align="center">
  <a href="#why-nacho">Why Nacho</a> ·
  <a href="#try-it">Try It</a> ·
  <a href="./docs/ARCHITECTURE.md">Architecture</a> ·
  <a href="#whats-built">What's Built</a>
</p>

---

### Why Nacho

Most AI coding apps lock you into one loop, one UI, and one runtime. **Nacho is built to be reshaped like clay:**

- **Malleable while running** — Every capability is a hot-swappable plugin (even the agent loop and marketplace). Upgrade or swap a plugin mid-session with automatic rollback and zero lost state.
- **100% plugin-driven interface** — `nacho-gpui` is a pure GPU primitive renderer with zero hardcoded chrome or animations. The entire bundled Studio UI (themes, App Store Marketplace, Plugins studio, Models & Cloud settings, Git diffs, floating dropdowns, and declarative animations) lives in hot-swappable plugins.
- **One plugin per provider & runtime** — Add or swap LLM providers (`Anthropic`, `DeepSeek`, `OpenAI`, `OpenRouter`, `Google Gemini`, `Ollama`) and per-thread execution runtimes (`Cloudflare`, `This machine`) as standalone plugins — pick both from floating dropdowns right in the composer.
- **Real coding harness out of the box** — Token-by-token SSE streaming across Anthropic, OpenAI-compatible, and Google Gemini APIs with mid-stream cancellation, real local project folders, real `read_file`/`write_file`/`edit_file`/`list_files`/`search_files`/`run_command`/`code_exec` tools, real Git branch & unified diffs, cancellable multi-tool durable loop, live Cloudflare Workers Marketplace (`nacho-marketplace-cf`) for hot-loading signed `.wasm` components, and zero-port in-process desktop boot.

---

### Try It

Requires Rust with `wasm32-wasip2` (`rustup target add wasm32-wasip2`).

```bash
# Launch the native GPUI desktop app (boots in-process, zero local TCP port)
cargo run --manifest-path crates/nacho-gpui/Cargo.toml

# Optional: run headless as an ACP agent over stdio, or expose HTTP/WS RPC
cargo run -p nacho-host-local -- acp --db ./nacho.sqlite
cargo run -p nacho-host-local -- serve --port 7420 --db ./nacho.sqlite

# Run the full test suite (Cordis hot-swap, crash recovery, ACP/WS, self-updating marketplace)
cargo test --workspace
```

---

### Under the Hood

100% **Rust**. A pure **Cordis** microkernel (`nacho-kernel`) owns only lifecycles, reactive dependencies, and leak-free LIFO teardown. All logic plugins are strictly stateless **WASM Components** (`wasm32-wasip2`) backed by durable storage — hot-swapped locally in milliseconds via Wasmtime or compiled straight into a `workers-rs` Cloudflare Durable Object.

> System diagram, state ownership rules & deep dive: **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)**

---

### What's Built

- [x] **Phase 1** — Pure Cordis microkernel, WIT contracts, Rust plugin SDK, & live Wasmtime hot-swap with atomic rollback
- [x] **Phase 2** — Stateless `pi-durable`-style loop, Code Mode SQLite VFS, ephemeral per-command sandboxes, & 100% Rust Cloudflare Durable Object host
- [x] **Phase 3** — ACP / WebSocket RPC bridge, declarative plugin UI & live theme/layout engine, & standalone **GPUI** desktop app
- [x] **Phase 4** — Self-updating **Marketplace** WASM plugin (SHA-256 verified installs, live GPUI tab, atomic self-update & rollback)
- [x] **Phase 5** — Pure primitive GPUI renderer + 5 bundled Studio UI plugins + pluggable per-thread runtimes (`Cloudflare` & `This machine`) + zero-port in-process desktop boot
- [x] **Phase 6** — Real token-by-token SSE streaming (Anthropic, OpenAI-compatible, Gemini) with mid-stream cancel + live Cloudflare Workers Marketplace (`crates/nacho-marketplace-cf`) serving SHA-256 verified `wasm32-wasip2` components + deployed Cloudflare Durable Object host (`crates/nacho-host-cf`)

---

<p align="center">
  <sub>Powered by one shared orange cat braincell.</sub>
</p>
