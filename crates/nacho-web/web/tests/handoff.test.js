import { test } from "node:test";
import assert from "node:assert/strict";
import { capturePositions } from "../render/motion.js";
import { installFakeDom } from "./fake-dom.js";

function scene(count = 2, top = 110) {
  const { doc, win } = installFakeDom();
  const preference = { matches: false };
  const frames = [];
  win.matchMedia = () => preference;
  win.requestAnimationFrame = fn => frames.push(fn);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const box = y => {
    const el = doc.createElement("div");
    Object.defineProperty(el, "isConnected", { get: () => doc.body.contains(el) });
    el.getBoundingClientRect = () => ({ left: 16, top: y, bottom: y + 24, height: 24, width: 600 });
    return el;
  };
  for (let i = 0; i < count; i++) {
    const row = box(top + 30 * i);
    row.setAttribute("data-handoff-to", "one");
    row.setAttribute("data-handoff-ms", "260");
    row.textContent = "Step " + i;
    root.appendChild(row);
  }
  const target = box(top);
  target.textContent = "Summary";
  target.setAttribute("data-label-id", "one");
  const capture = () => capturePositions(root, undefined, win);
  return {
    root, target, preference, capture,
    fold() {
      const play = capture();
      root.replaceChildren(target);
      play?.();
    },
    prop: name => target.style.getPropertyValue("--fold-" + name),
    advance: ms => frames.shift()(performance.now() + ms),
  };
}

test("the original rows close in place without moving the label across the screen", () => {
  const s = scene();
  s.capture()();
  const first = s.root.firstChild;
  s.fold();
  const layer = s.target.querySelector(".n-fold-rows");
  assert.equal(layer.firstChild, first);
  assert.equal(layer.inert, true);
  assert.equal(layer.getAttribute("aria-hidden"), "true");
  assert.equal(s.root.querySelector("[data-handoff-to]"), null);
  assert.equal(s.prop("space"), "30px");
  assert.equal(s.prop("in"), "0");
  assert.equal(s.prop("turn"), "1");
  s.advance(130);
  assert.equal(s.prop("out"), "0");
  assert.ok(Number(s.prop("in")) > 0);
  assert.ok(parseFloat(s.prop("space")) > 0 && parseFloat(s.prop("space")) < 30);
  s.advance(290);
  assert.equal(s.target.textContent, "Summary");
  assert.equal(s.prop("space"), "");
  s.capture()();
  assert.ok(!s.target.hasAttribute("data-folding"));
});

test("a large group never drags the reply through the viewport", () => {
  const s = scene(12);
  s.fold();
  assert.equal(s.prop("space"), "0px");
  assert.ok(s.target.hasAttribute("data-folding"));
  assert.equal(s.target.querySelector(".n-fold-rows"), null);
});

test("reduced motion, unrelated titles and offscreen targets stay still", () => {
  const other = scene();
  other.target.setAttribute("data-label-id", "different");
  for (const s of [scene(2, 900), other]) {
    s.fold();
    assert.ok(!s.target.hasAttribute("data-folding"));
  }
  const s = scene();
  s.preference.matches = true;
  assert.equal(s.capture(), null);
});

test("opening or removing the summary or changing preferences finishes immediately", () => {
  for (const interrupt of [
    s => s.target.removeAttribute("data-label-id"),
    s => s.target.remove(),
    s => { s.preference.matches = true; },
  ]) {
    const s = scene();
    s.fold();
    interrupt(s);
    s.advance(40);
    assert.equal(s.target.textContent, "Summary");
    assert.ok(!s.target.hasAttribute("data-folding"));
  }
});
