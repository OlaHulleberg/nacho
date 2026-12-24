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

test("pending choices survive unrelated refreshes and stale completions, then roll back to the latest host view", async () => {
  const items = ["A", "B", "C"].map((id) => ({
    id, label: id, active: id === "A", service: "ui", action_id: "pick", plugin_id: "", payload: { id },
  }));
  const snapshot = { root: { type: "dropdown", id: "choices", label: "A", items } };
  const { app, root, win, transport } = await mount(snapshot);
  const choices = [Promise.withResolvers(), Promise.withResolvers()];
  transport.dispatchAction = (req) => choices[req.surface_id === "B" ? 0 : 1].promise;
  const choose = (i) => app.dispatch({ ...items[i], surface_id: items[i].id });
  const trigger = () => {
    win.flushFrames();
    return root.querySelector(".n-dd-trigger").textContent;
  };
  const first = choose(1);
  assert.equal(trigger(), "B");
  const second = choose(2);
  assert.equal(trigger(), "C");
  snapshot.root.label = "Updated";
  await app.refresh();
  choices[0].reject(new Error("offline"));
  assert.equal(await first, false);
  assert.equal(trigger(), "C");
  choices[1].resolve({ ok: false, message: "Unavailable" });
  assert.equal(await second, false);
  assert.equal(trigger(), "Updated");
  app.destroy();
});

test("dismissal and navigation are immediate, scoped and reversible", async () => {
  const target = { service: "ui", plugin_id: "p", action_id: "dismiss" };
  const modal = (id) => ({ type: "overlay", id, dismiss: target, children: [
    { type: "action_button", id: id + "-close", ...target, label: id },
  ] });
  const style = { key: "page", action_preview: { kind: "navigate", on: [{ service: "ui", action_id: "go" }],
    placeholder: { type: "text", value: "Opening" } } };
  const snapshot = { root: { type: "column", children: [
    { type: "box", style, children: [{ type: "text", value: "Current" }] }, modal("first"), modal("second"),
  ] } };
  const { app, root, win, transport } = await mount(snapshot);
  const dismiss = Promise.withResolvers();
  transport.dispatchAction = () => dismiss.promise;
  const pending = app.dispatch({ ...target, surface_id: "second-close" });
  win.flushFrames();
  assert.deepEqual(root.querySelectorAll(".n-overlay").map((el) => el.textContent), ["first"]);
  dismiss.resolve({ ok: false });
  await pending;
  win.flushFrames();
  assert.equal(root.querySelectorAll(".n-overlay").length, 2);
  const move = Promise.withResolvers();
  transport.dispatchAction = () => move.promise;
  const navigating = app.dispatch({ ...target, action_id: "go", surface_id: "item" });
  win.flushFrames();
  assert.match(root.textContent, /Opening/);
  assert.doesNotMatch(root.textContent, /Current/);
  snapshot.root.children[0] = { type: "text", value: "Destination" };
  move.resolve({ ok: true });
  await navigating;
  win.flushFrames();
  assert.match(root.textContent, /Destination/);
  app.destroy();
});

test("an attachment appears before decoding, cannot be sent early, and a failed read rolls back", async (t) => {
  const readers = [];
  t.after(() => { delete globalThis.FileReader; });
  globalThis.FileReader = class { readAsDataURL() { readers.push(this); } };
  const { app, root, win, transport, paint } = await mount({ root: composer });
  const drop = (name) => {
    const files = [new File(["x"], name, { type: "image/png" })];
    root.querySelector(".n-composer").dispatchEvent(new FakeEvent("drop", { dataTransfer: { files } }));
    win.flushFrames();
  };
  drop("one.png");
  drop("two.png");
  assert.equal(root.querySelectorAll(".n-tray-thumb").length, 2);
  edit(root.querySelector("textarea"), "draft");
  root.querySelector(".n-btn-circle-send").click();
  root.querySelector("textarea").dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
  assert.equal(transport.actions.length, 0);
  readers[0].onerror();
  readers[1].result = "data:image/png;base64,eA==";
  readers[1].onload();
  await paint();
  assert.equal(root.querySelectorAll(".n-tray-thumb").length, 1);
  root.querySelector(".n-btn-circle-send").click();
  assert.deepEqual(transport.actions[0].payload.images.map((i) => i.data_base64), ["eA=="]);
  await paint();
  app.destroy();
});

test("follow-up previews use the submitted text and restore the draft immediately on rejection", async () => {
  const submit_preview = {
    service: "", action_id: "submit", field_id: "body", text_id: "preview", skip_prefix: "/",
    replacement: { type: "selectable_text", id: "preview", value: "" },
  };
  const snapshot = { root: { type: "column", children: [{ type: "box", style: { submit_preview } }, composer] } };
  const { app, root, win, transport, paint } = await mount(snapshot);
  const request = Promise.withResolvers();
  transport.dispatchAction = () => request.promise;
  transport.fetchSnapshot = () => new Promise(() => {});
  edit(root.querySelector("textarea"), "follow-up");
  root.querySelector(".n-btn-circle-send").click();
  win.flushFrames();
  assert.match(root.textContent, /follow-up/);
  assert.equal(root.querySelector("textarea").value, "");
  request.resolve({ ok: false });
  await paint();
  assert.doesNotMatch(root.textContent, /follow-up/);
  assert.equal(root.querySelector("textarea").value, "follow-up");
  app.destroy();
});
