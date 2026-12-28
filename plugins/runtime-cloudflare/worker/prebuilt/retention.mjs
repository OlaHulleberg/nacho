import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { Miniflare } from "miniflare";
import { driver, start } from "./leases.mjs";

export async function exerciseRetention(config) {
  config.manifest.modules["driver.js"] = { type: "esm", contents: Buffer.from(driver) };
  config.manifest.mainModule = "driver.js";
  const mf = new Miniflare({
    cf: false,
    workers: [{ config, dev: {
      outboundService: { type: "fetcher", handler: () => new Response(null, {status: 403}) },
    } }],
  });
  try {
    const bucket = await mf.getR2Bucket("NACHO_STORAGE");
    const proof = {device_name:"test", challenge_id:randomUUID(), nonce:randomUUID()};
    await bucket.put("nacho/enroll/" + proof.challenge_id, JSON.stringify({
      nonce_sha256:createHash("sha256").update(proof.nonce).digest("hex"),
      expires_at_ms:start + 60000,
    }));
    const headers = {};
    const request = async (path, body, status = 200) => {
      const res = await mf.dispatchFetch("http://localhost/" + path, {
        headers, ...(body && {method:"POST", body:JSON.stringify(body)}),
      });
      const result = await res.json();
      assert.equal(res.status, status, path);
      return result;
    };
    const {device_token} = await request("sync/enroll", proof);
    headers.authorization = "Bearer " + device_token;
    await request("sync/changes?after_rev=0");
    await request("sync/push", {config_items:[{
      collection:"ui_prefs", item_key:"attachment_retention_days", updated_at_ms:start, value_json:"7",
    }]});
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const owner = ns.get(ns.idFromName("time"));
    const clock = async (now, fire = false) => (await owner.fetch("https://test/clock", {
      method:"POST", body:JSON.stringify({now, fire, restart:fire}),
    })).json();
    const prefix = "sessions/time/service/";
    await request(prefix + "service.session/create_session", {id:"time"});
    await request(prefix + "service.exec/workspace", {session_id:"time", op:"write_file", path:"file", content:"original"});
    await request(prefix + "service.tools/invoke", {
      session_id:"time", tool_name:"attach_file", arguments:{path:"file"},
    });
    const {events} = await request("sessions/time/events");
    const file = events.find(e => e.kind === "assistant_attachment").payload;
    const day = 86400000;
    const end = start + 7 * day;
    assert.equal(file.expires_at_ms, end);
    await clock(start + day, true);
    const read = status => request(prefix + "service.tools/read_attachment", file, status);
    await clock(end - 5000);
    const {download_url} = await read(200);
    assert.equal(await (await mf.dispatchFetch(download_url)).text(), "original");
    await clock(end);
    assert.equal((await mf.dispatchFetch(download_url)).status, 404);
    await read(410);
    const count = async () => (await bucket.list({prefix:"nacho/outputs/v1/"})).objects.length;
    assert.equal(await count(), 1);
    await clock(end + 1000, true);
    for (let n = 0; n < 100 && await count(); n++) await delay(20);
    assert.equal(await count(), 0);
    console.log("Synced 7-day retention, ticket cutoff and cold alarm deletion passed");
  } finally {
    await mf.dispose();
  }
}
