import { test } from "node:test";
import assert from "node:assert/strict";

import { DirectTransport, TransportError } from "../transport.js";

function memoryStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => void map.set(key, value),
    removeItem: (key) => void map.delete(key),
    map,
  };
}

function jsonResponse(status, body) {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
    text: async () => (typeof body === "string" ? body : JSON.stringify(body)),
  };
}

test("direct transport sends the bearer token and maps 401 to the auth prompt", async () => {
  /** @type {{ url: string, init: any }[]} */
  const calls = [];
  const storage = memoryStorage({ "nacho.token": "secret" });
  let status = 200;
  const transport = new DirectTransport({
    base: new URL("http://host:7420/"),
    storage,
    fetchImpl: /** @type {any} */ (async (url, init) => {
      calls.push({ url: String(url), init });
      return jsonResponse(status, status === 200 ? { root: null } : "unauthorized");
    }),
    WebSocketImpl: /** @type {any} */ (class {}),
  });
  assert.deepEqual(await transport.fetchSnapshot(), { root: null });
  assert.equal(calls[0].url, "http://host:7420/ui");
  assert.equal(calls[0].init.headers.authorization, "Bearer secret");
  const client = calls[0].init.headers["x-nacho-ui-client"];
  assert.ok(client.length <= 512);
  assert.deepEqual(JSON.parse(client), { os: "web", form_factor: "desktop", input: "pointer", viewport: "wide" });
  assert.equal(transport.authState(), "ready");

  await transport.dispatchAction({ surface_id: "s", plugin_id: "p", service: "svc", action_id: "a", payload: { x: 1 } });
  assert.equal(calls[1].url, "http://host:7420/ui/action");
  assert.equal(calls[1].init.method, "POST");
  assert.deepEqual(JSON.parse(calls[1].init.body), { surface_id: "s", plugin_id: "p", service: "svc", action_id: "a", payload: { x: 1 } });

  status = 401;
  await assert.rejects(transport.fetchSnapshot(), (error) => error instanceof TransportError && error.status === 401);
  assert.equal(transport.authState(), "unauthenticated");

  status = 500;
  await transport.signOut();
  assert.equal(storage.map.has("nacho.token"), false);
  assert.equal(transport.assetUrl("/assets/nacho-logo.png"), "http://host:7420/web/assets/nacho-logo.png");
});

test("scoped uploads POST raw files and share authentication and error handling", async () => {
  const calls = [];
  let status = 200;
  const transport = new DirectTransport({
    base: new URL("https://host.invalid/prefix/"),
    storage: memoryStorage({ "nacho.token": "secret" }),
    fetchImpl: async (url, init) => {
      calls.push({url: String(url), ...init});
      return jsonResponse(status, status === 200 ? {id: "ref"} : "failed");
    },
    WebSocketImpl: class {},
  });
  for (const file of [new File([], ".env"), new File([Uint8Array.of(0, 255)], "雪 📦.zip", {type: "application/zip"})]) {
    assert.deepEqual(await transport.uploadFile(file, "thread"), {id: "ref"});
    const call = calls.at(-1);
    assert.equal(call.url, "https://host.invalid/prefix/files");
    assert.equal(call.method, "POST");
    assert.equal(call.headers.authorization, "Bearer secret");
    assert.equal(call.headers["x-file-name"], encodeURIComponent(file.name));
    assert.equal(call.headers["x-scope-id"], "thread");
    assert.equal(call.headers["content-type"], file.type || "application/octet-stream");
    assert.equal(call.body, file);
  }
  for (status of [413, 401]) {
    await assert.rejects(transport.uploadFile(new File([], ".env"), "thread"),
      (error) => error instanceof TransportError && error.status === status);
  }
  assert.equal(transport.authState(), "unauthenticated");
});
