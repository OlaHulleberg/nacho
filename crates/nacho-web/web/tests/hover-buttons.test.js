import { test } from "node:test";
import assert from "node:assert/strict";

import { installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";

test("message times appear with hover actions without replacing button tooltips", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const ms = 1709251200000;
  const format = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
  const message = (group, justify, time, reveal = group) => ({
    type: "box",
    style: { hover_timestamp_ms: time, hover_group: group },
    children: [
      { type: "text", value: "Message" },
      { type: "box", style: { axis: "horizontal", justify, reveal_on_hover_group: reveal }, children: [
        { type: "action_button", id: group, icon: "copy", variant: "compact_icon", tooltip: "Copy" },
      ] },
    ],
  });
  const snapshot = {
    root: { type: "scroll", id: "feed", mode: "virtualized_tail", children: [
      message("first", "end", ms),
      message("second", "start", ms + 7000),
      message("legacy", "end", undefined),
      message("invalid", "start", 0),
      message("other", "end", ms, "different"),
    ] },
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(fakeTransport(snapshot), { root, window: win });
  await tick();
  win.flushFrames();
  const rows = root.querySelectorAll(".n-reveal");
  const times = root.querySelectorAll(".n-hover-time");
  assert.equal(times.length, 2);
  assert.equal(rows[0].firstChild, times[0]);
  assert.equal(rows[1].lastChild, times[1]);
  assert.equal(times[0].textContent, format.format(ms));
  assert.equal(times[1].textContent, format.format(ms + 7000));
  assert.equal(rows[0].parentElement.getAttribute("title"), null);
  assert.equal(rows[4].parentElement.getAttribute("title"), format.format(ms));
  assert.equal(rows[0].querySelector("button").getAttribute("title"), "Copy");
  app.destroy();
});
