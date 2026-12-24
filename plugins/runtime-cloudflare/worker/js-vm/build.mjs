import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";

const out = resolve(process.argv[2]);
mkdirSync(out, { recursive: true });
for (const file of ["package.json", "package-lock.json", "entry.mjs"]) {
  copyFileSync(new URL(file, import.meta.url), resolve(out, file));
}
copyFileSync(new URL("../../../codemode/src/javascript/runtime.js", import.meta.url), resolve(out, "runtime.txt"));
execFileSync("npm", ["ci", "--ignore-scripts", "--no-audit", "--no-fund"], { cwd: out, stdio: "inherit" });

const require = createRequire(resolve(out, "package.json"));
const variant = "@jitl/quickjs-ng-wasmfile-release-sync";
const license = readFileSync(resolve(dirname(require.resolve(variant + "/package.json")), "LICENSE"), "utf8");
copyFileSync(require.resolve(variant + "/wasm"), resolve(out, "quickjs.wasm"));
await require("esbuild-wasm").build({
  absWorkingDir: out,
  entryPoints: ["entry.mjs"],
  outfile: "js-vm.js",
  bundle: true,
  format: "esm",
  conditions: ["workerd"],
  external: ["cloudflare:workers", "./quickjs.wasm"],
  minify: true,
  banner: { js: "/*!\n" + license + "\n*/" },
});
