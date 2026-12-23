import { test } from "node:test";
import assert from "node:assert/strict";

import { boot } from "../app.js";
import { installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

test("boot applies incremental patches from fetchUpdate without full snapshot fetches", async () => {
  const { win, doc } = installFakeDom({ width: 1280, height: 800 });
  const rootEl = doc.createElement("div");
  doc.body.appendChild(rootEl);

  const timestamp = 1709251200000;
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

  const transport = Object.assign(fakeTransport({
    version: 1,
    root: {
      type: "box",
      style: { hover_group: "message", hover_timestamp_ms: timestamp },
      children: [
        { type: "markdown", id: "stream-md", content: "Hello", stream_smooth: true },
        { type: "box", style: { axis: "horizontal", reveal_on_hover_group: "message" }, children: [
          { type: "action_button", id: "copy", icon: "copy", variant: "compact_icon", tooltip: "Copy" },
        ] },
      ],
    },
  }), {
    async fetchUpdate() {
      updateCalls += 1;
      return nextUpdate;
    },
  });

  const app = boot(/** @type {any} */ (transport), { root: /** @type {any} */ (rootEl), window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  assert.equal(transport.fetches, 1);
  assert.match(rootEl.textContent ?? "", /Hello/);

  await app.refresh();
  win.flushFrames();
  assert.equal(transport.fetches, 1);
  assert.equal(updateCalls, 1);
  assert.match(rootEl.textContent ?? "", /Hello world/);
  const localTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
  assert.equal(rootEl.querySelector(".n-hover-time")?.textContent, localTime.format(timestamp));
  assert.equal(rootEl.querySelector("button")?.getAttribute("title"), "Copy");

  nextUpdate = { kind: "unchanged", version: 2 };
  await app.refresh();
  win.flushFrames();
  assert.equal(transport.fetches, 1);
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
  assert.equal(transport.fetches, 2);

  app.destroy();
});
