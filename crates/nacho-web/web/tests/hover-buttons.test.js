import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";
import { collectHoverGroups } from "../render/layout.js";

const stylesCss = readFileSync(new URL("../styles.css", import.meta.url), "utf8");
const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

/**
 * @param {() => any} getSnapshot
 */
function dynamicTransport(getSnapshot) {
  return {
    fetchSnapshot: async () => structuredClone(getSnapshot()),
    dispatchAction: async () => ({ ok: true }),
    subscribe: (_onEvent, onStatus) => {
      onStatus({ phase: "connected" });
      return () => {};
    },
    assetUrl: (path) => `/web/${path}`,
    authState: () => /** @type {const} */ ("ready"),
    renderAuthView: () => {},
    signOut: async () => {},
  };
}

test("absolute boxes get n-abs-passthrough only when non-interactive", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const snapshot = {
    root: {
      type: "box",
      style: { position: { kind: "relative" } },
      children: [
        {
          type: "box",
          style: { position: { kind: "absolute", top: 0, left: 0 } },
          children: [{ type: "text", value: "plain-abs" }],
        },
        {
          type: "box",
          style: { position: { kind: "absolute", top: 2, left: 2 }, reveal_on_hover_group: "row-actions" },
          children: [{ type: "text", value: "reveal-abs" }],
        },
        {
          type: "box",
          style: { position: { kind: "absolute", top: 4, left: 4 }, hover_group: "hg-abs" },
          children: [{ type: "text", value: "hg-abs" }],
        },
        {
          type: "box",
          style: {
            position: { kind: "absolute", top: 0, right: 0 },
            drag: { channel: "item" },
          },
          children: [{ type: "text", value: "drag-abs" }],
        },
        {
          type: "box",
          style: {
            position: { kind: "absolute", bottom: 0, left: 0 },
            colors: { hover_bg: "#1c1e24" },
          },
          children: [{ type: "text", value: "hover-abs" }],
        },
        {
          type: "box",
          style: {
            position: { kind: "absolute", bottom: 0, right: 0 },
            overflow: "scroll_y",
          },
          children: [{ type: "text", value: "scroll-abs" }],
        },
        {
          type: "box",
          style: {
            position: { kind: "absolute", top: 8, left: 8 },
            drop: { channel: "item", service: "s", action_id: "drop" },
          },
          children: [{ type: "text", value: "drop-abs" }],
        },
        {
          type: "box",
          style: {},
          children: [{ type: "text", value: "flow-box" }],
        },
      ],
    },
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (dynamicTransport(() => snapshot)), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();

  const byText = (/** @type {string} */ label) =>
    [...root.querySelectorAll(".n-box")].find((el) => el.textContent === label);

  assert.ok(byText("plain-abs")?.classList.contains("n-abs-passthrough"));
  assert.ok(byText("reveal-abs")?.classList.contains("n-abs-passthrough"));
  assert.equal(byText("hg-abs")?.classList.contains("n-abs-passthrough"), false);
  assert.equal(byText("drag-abs")?.classList.contains("n-abs-passthrough"), false);
  assert.equal(byText("hover-abs")?.classList.contains("n-abs-passthrough"), false);
  assert.equal(byText("scroll-abs")?.classList.contains("n-abs-passthrough"), false);
  assert.equal(byText("drop-abs")?.classList.contains("n-abs-passthrough"), false);
  assert.equal(byText("drop-abs")?.getAttribute("data-drop"), "item");
  assert.equal(byText("flow-box")?.classList.contains("n-abs-passthrough"), false);

  app.destroy();
});

test("hover times use local dates without overriding actions or adjacent disclosures", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const first = 1709251200000;
  const second = first + 7000;
  const format = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
  const icon = '<svg aria-label="Move" viewBox="0 0 16 16"><path d="M4 5 8 1 12 5"/></svg>';
  const snapshot = {
    root: { type: "column", children: [
      { type: "box", style: { hover_timestamp_ms: first }, children: [
        { type: "text", value: "Hello" },
        { type: "action_button", id: "copy", icon: "copy", variant: "compact_icon", tooltip: "Copy" },
        { type: "box", style: { hover_timestamp_ms: second }, children: [
          { type: "collapsible", id: "nested", title: "Page 1", icon },
        ] },
      ] },
      { type: "collapsible", id: "plain", title: "Page 2", icon },
      { type: "box", style: { hover_timestamp_ms: 1e30 }, children: [] },
    ] },
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(dynamicTransport(() => snapshot), { root, window: win });
  await tick();
  win.flushFrames();
  const boxes = root.querySelectorAll(".n-box");
  const headers = root.querySelectorAll(".n-coll-head");
  assert.equal(boxes[0].getAttribute("title"), format.format(first));
  assert.equal(boxes[1].getAttribute("title"), format.format(second));
  assert.equal(boxes[2].getAttribute("title"), null);
  assert.equal(headers[0].getAttribute("title"), `Move · ${format.format(second)}`);
  assert.equal(headers[1].getAttribute("title"), "Move");
  assert.equal(root.querySelector("button").getAttribute("title"), "Copy");
  assert.ok(!root.textContent.includes(format.format(first)));
  app.destroy();
});

test("message times appear with hover actions without replacing button tooltips", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const ms = 1709251200000;
  const format = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
  const message = (group, justify, time, reveal = group) => ({
    type: "box",
    style: { hover_timestamp_ms: time, hover_group: group },
    children: [
      { type: "text", value: "Message" },
      { type: "box", style: { axis: "horizontal", justify, reveal_on_hover_group: reveal }, children: [
        { type: "action_button", id: group, icon: "copy", variant: "compact_icon", tooltip: "Copy" },
      ] },
    ],
  });
  const snapshot = {
    root: { type: "scroll", id: "feed", mode: "virtualized_tail", children: [
      message("first", "end", ms),
      message("second", "start", ms + 7000),
      message("legacy", "end", undefined),
      message("invalid", "start", 0),
      message("other", "end", ms, "different"),
    ] },
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(dynamicTransport(() => snapshot), { root, window: win });
  await tick();
  win.flushFrames();
  const rows = root.querySelectorAll(".n-reveal");
  const times = root.querySelectorAll(".n-hover-time");
  assert.equal(times.length, 2);
  assert.equal(rows[0].firstChild, times[0]);
  assert.equal(rows[1].lastChild, times[1]);
  assert.equal(times[0].textContent, format.format(ms));
  assert.equal(times[1].textContent, format.format(ms + 7000));
  assert.equal(rows[0].parentElement.getAttribute("title"), null);
  assert.equal(rows[4].parentElement.getAttribute("title"), format.format(ms));
  assert.equal(rows[0].querySelector("button").getAttribute("title"), "Copy");
  app.destroy();
});

test("virtualized_tail scroll rows keep hover_group CSS rules across memoized snapshots", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const row = (id, group) => ({
    type: "clickable",
    id,
    action_id: "open",
    style: { hover_group: group },
    children: [
      { type: "text", value: id },
      {
        type: "box",
        style: { reveal_on_hover_group: group },
        children: [{ type: "text", value: "actions" }],
      },
    ],
  });

  let current = {
    root: {
      type: "scroll",
      id: "feed",
      mode: "virtualized_tail",
      children: [row("r1", "msg-1"), row("r2", "msg-2")],
    },
  };

  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (dynamicTransport(() => current)), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();

  const styleEl = doc.head.querySelector("style");
  assert.ok(styleEl);
  assert.match(styleEl.textContent, /\[data-hg=msg-1\]:hover \[data-reveal=msg-1\]/);
  assert.match(styleEl.textContent, /\[data-hg=msg-2\]:hover \[data-reveal=msg-2\]/);

  // Append a third row while leaving r1 and r2 unchanged (memoized by virtualized_tail).
  current = {
    root: {
      type: "scroll",
      id: "feed",
      mode: "virtualized_tail",
      children: [row("r1", "msg-1"), row("r2", "msg-2"), row("r3", "msg-3")],
    },
  };
  await app.refresh();
  win.flushFrames();

  assert.match(styleEl.textContent, /\[data-hg=msg-1\]:hover \[data-reveal=msg-1\]/);
  assert.match(styleEl.textContent, /\[data-hg=msg-2\]:hover \[data-reveal=msg-2\]/);
  assert.match(styleEl.textContent, /\[data-hg=msg-3\]:hover \[data-reveal=msg-3\]/);

  app.destroy();
});

test("collectHoverGroups traverses children, split_pane, and composer slots", () => {
  const tree = /** @type {any} */ ({
    type: "split_pane",
    id: "sp",
    first: {
      type: "box",
      style: { hover_group: "g-first" },
      children: [{ type: "box", style: { reveal_on_hover_group: "g-nested" }, children: [] }],
    },
    second: {
      type: "composer",
      field_id: "c",
      action_id: "send",
      bottom_left: [{ type: "box", style: { hover_group: "g-left" }, children: [] }],
      bottom_right: [{ type: "box", style: { reveal_on_hover_group: "g-right" }, children: [] }],
    },
  });
  assert.deepEqual([...collectHoverGroups(tree)].sort(), ["g-first", "g-left", "g-nested", "g-right"]);
});

test("styles.css hover media queries, absolute passthrough, and switch hover rules", () => {
  assert.equal(stylesCss.includes("@media (hover: hover)"), false);
  assert.ok(stylesCss.includes("@media (any-hover: hover), not all and (pointer: coarse)"));

  assert.match(stylesCss, /\.n-abs-passthrough\s*\{\s*pointer-events:\s*none;\s*\}/);
  for (const selector of [
    "button:not(:disabled)",
    ".n-click",
    ".n-input",
    ".n-composer",
    "a",
    ".n-scroll",
    ".n-scrollbar",
    ".n-img.is-zoomable",
    ".n-split-handle",
    ".n-selectable",
    ".n-hbg",
    ".n-hbd",
    ".n-htx",
    "[data-hg]",
    '[draggable="true"]',
    "[data-drop]",
  ]) {
    assert.ok(
      stylesCss.includes(`.n-abs-passthrough ${selector}`),
      `missing passthrough restore rule for ${selector}`,
    );
  }

  assert.match(stylesCss, /\.n-switch:hover\s+\.n-switch-track\s*\{/);
  assert.match(stylesCss, /\.n-switch\.is-on:hover\s+\.n-switch-track\s*\{[^}]*--nacho-accent-hover/);
});
