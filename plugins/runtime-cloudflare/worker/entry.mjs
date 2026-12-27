import { DurableObject } from "cloudflare:workers";
import workerDefault, { NachoSessionDo } from "./build/index.js";
import { handleAttachment, storeContainerFile, importContainerFile } from "./attachments.mjs";
import { handleGhProxy } from "./gh_proxy.mjs";
import { handleGitProxy } from "./git_proxy.mjs";

const SANDBOX_PORT = 8080;
const SLEEP_AFTER_MS = 10 * 60 * 1000;
const CONTAINER_INACTIVITY_MS = SLEEP_AFTER_MS * 2;
const RENEW_INTERVAL_MS = 60 * 1000;
const READY_TIMEOUT_MS = 20_000;
const READY_POLL_MS = 150;
const SESSION_ID_KEY = "session_id";
const CARGO_CACHE_KEY = "cache/cargo-registry-v1.tar.zst";

function sanitizeKeyPart(raw) {
  return String(raw || "")
    .trim()
    .replace(/[^a-zA-Z0-9._-]/g, "_")
    .slice(0, 128);
}

async function rpc(port, method, body) {
  const response = await port.fetch(new Request("http://sandbox.internal/ws/v2/" + method, {
    method: "POST", headers: {"content-type":"application/json"}, body: JSON.stringify(body)
  }));
  if (!response.ok) throw new Error("workspace " + method + ": " + await response.text());
  return response.json();
}

function hashes({base, commits}) {
  const keys = new Set();
  function collect(entry) {
    if (!entry || entry.kind === "dir") return;
    for (const hash of entry.chunks?.length ? entry.chunks : [entry.hash]) keys.add(hash);
  }
  Object.values(base?.entries || {}).forEach(collect);
  for (const commit of commits) for (const change of commit.changes) collect(change.entry);
  return keys;
}

async function checkpoint(port, bucket, prefix, flush) {
  const info = await rpc(port, "info", {});
  if (!info.epoch) return;
  if (flush) await rpc(port, "commit", {epoch:info.epoch, actor:"system", reason:"sleep"});
  const head = await (await bucket.get(prefix + "/head"))?.json();
  const delta = await rpc(port, "checkpoint", head || {epoch:0,seq:0});
  const {epoch, head_seq:seq} = delta.info;
  if (head && (head.epoch > epoch || (head.epoch === epoch && head.seq > seq))) throw new Error("stale checkpoint");
  if (head?.epoch === epoch && head.seq === seq) return;
  for (const hash of hashes(delta)) {
    const key = prefix + "/blobs/" + hash;
    if (await bucket.head(key)) continue;
    const response = await port.fetch(new Request("http://sandbox.internal/ws/v2/blob/" + hash));
    if (!response.ok) throw new Error("checkpoint blob unavailable");
    await bucket.put(key, await response.arrayBuffer());
  }
  const key = prefix + "/journal/" + epoch + "-" + seq;
  await bucket.put(key, JSON.stringify({...delta, previous:delta.base ? null : head.key}));
  await bucket.put(prefix + "/head", JSON.stringify({epoch, seq, key}));
}

async function restore(port, bucket, prefix) {
  const head = await (await bucket.get(prefix + "/head"))?.json();
  if (!head) return;
  const info = await rpc(port, "info", {});
  if (info.epoch === head.epoch && info.head_seq >= head.seq) return;
  const chain = [];
  let key = head.key;
  while (key) {
    const part = await (await bucket.get(key)).json();
    chain.push(part);
    key = part.previous;
  }
  chain.reverse();
  const journal = {base:chain[0].base, commits:chain.flatMap(part => part.commits)};
  for (const hash of hashes(journal)) {
    const blob = await bucket.get(prefix + "/blobs/" + hash);
    if (!blob) throw new Error("missing checkpoint blob");
    const response = await port.fetch(new Request("http://sandbox.internal/ws/v2/blob/" + hash,
      {method:"PUT", body:await blob.arrayBuffer()}));
    if (!response.ok) throw new Error("workspace blob restore failed");
  }
  const restored = await rpc(port, "restore", journal);
  if (restored.epoch !== head.epoch || restored.head_seq < head.seq) throw new Error("incomplete restore");
}

export class SandboxContainer extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.hydrated = false;
    this.inFlight = 0;
    this.bootId = null;
    this.sessionId = null;
    const container = ctx.container;
    ctx.blockConcurrencyWhile(async () => {
      try {
        const stored = await ctx.storage.get(SESSION_ID_KEY);
        if (typeof stored === "string" && stored.length > 0) {
          this.sessionId = stored;
        }
      } catch (_) {}
      if (container && container.running && typeof container.setInactivityTimeout === "function") {
        try {
          await container.setInactivityTimeout(CONTAINER_INACTIVITY_MS);
        } catch (_) {}
      }
    });
  }

  instanceSize() {
    return this.env?.NACHO_CONTAINER_SIZE || "2 vCPU / 8 GiB / 20 GB";
  }

  r2Bucket() {
    return this.env?.NACHO_STORAGE || null;
  }

  sessionKey(name) {
    const clean = sanitizeKeyPart(this.sessionId);
    return clean ? `sessions/${clean}/${name}` : null;
  }

  persistKey() {
    return this.sessionKey("persist.tar.zst");
  }

  tmpKey() {
    return this.sessionKey("tmp.tar.zst");
  }

  async rememberSession(request) {
    const raw = request.headers.get("x-nacho-session-id");
    const clean = sanitizeKeyPart(raw);
    if (!clean || clean === this.sessionId) {
      return;
    }
    this.sessionId = clean;
    try {
      await this.ctx.storage.put(SESSION_ID_KEY, clean);
    } catch (_) {}
  }

  async renewTimeout(container) {
    if (container && typeof container.setInactivityTimeout === "function") {
      try {
        await container.setInactivityTimeout(CONTAINER_INACTIVITY_MS);
      } catch (_) {}
    }
    try {
      await this.ctx.storage.setAlarm(Date.now() + SLEEP_AFTER_MS);
    } catch (_) {}
  }

  async restoreScope(port, key, scope) {
    const bucket = this.r2Bucket();
    if (!bucket || !key) {
      return false;
    }
    try {
      const obj = await bucket.get(key);
      if (!obj || !obj.body) {
        return false;
      }
      const init = {
        method: "POST",
        headers: {
          "content-type": "application/zstd",
          "content-length": String(obj.size),
        },
        body: obj.size <= 8 * 1024 * 1024 ? await obj.arrayBuffer() : obj.body,
        duplex: "half",
      };
      const resp = await port.fetch(
        new Request(`http://sandbox.internal/storage/import?scope=${scope}`, init)
      );
      return resp.ok;
    } catch (_) {
      return false;
    }
  }

  async snapshotScope(port, key, scope, onlyIfLarger) {
    const bucket = this.r2Bucket();
    if (!bucket || !key) {
      return false;
    }
    try {
      const resp = await port.fetch(
        new Request(`http://sandbox.internal/storage/export?scope=${scope}`)
      );
      if (resp.status !== 200 || !resp.body) {
        return false;
      }
      const len = Number(resp.headers.get("content-length") || "0");
      if (!Number.isFinite(len) || len <= 0) {
        return false;
      }
      if (onlyIfLarger) {
        const existing = await bucket.head(key);
        if (existing && existing.size >= len) {
          try {
            await resp.body.cancel();
          } catch (_) {}
          return false;
        }
      }
      const fls = new FixedLengthStream(len);
      await Promise.all([
        resp.body.pipeTo(fls.writable),
        bucket.put(key, fls.readable, {
          httpMetadata: { contentType: "application/zstd" },
        }),
      ]);
      return true;
    } catch (_) {
      return false;
    }
  }

  async restoreFromR2(container) {
    if (!this.r2Bucket()) {
      return;
    }
    const port = container.getTcpPort(SANDBOX_PORT);
    await this.restoreScope(port, CARGO_CACHE_KEY, "cargo");
    await this.restoreScope(port, this.persistKey(), "persist");
    await this.restoreScope(port, this.tmpKey(), "tmp");
  }

  async snapshotToR2(container) {
    if (!this.r2Bucket() || !container || !container.running) {
      return;
    }
    const port = container.getTcpPort(SANDBOX_PORT);
    await this.saveWorkspace(port, true);
    await this.snapshotScope(port, this.persistKey(), "persist", false);
    await this.snapshotScope(port, this.tmpKey(), "tmp", false);
    await this.snapshotScope(port, CARGO_CACHE_KEY, "cargo", true);
  }

  async saveWorkspace(port, flush) {
    const bucket = this.r2Bucket();
    const prefix = this.sessionKey("ws");
    if (!bucket || !prefix) return;
    if (this.v2 === undefined) await this.waitUntilReady(this.ctx.container);
    if (!this.v2) return;
    const pending = (this.saving || Promise.resolve()).catch(() => {}).then(
      () => checkpoint(port, bucket, prefix, flush)
    );
    this.saving = pending;
    await pending;
  }

  async ensureRunning() {
    if (this.stopping) await this.stopping;
    if (!this.starting) this.starting = this.startContainer().finally(() => { this.starting = null; });
    return this.starting;
  }

  async startContainer() {
    const container = this.ctx.container;
    if (!container) {
      throw new Error("ctx.container is unavailable on this Durable Object");
    }
    if (!container.running) {
      this.hydrated = false;
      this.bootId = null;
      await container.start({ enableInternet: true, env: {NACHO_SESSION_ID:this.sessionId || "default"} });
      await this.renewTimeout(container);
      await this.waitUntilReady(container);
      await this.restoreFromR2(container);
      this.restorePending = true;
    } else {
      if (!this.bootId) {
        await this.waitUntilReady(container);
        this.restorePending = true;
      }
      await this.renewTimeout(container);
    }
    if (this.restorePending && this.v2 && this.r2Bucket() && this.sessionKey("ws")) {
      await restore(container.getTcpPort(SANDBOX_PORT), this.r2Bucket(), this.sessionKey("ws"));
      this.restorePending = false;
    }
    return container;
  }

  async healthBootId(container) {
    try {
      const port = container.getTcpPort(SANDBOX_PORT);
      const resp = await port.fetch(new Request("http://sandbox.internal/health"));
      if (!resp.ok) {
        return null;
      }
      const value = await resp.json();
      this.v2 = Boolean(value?.capabilities?.includes("workspace_v2"));
      if (typeof value?.boot_id === "string" && value.boot_id.length > 0) {
        this.bootId = value.boot_id;
        return value.boot_id;
      }
    } catch (_) {}
    return null;
  }

  async waitUntilReady(container) {
    const deadline = Date.now() + READY_TIMEOUT_MS;
    const port = container.getTcpPort(SANDBOX_PORT);
    while (Date.now() < deadline) {
      try {
        const resp = await port.fetch(new Request("http://sandbox.internal/health"));
        if (resp.ok) {
          const value = await resp.json();
          this.v2 = Boolean(value?.capabilities?.includes("workspace_v2"));
          if (typeof value?.boot_id === "string" && value.boot_id.length > 0) {
            this.bootId = value.boot_id;
          }
          return;
        }
      } catch (_) {}
      await new Promise((resolve) => setTimeout(resolve, READY_POLL_MS));
    }
    throw new Error("nacho-sandboxd did not become healthy before timeout");
  }

  async stop(container) {
    if (this.stopping) return this.stopping;
    if (this.starting || this.inFlight) throw new Error("container busy");
    this.stopping = this.snapshotToR2(container).then(() => container.destroy());
    try { await this.stopping; } finally { this.stopping = null; }
  }

  async alarm() {
    const container = this.ctx.container;
    if (this.inFlight > 0 || this.starting) {
      await this.renewTimeout(container);
      return;
    }
    if (container && container.running) {
      await this.stop(container);
    }
    this.hydrated = false;
    this.bootId = null;
  }

  async statusPayload() {
    if (!this.ctx.container) {
      return {
        state: "isolate_only",
        boot_id: null,
        instance_size: null,
        hydrated: false,
        r2_enabled: Boolean(this.r2Bucket()),
        detail: "Zero-container isolate (deploy with [[containers]] to enable Linux builds)",
      };
    }
    const running = Boolean(this.ctx.container.running);
    if (running) {
      await this.healthBootId(this.ctx.container);
    } else {
      this.hydrated = false;
      this.bootId = null;
    }
    const r2Tag = this.r2Bucket() ? " · R2 persist" : "";
    return {
      state: running ? "awake" : "sleeping",
      boot_id: running ? this.bootId : null,
      instance_size: this.instanceSize(),
      hydrated: running && this.hydrated,
      r2_enabled: Boolean(this.r2Bucket()),
      detail: running
        ? this.hydrated
          ? `Container awake (${this.instanceSize()}) · hydrated${r2Tag}`
          : `Container awake (${this.instanceSize()})${r2Tag}`
        : `Container sleeping (${this.instanceSize()}, wakes on demand)${r2Tag}`,
    };
  }

  withBootHeader(response) {
    if (this.bootId) {
      try {
        response.headers.set("x-nacho-boot-id", this.bootId);
      } catch (_) {}
    }
    return response;
  }

  async fetch(request) {
    await this.rememberSession(request);
    const url = new URL(request.url);
    if (url.pathname === "/__sandbox/status") {
      const payload = await this.statusPayload();
      return this.withBootHeader(Response.json(payload));
    }
    if (url.pathname === "/__sandbox/ensure") {
      if (!this.ctx.container) {
        return Response.json(await this.statusPayload());
      }
      await this.ensureRunning();
      const payload = await this.statusPayload();
      return this.withBootHeader(Response.json(payload));
    }
    if (url.pathname === "/__sandbox/sleep") {
      const container = this.ctx.container;
      if (container && container.running) {
        await this.stop(container);
      }
      this.hydrated = false;
      this.bootId = null;
      await this.ctx.storage.deleteAlarm();
      return Response.json({ ok: true, state: "sleeping" });
    }
    const importing = url.pathname === "/__sandbox/import-file";
    const attachment = importing || url.pathname === "/__sandbox/attachment";
    if (attachment && !this.ctx.container?.running) return new Response(null, {status: 409});
    const container = attachment ? this.ctx.container : await this.ensureRunning();
    const port = container.getTcpPort(SANDBOX_PORT);
    const targetUrl = `http://sandbox.internal${url.pathname}${url.search}`;
    const proxied = new Request(targetUrl, request);
    this.inFlight += 1;
    const ticker = setInterval(() => {
      void this.renewTimeout(container);
    }, RENEW_INTERVAL_MS);
    try {
      const response = attachment
        ? await (importing ? importContainerFile : storeContainerFile)(port, this.r2Bucket(), proxied)
        : await port.fetch(proxied);
      if (response.ok && /^\/ws\/v2\/(attach|commit|fs\/(write|edit|delete|apply_batch))$/.test(url.pathname)) {
        await this.saveWorkspace(port, false);
      }
      if (url.pathname === "/hydrate" && response.ok) {
        this.hydrated = true;
      } else if (url.pathname === "/reset" && response.ok) {
        this.hydrated = false;
      }
      if (url.pathname === "/exec/stream" && response.body) {
        const { readable, writable } = new TransformStream();
        const done = response.body.pipeTo(writable).finally(() => {
          clearInterval(ticker);
          this.inFlight = Math.max(0, this.inFlight - 1);
          void this.renewTimeout(container);
        });
        this.ctx.waitUntil(done);
        const headers = new Headers(response.headers);
        if (this.bootId) headers.set("x-nacho-boot-id", this.bootId);
        return new Response(readable, {
          status: response.status,
          statusText: response.statusText,
          headers,
        });
      }
      clearInterval(ticker);
      this.inFlight = Math.max(0, this.inFlight - 1);
      await this.renewTimeout(container);
      return this.withBootHeader(response);
    } catch (error) {
      clearInterval(ticker);
      this.inFlight = Math.max(0, this.inFlight - 1);
      throw error;
    }
  }
}

export { NachoSessionDo };

class NachoWorkerEntrypoint extends workerDefault {
  constructor(ctx, env) {
    super(ctx, env);
  }

  async fetch(request, env, ctx) {
    const bindings = env || this.env;
    const context = ctx || this.ctx;
    const url = new URL(request.url);
    if (url.pathname.startsWith("/internal/")) {
      return new Response(JSON.stringify({ error: "not_found" }), {
        status: 404,
        headers: { "content-type": "application/json", "cache-control": "no-store" },
      });
    }
    if (url.pathname.startsWith("/attachments/v1/")) {
      return handleAttachment(request, bindings);
    }
    if (url.pathname.startsWith("/git/v1/")) {
      return handleGitProxy(request, bindings);
    }
    if (url.pathname.startsWith("/gh/v1/")) {
      return handleGhProxy(request, bindings);
    }
    return super.fetch(request, bindings, context);
  }
}

export default NachoWorkerEntrypoint;
