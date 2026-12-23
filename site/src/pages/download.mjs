import { RELEASES_URL, REPO_URL } from "../links.mjs";

const downloadIcon = `<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>`;

const platforms = [
  {
    key: "macos",
    name: "macOS",
    requirement: "macOS 13 or later",
    icon: `<svg width="22" height="22" viewBox="0 0 24 24" fill="currentColor"><path d="M18.71 19.5c-.83 1.24-1.71 2.45-3.05 2.47-1.34.03-1.77-.79-3.29-.79-1.53 0-2 .77-3.27.82-1.31.05-2.3-1.32-3.14-2.53C4.25 17 2.94 12.45 4.7 9.39c.87-1.52 2.43-2.48 4.12-2.51 1.28-.02 2.5.87 3.29.87.78 0 2.26-1.07 3.81-.91.65.03 2.47.26 3.64 1.98-.09.06-2.17 1.28-2.15 3.81.03 3.02 2.65 4.03 2.68 4.04-.03.07-.42 1.44-1.38 2.83ZM13 3.5c.73-.83 1.94-1.46 2.94-1.5.13 1.17-.34 2.35-1.04 3.19-.69.85-1.83 1.51-2.95 1.42-.15-1.15.41-2.35 1.05-3.11Z"/></svg>`,
    files: [
      ["macos-arm64", "Apple Silicon", "DMG"],
      ["macos-x64", "Intel", "DMG"],
    ],
  },
  {
    key: "windows",
    name: "Windows",
    requirement: "Windows 10 or 11",
    icon: `<svg width="20" height="20" viewBox="0 0 24 24" fill="currentColor"><path d="M3 5.55 10.35 4.5v7.1H3V5.55Zm0 12.9 7.35 1.05v-7.05H3v6Zm8.25 1.17L21 21v-8.55h-9.75v7.17Zm0-15.24v7.22H21V3l-9.75 1.38Z"/></svg>`,
    files: [["windows-x64", "64-bit installer", "EXE"]],
  },
  {
    key: "linux",
    name: "Linux",
    requirement: "Wayland &amp; X11",
    icon: `<svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5"/><line x1="12" x2="20" y1="19" y2="19"/></svg>`,
    files: [
      ["linux-x64-appimage", "AppImage", "x86_64"],
      ["linux-arm64", "AppImage", "ARM64"],
      ["linux-x64-deb", ".deb", "x86_64"],
      ["linux-arm64-deb", ".deb", "ARM64", true],
      ["linux-x64-flatpak", "Flatpak", "x86_64", true],
    ],
  },
];

function renderPlatform({ key, name, requirement, icon, files }) {
  return `
    <article class="platform-card" data-platform-card="${key}">
      <div class="platform-head">
        <span aria-hidden="true">${icon}</span>
        <div>
          <h3>${name}</h3>
          <p>${requirement}</p>
        </div>
      </div>
      <div class="platform-files">
        ${files.map(([slot, title, type, optional]) => `
        <a class="dl-row" data-asset-slot="${slot}" href="${RELEASES_URL}"${optional ? " hidden" : ""}>
          <strong>${title}</strong>
          <span>${type}</span>
          <span class="dl-action">Releases ↗</span>
        </a>`).join("")}
      </div>
    </article>`;
}

export function renderDownloadPage() {
  return `
<section class="sky sky-short">
  <img class="sky-art" src="/assets/download.webp" alt="Nacho catching a star from a delivery box in the clouds" width="2172" height="724" fetchpriority="high" />
  <div class="container">
    <div>
      <div class="eyebrow">
        <svg width="20" height="20" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M7 0h2v7h2V5h2v2h-2v2H9v2H7V9H5V7H3V5h2v2h2zM1 10h2v3h10v-3h2v5H1z"/></svg>
        <span data-release-version-tag>Native apps</span>
      </div>
      <h1>Download <span>Nacho.</span></h1>
      <p>Run agents locally or in the cloud on macOS, Windows, and Linux. Pick up your cloud threads on Android.</p>
      <div class="hero-actions">
        <a class="btn btn-primary btn-lg" data-primary-download href="#platforms">
          ${downloadIcon} <span data-primary-download-label>Choose a platform</span>
        </a>
        <a class="btn btn-secondary btn-lg" data-release-notes-link href="${RELEASES_URL}">Release notes ↗</a>
      </div>
      <div class="download-meta" aria-live="polite" data-release-meta-text></div>
    </div>
  </div>
</section>
<section class="container platforms" id="platforms">
  <div class="platforms-title">
    <h2>All platforms</h2>
    <a href="${RELEASES_URL}">GitHub Releases ↗</a>
  </div>
  <div class="platform-grid">
    ${platforms.map(renderPlatform).join("")}
    <article class="platform-card" id="android" data-platform-card="android">
      <div class="platform-head">
        <span aria-hidden="true"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><rect x="5" y="2" width="14" height="20" rx="3"/><path d="M11 18h2"/></svg></span>
        <div>
          <h3>Android</h3>
          <p>Android 8.0+</p>
        </div>
      </div>
      <p class="platform-note">Built with Rust and GPUI for <span>arm64-v8a</span>. Cloud threads only. No local execution.</p>
      <div class="platform-files">
        <span data-android-status role="status">APK unavailable</span>
        <a class="dl-row" data-android-apk hidden><strong>Signed APK</strong><span>ARM64</span>${downloadIcon}</a>
        <a class="dl-row" data-android-checksum hidden><strong>SHA-256</strong><span>Checksum</span>${downloadIcon}</a>
      </div>
    </article>
  </div>
  <details class="all-files" data-extra-assets-box hidden>
    <summary>All desktop release files <span data-extra-assets-tag></span></summary>
    <div class="all-assets-list" data-extra-assets-list></div>
    <template data-asset-template>
      <a class="dl-row">
        <strong></strong><span></span>${downloadIcon}
      </a>
    </template>
  </details>
</section>

<section class="container source">
  <div class="source-grid">
    <div class="info-card">
      <h2>Build from source</h2>
      <p>Requires Rust stable and the <code>wasm32-wasip2</code> target.</p>
      <div class="code-block">
        <div class="code-header">
          <span class="code-lang">bash</span>
          <button class="copy-btn" type="button" data-copy-code>
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
            <span>Copy</span>
          </button>
        </div>
        <pre tabindex="0"><code>git clone ${REPO_URL}.git
cd nacho
rustup target add wasm32-wasip2
cargo build --manifest-path crates/nacho-gpui/Cargo.toml --release</code></pre>
      </div>
    </div>

    <div class="info-card">
      <h2>Safe mode &amp; CLI</h2>
      <p>If a custom plugin breaks startup, boot in safe mode to skip third-party plugins and persisted disable states.</p>
      <div class="code-block">
        <div class="code-header">
          <span class="code-lang">bash</span>
          <button class="copy-btn" type="button" data-copy-code>
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
            <span>Copy</span>
          </button>
        </div>
        <pre tabindex="0"><code># Skip third-party WASM plugins &amp; disabled state
nacho-gpui --safe-mode

# Run headless HTTP/SSE + WebSocket server
nacho-host-local serve --port 7420 --db ./nacho.sqlite</code></pre>
      </div>
    </div>
  </div>
</section>
`;
}
