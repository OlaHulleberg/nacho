const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { once } = require("node:events");
const { mkdirSync, writeFileSync } = require("node:fs");
const { createServer } = require("node:http");
const path = require("node:path");
const { setTimeout: delay } = require("node:timers/promises");

const output = process.argv[2];
const binary = process.env.NACHO_TUI || path.resolve("target/debug/nacho-tui");
const atlas = {
  source_width: 2, source_height: 1, atlas_width: 1, atlas_height: 1, rgba_base64: "/wAA/w==",
  frames: [{ atlas_x: 0, atlas_y: 0, width: 1, height: 1, x: 1, y: 0 }],
  timeline: [{ frame: null, hold_ms: 200 }, { frame: 0, hold_ms: 100 }],
};
const variants = {
  still: undefined, valid: atlas, malformed: { ...atlas, atlas_height: 0 }, future: { ...atlas, future: 1 },
};

function snapshot(image_patch_atlas) {
  const image = { type: "image", id: "still", source: { kind: "asset", name: "sample" }, alt: "Swatch", height: 220 };
  const layer = { type: "box", style: { image_patch_atlas }, children: [image] };
  const children = [{ type: "text", value: "Above" }, layer, { type: "text", value: "Below" }];
  return { version: 1, root: { type: "column", children } };
}

async function check(name, hint) {
  const server = createServer(async (req, res) => {
    if (req.url !== "/rpc") return res.writeHead(404).end();
    let body = "";
    for await (const chunk of req) body += chunk;
    const { id, method } = JSON.parse(body);
    const result = method === "nacho/ui/update" ? { kind: "snapshot", snapshot: snapshot(hint) } : snapshot(hint);
    res.end(JSON.stringify({ jsonrpc: "2.0", id, result }));
  }).listen(0, "127.0.0.1");
  await once(server, "listening");
  const tmux = (...args) => execFileSync("tmux", ["-L", `audit-${process.pid}-${name}`, ...args], { encoding: "utf8" });
  try {
    tmux("new-session", "-d", "-x", "80", "-y", "24", binary, "--remote", `http://127.0.0.1:${server.address().port}/rpc`);
    for (const [w, h] of [["80", "24"], ["132", "40"], ["80", "24"]]) {
      tmux("resize-window", "-x", w, "-y", h);
      let dump;
      const deadline = Date.now() + 5000;
      do {
        await delay(100);
        dump = tmux("capture-pane", "-p");
      } while (!dump.includes("Below") && Date.now() < deadline);
      writeFileSync(path.join(output, `${name}-${w}x${h}.txt`), dump);
      assert.equal(dump, "Above\n[img: Swatch]\nBelow" + "\n".repeat(Number(h) - 2));
      await delay(150);
      assert.equal(tmux("capture-pane", "-p"), dump);
    }
    console.log(name, "80x24 → 132x40 → 80x24 passed");
  } finally {
    server.close();
    tmux("kill-server");
  }
}

(async () => {
  mkdirSync(output);
  for (const [name, hint] of Object.entries(variants)) await check(name, hint);
})();
