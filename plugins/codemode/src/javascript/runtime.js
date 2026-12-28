async function execute(user, input, invoke, backend) {
  const { files, event } = JSON.parse(input);
  const stdout = [], stderr = [];
  const changes = Object.create(null);
  const removed = new Set();
  let remaining = 1024 * 1024 - 128;
  function charge(text) {
    remaining -= text.length * 3 + 8;
    if (remaining < 0) throw Error("JavaScript output limit exceeded");
    return text;
  }
  const capture = sink => (...args) => sink.push(charge(args.map(String).join(" ")));
  const console = {
    log: capture(stdout), info: capture(stdout),
    error: capture(stderr), warn: capture(stderr),
  };
  Object.setPrototypeOf(files, null);
  function normalize(path) {
    const name = String(path).replace(/^\/(?:home\/user\/)?workspace(?:\/|$)/, "");
    if (name.startsWith("/") || /[\\\0]/.test(name) || name.split("/").includes("..")) {
      throw Error("Invalid workspace path");
    }
    return name.split("/").filter(part => part && part !== ".").join("/");
  }
  const load = (op, path) => request("fs:" + JSON.stringify([op, String(path)]));
  async function read(path) {
    path = normalize(path);
    if (removed.has(path)) return null;
    if (Object.hasOwn(files, path)) return files[path];
    const text = await load("read", path);
    if (text != null && !removed.has(path)) files[path] ??= text;
    return files[path] ?? null;
  }
  const fs = {
    read: async path => (await read(path)) ?? "",
    exists: async path => (await read(path)) !== null,
    write(path, text) {
      path = charge(normalize(path));
      text = charge(String(text));
      removed.delete(path);
      files[path] = changes[path] = text;
    },
    remove(path) {
      path = charge(normalize(path));
      delete files[path];
      delete changes[path];
      removed.add(path);
    },
    async list(prefix = "") {
      const slash = String(prefix).endsWith("/");
      prefix = normalize(prefix);
      if (prefix && slash) prefix += "/";
      const paths = new Set([...await load("list", prefix), ...Object.keys(files)]);
      return [...paths].filter(k => !removed.has(k) && k.startsWith(prefix)).sort();
    },
  };

  let pending;
  async function request(message) {
    if (pending) throw new Error("Approval pending");
    const result = JSON.parse(await invoke(message));
    if (result.pending) {
      pending = result.pending;
      throw new Error("Approval pending");
    }
    if ("error" in result) throw new Error(result.error || result.summary);
    return result.value;
  }
  const listTools = () => request("list");
  const callTool = (name, args = {}) => request(JSON.stringify({name, arguments: args}));
  const tools = new Proxy(Object.create(null), {
    get: (_, name) => args => callTool(name, args),
  });
  let exit = 0;
  try {
    const value = await user(fs, files, console, tools, callTool, listTools, event);
    if (value !== undefined) stdout.push(charge(String(value)));
  } catch (error) {
    exit = 1;
    try { stderr.push(charge(String(error))); }
    catch { stderr.length = stdout.length = 0; stderr.push("JavaScript output limit exceeded"); }
  }
  return JSON.stringify({
    stdout: stdout.join("\n"), stderr: stderr.join("\n"),
    file_changes: changes, deleted_files: [...removed],
    exit_code: exit, backend_used: backend, pending,
  });
}
