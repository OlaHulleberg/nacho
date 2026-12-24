import assert from "node:assert/strict";
import { Miniflare } from "miniflare";
import { enrollDevice } from "./account.mjs";

// Observe the real Rust loader calls, forwarding them to workerd. Do not expose load().
const driver = `
import { NachoSessionDo as Session } from "./entry.js";
export { default, SandboxContainer } from "./entry.js";
export class NachoSessionDo {
  constructor(ctx, env) {
    this.ids = new Set();
    this.owner = new Session(ctx, { ...env, LOADER: {
      get: (id, code) => {
        this.ids.add(id);
        this.code = code;
        this.worker = () => env.LOADER.get(id, code);
        return this.worker();
      },
    } });
  }
  async fetch(request) {
    if (new URL(request.url).pathname !== "/probe") return this.owner.fetch(request);
    const options = await this.code();
    const calls = [];
    const invoke = async message => {
      calls.push(JSON.parse(message).name);
      return JSON.stringify({pending: {call_id: "review"}});
    };
    const input = JSON.stringify({files: {}, event: {id: "delivery"}});
    const code = "console.log(event.id); await Promise.all([tools.ask(), tools.later()]);";
    const result = await this.worker().getEntrypoint().run(code, input, 5000, invoke);
    return Response.json({
      ids: [...this.ids], modules: Object.keys(options.modules), offline: options.globalOutbound === null,
      bytes: new TextEncoder().encode(options.modules[options.mainModule]).length +
        options.modules["quickjs.wasm"].wasm.byteLength,
      calls, result: JSON.parse(result),
    });
  }
  alarm() { return this.owner.alarm(); }
}
`;

export async function exerciseJsVm(config) {
  config.manifest.modules["vm-test.js"] = { type: "esm", contents: Buffer.from(driver) };
  config.manifest.mainModule = "vm-test.js";
  const mf = new Miniflare({ cf: false, workers: [{ config }] });
  try {
    const { device_token: token } = await enrollDevice(mf, config);
    const session = "js-vm-test";
    const run = async (method, code, args = {}) => {
      const response = await mf.dispatchFetch(`http://localhost/sessions/${session}/service/service.${method}`, {
        headers: { authorization: `Bearer ${token}` }, method: "POST",
        body: JSON.stringify({session_id: session, language: "js", code, ...args}),
      });
      const text = await response.text();
      assert.equal(response.status, 200, text);
      return JSON.parse(text);
    };
    const direct = (code, args) => run("exec/exec", code, args);
    const started = performance.now();
    for (let i = 0; i < 100; i++) {
      const res = await run("codemode/run", `
        if (globalThis.dirty || ({}).dirty) throw Error("state leaked");
        Object.prototype.dirty = globalThis.dirty = true;
        return await Promise.resolve(${i});
      `);
      assert.equal(res.stdout, String(i), JSON.stringify(res));
      if (!i) console.log("First CodeMode request including session startup (ms):", performance.now() - started);
    }
    for (const id of ["automation", "listener"]) {
      const event = await run("codemode/run", "return event.id", {bindings: {event: {id}}});
      assert.equal(event.stdout, id, JSON.stringify(event));
    }
    const rpc = await run("codemode/run", `
      const [defs, result] = await Promise.all([listTools(), callTool("listener_list")]);
      return defs.some(t => t.name === "listener_list") && result.listeners.length;
    `);
    assert.equal(rpc.stdout, "0", JSON.stringify(rpc));
    const files = await direct(`
      fs.write("out", files.a);
      fs.remove("a");
      console.info(fs.read("out"));
      console.warn("warn");
      return [arguments.length, typeof tools, typeof fetch, typeof WebAssembly];
    `, {language: "ts", workspace_files: {a: "content"}});
    assert.equal(files.stdout, "content\n3,undefined,undefined,undefined");
    assert.equal(files.stderr, "warn");
    assert.deepEqual(files.file_changes, {out: "content"});
    assert.deepEqual(files.deleted_files, ["a"]);
    for (const [code, error] of [
      ["throw Error('test error')", /test error/],
      ["new ArrayBuffer(65 << 20)", /memory/i],
      ["function recurse() { return 1 + recurse() } recurse()", /stack/i],
      ["while (true) {}", /interrupted|timed out|CPU/i],
      ["while (true) await Promise.resolve()", /interrupted|timed out|CPU/i],
    ]) {
      const failure = await direct("globalThis.dirty = true; " + code, {timeout_ms: 250});
      assert.equal(failure.exit_code, 1, JSON.stringify(failure));
      assert.match(failure.stderr, error);
      assert.equal((await direct("return typeof dirty")).stdout, "undefined");
    }
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const stub = ns.get(ns.idFromName(session));
    const probe = await (await stub.fetch("https://test/probe")).json();
    assert.deepEqual(probe.calls, ["ask"]);
    assert.deepEqual(probe.result.pending, {call_id: "review"});
    assert.equal(probe.result.stdout, "delivery");
    assert.equal(probe.offline, true);
    assert.deepEqual(probe.modules.sort(), ["js-vm.js", "quickjs.wasm"]);
    assert.ok(probe.bytes < 1024 * 1024, "JS VM exceeds 1 MiB budget");
    assert.equal(probe.ids.length, 1);
    assert.match(probe.ids[0], /^nacho-js-vm-[0-9a-f]{24}$/);
    console.log("Shared JS worker:", probe.ids[0], "bytes:", probe.bytes);
  } finally {
    await mf.dispose();
  }
}
