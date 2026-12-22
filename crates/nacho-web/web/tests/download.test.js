import { test } from "node:test";
import assert from "node:assert/strict";
import { boot, saveDownload } from "../app.js";
import { openDownload } from "../downloads.js";
import { installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

test("download saves binary data as a file, not active content", async (t) => {
  const request = { name: "plot.png", id: "output" };
  const data = { download: { file: { ...request, size_bytes: 2 }, bytes_base64: "/wA=" } };
  const events = [];
  const link = { click: () => events.push("click"), remove: () => events.push("remove") };
  const doc = { createElement: () => link, body: { appendChild: () => events.push("append") } };
  let blob;
  t.mock.method(URL, "createObjectURL", (file) => { blob = file; return "blob:test"; });
  t.mock.method(URL, "revokeObjectURL", (url) => events.push(url));
  t.mock.method(globalThis, "setTimeout", (callback) => callback());
  saveDownload(doc, request, data);
  assert.equal(link.download, "plot.png");
  assert.equal(link.href, "blob:test");
  assert.equal(blob.type, "application/octet-stream");
  assert.deepEqual(new Uint8Array(await blob.arrayBuffer()), Uint8Array.of(255, 0));
  assert.deepEqual(events, ["append", "click", "remove", "blob:test"]);
});

test("download rejects mismatched, unsafe or incomplete responses", () => {
  const request = { name: "report.csv", id: "file" };
  for (const change of [{ id: "other" }, { name: "../report.csv" }, { size_bytes: 3 }]) {
    const file = { ...request, size_bytes: 2, ...change };
    const data = { download: { file, bytes_base64: "/wA=" } };
    assert.throws(() => saveDownload({}, request, data), /Invalid|Incomplete/);
  }
});

test("large HTTPS files go to the browser download manager without a Blob", t => {
  const request = { name: "video.mp4", id: "output" };
  const file = { ...request, size_bytes: 500 * 1024 * 1024 };
  const url = "https://example.test/download/opaque";
  const download = { file, download_url: url };
  let clicked = 0;
  const link = { click: () => clicked++, remove() {} };
  const doc = { createElement: () => link, body: { appendChild() {} } };
  t.mock.method(URL, "createObjectURL", () => assert.fail("buffered a remote file"));
  saveDownload(doc, request, { download });
  assert.equal(link.href, url);
  assert.equal(link.download, file.name);
  assert.equal(link.rel, "noopener noreferrer");
  for (const bad of ["javascript:alert(1)", "http://example.test/", "https://user:pass@example.test/"]) {
    assert.throws(() => saveDownload(doc, request, {download: {...download, download_url: bad}}));
  }
  file.size_bytes = 512 * 1024 * 1024 + 1;
  assert.throws(() => saveDownload(doc, request, {download}));
  assert.equal(clicked, 1);
});

test("thumbnail, Open and Download use the same reference but only Download saves", async (t) => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const links = [];
  const create = doc.createElement.bind(doc);
  t.mock.method(doc, "createElement", (tag) => {
    const el = create(tag);
    if (tag === "img") Object.assign(el, { isConnected: true, decode: async () => {} });
    if (tag === "a") el.click = () => links.push(el.download);
    return el;
  });
  t.mock.method(globalThis, "setTimeout", (fn, delay) => delay === 30000 ? fn() : setImmediate(fn));
  const file = { id: "output", name: "test.png", mime_type: "image/png", size_bytes: 2 };
  const routing = { service: "test", plugin_id: "plugin", payload: { ...file, session_id: "original" } };
  const transport = fakeTransport({ root: {
    type: "box", children: [
      { type: "image", id: "thumb", alt: file.name, width: 44, height: 44, lightbox: true,
        source: { kind: "download", ...routing } },
      { type: "action_button", id: "open", variant: "split_primary", label: "Open", action_id: "open_download", ...routing },
      { type: "dropdown", id: "menu", label: "More options", variant: "split_menu",
        items: [{ id: "save", label: "Download", action_id: "download_file", ...routing }] },
    ],
  } });
  transport.dispatchAction = async (req) => {
    transport.actions.push(req);
    return { ok: true, data: { download: { file, bytes_base64: "/wA=" } } };
  };
  const app = boot(transport, { root, window: win });
  const flush = async () => { await tick(); win.flushFrames(); };
  await flush();
  await flush();
  assert.equal(root.querySelector(".n-img-el").src, "data:image/png;base64,/wA=");
  app.render();
  assert.equal(transport.actions.length, 1);
  assert.equal(app.state.lightbox, null);
  for (const selector of [".is-zoomable", ".n-btn-split-primary"]) {
    root.querySelector(selector).click();
    await flush();
    assert.equal(app.state.lightbox.entries[0].name, file.name);
    assert.equal(app.state.lightbox.entries[0].sizeBytes, 2);
    root.querySelector(".n-lightbox-close").click();
    await flush();
  }
  assert.deepEqual(links, []);
  root.querySelector(".n-btn-split-menu").click();
  win.flushFrames();
  root.querySelector(".n-menu-item").click();
  await flush();
  assert.deepEqual(links, [file.name]);
  assert.equal(app.state.lightbox, null);
  assert.equal(transport.actions.at(-1).action_id, "download_file");
  for (const req of transport.actions) assert.deepEqual(req.payload, routing.payload);
  app.destroy();
});

test("Open handles signed images, decode failures, and oversized or unsafe responses", async () => {
  const file = { id: "file", name: "chart.webp", mime_type: "image/webp", size_bytes: 12 };
  const url = "https://example.test/ticket";
  const download = { file, download_url: url };
  let fail = false;
  const opened = [];
  const saved = [];
  const doc = { createElement: (tag) => tag === "img"
    ? { decode: async () => { if (fail) throw new Error("bad image"); } }
    : { click() { saved.push(this.download); }, remove() {} },
    body: { appendChild() {} } };
  const open = () => openDownload(doc, { payload: { ...file } }, { download }, {
    openLightbox: ([entry]) => opened.push(entry.src),
  });
  await open();
  fail = true;
  await open();
  fail = false;
  file.size_bytes = 12 * 1024 * 1024;
  await open();
  file.mime_type = "text/html";
  file.size_bytes = 12;
  await open();
  download.download_url = "javascript:alert(1)";
  await assert.rejects(open(), /Unsafe/);
  assert.deepEqual(opened, [url]);
  assert.deepEqual(saved, [file.name, file.name, file.name]);
});
