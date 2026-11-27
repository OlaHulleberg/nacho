<p align="center">
  <img src="./assets/nacho-logo.png" alt="Nacho — the orange dumbo" width="168" />
</p>

<h1 align="center">Nacho</h1>

<p align="center">
  <strong>An AI agent app you can reshape while it's running.</strong><br/>
  Swap its brain, tools, sandboxes, or entire UI — live, with zero restarts.
</p>

<p align="center">
  <a href="./docs/ARCHITECTURE.md">Architecture</a> ·
  <a href="#why-nacho">Why Nacho</a> ·
  <a href="#try-the-live-hot-swap-demo">Try It</a> ·
  <a href="#roadmap">Roadmap</a>
</p>

---

### Why Nacho

Most AI coding apps lock you into one agent loop, one UI, and one runtime. **Nacho is built to be reshaped like clay:**

- **Malleable at runtime** — Every feature is a hot-swappable plugin (even the agent loop itself). Upgrade or swap a capability mid-session without losing state or restarting.
- **Bring your own interface** — Aims first for a fast native **GPUI** desktop app, while cleanly supporting **TUI**, **headless**, and **ACP** (Zed, Neovim, T3 Code) over the exact same protocol.
- **Zero-babysitting cloud runs** — Designed to run durable agent loops on **Cloudflare** with no persistent VM: when the model runs code, Nacho spins up a lightweight sandbox or container *just for that single command*.
- **Self-updating plugin ecosystem** — Install, remove, or publish plugins from a marketplace that is itself a plugin.

### Under the Hood

100% **Rust**. A tiny **Cordis**-inspired microkernel (`nacho-kernel`) handles only lifecycles, reactive dependencies, and leak-free LIFO teardown. Every capability compiles to a portable **WASM Component** (`wasm32-wasip2`) — hot-swapped in milliseconds locally via Wasmtime or run durably on Cloudflare.

> Deep dive & system diagram: **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)**

---

### Try the Live Hot-Swap Demo

Requires Rust with the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`).

```bash
# Run the full Cordis kernel + live WASM hot-swap & rollback test suite
cargo test --workspace
```

---

### Roadmap

- [x] **Phase 1** — Pure Cordis microkernel, WIT contracts, Rust plugin SDK, & live Wasmtime hot-swap with atomic rollback
- [x] **Phase 2** — Stateless `pi-durable`-style agent loop, Code Mode VFS, ephemeral per-command sandboxes, & 100% Rust Cloudflare Durable Object host
- [x] **Phase 3** — ACP / WebSocket RPC bridge, declarative plugin UI & live theme/layout engine, & standalone **GPUI** desktop app
- [ ] **Phase 4** — Self-updating plugin marketplace

---

<p align="center">
  <sub>Powered by one shared orange cat braincell.</sub>
</p>
