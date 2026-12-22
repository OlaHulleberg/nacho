import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, request as httpsRequest } from "node:https";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { dirname, join, resolve } from "node:path";
import { Readable } from "node:stream";
import { promisify } from "node:util";
import { setTimeout as delay } from "node:timers/promises";
import { Miniflare } from "miniflare";

const WRAPPER = `
import workerDefault, { NachoSessionDo as Session } from "./entry.js";
export { default } from "./entry.js";
export class NachoSessionDo {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
    this.owner = new Session(ctx, env);
  }
  async fetch(request) {
    const path = new URL(request.url).pathname;
    if (path === "/__inspect") {
      const sql = this.ctx.storage.sql;
      const kv = sql.exec("SELECT namespace,key,length(value) AS size,value FROM kv").toArray();
      const logs = sql.exec("SELECT stream,seq,length(data) AS size,data FROM logs").toArray();
      return Response.json({ kv, logs });
    }
    return this.owner.fetch(request);
  }
  alarm() { return this.owner.alarm(); }
}
export class SandboxContainer {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
  }
  async fetch(request) {
    const url = new URL(request.url);
    const headers = new Headers(request.headers);
    const init = { method: request.method, headers };
    if (request.method !== "GET" && request.method !== "HEAD") {
      init.body = request.body;
      init.duplex = "half";
    }
    return fetch("https://git-fixture.internal" + url.pathname + url.search, init);
  }
  async alarm() {}
}
`;

const HASH = value => createHash("sha256").update(value).digest("hex");
const STAMP = text => ({ sha256: HASH(text), size: Buffer.byteLength(text) });

function runGit(args, options = {}) {
  return execFileSync("git", args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    ...options,
  });
}

const execFileAsync = promisify(execFile);

async function runGitAsync(args, options = {}) {
  const result = await execFileAsync("git", args, { encoding: "utf8", ...options });
  return result.stdout;
}

function makeBaseGitEnv(base) {
  return {
    PATH: process.env.PATH,
    HOME: join(base, "home"),
    TMPDIR: join(base, "tmp"),
    LANG: "C.UTF-8",
  };
}

function setupBareRepo(base, ca) {
  const repos = join(base, "repos");
  const seed = join(base, "seed");
  const bare = join(repos, "cloudcat", "demo.git");
  mkdirSync(dirname(bare), { recursive: true });
  mkdirSync(join(base, "home"), { recursive: true });
  mkdirSync(join(base, "tmp"), { recursive: true });
  const env = {
    ...makeBaseGitEnv(base),
    GIT_AUTHOR_NAME: "Nacho Smoke",
    GIT_AUTHOR_EMAIL: "smoke@example.test",
    GIT_COMMITTER_NAME: "Nacho Smoke",
    GIT_COMMITTER_EMAIL: "smoke@example.test",
    GIT_SSL_CAINFO: ca,
    SSL_CERT_FILE: ca,
  };
  runGit(["init", "--bare", "--initial-branch=main", bare], { env });
  runGit(["init", "--initial-branch=main", seed], { env });
  writeFileSync(join(seed, "README.md"), "smoke repo\n");
  runGit(["-C", seed, "add", "README.md"], { env });
  runGit(["-C", seed, "commit", "-m", "initial"], { env });
  runGit(["-C", seed, "remote", "add", "origin", bare], { env });
  runGit(["-C", seed, "push", "origin", "main"], { env });
  runGit(["--git-dir", bare, "config", "http.receivepack", "true"], { env });
  runGit(["--git-dir", bare, "config", "http.uploadpack", "true"], { env });
  const mainOid = runGit(["--git-dir", bare, "rev-parse", "refs/heads/main"], { env }).trim();
  return { repos, seed, bare, mainOid, env };
}

function advanceBareMain(record, text) {
  writeFileSync(join(record.seed, `advance-${randomUUID()}.txt`), text);
  runGit(["-C", record.seed, "add", "."], { env: record.env });
  runGit(["-C", record.seed, "commit", "-m", text], { env: record.env });
  runGit(["-C", record.seed, "push", "origin", "main"], { env: record.env });
  return runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/main"], { env: record.env }).trim();
}

function makeCerts(base) {
  const dir = join(base, "certs");
  mkdirSync(dir, { recursive: true });
  const caKey = join(dir, "ca.key");
  const ca = join(dir, "ca.pem");
  const key = join(dir, "server.key");
  const csr = join(dir, "server.csr");
  const cert = join(dir, "server.crt");
  const ext = join(dir, "server.ext");
  execFileSync("openssl", [
    "req", "-x509", "-newkey", "rsa:2048", "-nodes",
    "-keyout", caKey, "-out", ca, "-days", "2",
    "-subj", "/CN=Nacho Git Smoke CA",
    "-addext", "basicConstraints=critical,CA:TRUE",
    "-addext", "keyUsage=critical,keyCertSign,cRLSign",
    "-addext", "subjectKeyIdentifier=hash",
    "-addext", "authorityKeyIdentifier=keyid:always"
  ], { stdio: "ignore" });
  execFileSync("openssl", [
    "req", "-newkey", "rsa:2048", "-nodes",
    "-keyout", key, "-out", csr,
    "-subj", "/CN=127.0.0.1"
  ], { stdio: "ignore" });
  writeFileSync(ext, "subjectAltName=IP:127.0.0.1,DNS:localhost\nextendedKeyUsage=serverAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid,issuer\n");
  execFileSync("openssl", [
    "x509", "-req", "-in", csr, "-CA", ca, "-CAkey", caKey,
    "-CAcreateserial", "-out", cert, "-days", "2", "-sha256", "-extfile", ext
  ], { stdio: "ignore" });
  return { ca, key, cert };
}

function parseCgiHeaders(buffer) {
  let split = buffer.indexOf("\r\n\r\n");
  let separator = 4;
  if (split < 0) {
    split = buffer.indexOf("\n\n");
    separator = 2;
  }
  if (split < 0) return null;
  return { head: buffer.subarray(0, split), body: buffer.subarray(split + separator), separator };
}

function createFixture(base, record, certs) {
  const sessions = new Map();
  const seenCapabilities = new Set();
  const state = {
    origin: null,
    streamTiming: null,
    redirectUpload: false,
    redirectFollowed: 0,
    failRefAfterPush: false,
    failRefBranch: "unknown-outcome",
    receiveRequests: [],
    receiveNonProbe: 0,
    streamBodies: [],
    gitUpstreamRequests: 0,
    apiRequests: 0,
    unexpectedHosts: [],
    token: "ghp_cloud_token",
  };
  const helperSource = readFileSync(fileURLToPath(new URL("./git_access.py", import.meta.url)), "utf8");

  const gitWrapper = `#!/bin/sh
if [ "\${1:-}" = "remote" ] && [ -n "\${NACHO_GIT_PROXY_BASE:-}" ]; then
  helper_bin=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
  exec python3 "$helper_bin/git-remote" "$@"
fi
if [ -n "\${NACHO_GIT_HELPER_PATH:-}" ] && [ "\${NACHO_GIT_SKIP_INTENT:-}" != "1" ]; then
  is_push=0
  is_commit=0
  skip=0
  for arg in "$@"; do
    if [ "$skip" = "1" ]; then
      skip=0
      continue
    fi
    case "$arg" in
      -C|-c|--git-dir|--work-tree|--namespace|--super-prefix|--config-env)
        skip=1
        ;;
      push)
        is_push=1
        break
        ;;
      commit)
        is_commit=1
        break
        ;;
      -*)
        ;;
      *)
        break
        ;;
    esac
  done
  if [ "$is_push" = "1" ]; then
    hooks_dir="$(dirname "$NACHO_GIT_HELPER_PATH")/hooks"
    if [ -d "$hooks_dir" ]; then
      exec /usr/bin/git -c core.hooksPath="$hooks_dir" "$@"
    fi
  fi
  if [ "$is_commit" = "1" ] && [ -n "\${NACHO_GIT_COAUTHOR_TRAILER:-}" ]; then
    exec python3 "$NACHO_GIT_HELPER_PATH" commit "$@"
  fi
fi
exec /usr/bin/git "$@"
`;
  const prePushHook = `#!/bin/sh
input=$(mktemp) || exit 1
cat >"$input"
status=0
local_hooks=$(git config --local --get core.hooksPath 2>/dev/null || true)
if [ -n "$local_hooks" ]; then
  case "$local_hooks" in
    /*) hook_dir="$local_hooks" ;;
    *)
      repo_root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
      hook_dir="$repo_root/$local_hooks"
      ;;
  esac
else
  git_dir=$(git rev-parse --git-dir 2>/dev/null || true)
  case "$git_dir" in
    /*) hook_dir="$git_dir/hooks" ;;
    "") hook_dir="" ;;
    *)
      repo_root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
      hook_dir="$repo_root/$git_dir/hooks"
      ;;
  esac
fi
if [ -n "$hook_dir" ] && [ -x "$hook_dir/pre-push" ] && [ "$hook_dir/pre-push" != "$0" ]; then
  "$hook_dir/pre-push" "$@" <"$input" || status=$?
fi
if [ "$status" -eq 0 ] && [ -n "\${NACHO_GIT_HELPER_PATH:-}" ] && [ "\${NACHO_GIT_SKIP_INTENT:-}" != "1" ]; then
  python3 "$NACHO_GIT_HELPER_PATH" pre-push "$@" <"$input" || status=$?
fi
rm -f "$input"
exit "$status"
`;
  const gitRemoteWrapper = `import os
import subprocess
import sys

base = os.environ.get("NACHO_GIT_PROXY_BASE", "").strip().rstrip("/")
if not base:
    sys.exit(subprocess.run(["/usr/bin/git", *sys.argv[1:]]).returncode)
result = subprocess.run(
    ["/usr/bin/git", *sys.argv[1:]],
    stdout=subprocess.PIPE,
    text=True,
    errors="replace",
)
if result.stdout:
    sys.stdout.write(result.stdout.replace(base + "/", "https://github.com/"))
sys.exit(result.returncode)
`;
  function helperIdentity(env = {}) {
    const direct = value => {
      const cleaned = String(value || "").trim().replace(/[\u0000-\u001f\u007f]/g, " ");
      return cleaned;
    };
    let name = direct(env.NACHO_GIT_USER_NAME) || "";
    let email = direct(env.NACHO_GIT_USER_EMAIL) || "";
    const count = Number(env.GIT_CONFIG_COUNT || 0);
    for (let index = 0; index < count; index += 1) {
      const key = String(env["GIT_CONFIG_KEY_" + index] || "");
      const value = direct(env["GIT_CONFIG_VALUE_" + index]);
      if (key === "user.name" && !name && value) name = value;
      if (key === "user.email" && !email && value) email = value;
    }
    return { name: name || "Nacho", email: email || "nacho@local" };
  }
  function configQuote(value) {
    return "\"" + String(value).replace(/\\/g, "\\\\").replace(/"/g, "\\\"") + "\"";
  }
  function installHelper(helper, env) {
    const version = helper?.version || env.NACHO_GIT_HELPER_VERSION;
    if (!version && !env.NACHO_GIT_HELPER_PATH) return;
    assert.match(version, /^[A-Za-z0-9][A-Za-z0-9_.-]*$/);
    const dir = join(base, "nacho-git", version);
    const helperPath = join(dir, "git_access.py");
    const hooks = join(dir, "hooks");
    const bin = join(dir, "bin");
    mkdirSync(hooks, { recursive: true });
    mkdirSync(bin, { recursive: true });
    writeFileSync(helperPath, helper?.source || helperSource);
    chmodSync(helperPath, 0o755);
    writeFileSync(join(hooks, "pre-push"), prePushHook);
    chmodSync(join(hooks, "pre-push"), 0o700);
    const identity = helperIdentity(env);
    const user = "[user]\n\tname = " + configQuote(identity.name) + "\n\temail = " + configQuote(identity.email) + "\n";
    writeFileSync(join(dir, "gitconfig"), user + "[init]\n\tdefaultBranch = main\n[push]\n\tautoSetupRemote = true\n");
    writeFileSync(join(dir, "globalconfig"), user);
    writeFileSync(join(bin, "git"), gitWrapper);
    chmodSync(join(bin, "git"), 0o700);
    writeFileSync(join(bin, "git-remote"), gitRemoteWrapper);
    chmodSync(join(bin, "git-remote"), 0o700);

    // The smoke test can itself run inside a live Nacho sandbox.
    const original = env.NACHO_GIT_HELPER_PATH;
    for (let i = 0; original && i < Number(env.GIT_CONFIG_COUNT); i++) {
      const key = "GIT_CONFIG_VALUE_" + i;
      env[key] = env[key].replaceAll(original, '"$NACHO_GIT_HELPER_PATH"');
    }
    env.NACHO_GIT_HELPER_PATH = helperPath;
    env.PATH = bin + ":" + env.PATH;
    env.GIT_CONFIG_SYSTEM = join(dir, "gitconfig");
    env.GIT_CONFIG_GLOBAL = join(dir, "globalconfig");
    env.GH_CONFIG_DIR = join(base, "nacho-gh", "config");
  }

  function sessionFor(id) {
    if (!sessions.has(id)) {
      const root = join(base, "sessions", id);
      sessions.set(id, {
        id,
        bootId: randomUUID(),
        root,
        repo: join(root, "workspace"),
        hydrated: false,
        capability: null,
        helperInstalled: null,
      });
    }
    return sessions.get(id);
  }

  function childEnv(session, extra = {}, helper) {
    const merged = {
      ...makeBaseGitEnv(base),
      HOME: session.root,
      NACHO_SMOKE_DIR: base,
      GIT_SSL_CAINFO: certs.ca,
      SSL_CERT_FILE: certs.ca,
      GIT_AUTHOR_NAME: "Nacho Smoke",
      GIT_AUTHOR_EMAIL: "smoke@example.test",
      GIT_COMMITTER_NAME: "Nacho Smoke",
      GIT_COMMITTER_EMAIL: "smoke@example.test",
    };
    for (const [key, value] of Object.entries(extra || {})) {
      if (value !== undefined && value !== null) merged[key] = String(value);
    }
    installHelper(helper, merged);
    if (merged.NACHO_GIT_CAPABILITY) seenCapabilities.add(merged.NACHO_GIT_CAPABILITY);
    return merged;
  }

  async function hydrate(body, session) {
    mkdirSync(session.root, { recursive: true });
    const env = childEnv(session, body.env, body.helper);
    if (!existsSync(join(session.repo, ".git"))) {
      const remote = body.remote_url || env.NACHO_GIT_REMOTE_URL;
      if (!remote) throw new Error("hydrate missing remote");
      rmSync(session.repo, { recursive: true, force: true });
      const args = ["clone", "--depth=1"];
      if (body.branch) args.push("--branch", body.branch);
      args.push(remote, session.repo);
      await runGitAsync(args, { env });
    }
    if (body.branch) {
      try {
        await runGitAsync(["-C", session.repo, "checkout", body.branch], { env });
      } catch (error) {
        throw new Error("checkout failed: " + String(error.message));
      }
    }
    if (body.commit) {
      const head = (await runGitAsync(["-C", session.repo, "rev-parse", "HEAD"], { env })).trim();
      if (head !== body.commit) {
        await runGitAsync(["-C", session.repo, "fetch", "--depth=1", "origin", body.commit], { env });
        await runGitAsync(["-C", session.repo, "checkout", "--detach", body.commit], { env });
      }
    }
    await runGitAsync(["-C", session.repo, "config", "user.name", "Nacho Smoke"], { env });
    await runGitAsync(["-C", session.repo, "config", "user.email", "smoke@example.test"], { env });
    if (body.files) {
      for (const [path, text] of Object.entries(body.files)) {
        const dest = join(session.repo, path);
        mkdirSync(dirname(dest), { recursive: true });
        writeFileSync(dest, text);
      }
    }
    session.hydrated = true;
    return { ok: true, hydrated: true };
  }

  function httpsJson(path, method, headers, body) {
    return new Promise((resolvePromise, reject) => {
      const target = new URL(state.origin + path);
      const req = httpsRequest({
        hostname: target.hostname,
        port: target.port,
        path: target.pathname + target.search,
        method,
        headers,
        ca: readFileSync(certs.ca),
      }, response => {
        const chunks = [];
        response.on("data", chunk => chunks.push(chunk));
        response.on("end", () => resolvePromise({
          status: response.statusCode,
          headers: response.headers,
          body: Buffer.concat(chunks).toString("utf8"),
        }));
      });
      req.on("error", reject);
      req.end(body === undefined ? undefined : Buffer.from(body));
    });
  }

  function slowProbe(session, env) {
    return new Promise((resolvePromise, reject) => {
      const capability = env.NACHO_GIT_CAPABILITY;
      const remote = new URL(env.NACHO_GIT_REMOTE_URL);
      const auth = Buffer.from("nacho:" + capability).toString("base64");
      let clientFinishedAt = 0;
      let requestDone = false;
      import("node:https").then(({ request }) => {
        const req = request({
          hostname: remote.hostname,
          port: remote.port,
          path: remote.pathname + "/git-upload-pack",
          method: "POST",
          headers: {
            authorization: "Basic " + auth,
            "content-type": "application/x-git-upload-pack-request",
            "transfer-encoding": "chunked",
          },
          ca: readFileSync(certs.ca),
        }, response => {
          const chunks = [];
          response.on("data", chunk => chunks.push(chunk));
          response.on("end", () => {
            const timing = state.streamTiming;
            if (!timing) {
              reject(new Error("stream timing missing"));
              return;
            }
            const body = Buffer.concat(chunks).toString("utf8");
            resolvePromise({
              status: response.statusCode,
              body,
              firstAt: timing.firstAt,
              upstreamEndAt: timing.endAt,
              clientFinishedAt,
              firstBeforeFinish: timing.firstAt < clientFinishedAt,
            });
          });
        });
        req.on("error", reject);
        (async () => {
          req.write(Buffer.from("NACHO_STREAM_PROBE"));
          await delay(300);
          req.write(Buffer.from("tail-" + randomUUID()));
          await delay(100);
          clientFinishedAt = Date.now();
          req.end();
        })().catch(reject);
      }).catch(reject);
    });
  }

  async function probeRejections(session, env) {
    const capability = env.NACHO_GIT_CAPABILITY;
    const remote = new URL(env.NACHO_GIT_REMOTE_URL);
    const basic = "Basic " + Buffer.from("nacho:" + capability).toString("base64");
    const roots = remote.pathname.replace(/\/[^/]+\/[^/]+\.git$/, "");
    const base = remote.origin + roots;
    const requestJson = (path, method, headers, body) =>
      httpsJson(path, method, headers, body);
    const before = state.receiveNonProbe;
    const probe = await requestJson(
      remote.pathname + "/git-receive-pack",
      "POST",
      {
        authorization: basic,
        "content-type": "application/x-git-receive-pack-request",
        "content-length": "4",
      },
      "0000",
    );
    assert.equal(probe.status, 200);
    assert.equal(probe.body, "");
    assert.equal(state.receiveNonProbe, before);
    const probeData = await requestJson(
      remote.pathname + "/git-receive-pack",
      "POST",
      {
        authorization: basic,
        "content-type": "application/x-git-receive-pack-request",
      },
      "0000garbage",
    );
    assert.equal(probeData.status, 400);
    const wrongRepo = await requestJson(
      roots + "/cloudcat/wrong.git/info/refs?service=git-upload-pack",
      "GET",
      { authorization: basic },
    );
    assert.ok([403, 404].includes(wrongRepo.status), JSON.stringify(wrongRepo));
    const upstreamBefore = state.gitUpstreamRequests;
    state.redirectUpload = true;
    const redirected = await requestJson(
      remote.pathname + "/git-upload-pack",
      "POST",
      {
        authorization: basic,
        "content-type": "application/x-git-upload-pack-request",
      },
      "0000",
    );
    state.redirectUpload = false;
    assert.equal(redirected.status, 502, JSON.stringify(redirected));
    assert.ok(redirected.body.includes("github_redirect_rejected"), redirected.body);
    assert.equal(state.redirectFollowed, 0);
    assert.equal(state.receiveNonProbe, before);
    const noAuth = await requestJson(
      remote.pathname + "/info/refs?service=git-upload-pack",
      "GET",
      {},
    );
    assert.equal(noAuth.status, 401);
    assert.ok(String(noAuth.headers["www-authenticate"] || "").includes("Nacho Git"));
    return {
      ok: true,
      upstreamBefore,
      upstreamAfter: state.gitUpstreamRequests,
      redirectFollowed: state.redirectFollowed,
    };
  }

  async function executeStream(body, session) {
    const env = childEnv(session, body.env, body.helper);
    if (env.NACHO_GIT_CAPABILITY) session.capability = env.NACHO_GIT_CAPABILITY;
    const command = String(body.command || "");
    const cwd = body.cwd && body.cwd.trim() && existsSync(body.cwd) ? body.cwd : session.repo;
    const timeoutMs = Math.max(1000, Number(body.timeout_ms || 30000));
    const startedAt = Date.now();
    const encoder = new TextEncoder();
    const output = { stdout: "", stderr: "", exitCode: 0 };
    const stream = new ReadableStream({
      start(controller) {
        const emit = value => {
          try {
            controller.enqueue(encoder.encode("data: " + JSON.stringify(value) + "\n\n"));
          } catch {}
        };
        if (command === "__nacho_smoke_stream") {
          slowProbe(session, env).then(result => {
            output.stdout = JSON.stringify(result);
            if (!result.firstBeforeFinish) {
              output.stderr = "upstream did not receive first chunk before client finished";
              output.exitCode = 1;
            }
            emit({ type: "done", result: {
              stdout: output.stdout,
              stderr: output.stderr,
              exit_code: output.exitCode,
              file_changes: {},
              deleted_files: [],
              backend_used: "git-fixture",
            }});
            controller.close();
          }).catch(error => {
            output.stderr = String(error && error.message ? error.message : error);
            output.exitCode = 1;
            emit({ type: "done", result: {
              stdout: "", stderr: output.stderr, exit_code: 1,
              file_changes: {}, deleted_files: [], backend_used: "git-fixture",
            }});
            controller.close();
          });
          return;
        }
        if (command === "__nacho_smoke_rejections") {
          probeRejections(session, env).then(result => {
            emit({ type: "done", result: {
              stdout: JSON.stringify(result), stderr: "", exit_code: 0,
              file_changes: {}, deleted_files: [], backend_used: "git-fixture",
            }});
            controller.close();
          }).catch(error => {
            emit({ type: "done", result: {
              stdout: "", stderr: String(error && error.message ? error.message : error),
              exit_code: 1, file_changes: {}, deleted_files: [], backend_used: "git-fixture",
            }});
            controller.close();
          });
          return;
        }
        mkdirSync(session.root, { recursive: true });
        const child = spawn("bash", ["-lc", command], { cwd, env, stdio: ["ignore", "pipe", "pipe"] });
        const timer = setTimeout(() => {
          try { child.kill("SIGKILL"); } catch {}
          output.stderr += "\ncommand timed out";
          output.exitCode = 124;
        }, timeoutMs);
        child.stdout.on("data", chunk => {
          const text = chunk.toString("utf8");
          output.stdout += text;
          emit({ type: "chunk", stream: "stdout", chunk: text });
        });
        child.stderr.on("data", chunk => {
          const text = chunk.toString("utf8");
          output.stderr += text;
          emit({ type: "chunk", stream: "stderr", chunk: text });
        });
        child.on("error", error => {
          clearTimeout(timer);
          output.stderr += String(error);
          output.exitCode = 1;
          emit({ type: "done", result: {
            stdout: output.stdout, stderr: output.stderr, exit_code: output.exitCode,
            file_changes: {}, deleted_files: [], backend_used: "git-fixture",
          }});
          controller.close();
        });
        child.on("close", code => {
          clearTimeout(timer);
          output.exitCode = code ?? 1;
          emit({ type: "done", result: {
            stdout: output.stdout,
            stderr: output.stderr,
            exit_code: output.exitCode,
            file_changes: {},
            deleted_files: [],
            backend_used: "git-fixture",
          }});
          controller.close();
        });
      }
    });
    return new Response(stream, {
      status: 200,
      headers: { "content-type": "text/event-stream", "cache-control": "no-cache" },
    });
  }

  async function fixtureService(request, url) {
    const sessionId = request.headers.get("x-nacho-session-id") || "default";
    const session = sessionFor(sessionId);
    if (url.pathname === "/__sandbox/status" || url.pathname === "/__sandbox/ensure") {
      return Response.json({
        state: "awake",
        boot_id: session.bootId,
        instance_size: "test / 1 GiB / 1 GB",
        hydrated: session.hydrated,
        detail: "git smoke fixture",
      });
    }
    if (url.pathname === "/__sandbox/sleep") {
      return Response.json({ ok: true, state: "sleeping" });
    }
    if (url.pathname === "/hydrate") {
      const body = await request.json();
      await hydrate(body, session);
      return Response.json({ ok: true, hydrated: true });
    }
    if (url.pathname === "/sync") {
      await request.text();
      return Response.json({ ok: true });
    }
    if (url.pathname === "/exec/stream") {
      const body = await request.json();
      return executeStream(body, session);
    }
    if (url.pathname === "/changes") {
      return Response.json({ source: "git-fixture", files: {}, deleted_files: [], diffs: {}, status: {} });
    }
    return new Response("not found", { status: 404 });
  }

  function apiJson(body, status = 200) {
    return new Response(JSON.stringify(body), {
      status,
      headers: { "content-type": "application/json" },
    });
  }

  function repoIdentity(pathname) {
    const match = /^\/repos\/([^/]+)\/([^/]+)$/.exec(pathname);
    if (!match) return null;
    const owner = decodeURIComponent(match[1]);
    const repo = decodeURIComponent(match[2]);
    const ids = { demo: 4242, stream: 4243, redirect: 4244, wrong: 9999 };
    if (owner !== "cloudcat" || !ids[repo]) return null;
    return { id: ids[repo], full_name: owner + "/" + repo, default_branch: "main", permissions: { push: true, admin: false } };
  }

  async function githubApi(request, url) {
    state.apiRequests++;
    const auth = request.headers.get("authorization") || "";
    if (auth !== "Bearer " + state.token) {
      return apiJson({ message: "Bad credentials" }, 401);
    }
    if (request.method === "GET" && url.pathname === "/user") {
      return apiJson({ login: "cloudcat" });
    }
    if (request.method === "POST" && /^\/repos\/[^/]+\/[^/]+\/issues$/.test(url.pathname)) {
      await request.text();
      return apiJson({
        number: 5,
        title: "Cloud approval issue",
        state: "open",
        html_url: "https://github.com/cloudcat/demo/issues/5",
      }, 201);
    }
    if (request.method === "GET") {
      const repo = repoIdentity(url.pathname);
      if (repo) return apiJson(repo);
      for (const kind of ["heads", "tags"]) {
        const prefix = `/repos/cloudcat/demo/git/ref/${kind}/`;
        if (!url.pathname.startsWith(prefix)) continue;
        const name = url.pathname.slice(prefix.length).split("/").map(decodeURIComponent).join("/");
        const ref = `refs/${kind}/${name}`;
        let sha = null;
        try {
          sha = runGit(["--git-dir", record.bare, "rev-parse", "--verify", ref], { env: record.env }).trim();
        } catch {}
        if (kind === "heads" && state.failRefAfterPush && state.failRefBranch === name && sha) {
          return apiJson({ message: "fixture ref failure" }, 500);
        }
        if (!sha) return apiJson({ message: "Not Found" }, 404);
        return apiJson({ ref, object: { sha, type: "commit" } });
      }
    }
    return apiJson({ message: `unexpected GitHub fixture request ${request.method} ${url.pathname}` }, 404);
  }

  function pushStream(request, firstChunk, reader) {
    if (firstChunk && !firstChunk.done) {
      return new ReadableStream({
        async start(controller) {
          controller.enqueue(firstChunk.value);
          try {
            for (;;) {
              const next = await reader.read();
              if (next.done) { controller.close(); break; }
              controller.enqueue(next.value);
            }
          } catch (error) {
            controller.error(error);
          }
        }
      });
    }
    return new ReadableStream({
      start(controller) {
        controller.close();
      }
    });
  }

  async function gitBackend(request, url) {
    state.gitUpstreamRequests++;
    const env = {
      ...makeBaseGitEnv(base),
      GIT_PROJECT_ROOT: record.repos,
      GIT_HTTP_EXPORT_ALL: "1",
      PATH_INFO: url.pathname,
      QUERY_STRING: url.search.startsWith("?") ? url.search.slice(1) : "",
      REQUEST_METHOD: request.method,
      SERVER_NAME: "github.com",
      SERVER_PORT: "443",
      SERVER_PROTOCOL: "HTTP/1.1",
      REMOTE_ADDR: "127.0.0.1",
      GATEWAY_INTERFACE: "CGI/1.1",
    };
    const contentType = request.headers.get("content-type");
    if (contentType) env.CONTENT_TYPE = contentType;
    const contentLength = request.headers.get("content-length");
    if (contentLength) env.CONTENT_LENGTH = contentLength;
    const protocol = request.headers.get("git-protocol");
    if (protocol) env.HTTP_GIT_PROTOCOL = protocol;
    const auth = request.headers.get("authorization");
    if (auth) {
      env.HTTP_AUTHORIZATION = auth;
      env.REMOTE_USER = "x-access-token";
      assert.equal(auth, "Basic " + Buffer.from("x-access-token:" + state.token).toString("base64"));
    }
    const child = spawn("git", ["http-backend"], { env, stdio: ["pipe", "pipe", "pipe"] });
    let headerBuffer = Buffer.alloc(0);
    let headerSent = false;
    let controllerRef = null;
    let bodyClosed = false;
    const buffered = [];
    let stderrText = "";
    const response = new Promise((resolveResponse, rejectResponse) => {
      const pushBody = chunk => {
        if (controllerRef) {
          try { controllerRef.enqueue(chunk); } catch {}
        } else {
          buffered.push(chunk);
        }
      };
      const closeBody = () => {
        bodyClosed = true;
        if (controllerRef) {
          try { controllerRef.close(); } catch {}
        }
      };
      const fail = error => {
        if (!headerSent) rejectResponse(error);
        else if (controllerRef) {
          try { controllerRef.error(error); } catch {}
        }
      };
      child.stdout.on("data", chunk => {
        if (!headerSent) {
          headerBuffer = Buffer.concat([headerBuffer, chunk]);
          const parsed = parseCgiHeaders(headerBuffer);
          if (!parsed) return;
          headerSent = true;
          const lines = parsed.head.toString("utf8").split(/\r?\n/);
          let status = 200;
          const headers = new Headers();
          for (const line of lines) {
            const index = line.indexOf(":");
            if (index <= 0) continue;
            const key = line.slice(0, index).trim().toLowerCase();
            const value = line.slice(index + 1).trim();
            if (key === "status") {
              const parsedStatus = parseInt(value.split(" ")[0], 10);
              if (Number.isFinite(parsedStatus)) status = parsedStatus;
            } else if (!["content-length", "transfer-encoding", "connection"].includes(key)) {
              headers.set(key, value);
            }
          }
          if (parsed.body.length > 0) buffered.push(parsed.body);
          const stream = new ReadableStream({
            start(controller) {
              controllerRef = controller;
              for (const item of buffered.splice(0)) controller.enqueue(item);
              if (bodyClosed) controller.close();
            }
          });
          resolveResponse(new Response(stream, { status, headers }));
        } else {
          pushBody(chunk);
        }
      });
      child.stderr.on("data", chunk => { stderrText += chunk.toString("utf8"); });
      child.on("error", error => fail(error));
      child.on("close", code => {
        if (!headerSent) {
          rejectResponse(new Error(`git http-backend failed (${code}): ${stderrText}`));
          return;
        }
        closeBody();
      });
    });
    if (request.body) {
      (async () => {
        const reader = request.body.getReader();
        try {
          for (;;) {
            const next = await reader.read();
            if (next.done) break;
            if (!child.stdin.write(Buffer.from(next.value))) {
              await new Promise(resolveDrain => child.stdin.once("drain", resolveDrain));
            }
          }
          child.stdin.end();
        } catch {
          try { child.stdin.destroy(); } catch {}
        }
      })();
    } else {
      child.stdin.end();
    }
    return response;
  }

  async function githubGit(request, url) {
    if (url.pathname.startsWith("/cloudcat/redirect.git/")) {
      return new Response(null, {
        status: 302,
        headers: { location: "https://evil.example/redirected.git/" },
      });
    }
    if (!url.pathname.startsWith("/cloudcat/demo.git/")) {
      return new Response("not found", { status: 404 });
    }
    if (request.method === "POST" && url.pathname === "/cloudcat/demo.git/git-receive-pack") {
      const reader = request.body.getReader();
      const chunks = [];
      const timing = { firstAt: 0, endAt: 0, bytes: 0 };
      const first = await reader.read();
      timing.firstAt = Date.now();
      if (!first.done) {
        chunks.push(Buffer.from(first.value));
        timing.bytes += first.value.length;
        for (;;) {
          const next = await reader.read();
          if (next.done) break;
          const buffer = Buffer.from(next.value);
          chunks.push(buffer);
          timing.bytes += buffer.length;
        }
      }
      timing.endAt = Date.now();
      state.receiveRequests.push(timing);
      if (!(chunks.length === 1 && chunks[0].length === 4 && chunks[0].toString("ascii") === "0000")) {
        state.receiveNonProbe++;
        state.streamBodies.push(timing.bytes);
      }
      const rebuilt = new ReadableStream({
        start(controller) {
          for (const chunk of chunks) controller.enqueue(chunk);
          controller.close();
        }
      });
      const forwarded = new Request(request.url, {
        method: request.method,
        headers: request.headers,
        body: rebuilt,
        duplex: "half",
      });
      return gitBackend(forwarded, url);
    }
    if (request.method === "POST" && url.pathname === "/cloudcat/demo.git/git-upload-pack") {
      if (state.redirectUpload) {
        return new Response(null, {
          status: 302,
          headers: { location: "https://evil.example/redirected-upload-pack" },
        });
      }
      const reader = request.body.getReader();
      const first = await reader.read();
      if (!first.done) {
        const text = Buffer.from(first.value).toString("utf8");
        if (text.startsWith("NACHO_STREAM_PROBE")) {
          state.streamTiming = { firstAt: Date.now(), endAt: 0 };
          for (;;) {
            const next = await reader.read();
            if (next.done) break;
          }
          state.streamTiming.endAt = Date.now();
          return new Response("upstream-first\n", {
            status: 200,
            headers: { "content-type": "application/x-git-upload-pack-result" },
          });
        }
      }
      const stream = pushStream(request, first, reader);
      const forwarded = new Request(request.url, {
        method: request.method,
        headers: request.headers,
        body: stream,
        duplex: "half",
      });
      return gitBackend(forwarded, url);
    }
    return gitBackend(request, url);
  }

  async function outbound(request) {
    const url = new URL(request.url);
    if (url.hostname === "git-fixture.internal") {
      return fixtureService(request, url);
    }
    if (url.hostname === "api.github.com") {
      return githubApi(request, url);
    }
    if (url.hostname === "github.com") {
      return githubGit(request, url);
    }
    if (url.hostname === "evil.example" || String(url).includes("redirected")) {
      state.redirectFollowed++;
      return new Response("redirect followed", { status: 500 });
    }
    state.unexpectedHosts.push(url.hostname);
    return new Response(null, { status: 403 });
  }

  return { outbound, state, sessions, seenCapabilities, sessionFor, clientEnv: childEnv };
}

function workspaceCommit(session, origin, hydration) {
  const files = {};
  const manifestBase = { files, parent: "", project: "demo", deleted_files: [] };
  const hydrationValue = hydration ? {
    ...(hydration.remote_url ? { remote_url: hydration.remote_url } : {}),
    ...(hydration.branch ? { branch: hydration.branch } : {}),
    ...(hydration.commit ? { commit: hydration.commit } : {}),
  } : null;
  const revision = HASH(JSON.stringify([
    session, manifestBase.parent, manifestBase.project, files, manifestBase.deleted_files,
    hydrationValue, origin,
  ]));
  return {
    manifest: { ...manifestBase, revision },
    hydration: hydrationValue,
    origin,
  };
}

function approvalCheckpoint(id, callId, name, requestId) {
  return {
    session_id: id,
    turn_id: 1,
    step: 0,
    max_steps: 1,
    phase: { phase: "pending_approval", call_id: callId, request_id: requestId },
    messages: [{
      role: "assistant",
      content: "",
      images: [],
      tool_calls: [{ id: callId, name, arguments: "{}" }],
      tool_call_id: null,
    }],
    drop_on_compaction_indices: [],
    model_config: { provider: "mock", model: "mock-v1" },
  };
}

async function enrollFresh(mf, options, origin, name) {
  const env = options.workers[0].config.env;
  let body;
  if (env.NACHO_STORAGE) {
    const bucket = await mf.getR2Bucket("NACHO_STORAGE");
    const challengeId = randomUUID();
    const nonce = randomUUID();
    await bucket.put("nacho/enroll/" + challengeId, JSON.stringify({
      nonce_sha256: HASH(nonce),
      expires_at_ms: Date.now() + 60_000,
    }));
    body = { device_name: name, challenge_id: challengeId, nonce };
  } else {
    const token = randomUUID();
    env.NACHO_BOOTSTRAP_TOKEN = { type: "text", value: token };
    await mf.setOptions(options);
    body = { device_name: name, bootstrap_token: token };
  }
  const response = await mf.dispatchFetch(origin + "/sync/enroll", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const text = await response.text();
  assert.equal(response.status, 200, text);
  return JSON.parse(text);
}

export async function exerciseCloudGit(config) {
  const base = mkdtempSync(join(tmpdir(), "nacho-git-smoke-"));
  let mf;
  let server;
  try {
    const certs = makeCerts(base);
    const record = setupBareRepo(base, certs.ca);
    const fixture = createFixture(base, record, certs);
    const gitConfig = structuredClone(config);
    gitConfig.manifest.modules["git_fixture.js"] = { type: "esm", contents: Buffer.from(WRAPPER) };
    gitConfig.manifest.mainModule = "git_fixture.js";
    const options = {
      cf: false,
      workers: [{
        config: gitConfig,
        dev: { outboundService: { type: "fetcher", handler: fixture.outbound } },
      }],
    };
    mf = new Miniflare(options);
    server = createServer({
      key: readFileSync(certs.key),
      cert: readFileSync(certs.cert),
    }, async (req, res) => {
      try {
        const origin = fixture.state.origin;
        const headers = new Headers();
        for (const [key, value] of Object.entries(req.headers)) {
          if (Array.isArray(value)) value.forEach(item => headers.append(key, item));
          else if (value !== undefined) headers.set(key, value);
        }
        const init = { method: req.method, headers, redirect: "manual" };
        if (req.method !== "GET" && req.method !== "HEAD") {
          init.body = Readable.toWeb(req);
          init.duplex = "half";
        }
        const response = await mf.dispatchFetch(origin + req.url, init);
        const outHeaders = {};
        response.headers.forEach((value, key) => { outHeaders[key] = value; });
        res.writeHead(response.status, outHeaders);
        if (response.body) {
          Readable.fromWeb(response.body).pipe(res);
        } else {
          res.end();
        }
      } catch (error) {
        res.writeHead(502, { "content-type": "text/plain" });
        res.end(String(error && error.message ? error.message : error));
      }
    });
    await new Promise(resolveListen => server.listen(0, "127.0.0.1", resolveListen));
    const port = server.address().port;
    const origin = "https://127.0.0.1:" + port;
    fixture.state.origin = origin;

    const first = await enrollFresh(mf, options, origin, "first");
    const second = await enrollFresh(mf, options, origin, "second");
    const token = first.device_token;
    const other = second.device_token;
    const call = async (path, auth, input, expected = 200) => {
      const headers = { authorization: "Bearer " + auth };
      if (input !== undefined) headers["content-type"] = "application/json";
      const response = await mf.dispatchFetch(origin + path, {
        method: input !== undefined ? "POST" : "GET",
        headers,
        body: input !== undefined ? JSON.stringify(input) : undefined,
      });
      const text = await response.text();
      assert.equal(response.status, expected, path + " " + text);
      return text ? JSON.parse(text) : null;
    };
    const settings = await call("/ui/integrations/github", token);
    assert.equal(settings.connected, false);
    const connected = await call("/ui/integrations/github", token, {
      action: "connect",
      payload: {
        token: fixture.state.token,
        auth_mode: "token",
        expected_generation: settings.credential_generation,
        expected_policy_revision: settings.policy_revision,
      },
    });
    assert.equal(connected.connected, true, JSON.stringify(connected));
    assert.equal(connected.account, "cloudcat");
    assert.ok(!JSON.stringify(connected).includes(fixture.state.token));
    const setPolicy = async policy => {
      const current = await call("/ui/integrations/github", token);
      const next = await call("/ui/integrations/github", token, {
        action: "set-policy",
        payload: {
          policy,
          expected_generation: current.credential_generation,
          expected_policy_revision: current.policy_revision,
        },
      });
      assert.equal(next.policy, policy, JSON.stringify(next));
      return next;
    };

    const sessionId = "cloud-git";
    await call(`/sessions/${sessionId}/service/service.session/create_session`, token, {
      id: sessionId,
      title: "Cloud Git",
    });
    const hydration = {
      remote_url: "https://github.com/cloudcat/demo.git",
      branch: "main",
      commit: record.mainOid,
    };
    const commit = workspaceCommit(sessionId, "https://github.com/cloudcat/demo.git", hydration);
    const committed = await call(`/sessions/${sessionId}/workspace/commit`, token, commit);
    assert.equal(committed.committed.revision, commit.manifest.revision);
    const exec = async (code, callId, extra = {}) => {
      const request = {
        session_id: sessionId,
        code,
        language: "shell",
        backend: "container",
        timeout_ms: 120000,
        workspace_files: {},
        logical_session_id: sessionId,
        invocation: { turn_id: 1, call_id: callId, external: false },
        ...extra,
      };
      return call(`/sessions/${sessionId}/service/service.exec/exec`, token, request);
    };
    const firstExec = await exec("git rev-parse HEAD", "call-pin");
    assert.equal(firstExec.exit_code, 0, JSON.stringify(firstExec));
    assert.equal(firstExec.stdout.trim(), record.mainOid);
    const identity = await exec(`
      set -e
      for path in "$NACHO_GIT_HELPER_PATH" "$GIT_CONFIG_SYSTEM" "$GIT_CONFIG_GLOBAL"; do
        [[ "$path" == "$NACHO_SMOKE_DIR/"* ]]
      done
      git config --system --get user.name
      git config --global --get user.name
    `, "call-fixture-identity");
    assert.equal(identity.exit_code, 0, JSON.stringify(identity));
    assert.deepEqual(identity.stdout.trim().split("\n"), [connected.account, connected.account]);

    await exec("rm -rf \"$NACHO_SMOKE_DIR/clone\" && git clone --depth=1 \"$NACHO_GIT_REMOTE_URL\" \"$NACHO_SMOKE_DIR/clone\" && git -C \"$NACHO_SMOKE_DIR/clone\" rev-parse HEAD && git -C \"$NACHO_SMOKE_DIR/clone\" branch --show-current", "call-clone");
    const advance = await exec("git -C \"$NACHO_SMOKE_DIR/clone\" fetch --depth=1 origin main && git -C \"$NACHO_SMOKE_DIR/clone\" rev-parse FETCH_HEAD", "call-fetch");
    assert.equal(advance.exit_code, 0, JSON.stringify(advance));
    const advancedOid = advanceBareMain(record, "advance after clone");
    const fetchAdvanced = await exec("git -C \"$NACHO_SMOKE_DIR/clone\" fetch origin main && git -C \"$NACHO_SMOKE_DIR/clone\" rev-parse FETCH_HEAD", "call-fetch-advance");
    assert.equal(fetchAdvanced.exit_code, 0, JSON.stringify(fetchAdvanced));
    assert.equal(fetchAdvanced.stdout.trim(), advancedOid);
    await exec("git -C \"$NACHO_SMOKE_DIR/clone\" ls-remote origin refs/heads/main", "call-ls-remote");
    const streamResult = await exec("__nacho_smoke_stream", "call-stream");
    assert.equal(streamResult.exit_code, 0, JSON.stringify(streamResult));
    const streamInfo = JSON.parse(streamResult.stdout);
    assert.equal(streamInfo.firstBeforeFinish, true, JSON.stringify(streamInfo));
    const rejections = await exec("__nacho_smoke_rejections", "call-rejections");
    assert.equal(rejections.exit_code, 0, JSON.stringify(rejections));

    const branchCommand = "git checkout -b smoke-topic && head -c 1250000 /dev/urandom > large.bin && git add large.bin && git commit -m 'large topic' && git push origin smoke-topic";
    const pushResult = await exec(branchCommand, "call-large-push");
    assert.equal(pushResult.exit_code, 0, JSON.stringify(pushResult));
    const topicOid = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "smoke-topic"], { env: record.env }).trim();
    const bareTopic = runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/smoke-topic"], { env: record.env }).trim();
    assert.equal(bareTopic, topicOid);
    assert.ok(fixture.state.streamBodies.some(bytes => bytes > 1_000_000), JSON.stringify(fixture.state.streamBodies));

    const updateTopic = await exec("printf 'topic update\\n' > update.txt && git add update.txt && git commit -m 'topic update' && git push origin smoke-topic", "call-topic-update");
    assert.equal(updateTopic.exit_code, 0, JSON.stringify(updateTopic));
    const updatedTopicOid = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "smoke-topic"], { env: record.env }).trim();
    assert.notEqual(updatedTopicOid, topicOid);
    assert.equal(
      runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/smoke-topic"], { env: record.env }).trim(),
      updatedTopicOid,
    );

    const uiAction = (auth, actionId, payload) => call(`/sessions/${sessionId}/ui/action`, auth, {
      surface_id: "",
      plugin_id: "nacho.decisions",
      service: "service.decisions",
      action_id: actionId,
      payload,
    });
    const saveCheckpoint = (callId, name, requestId) => call(
      `/sessions/${sessionId}/service/service.session/save_checkpoint`,
      token,
      { session_id: sessionId, checkpoint: approvalCheckpoint(sessionId, callId, name, requestId) },
    );
    const removedTool = await call(`/sessions/${sessionId}/service/service.tools/invoke`, token, {
      session_id: sessionId,
      tool_name: "github_push",
      arguments: { branch: "smoke-topic" },
      invocation: { turn_id: 1, call_id: "call-removed-tool", external: false },
    });
    assert.equal(removedTool.ok, false, JSON.stringify(removedTool));
    await exec("git checkout -b full-topic && printf 'full topic\\n' > full-topic.txt && git add full-topic.txt && git commit -m 'full topic'", "call-full-topic-commit");
    const fullTopicOid = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "full-topic"], { env: record.env }).trim();
    const fullPush = await exec("git push origin full-topic", "call-full-topic-push");
    assert.equal(fullPush.exit_code, 0, JSON.stringify(fullPush));
    assert.equal(
      runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/full-topic"], { env: record.env }).trim(),
      fullTopicOid,
    );

    const tagPush = await exec("git tag -a v1.0 -m 'release one' && git push origin v1.0", "call-tag-push");
    assert.equal(tagPush.exit_code, 0, JSON.stringify(tagPush));
    const tagOid = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "refs/tags/v1.0"], { env: record.env }).trim();
    assert.equal(
      runGit(["--git-dir", record.bare, "rev-parse", "refs/tags/v1.0"], { env: record.env }).trim(),
      tagOid,
    );

    await exec("git checkout -b multi-a && printf 'a\\n' > multi-a.txt && git add multi-a.txt && git commit -m 'multi a' && git checkout -b multi-b && printf 'b\\n' > multi-b.txt && git add multi-b.txt && git commit -m 'multi b'", "call-multi-commit");
    const multiA = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "multi-a"], { env: record.env }).trim();
    const multiB = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "multi-b"], { env: record.env }).trim();
    const multiPush = await exec("git push origin multi-a multi-b", "call-multi-push");
    assert.equal(multiPush.exit_code, 0, JSON.stringify(multiPush));
    assert.equal(runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/multi-a"], { env: record.env }).trim(), multiA);
    assert.equal(runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/multi-b"], { env: record.env }).trim(), multiB);

    const deletePush = await exec("git push origin --delete multi-a", "call-delete-push");
    assert.equal(deletePush.exit_code, 0, JSON.stringify(deletePush));
    assert.throws(() => runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/multi-a"], { env: record.env }), /failed/);

    await setPolicy("ask");
    await exec("git checkout -b stale-ask && printf 'stale ask\\n' > stale-ask.txt && git add stale-ask.txt && git commit -m 'stale ask'", "call-stale-ask-commit");
    const staleAsk = await exec("git push origin stale-ask", "call-stale-ask");
    assert.notEqual(staleAsk.exit_code, 0, JSON.stringify(staleAsk));
    assert.ok(staleAsk.pending?.request_id, JSON.stringify(staleAsk));
    await saveCheckpoint("call-stale-ask", "run_command", staleAsk.pending.request_id);
    await setPolicy("full_access");
    const staleAccepted = await uiAction(other, "resolve", {
      request_id: staleAsk.pending.request_id,
      action_id: "accept",
    });
    assert.equal(staleAccepted.ok, false, JSON.stringify(staleAccepted));
    assert.throws(() => runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/stale-ask"], { env: record.env }), /failed/);
    await setPolicy("ask");

    await exec("git checkout -b ordinary-ask && printf 'ordinary ask\\n' > ordinary-ask.txt && git add ordinary-ask.txt && git commit -m 'ordinary ask'", "call-ordinary-ask-commit");
    const ordinaryAskOid = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "ordinary-ask"], { env: record.env }).trim();
    const ordinaryAsk = await exec("git push origin ordinary-ask", "call-ordinary-ask");
    assert.notEqual(ordinaryAsk.exit_code, 0, JSON.stringify(ordinaryAsk));
    assert.ok(ordinaryAsk.pending?.request_id, JSON.stringify(ordinaryAsk));
    assert.throws(() => runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/ordinary-ask"], { env: record.env }), /failed/);
    await saveCheckpoint("call-ordinary-ask", "run_command", ordinaryAsk.pending.request_id);
    const ordinaryRejected = await uiAction(other, "resolve", {
      request_id: ordinaryAsk.pending.request_id,
      action_id: "reject",
    });
    assert.equal(ordinaryRejected.ok, true, JSON.stringify(ordinaryRejected));
    assert.throws(() => runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/ordinary-ask"], { env: record.env }), /failed/);
    const ordinaryAsk2 = await exec("git push origin ordinary-ask", "call-ordinary-ask-2");
    assert.notEqual(ordinaryAsk2.exit_code, 0, JSON.stringify(ordinaryAsk2));
    assert.ok(ordinaryAsk2.pending?.request_id, JSON.stringify(ordinaryAsk2));
    await saveCheckpoint("call-ordinary-ask-2", "run_command", ordinaryAsk2.pending.request_id);
    const ordinaryBefore = fixture.state.receiveNonProbe;
    const [ordinaryAccepted, ordinaryDuplicate] = await Promise.all([
      uiAction(other, "resolve", {
        request_id: ordinaryAsk2.pending.request_id,
        action_id: "accept",
      }),
      uiAction(token, "resolve", {
        request_id: ordinaryAsk2.pending.request_id,
        action_id: "accept",
      }),
    ]);
    assert.equal([ordinaryAccepted, ordinaryDuplicate].filter(item => item.ok).length, 1, JSON.stringify([ordinaryAccepted, ordinaryDuplicate]));
    assert.equal(
      runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/ordinary-ask"], { env: record.env }).trim(),
      ordinaryAskOid,
    );
    assert.equal(fixture.state.receiveNonProbe, ordinaryBefore + 1);

    await setPolicy("full_access");
    fixture.state.failRefAfterPush = true;
    const unknownBefore = fixture.state.receiveNonProbe;
    await exec("git checkout -b unknown-outcome && printf 'unknown\\n' > unknown.txt && git add unknown.txt && git commit -m 'unknown outcome'", "call-unknown-commit");
    const unknownOid = runGit(["-C", join(base, "sessions", sessionId, "workspace"), "rev-parse", "unknown-outcome"], { env: record.env }).trim();
    const unknownPush = await exec("git push origin unknown-outcome", "call-unknown-push");
    fixture.state.failRefAfterPush = false;
    assert.equal(unknownPush.exit_code, 0, JSON.stringify(unknownPush));
    assert.equal(
      runGit(["--git-dir", record.bare, "rev-parse", "refs/heads/unknown-outcome"], { env: record.env }).trim(),
      unknownOid,
    );
    assert.equal(fixture.state.receiveNonProbe, unknownBefore + 1);

    const originHost = new URL(origin);
    assert.equal(originHost.protocol, "https:");
    assert.ok(fixture.state.receiveNonProbe >= 3);
    assert.ok(fixture.state.gitUpstreamRequests > 0);
    assert.equal(fixture.state.redirectFollowed, 0);
    assert.deepEqual(fixture.state.unexpectedHosts, []);
    const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
    const inspect = async name => (await ns.get(ns.idFromName(name)).fetch("https://test/__inspect")).json();
    const inspected = await inspect(sessionId);
    const allRows = [...inspected.kv, ...inspected.logs];
    for (const row of allRows) {
      assert.ok(String(row.size) <= 200000, "unexpected large durable object row");
    }
    const serialized = JSON.stringify(inspected);
    assert.ok(!serialized.includes(fixture.state.token), "GitHub token persisted in DO");
    for (const capability of fixture.seenCapabilities) {
      assert.ok(!serialized.includes(capability), "Git capability persisted in DO");
    }
    assert.ok(!serialized.includes("Nacho Cloud Git helper"), "helper source persisted in DO");
    const unknownRequest = inspected.kv.find(row =>
      row.namespace === "github" && row.key?.startsWith("write_request:") && row.value.includes("unknown-outcome")
    );
    assert.ok(unknownRequest, "missing unknown outcome write request");
    assert.ok(JSON.parse(unknownRequest.value).result_summary.toLowerCase().includes("outcome unknown"));
    console.log("Cloud Git smoke passed over trusted HTTPS with ordinary git pushes");
  } finally {
    if (server) await new Promise(resolveClose => server.close(resolveClose));
    if (mf) await mf.dispose();
    rmSync(base, { recursive: true, force: true });
  }
}
