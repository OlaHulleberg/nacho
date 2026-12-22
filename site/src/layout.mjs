import { escapeHtml } from "./markdown.mjs";

export const REPO = "OlaHulleberg/nacho";
export const REPO_URL = `https://github.com/${REPO}`;
export const RELEASES_URL = `${REPO_URL}/releases`;

export const GITHUB_ICON = `<svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor"><path d="M12 .5C5.65.5.5 5.65.5 12c0 5.09 3.3 9.4 7.88 10.92.58.1.79-.25.79-.56v-2.16c-3.2.7-3.88-1.36-3.88-1.36-.52-1.34-1.28-1.7-1.28-1.7-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.77 2.7 1.26 3.36.96.1-.75.4-1.26.73-1.55-2.55-.29-5.24-1.28-5.24-5.68 0-1.26.45-2.28 1.19-3.09-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.18 1.18a11.05 11.05 0 0 1 5.79 0c2.2-1.49 3.17-1.18 3.17-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.83 1.19 3.09 0 4.41-2.69 5.39-5.26 5.67.42.36.79 1.07.79 2.15v3.19c0 .31.21.67.8.56A11.51 11.51 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5Z"/></svg>`;

export const DOC_NAV = [
  {
    slug: "",
    href: "/docs/",
    title: "Documentation",
    short: "Overview",
    description: "Start here: how Nacho works, where to build plugins, and how to live-edit the UI.",
    badge: "Start",
  },
  {
    slug: "plugins",
    href: "/docs/plugins/",
    raw: "/docs/plugins.md",
    source: "docs/PLUGINS.md",
    title: "Plugin Authoring & Devtools",
    short: "Plugins & WASM",
    description: "Write, compile, and hot-swap wasm32-wasip2 plugins with Cordis reactive DI.",
    badge: "Guide",
  },
  {
    slug: "ui-guide",
    href: "/docs/ui-guide/",
    raw: "/docs/ui-guide.md",
    source: "docs/UI_GUIDE.md",
    title: "Live UI Editing & Surfaces",
    short: "UI & Themes",
    description: "Theme patches, additive UI slots, declarative nodes, icons, and live recipes.",
    badge: "UI",
  },
  {
    slug: "architecture",
    href: "/docs/architecture/",
    raw: "/docs/architecture.md",
    source: "docs/ARCHITECTURE.md",
    title: "System Architecture",
    short: "Architecture",
    description: "Pure Cordis microkernel, WIT contracts, durable agent loop, and remote hosts.",
    badge: "Deep Dive",
  },
  {
    slug: "primitives",
    href: "/docs/primitives/",
    raw: "/docs/primitives.md",
    source: "docs/PLATFORM_PRIMITIVES.md",
    title: "Platform Primitives RFC",
    short: "Primitives RFC",
    description: "Direction & spec for timers, keybindings, virtual scroll, images, overlays, and drag-and-drop.",
    badge: "RFC",
  },
];

export function renderPage({
  title,
  description,
  activeNav = "home",
  canonicalPath = "/",
  bodyClass = "",
  content,
}) {
  const fullTitle = title === "Nacho" ? "Nacho — Cloud-Native AI Coding Workspace" : `${title} — Nacho`;
  const desc = description || "Native Rust AI coding workspace with a GPUI desktop app and hot-swappable WASM plugins.";

  const isHome = activeNav === "home";
  const homeLinks = '<a class="nav-link" href="#how-it-works">How it works</a><a class="nav-link" href="#workspace">Workspace</a>';
  const navLink = (key, href, label) => {
    const cls = activeNav === key ? "nav-link is-active" : "nav-link";
    return `<a class="${cls}" href="${href}">${label}</a>`;
  };

  return `<!DOCTYPE html>
<html lang="en" data-theme="dark">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>${escapeHtml(fullTitle)}</title>
  <meta name="description" content="${escapeHtml(desc)}" />
  <meta property="og:title" content="${escapeHtml(fullTitle)}" />
  <meta property="og:description" content="${escapeHtml(desc)}" />
  <meta property="og:type" content="website" />
  <meta property="og:image" content="/assets/workspace.webp" />
  <meta name="twitter:card" content="summary_large_image" />
  <meta name="twitter:title" content="${escapeHtml(fullTitle)}" />
  <meta name="twitter:description" content="${escapeHtml(desc)}" />
  <meta name="twitter:image" content="/assets/workspace.webp" />
  <meta name="theme-color" content="#09090B" />
  <link rel="icon" type="image/png" href="/assets/nacho-logo.png" />
  <link rel="apple-touch-icon" href="/assets/nacho-logo.png" />
  <link rel="canonical" href="https://getnacho.app${canonicalPath}" />
  <link rel="preconnect" href="https://fonts.googleapis.com" />
  <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin />
  <link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700;800&family=JetBrains+Mono:wght@400;500;600&display=swap" rel="stylesheet" />
  <link rel="stylesheet" href="/styles.css" />
  ${isHome ? '<link rel="stylesheet" href="/home.css" />' : ""}
  <script>
    (function () {
      try {
        var saved = localStorage.getItem("nacho-site-theme");
        if (saved === "light" || saved === "dark") {
          document.documentElement.setAttribute("data-theme", saved);
        }
      } catch (_) {}
    })();
  </script>
</head>
<body class="${escapeHtml(bodyClass)}" data-repo="${REPO}">
  <div class="bg-noise" aria-hidden="true"></div>
  <header class="site-header">
    <div class="header-inner">
      <div class="header-left">
        <a class="brand" href="/">
          <img class="brand-logo" src="/assets/nacho-logo.png" alt="" width="28" height="28" />
          <span class="brand-name">Nacho</span>
          ${isHome ? "" : '<span class="brand-pill" data-release-badge>Rust · GPUI</span>'}
        </a>
        <nav class="main-nav" aria-label="Primary">
          ${isHome ? homeLinks : navLink("home", "/", "Overview") + navLink("download", "/download/", "Download")}
          ${navLink("docs", "/docs/", "Docs")}
          ${navLink("plugins", "/docs/plugins/", "Plugins")}
          ${navLink("ui-guide", "/docs/ui-guide/", "Live UI")}
        </nav>
      </div>
      <div class="header-right">
        <button class="search-trigger" type="button" data-open-search aria-label="Search docs... ⌘K" aria-keyshortcuts="Meta+k Control+k">
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>
          <span class="search-placeholder">Search docs...</span>
          <kbd aria-hidden="true">⌘K</kbd>
        </button>
        ${isHome ? "" : `<a class="icon-btn" href="${REPO_URL}" target="_blank" rel="noopener noreferrer" aria-label="GitHub repository">${GITHUB_ICON}</a>`}
        <button class="icon-btn" type="button" data-toggle-theme aria-label="Toggle color theme">
          <svg class="icon-sun" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>
          <svg class="icon-moon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>
        </button>
        <a class="btn btn-primary btn-sm header-dl" href="/download/">Download</a>
        <button class="icon-btn mobile-menu-btn" type="button" data-toggle-mobile-nav aria-label="Open menu" aria-expanded="false">
          <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 7h16"/><path d="M4 12h16"/><path d="M4 17h16"/></svg>
        </button>
      </div>
    </div>
    <div class="mobile-nav" data-mobile-nav hidden>
      ${isHome ? homeLinks : '<a href="/">Overview</a>'}
      <a href="/download/">Download</a>
      <a href="/docs/">Documentation</a>
      <a href="/docs/plugins/">Plugins &amp; WASM</a>
      <a href="/docs/ui-guide/">Live UI Guide</a>
      <a href="/docs/architecture/">Architecture</a>
      <a href="${REPO_URL}" target="_blank" rel="noopener noreferrer">GitHub</a>
    </div>
  </header>

  <main>
    ${content}
  </main>

  <footer class="site-footer">
    <div class="footer-inner">
      <div class="footer-brand">
        <div class="footer-brand-row">
          <img src="/assets/nacho-logo.png" alt="" width="26" height="26" />
          <strong>Nacho</strong>
        </div>
        <p class="footer-tagline">A cloud-native AI coding workspace with on-demand compute and hot-swappable plugins.</p>
        <p class="footer-sub">Powered by one shared orange cat braincell.</p>
      </div>
      <div class="footer-cols">
        <div class="footer-col">
          <h3>Product</h3>
          <a href="/download/">Download</a>
          <a href="${RELEASES_URL}" target="_blank" rel="noopener noreferrer">GitHub Releases</a>
          <a href="/#live-ui">Live UI Studio</a>
          <a href="/#quickstart">Quick Start</a>
        </div>
        <div class="footer-col">
          <h3>Documentation</h3>
          <a href="/docs/">Overview</a>
          <a href="/docs/plugins/">Plugins &amp; WASM</a>
          <a href="/docs/ui-guide/">Live UI &amp; Themes</a>
          <a href="/docs/architecture/">Architecture</a>
        </div>
        <div class="footer-col">
          <h3>Agents &amp; Links</h3>
          <a href="/llms.txt">llms.txt</a>
          <a href="/docs/plugins.md">plugins.md (raw)</a>
          <a href="/docs/ui-guide.md">ui-guide.md (raw)</a>
          <a href="${REPO_URL}" target="_blank" rel="noopener noreferrer">GitHub</a>
        </div>
      </div>
    </div>
    <div class="footer-bottom">
      <span>getnacho.app &middot; nachobot.dev</span>
      <span>Built in Rust &middot; MIT</span>
    </div>
  </footer>

  <div class="search-modal" data-search-modal hidden role="dialog" aria-modal="true" aria-label="Search documentation">
    <div class="search-backdrop" data-close-search></div>
    <div class="search-panel">
      <div class="search-input-wrap">
        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>
        <input type="search" data-search-input placeholder="Search docs, plugins, UI slots, theme tokens..." autocomplete="off" />
        <button class="search-esc" type="button" data-close-search>ESC</button>
      </div>
      <div class="search-results" data-search-results></div>
    </div>
  </div>

  <script src="/app.js" defer></script>
</body>
</html>`;
}
