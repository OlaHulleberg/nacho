<p align="center">
  <img src="./assets/nacho-logo.png" alt="Nacho" width="136" />
</p>

<h1 align="center">Nacho</h1>

<p align="center">
  <strong>A 100% cloud-native AI coding workspace you can reshape while it runs.</strong><br/>
  Compute spins up on demand and scales to zero when idle. You pay only for the compute you use.
</p>

<p align="center">
  <a href="https://getnacho.app">Website</a> ·
  <a href="https://getnacho.app/download/">Download</a> ·
  <a href="https://repo.nachoapp.dev">Plugin Store</a> ·
  <a href="./docs/ARCHITECTURE.md">Architecture</a> ·
  <a href="./docs/PLUGINS.md">Plugins</a> ·
  <a href="./docs/UI_GUIDE.md">UI Guide</a> ·
  <a href="./docs/PLATFORM_PRIMITIVES.md">Primitives</a>
</p>

<p align="center">
  <img src="./docs/screenshots/workspace.webp" alt="Nacho workspace" width="100%" />
</p>

---

### Why Nacho?

- **No always-on VM** — Lightweight commands run in isolates. Builds and tests wake a Linux container that shuts down automatically after an idle timeout. Your files and thread are still there when you come back.
- **Change the harness live** — Swap models, sandboxes, tools, themes, or entire UI panels without restarting. Even the agent loop is a plugin, with automatic rollback if a swap fails.
- **Desktop, terminal & browser** — The native GPUI app, Ratatui terminal, and phone-friendly browser UI render the same live plugin tree.
- **Bring any model or runtime** — Switch across Anthropic, OpenRouter, OpenAI, DeepSeek, Google Gemini, and local Ollama from the split model picker, and run threads locally or in isolated Cloudflare Worker sandboxes.
- **Downloadable replies** — Ask the agent to attach a finished report, chart, archive, or other file. Click an image thumbnail to preview it, use **Open** to view the file, or choose **Download** from the adjacent menu to save it without opening. Cloud sandboxes with R2 support up to 512 MiB per file; local and non-R2 storage support 4 MiB. The attachment is a snapshot, so editing the original or putting a cloud sandbox to sleep won't change it. New files expire after 30 days by default. Change the retention period in **Settings → Attachments**.
- **[Thread automations](./docs/github-listeners.md)** — Wake a reviewer on a schedule or from a signed GitHub webhook that Nacho sets up for you. Filter events and build prompts with code, then expand the Automation bubble to see what ran.
- **Web search for every agent** — Native turns and ACP harnesses share a pluggable `web_search` tool with provider failover and keyless Exa/Tavily defaults.
- **Zero-lockout plugin control** — Inspect, disable, re-enable, unload, or hot-load any local `wasm32-wasip2` plugin at runtime with zero special-cased protected modules.

---

### Voice input

Click the microphone beside Send to record. Click the square to finish or press Escape to discard. You can keep editing while you speak. **Settings → Voice** controls what happens when you finish:

- **Auto** (default) attaches a recording when the selected model accepts audio. For other models, it inserts a local transcript at the cursor.
- **Local transcription** always inserts editable text, even for audio-capable models. The first recording downloads and verifies [Whisper Base Q5_1](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-base-q5_1.bin) (59.7 MB). The model is cached under `nacho/voice` in the OS cache. Subsequent dictation works offline. If setup or transcription fails, retry the same recording or discard it.
- **SuperWhisper** explicitly opts into the separately installed app on macOS or Windows. Enable automatic pasting in the app. It uses its own transcription settings.

Local dictation runs on the desktop or a localhost Nacho server. Only text enters the draft, and nothing is sent to the model until you press Send. Browsers require microphone permission and HTTPS or localhost. Native audio attachments send the actual recording; you can remove clips and send up to four one-minute recordings with or without text.

### Download

Prebuilt desktop installers (zero Rust/devtools required, with signed in-app auto-updates):

- **[getnacho.app/download](https://getnacho.app/download/)** — Auto-detects your OS & architecture
- **[GitHub Releases (`desktop-v0.1.0`)](https://github.com/OlaHulleberg/nacho/releases/tag/desktop-v0.1.0)** — macOS (`.dmg`), Windows (`.exe`), Linux (`.AppImage`, `.deb`, `.flatpak`)

---

### Quick Start (Build from Source)

Requires Rust with the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`). Native builds need CMake, a C++ compiler, and libclang. Linux desktop builds also need ALSA development headers (`libasound2-dev` on Debian/Ubuntu).

```bash
# Launch the native desktop app (GPUI)
cargo run --manifest-path crates/nacho-gpui/Cargo.toml

# Or launch the terminal UI (Ratatui)
cargo run -p nacho-tui

# Or run headless over stdio (ACP) or HTTP/WebSocket RPC
cargo run -p nacho-host-local -- acp --db ./nacho.sqlite
cargo run -p nacho-host-local -- serve --port 7420 --db ./nacho.sqlite

# The serve command also hosts the browser UI: open http://127.0.0.1:7420/
```

For developers building plugins or diving into the Cordis microkernel, WIT contracts, and platform primitives:

- **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)** — Cordis microkernel, WIT contracts, and Cloudflare Durable Object host
- **[docs/PLUGINS.md](./docs/PLUGINS.md)** — Authoring, compiling, and hot-reloading `wasm32-wasip2` plugins live
- **[docs/UI_GUIDE.md](./docs/UI_GUIDE.md)** — Slots, themes, layouts, keybindings, and `UiNode` primitives
- **[docs/PLATFORM_PRIMITIVES.md](./docs/PLATFORM_PRIMITIVES.md)** — Complete blank-canvas primitive specification

---

### License

MIT © [Ola Hulleberg](./LICENSE)

---

<p align="center">
  <sub>Powered by one shared orange cat braincell.</sub>
</p>
