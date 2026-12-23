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
