import { test } from "node:test";
import assert from "node:assert/strict";

import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";

/** @param {any} node */
async function mountNode(node) {
  const { win, doc } = installFakeDom({ width: 1280, height: 800 });
  const root = { type: "box", style: { full_height: true }, children: [node] };
  const transport = fakeTransport({ surfaces: [], theme: { mode: "dark" }, keybindings: [], root });
  const el = doc.createElement("div");
  doc.body.appendChild(el);
  boot(/** @type {any} */ (transport), { root: el, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  return { el, transport, win };
}

const PLAN = {
  type: "canvas", id: "floor", width: 300, height: 120, alt: "Floor plan", action_id: "pick", plugin_id: "demo.plan", service: "service.demo.plan",
  shapes: [
    { kind: "rect", id: "room-a", x: 10, y: 10, w: 80, h: 40, label: "Room A", fill: "#2E7D32" },
    { kind: "circle", cx: 200, cy: 60, r: 20, tone: "warning" },
    { kind: "line", x1: 0, y1: 100, x2: 100, y2: 100, arrow: true, stroke: "url(javascript:alert(1))" },
    { kind: "text", x: 5, y: 115, value: "Level 1" },
  ],
};

test("canvas draws svg shapes in a scaled viewBox", async () => {
  const { el } = await mountNode(PLAN);
  const svg = el.querySelector("svg");
  assert.ok(svg, "svg rendered");
  assert.equal(svg.getAttribute("viewBox"), "0 0 300 120");
  assert.equal(svg.getAttribute("aria-label"), "Floor plan");
  assert.equal(el.querySelectorAll("rect").length, 1);
  assert.equal(el.querySelectorAll("circle").length, 1);
  assert.equal(el.querySelector("rect").getAttribute("fill"), "#2E7D32");
  assert.equal(el.querySelector("line").getAttribute("marker-end"), "url(#n-canvas-arrow)");
});

test("canvas refuses non-hex colours", async () => {
  const { el } = await mountNode(PLAN);
  assert.equal(el.querySelector("line").getAttribute("stroke"), "currentColor");
});

test("clicking a shape with an id dispatches its id to the node's action", async () => {
  const { el, transport } = await mountNode(PLAN);
  const hit = el.querySelector(".n-canvas-hit");
  assert.ok(hit, "clickable group rendered");
  assert.equal(el.querySelectorAll(".n-canvas-hit").length, 1);
  hit.dispatchEvent(new FakeEvent("click"));
  await tick();
  const sent = transport.actions.at(-1);
  assert.equal(sent.action_id, "pick");
  assert.deepEqual(sent.payload, { shape_id: "room-a" });
});
