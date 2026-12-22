import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";

const fixture = JSON.parse(readFileSync(new URL("./fixtures/snapshot.json", import.meta.url), "utf8"));

/** @param {any} node @param {Set<string>} out */

/** @param {any} el @param {string} text */
function findByText(el, text) {
  if (el.textContent === text && el.tagName) return el;
  for (const child of el.children ?? []) {
    const found = findByText(child, text);
    if (found) return found;
  }
  return null;
}

test("boot renders the fixture snapshot at desktop width", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const appEl = root.querySelector(".n-app");
  assert.ok(appEl);
  assert.ok(root.querySelector(".n-composer"));
  assert.ok(root.querySelector(".n-markdown"));
  assert.ok(root.querySelector(".n-diff"));
  assert.ok(root.querySelector(".n-li.is-active"));
  assert.ok(root.querySelector(".n-overlay.is-dim"));
  assert.ok(root.querySelector(".n-split"));
  assert.ok(root.querySelector(".n-switch"));
  assert.equal(root.querySelector(".n-drawer"), null);
  assert.equal(doc.documentElement.style.getPropertyValue("--nacho-accent"), "#5B76FF");
  assert.ok(findByText(root, "Are you sure?"));
  app.destroy();
});

test("enter in the composer submits text and keeps shift+enter for new lines", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const area = root.querySelector(".n-composer-input");
  area.value = "line";
  area.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  const shifted = new FakeEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true });
  area.dispatchEvent(shifted);
  assert.equal(shifted.defaultPrevented, false);
  assert.equal(transport.actions.length, 0);
  area.dispatchEvent(new FakeEvent("keydown", { key: "Enter", shiftKey: false, bubbles: true }));
  await tick();
  await tick();
  assert.deepEqual(transport.actions[0], { surface_id: "fixture.composer", plugin_id: "", service: "fixture.ui", action_id: "send", payload: { text: "line" } });
  app.destroy();
});

test("styled input delivers change and submit separately and keeps masked fields private", async () => {
  const { win, doc } = installFakeDom();
  const field = (masked) => ({
    type: "box", style: { change_action: "filter", font_family: "serif", italic: true },
    children: [{ type: "text_input", field_id: masked ? "secret" : "query", service: "ui", submit_action: "accept", masked }],
  });
  const transport = fakeTransport({ root: { type: "column", children: [field(false), field(true)] } });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const [query, secret] = root.querySelectorAll(".n-input-field");
  query.value = "sample";
  query.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  secret.value = "private";
  secret.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  query.dispatchEvent(new FakeEvent("keydown", { key: "Enter", bubbles: true }));
  assert.deepEqual(transport.actions.map((a) => a.action_id), ["filter", "accept"]);
  assert.equal(transport.actions[0].payload.fields.query, "sample");
  assert.equal(root.querySelector(".n-serif").style.getPropertyValue("font-style"), "italic");
  app.destroy();
});
