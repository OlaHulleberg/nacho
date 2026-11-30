import { DOC_NAV, REPO_URL } from "../layout.mjs";
import { escapeHtml } from "../markdown.mjs";

function renderSidebar(activeSlug) {
  const items = DOC_NAV.map((item) => {
    const cls = item.slug === activeSlug ? "docs-nav-item is-active" : "docs-nav-item";
    return `<a class="${cls}" href="${item.href}">
      <span>${escapeHtml(item.short)}</span>
      <span class="docs-nav-badge">${escapeHtml(item.badge)}</span>
    </a>`;
  }).join("");

  return `
  <aside class="docs-sidebar" aria-label="Documentation navigation">
    <div class="docs-sidebar-sticky">
      <div class="docs-sidebar-group">
        <div class="docs-sidebar-title">Documentation</div>
        ${items}
      </div>
      <div class="docs-sidebar-group">
        <div class="docs-sidebar-title">For AI Agents</div>
        <a class="docs-nav-item" href="/llms.txt"><span>llms.txt</span><span class="docs-nav-badge">raw</span></a>
        <a class="docs-nav-item" href="/docs/plugins.md"><span>plugins.md</span><span class="docs-nav-badge">md</span></a>
        <a class="docs-nav-item" href="/docs/ui-guide.md"><span>ui-guide.md</span><span class="docs-nav-badge">md</span></a>
        <a class="docs-nav-item" href="/docs/architecture.md"><span>architecture.md</span><span class="docs-nav-badge">md</span></a>
        <a class="docs-nav-item" href="/docs/primitives.md"><span>primitives.md</span><span class="docs-nav-badge">md</span></a>
      </div>
    </div>
  </aside>`;
}

export function renderDocsIndex() {
  const cards = DOC_NAV.filter((d) => d.slug).map((d) => `
    <a class="doc-index-card" href="${d.href}">
      <div class="doc-index-top">
        <span class="docs-nav-badge">${escapeHtml(d.badge)}</span>
        <span class="doc-index-arrow">&rarr;</span>
      </div>
      <h3>${escapeHtml(d.title)}</h3>
      <p>${escapeHtml(d.description)}</p>
    </a>
  `).join("");

  return `
  <div class="docs-shell">
    ${renderSidebar("")}
    <div class="docs-main docs-overview-main">
      <div class="docs-content">
        <span class="section-kicker">Documentation</span>
        <h1>Nacho Docs</h1>
        <p class="docs-lead">
          How the Cordis microkernel works, how to write and hot-swap WASM plugins, and how to edit the GPUI interface live.
        </p>

        <div class="doc-index-grid">
          ${cards}
        </div>

        <div class="agent-docs-callout">
          <div>
            <h3>Raw Markdown for Agents</h3>
            <p>
              Every guide is also served as plain Markdown so Nacho (via <code>nacho_docs</code>) or other coding agents can read it directly.
            </p>
          </div>
          <div class="agent-docs-links">
            <a class="btn btn-secondary btn-sm" href="/llms.txt">/llms.txt</a>
            <a class="btn btn-ghost btn-sm" href="/docs/plugins.md">/docs/plugins.md</a>
            <a class="btn btn-ghost btn-sm" href="/docs/ui-guide.md">/docs/ui-guide.md</a>
          </div>
        </div>
      </div>
    </div>
  </div>`;
}

export function renderDocPage({ item, html, toc, prev, next }) {
  const tocItems = toc
    .map((entry) => {
      const cls = entry.level === 3 ? "toc-link toc-l3" : "toc-link";
      return `<a class="${cls}" href="#${escapeHtml(entry.id)}" data-toc-link="${escapeHtml(entry.id)}">${escapeHtml(entry.text)}</a>`;
    })
    .join("");

  const pagerPrev = prev
    ? `<a class="pager-card" href="${prev.href}"><span class="pager-dir">&larr; Previous</span><strong>${escapeHtml(prev.title)}</strong></a>`
    : `<div></div>`;
  const pagerNext = next
    ? `<a class="pager-card pager-next" href="${next.href}"><span class="pager-dir">Next &rarr;</span><strong>${escapeHtml(next.title)}</strong></a>`
    : `<div></div>`;

  return `
  <div class="docs-shell">
    ${renderSidebar(item.slug)}
    <article class="docs-main">
      <div class="docs-meta-bar">
        <span class="docs-breadcrumb"><a href="/docs/">Docs</a> / ${escapeHtml(item.short)}</span>
        <div class="docs-meta-actions">
          <a class="meta-action" href="${item.raw}" target="_blank" rel="noopener noreferrer">Raw Markdown</a>
          <a class="meta-action" href="${REPO_URL}/blob/main/${item.source}" target="_blank" rel="noopener noreferrer">Edit on GitHub</a>
        </div>
      </div>
      <div class="docs-content prose">
        ${html}
      </div>
      <nav class="docs-pager" aria-label="Pagination">
        ${pagerPrev}
        ${pagerNext}
      </nav>
    </article>
    <aside class="docs-toc" aria-label="On this page">
      <div class="docs-toc-sticky">
        <div class="docs-sidebar-title">On this page</div>
        <nav class="toc-nav">
          ${tocItems || '<span class="toc-empty">Overview</span>'}
        </nav>
      </div>
    </aside>
  </div>`;
}

export function renderNotFoundPage() {
  return `
  <section class="hero not-found">
    <div class="container hero-inner">
      <img src="/assets/nacho-logo.png" alt="Nacho" width="76" height="76" />
      <h1 class="hero-title" style="margin-top:16px">404 &mdash; Braincell Not Found</h1>
      <p class="hero-subtitle">That page doesn't exist yet. Head back to Nacho's home, downloads, or documentation.</p>
      <div class="hero-actions">
        <a class="btn btn-primary btn-lg" href="/">Go Home</a>
        <a class="btn btn-secondary btn-lg" href="/download/">Download</a>
        <a class="btn btn-ghost btn-lg" href="/docs/">Read Docs</a>
      </div>
    </div>
  </section>`;
}
