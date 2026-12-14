import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { Miniflare } from "miniflare";
import { exerciseAccount } from "./account.mjs";

const dir = resolve(".cloudflare/output/v1/workers/default");
const config = JSON.parse(readFileSync(resolve(dir, "worker.config.json")));
const token = randomUUID();
config.env.NACHO_API_TOKEN = { type: "text", value: token };
const bootstrap = randomUUID();
config.env.NACHO_BOOTSTRAP_TOKEN = { type: "text", value: bootstrap };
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
  const { ok, worker_api, release, capabilities } = await response.json();
  assert.equal(ok, true);
  assert.equal(worker_api, Number(process.argv[2]));
  assert.equal(release.worker_api, worker_api);
  assert.ok(capabilities.includes("account_sync_v1"));
  assert.equal(release.min_api, 5);
  assert.ok(release.min_api <= worker_api && release.max_api >= worker_api);
  assert.equal(release.do_schema, 1);
  assert.equal(release.build_id, `cf-${release.sequence}-${release.git_sha}`);
  if (process.argv[3]) writeFileSync(process.argv[3], JSON.stringify(release));
  const session = await mf.dispatchFetch("http://localhost/sessions/test/events", { headers });
  assert.equal(session.status, 200);
  assert.deepEqual((await session.json()).events, []);
  await exerciseWorkspace(headers);
  await exerciseAccount(mf, token, bootstrap, Boolean(config.env.NACHO_STORAGE));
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

async function exerciseWorkspace(headers) {
  const session = "manifest";
  const request = async (action, body, status = 200) => {
    const res = await mf.dispatchFetch(`http://localhost/sessions/${session}/${action}`, {
      headers, ...(body && { method: "POST", body: JSON.stringify(body) }),
    });
    const value = await res.json();
    assert.equal(res.status, status, JSON.stringify(value));
    return value;
  };
  const hash = value => createHash("sha256").update(value).digest("hex");
  const stamp = text => ({sha256: hash(text), size: Buffer.byteLength(text)});
  const manifest = (files, parent = "", deleted_files = []) => ({
    files, parent, project: "test", deleted_files,
    revision: hash(JSON.stringify([session, parent, "test", files, deleted_files, null])),
  });
  const stage = (revision, files) => request("workspace/batch", {revision, files});
  const commit = (manifest, status) => request("workspace/commit", {manifest, hydration:null}, status);
  const snapshot = async () => (await request("workspace")).files;
  const first = manifest({a: stamp("abc"), b: stamp("ü")});
  assert.deepEqual(await stage(first.revision, {a:"abc"}), {revision:first.revision, staged:{a:stamp("abc")}});
  await commit(first, 409);
  assert.deepEqual(await snapshot(), {});
  assert.deepEqual(await request("workspace/manifest"), {committed:null,pending:{revision:first.revision,staged:{a:stamp("abc")}}});
  await stage(first.revision, {b:"invalid"});
  await commit(first, 409);
  await stage(first.revision, {b:"ü"});
  assert.deepEqual(await commit(first), {committed:first});
  assert.deepEqual(await commit(first), {committed:first});
  assert.deepEqual(await snapshot(), {a:"abc",b:"ü"});
  const second = manifest({a:stamp("abc")}, first.revision, ["b"]);
  assert.deepEqual(await commit(second), {committed:second});
  assert.deepEqual(await snapshot(), {a:"abc"});
  await commit(first, 409);
  await request("service/service.storage/kv_put", {namespace:"vfs:manifest",key:"a",value:"remote"});
  const third = manifest({a:stamp("local")}, second.revision);
  await stage(third.revision, {a:"local"});
  await commit(third, 409);
  assert.deepEqual(await snapshot(), {a:"remote"});
  assert.deepEqual((await request("changes")).files, {a:"remote"});
  assert.deepEqual((await request("workspace/manifest")).committed, second);
}
