import { test } from "node:test";
import assert from "node:assert/strict";
import { boot } from "../app.js";
import { nextChange, validAtlas } from "../render/content.js";
import { handleDropdownKey } from "../render/dropdown.js";
import { codeBlock } from "../markdown.js";
import { createClientState, fieldState, takeDrafts } from "../state.js";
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

test("touch feedback tracks the held button without firing or trapping a cancelled tap", async () => {
  const { app, root, transport } = await mount({ root: composer });
  const button = root.querySelector(".n-attach");
  const target = button.children[0];
  const touch = (type, pointerType = "touch") =>
    target.dispatchEvent(new FakeEvent(type, { bubbles: true, pointerType, isPrimary: true }));
  touch("pointerdown", "mouse");
  assert.equal(button.hasAttribute("data-touch-press"), false);
  for (const end of ["pointerup", "pointercancel", "lostpointercapture"]) {
    touch("pointerdown");
    assert.equal(button.hasAttribute("data-touch-press"), true);
    touch(end);
    assert.equal(button.hasAttribute("data-touch-press"), false);
  }
  assert.equal(transport.actions.length, 0);
  app.destroy();
  touch("pointerdown");
  assert.equal(button.hasAttribute("data-touch-press"), false);
});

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

test("explicit loading blocks every variant and preserves its accessible name", async () => {
  const variants = ["primary", "secondary", "ghost", "danger", "icon", "compact_icon",
    "split_primary", "split_menu", "circle_send", "circle_stop"];
  const children = variants.map((variant) => ({
    type: "action_button", variant, id: variant, action_id: variant, loading: true,
    ...(variant.includes("icon") ? { icon: "plus", tooltip: "Add" }
      : variant.startsWith("circle") ? {} : { label: "Save", tooltip: "Save changes" }),
  }));
  const { app, root, transport } = await mount({ root: { type: "column", children } });
  for (const child of children) {
    const button = root.querySelector(`[data-surface-id="${child.id}"]`);
    const name = child.label ?? child.tooltip ?? (child.variant === "circle_send" ? "Send" : "Stop");
    assert.equal(button.getAttribute("aria-label"), name);
    assert.equal(button.getAttribute("aria-busy"), "true");
    assert.equal(button.getAttribute("disabled"), "");
    assert.ok(button.classList.contains("is-spinning"));
    assert.ok(button.querySelector(".n-btn-glyph"));
    button.click();
  }
  assert.equal(transport.actions.length, 0);
  app.destroy();
});

test("failed dispatch retains image ownership and never resurrects superseded text", () => {
  const state = createClientState();
  state.composerSupports.set("a", true);
  const draft = fieldState(state, "a");
  draft.value = "first";
  const image = { attachment: { id: "one" }, url: "" };
  state.attachments.set("a", [image]);
  const first = takeDrafts(state, ["a"]);
  draft.value = "second";
  const second = takeDrafts(state, ["a"]);
  first(false);
  assert.equal(draft.value, "");
  second(false);
  assert.equal(draft.value, "second");
  assert.deepEqual(state.attachments.get("a"), [image]);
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

test("dropdown arrows skip disabled choices in both directions without committing", () => {
  const state = createClientState();
  state.dropdown = { id: "choice", query: "", highlight: 0 };
  const node = { id: "choice", items: [{ label: "A" }, { label: "B", disabled: true }, { label: "C" }] };
  const ctx = { state, requestRender() {} };
  handleDropdownKey(node, ctx, new FakeEvent("keydown", { key: "ArrowDown" }));
  assert.equal(state.dropdown.highlight, 2);
  handleDropdownKey(node, ctx, new FakeEvent("keydown", { key: "ArrowUp" }));
  assert.equal(state.dropdown.highlight, 0);
});

test("a rejected copy clears an earlier success and selects the visible code", async () => {
  const { doc, win } = installFakeDom();
  const button = doc.createElement("button");
  button.classList.add("is-copied");
  button.isConnected = true;
  const code = doc.createElement("code");
  code.textContent = "sample";
  const block = doc.createElement("div");
  block.className = "n-code";
  block.appendChild(button);
  block.appendChild(code);
  let selected;
  win.getSelection = () => ({ selectAllChildren: (el) => { selected = el; } });
  const fence = codeBlock("sample", "", async () => { throw new Error("denied"); });
  await fence.children[0].children[1].on.click({ currentTarget: button });
  assert.equal(button.classList.contains("is-copied"), false);
  assert.equal(selected, code);
});

const frame = { x: 1, y: 0, atlas_x: 0, atlas_y: 0, width: 1, height: 1 };
const atlas = {
  source_width: 2, source_height: 1, atlas_width: 1, atlas_height: 1, rgba_base64: "/wAA/w==",
  frames: [frame], timeline: [{ hold_ms: 2400 }, { frame: 0, hold_ms: 160 }],
};

test("image patch validation rejects unknown fields, oversized grids, invalid pixels and bounds", () => {
  assert.equal(validAtlas(atlas), true);
  for (const change of [
    { unknown: true }, { frames: [null] }, { frames: [{ ...frame, extra: 1 }] },
    { frames: [{ ...frame, x: 2 }] }, { frames: [{ ...frame, atlas_x: 1 }] },
    { frames: [{ ...frame, width: 0 }] }, { frames: Array(17).fill(frame) },
    { source_width: 65536 }, { source_width: 1024, source_height: 1024 },
    { rgba_base64: "/wAA/x==" }, { rgba_base64: "/w A/w==" }, { rgba_base64: "/wAA/w" },
    { timeline: [] }, { timeline: [{ hold_ms: 99 }] }, { timeline: [{ hold_ms: 100, frame: 1 }] },
    { timeline: [{ hold_ms: 100, extra: 1 }] }, { timeline: [{ hold_ms: 29901 }, { hold_ms: 100 }] },
  ]) assert.equal(validAtlas({ ...atlas, ...change }), false, JSON.stringify(change));
});

test("atlas scheduling coalesces unchanged holds across loop boundaries", () => {
  const holds = [{ hold_ms: 300 }, { frame: 0, hold_ms: 160 }, { frame: null, hold_ms: 400 }];
  assert.deepEqual(nextChange(holds, 2), { index: 1, delay: 700 });
  assert.deepEqual(nextChange(holds, 1), { index: 2, delay: 160 });
  assert.equal(nextChange([{ hold_ms: 5000 }, { frame: null, hold_ms: 200 }], 0), null);
});
