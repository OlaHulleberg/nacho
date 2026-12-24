import { WorkerEntrypoint } from "cloudflare:workers";
import { newQuickJSWASMModuleFromVariant, newVariant, Scope } from "quickjs-emscripten-core";
import release from "@jitl/quickjs-ng-wasmfile-release-sync";
import wasmModule from "./quickjs.wasm";
import runtime from "./runtime.txt";

const variant = newVariant(release, { wasmModule });
const timeout = () => new Error("JavaScript execution timed out");

async function callBridge(invoke, message, deadline) {
  let timer;
  try {
    return await Promise.race([
      invoke(message),
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(timeout()), deadline - Date.now());
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

async function finish(vm, result, queue, invoke, deadline) {
  let approval;
  for (;;) {
    if (Date.now() >= deadline) throw timeout();
    const state = vm.getPromiseState(result);
    if (state.type !== "pending") {
      return vm.unwrapResult(state).consume(value => vm.getString(value));
    }
    if (queue.length) {
      // Serialize like the local bridge. Never dispatch queued calls past an approval.
      const { message, deferred } = queue.shift();
      try {
        const reply = approval ?? await callBridge(invoke, vm.getString(message), deadline);
        if (JSON.parse(reply).pending) approval = reply;
        vm.newString(reply).consume(deferred.resolve);
      } catch (error) {
        vm.newError(String(error)).consume(deferred.reject);
      }
      message.dispose();
      deferred.dispose();
    } else if (!vm.runtime.hasPendingJob()) {
      throw new Error("JavaScript promise did not settle");
    }
    vm.unwrapResult(vm.runtime.executePendingJobs(64));
  }
}

function start(vm, scope, code, input, queue) {
  const bridge = queue ? scope.manage(vm.newFunction("invoke", message => {
    const deferred = scope.manage(vm.newPromise());
    queue.push({ message: scope.manage(message.dup()), deferred });
    return deferred.handle;
  })) : vm.undefined;
  const evaluate = source => scope.manage(vm.unwrapResult(vm.evalCode(source, "nacho.js", { type: "global" })));
  const execute = evaluate("(" + runtime + ")");
  const args = queue ? "fs, files, console, tools, callTool, listTools, event" : "fs, files, console";
  const user = evaluate('(async function user(' + args + ') { "use strict";\n' + code + '\n})');
  const run = queue ? user : scope.manage(vm.unwrapResult(vm.callFunction(
    evaluate("user => (fs, files, console) => user(fs, files, console)"), vm.undefined, user,
  )));
  return scope.manage(vm.unwrapResult(vm.callFunction(
    execute, vm.undefined, run, scope.manage(vm.newString(input)), bridge, scope.manage(vm.newString("cf-isolate")),
  )));
}

export default class extends WorkerEntrypoint {
  async run(code, input, timeoutMs, invoke) {
    const deadline = Date.now() + timeoutMs;
    // Only the compiled module is shared. Each request gets a new Wasm heap.
    const engine = await newQuickJSWASMModuleFromVariant(variant);
    const scope = new Scope();
    let trapped = false;
    try {
      const vm = scope.manage(engine.newContext());
      vm.runtime.setMemoryLimit(64 << 20);
      vm.runtime.setMaxStackSize(512 << 10);
      // The entrypoint CPU limit also covers loops while Workers freezes Date.now().
      vm.runtime.setInterruptHandler(() => Date.now() >= deadline);
      const queue = invoke ? [] : null;
      const result = start(vm, scope, code, input, queue);
      return await finish(vm, result, queue ?? [], invoke, deadline);
    } catch (error) {
      // Never re-enter Wasm to free handles after a trap or V8 stack overflow.
      trapped = error instanceof WebAssembly.RuntimeError || error instanceof RangeError;
      throw error;
    } finally {
      if (!trapped) scope.dispose();
    }
  }
}
