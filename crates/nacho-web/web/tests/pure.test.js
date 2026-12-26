import { test } from "node:test";
import assert from "node:assert/strict";

import { parseInline } from "../markdown.js";
import { applyThemePatch, contrastRatio, paletteToCssVars } from "../theme.js";
import { icon, sanitizeSvg } from "../icons.js";
import { atlasHoldDelay, nextChange } from "../render/content.js";
import { effectiveGridColumns } from "../render/layout.js";

test("grid: two columns collapse on phones and fit on tablets", () => {
  assert.equal(effectiveGridColumns(2, 390), 1);
  assert.equal(effectiveGridColumns(2, 640), 2);
});

test("grid: three columns step down one at a time", () => {
  assert.equal(effectiveGridColumns(3, 500), 1);
  assert.equal(effectiveGridColumns(3, 640), 2);
  assert.equal(effectiveGridColumns(3, 900), 3);
});

test("markdown: inline emphasis, code, links and unsafe urls", () => {
  assert.deepEqual(parseInline("a **b** `c` ~~d~~"), [
    { type: "text", text: "a " },
    { type: "strong", children: [{ type: "text", text: "b" }] },
    { type: "text", text: " " },
    { type: "code", text: "c" },
    { type: "text", text: " " },
    { type: "del", children: [{ type: "text", text: "d" }] },
  ]);
  const link = parseInline("[x](https://example.com)")[0];
  assert.deepEqual(link, { type: "link", href: "https://example.com", children: [{ type: "text", text: "x" }] });
  const unsafe = parseInline("[x](javascript:alert(1))");
  assert.ok(unsafe.every((part) => part.type !== "link"));
  const auto = parseInline("see https://example.com/a?b=1.");
  assert.ok(auto.some((part) => part.type === "link" && part.href === "https://example.com/a?b=1"));
});

test("markdown: links preserve readable accents and adapt to low contrast themes", () => {
  for (const mode of ["dark", "light"]) {
    const base = applyThemePatch({ mode });
    for (const accent of [base.accent, base.canvas]) {
      const palette = applyThemePatch({ mode, accent });
      const vars = paletteToCssVars(palette);
      assert.equal(vars["--nacho-accent"], accent);
      const link = vars["--nacho-link"];
      assert.notEqual(link, palette.text);
      for (const bg of [palette.canvas, palette.userBubble, palette.codeBg]) {
        assert.ok(contrastRatio(link, bg) >= 5.5);
      }
    }
  }
  const warm = applyThemePatch({ accent: "#F0A77C" });
  assert.equal(paletteToCssVars(warm)["--nacho-link"], warm.accent);
});

test("icons: colored inline svg preserves brand fills, scopes local gradients, and blocks external urls", () => {
  const brand = '<svg viewBox="0 0 24 24"><path d="M0 0h24v24H0z" fill="#D97757" fill-rule="nonzero"/></svg>';
  const renderedBrand = icon(brand, 16);
  const brandPath = /** @type {any} */ (renderedBrand.children[0]);
  assert.equal(brandPath.attrs.fill, "#D97757");
  assert.equal(brandPath.attrs["fill-rule"], "nonzero");

  const gradientSvg =
    '<svg viewBox="0 0 24 24"><path d="M0 0h24" fill="url(#g0)"/><defs><linearGradient id="g0"><stop stop-color="#08B962"/><stop offset="1" stop-color="#FABC12" stop-opacity="0"/></linearGradient></defs></svg>';
  const first = icon(gradientSvg, 16);
  const second = icon(gradientSvg, 16);
  const firstFill = /** @type {any} */ (first.children[0]).attrs.fill;
  const firstGradId = /** @type {any} */ (first.children[1]).children[0].attrs.id;
  const secondFill = /** @type {any} */ (second.children[0]).attrs.fill;
  const secondGradId = /** @type {any} */ (second.children[1]).children[0].attrs.id;
  assert.match(firstGradId, /^g0-i\d+$/);
  assert.equal(firstFill, `url(#${firstGradId})`);
  assert.match(secondGradId, /^g0-i\d+$/);
  assert.equal(secondFill, `url(#${secondGradId})`);
  assert.notEqual(firstGradId, secondGradId);

  const unsafe = sanitizeSvg(
    '<svg viewBox="0 0 24 24"><path d="M0 0h24" fill="url(https://evil.example/a.svg#g)" stroke="url(#ok) url(https://evil.example/b)" clip-path="url(javascript:alert(1))"/></svg>',
  );
  assert.ok(unsafe);
  const unsafePath = /** @type {any} */ (unsafe.children[0]);
  assert.equal(unsafePath.attrs.fill, undefined);
  assert.equal(unsafePath.attrs.stroke, undefined);
  assert.equal(unsafePath.attrs["clip-path"], undefined);
});

test("atlas: unfocused windows stretch still holds without slowing pose frames", () => {
  const timeline = [
    { frame: null, hold_ms: 2400 },
    { frame: 0, hold_ms: 160 },
    { frame: 1, hold_ms: 160 },
    { frame: null, hold_ms: 3920 },
  ];
  const fromStill = nextChange(timeline, 0);
  assert.deepEqual(fromStill, { index: 1, delay: 2400 });
  assert.equal(atlasHoldDelay(null, fromStill.delay, true), 2400);
  assert.equal(atlasHoldDelay(null, fromStill.delay, false), 4800);

  const fromPose = nextChange(timeline, 1);
  assert.deepEqual(fromPose, { index: 2, delay: 160 });
  assert.equal(atlasHoldDelay(0, fromPose.delay, true), 160);
  assert.equal(atlasHoldDelay(0, fromPose.delay, false), 160);

  const wrappedStill = nextChange(timeline, 3);
  assert.deepEqual(wrappedStill, { index: 1, delay: 6320 });
  assert.equal(atlasHoldDelay(null, wrappedStill.delay, false), 12640);
});
