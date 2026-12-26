import { test } from "node:test";
import assert from "node:assert/strict";
import { saveDownload } from "../app.js";
import { openDownload } from "../downloads.js";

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

test("inline previews accept large images, not equally large files", async () => {
  const file = { id: "big", name: "big.png", mime_type: "image/png", size_bytes: 5 * 1024 * 1024 };
  const download = { file, bytes_base64: Buffer.alloc(file.size_bytes).toString("base64") };
  const doc = { createElement: () => ({ decode: async () => {} }) };
  const previews = [];
  const open = () => openDownload(doc, { payload: file }, { download }, { openLightbox: ([entry]) => previews.push(entry) });
  await open();
  assert.equal(previews[0].sizeBytes, file.size_bytes);
  file.mime_type = "application/octet-stream";
  await assert.rejects(open(), /Invalid/);
});
