import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { Miniflare } from "miniflare";

const dir = resolve(".cloudflare/output/v1/workers/default");
const config = JSON.parse(readFileSync(resolve(dir, "worker.config.json")));
const token = randomUUID();
config.env.NACHO_API_TOKEN = { type: "text", value: token };
config.manifest.modulesRoot = resolve(dir, "bundle");
delete config.manifest.type;
for (const [name, module] of Object.entries(config.manifest.modules)) {
  module.contents = readFileSync(resolve(dir, "bundle", name));
}
const mf = new Miniflare({
  cf: false,
  workers: [{
    config,
    dev: {
      outboundService: { type: "fetcher", handler: () => new Response(null, { status: 403 }) },
    },
  }],
});

try {
  const headers = { authorization: `Bearer ${token}` };
  const health = "http://localhost/health";
  assert.equal((await mf.dispatchFetch(health)).status, 401);
  const response = await mf.dispatchFetch(health, { headers });
  assert.equal(response.status, 200);
  const { ok, worker_api, release } = await response.json();
  assert.equal(ok, true);
  assert.equal(worker_api, Number(process.argv[2]));
  assert.equal(release.worker_api, worker_api);
  assert.ok(release.min_api <= worker_api && release.max_api >= worker_api);
  assert.equal(release.do_schema, 1);
  assert.equal(release.build_id, `cf-${release.sequence}-${release.git_sha}`);
  if (process.argv[3]) writeFileSync(process.argv[3], JSON.stringify(release));
  const session = await mf.dispatchFetch("http://localhost/sessions/test/events", { headers });
  assert.equal(session.status, 200);
  assert.deepEqual((await session.json()).events, []);
  await exerciseLegacyState(headers, release);
} finally {
  await mf.dispose();
}

if (!config.env.NACHO_STORAGE) {
  const { exercisePool } = await import("./pool.mjs");
  await exercisePool(structuredClone(config), token);
  const { exerciseOwnership } = await import("./ownership.mjs");
  await exerciseOwnership(structuredClone(config),token);
  const { exerciseReattach } = await import("./reattach.mjs");
  await exerciseReattach(structuredClone(config), token);
  const { exerciseLeases } = await import("./leases.mjs");
  await exerciseLeases(config, token);
}

async function exerciseLegacyState(headers, release) {
  const driver = `
    import { NachoSessionDo as Session } from "./entry.js";
    export { default, SandboxContainer } from "./entry.js";
    export class NachoSessionDo {
      constructor(ctx, env) {
        this.ctx = ctx;
        this.env = env;
      }
      async fetch(req) {
        const sql = this.ctx.storage.sql;
        const path = new URL(req.url).pathname;
        if (path === "/seed") {
          sql.exec("CREATE TABLE kv (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (namespace, key))");
          sql.exec("CREATE TABLE logs (stream TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (stream, seq))");
          sql.exec("INSERT INTO kv VALUES ('legacy', 'saved', ?)", JSON.stringify({ keep: true }));
          sql.exec("INSERT INTO logs VALUES ('session:legacy', 9, ?)", JSON.stringify({ kind: "message", payload: "before" }));
          return new Response("ok");
        }
        if (path === "/schema") {
          return Response.json(sql.exec("SELECT version FROM nacho_schema").toArray());
        }
        return new Session(this.ctx, this.env).fetch(req);
      }
    }
  `;
  const legacy = structuredClone(config);
  legacy.manifest.modules["legacy.js"] = { type: "esm", contents: Buffer.from(driver) };
  legacy.manifest.mainModule = "legacy.js";
  const local = new Miniflare({
    cf: false,
    workers: [{ config: legacy, dev: {
      outboundService: { type: "fetcher", handler: () => new Response(null, { status: 403 }) },
    } }],
  });
  try {
    const ns = await local.getDurableObjectNamespace("NACHO_SESSION");
    const owner = ns.get(ns.idFromName("legacy"));
    assert.equal((await owner.fetch("http://test/seed")).status, 200);
    const request = async (path, options = {}) => {
      const res = await local.dispatchFetch(`http://localhost/sessions/legacy/${path}`, { headers, ...options });
      if (!res.ok) assert.fail(await res.text());
      return res.json();
    };
    assert.deepEqual((await request("status")).release, release);
    assert.deepEqual((await request("events")).events, [
      { seq: 9, session_id: "legacy", kind: "message", payload: "before" },
    ]);
    const saved = await request("service/service.storage/kv_get", {
      method: "POST", body: JSON.stringify({ namespace: "legacy", key: "saved" }),
    });
    assert.deepEqual(saved.value, { keep: true });
    assert.deepEqual(await (await owner.fetch("http://test/schema")).json(), [{ version: release.do_schema }]);
  } finally {
    await local.dispose();
  }
}
