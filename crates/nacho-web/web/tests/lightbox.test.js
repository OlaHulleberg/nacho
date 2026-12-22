import assert from "node:assert/strict";
import { test } from "node:test";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";
import { LightboxViewport, lightboxKey, wheelFactor } from "../lightbox.js";
import { lightbox, lightboxCommand } from "../render/lightbox.js";
import { patchChildren } from "../render/index.js";
import { FakeEvent, installFakeDom } from "./fake-dom.js";

const center = { x: 0, y: 0 };

function viewport(width = 4000, height = 3000) {
  const view = new LightboxViewport();
  view.width = width;
  view.height = height;
  view.resize(1000, 750);
  return view;
}

test("Fit, actual size and wheel zoom use absolute scale and keep the cursor anchored", () => {
  const view = viewport();
  assert.equal(view.scale, 0.25);
  view.command("actual");
  assert.equal(view.scale, 1);
  view.command("fit");
  const cursor = { x: -125, y: 50 };
  view.zoomAt(1, cursor);
  assert.deepEqual(view.pan, { x: 375, y: -150 });
  view.zoomAt(2, cursor);
  assert.deepEqual(view.pan, { x: 875, y: -350 });
  view.zoomAt(99);
  assert.equal(view.scale, 8);
  view.zoomAt(-1);
  assert.equal(view.scale, 0.25);
  assert.deepEqual(view.pan, center);
  assert.equal(wheelFactor(-48, 0, 750), 1.25);
  assert.equal(wheelFactor(3, 1, 750), 0.8);
  assert.equal(wheelFactor(-1, 2, 750), 1.25 ** 2);
});

test("small pictures are sharp, double-click pans at twice Fit and reverses immediately at limits", () => {
  const view = viewport(270, 55);
  assert.equal(view.scale, 1);
  view.toggle({ x: 20, y: 10 });
  assert.equal(view.scale, 2);
  assert.deepEqual(view.pan, { x: -20, y: -10 });
  view.press(1, center, false);
  view.move(1, { x: 500, y: 500 });
  assert.deepEqual(view.pan, { x: 135, y: 27.5 });
  view.move(1, { x: 499, y: 498 });
  assert.deepEqual(view.pan, { x: 134, y: 25.5 });
  assert.equal(view.release(1, { x: -400, y: 0 }), null);
  view.toggle(center);
  assert.equal(view.scale, 1);
  assert.deepEqual(view.pan, center);
});

test("resize recomputes Fit but preserves explicit scale and clamps overlap", () => {
  const view = viewport(4000, 400);
  view.resize(2000, 750);
  assert.equal(view.scale, 0.5);
  view.zoomAt(2);
  view.setPan(1e6, -1e6);
  assert.deepEqual(view.pan, { x: 3000, y: -137.5 });
  view.resize(4000, 2000);
  assert.equal(view.scale, 2);
  assert.equal(view.pan.x, 2000);
  view.command("actual");
  view.resize(1000, 750);
  assert.equal(view.scale, 1);
  view.zoomAt(0.5);
  view.resize(4000, 750);
  assert.equal(view.scale, 1);
  assert.deepEqual(view.pan, center);
  const broken = viewport(0, 0);
  broken.command("in");
  assert.equal(broken.ready, false);
  assert.equal(broken.scale, 1);
});

test("backdrop dismissal checks both ends, distance and cancellation", () => {
  const view = viewport(100, 100);
  const start = { x: 51, y: 0 };
  view.press(1, start, false);
  assert.equal(view.release(1, { x: 49, y: 0 }), null);
  view.press(1, start, false);
  view.move(1, { x: 55, y: 0 });
  assert.equal(view.release(1, start), null);
  view.press(1, start, false);
  view.cancel();
  assert.equal(view.release(1, start), null);
  view.press(1, start, false);
  assert.equal(view.release(1, { x: 53, y: 2 }), "close");
});

test("a moving pinch midpoint keeps the other finger anchored and cancels swipe", () => {
  const view = viewport();
  const left = { x: -100, y: 0 };
  const right = { x: 100, y: 0 };
  view.press(1, left, true);
  view.press(2, right, true);
  view.move(2, { x: 300, y: 0 });
  assert.equal(view.scale, 0.5);
  assert.deepEqual(view.pan, { x: 100, y: 0 });
  view.move(2, right);
  assert.equal(view.scale, view.fit);
  assert.equal(view.release(2, right), null);
  assert.equal(view.release(1, right), null);
  view.press(1, left, true);
  assert.equal(view.release(1, right), "prev");
  view.press(1, right, true);
  assert.equal(view.release(1, left), "next");
  view.command("in");
  view.press(1, left, true);
  assert.equal(view.release(1, right), null);
});

test("keyboard actions respect platform shortcuts and wrap the gallery in Fit", () => {
  for (const [key, command] of Object.entries({
    Escape: "close", ArrowLeft: "prev", ArrowRight: "next", "+": "in", "=": "in", "-": "out", 0: "fit", 1: "actual",
  })) {
    assert.equal(lightboxKey({ key }), command);
    for (const modifier of ["metaKey", "altKey", "ctrlKey"]) assert.equal(lightboxKey({ key, [modifier]: true }), null);
  }
  assert.equal(lightboxKey({ key: "=", shiftKey: true }), "in");
  const box = { entries: [{}, {}, {}], index: 0, view: viewport() };
  const ctx = { state: { lightbox: box }, requestRender() {} };
  lightboxCommand(ctx, "actual");
  box.view.press(7, center, true);
  lightboxCommand(ctx, "prev");
  assert.equal(box.index, 2);
  assert.equal(box.view.dragging, false);
  assert.equal(box.view.zoom, null);
  lightboxCommand(ctx, "next");
  assert.equal(box.index, 0);
});

test("cached dimensions, wheel, navigation, stale loads and cleanup through the overlay", () => {
  const { win, doc } = installFakeDom();
  const create = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = create(tag);
    if (tag === "img") Object.assign(el, { complete: true, naturalWidth: 4000, naturalHeight: 3000 });
    return el;
  };
  const box = {
    entries: [{ src: "a", name: "a.png", sizeBytes: 5000 }, { src: "b", name: "b.png" }],
    index: 0, view: new LightboxViewport(),
  };
  let renders = 0;
  const ctx = { state: { lightbox: box }, requestRender() { renders++; } };
  const render = () => patchChildren(doc.body, [lightbox(box, ctx)]);
  render();
  const root = doc.body.querySelector(".n-lightbox");
  const stage = root.querySelector(".n-lightbox-stage");
  const image = stage.querySelector("img");
  const label = root.querySelector(".n-lightbox-actual");
  assert.equal(box.view.width, 4000);
  assert.equal(image.getAttribute("draggable"), "false");
  Object.assign(stage, { clientWidth: 1000, clientHeight: 750 });
  image.dispatchEvent(new FakeEvent("load"));
  win.flushFrames();
  assert.equal(label.textContent, "25%");
  assert.equal(root.querySelector(".n-lightbox-details").textContent, " · 4000 × 3000 · 5 KB · 1 / 2");
  const wheel = new FakeEvent("wheel", { deltaY: -48, deltaMode: 0, clientX: 0, clientY: 0 });
  root.dispatchEvent(wheel);
  assert.ok(wheel.defaultPrevented);
  win.flushFrames();
  assert.equal(label.textContent, "31%");
  label.click();
  win.flushFrames();
  assert.equal(label.textContent, "100%");
  const captured = new Set();
  root.setPointerCapture = (id) => captured.add(id);
  root.hasPointerCapture = (id) => captured.has(id);
  root.releasePointerCapture = (id) => captured.delete(id);
  const pointer = (type, clientX) => root.dispatchEvent(new FakeEvent(type, {
    button: 0, buttons: 1, pointerId: 3, pointerType: "mouse", clientX, clientY: 0,
  }));
  pointer("pointerdown", 0);
  assert.ok(captured.has(3));
  pointer("pointermove", 100);
  pointer("pointermove", 120);
  win.flushFrames();
  assert.equal(box.view.pan.x, 120);
  assert.equal(root.dataset.dragging, "true");
  assert.equal(stage.querySelector(".n-lightbox-frame").style.transform, "translate3d(-1380px, -1125px, 0) scale(1)");
  win.dispatchEvent(new FakeEvent("blur"));
  win.flushFrames();
  assert.equal(root.dataset.dragging, "false");
  assert.equal(captured.size, 0);
  assert.equal(renders, 0);
  render();
  assert.equal(root.listeners.get("wheel").size, 1);
  root.querySelector(".n-lightbox-next").click();
  render();
  image.naturalWidth = 1;
  image.dispatchEvent(new FakeEvent("load"));
  win.flushFrames();
  assert.equal(label.textContent, "25%");
  assert.equal(box.view.width, 4000);
  root.querySelector(".n-lightbox-close").click();
  assert.equal(ctx.state.lightbox, null);
  assert.equal(root.listeners.get("wheel").size, 0);
  assert.equal(win.listeners.get("blur").size, 0);
});

test("history gallery thumbnails open the selected upload with zoom, pan and navigation", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const images = ["first.png", "second.png"].map((name, i) => ({
    id: `att_${i}`, name, mime_type: "image/png", size_bytes: 4, data_base64: "YWJjZA==",
  }));
  const snapshot = { root: { type: "image_gallery", id: "gallery", images, thumb_size: 72 } };
  const app = boot(fakeTransport(snapshot), { root, window: win });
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
  app.destroy();
});

test("opening from an image traps keyboard focus and Escape restores the opener", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const snapshot = { root: {
    type: "image", id: "photo", alt: "photo.png", lightbox: true,
    source: { kind: "base64", mime_type: "image/png", data_base64: "YWJjZA==" },
  } };
  const app = boot(fakeTransport(snapshot), { root, window: win });
  await tick();
  win.flushFrames();
  const opener = root.querySelector(".is-zoomable");
  opener.focus();
  opener.click();
  win.flushFrames();
  const close = root.querySelector(".n-lightbox-close");
  assert.equal(doc.activeElement, close);
  assert.equal(app.state.lightbox.entries[0].sizeBytes, 4);
  const stage = root.querySelector(".n-lightbox-stage");
  Object.assign(stage, { clientWidth: 1000, clientHeight: 750 });
  const image = stage.querySelector("img");
  Object.assign(image, { naturalWidth: 4000, naturalHeight: 3000 });
  image.dispatchEvent(new FakeEvent("load"));
  win.flushFrames();
  const key = (key, options) => {
    win.dispatchEvent(new FakeEvent("keydown", { key, ...options }));
    win.flushFrames();
  };
  key("1", { metaKey: true });
  assert.equal(app.state.lightbox.view.scale, 0.25);
  key("1");
  assert.equal(app.state.lightbox.view.scale, 1);
  key("0");
  assert.equal(app.state.lightbox.view.scale, 0.25);
  key("Escape");
  assert.equal(root.querySelector(".n-lightbox"), null);
  assert.equal(doc.activeElement, opener);
  app.destroy();
});
