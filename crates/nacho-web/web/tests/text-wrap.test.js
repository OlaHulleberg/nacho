import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { renderNode } from "../render/index.js";
import { EMPTY_PLAN } from "../render/layout.js";
import { createClientState } from "../state.js";

const css = readFileSync(new URL("../styles.css", import.meta.url), "utf8");

/** @param {Record<string, unknown>} style */
function renderBoxNode(style) {
  const ctx = /** @type {any} */ ({
    state: createClientState(),
    viewport: { width: 1280, height: 800, coarse: false, mac: false },
    layout: EMPTY_PLAN,
    hoverGroups: new Set(),
    overlays: [],
    version: 0,
    inDrawer: false,
    portalDropdown: null,
  });
  return /** @type {import("../render/h.js").VElement} */ (renderNode(/** @type {any} */ ({ type: "box", style, children: [] }), ctx));
}

/** @param {string} selector */
function allDeclarations(selector) {
  const blocks = [];
  let offset = 0;
  const needle = `\n${selector} {`;
  while (true) {
    const start = css.indexOf(needle, offset);
    if (start < 0) break;
    const end = css.indexOf("}", start);
    assert.ok(end > start, `unterminated rule ${selector}`);
    blocks.push(css.slice(start, end + 1));
    offset = end + 1;
  }
  assert.ok(blocks.length > 0, `missing rule ${selector}`);
  return blocks.join("\n");
}

test("default, code and explicit font families retain the color emoji fallback", () => {
  assert.match(css, /--n-font: [^;]*var\(--n-emoji\)/);
  assert.match(css, /--n-mono: [^;]*var\(--n-emoji\)/);
  for (const font_family of ["sans", "mono", "serif"]) {
    const box = renderBoxNode({ font_family });
    assert.match(box.style["font-family"], /var\(--n-emoji\)/);
  }
});

test("text-wrap: wide horizontal padding uses --n-px and n-pad-x while <= 16 stays inline", () => {
  const wide = renderBoxNode({ padding_x: 32 });
  assert.ok(wide.cls.split(" ").includes("n-pad-x"));
  assert.equal(wide.style["--n-px"], "32px");
  assert.equal(wide.style["padding-left"], undefined);
  assert.equal(wide.style["padding-right"], undefined);

  const edge = renderBoxNode({ padding_x: 16 });
  assert.ok(!edge.cls.split(" ").includes("n-pad-x"));
  assert.equal(edge.style["--n-px"], undefined);
  assert.equal(edge.style["padding-left"], "16px");
  assert.equal(edge.style["padding-right"], "16px");

  const zero = renderBoxNode({ padding_x: 0 });
  assert.ok(!zero.cls.split(" ").includes("n-pad-x"));
  assert.equal(zero.style["--n-px"], undefined);
  assert.equal(zero.style["padding-left"], "0px");
  assert.equal(zero.style["padding-right"], "0px");
});

test("text-wrap: horizontal justify between boxes get the n-h-between class", () => {
  assert.ok(renderBoxNode({ axis: "horizontal", justify: "between" }).cls.split(" ").includes("n-h-between"));
  assert.ok(!renderBoxNode({ axis: "vertical", justify: "between" }).cls.split(" ").includes("n-h-between"));
  assert.ok(!renderBoxNode({ axis: "horizontal", justify: "center" }).cls.split(" ").includes("n-h-between"));
});

test("a bounded vertical scroll keeps the full Markdown height", () => {
  assert.match(allDeclarations(".n-scroll.n-v > .n-markdown"), /flex-shrink: 0;/);
});

test("text-wrap: styles wrap text at word boundaries, cap narrow padding, and grow leading row columns", () => {
  for (const selector of [".n-text", ".n-selectable", ".n-rich", ".n-markdown", ".n-link"]) {
    const rule = allDeclarations(selector);
    assert.match(rule, /overflow-wrap: break-word;/, selector);
    assert.doesNotMatch(rule, /overflow-wrap: anywhere;/, selector);
  }

  const padX = allDeclarations(".n-pad-x");
  assert.match(padX, /padding-left: var\(--n-px\);/);
  assert.match(padX, /padding-right: var\(--n-px\);/);

  assert.match(
    css,
    /@media \(max-width: 767\.98px\)\s*\{\s*\.n-pad-x\s*\{\s*padding-left: min\(var\(--n-px\), 16px\);\s*padding-right: min\(var\(--n-px\), 16px\);\s*\}\s*\}/,
  );

  const leadingRow = allDeclarations(".n-h-between > .n-row:first-child:not(:last-child):has(> :is(.n-v, .n-column))");
  assert.match(leadingRow, /flex: 1 1 0%;/);

  const truncatedRich = allDeclarations(".n-rich.n-truncate");
  assert.match(truncatedRich, /white-space: nowrap;/);
  assert.match(truncatedRich, /text-overflow: ellipsis;/);
  assert.match(truncatedRich, /overflow: hidden;/);
});

test("text-wrap: rich_text with truncate adds n-truncate class for single-line ellipsis", () => {
  const ctx = /** @type {any} */ ({
    state: createClientState(),
    viewport: { width: 1280, height: 800, coarse: false, mac: false },
    layout: EMPTY_PLAN,
    hoverGroups: new Set(),
    overlays: [],
    version: 0,
    inDrawer: false,
    portalDropdown: null,
  });
  const truncated = /** @type {import("../render/h.js").VElement} */ (
    renderNode(/** @type {any} */ ({ type: "rich_text", value: "nacho · Cloud", size: "xs", tone: "muted", truncate: true }), ctx)
  );
  assert.ok(truncated.cls.split(" ").includes("n-rich"));
  assert.ok(truncated.cls.split(" ").includes("n-truncate"));

  const wrapped = /** @type {import("../render/h.js").VElement} */ (
    renderNode(/** @type {any} */ ({ type: "rich_text", value: "Long paragraph", size: "sm" }), ctx)
  );
  assert.ok(wrapped.cls.split(" ").includes("n-rich"));
  assert.ok(!wrapped.cls.split(" ").includes("n-truncate"));
});

test("a pixel height cap bounds auto-sized content and overrides percentage sizing", () => {
  const box = renderBoxNode({ max_height: 180, max_height_pct: 50 });
  assert.equal(box.style["max-height"], "180px");
  assert.equal(box.style.height, undefined);
  assert.equal(renderBoxNode({ max_height_pct: 50 }).style["max-height"], "50%");
});
