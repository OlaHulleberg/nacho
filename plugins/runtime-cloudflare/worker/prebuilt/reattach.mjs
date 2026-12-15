import { enrollDevice, exerciseTurnWatch } from "./account.mjs";
import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";
import { Miniflare } from "miniflare";

const driver = `
import { NachoSessionDo as Session } from "./entry.js";
export { default, SandboxContainer } from "./entry.js";
export class NachoSessionDo {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.owner = new Session(ctx, env);
  }
  fetch(req) {
    const path = new URL(req.url).pathname;
    if (path === "/reset") this.ctx.abort("restart fixture");
    if (path === "/configure") {
      this.ctx.storage.sql.exec("INSERT OR REPLACE INTO kv VALUES ('acp_remote','config',?)",
        JSON.stringify({active_host_id:"http", static_http:{endpoint_url:"https://proxy.test",bearer_token:"fixture"}}));
      return Response.json(true);
    }
    return this.owner.fetch(req);
  }
  alarm() { return this.owner.alarm(); }
}
`;

export async function exerciseReattach(config) {
  config.manifest.modules["reattach.js"] = {type:"esm", contents:Buffer.from(driver)};
  config.manifest.mainModule = "reattach.js";
  const operations = new Map();
  const streams = new Map();
  const effects = [];
  const posts = [];
  const terminal = { type:"done", answer:"finished", external_session_id:"retained" };
  const outbound = async req => {
    const { origin, pathname } = new URL(req.url);
    assert.equal(origin, "https://proxy.test");
    assert.equal(req.headers.get("authorization"), "Bearer fixture");
    if (pathname === "/v1/turns/stream") {
      const { operation_id, session_id } = await req.json();
      posts.push(session_id);
      assert.match(operation_id, /^[0-9a-f]{64}$/);
      assert.ok(!operations.has(operation_id));
      operations.set(operation_id, session_id);
      return new Response(new ReadableStream({ start(controller) {
        streams.set(session_id, controller);
        if (["executed","completed"].includes(session_id)) {
          effects.push(session_id);
          controller.enqueue(Buffer.from('data: {"type":"tool_result","tool":"append","output":"ok"}\n\n'));
        } else {
          controller.enqueue(Buffer.from(": waiting\n\n"));
        }
      }}), {headers:{"content-type":"text/event-stream"}});
    }
    assert.equal(req.method, "GET");
    const [, , , operation_id, stream] = pathname.split("/");
    const id = operations.get(operation_id);
    assert.ok(id);
    if (id === "before") return new Response(null, {status:404});
    if (stream) {
      assert.equal(stream,"stream");
      assert.ok(["running","executed"].includes(id));
      if (id === "running") effects.push(id);
      return new Response("data: "+JSON.stringify(terminal)+"\n\n", {headers:{"content-type":"text/event-stream"}});
    }
    if (id !== "completed") return Response.json({operation_id, phase:"running"});
    return Response.json({operation_id, phase:"terminal", receipt:terminal});
  };
  const options = {cf:false,workers:[{config,dev:{outboundService:{type:"fetcher",handler:outbound}}}]};
  const mf = new Miniflare(options);
  const { device_token: token } = await enrollDevice(mf, config);
  const request = (path, body) => mf.dispatchFetch("http://localhost"+path,{
    headers:{authorization:"Bearer "+token},
    ...(body && {method:"POST",body:JSON.stringify(body)}),
  });
  try {
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const owner = id => ns.get(ns.idFromName(id));
    await request("/pool/projection");
    await owner("sandbox-pool").fetch("https://test/configure");
    for (const session_id of ["before","running","executed","completed"]) {
      const path = "/sessions/"+session_id;
      const turn = await request(path+"/turn/stream",{
        session_id, prompt:"once", model_config:{provider:"acp:codex",model:"codex"},
      });
      const output = turn.text().catch(() => "");
      for (let i=0; i<200 && !streams.has(session_id); i++) await delay(10);
      if (!streams.has(session_id)) assert.fail(await output);
      await owner(session_id).fetch("https://test/reset").catch(() => {});
      const resume = async () => (await request(path+"/resume",{session_id})).json();
      const result = await resume();
      assert.equal(result.phase?.phase,session_id === "before" ? "failed":"completed",JSON.stringify(result));
      assert.deepEqual((await resume()).phase,result.phase);
      const {events} = await (await request(path+"/events")).json();
      assert.equal(events.filter(e=>["error","assistant_message"].includes(e.kind)).length,1);
    }
    assert.deepEqual(posts,["before","running","executed","completed"]);
    assert.deepEqual(effects,["running","executed","completed"]);
    await exerciseTurnWatch(mf, request, streams, options);
    console.log("Session DO resets at four stages used GET recovery with one effect per accepted turn");
  } finally {
    for (const controller of streams.values()) {
      try { controller.close(); } catch {}
    }
    await mf.dispose();
  }
}
