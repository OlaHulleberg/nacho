import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { enrollDevice } from "./account.mjs";
import { Miniflare } from "miniflare";

const driver = `
import { NachoSessionDo as Session } from "./entry.js";
export { default, SandboxContainer } from "./entry.js";
export class NachoSessionDo {
  constructor(ctx,env) {
    this.ctx = ctx;
    this.grants = [];
    this.writes = [];
    const sql = ctx.storage.sql;
    const exec = sql.exec.bind(sql);
    this.legacy = () => {
      exec("CREATE TABLE kv (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (namespace, key))");
      exec("INSERT INTO kv VALUES ('acp_host_boat','config',?)",JSON.stringify({proxy_token:"old-secret"}));
      exec("INSERT INTO kv VALUES ('acp_host_boat','vm_state',?)",JSON.stringify({endpoint_url:"old-private"}));
      exec("INSERT INTO kv VALUES ('sandbox_boat','config',?)",JSON.stringify({api_key:"old-key"}));
      exec("INSERT INTO kv VALUES ('acp_remote','config',?)",JSON.stringify({active_host_id:"ignored"}));
    };
    sql.exec = (query,...args) => {
      if (query.startsWith("INSERT")) this.writes.push(args);
      return exec(query,...args);
    };
    this.owner = new Session(ctx,env);
  }
  async fetch(req) {
    const path = new URL(req.url).pathname;
    if (path === "/legacy") {
      this.legacy();
      return Response.json(true);
    }
    if (path === "/inspect") {
      const sql = this.ctx.storage.sql;
      return Response.json({ grants:this.grants, writes:this.writes,
        kv:sql.exec("SELECT * FROM kv").toArray(),logs:sql.exec("SELECT * FROM logs").toArray(),
        schedule:JSON.parse(await this.ctx.storage.get("alarm-schedule-v1") ?? "{}") });
    }
    if (path === "/expire-hot-window") {
      const sql = this.ctx.storage.sql;
      const row = sql.exec("SELECT value FROM kv WHERE namespace = 'acp_host_boat' AND key = 'vm_state'").one();
      const state = JSON.parse(row.value);
      state.verified_at_ms = 1;
      sql.exec("UPDATE kv SET value = ? WHERE namespace = 'acp_host_boat' AND key = 'vm_state'", JSON.stringify(state));
      return Response.json(true);
    }
    const result = await this.owner.fetch(req);
    if (path === "/internal/acp-grant" && result.ok) {
      const value = await result.clone().json();
      const {revision,ticket,expires_at_ms} = value;
      this.grants.push({ revision,ticket,ttl:expires_at_ms-Date.now() });
      if (this.grants.length === 3) return Response.json({...value,expires_at_ms:0});
    }
    return result;
  }
  alarm(){return this.owner.alarm();}
}
`;

const digest = value => createHash("sha256").update(value).digest("hex");

export async function exerciseOwnership(config) {
  const key = randomUUID();
  const proxy = "https://private-proxy.test";
  const identity = {ok:true,version:"0.1.3",proxy_api:17,build_id:"abcd12345678",instance_generation:"1"};
  const vm = {id:"shared", state:"stopped"};
  const streams = new Map();
  const backups = [];
  const workspace = {id:"workspace",state:"running",snapshotAvailable:false};
  const deleted = [];
  let wakes = 0, repairs = 0, bearer, quotaFailure = false;
  async function outbound(req) {
    const url = new URL(req.url);
    if (url.pathname.endsWith("/acp-proxy-latest/manifest.json")) {
      assert.equal(req.headers.has("authorization"), false);
      const { version, build_id, proxy_api } = identity;
      const tag = "acp-proxy-" + build_id + "-1-1";
      const filename = "nacho-acp-proxy-linux-x86_64";
      const manifest = {
        schema_version: 1, tag: "acp-proxy-latest", immutable_tag: tag,
        version, build_id, proxy_api, proxy_api_min: 15, git_sha: build_id.padEnd(40, "0"),
        artifacts: { x86_64: {
          filename, url: new URL(`../${tag}/${filename}`, url).href, size: 256, sha256: "a".repeat(64),
        } },
      };
      return new Response(JSON.stringify(manifest), { headers: { "content-type": "application/octet-stream" } });
    }
    if (url.origin === proxy) {
      assert.equal(req.headers.get("authorization"), "Bearer " + bearer);
      if (url.pathname === "/health") return Response.json(identity);
      assert.equal(url.pathname, "/v1/turns/stream");
      const turn = await req.json();
      assert.equal(turn.harness.id,"codex");
      assert.equal(turn.mcp.url, "http://localhost/sessions/"+turn.session_id+"/mcp");
      return new Response(new ReadableStream({ start(controller) {
        streams.set(turn.session_id,controller);
        controller.enqueue(Buffer.from('data: {"type":"delta","text":"hi"}\n\n'));
      }}),{headers:{"content-type":"text/event-stream"}});
    }
    assert.equal(url.origin,"https://boat.dev");
    assert.equal(req.headers.get("authorization"),"Bearer " + key);
    switch (req.method + " " + url.pathname.replace("/api/v1/sandboxes","")) {
      case "GET /api/v1/saved-snapshots": return Response.json({snapshots:backups});
      case "GET /api/v1/snapshots": return Response.json({snapshots:[]});
      case "POST /api/v1/saved-snapshots": {
        const {name,sandboxId} = await req.json();
        assert.equal(sandboxId,vm.id);
        const snapshot = {name,sourceSandboxId:sandboxId,status:"ready",snapshotId:"saved",createdAt:new Date().toISOString()};
        backups.push(snapshot);
        return Response.json({ok:true,snapshot},{status:202});
      }
      case "GET ": return Response.json({sandboxes:deleted.length ? [vm] : [vm,workspace]});
      case "GET /workspace": return Response.json(workspace);
      case "PATCH /workspace":
        workspace.archiveAfter = new Date(Date.now()+300000).toISOString();
        return Response.json(workspace);
      case "POST /workspace/commands":
        return Response.json({exitCode:0,stdout:JSON.stringify({
          source:"boat_vm", files:{}, bases:{}, diffs:{}, deleted_files:[],
          status:{files:[],total_additions:0,total_deletions:0},
        })});
      case "POST /workspace/stop":
        workspace.state = "stopped";
        workspace.archiveAfter = null;
        workspace.updatedAt = new Date().toISOString();
        return Response.json({ok:true});
      case "DELETE /workspace":
        assert.equal(req.headers.get("x-ascii-confirm-delete"),workspace.id);
        deleted.push(workspace.id);
        return Response.json({ok:true,operation:{targetId:workspace.id}},{status:202});
      case "GET /shared":
        if (quotaFailure) return Response.json({message:"Quota exhausted " + key + " Bearer " + token},{status:402});
        return Response.json(vm);
      case "POST /shared/resume":
        wakes++;
        await delay(80);
        vm.state = "running";
        return Response.json({sandbox:vm});
      case "PATCH /shared":
        vm.archiveAfter = new Date(Date.now()+300000).toISOString();
        return Response.json(vm);
      case "POST /shared/commands":
        repairs++;
        bearer = (await req.json()).env.NACHO_ACP_TOKEN;
        assert.ok(bearer);
        return Response.json({exitCode:0,stdout:JSON.stringify(identity)});
      case "POST /shared/host": return Response.json({url:proxy});
      default: assert.fail(req.method+" "+url.pathname);
    }
  }
  config.env.BOAT_API_KEY = { type:"text",value:key };
  config.manifest.modules["ownership.js"] = {type:"esm",contents:Buffer.from(driver)};
  config.manifest.mainModule = "ownership.js";
  const mf = new Miniflare({cf:false,workers:[{config,dev:{outboundService:{type:"fetcher",handler:outbound}}}]});
  const { device_token: token } = await enrollDevice(mf, config);
  const post = (path,input) => mf.dispatchFetch("http://localhost"+path,{
    method:"POST",headers:{authorization:"Bearer "+token},body:JSON.stringify(input),
  });
  try {
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const inspect = async id => (await ns.get(ns.idFromName(id)).fetch("https://test/inspect")).json();
    const deployment = "pool-" + ns.idFromName("sandbox-pool").toString();
    const org = "key-" + digest(key);
    vm.labels = {nacho_managed:"true",nacho_deployment:deployment,nacho_org:org,
      nacho_role:"acp-proxy",nacho_generation:"0",
      nacho_claim:digest(JSON.stringify([org,deployment,"acp-proxy",0,null]))};
    workspace.labels = {...vm.labels,nacho_role:"workspace",nacho_session:digest("one"),
      nacho_claim:digest(JSON.stringify([org,deployment,"workspace",0,"one"]))};
    assert.equal((await post("/internal/acp-grant",{})).status,404);
    assert.equal((await post("/pool/manage",{service:"service.acp_remote",method:"prepare_endpoint"})).status,403);
    const ids = ["one","two"];
    await ns.get(ns.idFromName("one")).fetch("https://test/legacy");
    const [settings,...turns] = await Promise.all([
      post("/pool/manage",{service:"service.acp_remote",method:"check_health",input:null}),
      ...ids.map(session_id=>post("/sessions/"+session_id+"/turn/stream",{
        session_id,prompt:"test",model_config:{provider:"acp:codex",model:"codex"},
      })),
    ]);
    const status = await settings.json();
    assert.equal(status.state,"healthy",JSON.stringify(status));
    assert.ok(!JSON.stringify(status).includes(proxy));
    for(let n=0;n<200 && streams.size<2;n++) await delay(10);
    assert.equal(wakes,1);
    assert.equal(repairs,1);
    assert.equal(streams.size,2);
    const pool = await inspect("sandbox-pool");
    assert.equal(pool.grants.length,2);
    assert.equal(Object.keys(pool.schedule.leases.shared.holders).length,2);
    for(const {ttl,revision,ticket} of pool.grants) {
      assert.ok(ttl>0 && ttl<=30000);
      assert.equal(revision,1);
      assert.ok(pool.schedule.leases.shared.holders[ticket.operation_id]);
    }
    for (const [id,controller] of streams) {
      controller.enqueue(Buffer.from('data: {"type":"done","answer":"ok","external_session_id":"ext-'+id+'"}\n\n'));
      controller.close();
    }
    streams.clear();
    for (const turn of turns) assert.match(await turn.text(),/"answer":"ok"/);
    for(const id of ids) {
      const session = await inspect(id);
      for (const secret of [key,proxy,bearer,"old-secret","old-private","old-key"]) assert.ok(!JSON.stringify(session).includes(secret));
      assert.ok(!session.writes.some(([ns,k])=>ns==="acp_host_boat" || (["acp_remote","sandbox_boat"].includes(ns) && k==="config")));
      assert.ok(session.kv.some(row=>row.value.includes("ext-"+id)));
    }
    assert.ok((await inspect("sandbox-pool")).schedule.leases.shared.idle_at);
    const rejected = await post("/sessions/expired/turn/stream", {
      session_id:"expired", prompt:"test", model_config:{provider:"acp:codex",model:"codex"},
    });
    assert.match(await rejected.text(), /Invalid or expired pool grant/);
    const released = await inspect("sandbox-pool");
    assert.equal(released.grants.length,3);
    assert.deepEqual(released.schedule.leases.shared.holders,{});
    assert.equal(streams.size,0);
    await ns.get(ns.idFromName("sandbox-pool")).fetch("https://test/expire-hot-window");
    quotaFailure = true;
    const denied = await post("/sessions/quota/turn/stream", {
      session_id:"quota", prompt:"test", model_config:{provider:"acp:codex",model:"codex"},
    });
    const failure = await denied.text();
    assert.match(failure, /sandbox_quota_exhausted/);
    assert.match(failure, /Quota exhausted/);
    assert.ok(!failure.includes(key) && !failure.includes(token));
    quotaFailure = false;
    const projection = await post("/pool/manage", {
      service:"service.acp_remote",method:"check_health",input:null,include_acp_projection:true,
    });
    const projected = await projection.json();
    assert.equal(projected.result.state,"healthy");
    assert.equal(projected.acp_projection.active_host_id,"boat");
    assert.deepEqual(projected.acp_projection.dismissed,{});
    console.log("Pool grants preserve redacted quota failures and management returns the ACP projection");
    const manage = async (service,method) => {
      const response = await post("/pool/manage",{service,method,input:null});
      assert.equal(response.status,200);
      return response.json();
    };
    const [update] = await manage("service.update_provider.acp_proxy", "list");
    assert.equal(update.latest_build_id, identity.build_id);
    assert.equal(update.latest_version, identity.version);
    assert.equal(update.status, "current");
    console.log("Pool decoded and cached the binary ACP release manifest");
    const saved = await manage("service.acp_host.boat","save_saved_snapshot");
    assert.equal(backups.length,1);
    const binding = await post("/sessions/one/service/service.storage/kv_put",{
      namespace:"sandbox_boat_sessions",key:"one",value:{sandbox_id:workspace.id,hydrated:true},
    });
    assert.equal(binding.status,200);
    const release = await post("/sessions/one/service/service.sandbox.boat/release_workspace",{session_id:"one"});
    assert.equal(release.status,200,await release.text());
    const report = await manage("service.sandbox.boat","inventory");
    assert.equal(report.enabled,false);
    assert.deepEqual(report.deletion_requested,[]);
    assert.equal(report.resources.find(item=>item.id===saved.data.name).classification,"pinned");
    assert.equal(report.resources.find(item=>item.id===vm.id).classification,"owned_active");
    assert.equal((await post("/internal/workspace-proof",{})).status,404);
    assert.equal((await post("/sessions/one/service/service.storage/kv_get",{namespace:"boat_lifecycle",key:"workspace:test"})).status,403);
    assert.equal(report.resources.find(item=>item.id===workspace.id).classification,"owned_disposable");
    assert.deepEqual(deleted,[]);
    await delay(30);
    const gc = await post("/pool/manage",{service:"service.sandbox.boat",method:"lifecycle_gc",
      expected_revision:1,operation_id:"scan",input:{enabled:true,grace_ms:20}});
    assert.equal(gc.status,200,await gc.text());
    assert.deepEqual(deleted,[workspace.id]);
    console.log("Pool GC deleted only the released session workspace, retaining the backup and active VM");
    console.log("Settings and two direct streams shared one wake and repair, with two expiring grants and no session secrets");
  } finally {
    for(const stream of streams.values()) stream.close();
    await mf.dispose();
  }
}
