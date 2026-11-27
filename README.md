<p align="center">
  <img src="./assets/nacho-logo.png" alt="Nacho logo" width="180" />
</p>

<h1 align="center">Nacho</h1>

<p align="center">
  A 100% Rust, Cordis-inspired microkernel AI agent harness with hot-swappable WASM plugins, decoupled GPUI/ACP clients, and Cloudflare-native durable execution.
</p>

---

## Highlights

- **Kernel-only core:** Pure Cordis spatiotemporal composability (`Context`, `Fork`/`EffectScope`, LIFO `Disposables`, Reactive DI, Event Bus + Interceptors) — zero agent, LLM, tool, or UI logic in core.
- **Hot-swappable Rust plugins:** Compiled to WASM Components (`wasm32-wasip2` + WIT + Wasmtime) for safe, millisecond hot-reloading — including a future self-updating marketplace.
- **Durable, environment-less agent loop:** `pi-durable`-style checkpointed state machine running locally or on Cloudflare Durable Objects + SQLite, paired with `@cloudflare/computer`-style per-command sandboxes (Dynamic Worker isolates + on-demand Containers).
- **Decoupled UI & ACP native:** Standalone **GPUI** frontend (`gpui` + `gpui-component`), plus headless, TUI, and standard **Agent Client Protocol (ACP)** support over the same wire protocol.

## Architecture & Roadmap

See [docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md) for the full design, workspace layout, and 4-phase build plan.
