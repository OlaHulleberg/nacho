import assert from "node:assert/strict";
import {registerHooks} from "node:module";
import {test} from "node:test";

const hooks = registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "cloudflare:workers" || specifier === "./build/index.js") {
      const stub = `export class DurableObject {constructor(ctx,env){Object.assign(this,{ctx,env})}}
        export class NachoSessionDo {} export default class Worker {}`;
      return {shortCircuit:true, url:"data:text/javascript," + encodeURIComponent(stub)};
    }
    return next(specifier, context);
  }
});
const {SandboxContainer} = await import("../entry.mjs");
hooks.deregister();

test("sleep waits for the session to fence the owner before destroying the VM", async () => {
  const events = [];
  let status = 500;
  const sessions = {
    idFromName: id => id,
    idFromString: id => id,
    get: id => ({async fetch(url, init) {
      assert.equal(id, "root");
      assert.equal(init.headers["x-nacho-owner-epoch"],"2");
      assert.equal(new URL(url).pathname, "/internal/workspace/demote");
      assert.equal(init.headers["x-nacho-session-id"], "s");
      assert.equal((await send("/ws/v2/attach")).status,409);
      events.push("demote");
      return new Response(null, {status});
    }}),
  };
  const container = {
    running:false,
    start() { this.running = true; },
    destroy() { events.push("destroy"); this.running = false; },
    getTcpPort() { return this; },
    async fetch(request) {
      const path = new URL(request.url).pathname;
      events.push(path);
      if (path === "/health") return Response.json({boot_id:"boot", capabilities:["workspace_v2"]});
      return Response.json({});
    }
  };
  const ctx = {container,blockConcurrencyWhile:fn=>fn(),storage:{get(){},put(){},setAlarm(){}}};
  const owner = new SandboxContainer(ctx,{NACHO_SESSION:sessions});
  const send = path => owner.fetch(new Request("https://test"+path,{headers:{"x-nacho-session-id":"s","x-nacho-owner-do":"root","x-nacho-owner-epoch":"2"}}));
  await send("/ws/v2/attach");
  await assert.rejects(owner.alarm(), /handoff failed/);
  assert.ok(container.running);
  status = 200;
  await owner.alarm();
  assert.deepEqual(events.slice(-4), ["demote","demote","/health","destroy"]);
  await send("/exec");
  assert.deepEqual(events.slice(-2), ["/health","/exec"]);
});
