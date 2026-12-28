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
  let queued;
  const sessions = {
    idFromName: id => id,
    idFromString: id => id,
    get: id => ({async fetch(url, init) {
      assert.equal(id, "root");
      assert.equal(init.headers["x-nacho-owner-epoch"],"2");
      assert.equal(new URL(url).pathname, "/internal/workspace/demote");
      assert.equal(init.headers["x-nacho-session-id"], "s");
      if (status === 200) {
        assert.ok((await send("/ws/v2/commit")).ok);
        assert.ok((await send("/ws/v2/blob/"+"b".repeat(64),"GET")).ok);
        queued = Promise.all([send("/exec"),send("/ws/v2/blob/"+"a".repeat(64),"PUT")]);
        await new Promise(resolve => setTimeout(resolve,5));
        assert.ok(!events.includes("/exec") && !events.some(p=>p.startsWith("/ws/v2/blob/a")));
      }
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
      return Response.json({epoch:2,boot_id:"boot"});
    }
  };
  const ctx = {container,blockConcurrencyWhile:fn=>fn(),storage:{get(){},put(){},setAlarm(){}}};
  const owner = new SandboxContainer(ctx,{NACHO_SESSION:sessions});
  const send = (path,method="POST") => owner.fetch(new Request("https://test"+path,{method,headers:{"x-nacho-session-id":"s","x-nacho-owner-do":"root","x-nacho-owner-epoch":"2"}}));
  await send("/ws/v2/attach");
  owner.owner = null;
  await assert.rejects(owner.alarm(), /missing verified workspace owner/);
  assert.ok(container.running);
  await send("/ws/v2/info");
  await assert.rejects(owner.alarm(), /handoff failed/);
  assert.ok(container.running);
  status = 200;
  await owner.alarm();
  assert.ok((await queued).every(response=>response.ok));
  assert.ok(events.indexOf("destroy") < events.indexOf("/exec"));
  assert.ok(events.indexOf("destroy") < events.findIndex(p=>p.startsWith("/ws/v2/blob/a")));
});
