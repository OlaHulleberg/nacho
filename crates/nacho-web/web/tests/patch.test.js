import { test } from "node:test";
import assert from "node:assert/strict";

import { applyPatchOps } from "../patch.js";
import { boot } from "../app.js";
import { installFakeDom } from "./fake-dom.js";
import { tick } from "./harness.js";

test("applyPatchOps clones only the mutated path while preserving untouched sibling references", () => {
  /** @type {import("../types.js").BoxNode} */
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

  const patched = applyPatchOps(root, [
    { op: "set_markdown_content", id: "live-1", content: " world", append: true },
    { op: "set_collapsible_code", id: "exec-1", value: "b\n", append: true },
  ]);
  assert.ok(patched !== null && patched.type === "box" && Array.isArray(patched.children));
  assert.notEqual(patched, root);
  assert.strictEqual(patched.children[0], root.children?.[0]);
  assert.notStrictEqual(patched.children[1], root.children?.[1]);
  assert.notStrictEqual(patched.children[2], root.children?.[2]);
  assert.equal(patched.children[0].type === "markdown" ? patched.children[0].content : "", "history");
  assert.equal(patched.children[2].type === "markdown" ? patched.children[2].content : "", "Hello world");
  assert.equal(root.children?.[2].type === "markdown" ? root.children[2].content : "", "Hello");
  assert.equal(
    patched.children[1].type === "collapsible" && patched.children[1].children?.[0].type === "code"
      ? patched.children[1].children[0].value
      : "",
    "a\nb\n",
  );

  const replaced = applyPatchOps(patched, [
    {
      op: "replace_node_by_id",
      id: "live-1",
      node: { type: "markdown", id: "live-1", content: "Done" },
    },
  ]);
  assert.ok(replaced !== null && replaced.type === "box" && Array.isArray(replaced.children));
  assert.strictEqual(replaced.children[0], patched.children[0]);
  assert.strictEqual(replaced.children[1], patched.children[1]);
  assert.equal(replaced.children[2].type === "markdown" ? replaced.children[2].content : "", "Done");

  assert.equal(
    applyPatchOps(patched, [{ op: "set_markdown_content", id: "missing", content: "x", append: true }]),
    null,
  );
});

test("virtualized_tail scroll updates live streaming markdown inside memoized rows while preserving history refs", async () => {
  const { win, doc } = installFakeDom({ width: 1280, height: 800 });
  const rootEl = doc.createElement("div");
  doc.body.appendChild(rootEl);

  /** @type {import("../types.js").BoxNode} */
  const historyRow1 = {
    type: "box",
    children: [{ type: "markdown", id: "hist-1", content: "First history message" }],
  };
  /** @type {import("../types.js").BoxNode} */
  const historyRow2 = {
    type: "box",
    children: [{ type: "markdown", id: "hist-2", content: "Second history message" }],
  };
  /** @type {import("../types.js").BoxNode} */
  const liveRow = {
    type: "box",
    style: { axis: "vertical", hover_group: "assistant-live-stream" },
    children: [{ type: "markdown", id: "assistant-live-stream", content: "Streaming start", stream_smooth: true }],
  };
  /** @type {import("../types.js").ScrollNode} */
  const scrollRoot = {
    type: "scroll",
    id: "chat-scroll",
    mode: "virtualized_tail",
    style: { axis: "vertical", flex_grow: 1 },
    children: [
      {
        type: "box",
        style: { axis: "vertical", center_x: true, max_width: 736, gap: 18 },
        children: [historyRow1, historyRow2, liveRow],
      },
    ],
  };

  const directPatched = applyPatchOps(scrollRoot, [
    { op: "set_markdown_content", id: "assistant-live-stream", content: " + delta", append: true },
  ]);
  assert.ok(directPatched !== null && directPatched.type === "scroll" && Array.isArray(directPatched.children));
  const patchedInner = directPatched.children[0];
  assert.ok(patchedInner.type === "box" && Array.isArray(patchedInner.children));
  assert.strictEqual(patchedInner.children[0], historyRow1);
  assert.strictEqual(patchedInner.children[1], historyRow2);
  assert.notStrictEqual(patchedInner.children[2], liveRow);

  let snapshotCalls = 0;
  let updateCalls = 0;
  /** @type {import("../types.js").UiUpdateRes} */
  let nextUpdate = {
    kind: "patch",
    patch: {
      base_version: 1,
      version: 2,
      ops: [{ op: "set_markdown_content", id: "assistant-live-stream", content: " -> chunk 2", append: true }],
    },
  };

  const transport = {
    async fetchSnapshot() {
      snapshotCalls += 1;
      return {
        version: 1,
        root: scrollRoot,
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
  assert.match(rootEl.textContent ?? "", /First history message/);
  assert.match(rootEl.textContent ?? "", /Streaming start/);

  await app.refresh();
  win.flushFrames();
  assert.equal(snapshotCalls, 1);
  assert.equal(updateCalls, 1);
  assert.match(rootEl.textContent ?? "", /First history message/);
  assert.match(rootEl.textContent ?? "", /Second history message/);
  assert.match(rootEl.textContent ?? "", /Streaming start -> chunk 2/);

  nextUpdate = {
    kind: "patch",
    patch: {
      base_version: 2,
      version: 3,
      ops: [{ op: "set_markdown_content", id: "assistant-live-stream", content: " -> chunk 3", append: true }],
    },
  };
  await app.refresh();
  win.flushFrames();
  assert.equal(snapshotCalls, 1);
  assert.equal(updateCalls, 2);
  assert.match(rootEl.textContent ?? "", /Streaming start -> chunk 2 -> chunk 3/);

  app.destroy();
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
