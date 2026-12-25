import { test } from "node:test";
import assert from "node:assert/strict";
import { boot } from "../app.js";
import { capturePositions, previewMotion } from "../render/motion.js";
import { installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

const action = { service: "ui", action_id: "send", plugin_id: "", surface_id: "body" };

test("only a matched submission replaces the pending rail; rejection restores the original slot", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const submit_preview = { ...action, field_id: "body", skip_prefix: "/", text_id: "target",
    replacement: { type: "selectable_text", id: "target", value: "" } };
  const slot = (spec) => ({ type: "box", style: { submit_preview: spec } });
  const transport = fakeTransport({ root: { type: "column", children: [
    slot({ ...submit_preview, service: "other" }), slot(submit_preview),
  ] } });
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const surface = root.querySelector(".n-app");
  for (const [payload, text, busy] of [
    [{ text: "hello" }, "hello", "false"],
    [{ text: "", images: [{}] }, "Attachment", "false"],
    [{ text: "/help" }, "", "true"],
  ]) {
    const reply = Promise.withResolvers();
    transport.dispatchAction = () => reply.promise;
    const pending = app.dispatch({ ...action, payload });
    win.flushFrames();
    assert.equal(surface.getAttribute("aria-busy"), busy);
    assert.equal(surface.textContent, text);
    reply.resolve({ ok: false });
    await pending;
    win.flushFrames();
    assert.equal(surface.textContent, "");
    assert.equal(surface.getAttribute("aria-busy"), "false");
  }
  app.destroy();
});

function playback() {
  const animations = [];
  const preference = { matches: false };
  const el = {
    height: 40,
    getBoundingClientRect() { return { height: this.height }; },
    animate(frames, timing) {
      const animation = { frames, ...timing, cancel() { this.cancelled = true; } };
      animations.push(animation);
      return animation;
    },
  };
  function render(spec, pending, height = 40) {
    const source = { type: "box", style: { action_preview: spec } };
    const out = {};
    previewMotion(out, source, pending ? { ...source } : source, preference);
    out.hooks.prepatch(el);
    el.height = height;
    out.hooks.update(el);
  }
  return { render, preference, animations };
}

test("navigation animates the placeholder and handoff once, not host refreshes", () => {
  const { render, preference, animations } = playback();
  const stage = { kind: "navigate" };
  render(stage, false);
  assert.equal(animations.length, 0);
  render(stage, true);
  render(stage, true);
  assert.equal(animations.length, 1);
  render(stage, false);
  render(stage, false);
  assert.equal(animations.length, 2);
  assert.equal(animations[0].cancelled, true);
  preference.matches = true;
  render(stage, true);
  assert.equal(animations[1].cancelled, true);
  preference.matches = false;
  render(stage, true);
  assert.equal(animations.length, 2);
});

test("a disclosure retargets from the painted height on reversal and skips reduced motion", () => {
  const { render, preference, animations } = playback();
  const spec = { kind: "disclosure", expanded: true };
  render(spec, false, 144);
  render(spec, true, 40);
  render(spec, true, 82);
  render(spec, false, 144);
  assert.deepEqual(animations.map(({ duration, frames }) => [duration, ...frames.map(f => f.height)]),
    [[120, "144px", "40px"], [160, "82px", "144px"]]);
  preference.matches = true;
  render(spec, true, 40);
  assert.equal(animations.length, 2);
});

test("a growing preview tray cannot move a stationary composer bottom edge", () => {
  let rect = { top: 440, bottom: 560, left: 0 };
  const calls = [];
  const target = {
    classList: { contains: () => false },
    getAttribute: name => ({ "data-layout-key": "dock", "data-layout-action": "send", "data-layout-duration": "330" })[name],
    hasAttribute: name => name === "data-layout-action",
    getBoundingClientRect: () => rect,
    querySelector: () => ({}),
    animate: frames => calls.push(frames),
  };
  const capture = () => capturePositions({ querySelectorAll: () => [target] }, "send", { matchMedia: () => ({ matches: false }) });
  const tray = capture();
  rect = { ...rect, top: 380 };
  tray();
  assert.equal(calls.length, 0);
  const dock = capture();
  rect = { ...rect, top: 500, bottom: 640 };
  dock();
  assert.equal(calls[0][0].translate, "0px -80px");
});
