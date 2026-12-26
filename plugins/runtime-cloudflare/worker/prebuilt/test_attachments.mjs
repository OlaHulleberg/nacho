import assert from "node:assert/strict";
import { test } from "node:test";
import { createHash } from "node:crypto";
import { handleAttachment, storeContainerFile, importContainerFile } from "../attachments.mjs";

const owner = "a".repeat(64);
const token = "b".repeat(64);
const key = "nacho/outputs/v1/" + owner + "/" + "c".repeat(64);
const base = "https://worker.invalid/attachments/v1/" + owner;
const link = base + "/file/" + token;
const size = 500 * 1024 * 1024;

function environment(bucket, grant) {
  return {
    NACHO_STORAGE: bucket,
    NACHO_SESSION: {
      idFromString: id => id,
      get: id => ({
        fetch: async (url, init) => {
          assert.equal(url, "https://nacho.internal/internal/output-ticket");
          if (id !== owner || init.headers["x-output-ticket"] !== token) {
            return new Response(null, {status: 404});
          }
          return Response.json(grant);
        },
      }),
    },
  };
}

test("two sandboxes exchange private R2 snapshots with exact SHA-256 parity", async t => {
  globalThis.FixedLengthStream = class extends TransformStream { constructor() { super(); } };
  t.after(() => delete globalThis.FixedLengthStream);
  const digest = data => createHash("sha256").update(data).digest("hex");
  const objects = new Map();
  const bucket = {
    async put(key, stream) {
      objects.set(key, await new Response(stream).bytes());
    },
    async get(key) {
      const data = objects.get(key);
      return {size: data.length, etag: digest(data), body: new Response(data).body};
    },
  };
  const sandbox = files => ({async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/stream-file") {
      const data = files[(await request.json()).path];
      return new Response(data, {headers: {"content-length": data.length}});
    }
    assert.equal(url.pathname, "/import-file");
    const data = await request.bytes();
    assert.equal(request.headers.get("x-file-size"), String(data.length));
    files[url.searchParams.get("path")] = data;
    return new Response(null);
  }});
  const copy = async (from, to, path, dest, key) => {
    const response = await storeContainerFile(sandbox(from), bucket, Response.json({key, path}));
    assert.equal(response.status, 200);
    const object = {key, size_bytes: from[path].length, etag: digest(from[path])};
    const send = object => importContainerFile(sandbox(to), bucket, Response.json({object, path:dest}));
    assert.equal((await send({...object, etag:"stale"})).status, 404);
    assert.equal((await send({...object, size_bytes:object.size_bytes+1})).status, 404);
    assert.equal((await send({...object, key:"not-an-output"})).status, 404);
    assert.equal((await send(object)).status, 200);
    assert.equal(digest(to[dest]), digest(from[path]));
  };
  const judge = {input: Uint8Array.from({length: 8 * 1024 * 1024 + 301}, (_, i) => i)};
  const worker = {};
  await copy(judge, worker, "input", "private/a & b", key);
  worker.result = worker["private/a & b"].reverse();
  await copy(worker, judge, "result", "result.bin", key.replace(owner, token));
  assert.notEqual(digest(judge.input), digest(judge["result.bin"]));
});

function generated() {
  let left = size;
  return new ReadableStream({
    pull(controller) {
      if (!left) return controller.close();
      const chunk = new Uint8Array(128 * 1024);
      chunk[0] = 77;
      controller.enqueue(chunk);
      left -= chunk.length;
    },
  });
}

async function consume(stream) {
  let bytes = 0;
  for await (const chunk of stream) {
    assert.equal(chunk[0], 77);
    assert.ok(chunk.length <= 128 * 1024);
    bytes += chunk.length;
  }
  assert.equal(bytes, size);
}

test("500 MiB container-to-bucket and bucket-to-browser use streams", async t => {
  const grant = {name: "data (final).bin", read: {key, size_bytes: size, etag: "stored"}};
  const bucket = {
    async put(object, body) {
      assert.equal(object, key);
      await consume(body);
    },
    async get(object) {
      assert.equal(object, key);
      return {size, etag: "stored", httpEtag: '"stored"', body: generated()};
    },
  };
  const port = {fetch: async () => new Response(generated(), {headers: {"content-length": size}})};
  globalThis.FixedLengthStream = class extends TransformStream {
    constructor(length) {
      super();
      assert.equal(length, size);
    }
  };
  t.after(() => delete globalThis.FixedLengthStream);
  const result = await storeContainerFile(port, bucket, Response.json({key, path: "dist/data.bin"}));
  assert.equal(result.status, 200);
  const env = environment(bucket, grant);
  const download = await handleAttachment(new Request(link), env);
  assert.equal(download.headers.get("content-disposition"), "attachment; filename*=UTF-8''data%20%28final%29.bin");
  assert.equal(download.headers.get("content-length"), String(size));
  await consume(download.body);
  const invalid = new Request(link, {headers: {range: "bytes=" + size + "-"}});
  assert.equal((await handleAttachment(invalid, env)).status, 416);
  assert.equal((await handleAttachment(new Request(link.replace(token, owner)), env)).status, 404);
});

test("part grants can only write bounded parts to the pinned upload", async () => {
  let calls = 0;
  const bucket = {
    resumeMultipartUpload(object, id) {
      assert.equal(object, key);
      assert.equal(id, "only-this-upload");
      return {async uploadPart(number, body) {
        calls++;
        assert.equal(number, 1);
        assert.equal(await new Response(body).text(), "part");
        return {etag: "part-tag"};
      }};
    },
  };
  const env = environment(bucket, {write: {key, upload_id: "only-this-upload"}});
  const send = async (part, length) => handleAttachment(new Request(base + "/part/" + part, {
    method: "PUT", body: "part", headers: {authorization: "Bearer " + token, "content-length": length},
  }), env);
  assert.deepEqual(await (await send(1, 4)).json(), {etag: "part-tag"});
  assert.equal((await send(65, 4)).status, 413);
  assert.equal((await send(1, 8388609)).status, 413);
  assert.equal((await handleAttachment(new Request(link), env)).status, 404);
  assert.equal(calls, 1);
});

test("input tickets stream empty dotfiles and multipart binary objects without custom metadata", async () => {
  const key = "nacho/inputs/v1/" + owner + "/thread/file";
  for (const [name, size] of [[".env", 0], ["雪📦.zip", 8_400_000]]) {
    const data = Uint8Array.from({length: size}, (_, i) => i);
    const grant = {name, read: {key, size_bytes: size, etag: "stored"}};
    const bucket = {async get(id) {
      assert.equal(id, key);
      return {size, etag: "stored", httpEtag: '"stored"', body: new Response(data).body};
    }};
    const response = await handleAttachment(new Request(link), environment(bucket, grant));
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("content-disposition"), "attachment; filename*=UTF-8''" + encodeURIComponent(name));
    assert.deepEqual(await response.bytes(), data);
  }
});
