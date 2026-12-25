import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { resolve } from "node:path";
import { enrollDevice } from "./account.mjs";
import { Miniflare } from "miniflare";

const dir = resolve(process.argv[2], ".cloudflare/output/v1/workers/default");
const config = JSON.parse(readFileSync(resolve(dir, "worker.config.json")));
config.env.NACHO_BOOTSTRAP_TOKEN = { type: "text", value: randomUUID() };
config.manifest.modulesRoot = resolve(dir, "bundle");
delete config.manifest.type;
for (const [name, module] of Object.entries(config.manifest.modules)) {
  module.contents = readFileSync(resolve(dir, "bundle", name));
}
const driver = `
import { NachoSessionDo as Session } from "./entry.js";
export { default, SandboxContainer } from "./entry.js";
export class NachoSessionDo {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.owner = new Session(ctx, env);
  }
  fetch(req) {
    if (new URL(req.url).pathname === "/configure") {
      this.ctx.storage.sql.exec("INSERT OR REPLACE INTO kv VALUES ('acp_remote','config',?)",
        JSON.stringify({active_host_id:"http", static_http:{endpoint_url:"https://proxy.test",bearer_token:"fixture"}}));
      return Response.json(true);
    }
    return this.owner.fetch(req);
  }
  alarm() { return this.owner.alarm(); }
}`;
config.manifest.modules["sequence.js"] = {type:"esm", contents:Buffer.from(driver)};
config.manifest.mainModule = "sequence.js";
const frame = value => "data: " + JSON.stringify(value) + "\n\n";
const outbound = async req => {
  assert.equal(req.url, "https://proxy.test/v1/turns/stream");
  const activity = {
    type:"activity", kind:"notice", data:{title:"Replay once"}, event_kind:"agent_activity",
    operation_id:"replay", seq:1, turn_id:1,
  };
  const events = [
    activity,
    activity,
    {type:"usage", input_tokens:11, output_tokens:2},
    {type:"usage", input_tokens:12, output_tokens:5, context_used:31, context_window:100},
    {type:"done", answer:"finished", external_session_id:"retained"},
  ];
  return new Response(events.map(frame).join(""), {headers:{"content-type":"text/event-stream"}});
};
const mf = new Miniflare({cf:false, workers:[{config, dev:{outboundService:{type:"fetcher",handler:outbound}}}]});
const { device_token: token, device_id } = await enrollDevice(mf, config);
const request = (path, body) => mf.dispatchFetch("http://localhost" + path, {
  headers:{authorization:"Bearer " + token},
  ...(body && {method:"POST",body})
});
const base = "/sessions/parent";
const reads = [];
const statuses = [];
const sequences = [];
const streamPaths = [];
let duplicate;
const legacy = [
  {type:"kv_put", namespace:"fixture", key:"unexpected", value:true},
  {type:"kv_delete", namespace:"fixture", key:"keep"},
  {type:"log_append", stream:"injected", seq:1, data:"unexpected"},
];

async function serve(req, res) {
  assert.equal(req.headers.authorization, "Bearer " + token);
  const url = new URL(req.url, "http://localhost");
  if (url.pathname === base + "/events") reads.push(Object.fromEntries(url.searchParams));
  let body = "";
  for await (const chunk of req) body += chunk;
  const response = await request(req.url, body);
  if (!req.url.endsWith("/stream")) {
    res.writeHead(response.status, {"content-type":"application/json"});
    return res.end(await response.text());
  }
  res.writeHead(200, {"content-type":"text/event-stream"});
  streamPaths.push(url.pathname);
  const reconnect = req.url.endsWith("/resume/stream");
  if (reconnect) {
    res.write(frame(duplicate));
  } else {
    for (const op of legacy) res.write(frame(op));
    const child = await (await request(base + "/events?child=child")).json();
    res.write(frame({type:"event", event:child.events[1]}));
  }
  let pending = "";
  for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
    pending += chunk;
    const lines = pending.split("\n");
    pending = lines.pop();
    for (const line of lines) {
      if (!line.startsWith("data:")) continue;
      const value = JSON.parse(line.slice(5));
      assert.ok(!legacy.some(op => op.type === value.type));
      if (!reconnect && value.type === "done") continue;
      if (value.type === "status") statuses.push(value.status);
      if (value.type === "event") {
        sequences.push(value.event.seq);
        if (value.event.seq === 2) continue;
        if (value.event.kind === "usage_recorded") duplicate = value;
        res.write(frame(value));
      }
      res.write(frame(value));
    }
  }
  res.end();
}

const server = createServer((req,res) => serve(req,res).catch(error => {
  console.error(error);
  res.destroy(error);
  process.exitCode = 1;
}));
try {
  await request("/pool/projection");
  const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
  await ns.get(ns.idFromName("sandbox-pool")).fetch("https://test/configure");
  const session = async (method, input) => {
    const response = await request(base + "/service/service.session/" + method, JSON.stringify(input));
    assert.equal(response.status, 200, await response.text());
  };
  await session("create_child_session", {id:"child",parent_session_id:"parent",title:"Child"});
  for (const [kind, content] of [["user_message","child question"],["assistant_message","child answer"]]) {
    await session("append_event", {session_id:"child",kind,payload:{content}});
  }
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const test = spawn("cargo", ["test", "--locked", "-p", "nacho-host-local", "--test", "remote_sequence_e2e",
    "reconnect_miniflare", "--", "--ignored", "--nocapture"], {
    stdio:"inherit", cwd:new URL("../../../../", import.meta.url),
    env:{...process.env, NACHO_TEST_SEQUENCE_TOKEN:token, NACHO_TEST_SEQUENCE_DEVICE_ID:device_id,
      NACHO_TEST_SEQUENCE_URL:"http://127.0.0.1:" + server.address().port},
  });
  assert.equal((await once(test, "exit"))[0], 0);
  assert.deepEqual(streamPaths, [base + "/turn/stream", base + "/resume/stream", base + "/resume/stream"]);
  assert.deepEqual(sequences, [1, 2, 3, 4, 5, 6]);
  assert.ok(statuses.some(s => s.running && s.session_id === "parent"));
  assert.equal(statuses.at(-1).running, false);
  assert.equal(duplicate.event.seq, 4);
  assert.ok(reads.some(r => !r.child && r.after_seq === "1" && r.limit === "1"));
  assert.ok(reads.some(r => r.child === "child" && r.after_seq === "0" && r.limit === "1"));
  assert.ok(reads.some(r => !r.child && r.after_seq === "6"));
  console.log("Verified live root and child gaps, duplicate usage, reconnect and SQLite restart");
} finally {
  server.close();
  await mf.dispose();
}
