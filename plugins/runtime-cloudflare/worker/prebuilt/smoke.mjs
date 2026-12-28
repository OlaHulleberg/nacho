import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { Miniflare } from "miniflare";
import { exerciseAccount } from "./account.mjs";
import { exerciseCloudGit } from "./git_fixture.mjs";

const dir = resolve(".cloudflare/output/v1/workers/default");
const config = JSON.parse(readFileSync(resolve(dir, "worker.config.json")));
const bootstrap = randomUUID();
config.env.NACHO_BOOTSTRAP_TOKEN = { type: "text", value: bootstrap };
config.manifest.modulesRoot = resolve(dir, "bundle");
delete config.manifest.type;
for (const [name, module] of Object.entries(config.manifest.modules)) {
  module.contents = readFileSync(resolve(dir, "bundle", name));
}
const options = {
  cf: false,
  workers: [{
    config,
    dev: {
      outboundService: { type: "fetcher", handler: outbound },
    },
  }],
};
function githubJson(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function outbound(request) {
  const url = new URL(request.url);
  if (url.hostname !== "api.github.com") {
    return new Response(null, { status: 403 });
  }
  if (url.pathname === "/repos/cloudcat/demo/commits/main") {
    return new Response(null, {status:409});
  }
  if (url.pathname === "/repos/cloudcat/demo/git/trees/" + "d".repeat(40)) {
    return githubJson({truncated:false,tree:[{path:"large.bin",size:4194304,sha:"e".repeat(40)}]});
  }
  if (url.pathname === "/repos/cloudcat/demo/git/trees/" + "a".repeat(40)) {
    return githubJson({truncated:false, tree:[{path:"dir/base.txt", size:4, sha:"b".repeat(40)}]});
  }
  if (url.pathname === "/repos/cloudcat/demo/git/blobs/" + "b".repeat(40)) {
    return githubJson({content:Buffer.from("base").toString("base64")});
  }
  if (request.method === "GET" && url.pathname === "/user") {
    return githubJson({ login: "cloudcat" });
  }
  if (request.method === "POST" && /^\/repos\/[^/]+\/[^/]+\/issues$/.test(url.pathname)) {
    return githubJson({
      number: 5,
      title: "Cloud approval issue",
      state: "open",
      html_url: "https://github.com/cloudcat/demo/issues/5",
    }, 201);
  }
  return githubJson({ message: `unexpected GitHub fixture request ${request.method} ${url.pathname}` }, 404);
}

const mf = new Miniflare(options);

try {
  const token = await exerciseAccount(mf, options);
  const headers = { authorization: `Bearer ${token}` };
  const health = "http://localhost/health";
  assert.equal((await mf.dispatchFetch(health)).status, 401);
  const response = await mf.dispatchFetch(health, { headers });
  assert.equal(response.status, 200);
  const { ok, worker_api, release, capabilities } = await response.json();
  assert.equal(ok, true);
  assert.equal(worker_api, 6);
  assert.equal(release.worker_api, worker_api);
  assert.ok(capabilities.includes("account_sync_v1"));
  assert.equal(release.min_api, 6);
  assert.ok(release.min_api <= worker_api && release.max_api >= worker_api);
  assert.equal(release.do_schema, 1);
  assert.equal(release.build_id, `cf-${release.sequence}-${release.git_sha}`);
  if (process.argv[2]) writeFileSync(process.argv[2], JSON.stringify(release));
  const session = await mf.dispatchFetch("http://localhost/sessions/test/events", { headers });
  assert.equal(session.status, 200);
  assert.deepEqual((await session.json()).events, []);
  await exerciseWorkspace(headers);
  await exerciseBase(headers);
  await exerciseCloudGit(config);
} finally {
  await mf.dispose();
}

if (config.env.NACHO_STORAGE) {
  const { exerciseRetention } = await import("./retention.mjs");
  await exerciseRetention(config);
} else {
  const { exercisePool } = await import("./pool.mjs");
  await exercisePool(structuredClone(config));
  const { exerciseOwnership } = await import("./ownership.mjs");
  await exerciseOwnership(structuredClone(config));
  const { exerciseReattach } = await import("./reattach.mjs");
  await exerciseReattach(structuredClone(config));
  const { exerciseLeases } = await import("./leases.mjs");
  await exerciseLeases(config, randomUUID());
}

async function exerciseInputs(request, session_id) {
  const partBytes = 5 * 1024 * 1024;
  const bytes = Buffer.alloc(2 * partBytes + 73, Buffer.from([0x50, 0x4b, 0, 0xff, 0x80]));
  const file = {id: "att_archive", name: "example.zip", mime_type: "application/octet-stream", size_bytes: bytes.length};
  const input = {session_id, file, bytes_base64: "!!!!"};
  const rejected = await request("attachments", input, 500);
  assert.match(rejected.error, /attachment/i);
  if (!config.env.NACHO_STORAGE) return;
  let pending = null;
  for (let offset = 0; offset < bytes.length; offset += partBytes) {
    const bytes_base64 = bytes.subarray(offset, offset + partBytes).toString("base64");
    const receipt = await request("attachments", {session_id, file, pending, bytes_base64});
    if (offset + partBytes >= bytes.length) {
      assert.deepEqual(receipt.complete, file);
    } else {
      pending = receipt.continue;
      assert.equal(pending.etags.length, 1 + offset / partBytes);
    }
  }
  const bucket = await mf.getR2Bucket("NACHO_STORAGE");
  const {objects} = await bucket.list({prefix: "nacho/inputs/v1/"});
  assert.equal(objects.length, 1);
  const object = await bucket.get(objects[0].key);
  assert.deepEqual(JSON.parse(object.customMetadata.attachment), file);
  const hash = value => createHash("sha256").update(value).digest("hex");
  assert.equal(hash(Buffer.from(await object.arrayBuffer())), hash(bytes));
  await request("service/service.file_store/resolve_for_session", {session_id, id: file.id}, 403);
}

async function exerciseBase(headers) {
  const session_id = "repo";
  if (config.env.NACHO_STORAGE) {
    const bucket = await mf.getR2Bucket("NACHO_STORAGE");
    await bucket.put("git/cloudcat/demo/git/trees/" + "a".repeat(40) + "?recursive=1",
      JSON.stringify({truncated:false,tree:[{path:"private",size:4,sha:"b".repeat(40)}]}));
  }
  const hydration = {remote_url: "https://github.com/cloudcat/demo.git", commit:"a".repeat(40)};
  const revision = createHash("sha256").update(JSON.stringify([session_id, "", "test", {}, [], hydration])).digest("hex");
  async function post(path, body) {
    const res = await mf.dispatchFetch("http://localhost/sessions/repo/" + path, {
      headers, method:"POST", body:JSON.stringify(body),
    });
    const value = await res.json();
    assert.equal(res.status, 200, JSON.stringify(value));
    return value;
  }
  await post("workspace/commit", {manifest:{files:{},parent:"",project:"test",deleted_files:[],revision}, hydration});
  const workspace = (op, args={}) => post("service/service.exec/workspace", {session_id, op, ...args});
  const path = "dir/base.txt";
  assert.deepEqual((await workspace("list_files")).listed, [path]);
  assert.equal((await workspace("read_file", {path:"/workspace/"+path})).content, "base");
  await workspace("edit_file", {path,old_text:"base",new_text:"edited"});
  const result = await post("service/service.exec/exec", {session_id, language:"shell",code:"cat "+path,workspace_deferred:true});
  assert.equal(result.stdout, "edited");
  assert.equal(result.backend_used, "cf-shell");
  await workspace("delete_file",{path});
  assert.deepEqual((await workspace("list_files")).listed, []);
  const changes = await mf.dispatchFetch("http://localhost/sessions/repo/changes", {headers});
  const delta = await changes.json();
  assert.equal(changes.status, 200, JSON.stringify(delta));
  assert.deepEqual(delta.deleted_files,[path]);
  const offline = {...hydration, commit:"c".repeat(40)};
  const localRevision = createHash("sha256").update(JSON.stringify([session_id, revision, "test", {}, [], offline])).digest("hex");
  await post("workspace/commit", {manifest:{files:{},parent:revision,project:"test",deleted_files:[],revision:localRevision}, hydration:offline});
  await workspace("write_file",{path:"local.txt",content:"offline"});
  assert.deepEqual((await workspace("list_files")).listed, ["local.txt"]);
  let parent = localRevision;
  async function updateBase(source) {
    const revision = createHash("sha256").update(JSON.stringify([session_id,parent,"test",{},[],source])).digest("hex");
    await post("workspace/commit",{manifest:{files:{},parent,project:"test",deleted_files:[],revision},hydration:source});
    parent = revision;
  }
  await updateBase({...hydration,commit:"d".repeat(40)});
  const large = {path:"large.bin"};
  assert.equal((await workspace("stat",large)).file_sizes[large.path],4194304);
  await workspace("write_file",{...large,content:"small"});
  assert.equal((await workspace("read_file",large)).content,"small");
  await updateBase({remote_url:hydration.remote_url,branch:"main"});
  await workspace("write_file",{path:"empty.txt",content:"first"});
  assert.equal((await workspace("read_file",{path:"empty.txt"})).content,"first");
  console.log("Lazy repository, overlay and tombstones passed without sandbox");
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
  for (const path of ["workspace", "workspace/restore-cache", "workspace/save-cache", "hydrate"]) {
    await request(path, {}, 404);
  }
  const hash = value => createHash("sha256").update(value).digest("hex");
  const stamp = text => ({sha256: hash(text), size: Buffer.byteLength(text)});
  const manifest = (files, parent = "", deleted_files = []) => ({
    files, parent, project: "test", deleted_files,
    revision: hash(JSON.stringify([session, parent, "test", files, deleted_files, null])),
  });
  const stage = (revision, files) => request("workspace/batch", {revision, files});
  const commit = (manifest, status) => request("workspace/commit", {manifest, hydration:null}, status);
  const snapshot = async () => (await request("workspace")).files;
  const first = manifest({a: stamp("abc"), b: {...stamp("ü"),mode:0o755}});
  assert.deepEqual(await stage(first.revision, {a:"abc"}), {revision:first.revision, staged:{a:stamp("abc")}});
  await commit(first, 409);
  assert.deepEqual(await snapshot(), {});
  assert.deepEqual(await request("workspace/manifest"), {
    committed: null,
    pending: { revision: first.revision, staged: { a: stamp("abc") } },
    owner: {
      owner_kind: "isolate",
      owner_instance_id: null,
      boot_id: null,
      epoch: 1,
      head_seq: 0,
      mirror_seq: 0,
      snapshot_seq: 0,
    },
  });
  await stage(first.revision, {b:"invalid"});
  await commit(first, 409);
  await stage(first.revision, {b:"ü"});
  assert.deepEqual(await commit(first), {committed:first});
  assert.deepEqual(await commit(first), {committed:first});
  assert.deepEqual(await snapshot(), {a:"abc",b:"ü"});
  await exerciseIsolateReuse(request, session);
  await request("service/service.session/create_session", {id: session});
  await exerciseInputs(request, session);
  const attached = await request("service/service.tools/invoke", {
    session_id: session, tool_name: "attach_file", arguments: {path: "b"},
  });
  assert.equal(attached.ok, true, JSON.stringify(attached));
  const duplicate = await request("service/service.tools/invoke", {
    session_id: session, tool_name: "attach_file", arguments: {path: "b"},
  });
  assert.equal(duplicate.ok, true, JSON.stringify(duplicate));
  const {events} = await request("events");
  const copies = events.filter(event => event.kind === "assistant_attachment");
  assert.equal(copies.length, 2);
  const { timestamp_ms: firstTime, ...file } = copies[0].payload;
  const { timestamp_ms: secondTime, ...duplicateFile } = copies[1].payload;
  assert.ok(Number.isSafeInteger(firstTime) && Math.abs(firstTime - Date.now()) < 60000);
  assert.ok(Number.isSafeInteger(secondTime) && secondTime >= firstTime);
  assert.equal(file.name, "b");
  assert.ok(Math.abs(file.expires_at_ms - Date.now() - 30 * 86400000) < 60000);
  assert.deepEqual(duplicateFile, file);
  assert.equal(file.size_bytes, 2);
  assert.ok(!JSON.stringify(events).includes("bytes_base64"));
  const second = manifest({a:stamp("abc")}, first.revision, ["b"]);
  assert.deepEqual(await commit(second), {committed:second});
  assert.deepEqual(await snapshot(), {a:"abc"});
  const download = await request("service/service.tools/read_attachment", {
    session_id: session, id: file.id,
  });
  if (config.env.NACHO_STORAGE) {
    assert.equal(download.bytes_base64, undefined);
    assert.ok(!JSON.stringify(events).includes("download_url"));
    const url = download.download_url;
    assert.ok(url.startsWith("http://localhost/attachments/v1/"), JSON.stringify(download));
    const blob = await mf.dispatchFetch(url);
    assert.equal(blob.status, 200);
    assert.equal(blob.headers.get("content-disposition"), "attachment; filename*=UTF-8''b");
    assert.equal(await blob.text(), "ü");
    const part = await mf.dispatchFetch(url, {headers: {range: "bytes=1-"}});
    assert.equal(part.status, 206);
    assert.equal(part.headers.get("content-range"), "bytes 1-1/2");
    assert.deepEqual(new Uint8Array(await part.arrayBuffer()), Uint8Array.of(0xbc));
    const wrong = url.slice(0, -1) + (url.endsWith("a") ? "b" : "a");
    assert.equal((await mf.dispatchFetch(wrong)).status, 404);
    assert.equal((await mf.dispatchFetch(url, {method: "PUT", body: "bad"})).status, 404);
    const bucket = await mf.getR2Bucket("NACHO_STORAGE");
    const {objects} = await bucket.list({prefix: "nacho/outputs/v1/"});
    assert.deepEqual(objects.map(object => object.size), [2]);
  } else {
    assert.equal(Buffer.from(download.bytes_base64, "base64").toString(), "ü");
  }
  await request("service/service.storage/kv_list", {namespace:"tool_outputs_v1"}, 403);
  await commit(first, 409);
  await request("service/service.exec/workspace", {session_id:session,op:"write_file",path:"a",content:"remote"});
  const third = manifest({a:stamp("local")}, second.revision);
  await stage(third.revision, {a:"local"});
  assert.deepEqual((await request("changes")).files, {a:"remote"});
  assert.deepEqual(await commit(third), {committed:third});
  const files = await snapshot();
  const conflict = Object.keys(files).find(path => /^\.nacho\/conflicts\/local\/\d+\/a$/.test(path));
  assert.ok(conflict, "Expected a conflict copy of the displaced file");
  assert.deepEqual(files, {a:"local", [conflict]:"remote"});
  assert.deepEqual((await request("changes")).files, {[conflict]:"remote"});
  assert.deepEqual((await request("workspace/manifest")).committed, third);
  await request("service/service.session/fork_session", {
    source_session_id: session, new_session_id: "copy", up_to_seq: copies[0].seq,
  });
  await request("service/service.session/delete_session", {id: session});
  const retained = await request("service/service.tools/read_attachment", {
    session_id: session, id: file.id,
  });
  if (config.env.NACHO_STORAGE) {
    assert.equal(await (await mf.dispatchFetch(retained.download_url)).text(), "ü");
  } else {
    assert.equal(retained.bytes_base64, download.bytes_base64);
  }
  await request("service/service.session/delete_session", {id: "copy"});
  if (config.env.NACHO_STORAGE) {
    const bucket = await mf.getR2Bucket("NACHO_STORAGE");
    assert.equal((await bucket.list({prefix: "nacho/outputs/v1/"})).objects.length, 0);
    assert.equal((await bucket.list({prefix: "nacho/inputs/v1/"})).objects.length, 0);
    assert.equal((await mf.dispatchFetch(retained.download_url)).status, 404);
  }
  const gone = await mf.dispatchFetch("http://localhost/sessions/manifest/service/service.tools/read_attachment", {
    headers, method: "POST", body: JSON.stringify({session_id: session, id:file.id}),
  });
  assert.equal(gone.status, 404);
  console.log("Attachment deadline, fork, final deletion and access revocation passed");
}

async function exerciseIsolateReuse(request, session) {
  const read = await request("service/service.exec/workspace", {
    session_id: session, op: "read_file", path: "a",
  });
  assert.equal(read.content, "abc");
  assert.equal(read.total_lines, 1);
  const listed = await request("service/service.exec/workspace", {
    session_id: session, op: "list_files", prefix: "",
  });
  assert.deepEqual(listed.listed, ["a", "b"]);
  const sizes = await request("service/service.exec/workspace", {
    session_id: session, op: "file_sizes",
  });
  assert.deepEqual(sizes.file_sizes, { a: 3, b: 2 });

  const shellFirst = await request("service/service.exec/exec", {
    session_id: session, language: "shell", code: "cat a", workspace_deferred: true,
  });
  assert.equal(shellFirst.exit_code, 0, JSON.stringify(shellFirst));
  assert.equal(shellFirst.stdout, "abc");
  assert.equal(shellFirst.backend_used, "cf-shell");
  const shellSecond = await request("service/service.exec/exec", {
    session_id: session, language: "shell", code: "ls", workspace_deferred: true,
  });
  assert.equal(shellSecond.exit_code, 0, JSON.stringify(shellSecond));
  assert.ok(shellSecond.stdout.includes("a") && shellSecond.stdout.includes("b"), JSON.stringify(shellSecond));
  assert.equal(shellSecond.backend_used, "cf-shell");

  const jsCode = "return await fs.read('a') + ':' + (await fs.list('.')).join(',') + ':' + (await fs.list('/workspace/')).join(',');";
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const jsRes = await request("service/service.exec/exec", {
      session_id: session, language: "js", code: jsCode, workspace_deferred: true,
    });
    assert.equal(jsRes.exit_code, 0, JSON.stringify(jsRes));
    assert.equal(jsRes.stdout, "abc:a,b:a,b");
    assert.equal(jsRes.backend_used, "cf-isolate");
  }
  const program = await request("service/service.codemode/run", {
    session_id: session, language: "js",
    code: `const defs = await listTools();
      if (!defs.some(t => t.name === 'listener_list')) throw Error('missing tool');
      const result = await tools.listener_list({});
      return JSON.stringify([await fs.read("a"), result.listeners.length]);`,
  });
  assert.equal(program.exit_code, 0, JSON.stringify(program));
  assert.deepEqual(JSON.parse(program.stdout), ["abc", 0]);
  await request("service/service.exec/workspace", {
    session_id: session, op:"write_file", path:"alias.tmp", content:"existing",
  });
  const aliases = await request("service/service.codemode/run", {
    session_id: session, language: "js",
    code: `fs.write("/home/user/workspace/alias.tmp","alias");
      if ((await fs.read("./alias.tmp")) !== "alias") throw Error("alias read");
      fs.remove("/workspace/alias.tmp");
      try { fs.write("alias.tmp","x".repeat(1024*1024)); } catch {}
      if (await fs.exists("alias.tmp")) throw Error("removed path resurrected");
      throw Error("e".repeat(1024*1024));`,
  });
  assert.equal(aliases.exit_code, 1);
  assert.equal(aliases.stderr, "JavaScript output limit exceeded");
  assert.deepEqual(aliases.files_deleted, ["alias.tmp"]);
  console.log("Workspace, cached isolates, and CodeMode tool RPC passed");
}
