use nacho_codemode::javascript::{Bridge, Program, RUNTIME};
use wasm_bindgen_futures::future_to_promise;

use super::*;

const ENTRY: &str = r#"
import { WorkerEntrypoint } from "cloudflare:workers";
import user from "./user-code.js";
export default class extends WorkerEntrypoint {
    async run(input, invoke) {
        return execute(user, input, invoke, "cf-isolate");
    }
}
"#;

pub(super) async fn execute(
    plugin: &CfExecRouterPlugin,
    input: Payload,
) -> Result<Payload, KernelError> {
    let program: Program = input.parse_json()?;
    crate::deadline::within(program.request.timeout_ms, run(plugin, program, true))
        .await
        .ok_or_else(|| plugin_err("timeout", "JavaScript execution timed out"))?
}

fn failure(error: String) -> KernelError {
    plugin_err("exec_javascript", error)
}

fn codemode_worker_id(user: &str) -> String {
    workspace_ops::dynamic_worker_id(
        "nacho-codemode",
        &[
            COMPATIBILITY_DATE.as_bytes(),
            RUNTIME.as_bytes(),
            ENTRY.as_bytes(),
            user.as_bytes(),
        ],
    )
}

fn codemode_loader_callback(user: String) -> Closure<dyn FnMut() -> JsValue> {
    Closure::wrap(Box::new(move || -> JsValue {
        match loader_options(&format!("{RUNTIME}\n{ENTRY}"), &user) {
            Ok(options) => Promise::resolve(&options).into(),
            Err(err) => Promise::reject(&JsValue::from_str(&err.to_string())).into(),
        }
    }) as Box<dyn FnMut() -> JsValue>)
}

pub(super) async fn run(
    plugin: &CfExecRouterPlugin,
    mut program: Program,
    tools: bool,
) -> Result<Payload, KernelError> {
    let ctx = plugin
        .mounted_ctx()
        .ok_or_else(|| failure("Not mounted".into()))?;
    program.request.workspace_files.clear();
    let bridge = Bridge::new(ctx, &program);
    let callback = Closure::wrap(Box::new(move |input: String| {
        let bridge = bridge.clone();
        future_to_promise(async move {
            if !tools && !input.starts_with("fs:") {
                return Err(JsValue::from_str("Tools unavailable"));
            }
            Ok(JsValue::from_str(&bridge.call(input).await))
        })
    }) as Box<dyn Fn(String) -> Promise>);
    let loader =
        lookup_binding(&JsValue::from(plugin.env.clone()), LOADER_BINDING).map_err(failure)?;
    let user = format!(
        "export default async function(fs, files, console, tools, callTool, listTools, event) {{\n{}\n}}",
        program.request.code
    );
    let worker_id = codemode_worker_id(&user);
    let code_cb = codemode_loader_callback(user);
    let worker = call_js(
        &loader,
        "get",
        &Array::of2(&JsValue::from_str(&worker_id), code_cb.as_ref()),
    )
    .map_err(failure)?;
    let entry_options = entrypoint_options(crate::deadline::request_ms(Some(
        program.request.timeout_ms,
    )))?;
    let entry = call_js(
        &worker,
        "getEntrypoint",
        &Array::of2(&JsValue::NULL, &entry_options),
    )
    .map_err(failure)?;
    let args = Array::of2(&JsValue::from_str(&program.input()?), callback.as_ref());
    let response = call_js(&entry, "run", &args).map_err(failure)?;
    let result = await_js(Promise::resolve(&response).into())
        .await
        .map_err(failure)?;
    drop(code_cb);
    let text = result
        .as_string()
        .ok_or_else(|| failure("Invalid JavaScript response".into()))?;
    Payload::json(&parse_result(&text, ISOLATE_BACKEND)?)
}
