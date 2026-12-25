import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";

const fixture = JSON.parse(readFileSync(new URL("./fixtures/snapshot.json", import.meta.url), "utf8"));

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

test("masked input sends its value only on explicit submit and then clears it", async () => {
  const { win, doc } = installFakeDom();
  const field = (masked) => ({
    type: "box", style: { change_action: "filter" },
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
  assert.deepEqual(transport.actions[1].payload.fields, { query: "sample" });
  secret.dispatchEvent(new FakeEvent("keydown", { key: "Enter", bubbles: true }));
  assert.equal(secret.value, "");
  assert.equal(transport.actions[2].action_id, "accept");
  assert.deepEqual(transport.actions[2].payload.fields, { secret: "private" });
  app.destroy();
});

test("text areas preserve multiline fields until explicit save", async () => {
  const { win, doc } = installFakeDom();
  const transport = fakeTransport({ root: { type: "column", children: [
    { type: "text_area", field_id: "doc", value: "one\ntwo" },
    { type: "action_button", id: "save", label: "Save", service: "ui", action_id: "save", field_ids: ["doc"] },
  ] } });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const field = root.querySelector("textarea");
  assert.equal(field.value, "one\ntwo");
  const enter = new FakeEvent("keydown", { key: "Enter", bubbles: true });
  field.dispatchEvent(enter);
  assert.equal(enter.defaultPrevented, false);
  field.value += "\n    three";
  field.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  assert.equal(transport.actions.length, 0);
  root.querySelector("button").dispatchEvent(new FakeEvent("click", { bubbles: true }));
  await tick();
  assert.deepEqual(transport.actions[0].payload.fields, { doc: "one\ntwo\n    three" });
  app.destroy();
});
