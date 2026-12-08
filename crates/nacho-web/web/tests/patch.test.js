import { test } from "node:test";
import assert from "node:assert/strict";

import { applyPatchOps } from "../patch.js";
import { boot } from "../app.js";
import { installFakeDom } from "./fake-dom.js";
import { tick } from "./harness.js";

test("applyPatchOps updates markdown, collapsible code, and node replacement in place", () => {
  /** @type {import("../types.js").UiNode} */
  const root = {
    type: "box",
    children: [
      { type: "markdown", id: "old-msg", content: "history" },
      {
        type: "collapsible",
        id: "exec-1",
        title: "Output",
        children: [{ type: "code", value: "a\n" }],
      },
      { type: "markdown", id: "live-1", content: "Hello" },
    ],
  };

  assert.equal(
    applyPatchOps(root, [
      { op: "set_markdown_content", id: "live-1", content: " world", append: true },
      { op: "set_collapsible_code", id: "exec-1", value: "b\n", append: true },
    ]),
    true,
  );
  assert.equal(root.children[0].type === "markdown" ? root.children[0].content : "", "history");
  assert.equal(root.children[2].type === "markdown" ? root.children[2].content : "", "Hello world");
  assert.equal(
    root.children[1].type === "collapsible" && root.children[1].children?.[0].type === "code"
      ? root.children[1].children[0].value
      : "",
    "a\nb\n",
  );

  assert.equal(
    applyPatchOps(root, [{ op: "set_markdown_content", id: "missing", content: "x", append: true }]),
    false,
  );
});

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
