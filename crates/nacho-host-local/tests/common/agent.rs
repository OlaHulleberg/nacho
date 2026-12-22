use std::error::Error;

use crate::common::build_wasm;

pub struct WasmPlugins {
    pub session_log: Vec<u8>,
    pub llm: Vec<u8>,
    pub codemode: Vec<u8>,
    pub durable_loop: Vec<u8>,
}

pub fn build_plugins() -> Result<WasmPlugins, Box<dyn Error>> {
    Ok(WasmPlugins {
        session_log: build_wasm("plugins/session-log")?,
        llm: build_wasm("plugins/llm")?,
        codemode: build_wasm("plugins/codemode")?,
        durable_loop: build_wasm("plugins/durable-loop")?,
    })
}
