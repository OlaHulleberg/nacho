import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { enrollDevice } from "./account.mjs";
import { Miniflare } from "miniflare";

const minute = 60_000;
export const start = Date.UTC(2035, 0, 1);
const deployment = "lease-test";
const identity = {
  ok: true, version: "test", proxy_api: 17, build_id: "fixture", instance_generation: "1",
};

function digest(value) {
  return createHash("sha256").update(value).digest("hex");
}

function ownedSandbox(id, org, session = null) {
  const role = session === null ? "acp-proxy" : "workspace";
  const labels = {
    nacho_managed: "true",
    nacho_org: org,
    nacho_deployment: deployment,
    nacho_role: role,
    nacho_generation: "0",
    nacho_claim: digest(JSON.stringify([org, deployment, role, 0, session])),
  };
  if (session !== null) labels.nacho_session = digest(session);
  return { id, state: "running", labels };
}

export const driver = `
import { NachoSessionDo as Session } from "./entry.js";
export { default, SandboxContainer } from "./entry.js";
let now = ${start};
Date.now = () => now;
export class NachoSessionDo {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
    this.owner = new Session(ctx, env);
  }
  async fetch(req) {
    if (new URL(req.url).pathname === "/internal/setup") return Response.json({});
    if (new URL(req.url).pathname === "/fixture") {
      const sql = this.ctx.storage.sql;
      sql.exec("CREATE TABLE IF NOT EXISTS kv (namespace TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(namespace,key))");
      for (const [ns,key,value] of await req.json()) sql.exec("INSERT INTO kv VALUES (?,?,?)",ns,key,JSON.stringify(value));
      return Response.json(true);
    }
    if (new URL(req.url).pathname === "/vm-state") {
      const row = this.ctx.storage.sql.exec("SELECT value FROM kv WHERE namespace = 'acp_host_boat' AND key = 'vm_state'").one();
      return Response.json(JSON.parse(row.value));
    }
    if (new URL(req.url).pathname !== "/clock") return this.owner.fetch(req);
    const tick = await req.json();
    now = tick.now;
    if (tick.restart) this.owner = new Session(this.ctx, this.env);
    if (tick.fire) await this.owner.alarm();
    const saved = await this.ctx.storage.get("alarm-schedule-v1");
    return Response.json({ alarm: await this.ctx.storage.getAlarm(), ...JSON.parse(saved ?? "{}") });
  }
  alarm() { return this.owner.alarm(); }
}
`;

export async function exerciseLeases(config, token) {
  let now = start;
  let expires = 0;
  const shared = ownedSandbox("shared", `key-${digest(token)}`);
  const workspace = workspaceFixture(() => now);
  const streams = new Map();
  const renewals = [];
  const stops = [];
  const finish = id => {
    const stream = streams.get(id);
    stream.enqueue(Buffer.from('data: {"type":"done","answer":"ok"}\n\n'));
    stream.close();
    streams.delete(id);
  };
  async function outbound(req) {
    const url = new URL(req.url);
    if (url.hostname === "workspace.test") return workspace.handle(req, url.pathname);
    if (url.hostname === "proxy.test" && url.pathname === "/health") return Response.json(identity);
    if (url.hostname === "proxy.test" && url.pathname === "/v1/turns/stream") {
      const { session_id } = await req.json();
      return new Response(new ReadableStream({
        start(controller) {
          streams.set(session_id, controller);
          controller.enqueue(Buffer.from('data: {"type":"delta","text":"hi"}\n\n'));
        },
      }), { headers: { "content-type": "text/event-stream" } });
    }
    if (url.pathname === "/v1/sessions/a/cancel") {
      finish("a");
      return Response.json({});
    }
    if (url.href === "https://boat.test/sandboxes" && req.method === "GET") {
      return Response.json({ sandboxes: [shared] });
    }
    if (url.href === "https://boat.test/sandboxes/shared" && req.method === "GET") {
      return Response.json(shared);
    }
    if (url.href === "https://boat.test/sandboxes/shared" && req.method === "PATCH") {
      assert.deepEqual(await req.json(), { ttlSeconds: 900, extendOnly: true });
      assert.ok(!expires || now < expires);
      renewals.push(now);
      expires = now + 5 * minute;
      return Response.json({ ...shared, archiveAfter: new Date(expires).toISOString() });
    }
    if (url.href === "https://boat.test/sandboxes/shared/stop" && req.method === "POST") {
      stops.push(now);
      return Response.json({});
    }
    return new Response(null, { status: 403 });
  }

  config.env.BOAT_API_KEY = {type:"text",value:token};
  config.manifest.modules["driver.js"] = { type: "esm", contents: Buffer.from(driver) };
  config.manifest.mainModule = "driver.js";
  const mf = new Miniflare({
    cf: false,
    workers: [{ config, dev: { outboundService: { type: "fetcher", handler: outbound } } }],
  });
  const { device_token: device } = await enrollDevice(mf, config);
  const headers = { authorization: `Bearer ${device}`, "content-type": "application/json" };
  const post = async (id, path, data) => {
    const res = await mf.dispatchFetch(`http://localhost/sessions/${id}/${path}`, {
      headers, method: "POST", body: JSON.stringify(data),
    });
    if (!res.ok) assert.fail(await res.text());
    return res;
  };

  try {
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const pool = ns.get(ns.idFromName("sandbox-pool"));
    workspace.bind("pool-" + ns.idFromName("sandbox-pool").toString());
    const clock = async (fire = false, restart = false, owner = pool) => {
      const res = await owner.fetch("https://test/clock", {
        method: "POST", body: JSON.stringify({ now, fire, restart }),
      });
      return res.json();
    };
    const seed = async (id, rows) => ns.get(ns.idFromName(id)).fetch("https://test/fixture", {
      method:"POST", body: JSON.stringify(rows),
    });
    const vmState = async () => (await pool.fetch("https://test/vm-state")).json();
    await seed("sandbox-pool", [
      ["acp_host_boat", "config", {api_key:token,api_base:"https://boat.test",proxy_token:token,deployment_id:deployment}],
      ["acp_host_boat", "vm_state", {sandbox_id:"shared",endpoint_url:"https://proxy.test",identity}],
      ["acp_remote", "config", {active_host_id:"boat"}],
      ["pool_updates", "last_idle_ms", start],
    ]);
    const clients = await Promise.all(["a", "b"].map(session_id => post(session_id, "turn/stream", {
      session_id, prompt: "long task", model_config: { provider: "acp:codex", model: "codex" },
    })));
    for (let n = 0; n < 100 && streams.size !== 2; n++) await delay(10);
    assert.equal(streams.size, 2);
    await Promise.all(clients.map(res => res.body.cancel()));
    assert.equal(renewals.length, 1);
    const initial = await clock();
    assert.equal(Object.keys(initial.timers).length, 1);
    assert.ok(initial.alarm);
    assert.ok(!JSON.stringify(initial).includes(token));
    for (let i = 1; i <= 12; i++) {
      now = start + minute * i;
      await clock(true, i === 4);
      const state = await clock(true);
      assert.equal(renewals.length, i + 1);
      assert.deepEqual(state.timers, {});
      assert.equal(state.leases.shared.renew_at, now + minute);
      assert.equal((await vmState()).archive_after_ms, now + 5 * minute);
      assert.equal(stops.length, 0);
      assert.equal(Object.keys(state.leases.shared.holders).length, i <= 6 ? 2 : 1);
      if (i === 6) await post("a", "service/service.acp_remote/cancel_session", { session_id: "a" });
    }
    finish("b");
    for (let n = 0; n < 100 && !(await clock()).leases.shared.idle_at; n++) await delay(10);
    assert.equal((await clock()).leases.shared.idle_at, now + minute);
    now += minute - 1;
    await clock(true, true);
    assert.deepEqual(stops, []);
    now++;
    await clock(true);
    await delay(50);
    assert.deepEqual(stops, []);
    assert.equal((await clock()).leases.shared.idle_at, now + minute);
    now += minute;
    await clock(true);
    assert.deepEqual((await clock(true)).leases, {});
    assert.deepEqual(stops, [now]);
    assert.equal((await vmState()).archive_after_ms, null);
    assert.deepEqual(renewals, Array.from({ length: 14 }, (_, i) => start + minute * i));
    const session = ns.get(ns.idFromName("workspace"));
    await seed("workspace", [["sandbox_boat","config",{api_base:"https://workspace.test",org:"workspace-org"}]]);
    await workspace.exercise(post, async (advance, restart) => {
      now += advance;
      return clock(true, restart, session);
    });
    assert.deepEqual((await clock()).leases, {});
    console.log("Worker lease test passed with two disconnected turns, 12 minutes, one stop");
  } finally {
    for (const id of streams.keys()) finish(id);
    await mf.dispose();
  }
}

function workspaceFixture(time) {
  const work = ownedSandbox("work", "workspace-org", "workspace");
  const commands = [];
  let patches = 0;
  let stops = 0;
  async function handle(req, path) {
    assert.equal(req.headers.get("x-boat-org"), "workspace-org");
    if (path === "/sandboxes" && req.method === "GET") {
      return Response.json({ sandboxes: [work] });
    }
    if (path === "/sandboxes/work/commands") {
      const { command } = await req.json();
      if (command.includes("nacho-workspaced")) {
        const result = command.includes("--version")
          ? { version:"fixture", capabilities:["workspace_v2"] }
          : command.includes(" rpc commit ")
            ? { head_seq:0, commit:null, inline_blobs:{} }
            : { epoch:1, boot_id:"work", head_seq:0, dirty_count:0 };
        return Response.json({ exitCode:0, stdout:JSON.stringify(result) });
      }
      if (command.startsWith("set -e\nmkdir -p /home/user/workspace ")) {
        assert.ok(command.includes("/home/user/.nacho/target"));
        assert.ok(command.includes("ln -s /home/user/workspace /workspace"));
        return Response.json({ exitCode: 0 });
      }
      assert.equal(command, "test");
      const { promise, resolve } = Promise.withResolvers();
      commands.push(() => resolve(Response.json({ exitCode: 0 })));
      return promise;
    }
    if (path === "/sandboxes/work/stop") {
      stops++;
      return Response.json({});
    }
    assert.equal(path, "/sandboxes/work");
    if (req.method === "PATCH") patches++;
    else assert.equal(req.method, "GET");
    const archiveAfter = new Date(time() + (patches === 1 ? 40_000 : 300_000)).toISOString();
    const state = patches === 1 ? "starting" : work.state;
    return Response.json({ sandbox: { ...work, state, archiveAfter } });
  }
  async function exercise(post, tick) {
    const put = (namespace, key, value) =>
      post("workspace", "service/service.storage/kv_put", { namespace, key, value });
    await put("sandbox_boat_sessions", "workspace", { sandbox_id: "work", hydrated: true });
    const run = () => post("workspace", "service/service.sandbox.boat/exec", {
      exec: { session_id: "workspace", code: "test", timeout_ms: 120_000 },
    });
    const waitForCommand = async count => {
      for (let n = 0; n < 100 && commands.length < count; n++) await delay(10);
      assert.equal(commands.length, count);
    };
    try {
      const first = run();
      await waitForCommand(1);
      const lease = (await tick(0)).leases.work;
      assert.equal(lease.renew_at, time() + 20_000);
      assert.equal(patches, 1);
      await tick(20_000);
      assert.equal(patches, 2);
      const [holder] = Object.values(lease.holders);
      const expired = await tick(holder.deadline - time());
      assert.equal(expired.leases.work.idle_at, time() + minute);
      await tick(minute - 1);
      const second = run();
      await waitForCommand(2);
      commands[0]();
      await first;
      const rechecked = await tick(1);
      assert.equal(stops, 0);
      assert.equal(Object.keys(rechecked.leases.work.holders).length, 1);
      commands[1]();
      await second;
      await tick(minute, true);
      assert.equal(stops, 1);
      assert.equal((await tick(0)).alarm, null);
    } finally {
      for (const finish of commands) finish();
    }
  }
  return { handle, exercise, bind(id) {
    work.labels.nacho_deployment = id;
    work.labels.nacho_claim = digest(JSON.stringify(["workspace-org",id,"workspace",0,"workspace"]));
  } };
}
