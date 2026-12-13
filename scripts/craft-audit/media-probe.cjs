const chromium = require("puppeteer-core");
const { readFileSync } = require("node:fs");
const { setTimeout: delay } = require("node:timers/promises");
const { PNG } = require("pngjs");
const path = require("node:path");

const web = path.resolve(__dirname, "../../crates/nacho-web/web");
// Two source pixels swap red and blue every 200 ms.
const gif = "R0lGODlhAgABAIEAAP8AAAAA/wAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQAFAAAACwAAAAAAgABAAAIBQABBAgIACH5BAEUAAIALAAAAAACAAEAgf8AAAAA/wAAAAAAAAgFAAMACAgAOw==";

async function mount(page) {
  await page.setRequestInterception(true);
  page.on("request", route => {
    const url = new URL(route.url());
    if (url.origin !== "http://probe.invalid") return route.abort();
    if (url.pathname === "/") {
      return route.respond({ contentType: "text/html", body: '<link rel="stylesheet" href="/styles.css"><main></main><input>' });
    }
    if (!/^\/[\w/-]+\.(js|css)$/.test(url.pathname)) return route.abort();
    const contentType = url.pathname.endsWith(".js") ? "text/javascript" : "text/css";
    return route.respond({ contentType, body: readFileSync(path.join(web, url.pathname)) });
  });
  await page.goto("http://probe.invalid/");
  await page.evaluate(async data_base64 => {
    const { renderContentNode } = await import("/render/content.js");
    const { patchChildren } = await import("/render/index.js");
    const source = { kind: "base64", mime_type: "image/gif", data_base64 };
    const image = { type: "image", id: "test", width: 48, height: 24, fit: "cover", alt: "swatch", source };
    patchChildren(document.querySelector("main"), [renderContentNode(image, {})]);
  }, gif);
  await page.waitForSelector("img.is-loaded");
  await page.focus("input");
}

async function probe(browser, reducedMotion, deviceScaleFactor) {
  const page = await browser.newPage();
  await page.setViewport({ width: 640, height: 480, deviceScaleFactor });
  await page.emulateMediaFeatures([{ name: "prefers-reduced-motion", value: reducedMotion }]);
  await mount(page);
  const image = await page.$("img");
  const frames = new Set();
  let blended = false;
  for (let i = 0; i < 8; i++) {
    await page.keyboard.type("x");
    const { data, width } = PNG.sync.read(Buffer.from(await image.screenshot()));
    frames.add(data[0]);
    for (let x = 0; x < width; x++) {
      const expected = x < width / 2 ? data[0] : 255 - data[0];
      if (data[x * 4] !== expected || data[x * 4 + 2] !== 255 - expected) blended = true;
    }
    await delay(50);
  }
  const typed = await page.$eval("input", el => el.value);
  if (typed !== "xxxxxxxx") throw new Error("Input did not reach the probe");
  const foreground = await browser.newPage();
  await foreground.bringToFront();
  const hiddenSource = await page.evaluate(() => {
    if (!document.hidden) throw new Error("Tab was not hidden");
    return document.querySelector("img")?.src.split(";")[0] ?? "none";
  });
  await foreground.close();
  console.log({ reducedMotion, deviceScaleFactor, changedDuringInput: frames.size > 1, blended, hiddenSource });
  await page.close();
}

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
  try {
    console.log(await browser.version());
    for (const scale of [1, 1.25, 2]) await probe(browser, "no-preference", scale);
    await probe(browser, "reduce", 1);
  } finally {
    await browser.close();
  }
})();
