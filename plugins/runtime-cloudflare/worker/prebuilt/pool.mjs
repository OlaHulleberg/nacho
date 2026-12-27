import assert from "node:assert/strict";
import { enrollDevice } from "./account.mjs";
import { Miniflare } from "miniflare";

const driver = `
import { NachoSessionDo as Session } from "./entry.js";
export { default, SandboxContainer } from "./entry.js";

export class NachoSessionDo {
  constructor(ctx, env) {
    this.boots = 0;
    this.writes = 0;
    const sql = ctx.storage.sql;
    const exec = sql.exec.bind(sql);
    this.rows = rows => {
      for (const [ns,key,value] of rows)
        exec("INSERT OR REPLACE INTO kv VALUES (?, ?, ?)", ns, key, JSON.stringify(value));
    };
    this.policy = () => JSON.parse(exec("SELECT value FROM kv WHERE key='pool_config'").one().value);
    this.seed = () => {
      exec("CREATE TABLE IF NOT EXISTS kv (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (namespace, key))");
      exec("INSERT INTO kv VALUES ('sandbox_registry', 'pool_config', ?)", JSON.stringify({strategy: "round_robin"}));
      exec("INSERT INTO kv VALUES ('acp_host_boat', 'vm_state', ?)", JSON.stringify({sandbox_id: "legacy-vm"}));
    };
    sql.exec = (query, ...args) => {
      if (!query.startsWith("SELECT")) this.writes++;
      if (query.startsWith("CREATE TABLE IF NOT EXISTS nacho_schema")) this.boots++;
      return exec(query, ...args);
    };
    this.reset = () => { this.owner = new Session(ctx, env); };
    this.reset();
  }
  async fetch(req) {
    const path = new URL(req.url).pathname;
    if (path === "/internal/setup") return Response.json({});
    if (path === "/seed") {
      this.seed();
      return Response.json(true);
    }
    if (path === "/rows") {
      this.rows(await req.json());
      return Response.json(true);
    }
    if (path === "/policy") return Response.json(this.policy());
    if (path === "/writes") return Response.json(this.writes);
    if (path === "/restart") this.reset();
    if (path === "/boots" || path === "/restart") return Response.json(this.boots);
    return this.owner.fetch(req);
  }
  alarm() { return this.owner.alarm(); }
}
`;

export async function exercisePool(config) {
  config.manifest.modules["pool.js"] = { type: "esm", contents: Buffer.from(driver) };
  config.manifest.mainModule = "pool.js";
  const mf = new Miniflare({
    cf: false,
    workers: [{ config, dev: {
      outboundService: { type: "fetcher", handler: () => new Response(null, { status: 403 }) },
    } }],
  });
  try {
    const { device_token: token } = await enrollDevice(mf, config);
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const control = async (id, path) =>
      (await ns.get(ns.idFromName(id)).fetch("https://test/" + path)).json();
    const device = name => async (path, body, expected = 200) => {
      const headers = { authorization: `Bearer ${token}`, "x-device": name };
      const opts = body === undefined ? {} : { method: "POST", body: JSON.stringify(body) };
      const response = await mf.dispatchFetch("http://localhost" + path, { headers, ...opts });
      const text = await response.text();
      if (expected) assert.equal(response.status, expected, path + " " + text);
      return { status: response.status, data: JSON.parse(text) };
    };
    const a = device("a"), b = device("b");
    const get = async path => (await a(path)).data;
    const legacy = async (service, method, body = null) =>
      (await a(`/sessions/sandbox-pool/service/service.${service}/${method}`, body)).data;
    assert.ok((await get("/health")).capabilities.includes("pool_revisions_v1"));
    assert.equal((await mf.dispatchFetch("http://localhost/pool/projection")).status, 401);
    for (const id of ["sandbox-pool", "ui"]) {
      await a(`/sessions/${id}/turn`, {}, 404);
      await a(`/sessions/${id}/workspace`, {}, 404);
      assert.equal(await control(id, "boots"), 0);
    }
    await control("sandbox-pool", "seed");
    for (const [id, role] of [["sandbox-pool", "pool"], ["cold", "session"], ["ui", "ui"]]) {
      const statuses = await Promise.all(Array.from({ length: 12 }, () => get(`/sessions/${id}/status`)));
      assert.equal(await control(id, "boots"), 1, role);
      for (const status of statuses) {
        assert.equal(status.role, role);
        const ids = status.plugins.map(p => p.id);
        assert.ok(ids.includes("nacho.sandbox-registry"));
        assert.ok(ids.includes("nacho.acp-remote"));
        assert.equal(ids.includes("nacho.acp-host-boat"), role === "pool");
        assert.equal(ids.includes("nacho.cf.timer"), role !== "ui");
        assert.equal(ids.includes("nacho.providers"), role !== "pool");
        assert.equal(ids.includes("nacho.durable-loop"), role !== "pool");
        assert.equal(ids.includes("nacho.cf.exec"), role !== "pool");
        assert.equal(ids.includes("nacho.ui-registry"), role !== "pool");
      }
    }
    for (const name of ["acp_proxy", "harnesses"]) {
      const service = "service.update_provider." + name;
      const { data } = await a("/pool/manage", { service, method: "list", input: {} });
      assert.ok(Array.isArray(data));
      if (name === "acp_proxy") assert.equal(data[0].id, "proxy");
      await a(`/sessions/sandbox-pool/service/${service}/apply`, {}, 403);
    }
    const projection = () => get("/pool/projection");
    const initial = await projection();
    assert.equal(initial.revision, 0);
    assert.equal(initial.policy.strategy, "round_robin");
    assert.equal(initial.acp_vm.sandbox_id, "legacy-vm");
    for (const id of ["sandbox-pool", "cold"]) {
      for (const service of ["sandboxes", "acp_remote"]) {
        for (const method of ["export_sync","import_sync"])
          await a(`/sessions/${id}/service/service.${service}/${method}`, {}, 403);
      }
      await a(`/sessions/${id}/service/service.acp_host.boat/import_config`, {}, 403);
      await a(`/sessions/${id}/service/service.storage/kv_put`, { namespace:"acp_host_boat", key:"vm_state", value:{} }, 403);
    }
    const binding = { sandbox_id: "shared", verified_at_ms: 321, archive_after_ms: 456 };
    await ns.get(ns.idFromName("sandbox-pool")).fetch("https://test/rows", {
      method:"POST", body:JSON.stringify([
        ["sandbox_registry","pool_config",{ strategy:"manual", pinned_provider_id:"cloudflare",
          budgets:{ cloudflare:{ included_vm_seconds:1000 }, boat:{ enabled:false } } }],
        ["sandbox_usage","current:cloudflare",{ period:"current",active_seconds:17,billed_vm_seconds:17 }],
        ["acp_remote","config",{ active_host_id:"boat",disabled_hosts:["http"],disabled_harnesses:["codex"],
          static_http:{ endpoint_url:"https://private.invalid",bearer_token:token } }],
        ["acp_host_boat","vm_state",{...binding,endpoint_url:"https://private.invalid"}],
      ]),
    });
    async function parity() {
      const state = await projection();
      const list = await legacy("sandboxes", "list");
      const policy = await control("sandbox-pool", "policy");
      const acp = await legacy("acp_remote", "list");
      assert.equal(state.policy.strategy, policy.strategy);
      assert.equal(state.policy.pinned_provider_id, policy.pinned_provider_id);
      for (const [id,budget] of Object.entries(policy.budgets)) {
        for (const [key,v] of Object.entries(budget)) assert.equal(state.policy.budgets[id][key],v);
      }
      assert.equal(state.period, list.period);
      assert.deepEqual(state.providers, list.providers.map(({ provider, budget, usage, eligible }) =>
        ({ id: provider.id, budget, usage, eligible })));
      assert.deepEqual(state.enabled.sandboxes, list.providers.filter(v => v.budget.enabled).map(v => v.provider.id));
      assert.deepEqual(state.enabled.hosts, acp.hosts.filter(h => h.enabled).map(h => h.id));
      assert.deepEqual(state.enabled.harnesses, acp.harnesses.filter(h => h.enabled).map(h => h.id));
      assert.equal(state.active_host_id, acp.active_host_id);
      assert.equal(state.idle_timeout_secs, acp.idle_timeout_secs);
      assert.deepEqual(state.acp_vm, binding);
      assert.ok(!JSON.stringify(state).includes(token));
      assert.ok(!JSON.stringify(state).includes("private.invalid"));
      const writes = await control("sandbox-pool", "writes");
      assert.deepEqual(await projection(), state);
      assert.equal(await control("sandbox-pool", "writes"), writes);
      return state;
    }
    const start = await parity();
    const cloud = state => state.providers.find(p => p.id === "cloudflare");
    assert.equal(cloud(start).usage.active_seconds, 17);
    assert.deepEqual((await b("/pool/projection")).data, start);
    const edits = ["round_robin", "priority_failover"].map((strategy, i) => ({
      expected_revision: start.revision, operation_id: "edit-" + i, patch: { strategy },
    }));
    const results = await Promise.all([a, b].map((send, i) => send("/pool/apply", edits[i], null)));
    assert.deepEqual(results.map(r => r.status).sort(), [200, 409]);
    const winner = results.findIndex(r => r.status === 200);
    const revision = start.revision + 1;
    assert.deepEqual(results[1 - winner].data, { error: "revision_conflict", revision });
    assert.equal((await parity()).policy.strategy, edits[winner].patch.strategy);
    const next = { expected_revision: revision, operation_id: "resolved", patch: {
      pinned_provider_id: null, budgets: { cloudflare: { included_vm_seconds: 200 } },
      disabled_harnesses: [], idle_timeout_secs: 180,
    } };
    assert.equal((await b("/pool/apply", next)).data.revision, revision + 1);
    assert.deepEqual(await a("/pool/apply", edits[winner]), results[winner]);
    await a("/pool/apply", { ...next, patch: { strategy: "manual" } }, 409);
    await a("/pool/apply", { ...next, patch: { proxy_token: "other" } }, 400);
    const updated = await parity();
    assert.equal(updated.revision, revision + 1);
    assert.equal(updated.policy.pinned_provider_id, undefined);
    assert.equal(updated.policy.budgets.boat.enabled, false);
    assert.equal(updated.idle_timeout_secs, 180);
    assert.equal(cloud(updated).budget.included_vm_seconds, 200);
    const delta = { operation_id: "job", provider_id: "cloudflare", delta: { active_seconds: 10, estimated_spend_cents: 3 } };
    const usage = "/pool/record_usage";
    const [one, duplicate] = await Promise.all([a(usage, delta), b(usage, delta)]);
    assert.deepEqual(one, duplicate);
    assert.equal(one.data.active_seconds, 27);
    await b(usage, { ...delta, delta: { active_seconds: 11 } }, 409);
    await Promise.all([a, b].map((send, i) => send(usage, { ...delta, operation_id: "job-" + i })));
    const after = await parity();
    assert.equal(after.revision, updated.revision);
    assert.equal(cloud(after).usage.active_seconds, 47);
    assert.equal(cloud(after).usage.estimated_spend_cents, 9);
    const now_ms = Date.UTC(2035, 0, 5);
    const dated = { ...delta, operation_id: "monthly", now_ms };
    const recorded = await legacy("sandboxes", "record_usage", dated);
    assert.deepEqual((await a(usage, dated)).data, recorded);
    const month = await get("/pool/projection?now_ms=" + now_ms);
    assert.equal(month.period, "2035-01");
    assert.deepEqual(cloud(month).usage, recorded);
    assert.equal(recorded.active_seconds, 10);
    await control("sandbox-pool", "restart");
    assert.deepEqual(await b(usage, delta), one);
    assert.deepEqual(await b("/pool/apply", edits[winner]), results[winner]);
    assert.deepEqual(await parity(), after);
    assert.equal(await control("sandbox-pool", "boots"), 2);
    await a("/sessions/sandbox-pool/service/service.sandboxes/set_strategy",{strategy:"manual"},403);
    await a("/pool/manage",{service:"service.sandboxes",method:"set_strategy",input:{strategy:"manual"},
      expected_revision:after.revision,operation_id:"device-edit"});
    const stale = { ...next, expected_revision: after.revision, operation_id: "stale" };
    const conflict = await b("/pool/apply", stale, 409);
    assert.equal(conflict.data.revision, after.revision + 1);
    assert.equal((await parity()).policy.strategy, "manual");
    const untagged = { provider_id: "cloudflare", delta: { active_seconds: 1 } };
    await legacy("sandboxes", "record_usage", untagged);
    assert.equal(cloud(await parity()).usage.active_seconds, 48);
    console.log("Pool revisions, usage replay, legacy parity and cold role boots passed");
  } finally {
    await mf.dispose();
  }
}
