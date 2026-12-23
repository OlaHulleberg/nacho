import { test } from "node:test";
import assert from "node:assert/strict";
import { boot } from "../app.js";
import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

const composer = {
  type: "composer", field_id: "body", action_id: "submit", supports_attachments: true,
  bottom_right: [{ type: "action_button", variant: "circle_send", id: "send", field_ids: ["body"], action_id: "submit" }],
};

const conversation = (key) => ({
  type: "box", children: [
    { type: "scroll", id: "list", mode: "virtualized_tail", style: { key } },
    { type: "box", style: { key: "dock" }, children: [composer] },
  ],
});

async function mount(snapshot) {
  const { win, doc } = installFakeDom();
  const transport = fakeTransport(snapshot);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  const paint = async () => { await tick(); win.flushFrames(); };
  await paint();
  return { app, root, win, doc, transport, paint };
}

function edit(el, text) {
  el.value = text;
  el.setSelectionRange(1, 3);
  el.dispatchEvent(new FakeEvent("input"));
}

test("a reused composer isolates text, caret and pending images by list identity", async () => {
  const snapshot = { root: conversation("one") };
  const { app, root, paint, transport } = await mount(snapshot);
  const area = root.querySelector("textarea");
  edit(area, "alpha");
  const id = app.state.draftKeys.get("body");
  app.state.attachments.set(id, [{ attachment: { id: "one", name: "first" }, url: "" }]);
  snapshot.root = conversation("two");
  await app.refresh();
  await paint();
  assert.equal(root.querySelector("textarea"), area);
  assert.equal(area.value, "");
  assert.equal(root.querySelector(".n-tray"), null);
  edit(area, "bravo");
  root.querySelector(".n-btn-circle-send").click();
  await paint();
  assert.deepEqual(transport.actions.at(-1).payload, { fields: { body: "bravo" } });
  snapshot.root = conversation("one");
  await app.refresh();
  await paint();
  assert.deepEqual([area.value, area.selectionStart, area.selectionEnd], ["alpha", 1, 3]);
  assert.ok(root.querySelector(".n-tray"));
  app.destroy();
});

for (const button of [true, false]) {
  test(`rejected ${button ? "click" : "Enter"} restores a removed draft but respects subsequent edits`, async () => {
    const snapshot = { root: conversation("one") };
    const { app, root, paint, transport, win } = await mount(snapshot);
    for (const newer of [false, true]) {
      const request = Promise.withResolvers();
      transport.dispatchAction = () => request.promise;
      const area = root.querySelector("textarea");
      edit(area, "alpha");
      if (button) root.querySelector(".n-btn-circle-send").click();
      else area.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
      win.flushFrames();
      assert.equal(area.value, "");
      if (newer) edit(area, "newer");
      snapshot.root = { type: "text", value: "Elsewhere" };
      request.resolve({ ok: false });
      await paint();
      snapshot.root = conversation("one");
      await app.refresh();
      await paint();
      const restored = root.querySelector("textarea");
      assert.deepEqual([restored.value, restored.selectionStart, restored.selectionEnd], [newer ? "newer" : "alpha", 1, 3]);
    }
    app.destroy();
  });
}

test("send and stop block repeat clicks, including before the pending render", async () => {
  const stop = { type: "action_button", id: "stop", variant: "circle_stop", field_ids: ["body"], action_id: "stop" };
  const snapshot = { root: { ...composer, bottom_right: [...composer.bottom_right, stop] } };
  const { app, root, paint, transport, win } = await mount(snapshot);
  const area = root.querySelector("textarea");
  const send = root.querySelector(".n-btn-circle-send");
  assert.equal(send.getAttribute("aria-label"), "Send");
  assert.equal(send.getAttribute("aria-disabled"), "true");
  send.click();
  assert.equal(transport.actions.length, 0);
  for (const button of [send, root.querySelector(".n-btn-circle-stop")]) {
    const request = Promise.withResolvers();
    let calls = 0;
    transport.dispatchAction = () => { calls++; return request.promise; };
    edit(area, "hello");
    button.click();
    button.click();
    win.flushFrames();
    assert.equal(button.getAttribute("disabled"), "");
    assert.equal(button.getAttribute("aria-busy"), "true");
    assert.equal(button.classList.contains("is-spinning"), false);
    assert.equal(area.value, button === send ? "" : "hello");
    edit(area, "next message");
    button.click();
    assert.equal(calls, 1);
    request.resolve({ ok: true });
    await paint();
    assert.equal(button.hasAttribute("disabled"), false);
    assert.equal(area.value, "next message");
  }
  app.destroy();
});

test("nested modals focus useful controls, trap both directions and restore each opener", async () => {
  const open = { type: "action_button", id: "open", label: "Open" };
  const dialog = (id) => ({
    type: "overlay", id, dismiss: { service: "ui", action_id: id },
    children: [{ type: "action_button", id: "close", icon: "x" }, { type: "text_input", field_id: id }],
  });
  const snapshot = { root: { type: "column", children: [open] } };
  const { app, root, doc, win, paint, transport } = await mount(snapshot);
  const opener = root.querySelector("button");
  opener.focus();
  const refresh = async () => { await app.refresh(); await paint(); };
  snapshot.root.children.push(dialog("first"));
  await refresh();
  const outer = doc.activeElement;
  assert.equal(outer.getAttribute("data-field"), "first");
  snapshot.root.children.push(dialog("second"));
  await refresh();
  const inner = doc.activeElement;
  assert.equal(inner.getAttribute("data-field"), "second");
  win.dispatchEvent(new FakeEvent("keydown", { key: "Tab" }));
  assert.equal(doc.activeElement.getAttribute("aria-label"), "Close");
  win.dispatchEvent(new FakeEvent("keydown", { key: "Tab", shiftKey: true }));
  assert.equal(doc.activeElement, inner);
  win.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
  assert.equal(transport.actions.at(-1).action_id, "second");
  snapshot.root.children.pop();
  await refresh();
  assert.equal(doc.activeElement, outer);
  snapshot.root.children.pop();
  await refresh();
  assert.equal(doc.activeElement, opener);
  app.destroy();
});
