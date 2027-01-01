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

const START_RETRY_MS = [300, 900];
const CAPACITY_ERROR = /quota|max[_ -]?instances|no container instance|maximum (?:amount|number) of containers|capacity|rate[_ -]?limit/i;
const TRANSIENT_START_ERROR = /temporar|transient|unavailable|timed? ?out|overloaded|try again|connection reset/i;

function containerErrorText(error) {
  try {
    return String(error?.message || (error ?? "")).trim() || "unknown container error";
  } catch (_) {
    return "unknown container error";
  }
}

function containerFailure(error, path) {
  const message = containerErrorText(error);
  const startup = error?.nachoStage === "start"
    || /ctx\.container is unavailable|nacho-sandboxd did not become healthy/i.test(message);
  let code = "cf_container";
  if ((startup || path !== "/exec/stream") && CAPACITY_ERROR.test(message)) {
    code = "sandbox_quota_exhausted";
  } else if (startup) {
    code = "sandbox_start_failed";
  }
  return Response.json({ code, error: message, path }, { status: code === "cf_container" ? 500 : 503 });
}

function sanitizeKeyPart(raw) {
  return String(raw || "")
    .trim()
    .replace(/[^a-zA-Z0-9._-]/g, "_")
    .slice(0, 128);
}

export class SandboxContainer extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.inFlight = 0;
    this.bootId = null;
    this.sessionId = null;
    this.zoneId = null;
    const container = ctx.container;
    ctx.blockConcurrencyWhile(async () => {
      this.owner = await ctx.storage.get("workspace-owner");
      const stored = await ctx.storage.get(SESSION_ID_KEY);
      if (typeof stored === "string" && stored.length > 0) {
        this.sessionId = stored;
        const zone = await ctx.storage.get("zone_id");
        this.zoneId = zone ?? "root";
        if (!zone) await ctx.storage.put("zone_id", this.zoneId);
      }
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

  cargoCacheKey() {
    return this.zoneId === "root" ? CARGO_CACHE_KEY : `cache/zones/${sanitizeKeyPart(this.zoneId)}/cargo-registry-v1.tar.zst`;
  }

  async rememberSession(request) {
    const zone = request.headers.get("x-nacho-zone-id");
    if (!zone || !/^[a-z0-9][a-z0-9_-]{0,31}$/.test(zone) || (this.zoneId && this.zoneId !== zone)) throw new Error("zone identity mismatch");
    const raw = request.headers.get("x-nacho-session-id");
    const clean = raw?.trim();
    if (clean && this.sessionId && clean !== this.sessionId && sanitizeKeyPart(clean) !== this.sessionId) throw new Error("workspace identity mismatch");
    if (!clean) throw new Error("workspace identity mismatch");
    if (clean === this.sessionId) {
      return;
    }
    this.zoneId = zone;
    this.sessionId = clean;
    await this.ctx.storage.put({[SESSION_ID_KEY]: clean, zone_id: zone});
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
      const stream = new FixedLengthStream(obj.size);
      const init = {
        method: "POST",
        headers: {
          "x-nacho-session-id": this.sessionId,
          "content-type": "application/zstd",
          "content-length": String(obj.size),
        },
        body: stream.readable,
        duplex: "half",
      };
      const [resp] = await Promise.all([
        port.fetch(new Request(`http://sandbox.internal/storage/import?scope=${scope}`, init)),
        obj.body.pipeTo(stream.writable),
      ]);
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
        new Request(`http://sandbox.internal/storage/export?scope=${scope}`, {headers: {"x-nacho-session-id": this.sessionId}})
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
    await this.restoreScope(port, this.cargoCacheKey(), "cargo");
    await this.restoreScope(port, this.persistKey(), "persist");
    await this.restoreScope(port, this.tmpKey(), "tmp");
  }

  async snapshotToR2(container) {
    if (!this.r2Bucket() || !container || !container.running) {
      return;
    }
    const port = container.getTcpPort(SANDBOX_PORT);
    await this.snapshotScope(port, this.persistKey(), "persist", false);
    await this.snapshotScope(port, this.tmpKey(), "tmp", false);
    if (this.zoneId === "root") await this.snapshotScope(port, this.cargoCacheKey(), "cargo", true);
  }

  async ensureRunning() {
    try {
      if (this.stopping) await this.stopping.catch(() => {});
      if (!this.starting) {
        this.starting = this.startContainer().finally(() => { this.starting = null; });
      }
      return await this.starting;
    } catch (error) {
      const failure = new Error(containerErrorText(error), { cause: error });
      failure.nachoStage = "start";
      throw failure;
    }
  }

  async startContainer() {
    const container = this.ctx.container;
    if (!container) {
      throw new Error("ctx.container is unavailable on this Durable Object");
    }
    if (!container.running) {
      this.bootId = null;
      for (let attempt = 0; !container.running; attempt++) {
        try {
          await container.start({ enableInternet: true, env: { NACHO_SESSION_ID: this.sessionId || "default" } });
          break;
        } catch (error) {
          const message = containerErrorText(error);
          const delay = START_RETRY_MS[attempt];
          if (!delay || !(CAPACITY_ERROR.test(message) || TRANSIENT_START_ERROR.test(message))) {
            throw error;
          }
          await new Promise((resolve) => setTimeout(resolve, delay));
        }
      }
      await this.renewTimeout(container);
      await this.waitUntilReady(container);
      await this.restoreFromR2(container);
    } else {
      if (!this.bootId) {
        await this.waitUntilReady(container);
      }
      await this.renewTimeout(container);
    }
    return container;
  }

  async healthBootId(container) {
    try {
      const port = container.getTcpPort(SANDBOX_PORT);
      const resp = await port.fetch(new Request("http://sandbox.internal/health", {headers: {"x-nacho-session-id": this.sessionId}}));
      if (!resp.ok) {
        return null;
      }
      const value = await resp.json();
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
        const resp = await port.fetch(new Request("http://sandbox.internal/health", {headers: {"x-nacho-session-id": this.sessionId}}));
        if (resp.ok) {
          const value = await resp.json();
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
    if (!this.sessionId) throw new Error("missing workspace identity");
    this.stopping = this.retire(container, this.owner)
      .finally(() => { this.stopping = null; });
    return this.stopping;
  }

  async retire(container, owner) {
    const sessions = this.env.NACHO_SESSION;
    if (!owner?.id || !/^[1-9]\d*$/.test(owner.epoch)) throw new Error("missing verified workspace owner");
    const expectedBoot = owner.boot_id;
    if (!expectedBoot || await this.healthBootId(container) !== expectedBoot) {
      throw new Error("retiring workspace changed");
    }
    const session = sessions.get(sessions.idFromString(owner.id));
    const headers = {"x-nacho-session-id": this.sessionId};
    if (owner?.epoch) headers["x-nacho-owner-epoch"] = owner.epoch;
    const result = await session.fetch("https://nacho.internal/internal/workspace/demote", {
      method:"POST", headers, body:JSON.stringify({session_id:this.sessionId}),
    });
    if (!result.ok) throw new Error("workspace handoff failed");
    await this.snapshotToR2(container);
    if (await this.healthBootId(container) !== expectedBoot || this.owner !== owner || this.inFlight || this.starting || container !== this.ctx.container) {
      throw new Error("retiring workspace changed");
    }
    await container.destroy();
    this.bootId = null;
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
    this.bootId = null;
  }

  async statusPayload() {
    if (!this.ctx.container) {
      return {
        state: "isolate_only",
        boot_id: null,
        instance_size: null,
        r2_enabled: Boolean(this.r2Bucket()),
        detail: "Zero-container isolate (deploy with [[containers]] to enable Linux builds)",
      };
    }
    const running = Boolean(this.ctx.container.running);
    if (running) {
      await this.healthBootId(this.ctx.container);
    } else {
      this.bootId = null;
    }
    const r2Tag = this.r2Bucket() ? " · R2 persist" : "";
    return {
      state: running ? "awake" : "sleeping",
      boot_id: running ? this.bootId : null,
      instance_size: this.instanceSize(),
      r2_enabled: Boolean(this.r2Bucket()),
      detail: running
        ? `Container awake (${this.instanceSize()})${r2Tag}`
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
    let path = "/";
    try {
      const url = new URL(request.url);
      path = url.pathname;
      const response = await this.handleRequest(request, url);
      if (response.status < 400) return response;
      const body = await response.text();
      let message = body;
      try {
        message = JSON.parse(body)?.error ?? body;
      } catch (_) {}
      const error = String(message).trim() || `Container HTTP ${response.status} at ${path}`;
      return Response.json({ code: "cf_container", error, path }, { status: response.status });
    } catch (error) {
      return containerFailure(error, path);
    }
  }

  async handleRequest(request, url) {
    await this.rememberSession(request);
    if (this.stopping) {
      const handoff = request.method === "POST" && /^\/ws\/v2\/(?:commit|changes|fs\/git_export)$/.test(url.pathname)
        || request.method === "GET" && /^\/ws\/v2\/blob\/[a-f0-9]{64}$/.test(url.pathname);
      if (handoff) {
        if (!this.ctx.container?.running) return new Response("retiring container unavailable", {status: 503});
        return this.ctx.container.getTcpPort(SANDBOX_PORT).fetch(
          new Request("http://sandbox.internal" + url.pathname + url.search, request));
      }
      await this.stopping.catch(() => {});
    }
    if (url.pathname === "/__sandbox/status") {
      const payload = await this.statusPayload();
      return this.withBootHeader(Response.json(payload));
    }
    if (url.pathname === "/__sandbox/ensure") {
      await this.ensureRunning();
      const payload = await this.statusPayload();
      return this.withBootHeader(Response.json(payload));
    }
    if (url.pathname === "/__sandbox/sleep") {
      const container = this.ctx.container;
      if (container && container.running) {
        await this.stop(container);
      }
      this.bootId = null;
      await this.ctx.storage.deleteAlarm();
      return Response.json({ ok: true, state: "sleeping" });
    }
    const importing = url.pathname === "/__sandbox/import-file";
    const attachment = importing || url.pathname === "/__sandbox/attachment";
    if (attachment && !this.ctx.container?.running) return new Response(null, {status: 409});
    const container = attachment ? this.ctx.container : await this.ensureRunning();
    const port = container.getTcpPort(SANDBOX_PORT);
    if (this.stopping) return this.handleRequest(request, url);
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
      if (response.ok && ["/ws/v2/attach","/ws/v2/info"].includes(url.pathname) && request.headers.has("x-nacho-owner-do")) {
        const id = request.headers.get("x-nacho-owner-do");
        const epoch = request.headers.get("x-nacho-owner-epoch");
        const info = await response.clone().json();
        if (!id || !epoch || String(info.epoch) !== epoch || info.boot_id !== this.bootId) {
          throw new Error("workspace generation mismatch");
        }
        this.owner = {id, epoch, boot_id: info.boot_id};
        await this.ctx.storage.put("workspace-owner", this.owner);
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
