import { GITHUB_ICON } from "../layout.mjs";
import { REPO_URL } from "../links.mjs";

export function renderHomePage() {
  return `
<section class="sky">
  <img class="sky-art" src="/assets/cloud-nap.webp" alt="An orange tabby asleep on a server in the clouds" width="1983" height="793" fetchpriority="high" />
  <div class="container">
    <div>
      <div class="eyebrow">
        <svg width="24" height="18" viewBox="0 0 24 18" fill="currentColor" aria-hidden="true">
          <path fill-rule="evenodd" d="M8 1h8v2h2v4h4v2h2v6h-2v2H2v-2H0V9h2V7h2V5h2V3h2zM8 5H6v4H2v6h20V9h-4v2h-2V5h-2V3h-4v2z"/>
        </svg>
        100% cloud-native AI harness
      </div>
      <h1>Always ready.<br/><span>Not always on.</span></h1>
      <p>Nacho spins up compute when your coding agent needs it, then scales to zero when idle. You only pay for the compute you use.</p>
      <div class="hero-actions">
        <a class="btn btn-primary btn-lg" data-primary-download href="/download/">
          <svg width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
          <span data-primary-download-label>Download Nacho</span>
        </a>
        <a class="btn btn-secondary btn-lg" href="${REPO_URL}" target="_blank" rel="noopener noreferrer">${GITHUB_ICON} View on GitHub</a>
      </div>
      <a class="platform-link" href="/download/">macOS &middot; Windows &middot; Linux &middot; Android</a>
    </div>
  </div>
</section>

<section class="container benefits" id="features" aria-label="Why Nacho?">
  <article>
    <svg viewBox="0 0 24 24" fill="#b9a2ff" aria-hidden="true">
      <path d="M1 9h2V7h3V5h2V3h8v2h2v3h3v2h2v6h-2v2H3v-2H1z" fill="#7660c4"/>
      <path d="M1 9h2V7h3V5h2V3h8v2h2v3h3v2h2v4h-2v2H3v-2H1z"/>
      <path d="M3 9h3v2H3zm5-4h5v2H8z" fill="#f3eaff"/>
      <path d="M12 10h4v2h-2v2h3v2h-2v2h-2v2h-2v2H9v-4H7v-2h1v-2h2v-2h2z" fill="#392657"/>
      <path d="M12 11h3v1h-2v3h3v1h-2v2h-2v2h-2v-3H8v-1h1v-2h2v-2h1z" fill="#ffce80"/>
    </svg>
    <div>
      <h2>On-demand compute</h2>
      <p>Run builds and tests in the cloud without renting a VM around the clock.</p>
    </div>
  </article>
  <article>
    <svg viewBox="0 0 24 24" fill="#ffab66" aria-hidden="true">
      <path d="M2 5h8v2h2v1h9v2h1v10H2z" fill="#c86537"/>
      <path d="M2 4h7v1h2v2h10v2H2z"/>
      <path d="M3 5h6v1H3z" fill="#ffe4ab"/>
      <path d="M5 8h14v5H5z" fill="#ffefd7"/>
      <path d="M3 12h1v-2h19v4h-1v3h-1v2H2v-4h1z"/>
      <path d="M4 10h19v2H4z" fill="#ffce91"/>
    </svg>
    <div>
      <h2>Persistent workspaces</h2>
      <p>Your files and conversation stay put when the container shuts down.</p>
    </div>
  </article>
  <article>
    <svg viewBox="0 0 24 24" fill="#78dbc3" aria-hidden="true">
      <path d="M3 7h6V3h1V2h4v1h1v4h5v5h-3v1h-1v4h1v1h3v4H3v-5h3v-1h1v-3H6v-1H3z" fill="#398a89"/>
      <path d="M3 6h6V2h1V1h4v1h1v4h5v5h-3v1h-1v4h1v1h3v3H3v-5h3v-1h1v-3H6v-1H3z"/>
      <path d="M10 2h3v1h-3zM4 7h5v1H4z" fill="#c4ffea"/>
    </svg>
    <div>
      <h2>Hot-swappable plugins</h2>
      <p>Switch models, tools, or entire UI panels mid-thread. No restart required.</p>
    </div>
  </article>
</section>

<section class="container home-section compute" id="how-it-works">
  <div class="home-heading">
    <span class="eyebrow">How it works</span>
    <h2>Pay for compute,<br/>not uptime.</h2>
    <p>Nacho reads files and searches code in lightweight isolates. A build wakes a Linux container, which shuts down automatically after an idle timeout.</p>
    <p>You can leave a project open overnight without paying to keep a server running just to hold your place.</p>
    <a href="/docs/architecture/">Explore the architecture &rarr;</a>
  </div>

  <div class="runtime-example" data-runtime-example>
    <label for="hours">Daily container runtime</label>
    <div class="runtime-comparison">
      <div>Always-on VM <strong>24 h</strong></div>
      <div class="hours-track" aria-hidden="true"></div>
      <div>Nacho <strong data-runtime>2 h</strong></div>
      <div class="hours-track nacho-hours" aria-hidden="true"></div>
    </div>
    <input type="range" min="0" max="24" value="2" id="hours" aria-describedby="runtime-note" hidden />
    <output for="hours" data-savings>22 fewer hours of runtime</output>
    <p id="runtime-note">Example only. Count all running time, including the idle timeout. Model, storage and other provider charges are separate.</p>
  </div>
</section>

<section class="container home-section" id="workspace">
  <div class="home-heading">
    <span class="eyebrow">The workspace</span>
    <h2>From the first prompt to the final diff.</h2>
    <p>Choose your model, watch the tests run, and review changes in one thread. Use the native desktop app, terminal, or browser. Prefer to work locally? Run on your own machine instead.</p>
  </div>
  <a class="workspace-shot" href="/assets/workspace.webp">
    <img src="/assets/workspace.webp" alt="View the full Nacho desktop workspace showing a cloud build, file diff and container status" width="1320" height="820" loading="lazy" />
  </a>
</section>

<section class="container home-section" id="live-ui">
  <div class="home-heading">
    <span class="eyebrow">Live UI playground</span>
    <h2>Make the harness yours.</h2>
    <p>Even the agent loop and interface are plugins. Try changing the theme or adding a widget below, then <a href="/docs/plugins/">build your own plugin</a> without restarting Nacho.</p>
  </div>

  <div class="playground-card" data-playground>
    <div class="playground-controls">
      <div class="control-group">
        <span class="control-label">Theme</span>
        <div class="theme-swatches">
          <button class="swatch is-active" type="button" aria-pressed="true" data-pg-theme="obsidian">
            <span class="swatch-dot" style="background:#5B76FF"></span>Obsidian
          </button>
          <button class="swatch" type="button" aria-pressed="false" data-pg-theme="amber">
            <span class="swatch-dot" style="background:#F97316"></span>Nacho Amber
          </button>
          <button class="swatch" type="button" aria-pressed="false" data-pg-theme="emerald">
            <span class="swatch-dot" style="background:#10B981"></span>Emerald
          </button>
          <button class="swatch" type="button" aria-pressed="false" data-pg-theme="rose">
            <span class="swatch-dot" style="background:#F43F5E"></span>Crimson
          </button>
        </div>
      </div>

      <div class="control-group">
        <span class="control-label">Widget slots</span>
        <div class="slot-toggles">
          <button class="slot-pill is-active" type="button" aria-pressed="true" data-pg-slot="header_extra">
            <span class="slot-check"></span><code>header_extra</code>
          </button>
          <button class="slot-pill is-active" type="button" aria-pressed="true" data-pg-slot="status_bar">
            <span class="slot-check"></span><code>status_bar</code>
          </button>
          <button class="slot-pill" type="button" aria-pressed="false" data-pg-slot="sidebar_footer">
            <span class="slot-check"></span><code>sidebar_footer</code>
          </button>
        </div>
      </div>

      <div class="pg-tool-call">
        <div class="pg-tool-label">Tool call</div>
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
            <span class="mock-thread-title">Build status_bar plugin</span>
            <span class="mock-thread-sub">This machine &middot; main</span>
          </div>
          <div class="mock-thread">
            <span class="mock-thread-title">Add pomodoro widget</span>
            <span class="mock-thread-sub">Cloudflare &middot; active</span>
          </div>
          <div class="mock-slot mock-sidebar-footer" data-pg-target="sidebar_footer" hidden>
            <span class="slot-tag">sidebar_footer</span>
            <strong>24:59 Focus</strong>
          </div>
        </div>
        <div class="mock-main">
          <div class="mock-header">
            <span class="mock-crumb">nacho / Build status_bar plugin</span>
            <div class="mock-slot mock-header-extra" data-pg-target="header_extra">
              <span class="mock-badge-accent">Live Plugin</span>
            </div>
          </div>
          <div class="mock-body">
            <div class="mock-bubble">Add a status bar widget and switch the accent color.</div>
            <div class="mock-reply">
              <span class="mock-tool-row"><span class="mock-ok">&#10003;</span> Applied theme patch and mounted <code>status_bar</code>.</span>
              <p>Updated live without restarting. You can reset or scope permissions anytime in Settings.</p>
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
        <span>nacho.telemetry-bar &middot; wasm32-wasip2</span>
        <span class="mock-status-right">status_bar</span>
      </div>
    </div>
  </div>
</section>

<section class="container home-section quickstart" id="quickstart">
  <div class="home-heading">
    <span class="eyebrow">Quick start</span>
    <h2>Get Nacho.</h2>
    <p>Download the desktop app or build it from source with Rust. The native <a href="/download/#android">Android app</a> supports cloud threads only.</p>
    <a class="btn btn-primary btn-lg" href="/download/">All downloads &rarr;</a>
  </div>

  <div class="tabs-card" data-tabs>
    <div class="tabs-bar" role="tablist">
      <button class="tab-btn is-active" role="tab" aria-selected="true" data-tab="desktop">Desktop App</button>
      <button class="tab-btn" role="tab" aria-selected="false" data-tab="plugin">WASM Plugin</button>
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
        <pre tabindex="0"><code>git clone https://github.com/OlaHulleberg/nacho.git
cd nacho
rustup target add wasm32-wasip2
cargo run --manifest-path crates/nacho-gpui/Cargo.toml --release</code></pre>
      </div>
      <p class="tab-note">View the <a href="${REPO_URL}">source on GitHub &rarr;</a></p>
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
        <pre tabindex="0"><code># Build any plugin as a hot-swappable wasm32-wasip2 component
CARGO_TARGET_DIR="$HOME/.local/share/nacho/plugin-target" \\
  cargo build --manifest-path plugins/ui-sidebar/Cargo.toml \\
  --target wasm32-wasip2 --release

# Or ask Nacho directly inside the app:
# "Build a Pomodoro timer widget in my status_bar and load it."</code></pre>
      </div>
      <p class="tab-note">See the full guide in <a href="/docs/plugins/">Plugins &amp; WASM &rarr;</a></p>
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
        <pre tabindex="0"><code># Run headless over stdio (ACP)
cargo run -p nacho-host-local -- acp --db ./nacho.sqlite

# Or start the HTTP/SSE + WebSocket RPC server
cargo run -p nacho-host-local -- serve --port 7420 --db ./nacho.sqlite

# Boot without third-party WASM plugins or persisted disable states
cargo run --manifest-path crates/nacho-gpui/Cargo.toml -- --safe-mode</code></pre>
      </div>
      <p class="tab-note">Read more in <a href="/docs/architecture/">Architecture &rarr;</a></p>
    </div>
  </div>
</section>
`;
}
