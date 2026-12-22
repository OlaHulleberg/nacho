const chromium = require("puppeteer-core");
const { setTimeout: delay } = require("node:timers/promises");
const { execFileSync } = require("node:child_process");
const { once } = require("node:events");
const { mkdirSync, writeFileSync } = require("node:fs");
const path = require("node:path");
const { answer, fixture, models } = require("./fixture.cjs");

const [port, output] = process.argv.slice(2);
if (!/^\d+$/.test(port) || !output) throw new Error("Expected disposable host port and output directory");
const origin = `http://127.0.0.1:${port}`;
const native = process.env.CRAFT_SWAY_OUTPUT;
const terminal = process.env.CRAFT_TMUX_SOCKET;
const sizes = [[1440, 900], [1024, 720], [900, 640], [390, 844]];

async function post(route, data) {
  const response = await fetch(origin + route, {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify(data), redirect: "error",
  });
  if (!response.ok) throw new Error(`${route} failed (${response.status})`);
  const result = await response.json();
  if (result.ok === false || result.error) throw new Error(`${route} rejected the action`);
}

async function capture(page, name) {
  await delay(750);
  const target = (client, ext) => path.join(output, `${client}-${name}.${ext}`);
  await page.screenshot({ path: target("web", "png") });
  if (native && page.viewport().width >= 900) {
    execFileSync("grim", ["-o", native, target("gpui", "png")]);
  }
  if (terminal) {
    const tmux = (...args) => execFileSync("tmux", ["-L", terminal, ...args]);
    for (const [w, h] of [["80", "24"], ["132", "40"]]) {
      tmux("resize-window", "-x", w, "-y", h);
      await delay(350);
      const frame = tmux("capture-pane", "-p").toString();
      writeFileSync(target(`tui-${w}x${h}`, "txt"), frame);
      if (frame.split("\n").length !== Number(h) + 1) throw new Error("Unexpected terminal height");
      if (!name.includes("submit") && frame.split("[img: ").length !== 2) {
        throw new Error("Expected one still image label");
      }
    }
  }
  console.log(name);
}

async function resize(page, [width, height]) {
  if (native && width >= 900) {
    execFileSync("swaymsg", ["output", native, "mode", `${width}x${height}`]);
  }
  await page.setViewport({ width, height });
}

async function checkButtonPress(page) {
  const button = await page.waitForSelector(".n-btn-circle-send:enabled:not(.is-empty)");
  await button.hover();
  const bounds = await button.boundingBox();
  await page.mouse.down();
  await page.waitForFunction(el => getComputedStyle(el).scale === "0.97", {}, button);
  const pressed = await button.boundingBox();
  for (const axis of ["width", "height"]) {
    if (Math.abs(pressed[axis] - bounds[axis] * 0.97) > 0.01) {
      throw new Error(`Send changed layout instead of scaling its ${axis}`);
    }
  }
  await page.mouse.move(0, 0);
  await page.mouse.up();
  await page.waitForFunction(el => getComputedStyle(el).scale === "none", {}, button);
}

async function journey(page, mode) {
  await post("/ui/action", {
    service: "service.ui.theme", plugin_id: "", surface_id: "audit", action_id: "set_mode", payload: { mode },
  });
  await resize(page, sizes[0]);
  await page.goto(origin);
  await page.waitForSelector("textarea.n-composer-input");
  for (const size of sizes) {
    await resize(page, size);
    await capture(page, `${mode}-home-${size.join("x")}`);
  }
  await resize(page, sizes[0]);
  await page.type("textarea.n-composer-input", "Describe the sample.");
  await checkButtonPress(page);
  await page.keyboard.press("Enter");
  await page.waitForFunction(text => document.body.innerText.includes(text), {}, answer);
  for (const size of sizes) {
    await resize(page, size);
    await capture(page, `${mode}-submit-${size.join("x")}`);
  }
  await resize(page, sizes[0]);
  const archive = page.locator('button[aria-label="Archive thread"]');
  await archive.hover();
  await archive.click();
  await page.waitForFunction(() => document.body.innerText.includes("What should we"));
  await capture(page, `${mode}-archive`);
}

async function main() {
  mkdirSync(output);
  const server = fixture().listen(0, "127.0.0.1");
  await once(server, "listening");
  let browser;
  try {
    await post("/sessions/audit/service/service.providers/save_provider", {
      provider_id: "ollama", base_url: `http://127.0.0.1:${server.address().port}/v1`, model: models[2],
    });
    browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
    console.log(await browser.version());
    const page = await browser.newPage();
    for (const mode of ["dark", "light"]) await journey(page, mode);
  } finally {
    server.close();
    await browser?.close();
  }
}

main();
