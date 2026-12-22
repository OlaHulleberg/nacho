import { DOC_NAV, REPO_URL } from "../links.mjs";
import { escapeHtml } from "../markdown.mjs";

const guides = DOC_NAV.filter((item) => item.slug);

const icons = {
  "": `<path d="M1 3h5v1h2v1h1V4h2V3h5v10h-5v1H9v1H7v-1H5v-1H0V3z" fill="#8060bd"/>
    <path d="M1 2h4v1h2v1h1v9H6v-1H4v-1H1zM15 2h-4v1H9v10h1v-1h2v-1h3z" fill="#d2bdff"/>`,
  plugins: `<path d="M2 5h4V2h1V1h3v1h1v3h3v4h-3v2h3v4H2v-4h3V9H2z" fill="#398a89"/>
    <path d="M2 4h4V2h1V1h3v1h1v2h3v3h-3v1h-1v2h1v1h3v2H2v-3h3V9h1V7H5V6H2z" fill="#78dbc3"/>
    <path d="M7 2h2v1H7zM3 5h3v1H3z" fill="#d7fff1"/>`,
  "ui-guide": `<path d="M1 3h14v11H1z" fill="#7857bd"/>
    <path d="M1 2h14v10H1z" fill="#c6a9ff"/>
    <path d="M2 5h12v6H2z" fill="#42316f"/>
    <path d="M3 6h3v4H3zM7 6h6v1H7zM7 8h4v1H7z" fill="#a08ae8"/>
    <path d="M2 3h1v1H2zm2 0h1v1H4zm2 0h1v1H6z" fill="white"/>`,
  architecture: `<path d="M1 4h2V3h3V2h4v1h3v1h2v2h-2v1h-3v1H6V7H3V6H1z" fill="#ffc585"/>
    <path d="M1 7h2v1h3v1h4V8h3V7h2v2h-2v1h-3v1H6v-1H3V9H1z" fill="#ff9952"/>
    <path d="M1 10h2v1h3v1h4v-1h3v-1h2v2h-2v1h-3v1H6v-1H3v-1H1z" fill="#d4673b"/>`,
  primitives: `<path d="M1 8h6v7H1zm8 0h6v7H9zM5 1h6v6H5z" fill="#4785ba"/>
    <path d="M1 8h6v5H1zm8 0h6v5H9zM5 1h6v5H5z" fill="#80caff"/>
    <path d="M2 9h3v1H2zm8 0h3v1h-3zM6 2h3v1H6z" fill="#d8f6ff"/>`,
};

function icon(slug) {
  return `<svg class="guide-icon" aria-hidden="true" viewBox="0 0 16 16" shape-rendering="crispEdges">${icons[slug]}</svg>`;
}

function rawLinks() {
  return `<a href="/llms.txt">llms.txt</a>${guides.map((item) =>
    `<a href="${item.raw}">${item.slug}.md</a>`
  ).join("")}`;
}

export function renderDocsIndex() {
  return `
<section class="sky sky-short">
  <img class="sky-art" src="/assets/docs.webp" alt="Nacho reading a glowing book in the clouds" width="2172" height="724" fetchpriority="high" />
  <div class="container">
    <div>
      <div class="eyebrow">${icon("")} Documentation</div>
      <h1>Nacho <span>Docs.</span></h1>
      <p>Build your first plugin, customize the workspace, or see how Nacho runs agents in the cloud.</p>
      <button class="guide-search" type="button" data-open-search>
        <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>
        Search the docs...
        <kbd>⌘K</kbd>
      </button>
    </div>
  </div>
</section>
<div class="container">
  <nav class="guides" aria-label="Documentation guides">
    ${guides.map((item) => `
    <a class="guide-card" href="${item.href}">
      ${icon(item.slug)}
      <div>
        <h2>${escapeHtml(item.title)}</h2>
        <p>${escapeHtml(item.description)}</p>
      </div>
      <span aria-hidden="true">&rarr;</span>
    </a>`).join("")}
  </nav>

  <section class="agent-docs">
    <div>
      <h2>Docs for agents</h2>
      <p>Give your agent the index or a single guide in plain Markdown.</p>
    </div>
    <div class="raw-links">${rawLinks()}</div>
  </section>
</div>`;
}

function renderSidebar(slug) {
  return `
  <nav class="reader-rail guide-nav" aria-label="Documentation">
    <details open data-reader-nav>
      <summary>Browse guides</summary>
      <div class="rail-title">Documentation</div>
      ${DOC_NAV.map((item) => `
      <a class="guide-link" href="${item.href}"${item.slug === slug ? ' aria-current="page"' : ""}>
        ${icon(item.slug)} ${escapeHtml(item.short)}
      </a>`).join("")}
      <div class="rail-title">For agents</div>
      <div class="raw-links">${rawLinks()}</div>
    </details>
  </nav>`;
}

function pager(item, next = false) {
  if (!item) return "";
  return `<a class="pager-card${next ? " pager-next" : ""}" href="${item.href}">
    <span>${next ? "Next &rarr;" : "&larr; Previous"}</span>
    <strong>${escapeHtml(item.title)}</strong>
  </a>`;
}

export function renderDocPage({ item, titleId, html, toc, prev, next }) {
  const tocItems = toc.map((entry) => `
    <a class="toc-link${entry.level === 3 ? " toc-l3" : ""}" href="#${entry.id}" data-toc-link="${entry.id}">${escapeHtml(entry.text)}</a>
  `).join("");

  return `
<header class="guide-header" id="${titleId}">
  <div class="container">
    <div class="eyebrow">${icon(item.slug)} <a href="/docs/">Docs</a> / ${item.badge}</div>
    <h1>${escapeHtml(item.title)}</h1>
    <div class="guide-actions">
      <a href="${item.raw}" target="_blank" rel="noopener noreferrer">Raw Markdown ↗</a>
      <a href="${REPO_URL}/blob/main/${item.source}" target="_blank" rel="noopener noreferrer">Edit on GitHub ↗</a>
    </div>
  </div>
</header>
<div class="docs-shell">
  ${renderSidebar(item.slug)}
  <nav class="reader-rail contents" aria-label="On this page">
    <details open data-reader-nav>
      <summary>On this page</summary>
      <div class="rail-title">On this page</div>
      ${tocItems}
    </details>
  </nav>
  <article class="docs-main">
    <div class="prose">${html}</div>
    <nav class="docs-pager" aria-label="Pagination">
      ${pager(prev)}
      ${pager(next, true)}
    </nav>
  </article>
</div>`;
}

export function renderNotFoundPage() {
  return `
<section class="sky sky-short not-found">
  <img class="sky-art" src="/assets/lost.webp" alt="Nacho chasing a ball of yarn in space" width="2172" height="724" fetchpriority="high" />
  <div class="container">
    <div>
      <div class="eyebrow">
        <svg width="20" height="20" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M7 0h2v4h1v2h2v1h4v2h-4v1h-2v2H9v4H7v-4H6v-2H4V9H0V7h4V6h2V4h1z"/></svg>
        Error 404
      </div>
      <h1>Braincell<br/><span>not found.</span></h1>
      <p>We lost the thread. This page has moved or doesn’t exist.</p>
      <div class="hero-actions">
        <a class="btn btn-primary btn-lg" href="/">&larr; Back home</a>
        <a class="btn btn-secondary btn-lg" href="/docs/">Read the docs</a>
      </div>
    </div>
  </div>
</section>`;
}
