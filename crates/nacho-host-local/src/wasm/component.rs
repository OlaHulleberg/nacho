use super::*;
use wasmtime::component::Component;

mod bindings {
    wasmtime::component::bindgen!({
        path: "../nacho-wit/wit",
        world: "plugin",
        imports: { default: async },
        exports: { default: async },
    });
}

use bindings::nacho::kernel::host::Host;
use bindings::nacho::kernel::types as wit;

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl bindings::nacho::kernel::types::Host for HostState {}

impl Host for HostState {
    async fn provide_service(&mut self, service: String) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.provide_service(service)
            .map(|h| h.0)
            .map_err(kernel_err_to_wit)
    }

    async fn provide_service_scoped(
        &mut self,
        service: String,
        policy: wit::CallerPolicy,
    ) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.provide_service_with_policy(service, wit_to_caller_policy(policy))
            .map(|h| h.0)
            .map_err(kernel_err_to_wit)
    }

    async fn current_caller(&mut self) -> Option<wit::Caller> {
        self.current_caller.clone().map(caller_to_wit)
    }

    async fn call_service(
        &mut self,
        service: String,
        method: String,
        input: wit::Payload,
    ) -> Result<wit::Payload, wit::PluginError> {
        let ctx = self.ctx.clone().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        let payload = wit_to_payload(input);
        self.host_call(async move { ctx.call_service(&service, &method, payload).await })
            .await
            .map(payload_to_wit)
            .map_err(kernel_err_to_wit)
    }

    async fn subscribe(&mut self, topic: String) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.subscribe(topic).map(|h| h.0).map_err(kernel_err_to_wit)
    }

    async fn intercept(&mut self, topic: String, priority: i32) -> Result<u64, wit::PluginError> {
        let ctx = self.ctx.as_ref().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        ctx.intercept(topic, priority)
            .map(|h| h.0)
            .map_err(kernel_err_to_wit)
    }

    async fn emit(
        &mut self,
        topic: String,
        data: wit::Payload,
    ) -> Result<wit::Payload, wit::PluginError> {
        let ctx = self.ctx.clone().ok_or_else(|| wit::PluginError {
            code: "no_context".into(),
            message: "plugin context is not active".into(),
        })?;
        let payload = wit_to_payload(data);
        self.host_call(async move { ctx.emit(&topic, payload).await })
            .await
            .map(payload_to_wit)
            .map_err(kernel_err_to_wit)
    }

    async fn dispose(&mut self, h: u64) {
        if let Some(ctx) = self.ctx.as_ref() {
            ctx.dispose(nacho_kernel::Handle(h));
        }
    }

    async fn log(&mut self, level: String, message: String) {
        self.log_message(&level, &message);
    }
}

fn payload_to_wit(p: Payload) -> wit::Payload {
    wit::Payload {
        content_type: p.content_type,
        body: p.body,
    }
}

fn wit_to_payload(p: wit::Payload) -> Payload {
    Payload {
        content_type: p.content_type,
        body: p.body,
    }
}

fn caller_to_wit(caller: Caller) -> wit::Caller {
    match caller {
        Caller::Host => wit::Caller::Host,
        Caller::Plugin(id) => wit::Caller::Plugin(id),
    }
}

fn wit_to_caller_policy(policy: wit::CallerPolicy) -> CallerPolicy {
    match policy {
        wit::CallerPolicy::AllowAll => CallerPolicy::AllowAll,
        wit::CallerPolicy::AllowList(allowed) => {
            CallerPolicy::allow_list(allowed.allow_host, allowed.plugins)
        }
    }
}

fn kernel_err_to_wit(error: KernelError) -> wit::PluginError {
    let (code, message) = plugin_error(error);
    wit::PluginError { code, message }
}

fn wit_to_kernel_err(e: wit::PluginError) -> KernelError {
    KernelError::Plugin {
        code: e.code,
        message: e.message,
    }
}

pub(super) type Pre = bindings::PluginPre<HostState>;
pub(super) type Instance = bindings::Plugin;

pub(super) fn linker(engine: &Engine) -> wasmtime::Result<Linker<HostState>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
    bindings::Plugin::add_to_linker::<_, wasmtime::component::HasSelf<_>>(&mut linker, |s| s)?;
    Ok(linker)
}

pub(super) fn prepare(
    engine: &Engine,
    linker: &Linker<HostState>,
    bytes: &[u8],
) -> wasmtime::Result<Pre> {
    let component = Component::from_binary(engine, bytes)?;
    Pre::new(linker.instantiate_pre(&component)?)
}

pub(super) async fn call(
    instance: &Instance,
    store: &mut Store<HostState>,
    op: Request,
    body: Vec<u8>,
) -> Result<Response, KernelError> {
    let guest = instance.nacho_kernel_lifecycle();
    let input = |content_type| wit::Payload { content_type, body };
    match op {
        Request::Describe => return describe(instance, store).await,
        Request::Mount { content_type } => guest.call_mount(store, &input(content_type)).await,
        Request::Unmount => guest.call_unmount(store).await,
        Request::Event {
            topic,
            content_type,
        } => {
            guest
                .call_on_event(store, &topic, &input(content_type))
                .await
        }
        Request::Invoke {
            caller,
            service,
            method,
            content_type,
        } => {
            store.data_mut().current_caller = Some(caller);
            let p = guest
                .call_invoke_service(store, &service, &method, &input(content_type))
                .await
                .map_err(trap_to_kernel_err)?
                .map_err(wit_to_kernel_err)?;
            return Ok((
                Reply::Payload {
                    content_type: p.content_type,
                },
                p.body,
            ));
        }
        Request::Intercept {
            topic,
            content_type,
        } => {
            let outcome = guest
                .call_on_intercept(store, &topic, &input(content_type))
                .await
                .map_err(trap_to_kernel_err)?
                .map_err(wit_to_kernel_err)?;
            return Ok(intercept_reply(outcome));
        }
    }
    .map_err(trap_to_kernel_err)?
    .map_err(wit_to_kernel_err)?;
    Ok((Reply::Ok, Vec::new()))
}

async fn describe(
    instance: &Instance,
    store: &mut Store<HostState>,
) -> Result<Response, KernelError> {
    let m = instance
        .nacho_kernel_lifecycle()
        .call_describe(store)
        .await
        .map_err(trap_to_kernel_err)?;
    let desc = PluginDescribe {
        id: m.id,
        version: m.version,
        provides: m.provides,
        requires: m.requires,
        scope: Default::default(),
    };
    Ok((Reply::Describe(desc), Vec::new()))
}

fn intercept_reply(outcome: wit::InterceptOutcome) -> Response {
    match outcome {
        wit::InterceptOutcome::Pass(p) => (
            Reply::Payload {
                content_type: p.content_type,
            },
            p.body,
        ),
        wit::InterceptOutcome::Halt(p) => (
            Reply::Halt {
                content_type: p.content_type,
            },
            p.body,
        ),
    }
}
