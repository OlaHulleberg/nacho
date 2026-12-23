use std::time::{Duration, Instant};

use nacho_contracts::exec::ExecResult;
use nacho_kernel::KernelError;
use rquickjs::{CatchResultExt, Context, Function, Promise, Runtime};

use super::{Bridge, Program, RUNTIME};

fn failure(error: impl std::fmt::Display) -> KernelError {
    KernelError::plugin("javascript", error.to_string())
}

pub(crate) async fn run(run: Program, bridge: Bridge) -> Result<ExecResult, KernelError> {
    let deadline = Instant::now() + Duration::from_millis(run.request.timeout_ms);
    tokio::task::spawn_blocking(move || execute(run, bridge, deadline))
        .await
        .map_err(failure)?
}

fn execute(run: Program, bridge: Bridge, deadline: Instant) -> Result<ExecResult, KernelError> {
    let runtime = Runtime::new().map_err(failure)?;
    runtime.set_memory_limit(64 << 20);
    runtime.set_max_stack_size(512 << 10);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime).map_err(failure)?;
    let handle = tokio::runtime::Handle::current();
    let input = run.input()?;
    context.with(|ctx| {
        let invoke = Function::new(ctx.clone(), move |message: String| {
            handle.block_on(async {
                tokio::time::timeout_at(deadline.into(), bridge.call(message))
                    .await.unwrap_or_else(|_| r#"{"error":"Tool timed out"}"#.into())
            })
        }).map_err(failure)?;
        ctx.globals().set("invoke", invoke).map_err(failure)?;
        ctx.globals().set("input", input).map_err(failure)?;
        let script = format!(
            "{RUNTIME}\nasync function user(fs, files, console, tools, callTool, listTools, event) {{\n{}\n}}\nexecute(user, input, invoke, 'quickjs')",
            run.request.code
        );
        let result = ctx.eval::<Promise, _>(script).and_then(|promise| promise.finish::<String>())
            .catch(&ctx).map_err(failure)?;
        serde_json::from_str(&result).map_err(failure)
    })
}
