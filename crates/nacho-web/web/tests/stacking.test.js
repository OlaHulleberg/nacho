import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const css = readFileSync(new URL("../styles.css", import.meta.url), "utf8");

test("app and scroll containers isolate content stacking", () => {
  for (const selector of [".n-app", ".n-scroll"]) {
    const rule = css.split(selector + " {")[1]?.split("}")[0];
    assert.match(rule, /isolation:\s*isolate;/, selector);
  }
});
