import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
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
  assert.equal((await response.json()).worker_api, Number(process.argv[2]));
  const session = await mf.dispatchFetch("http://localhost/sessions/test/events", { headers });
  assert.equal(session.status, 200);
  assert.deepEqual((await session.json()).events, []);
} finally {
  await mf.dispose();
}

if (!config.env.NACHO_STORAGE) {
  const { exerciseLeases } = await import("./leases.mjs");
  await exerciseLeases(config, token);
}
