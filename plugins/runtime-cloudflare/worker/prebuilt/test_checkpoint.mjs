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

test("sleep flushes only new blobs; wake restores the journal before exec; legacy skips v2", async () => {
  const objects = new Map(), uploads = [], events = [];
  const bucket = {
    get: key => objects.has(key) ? new Response(objects.get(key)) : null,
    head: key => objects.has(key),
    put(key, bytes) { objects.set(key, bytes); if (key.includes("/blobs/")) uploads.push(key); }
  };
  let legacy = false, epoch = 0, seq = 0;
  const info = () => ({epoch, head_seq:seq});
  const container = {
    running:false,
    start() { this.running = true; epoch = seq = 0; },
    destroy() { events.push("destroy"); this.running = false; },
    getTcpPort() { return this; },
    async fetch(request) {
      const path = new URL(request.url).pathname;
      events.push(path);
      if (path === "/health") return Response.json({boot_id:"boot",capabilities:legacy?[]:["workspace_v2"]});
      if (path.startsWith("/storage/")) return new Response(null,{status:204});
      if (path === "/ws/v2/attach") epoch = 2;
      if (path === "/ws/v2/commit") seq++;
      if (path === "/ws/v2/checkpoint") {
        const from = await request.json();
        const base = from.epoch ? null : {epoch,seq:0,entries:{}};
        return Response.json({info:info(),base,commits:seq>from.seq?[{seq,changes:[{entry:{hash:String(seq)}}]}]:[]});
      }
      if (path.startsWith("/ws/v2/blob/")) return new Response("data");
      if (path === "/ws/v2/restore") {
        const {base,commits} = await request.json();
        epoch = base.epoch;
        assert.deepEqual(commits.map(c=>c.seq),[1,2]);
        seq = 2;
      }
      return Response.json(info());
    }
  };
  const ctx = {container,blockConcurrencyWhile:fn=>fn(),storage:{get(){},put(){},setAlarm(){}}};
  const owner = new SandboxContainer(ctx,{NACHO_STORAGE:bucket});
  const send = path => owner.fetch(new Request("https://test"+path,{headers:{"x-nacho-session-id":"s"}}));
  await send("/ws/v2/attach");
  await send("/ws/v2/commit");
  await owner.alarm();
  assert.deepEqual(uploads,["sessions/s/ws/blobs/1","sessions/s/ws/blobs/2"]);
  assert.deepEqual(await (await send("/exec")).json(),{epoch:2,head_seq:2});
  assert.deepEqual(events.slice(-2),["/ws/v2/restore","/exec"]);
  legacy = true;
  container.destroy();
  events.length = 0;
  await send("/hydrate");
  await owner.alarm();
  assert.ok(!events.some(path=>path.startsWith("/ws/v2/")));
});
