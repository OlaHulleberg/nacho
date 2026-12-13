import { test } from "node:test";
import assert from "node:assert/strict";
import { boot } from "../app.js";
import { capturePositions, previewNode } from "../render/motion.js";
import { installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

const spec = {
  service: "svc", action_id: "save", field_id: "name", text_id: "draft", skip_prefix: "/",
  replacement: { type: "scroll", id: "items", mode: "virtualized_tail", children: [
    { type: "box", style: { key: "first" }, children: [{ type: "selectable_text", id: "draft", value: "" }] },
  ] },
};
const action = { service: "svc", action_id: "save", surface_id: "name", payload: { text: "Alpha" } };

test("the local preview accepts Enter and button payloads without changing the template", () => {
  const click = { ...action, surface_id: "save-button", payload: { fields: { name: "  Alpha " } } };
  const result = previewNode(spec, click);
  assert.deepEqual(result, previewNode(spec, action));
  assert.equal(result.children[0].children[0].value, "Alpha");
  assert.equal(spec.replacement.children[0].children[0].value, "");
  assert.equal(previewNode(spec, { ...action, payload: { text: "/skip" } }), null);
  assert.equal(previewNode(spec, { ...action, service: "other" }), null);
});

test("a submitted layout moves once and retains the focused input across acknowledgement", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const field = {
    type: "box", style: { key: "input", layout_transition: { on_action: "save", duration_ms: 330 } },
    children: [{ type: "composer", field_id: "name", service: "svc", action_id: "save" }],
  };
  const intro = { type: "box", style: { submit_preview: spec }, children: [{ type: "text", value: "Welcome" }] };
  const snapshot = { root: { type: "column", children: [intro, field] } };
  const transport = fakeTransport(snapshot);
  const { promise, resolve } = Promise.withResolvers();
  transport.dispatchAction = () => promise;
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const input = root.querySelector(".n-composer-input");
  input.focus();
  const box = root.querySelector("[data-layout-duration]");
  const animations = [];
  box.getBoundingClientRect = () => ({ left: 10, top: root.textContent.includes("Welcome") ? 100 : 300 });
  box.animate = (...args) => animations.push(args);
  const saved = app.dispatch(action);
  win.flushFrames();
  assert.ok(root.textContent.includes("Alpha"));
  assert.equal(animations[0][0][0].translate, "0px -200px");
  snapshot.root.children[0] = previewNode(spec, action);
  snapshot.root.children[0].children[0].children[0].id = "recorded";
  resolve({ ok: true });
  await saved;
  win.flushFrames();
  assert.equal(animations.length, 1);
  assert.equal(root.querySelector(".n-composer-input"), input);
  assert.equal(doc.activeElement, input);
  win.matchMedia = () => ({ matches: true });
  assert.equal(capturePositions(root, "save", win), null);
  app.destroy();
});
