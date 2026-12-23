async function execute(user, input, invoke, backend) {
  const { files, event } = JSON.parse(input);
  const stdout = [], stderr = [];
  const changes = Object.create(null);
  const removed = new Set();
  const capture = sink => (...args) => sink.push(args.map(String).join(" "));
  const console = {
    log: capture(stdout), info: capture(stdout),
    error: capture(stderr), warn: capture(stderr),
  };
  Object.setPrototypeOf(files, null);
  const fs = {
    read: path => files[path] ?? "",
    exists: path => Object.hasOwn(files, path),
    write(path, text) {
      removed.delete(path);
      files[path] = changes[path] = String(text);
    },
    remove(path) {
      delete files[path];
      delete changes[path];
      removed.add(path);
    },
    list: (prefix = "") => Object.keys(files).filter(k => k.startsWith(prefix)).sort(),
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
    if (value !== undefined) stdout.push(String(value));
  } catch (error) {
    exit = 1;
    stderr.push(String(error));
  }
  return JSON.stringify({
    stdout: stdout.join("\n"), stderr: stderr.join("\n"),
    file_changes: changes, deleted_files: [...removed],
    exit_code: exit, backend_used: backend, pending,
  });
}
