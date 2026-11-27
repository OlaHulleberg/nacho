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
- **100% plugin-driven interface** — `nacho-gpui` is a thin GPU primitive renderer with zero hardcoded app chrome. The entire bundled Studio UI (theme, shell, sidebar, conversation, workbench) lives in hot-swappable plugins — replace a panel or the whole UI live.
- **Per-thread pluggable runtimes** — Choose where each thread runs right from the prompt box: **Cloudflare** (default, one-click sign-in with zero URL setup) or **This machine** (direct in-process, zero VM overhead) — or drop in community runtime plugins for Docker or Firecracker.
- **Bring your own interface** — Launch the native **GPUI** desktop app in one command (boots in-process with no local TCP port), plug into editors via **ACP** (stdio), or run headless over HTTP/WebSocket.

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

---

<p align="center">
  <sub>Powered by one shared orange cat braincell.</sub>
</p>
