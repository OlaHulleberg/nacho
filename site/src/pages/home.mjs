import { RELEASES_URL, REPO_URL } from "../layout.mjs";

export function renderHomePage() {
  return `
<section class="hero">
  <div class="hero-glow" aria-hidden="true"></div>
  <div class="container hero-inner">
    <a class="hero-eyebrow" href="/docs/plugins/">
      <span class="pulse-dot"></span>
      <span>100% Rust &middot; Cordis Microkernel &middot; Hot-Swappable WASM</span>
      <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14"/><path d="m12 5 7 7-7 7"/></svg>
    </a>

    <h1 class="hero-title">
      The AI coding workspace you can <span class="gradient-text">reshape while it's running.</span>
    </h1>

    <p class="hero-subtitle">
      Swap models, sandboxes, tools, themes, or entire UI panels live &mdash; with zero restarts. Built on a native GPUI renderer and a pure microkernel where every capability is an equal, hot-swappable plugin.
    </p>

    <div class="hero-actions">
      <a class="btn btn-primary btn-lg" data-primary-download href="/download/">
        <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" x2="12" y1="15" y2="3"/></svg>
        <span data-primary-download-label>Download Nacho</span>
      </a>
      <a class="btn btn-secondary btn-lg" href="/docs/">
        <span>Read the Docs</span>
      </a>
      <a class="btn btn-ghost btn-lg" href="/download/">
        <span>All Platforms</span>
      </a>
    </div>

    <div class="hero-meta" data-primary-download-meta>
      <span class="meta-chip" data-detected-platform-chip>Detecting platform...</span>
      <span class="meta-sep">&middot;</span>
      <span data-release-meta-text>Direct from GitHub Releases &mdash; zero proxy, zero redirect</span>
    </div>

    <div class="showcase-wrap">
      <div class="window-frame">
        <img class="showcase-img" src="/assets/workspace.png" alt="Nacho native GPUI desktop workspace showing thread sidebar, streaming agent turn, grouped file diffs, and changes drawer" width="1280" height="800" />
      </div>
      <div class="showcase-pills">
        <div class="pill-item"><span class="pill-dot pill-cobalt"></span>Virtualized 60fps GPUI</div>
        <div class="pill-item"><span class="pill-dot pill-orange"></span>Live Self-Editing UI</div>
        <div class="pill-item"><span class="pill-dot pill-green"></span>Zero Protected Plugins</div>
        <div class="pill-item"><span class="pill-dot pill-amber"></span>Local + Cloudflare Sandboxes</div>
      </div>
    </div>
  </div>
</section>

<section class="section" id="live-ui">
  <div class="container">
    <div class="section-head">
      <span class="section-kicker">Malleable by Design</span>
      <h2>Ask Nacho to change itself &mdash; watch it happen live.</h2>
      <p>
        With <code>nacho.plugin-devtools</code>, Nacho reads its own docs, patches theme tokens, injects widgets into additive slots, or compiles and hot-swaps full <code>wasm32-wasip2</code> plugins without restarting your session.
      </p>
    </div>

    <div class="playground-card" data-playground>
      <div class="playground-controls">
        <div class="control-group">
          <label class="control-label">Live <code>ThemePatch</code></label>
          <div class="theme-swatches">
            <button class="swatch is-active" type="button" data-pg-theme="obsidian">
              <span class="swatch-dot" style="background:#5B76FF"></span>Obsidian
            </button>
            <button class="swatch" type="button" data-pg-theme="amber">
              <span class="swatch-dot" style="background:#F97316"></span>Nacho Amber
            </button>
            <button class="swatch" type="button" data-pg-theme="emerald">
              <span class="swatch-dot" style="background:#10B981"></span>Terminal Emerald
            </button>
            <button class="swatch" type="button" data-pg-theme="rose">
              <span class="swatch-dot" style="background:#F43F5E"></span>Crimson Dusk
            </button>
          </div>
        </div>

        <div class="control-group">
          <label class="control-label">Additive UI Slots</label>
          <div class="slot-toggles">
            <button class="slot-pill is-active" type="button" data-pg-slot="header_extra">
              <span class="slot-check"></span><code>header_extra</code>
            </button>
            <button class="slot-pill is-active" type="button" data-pg-slot="status_bar">
              <span class="slot-check"></span><code>status_bar</code>
            </button>
            <button class="slot-pill" type="button" data-pg-slot="sidebar_footer">
              <span class="slot-check"></span><code>sidebar_footer</code>
            </button>
          </div>
        </div>

        <div class="pg-tool-call">
          <div class="pg-tool-label">Tool call emitted by Nacho</div>
          <pre><code data-pg-code>{ "tool": "ui_set_theme", "arguments": { "accent": "#5B76FF", "radius": 10 } }</code></pre>
        </div>
      </div>

      <div class="playground-preview" data-pg-preview style="--pg-accent:#5B76FF;--pg-bg:#09090B;--pg-panel:#0E0F12;--pg-surface:#141519;--pg-border:#22242B;">
        <div class="mock-app">
          <div class="mock-sidebar">
            <div class="mock-side-top">
              <img src="/assets/nacho-logo.png" alt="" width="16" height="16" />
              <span>Nacho</span>
            </div>
            <div class="mock-thread is-active">
              <span class="mock-thread-title">Reshape my workspace</span>
              <span class="mock-thread-sub">This machine &middot; main</span>
            </div>
            <div class="mock-thread">
              <span class="mock-thread-title">Build pomodoro widget</span>
              <span class="mock-thread-sub">Cloudflare &middot; active</span>
            </div>
            <div class="mock-slot mock-sidebar-footer" data-pg-target="sidebar_footer" hidden>
              <span class="slot-tag">sidebar_footer</span>
              <strong>24:59 Focus</strong>
            </div>
          </div>
          <div class="mock-main">
            <div class="mock-header">
              <span class="mock-crumb">nacho / Reshape my workspace</span>
              <div class="mock-slot mock-header-extra" data-pg-target="header_extra">
                <span class="mock-badge-accent">Live Plugin</span>
              </div>
            </div>
            <div class="mock-body">
              <div class="mock-bubble">Can you add a live status bar and switch the accent color?</div>
              <div class="mock-reply">
                <span class="mock-tool-row"><span class="mock-ok">&#10003;</span> Applied live theme patch &amp; mounted <code>status_bar</code> surface.</span>
                <p>Done! Your workspace updated in place without restarting. Revert anytime in Settings &rarr; Permissions.</p>
              </div>
            </div>
            <div class="mock-composer">
              <span>Ask Nacho to build a plugin...</span>
              <span class="mock-send">&#8593;</span>
            </div>
          </div>
        </div>
        <div class="mock-statusbar" data-pg-target="status_bar">
          <span class="mock-status-dot"></span>
          <span>status_bar &middot; 18 devtools active &middot; 0.10ms frame</span>
          <span class="mock-status-right">wasm32-wasip2</span>
        </div>
      </div>
    </div>
  </div>
</section>

<section class="section" id="features">
  <div class="container">
    <div class="section-head">
      <span class="section-kicker">Architecture</span>
      <h2>Engineered like a microkernel, fast like a native app.</h2>
      <p>Six lean primitive crates in <code>crates/</code>. Everything else &mdash; providers, sandboxes, tools, themes, and the UI itself &mdash; lives as equal hot-swappable plugins.</p>
    </div>

    <div class="bento-grid">
      <article class="bento-card">
        <div class="bento-icon icon-cobalt">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="12 2 2 7 12 12 22 7 12 2"/><polyline points="2 17 12 22 22 17"/><polyline points="2 12 12 17 22 12"/></svg>
        </div>
        <h3>Pure Cordis Microkernel</h3>
        <p>Every plugin mounts in an isolated <code>EffectScope</code>. Registrations unwind in strict LIFO order with reactive DI and atomic hot-swap rollback &mdash; zero leaked listeners or stale handles.</p>
      </article>

      <article class="bento-card">
        <div class="bento-icon icon-orange">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z"/></svg>
        </div>
        <h3>Native GPUI Speed</h3>
        <p>GPU-accelerated desktop UI with virtualized chat lists, LRU-cached text layouts, and an event-driven UI snapshot cache clocking 0.10ms warm responses even on giant threads.</p>
      </article>

      <article class="bento-card">
        <div class="bento-icon icon-green">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10"/><path d="m9 12 2 2 4-4"/></svg>
        </div>
        <h3>Zero Lockout &amp; Scoped Trust</h3>
        <p>No protected plugins. Disable, replace, or hot-load any component at runtime. Scope down agent self-editing in <strong>Settings &rarr; Permissions</strong> or recover anytime with <code>--safe-mode</code>.</p>
      </article>

      <article class="bento-card">
        <div class="bento-icon icon-amber">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 9h18"/><path d="M9 21V9"/></svg>
        </div>
        <h3>Declarative UI &amp; Slots</h3>
        <p>Plugins emit pure JSON <code>UiNode</code> trees into named slots (<code>header_extra</code>, <code>status_bar</code>, <code>sidebar_top</code>, <code>composer_top</code>, <code>window_root</code>) with zero GPU boilerplate.</p>
      </article>

      <article class="bento-card">
        <div class="bento-icon icon-cobalt">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z"/></svg>
        </div>
        <h3>Local or Cloud Durable Agents</h3>
        <p>Checkpoint every step in SQLite or Cloudflare Durable Objects. Run threads locally on your machine or seamlessly offload heavy builds to Cloudflare Containers over HTTP+SSE.</p>
      </article>

      <article class="bento-card">
        <div class="bento-icon icon-orange">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m18 16 4-4-4-4"/><path d="m6 8-4 4 4 4"/><path d="m14.5 4-5 16"/></svg>
        </div>
        <h3>Any Model &amp; ACP Native</h3>
        <p>Switch live across Anthropic, OpenAI, OpenRouter, DeepSeek, Gemini, and local Ollama. Connect GPUI, Zed, T3 Code, or your own CLI over stdio ACP or WebSocket RPC.</p>
      </article>
    </div>
  </div>
</section>

<section class="section" id="quickstart">
  <div class="container">
    <div class="section-head">
      <span class="section-kicker">Quick Start</span>
      <h2>Up and running in 30 seconds.</h2>
      <p>Download a prebuilt binary from GitHub Releases or build straight from Rust source.</p>
    </div>

    <div class="tabs-card" data-tabs>
      <div class="tabs-bar" role="tablist">
        <button class="tab-btn is-active" role="tab" aria-selected="true" data-tab="desktop">Desktop App</button>
        <button class="tab-btn" role="tab" aria-selected="false" data-tab="plugin">Write a WASM Plugin</button>
        <button class="tab-btn" role="tab" aria-selected="false" data-tab="headless">Headless &amp; ACP</button>
      </div>

      <div class="tab-panel is-active" data-tab-panel="desktop">
        <div class="code-block">
          <div class="code-header">
            <span class="code-lang">bash</span>
            <button class="copy-btn" type="button" data-copy-code>
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
              <span>Copy</span>
            </button>
          </div>
          <pre><code>git clone https://github.com/OlaHulleberg/nacho.git
cd nacho
rustup target add wasm32-wasip2
cargo run --manifest-path crates/nacho-gpui/Cargo.toml --release</code></pre>
        </div>
        <p class="tab-note">Prefer a prebuilt installer? <a href="/download/">Jump to direct GitHub Release downloads &rarr;</a></p>
      </div>

      <div class="tab-panel" data-tab-panel="plugin" hidden>
        <div class="code-block">
          <div class="code-header">
            <span class="code-lang">bash</span>
            <button class="copy-btn" type="button" data-copy-code>
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
              <span>Copy</span>
            </button>
          </div>
          <pre><code># Build any plugin as a hot-swappable wasm32-wasip2 component
CARGO_TARGET_DIR="$HOME/.local/share/nacho/plugin-target" \\
  cargo build --manifest-path plugins/ui-sidebar/Cargo.toml \\
  --target wasm32-wasip2 --release

# Or simply ask Nacho inside the app:
# "Build a live Pomodoro timer widget in my status_bar and load it."</code></pre>
        </div>
        <p class="tab-note">Full API reference &amp; templates in <a href="/docs/plugins/">Plugin Authoring &amp; Devtools &rarr;</a></p>
      </div>

      <div class="tab-panel" data-tab-panel="headless" hidden>
        <div class="code-block">
          <div class="code-header">
            <span class="code-lang">bash</span>
            <button class="copy-btn" type="button" data-copy-code>
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
              <span>Copy</span>
            </button>
          </div>
          <pre><code># Run headless over stdio (ACP for Zed, T3 Code, Neovim)
cargo run -p nacho-host-local -- acp --db ./nacho.sqlite

# Or expose the HTTP/SSE + WebSocket RPC kernel server
cargo run -p nacho-host-local -- serve --port 7420 --db ./nacho.sqlite

# Recovery boot (ignores third-party WASM &amp; disabled plugin state)
cargo run --manifest-path crates/nacho-gpui/Cargo.toml -- --safe-mode</code></pre>
        </div>
        <p class="tab-note">Learn how local and remote kernels share one wire protocol in <a href="/docs/architecture/">Architecture &rarr;</a></p>
      </div>
    </div>
  </div>
</section>

<section class="section cta-section">
  <div class="container">
    <div class="cta-box">
      <div class="cta-glow" aria-hidden="true"></div>
      <img class="cta-mascot" src="/assets/nacho-logo.png" alt="Nacho cat mascot" width="64" height="64" />
      <h2>Ready to reshape your workspace?</h2>
      <p>Download Nacho straight from GitHub Releases or explore the plugin SDK and live UI guide.</p>
      <div class="hero-actions">
        <a class="btn btn-primary btn-lg" data-primary-download href="/download/">
          <span data-primary-download-label>Download Nacho</span>
        </a>
        <a class="btn btn-secondary btn-lg" href="/docs/plugins/">Explore Plugin Docs</a>
        <a class="btn btn-ghost btn-lg" href="${REPO_URL}" target="_blank" rel="noopener noreferrer">View on GitHub</a>
      </div>
    </div>
  </div>
</section>
`;
}
