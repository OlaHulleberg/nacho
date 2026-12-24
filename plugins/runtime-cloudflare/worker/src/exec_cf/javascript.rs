use std::sync::OnceLock;

use js_sys::{Array, Promise};
use nacho_codemode::javascript::{Bridge, Program};
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::future_to_promise;

use super::*;
use crate::container_cf::{await_js, call_js, lookup_binding};

const ENTRY: &str = include_str!(concat!(env!("OUT_DIR"), "/js-vm.js"));
const QUICKJS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/quickjs.wasm"));
static WORKER_ID: OnceLock<String> = OnceLock::new();

thread_local! {
    static CODE: Closure<dyn Fn() -> Promise> = Closure::wrap(Box::new(|| {
        match vm_options() {
            Ok(options) => Promise::resolve(&options),
            Err(err) => Promise::reject(&JsValue::from_str(&err.to_string())),
        }
    }) as Box<dyn Fn() -> Promise>);
}

fn vm_options() -> Result<JsValue, KernelError> {
    let options = loader_options("js-vm.js", ENTRY, "quickjs.wasm", QUICKJS)?;
    set(&options, "globalOutbound", &JsValue::NULL)?;
    Ok(options.into())
}

fn failure(error: String) -> KernelError {
    plugin_err("exec_javascript", error)
}

fn entrypoint(env: &Env, timeout_ms: u64) -> Result<JsValue, KernelError> {
    let loader = lookup_binding(&JsValue::from(env.clone()), LOADER_BINDING).map_err(failure)?;
    let id = WORKER_ID.get_or_init(|| {
        workspace_ops::dynamic_worker_id(
            "nacho-js-vm",
            &[COMPATIBILITY_DATE.as_bytes(), ENTRY.as_bytes(), QUICKJS],
        )
    });
    let worker = CODE
        .with(|cb| {
            call_js(
                &loader,
                "get",
                &Array::of2(&JsValue::from_str(id), cb.as_ref()),
            )
        })
        .map_err(failure)?;
    let limits = Object::new();
    set(
        &limits,
        "cpuMs",
        &JsValue::from(timeout_ms.clamp(1, 300_000) as u32),
    )?;
    let options = Object::new();
    set(&options, "limits", &limits)?;
    call_js(
        &worker,
        "getEntrypoint",
        &Array::of2(&JsValue::NULL, &options),
    )
    .map_err(failure)
}

async fn run_vm(
    env: &Env,
    request: &ExecRequest,
    input: &str,
    invoke: &JsValue,
) -> Result<ExecResult, KernelError> {
    let timeout = crate::deadline::request_ms(Some(request.timeout_ms));
    let entry = entrypoint(env, timeout)?;
    let args = Array::of4(
        &JsValue::from_str(&request.code),
        &JsValue::from_str(input),
        &JsValue::from_f64(timeout as f64),
        invoke,
    );
    let response = call_js(&entry, "run", &args).map_err(failure)?;
    let result = await_js(Promise::resolve(&response).into())
        .await
        .map_err(failure)?;
    let text = result
        .as_string()
        .ok_or_else(|| failure("Invalid JavaScript response".into()))?;
    let mut output: ExecResult = serde_json::from_str(&text).map_err(json_failure)?;
    output.backend_used = ISOLATE_BACKEND.to_owned();
    Ok(output)
}

pub(super) async fn run_isolate(
    plugin: &CfExecRouterPlugin,
    mut req: ExecRequest,
) -> Result<ExecResult, KernelError> {
    plugin.materialize_workspace(&mut req).await?;
    let input = json!({"files": req.workspace_files}).to_string();
    match run_vm(&plugin.env, &req, &input, &JsValue::NULL).await {
        Ok(output) => Ok(output),
        Err(err) => Ok(error_exec_result(err.to_string(), ISOLATE_BACKEND)),
    }
}

pub(super) async fn execute(
    plugin: &CfExecRouterPlugin,
    input: Payload,
) -> Result<Payload, KernelError> {
    let program: Program = input.parse_json()?;
    crate::deadline::within(program.request.timeout_ms, run(plugin, program))
        .await
        .ok_or_else(|| plugin_err("timeout", "JavaScript execution timed out"))?
}

async fn run(plugin: &CfExecRouterPlugin, mut program: Program) -> Result<Payload, KernelError> {
    let ctx = plugin
        .mounted_ctx()
        .ok_or_else(|| failure("Not mounted".into()))?;
    plugin.materialize_workspace(&mut program.request).await?;
    let bridge = Bridge::new(ctx, &program);
    let callback = Closure::wrap(Box::new(move |input: String| {
        let bridge = bridge.clone();
        future_to_promise(async move { Ok(JsValue::from_str(&bridge.call(input).await)) })
    }) as Box<dyn Fn(String) -> Promise>);
    let result = run_vm(
        &plugin.env,
        &program.request,
        &program.input()?,
        callback.as_ref(),
    )
    .await?;
    Payload::json(&result)
}
