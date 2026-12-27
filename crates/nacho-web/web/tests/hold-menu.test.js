import { test } from "node:test";
import assert from "node:assert/strict";
import { setTimeout as wait } from "node:timers/promises";
import { boot } from "../app.js";
import { clientHeader } from "../transport.js";
import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

async function mount(pointerType) {
  const { doc, win } = installFakeDom();
  win.matchMedia = query => ({ addEventListener() {}, removeEventListener() {}, matches: query.includes("reduced-motion") });
  globalThis.MutationObserver = class { observe() {} disconnect() {} };
  doc.body.append = el => doc.body.appendChild(el);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const transport = fakeTransport({ root: {
    type: "composer", field_id: "body", action_id: "post",
    bottom_right: [{ type: "action_button", id: "post", variant: "circle_send", field_ids: ["body"],
      action_id: "post", hold_menu: [{ id: "second", label: "Second", action_id: "alternative", payload: { choice: 2 } }] }],
  } });
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const area = root.querySelector("textarea");
  area.value = "body text";
  area.dispatchEvent(new FakeEvent("input"));
  win.flushFrames();
  const button = root.querySelector(".n-btn-circle-send");
  button.isConnected = true;
  doc.elementFromPoint = x => x === 30 ? doc.querySelector(".n-hold-menu button") : x === 0 ? button : null;
  function send(type, clientX = 0) {
    button.dispatchEvent(new FakeEvent(type, { clientX, clientY: 0, pointerId: 1, pointerType, button: 0, detail: 1, isPrimary: true }));
  }
  send("pointerdown");
  assert.ok(button.hasAttribute("data-charging"));
  return { win, doc, area, app, send, button, actions: transport.actions };
}

test("compact touch client is reported independently of the host", () => {
  const raw = clientHeader({ innerWidth: 412, matchMedia: () => ({ matches: true }), navigator: { userAgent: "Android" } });
  assert.deepEqual(JSON.parse(raw), { os: "android", form_factor: "mobile", input: "touch", viewport: "compact" });
});

for (const pointer of ["mouse", "touch"]) {
  test(pointer + " drag commits the alternate target once, with the draft", async () => {
    const { send, actions, area, win, doc, app } = await mount(pointer);
    await wait(355);
    send("pointermove", 30);
    assert.ok(doc.querySelector(".is-hot"));
    send("pointerup", 30);
    send("click");
    await tick();
    win.flushFrames();
    assert.equal(actions.length, 1);
    assert.equal(actions[0].action_id, "alternative");
    assert.deepEqual(actions[0].payload, { choice: 2, fields: { body: "body text" } });
    assert.equal(area.value, "");
    assert.equal(doc.querySelector(".n-hold-menu"), null);
    app.destroy();
  });
}

test("release latches, Escape closes synchronously with reduced motion", async () => {
  const { send, actions, area, win, doc, app } = await mount("touch");
  await wait(355);
  send("pointerup");
  send("click");
  assert.ok(doc.querySelector(".n-hold-menu"));
  win.dispatchEvent(new FakeEvent("keydown", { key: "Escape", stopImmediatePropagation() {} }));
  assert.equal(doc.querySelector(".n-hold-menu"), null);
  assert.equal(actions.length, 0);
  assert.equal(area.value, "body text");
  app.destroy();
});

test("movement beyond slop cancels even if released over the button", async () => {
  const { send, actions, button, app } = await mount("mouse");
  send("pointermove", 11);
  send("pointerup");
  send("click");
  assert.equal(button.hasAttribute("data-charging"), false);
  assert.equal(actions.length, 0);
  app.destroy();
});

test("release outside abandons the selection without losing text", async () => {
  const { send, actions, area, doc, app } = await mount("touch");
  await wait(355);
  send("pointermove", 30);
  send("pointerup", 75);
  send("click");
  assert.equal(doc.querySelector(".n-hold-menu"), null);
  assert.equal(actions.length, 0);
  assert.equal(area.value, "body text");
  app.destroy();
});

test("a short press keeps the default action", async () => {
  const { send, actions, app } = await mount("mouse");
  send("pointerup");
  send("click");
  assert.equal(actions.length, 1);
  assert.equal(actions[0].action_id, "post");
  app.destroy();
});

test("a latched row dispatches on a later tap", async () => {
  const { send, actions, doc, app } = await mount("touch");
  await wait(355);
  send("pointerup");
  send("click");
  doc.querySelector(".n-hold-menu button").click();
  assert.equal(actions.length, 1);
  assert.equal(actions[0].action_id, "alternative");
  app.destroy();
});
