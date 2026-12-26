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

test("draft replies prepend text and media, deduplicate and submit removable files", async (t) => {
  const { win, doc } = installFakeDom();
  const field_id = "message";
  const send = { type: "action_button", id: "submit", action_id: "send", variant: "circle_send", field_ids: [field_id] };
  const transport = fakeTransport({ root: {
    type: "composer", field_id, action_id: "send", attachment_scope: "thread", supports_attachments: true,
    bottom_left: [], bottom_right: [send],
  } });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const file = { id: "f", name: "plan.txt", size_bytes: 4, mime_type: "text/plain" };
  const image = { ...file, id: "i", name: "a.png", mime_type: "image/png", data_base64: "YWJjZA==" };
  const clip = { ...image, id: "audio", name: "voice.wav", mime_type: "audio/wav" };
  const draft = { field_id, text: "old", images: [image], attachments: [file], audio: [clip] };
  let accepted = false;
  transport.dispatchAction = async (req) => {
    transport.actions.push(req);
    return req.action_id === "edit" ? { ok: true, data: { composer_draft: draft } } : { ok: accepted };
  };
  const edit = () => app.dispatch({ surface_id: "row", action_id: "edit", service: "fixture.ui", plugin_id: "", payload: {} });
  const revoke = t.mock.method(URL, "revokeObjectURL", () => {});
  await edit();
  win.flushFrames();
  const area = root.querySelector(".n-composer-input");
  assert.equal(area.value, "old");
  assert.equal(doc.activeElement, area);
  assert.equal(root.querySelector(".n-tray-open img").getAttribute("src"), "data:image/png;base64,YWJjZA==");
  draft.text = "first";
  draft.attachments = [{ ...file, id: "other" }, file];
  await edit();
  win.flushFrames();
  assert.equal(area.value, "first\n\nold");
  assert.equal(root.querySelectorAll(".n-tray-open").length, 1);
  assert.equal(root.querySelectorAll(".n-tray-file").length, 2);
  root.querySelector(".n-btn-circle-send").click();
  await tick();
  await tick();
  win.flushFrames();
  assert.deepEqual(transport.actions.at(-1).payload.audio, [clip]);
  assert.deepEqual(transport.actions.at(-1).payload.attachments, draft.attachments);
  assert.equal(root.querySelectorAll(".n-tray-file").length, 2);
  accepted = true;
  root.querySelector(".n-voice-pill button").click();
  root.querySelector(".n-tray-file").click();
  root.querySelector(".n-tray-remove").click();
  win.flushFrames();
  assert.equal(revoke.mock.calls.length, 0);
  area.value = "";
  area.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  area.dispatchEvent(new FakeEvent("keydown", { key: "Enter", bubbles: true }));
  await tick();
  assert.deepEqual(transport.actions.at(-1).payload, { text: "", attachments: [file] });
  app.destroy();
});

test("scoped composer accepts arbitrary files, reserves slots and sends only completed refs", async () => {
  const { win, doc } = installFakeDom();
  const send = { type: "action_button", id: "submit", action_id: "send", variant: "circle_send", field_ids: ["msg"] };
  const transport = fakeTransport({ root: {
    type: "composer", field_id: "msg", action_id: "send", attachment_scope: "thread",
    supports_attachments: false, bottom_right: [send],
  } });
  const refs = [];
  const gate = Promise.withResolvers();
  transport.uploadFile = async (file, scope) => {
    assert.equal(scope, "thread");
    const ref = { id: String(refs.length), name: file.name, mime_type: file.type, size_bytes: file.size };
    refs.push(ref);
    await gate.promise;
    return ref;
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const area = root.querySelector(".n-composer-input");
  const input = root.querySelector(".n-file-input");
  assert.ok(!input.hasAttribute("accept"));
  assert.ok(!root.querySelector(".n-attach").hasAttribute("disabled"));
  input.files = [new File([], ".env"), {name: "too-big", size: 50 * 1024 * 1024 + 1}];
  input.dispatchEvent(new FakeEvent("change"));
  const zip = {name: "雪.zip", type: "application/zip", size: 8_400_000};
  area.dispatchEvent(new FakeEvent("paste", {clipboardData: {files: [zip]}}));
  const files = Array.from({length: 9}, (_, i) => ({ name: "raw" + i, size: 50 * 1024 * 1024, type: "weird/custom" }));
  root.querySelector(".n-composer").dispatchEvent(new FakeEvent("drop", {dataTransfer: {files}}));
  assert.deepEqual([...app.state.uploading.values()], [10]);
  area.value = "inspect";
  area.dispatchEvent(new FakeEvent("input", {bubbles: true}));
  const enter = () => area.dispatchEvent(new FakeEvent("keydown", {key: "Enter", bubbles: true}));
  enter();
  root.querySelector(".n-btn-circle-send").dispatchEvent(new FakeEvent("click"));
  assert.equal(transport.actions.length, 0);
  gate.resolve();
  await tick();
  win.flushFrames();
  assert.equal(app.state.uploading.size, 0);
  assert.deepEqual(refs.map((ref) => ref.name), [".env", "雪.zip", ...files.slice(0, 8).map((file) => file.name)]);
  enter();
  await tick();
  assert.deepEqual(transport.actions[0].payload, {text: "inspect", attachments: refs});
  app.destroy();
});
