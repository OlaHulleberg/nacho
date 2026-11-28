<p align="center">
  <img src="./assets/nacho-logo.png" alt="Nacho" width="136" />
</p>

<h1 align="center">Nacho</h1>

<p align="center">
  <strong>A native AI coding workspace you can reshape while it's running.</strong><br/>
  Swap models, sandboxes, tools, themes, or entire UI panels live — with zero restarts.
</p>

<p align="center">
  <a href="#highlights">Highlights</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="./docs/ARCHITECTURE.md">Architecture</a>
</p>

<p align="center">
  <img src="./docs/screenshots/workspace.png" alt="Nacho workspace" width="100%" />
</p>

---

### Highlights

- **Malleable at runtime** — Every capability (agent loop, providers, sandboxes, accounts, themes, and the Studio UI itself) is a hot-swappable plugin with atomic rollback.
- **Native GPU desktop app** — Built on GPUI with a frameless workspace, smooth 60fps token streaming, grouped file & command rows, and a floating Git diff & thread-lineage drawer.
- **Bring any model or runtime** — Switch across Anthropic, OpenRouter, OpenAI, DeepSeek, Google Gemini, and local Ollama from the split model picker, and run threads locally or in isolated Cloudflare Worker sandboxes.
- **Zero-lockout plugin control** — Inspect, disable, re-enable, unload, or hot-load any local `wasm32-wasip2` plugin at runtime with zero special-cased protected modules.

---

### Quick Start

Requires Rust with the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`).

```bash
# Launch the native desktop app
cargo run --manifest-path crates/nacho-gpui/Cargo.toml

# Or run headless over stdio (ACP) or HTTP/WebSocket RPC
cargo run -p nacho-host-local -- acp --db ./nacho.sqlite
cargo run -p nacho-host-local -- serve --port 7420 --db ./nacho.sqlite
```

For developers diving into the Cordis microkernel, WIT plugin contracts, and Cloudflare Durable Object host, see **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)**.

---

<p align="center">
  <sub>Powered by one shared orange cat braincell.</sub>
</p>
