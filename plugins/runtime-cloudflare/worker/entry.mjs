import { DurableObject } from "cloudflare:workers";
import workerDefault, { NachoSessionDo } from "./build/index.js";

const SANDBOX_PORT = 8080;
const SLEEP_AFTER_MS = 10 * 60 * 1000;
const READY_TIMEOUT_MS = 20_000;
const READY_POLL_MS = 150;

export class SandboxContainer extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.hydrated = false;
  }

  instanceSize() {
    return this.env?.NACHO_CONTAINER_SIZE || "standard-3";
  }

  async ensureRunning() {
    const container = this.ctx.container;
    if (!container) {
      throw new Error("ctx.container is unavailable on this Durable Object");
    }
    if (!container.running) {
      this.hydrated = false;
      await container.start({ enableInternet: true });
      await this.waitUntilReady(container);
    }
    await this.ctx.storage.setAlarm(Date.now() + SLEEP_AFTER_MS);
    return container;
  }

  async waitUntilReady(container) {
    const deadline = Date.now() + READY_TIMEOUT_MS;
    const port = container.getTcpPort(SANDBOX_PORT);
    while (Date.now() < deadline) {
      try {
        const resp = await port.fetch(new Request("http://sandbox.internal/health"));
        if (resp.ok) {
          return;
        }
      } catch (_) {}
      await new Promise((resolve) => setTimeout(resolve, READY_POLL_MS));
    }
    throw new Error("nacho-sandboxd did not become healthy before timeout");
  }

  async alarm() {
    const container = this.ctx.container;
    if (container && container.running) {
      try {
        await container.destroy();
      } catch (_) {}
    }
    this.hydrated = false;
  }

  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/__sandbox/status") {
      if (!this.ctx.container) {
        return Response.json({
          state: "isolate_only",
          instance_size: null,
          hydrated: false,
          detail: "Zero-container isolate (deploy with [[containers]] to enable Linux builds)",
        });
      }
      const running = Boolean(this.ctx.container.running);
      if (!running) {
        this.hydrated = false;
      }
      return Response.json({
        state: running ? "awake" : "sleeping",
        instance_size: this.instanceSize(),
        hydrated: running && this.hydrated,
        detail: running
          ? this.hydrated
            ? `Container awake (${this.instanceSize()}) · hydrated`
            : `Container awake (${this.instanceSize()})`
          : `Container sleeping (${this.instanceSize()}, wakes on demand)`,
      });
    }
    if (url.pathname === "/__sandbox/sleep") {
      const container = this.ctx.container;
      if (container && container.running) {
        await container.destroy();
      }
      this.hydrated = false;
      await this.ctx.storage.deleteAlarm();
      return Response.json({ ok: true, state: "sleeping" });
    }
    const container = await this.ensureRunning();
    const port = container.getTcpPort(SANDBOX_PORT);
    const targetUrl = `http://sandbox.internal${url.pathname}${url.search}`;
    const proxied = new Request(targetUrl, request);
    const response = await port.fetch(proxied);
    if (url.pathname === "/hydrate" && response.ok) {
      this.hydrated = true;
    } else if (url.pathname === "/reset" && response.ok) {
      this.hydrated = false;
    }
    return response;
  }
}

export { NachoSessionDo };
export default workerDefault;
