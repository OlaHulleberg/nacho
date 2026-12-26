import assert from "node:assert/strict";
import { test } from "node:test";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";
import { FakeEvent, installFakeDom } from "./fake-dom.js";

const center = { x: 0, y: 0 };

async function gallery(t) {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const images = ["first.png", "second.png"].map((name, i) => ({
    id: `att_${i}`, name, mime_type: "image/png", size_bytes: 4, data_base64: "YWJjZA==",
  }));
  const snapshot = { root: { type: "image_gallery", id: "gallery", images, thumb_size: 72 } };
  const app = boot(fakeTransport(snapshot), { root, window: win });
  t.after(() => app.destroy());
  await tick();
  win.flushFrames();
  const thumbs = root.querySelectorAll(".n-thumb");
  assert.equal(thumbs.length, 2);
  assert.equal(thumbs[1].getAttribute("aria-label"), "Open second.png");
  thumbs[1].click();
  win.flushFrames();
  const box = app.state.lightbox;
  assert.equal(box.index, 1);
  assert.equal(box.entries[1].src, "data:image/png;base64,YWJjZA==");
  const stage = root.querySelector(".n-lightbox-stage");
  Object.assign(stage, { clientWidth: 1000, clientHeight: 750 });
  const image = stage.querySelector("img");
  Object.assign(image, { naturalWidth: 4000, naturalHeight: 3000 });
  image.dispatchEvent(new FakeEvent("load"));
  win.flushFrames();
  const context = (target = image) => {
    const event = new FakeEvent("contextmenu", { bubbles: true, clientX: 42, clientY: 51 });
    target.dispatchEvent(event);
    win.flushFrames();
    return event;
  };
  return { win, doc, root, app, box, stage, context };
}

test("history gallery thumbnails open the selected upload with zoom, pan and navigation", async (t) => {
  const { win, box } = await gallery(t);
  win.dispatchEvent(new FakeEvent("keydown", { key: "1" }));
  win.flushFrames();
  assert.equal(box.view.scale, 1);
  box.view.press(1, center, false);
  box.view.move(1, { x: 80, y: 30 });
  assert.deepEqual(box.view.pan, { x: 80, y: 30 });
  win.dispatchEvent(new FakeEvent("keydown", { key: "ArrowLeft" }));
  win.flushFrames();
  assert.equal(box.index, 0);
  assert.deepEqual(box.view.pan, center);
});

test("grouped previews reuse the loaded original while navigating", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const children = ["first.png", "second.png"].map((name) => ({
    type: "image", id: name, alt: name, width: 112, height: 112, lightbox: true,
    source: { kind: "download", service: "images", plugin_id: "viewer",
      payload: { id: name, name, mime_type: "image/png", size_bytes: 4 } },
  }));
  const transport = fakeTransport({ root: { type: "box", style: { lightbox_group: true }, children } });
  transport.dispatchAction = async (req) => {
    transport.actions.push(req);
    return { ok: true, data: { download: { file: req.payload, bytes_base64: "YWJjZA==" } } };
  };
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  for (const image of root.querySelectorAll("img")) image.isConnected = true;
  await tick();
  const thumbs = root.querySelectorAll(".n-thumb");
  assert.equal(thumbs.length, 2);
  assert.equal(thumbs[1].getAttribute("aria-label"), "Open second.png");
  thumbs[1].dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
  win.flushFrames();
  assert.equal(app.state.lightbox.index, 1);
  assert.equal(app.state.lightbox.entries[1].name, "second.png");
  assert.equal(app.state.lightbox.entries[1].sizeBytes, 4);
  assert.equal(app.state.lightbox.entries[1].src, "data:image/png;base64,YWJjZA==");
  win.dispatchEvent(new FakeEvent("keydown", { key: "ArrowLeft" }));
  win.flushFrames();
  assert.equal(app.state.lightbox.index, 0);
  assert.deepEqual(transport.actions.map((req) => req.action_id), ["download_file", "download_file"]);
  app.destroy();
});

test("image menu ignores the stage and dismisses before the lightbox", async (t) => {
  const { win, app, root, box, stage, context } = await gallery(t);
  assert.equal(context(stage).defaultPrevented, false);
  assert.equal(root.querySelector(".n-ctx"), null);
  assert.equal(context().defaultPrevented, true);
  assert.deepEqual(box.menu, { x: 42, y: 51 });
  assert.deepEqual(root.querySelectorAll(".n-ctx-item").map((row) => row.textContent), ["Copy image", "Save image…"]);
  root.querySelector(".n-menu-backdrop").click();
  win.flushFrames();
  assert.equal(root.querySelector(".n-ctx"), null);
  assert.equal(app.state.lightbox, box);
  context();
  const escape = () => {
    win.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
    win.flushFrames();
  };
  escape();
  assert.equal(app.state.lightbox, box);
  assert.equal(box.menu, null);
  escape();
  assert.equal(app.state.lightbox, null);
});

test("gallery navigation clears the image menu", async (t) => {
  const { win, box, root, context } = await gallery(t);
  context();
  win.dispatchEvent(new FakeEvent("keydown", { key: "ArrowLeft" }));
  win.flushFrames();
  assert.equal(box.index, 0);
  assert.equal(box.menu, null);
  assert.equal(root.querySelector(".n-ctx"), null);
});

test("Save image downloads the original bytes as binary", async (t) => {
  const { doc, box, root, context } = await gallery(t);
  box.entries[1].name = "../.te:st";
  let blob, link;
  doc.body.addEventListener("click", (event) => {
    if (event.target.tagName === "A") link = event.target;
  });
  t.mock.method(URL, "createObjectURL", (file) => { blob = file; return "blob:test"; });
  const timer = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (fn, ms) => ms === 30000 ? undefined : timer(fn, ms));
  context();
  root.querySelectorAll(".n-ctx-item")[1].click();
  assert.equal(box.menu, null);
  await tick();
  assert.equal(link.download, "test.png");
  assert.equal(link.href, "blob:test");
  assert.equal(blob.type, "application/octet-stream");
  assert.equal(await blob.text(), "abcd");
});

test("Copy image writes a PNG promise during the click and reports the result", async (t) => {
  const { win, app, root, box, context } = await gallery(t);
  win.isSecureContext = true;
  const writes = [];
  const clipboard = { write: async ([item]) => {
    writes.push(item.data);
    await item.data["image/png"];
    if (writes.length > 1) throw new Error("Denied");
  } };
  globalThis.ClipboardItem = class { constructor(data) { this.data = data; } };
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: clipboard });
  t.after(() => {
    delete globalThis.ClipboardItem;
    delete navigator.clipboard;
  });
  context();
  root.querySelector(".n-ctx-item").click();
  assert.equal(box.menu, null);
  assert.equal(writes.length, 1);
  const png = writes[0]["image/png"];
  assert.ok(png instanceof Promise);
  assert.equal((await png).type, "image/png");
  await tick();
  assert.equal(app.state.toasts.at(-1).message, "Copied to clipboard");
  context();
  root.querySelector(".n-ctx-item").click();
  await tick();
  assert.equal(app.state.toasts.at(-1).message, "Couldn't copy image.");
  assert.equal(app.state.toasts.at(-1).tone, "danger");
});

test("compact grouped image clicks open the original", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const image = { type: "image", id: "small", width: 24, height: 24, lightbox: true, fit: "cover",
    source: { kind: "base64", mime_type: "image/png", data_base64: "YWJjZA==" } };
  const app = boot(fakeTransport({ root: { type: "box", style: { lightbox_group: true }, children: [image] } }), { root, window: win });
  await tick();
  win.flushFrames();
  root.querySelector(".n-thumb").click();
  win.flushFrames();
  assert.equal(app.state.lightbox.entries[0].src, "data:image/png;base64,YWJjZA==");
  app.destroy();
});
