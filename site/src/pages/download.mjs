import { RELEASES_URL, REPO_URL } from "../layout.mjs";

export function renderDownloadPage() {
  return `
<section class="dl-hero">
  <div class="hero-glow" aria-hidden="true"></div>
  <div class="container dl-hero-inner">
    <span class="section-kicker">Direct GitHub Releases</span>
    <h1 class="dl-title">Download Nacho</h1>
    <p class="dl-subtitle">
      Every button below links straight to the latest GitHub Release asset for your platform &mdash; instant browser download with zero proxying, zero caching, and zero intermediate redirects.
    </p>

    <div class="dl-spotlight" data-download-spotlight>
      <div class="dl-spotlight-left">
        <div class="dl-detected-row">
          <span class="pulse-dot"></span>
          <span data-detected-os-text>Detecting your operating system...</span>
          <span class="dl-version-tag" data-release-version-tag>Latest</span>
        </div>
        <h2 class="dl-spotlight-heading" data-spotlight-heading>Nacho Desktop</h2>
        <p class="dl-spotlight-meta" data-spotlight-meta>
          Checking GitHub Releases for the latest binary matching your platform...
        </p>
      </div>
      <div class="dl-spotlight-actions">
        <a class="btn btn-primary btn-lg dl-main-btn" data-primary-download href="${RELEASES_URL}">
          <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" x2="12" y1="15" y2="3"/></svg>
          <span data-primary-download-label>Download Latest Release</span>
        </a>
        <div class="dl-sub-links">
          <a data-release-notes-link href="${RELEASES_URL}" target="_blank" rel="noopener noreferrer">Release notes on GitHub &rarr;</a>
        </div>
      </div>
    </div>

    <div class="dl-notice" data-dl-notice hidden>
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="12" x2="12" y1="8" y2="12"/><line x1="12" x2="12.01" y1="16" y2="16"/></svg>
      <span data-dl-notice-text></span>
    </div>
  </div>
</section>

<section class="section dl-platforms-section">
  <div class="container">
    <div class="section-head section-head-left">
      <h2>All Platforms</h2>
      <p>Choose your operating system and architecture. Links resolve live from <code>api.github.com/repos/OlaHulleberg/nacho/releases</code> directly in your browser.</p>
    </div>

    <div class="platform-grid" data-platform-grid>
      <article class="platform-card" data-platform-card="macos">
        <div class="platform-head">
          <div class="platform-icon">
            <svg width="22" height="22" viewBox="0 0 24 24" fill="currentColor"><path d="M18.71 19.5c-.83 1.24-1.71 2.45-3.05 2.47-1.34.03-1.77-.79-3.29-.79-1.53 0-2 .77-3.27.82-1.31.05-2.3-1.32-3.14-2.53C4.25 17 2.94 12.45 4.7 9.39c.87-1.52 2.43-2.48 4.12-2.51 1.28-.02 2.5.87 3.29.87.78 0 2.26-1.07 3.81-.91.65.03 2.47.26 3.64 1.98-.09.06-2.17 1.28-2.15 3.81.03 3.02 2.65 4.03 2.68 4.04-.03.07-.42 1.44-1.38 2.83ZM13 3.5c.73-.83 1.94-1.46 2.94-1.5.13 1.17-.34 2.35-1.04 3.19-.69.85-1.83 1.51-2.95 1.42-.15-1.15.41-2.35 1.05-3.11Z"/></svg>
          </div>
          <div>
            <h3>macOS</h3>
            <p class="platform-req">macOS 13 Ventura or later</p>
          </div>
        </div>
        <div class="platform-downloads" data-platform-links="macos">
          <a class="dl-row" data-asset-slot="macos-arm64" href="${RELEASES_URL}">
            <div>
              <strong>Apple Silicon (arm64)</strong>
              <span data-asset-meta="macos-arm64">.dmg &middot; M1 / M2 / M3 / M4</span>
            </div>
            <span class="dl-row-action">Download</span>
          </a>
          <a class="dl-row" data-asset-slot="macos-x64" href="${RELEASES_URL}">
            <div>
              <strong>Intel (x86_64)</strong>
              <span data-asset-meta="macos-x64">.dmg &middot; Intel Macs</span>
            </div>
            <span class="dl-row-action">Download</span>
          </a>
        </div>
      </article>

      <article class="platform-card" data-platform-card="linux">
        <div class="platform-head">
          <div class="platform-icon">
            <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5"/><line x1="12" x2="20" y1="19" y2="19"/></svg>
          </div>
          <div>
            <h3>Linux</h3>
            <p class="platform-req">Wayland &amp; X11 &middot; Vulkan / OpenGL</p>
          </div>
        </div>
        <div class="platform-downloads" data-platform-links="linux">
          <a class="dl-row" data-asset-slot="linux-x64-appimage" href="${RELEASES_URL}">
            <div>
              <strong>Linux x86_64 (AppImage / tar.gz)</strong>
              <span data-asset-meta="linux-x64-appimage">Portable universal binary</span>
            </div>
            <span class="dl-row-action">Download</span>
          </a>
          <a class="dl-row" data-asset-slot="linux-x64-deb" href="${RELEASES_URL}">
            <div>
              <strong>Debian / Ubuntu (.deb)</strong>
              <span data-asset-meta="linux-x64-deb">x86_64 package</span>
            </div>
            <span class="dl-row-action">Download</span>
          </a>
          <a class="dl-row" data-asset-slot="linux-arm64" href="${RELEASES_URL}">
            <div>
              <strong>Linux ARM64</strong>
              <span data-asset-meta="linux-arm64">aarch64 binary</span>
            </div>
            <span class="dl-row-action">Download</span>
          </a>
        </div>
      </article>

      <article class="platform-card" data-platform-card="windows">
        <div class="platform-head">
          <div class="platform-icon">
            <svg width="20" height="20" viewBox="0 0 24 24" fill="currentColor"><path d="M3 5.55 10.35 4.5v7.1H3V5.55Zm0 12.9 7.35 1.05v-7.05H3v6Zm8.25 1.17L21 21v-8.55h-9.75v7.17Zm0-15.24v7.22H21V3l-9.75 1.38Z"/></svg>
          </div>
          <div>
            <h3>Windows</h3>
            <p class="platform-req">Windows 10 / 11 (64-bit)</p>
          </div>
        </div>
        <div class="platform-downloads" data-platform-links="windows">
          <a class="dl-row" data-asset-slot="windows-x64" href="${RELEASES_URL}">
            <div>
              <strong>Windows x64 Installer</strong>
              <span data-asset-meta="windows-x64">.msi / .exe</span>
            </div>
            <span class="dl-row-action">Download</span>
          </a>
          <a class="dl-row" data-asset-slot="windows-x64-zip" href="${RELEASES_URL}">
            <div>
              <strong>Windows x64 Portable</strong>
              <span data-asset-meta="windows-x64-zip">.zip archive</span>
            </div>
            <span class="dl-row-action">Download</span>
          </a>
        </div>
      </article>
    </div>

    <div class="all-assets-box" data-extra-assets-box hidden>
      <div class="all-assets-head">
        <h3>All Release Assets (<span data-extra-assets-tag></span>)</h3>
        <a data-release-notes-link href="${RELEASES_URL}" target="_blank" rel="noopener noreferrer">View on GitHub &rarr;</a>
      </div>
      <div class="all-assets-list" data-extra-assets-list></div>
    </div>
  </div>
</section>

<section class="section">
  <div class="container">
    <div class="two-col">
      <div class="info-card">
        <h3>Build from Source</h3>
        <p>Nacho is 100% Rust with a self-contained workspace. Requires Rust stable and the <code>wasm32-wasip2</code> target.</p>
        <div class="code-block">
          <div class="code-header">
            <span class="code-lang">bash</span>
            <button class="copy-btn" type="button" data-copy-code>
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
              <span>Copy</span>
            </button>
          </div>
          <pre><code>git clone ${REPO_URL}.git
cd nacho
rustup target add wasm32-wasip2
cargo build --manifest-path crates/nacho-gpui/Cargo.toml --release</code></pre>
        </div>
      </div>

      <div class="info-card">
        <h3>Safe Mode &amp; Headless CLI</h3>
        <p>Experiment freely with live UI and WASM plugins. If a custom plugin ever misbehaves, boot in safe mode to bypass third-party plugins cleanly.</p>
        <div class="code-block">
          <div class="code-header">
            <span class="code-lang">bash</span>
            <button class="copy-btn" type="button" data-copy-code>
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
              <span>Copy</span>
            </button>
          </div>
          <pre><code># Recovery boot (ignores third-party WASM &amp; disabled state)
nacho-gpui --safe-mode

# Headless ACP or HTTP/SSE + WebSocket server
nacho-host-local serve --port 7420 --db ./nacho.sqlite</code></pre>
        </div>
      </div>
    </div>
  </div>
</section>
`;
}
