import assert from "node:assert/strict";
import { Miniflare } from "miniflare";
import { enrollDevice } from "./account.mjs";

const fixture = `
import { NachoSessionDo as Session } from "./entry.js";
export { default, SandboxContainer } from "./entry.js";
export class NachoSessionDo {
  constructor(ctx, env) {
    this.restart = () => new Session(ctx, env);
    this.owner = this.restart();
    this.sql = ctx.storage.sql;
  }
  async fetch(req) {
    const path = new URL(req.url).pathname;
    if (path === "/restart") {
      this.owner = this.restart();
      return Response.json(this.sql.exec("SELECT value FROM kv WHERE namespace='ui_conv_window' AND key='history'").one());
    }
    if (path === "/fixture") {
      const { fail, queries = [] } = await req.json();
      for (const query of queries) this.sql.exec(query);
      this.fail = fail;
      return Response.json(true);
    }
    if (path === this.fail) return Response.json({ error: "private-fixture-detail" }, { status: 500 });
    return this.owner.fetch(req);
  }
  alarm() { return this.owner.alarm(); }
}
`;

export async function exerciseDeviceRecovery(config) {
  config.manifest.modules["recovery.js"] = { type: "esm", contents: Buffer.from(fixture) };
  config.manifest.mainModule = "recovery.js";
  const outboundService = { type: "fetcher", handler: () => new Response(null, { status: 403 }) };
  const mf = new Miniflare({ cf: false, workers: [{ config, dev: { outboundService } }] });
  try {
    const { device_token, device_id } = await enrollDevice(mf, config);
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const setup = async (name, fail, ...queries) => {
      const res = await ns.get(ns.idFromName(name)).fetch("https://fixture/fixture", {
        method: "POST", body: JSON.stringify({ fail, queries }),
      });
      assert.equal(res.status, 200);
    };
    const call = async (path, input, status = 200) => {
      const client = { os: "android", form_factor: "mobile", input: "touch", viewport: "compact" };
      const response = await mf.dispatchFetch("http://localhost" + path, {
        headers: { authorization: "Bearer " + device_token, "x-nacho-ui-client": JSON.stringify(client) },
        method: input ? "POST" : "GET", body: JSON.stringify(input),
      });
      assert.equal(response.status, status, path);
      assert.equal(response.headers.get("x-nacho-ui-stage"), status === 500 ? "account" : null);
      const text = await response.text();
      assert.ok(!text.includes("private-fixture-detail") && !text.includes(device_token));
      return JSON.parse(text);
    };
    const name = "device-ui/" + device_id;
    const restart = () => ns.get(ns.idFromName(name)).fetch("https://fixture/restart");
    await checkRecovery(call, setup, { name, restart });
    console.log("Device UI: isolated pending, live and metadata failures, recovery and redaction passed");
  } finally {
    await mf.dispose();
  }
}

async function checkRecovery(call, setup, device) {
  const path = "/ui/device";
  const account = "account-v1";
  const update = async ({ version }) => {
    const data = await call(path + "/update?since=" + version);
    assert.equal(data.kind, "snapshot");
    assert.ok(data.snapshot.version > version);
    return data.snapshot;
  };
  const includes = (page, text) => JSON.stringify(page.root).includes(text);
  const select = session_id => ({
    surface_id: "", plugin_id: "nacho.ui.shell", service: "service.ui.shell",
    action_id: "select_session", payload: { session_id },
  });
  const initial = await call(path);
  for (const id of ["a", "b"]) {
    await call("/sessions/" + id + "/service/service.session/create_session", { id, title: "Thread " + id });
    await call("/sessions/" + id + "/service/service.decisions/create", {
      request: { session_id: id, title: "Approve " + id,
        kind: { kind: "approval", actions: [{ id: "accept", label: "Accept", style: "primary" }] } },
    });
  }
  await setup("a", "/sessions/a/service/service.decisions/list");
  const partial = await update(initial);
  for (const page of [partial, await call(path)]) {
    assert.ok(includes(page, "pending requests are unavailable"));
    assert.ok(!includes(page, "Approve a") && includes(page, "Approve b"));
  }
  assert.equal((await call(path + "/update?since=" + partial.version)).kind, "unchanged");
  await setup("a");
  const recovered = await update(partial);
  assert.ok(!includes(recovered, "pending requests are unavailable"));
  assert.ok(includes(recovered, "Approve a") && includes(recovered, "Approve b"));
  assert.ok((await call(path + "/action", select("a"))).ok);
  const selected = await call(path);
  await setup(account, null, "INSERT OR REPLACE INTO active_runs VALUES('a',9007199254740991)");
  await setup("a", "/internal/device-ui/live");
  const interrupted = await update(selected);
  assert.ok(includes(interrupted, "Live updates are unavailable"));
  await setup("a");
  const restored = await update(interrupted);
  assert.ok(!includes(restored, "Live updates are unavailable"));
  const advance = "UPDATE sync_meta SET rev=rev+1";
  await setup(account, null, "UPDATE threads SET kind='unknown' WHERE session_id='b'", advance);
  const degraded = await update(restored);
  assert.ok(includes(degraded, "invalid details") && !includes(degraded, "Approve b"));
  await call(path + "/action", select("b"), 403);
  await setup(account, null, "UPDATE threads SET kind='thread' WHERE session_id='b'", advance);
  const repaired = await update(degraded);
  assert.ok(!includes(repaired, "invalid details") && includes(repaired, "Approve b"));
  await checkHistoryWindow(call, setup, device, select);
  await setup(account, "/internal/device-ui");
  assert.deepEqual(await call(path, undefined, 500), { error: "device_ui_unavailable" });
  await call(path + "/action", select("a"), 500);
  await setup(account, null, "UPDATE devices SET revoked_at_ms=1");
  await call(path, undefined, 401);
  await call(path + "/update?since=" + repaired.version, undefined, 401);
  await call(path + "/action", select("a"), 401);
}

async function checkHistoryWindow(call, setup, device, select) {
  const path = "/ui/device";
  const act = input => call(path + "/action", input);
  const snapshot = async () => JSON.stringify((await call(path)).root);
  await call("/sessions/history/service/service.session/create_session", { id: "history" });
  await setup("history", null, `
    WITH RECURSIVE pages(seq) AS (VALUES(1) UNION ALL SELECT seq+1 FROM pages WHERE seq<384)
    INSERT INTO logs(stream,seq,data)
    SELECT 'session:history',seq,json_object(
      'kind',CASE seq%16 WHEN 1 THEN 'user_message' WHEN 0 THEN 'assistant_message' ELSE 'progress' END,
      'payload',json_object('content','history-'||seq||'!')) FROM pages
  `);
  await setup(device.name, null, "INSERT INTO kv VALUES('ui_conv_window','history','1')");
  assert.ok((await act(select("history"))).ok);
  const initial = await snapshot();
  assert.ok(initial.includes("history-384!") && !initial.includes("history-129!"));
  const older = await act({
    surface_id: "", service: "service.ui.conversation", plugin_id: "nacho.ui.conversation",
    action_id: "load_older_history", payload: { session_id: "history", before_seq: 257 },
  });
  assert.equal(older.data.earliest_seq, 129);
  assert.ok((await snapshot()).includes("history-129!"));
  await act(select("a"));
  await act(select("history"));
  assert.ok((await snapshot()).includes("history-129!"));
  assert.deepEqual(await (await device.restart()).json(), { value: "1" });
  const cold = await snapshot();
  assert.ok(cold.includes("history-384!") && !cold.includes("history-129!"));
}
