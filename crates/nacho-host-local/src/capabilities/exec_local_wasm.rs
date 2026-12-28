#[path = "exec_workspace.rs"]
mod workspace;
use crate::WasmTargetMode;
use std::collections::BTreeMap;

use nacho_contracts::exec::{ExecRequest, ExecResult};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use wasmtime::{Config, Engine, Instance, Linker, Module, Store};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p1::WasiP1Ctx;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

const PLUGIN_ID: &str = "nacho.host.exec-local-wasm";
const BACKEND: &str = "local-wasm";
const FUEL: u64 = 1_000_000;
const MAX_OUTPUT: usize = 1 << 20;

pub struct LocalWasmExecPlugin {
    mode: WasmTargetMode,
    ctx: std::sync::OnceLock<Context>,
    gate: tokio::sync::Mutex<()>,
}

impl LocalWasmExecPlugin {
    pub fn new() -> Self {
        Self::with_target_mode(WasmTargetMode::Auto)
    }

    pub fn with_target_mode(mode: WasmTargetMode) -> Self {
        Self {
            mode,
            ctx: Default::default(),
            gate: Default::default(),
        }
    }

    async fn execute(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: ExecRequest = input.parse_json()?;
        let mode = self.mode;
        let result = match request.language.as_str() {
            "wat" | "wasm" => tokio::task::spawn_blocking(move || run_wasm(&request.code, mode))
                .await
                .map_err(|e| KernelError::plugin("wasm", e.to_string()))??,
            "nacho-script" | "js" | "shell" => run_script(&request),
            other => {
                return Err(KernelError::plugin(
                    "unsupported_language",
                    format!("unsupported language: {other}"),
                ));
            }
        };
        Payload::json(&result)
    }
}

impl Default for LocalWasmExecPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalWasmExecPlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/exec_local_wasm.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::EXEC.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let _ = self.ctx.set(ctx.clone());
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::EXEC {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "exec" => self.execute(input).await,
                "workspace" => {
                    let _gate = self.gate.lock().await;
                    let ctx = self
                        .ctx
                        .get()
                        .ok_or_else(|| KernelError::plugin("workspace", "not mounted"))?;
                    workspace::dispatch(ctx, input.parse_json()?).await
                }
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown exec method: {other}"),
                )),
            }
        })
    }
}

fn run_wasm(code: &str, mode: WasmTargetMode) -> Result<ExecResult, KernelError> {
    let mut config = Config::new();
    mode.configure(&mut config).map_err(wasm_err)?;
    config.consume_fuel(true);
    let engine = Engine::new(&config).map_err(wasm_err)?;
    let module = Module::new(&engine, code.as_bytes()).map_err(wasm_err)?;
    let stdout = MemoryOutputPipe::new(MAX_OUTPUT);
    let stderr = MemoryOutputPipe::new(MAX_OUTPUT);
    let wasi = WasiCtxBuilder::new()
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .build_p1();
    let mut linker: Linker<WasiP1Ctx> = Linker::new(&engine);
    wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |ctx| ctx).map_err(wasm_err)?;
    let mut store = Store::new(&engine, wasi);
    store.set_fuel(FUEL).map_err(wasm_err)?;
    let instance = linker.instantiate(&mut store, &module).map_err(wasm_err)?;
    let (exit_code, trap) = invoke(&instance, &mut store);
    let mut stderr_text = capture(&stderr);
    if let Some(message) = trap {
        stderr_text.push_str(&message);
    }
    Ok(ExecResult {
        workspace_epoch: None,
        workspace_head_seq: None,
        workspace_committed: false,
        stdout: capture(&stdout),
        stderr: stderr_text,
        exit_code,
        file_changes: BTreeMap::new(),
        deleted_files: Vec::new(),
        backend_used: BACKEND.to_owned(),
        pending: None,
    })
}

fn invoke(instance: &Instance, store: &mut Store<WasiP1Ctx>) -> (i32, Option<String>) {
    match entry_call(instance, store) {
        Ok(code) => (code, None),
        Err(error) => match error.downcast_ref::<wasmtime_wasi::I32Exit>() {
            Some(exit) => (exit.0, None),
            None => (1, Some(trap_message(&error))),
        },
    }
}

fn trap_message(error: &wasmtime::Error) -> String {
    let mut message = format!("wasm trap: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    message
}

fn entry_call(instance: &Instance, store: &mut Store<WasiP1Ctx>) -> Result<i32, wasmtime::Error> {
    if let Ok(start) = instance.get_typed_func::<(), ()>(&mut *store, "_start") {
        start.call(&mut *store, ())?;
        return Ok(0);
    }
    let main = instance.get_typed_func::<(), i32>(&mut *store, "main")?;
    main.call(&mut *store, ())
}

fn capture(pipe: &MemoryOutputPipe) -> String {
    String::from_utf8_lossy(&pipe.contents()).into_owned()
}

fn run_script(request: &ExecRequest) -> ExecResult {
    let mut workspace = Workspace::new(&request.workspace_files);
    let (stdout, stderr, exit_code) = match workspace.run(&request.code) {
        Ok(output) => (output, String::new(), 0),
        Err(message) => (String::new(), message, 1),
    };
    let (file_changes, deleted_files) = workspace.diff();
    ExecResult {
        workspace_epoch: None,
        workspace_head_seq: None,
        workspace_committed: false,
        stdout,
        stderr,
        exit_code,
        file_changes,
        deleted_files,
        backend_used: BACKEND.to_owned(),
        pending: None,
    }
}

struct Workspace {
    initial: BTreeMap<String, String>,
    files: BTreeMap<String, String>,
}

impl Workspace {
    fn new(initial: &BTreeMap<String, String>) -> Self {
        Self {
            initial: initial.clone(),
            files: initial.clone(),
        }
    }

    fn run(&mut self, code: &str) -> Result<String, String> {
        let mut output = String::new();
        for raw in code.lines() {
            let line = raw.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            output.push_str(&self.apply_line(line.trim_start())?);
        }
        Ok(output)
    }

    fn apply_line(&mut self, line: &str) -> Result<String, String> {
        let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
        match command {
            "write" => self.mutate(rest, false),
            "append" => self.mutate(rest, true),
            "read" | "cat" => self.read(rest),
            "rm" => self.remove(rest),
            "ls" => Ok(self.list()),
            "echo" => Ok(format!("{rest}\n")),
            other => Err(format!("unknown command: {other}")),
        }
    }

    fn mutate(&mut self, args: &str, append: bool) -> Result<String, String> {
        let (path, content) = args.split_once(' ').unwrap_or((args, ""));
        let path = checked_path(path)?;
        if append {
            self.files
                .entry(path.to_owned())
                .or_default()
                .push_str(content);
        } else {
            self.files.insert(path.to_owned(), content.to_owned());
        }
        Ok(String::new())
    }

    fn read(&self, args: &str) -> Result<String, String> {
        let path = checked_path(args)?;
        match self.files.get(path) {
            Some(content) => Ok(format!("{content}\n")),
            None => Err(format!("no such file: {path}")),
        }
    }

    fn remove(&mut self, args: &str) -> Result<String, String> {
        let path = checked_path(args)?;
        match self.files.remove(path) {
            Some(_) => Ok(String::new()),
            None => Err(format!("no such file: {path}")),
        }
    }

    fn list(&self) -> String {
        let mut output: String = self.files.keys().map(|key| format!("{key}\n")).collect();
        if output.is_empty() {
            output.push_str("(empty)\n");
        }
        output
    }

    fn diff(&self) -> (BTreeMap<String, String>, Vec<String>) {
        let changes = self
            .files
            .iter()
            .filter(|(path, content)| self.initial.get(*path) != Some(*content))
            .map(|(path, content)| (path.clone(), content.clone()))
            .collect();
        let deleted = self
            .initial
            .keys()
            .filter(|path| !self.files.contains_key(*path))
            .cloned()
            .collect();
        (changes, deleted)
    }
}

fn checked_path(path: &str) -> Result<&str, String> {
    nacho_contracts::workspace::normalize_workspace_path(path.trim())
        .ok_or_else(|| format!("unsafe workspace path: {path}"))
}

fn wasm_err(error: impl std::fmt::Display) -> KernelError {
    KernelError::plugin("wasm_exec", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::exec::ExecBackendHint;

    fn request(language: &str, code: &str) -> ExecRequest {
        ExecRequest {
            session_id: "test".to_owned(),
            code: code.to_owned(),
            language: language.to_owned(),
            workspace_files: BTreeMap::new(),
            workspace_epoch: None,
            workspace_head_seq: None,
            workspace_deferred: false,
            backend: ExecBackendHint::LocalWasm,
            compute_tier: None,
            timeout_ms: 1_000,
            hydration: None,
            logical_session_id: None,
            invocation: None,
            git_handle: None,
        }
    }

    #[cfg(feature = "mobile")]
    #[test]
    fn pulley_executes_core_module() -> Result<(), KernelError> {
        let result = run_wasm(
            r#"(module (func (export "main") (result i32) i32.const 7))"#,
            WasmTargetMode::Pulley,
        )?;
        assert_eq!(result.exit_code, 7);
        Ok(())
    }

    #[test]
    fn script_rejects_unsafe_paths() {
        for code in [
            "write ../escape x",
            "write /etc/passwd x",
            "read ..\\secret",
            "rm ",
        ] {
            let result = run_script(&request("shell", code));
            assert_eq!(result.exit_code, 1);
            assert!(!result.stderr.is_empty());
            assert!(result.file_changes.is_empty());
            assert!(result.deleted_files.is_empty());
        }
    }
}
