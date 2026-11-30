export function escapeHtml(str) {
  return String(str)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

export function slugify(text) {
  return text
    .toLowerCase()
    .replace(/<[^>]+>/g, "")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/[^\w\s-]/g, "")
    .trim()
    .replace(/\s+/g, "-");
}

function highlightCode(code, lang) {
  const escaped = escapeHtml(code);
  const l = (lang || "").toLowerCase();
  if (!l || l === "text" || l === "plain") return escaped;

  const tokens = [];
  const encodeIdx = (idx) =>
    String(idx)
      .split("")
      .map((d) => String.fromCharCode(0xe010 + Number(d)))
      .join("");
  const decodeIdx = (enc) =>
    Number(
      Array.from(enc)
        .map((c) => String(c.charCodeAt(0) - 0xe010))
        .join("")
    );
  const stash = (html) => {
    const idx = tokens.length;
    tokens.push(html);
    return `\uE000${encodeIdx(idx)}\uE001`;
  };

  let s = escaped;

  if (l === "json" || l === "jsonc") {
    s = s.replace(/&quot;([^&]|&(?!quot;))*&quot;(?=\s*:)/g, (m) => stash(`<span class="hl-key">${m}</span>`));
    s = s.replace(/&quot;([^&]|&(?!quot;))*&quot;/g, (m) => stash(`<span class="hl-str">${m}</span>`));
    s = s.replace(/\b(true|false|null)\b/g, (m) => stash(`<span class="hl-kw">${m}</span>`));
    s = s.replace(/\b(-?\d+(?:\.\d+)?)\b/g, (m) => stash(`<span class="hl-num">${m}</span>`));
  } else if (l === "rust" || l === "rs" || l === "wit") {
    s = s.replace(/(\/\/[^\n]*)/g, (m) => stash(`<span class="hl-cm">${m}</span>`));
    s = s.replace(/&quot;([^&\\]|\\.|&(?!quot;))*&quot;/g, (m) => stash(`<span class="hl-str">${m}</span>`));
    s = s.replace(/\b(use|pub|fn|let|mut|const|struct|enum|impl|trait|type|mod|match|if|else|for|in|while|loop|return|async|await|where|as|ref|move|crate|self|Self|super|true|false|interface|record|world|import|export|package)\b/g, (m) => stash(`<span class="hl-kw">${m}</span>`));
    s = s.replace(/\b([A-Z][A-Za-z0-9_]*)\b/g, (m) => stash(`<span class="hl-ty">${m}</span>`));
    s = s.replace(/\b(\d+(?:_\d+)*)\b/g, (m) => stash(`<span class="hl-num">${m}</span>`));
  } else if (l === "toml") {
    s = s.replace(/(#[^\n]*)/g, (m) => stash(`<span class="hl-cm">${m}</span>`));
    s = s.replace(/&quot;([^&]|&(?!quot;))*&quot;/g, (m) => stash(`<span class="hl-str">${m}</span>`));
    s = s.replace(/^(\s*\[[^\]]+\])/gm, (m) => stash(`<span class="hl-ty">${m}</span>`));
    s = s.replace(/^(\s*[A-Za-z0-9_.-]+)(?=\s*=)/gm, (m) => stash(`<span class="hl-key">${m}</span>`));
    s = s.replace(/\b(true|false)\b/g, (m) => stash(`<span class="hl-kw">${m}</span>`));
  } else if (l === "bash" || l === "sh" || l === "shell") {
    s = s.replace(/(#[^\n]*)/g, (m) => stash(`<span class="hl-cm">${m}</span>`));
    s = s.replace(/&quot;([^&]|&(?!quot;))*&quot;/g, (m) => stash(`<span class="hl-str">${m}</span>`));
    s = s.replace(/(?<=^|\s)(--?[a-zA-Z0-9_-]+)/g, (m) => stash(`<span class="hl-key">${m}</span>`));
    s = s.replace(/\b(cargo|rustup|git|npx|wrangler|curl|cd|export|echo|mkdir|bash|nacho-gpui|nacho-host-local)\b/g, (m) => stash(`<span class="hl-kw">${m}</span>`));
  }

  return s.replace(/\uE000([\uE010-\uE019]+)\uE001/g, (_, enc) => tokens[decodeIdx(enc)]);
}

function rewriteDocLink(href) {
  if (!href) return href;
  const map = {
    "./PLUGINS.md": "/docs/plugins/",
    "PLUGINS.md": "/docs/plugins/",
    "./UI_GUIDE.md": "/docs/ui-guide/",
    "UI_GUIDE.md": "/docs/ui-guide/",
    "./ARCHITECTURE.md": "/docs/architecture/",
    "ARCHITECTURE.md": "/docs/architecture/",
    "./docs/ARCHITECTURE.md": "/docs/architecture/",
    "./docs/PLUGINS.md": "/docs/plugins/",
    "./docs/UI_GUIDE.md": "/docs/ui-guide/",
    "./PLATFORM_PRIMITIVES.md": "/docs/primitives/",
    "PLATFORM_PRIMITIVES.md": "/docs/primitives/",
    "./docs/PLATFORM_PRIMITIVES.md": "/docs/primitives/",
  };
  const [base, hash] = href.split("#");
  if (map[base]) {
    return hash ? `${map[base]}#${hash}` : map[base];
  }
  return href;
}

function renderInline(text) {
  const codeSlots = [];
  const encodeSlot = (idx) =>
    String(idx)
      .split("")
      .map((d) => String.fromCharCode(0xe020 + Number(d)))
      .join("");
  const decodeSlot = (enc) =>
    Number(
      Array.from(enc)
        .map((c) => String(c.charCodeAt(0) - 0xe020))
        .join("")
    );
  let s = text.replace(/`([^`]+)`/g, (_, code) => {
    const idx = codeSlots.length;
    codeSlots.push(`<code>${escapeHtml(code)}</code>`);
    return `\uE002${encodeSlot(idx)}\uE003`;
  });

  s = escapeHtml(s);

  s = s.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (_, alt, src) => {
    return `<img src="${escapeHtml(src)}" alt="${escapeHtml(alt)}" loading="lazy" />`;
  });

  s = s.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_, label, href) => {
    const target = rewriteDocLink(href.replace(/&amp;/g, "&"));
    const isExternal = /^https?:\/\//.test(target);
    const attrs = isExternal ? ` target="_blank" rel="noopener noreferrer"` : "";
    return `<a href="${escapeHtml(target)}"${attrs}>${label}</a>`;
  });

  s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  s = s.replace(/__([^_]+)__/g, "<strong>$1</strong>");
  s = s.replace(/(?<!\w)\*([^*]+)\*(?!\w)/g, "<em>$1</em>");
  s = s.replace(/(?<!\w)_([^_]+)_(?!\w)/g, "<em>$1</em>");
  s = s.replace(/~~([^~]+)~~/g, "<del>$1</del>");

  return s.replace(/\uE002([\uE020-\uE029]+)\uE003/g, (_, enc) => codeSlots[decodeSlot(enc)]);
}

function parseTableRow(line) {
  let trimmed = line.trim();
  if (trimmed.startsWith("|")) trimmed = trimmed.slice(1);
  if (trimmed.endsWith("|")) trimmed = trimmed.slice(0, -1);
  const cells = [];
  let cur = "";
  let inCode = false;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (ch === "`") {
      inCode = !inCode;
      cur += ch;
    } else if (ch === "\\" && trimmed[i + 1] === "|") {
      cur += "|";
      i++;
    } else if (ch === "|" && !inCode) {
      cells.push(cur.trim());
      cur = "";
    } else {
      cur += ch;
    }
  }
  cells.push(cur.trim());
  return cells;
}

function isTableSeparator(line) {
  return /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)+\|?\s*$/.test(line);
}

export function renderMarkdown(md) {
  const lines = md.replace(/\r\n/g, "\n").split("\n");
  const out = [];
  const toc = [];
  const sections = [];
  const usedSlugs = new Map();

  let currentSection = { heading: "", id: "", excerpt: [] };
  let title = "";
  let i = 0;

  const flushSection = () => {
    if (currentSection.heading || currentSection.excerpt.length) {
      sections.push({
        heading: currentSection.heading,
        id: currentSection.id,
        text: currentSection.excerpt.join(" ").replace(/\s+/g, " ").trim().slice(0, 260),
      });
    }
  };

  while (i < lines.length) {
    const line = lines[i];

    if (/^\s*```/.test(line)) {
      const lang = line.trim().slice(3).trim();
      const codeLines = [];
      i++;
      while (i < lines.length && !/^\s*```/.test(lines[i])) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      const raw = codeLines.join("\n");
      const label = lang ? lang : "text";
      out.push(
        `<div class="code-block" data-lang="${escapeHtml(label)}">` +
          `<div class="code-header"><span class="code-lang">${escapeHtml(label)}</span>` +
          `<button class="copy-btn" type="button" data-copy-code aria-label="Copy code">` +
          `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>` +
          `<span>Copy</span></button></div>` +
          `<pre><code class="lang-${escapeHtml(label)}">${highlightCode(raw, lang)}</code></pre>` +
        `</div>`
      );
      continue;
    }

    const headingMatch = line.match(/^(#{1,6})\s+(.*)$/);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const rawText = headingMatch[2].trim();
      const plainText = rawText.replace(/`([^`]+)`/g, "$1").replace(/\*\*([^*]+)\*\*/g, "$1");
      if (level === 1 && !title) {
        title = plainText;
      }
      let slug = slugify(plainText) || `section-${i}`;
      const count = usedSlugs.get(slug) || 0;
      usedSlugs.set(slug, count + 1);
      if (count > 0) slug = `${slug}-${count + 1}`;

      if (level === 2 || level === 3) {
        toc.push({ level, text: plainText, id: slug });
        flushSection();
        currentSection = { heading: plainText, id: slug, excerpt: [] };
      }

      const anchor = level >= 2 ? `<a class="heading-anchor" href="#${slug}" aria-label="Link to ${escapeHtml(plainText)}">#</a>` : "";
      out.push(`<h${level} id="${slug}">${renderInline(rawText)}${anchor}</h${level}>`);
      i++;
      continue;
    }

    if (/^\s*([-*_])\1\1+\s*$/.test(line)) {
      out.push("<hr />");
      i++;
      continue;
    }

    if (line.includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1])) {
      const headers = parseTableRow(line);
      i += 2;
      const rows = [];
      while (i < lines.length && lines[i].trim() !== "" && lines[i].includes("|")) {
        rows.push(parseTableRow(lines[i]));
        i++;
      }
      const thead = `<thead><tr>${headers.map((h) => `<th>${renderInline(h)}</th>`).join("")}</tr></thead>`;
      const tbody = `<tbody>${rows
        .map((r) => `<tr>${r.map((c) => `<td>${renderInline(c)}</td>`).join("")}</tr>`)
        .join("")}</tbody>`;
      out.push(`<div class="table-wrap"><table>${thead}${tbody}</table></div>`);
      continue;
    }

    if (/^\s*>\s?/.test(line)) {
      const quoteLines = [];
      while (i < lines.length && /^\s*>\s?/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^\s*>\s?/, ""));
        i++;
      }
      const content = quoteLines.join(" ").trim();
      currentSection.excerpt.push(content);
      out.push(`<blockquote><p>${renderInline(content)}</p></blockquote>`);
      continue;
    }

    if (/^\s*([-*+]|\d+\.)\s+/.test(line)) {
      const ordered = /^\s*\d+\.\s+/.test(line);
      const tag = ordered ? "ol" : "ul";
      const items = [];
      while (i < lines.length && /^\s*([-*+]|\d+\.)\s+/.test(lines[i])) {
        const baseIndent = lines[i].match(/^(\s*)/)[1].length;
        let itemText = lines[i].replace(/^\s*(?:[-*+]|\d+\.)\s+/, "");
        i++;
        const subLines = [];
        while (
          i < lines.length &&
          lines[i].trim() !== "" &&
          !/^\s*```/.test(lines[i]) &&
          !/^#{1,6}\s/.test(lines[i])
        ) {
          const nextIndent = lines[i].match(/^(\s*)/)[1].length;
          if (/^\s*([-*+]|\d+\.)\s+/.test(lines[i]) && nextIndent <= baseIndent) {
            break;
          }
          if (/^\s*([-*+]|\d+\.)\s+/.test(lines[i]) && nextIndent > baseIndent) {
            subLines.push(lines[i]);
            i++;
          } else {
            itemText += " " + lines[i].trim();
            i++;
          }
        }
        currentSection.excerpt.push(itemText);
        let nested = "";
        if (subLines.length) {
          const minIndent = Math.min(...subLines.map((l) => l.match(/^(\s*)/)[1].length));
          const dedented = subLines.map((l) => l.slice(minIndent)).join("\n");
          nested = renderMarkdown(dedented).html;
        }
        items.push(`<li>${renderInline(itemText)}${nested}</li>`);
      }
      out.push(`<${tag}>${items.join("")}</${tag}>`);
      continue;
    }

    if (line.trim() === "") {
      i++;
      continue;
    }

    const paraLines = [];
    while (
      i < lines.length &&
      lines[i].trim() !== "" &&
      !/^\s*```/.test(lines[i]) &&
      !/^#{1,6}\s/.test(lines[i]) &&
      !/^\s*([-*_])\1\1+\s*$/.test(lines[i]) &&
      !/^\s*>\s?/.test(lines[i]) &&
      !/^\s*([-*+]|\d+\.)\s+/.test(lines[i]) &&
      !(lines[i].includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1]))
    ) {
      paraLines.push(lines[i].trim());
      i++;
    }
    const para = paraLines.join(" ");
    currentSection.excerpt.push(para);
    out.push(`<p>${renderInline(para)}</p>`);
  }

  flushSection();

  return {
    title,
    html: out.join("\n"),
    toc,
    sections,
  };
}
