import { test } from "node:test";
import assert from "node:assert/strict";
import { saveDownload } from "../app.js";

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
