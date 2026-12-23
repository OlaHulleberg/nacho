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
    crate::deadline::within(program.request.timeout_ms, run(plugin, program))
        .await
        .ok_or_else(|| plugin_err("timeout", "JavaScript execution timed out"))?
}

fn failure(error: String) -> KernelError {
    plugin_err("exec_javascript", error)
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
    let loader =
        lookup_binding(&JsValue::from(plugin.env.clone()), LOADER_BINDING).map_err(failure)?;
    let user = format!(
        "export default async function(fs, files, console, tools, callTool, listTools, event) {{\n{}\n}}",
        program.request.code
    );
    let options = loader_options(&format!("{RUNTIME}\n{ENTRY}"), &user)?;
    let worker = call_js(&loader, "load", &Array::of1(&options)).map_err(failure)?;
    let entry = call_js(&worker, "getEntrypoint", &Array::new()).map_err(failure)?;
    let args = Array::of2(&JsValue::from_str(&program.input()?), callback.as_ref());
    let response = call_js(&entry, "run", &args).map_err(failure)?;
    let result = await_js(Promise::resolve(&response).into())
        .await
        .map_err(failure)?;
    let text = result
        .as_string()
        .ok_or_else(|| failure("Invalid JavaScript response".into()))?;
    Payload::json(&parse_result(&text, ISOLATE_BACKEND)?)
}
