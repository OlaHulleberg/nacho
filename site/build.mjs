import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { renderMarkdown } from "./src/markdown.mjs";
import { DOC_NAV } from "./src/links.mjs";
import { renderPage } from "./src/layout.mjs";
import { renderHomePage } from "./src/pages/home.mjs";
import { renderDownloadPage } from "./src/pages/download.mjs";
import { renderDocPage, renderDocsIndex, renderNotFoundPage } from "./src/pages/docs.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const distDir = path.join(__dirname, "dist");

function writeOut(relPath, content) {
  const full = path.join(distDir, relPath);
  fs.mkdirSync(path.dirname(full), { recursive: true });
  fs.writeFileSync(full, content, "utf8");
}

function copyFile(src, destRel) {
  const full = path.join(distDir, destRel);
  fs.mkdirSync(path.dirname(full), { recursive: true });
  fs.copyFileSync(src, full);
}

fs.rmSync(distDir, { recursive: true, force: true });
fs.mkdirSync(distDir, { recursive: true });

for (const file of ["styles.css", "home.css", "docs.css", "download.css", "app.js"]) {
  copyFile(path.join(__dirname, "public", file), file);
}
for (const file of ["cloud-nap.webp", "docs.webp", "download.webp", "lost.webp"]) {
  copyFile(path.join(__dirname, "public", file), `assets/${file}`);
}
copyFile(path.join(repoRoot, "assets", "nacho-logo.png"), "assets/nacho-logo.png");
copyFile(path.join(repoRoot, "assets", "nacho-spinner.webp"), "assets/nacho-spinner.webp");
copyFile(path.join(repoRoot, "docs", "screenshots", "workspace.webp"), "assets/workspace.webp");

writeOut(
  "index.html",
  renderPage({
    title: "Nacho",
    description: "Nacho is a 100% cloud-native AI coding workspace. Compute scales to zero when idle, and you can swap models, tools and UI panels without restarting.",
    activeNav: "home",
    bodyClass: "home",
    canonicalPath: "/",
    content: renderHomePage(),
  })
);

writeOut(
  "download/index.html",
  renderPage({
    title: "Download",
    description: "Download Nacho for macOS, Linux, Windows, and Android from GitHub Releases.",
    activeNav: "download",
    bodyClass: "download",
    canonicalPath: "/download/",
    content: renderDownloadPage(),
  })
);

writeOut(
  "docs/index.html",
  renderPage({
    title: "Documentation",
    description:
      "Documentation for Nacho: Cordis microkernel architecture, wasm32-wasip2 plugin authoring, and live UI editing.",
    activeNav: "docs",
    bodyClass: "docs",
    canonicalPath: "/docs/",
    content: renderDocsIndex(),
  })
);

const docItems = DOC_NAV.filter((item) => item.slug);
const searchIndex = [
  {
    doc: "Product",
    heading: "Download Nacho (macOS, Linux, Windows, Android)",
    href: "/download/",
    text: "Direct GitHub Releases download for macOS Apple Silicon & Intel (.dmg), Linux (.AppImage, .deb, .flatpak), Windows x64 (.exe), and Android 8.0+ (signed arm64-v8a APK, SHA-256 checksum, cloud threads only). Signed desktop auto-updates and build from source.",
  },
];

const llmsLines = [
  "# Nacho",
  "",
  "> Nacho is a cloud-native AI coding workspace with on-demand compute that scales to zero when idle and hot-swappable WASM plugins.",
  "",
  "## Documentation (Raw Markdown)",
];

for (let idx = 0; idx < docItems.length; idx++) {
  const item = docItems[idx];
  const rawMd = fs.readFileSync(path.join(repoRoot, item.source), "utf8");
  const parsed = renderMarkdown(rawMd, { separateTitle: true });

  writeOut(item.raw.replace(/^\//, ""), rawMd);
  llmsLines.push(`- [${item.title}](https://nachobot.dev${item.raw}): ${item.description}`);

  const prev = idx > 0 ? docItems[idx - 1] : DOC_NAV[0];
  const next = idx + 1 < docItems.length ? docItems[idx + 1] : null;

  writeOut(
    `docs/${item.slug}/index.html`,
    renderPage({
      title: item.title,
      description: item.description,
      activeNav: ["plugins", "ui-guide"].includes(item.slug) ? item.slug : "docs",
      bodyClass: "docs",
      canonicalPath: item.href,
      content: renderDocPage({
        item,
        titleId: parsed.titleId,
        html: parsed.html,
        toc: parsed.toc,
        prev,
        next,
      }),
    })
  );

  searchIndex.push({
    doc: item.short,
    heading: item.title,
    href: item.href,
    text: item.description,
  });
  for (const sec of parsed.sections) {
    if (!sec.heading) continue;
    searchIndex.push({
      doc: item.short,
      heading: sec.heading,
      href: `${item.href}#${sec.id}`,
      text: sec.text,
    });
  }
}

writeOut("search-index.json", JSON.stringify(searchIndex, null, 2));
writeOut("llms.txt", `${llmsLines.join("\n")}\n`);
writeOut(
  "404.html",
  renderPage({
    title: "Page Not Found",
    activeNav: "",
    canonicalPath: "/404.html",
    content: renderNotFoundPage(),
  })
);
writeOut(
  "robots.txt",
  `User-agent: *\nAllow: /\nSitemap: https://getnacho.app/sitemap.xml\n`
);
writeOut(
  "sitemap.xml",
  `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
  <url><loc>https://getnacho.app/</loc></url>
  <url><loc>https://getnacho.app/download/</loc></url>
  <url><loc>https://getnacho.app/docs/</loc></url>
  <url><loc>https://getnacho.app/docs/plugins/</loc></url>
  <url><loc>https://getnacho.app/docs/ui-guide/</loc></url>
  <url><loc>https://getnacho.app/docs/architecture/</loc></url>
  <url><loc>https://getnacho.app/docs/primitives/</loc></url>
</urlset>
`
);

console.log(`Built Nacho site into ${distDir} (${searchIndex.length} search entries)`);
