import { test } from "node:test";
import assert from "node:assert/strict";

import { boot } from "../app.js";
import { installFakeDom } from "./fake-dom.js";
import { tick } from "./harness.js";

test("boot applies incremental patches from fetchUpdate without full snapshot fetches", async () => {
  const { win, doc } = installFakeDom({ width: 1280, height: 800 });
  const rootEl = doc.createElement("div");
  doc.body.appendChild(rootEl);

  let snapshotCalls = 0;
  let updateCalls = 0;
  /** @type {import("../types.js").UiUpdateRes} */
  let nextUpdate = {
    kind: "patch",
    patch: {
      base_version: 1,
      version: 2,
      ops: [{ op: "set_markdown_content", id: "stream-md", content: " world", append: true }],
    },
  };

  const transport = {
    async fetchSnapshot() {
      snapshotCalls += 1;
      return {
        version: 1,
        root: {
          type: "box",
          children: [{ type: "markdown", id: "stream-md", content: "Hello", stream_smooth: true }],
        },
        surfaces: [],
        theme: {},
        layout: {},
        keybindings: [],
      };
    },
    async fetchUpdate() {
      updateCalls += 1;
      return nextUpdate;
    },
    async dispatchAction() {
      return { ok: true };
    },
    subscribe() {
      return () => {};
    },
    assetUrl(path) {
      return `/web/${path}`;
    },
    authState() {
      return /** @type {const} */ ("ready");
    },
    renderAuthView() {},
    async signOut() {},
  };

  const app = boot(/** @type {any} */ (transport), { root: /** @type {any} */ (rootEl), window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  assert.equal(snapshotCalls, 1);
  assert.match(rootEl.textContent ?? "", /Hello/);

  await app.refresh();
  win.flushFrames();
  assert.equal(snapshotCalls, 1);
  assert.equal(updateCalls, 1);
  assert.match(rootEl.textContent ?? "", /Hello world/);

  nextUpdate = { kind: "unchanged", version: 2 };
  await app.refresh();
  win.flushFrames();
  assert.equal(snapshotCalls, 1);
  assert.equal(updateCalls, 2);

  nextUpdate = {
    kind: "patch",
    patch: {
      base_version: 99,
      version: 100,
      ops: [{ op: "set_markdown_content", id: "stream-md", content: "!", append: true }],
    },
  };
  await app.refresh();
  win.flushFrames();
  assert.equal(snapshotCalls, 2);

  app.destroy();
});
